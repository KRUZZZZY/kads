//! Operator commands: quota, accounts, autopilot, the merge train, stages, notify, units, bench,
//! digest and backup. Every command that changes state appends one `operator` event. Read-only
//! commands write nothing.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, Utc};
use kads_adapters::{check_account, AccountSpec};
use kads_core::config::repo::RepoFile;
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, OnStale, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, EventRecord, QuotaSample, Unit};
use kads_core::timeutil::{fmt_duration, fmt_local_full, parse_duration};
use kads_quota::resources::free_disk_gb;
use kads_quota::{admit, apply_sample, build_probes, Admit, QuotaView};
use kads_stages::{default_registry, run_stage};
use kads_store::Store;
use kads_train::repair::Job;
use kads_train::{run_autopilot, run_train, TrainCtx, TrainVerdict};
use serde::Serialize;
use serde_json::json;

use crate::cli::{AccountCmd, AutopilotCmd, QueueCmd, QuotaCmd, StageCmd, TrainCmd, UnitCmd, WorktreeCmd};
use crate::ctx::Ctx;
use crate::dispatch_cmds::{self, parse_now, WhyOpts};
use crate::log::parse_when;
use crate::render::table;

/// kv key of the autopilot off switch. `kads_train` reads the same key.
const AUTOPILOT_OFF: &str = "autopilot.off";
const OPERATOR: &str = "operator";

fn open(ctx: &Ctx) -> Result<(ConfigSet, Store)> {
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    Ok((set, store))
}

/// An operator event, not yet stored. Callers add the account, unit or data they have.
fn operator(now: DateTime<Utc>, summary: impl Into<String>) -> EventRecord {
    EventRecord::new(EventKind::Operator, OPERATOR, summary).at(now)
}

/// Turns a leading `~/` into `$HOME/`. Other paths are returned as they are.
fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

fn is_active(until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match until {
        None => true,
        Some(u) => u > now,
    }
}

// ---------------------------------------------------------------------------------------------
// quota
// ---------------------------------------------------------------------------------------------

pub fn quota(ctx: &Ctx, now_arg: Option<&str>, cmd: QuotaCmd) -> Result<i32> {
    let (set, mut store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    match cmd {
        QuotaCmd::Show { json } => quota_show(&set, &store, now, json),
        QuotaCmd::Sample { account, window, pct, resets } => {
            quota_sample(&set, &mut store, now, &account, &window, pct, resets.as_deref())
        }
        QuotaCmd::Probe => quota_probe(&set, &mut store, now),
    }
}

/// One window of one account, as admission sees it.
#[derive(Debug, Serialize)]
struct SampleView {
    window: WindowKind,
    configured: bool,
    used_pct: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
    observed_at: Option<DateTime<Utc>>,
    age_s: Option<i64>,
    stale_after_s: u64,
    stale: bool,
    on_stale: OnStale,
    source: Option<String>,
}

#[derive(Debug, Serialize)]
struct BlockView {
    kind: BlockKind,
    window: Option<WindowKind>,
    until: Option<DateTime<Utc>>,
    reason: String,
    source: String,
}

#[derive(Debug, Serialize)]
struct AccountView {
    account: String,
    enabled: bool,
    verdict: Admit,
    explain: String,
    samples: Vec<SampleView>,
    blocks: Vec<BlockView>,
    /// D-131: the account's protected hours, and the next one ahead.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    protect: Vec<String>,
    /// D-132: the weekly reserve line (rate, protected hours left, reserve).
    #[serde(skip_serializing_if = "Option::is_none")]
    weekly_reserve: Option<String>,
}

/// The windows of an account: every configured window in config order, then any sampled window
/// that is not configured. Stale is judged against the window's own settings or the defaults.
fn sample_views(set: &ConfigSet, samples: &[QuotaSample], account: &str, now: DateTime<Utc>) -> Vec<SampleView> {
    let defaults = &set.quotas.defaults;
    let mut windows: Vec<(WindowKind, bool, Option<u64>, Option<OnStale>)> = set
        .quotas
        .window
        .iter()
        .filter(|w| w.account == account)
        .map(|w| (w.window, true, w.stale_after_s, w.on_stale))
        .collect();
    for s in samples.iter().filter(|s| s.account == account) {
        if !windows.iter().any(|(w, ..)| *w == s.window) {
            windows.push((s.window, false, None, None));
        }
    }
    windows
        .into_iter()
        .map(|(window, configured, stale_after, on_stale)| {
            let latest = samples
                .iter()
                .filter(|s| s.account == account && s.window == window)
                .max_by_key(|s| s.observed_at);
            let stale_after_s = stale_after.unwrap_or(defaults.stale_after_s);
            let age_s = latest.map(|s| (now - s.observed_at).num_seconds());
            let stale = match age_s {
                None => true,
                Some(a) => a > stale_after_s as i64,
            };
            SampleView {
                window,
                configured,
                used_pct: latest.map(|s| s.used_pct),
                resets_at: latest.and_then(|s| s.resets_at),
                observed_at: latest.map(|s| s.observed_at),
                age_s,
                stale_after_s,
                stale,
                on_stale: on_stale.unwrap_or(defaults.on_stale),
                source: latest.map(|s| s.source.clone()),
            }
        })
        .collect()
}

fn sample_line(s: &SampleView) -> String {
    match (s.used_pct, s.age_s) {
        (Some(pct), Some(age)) => {
            let resets = s.resets_at.map_or_else(|| "-".to_string(), fmt_local_full);
            let freshness = if s.stale {
                format!("STALE (after {}s)", s.stale_after_s)
            } else {
                "fresh".to_string()
            };
            format!(
                "{:<11} {pct:>5.1}%  resets {resets}  sampled {} ago  {freshness}  source {}",
                s.window.as_str(),
                fmt_duration(Duration::seconds(age)),
                s.source.as_deref().unwrap_or("-"),
            )
        }
        _ => format!("{:<11} no sample (on_stale = {})", s.window.as_str(), s.on_stale.as_str()),
    }
}

/// The shortest session wall (`ConfigSet::lane_wall`, five hours when unknown) of the enabled lanes
/// that can start a session on `account`: its own account, the failover target of its account, or
/// an account its other models run on. Five hours when no enabled lane can.
pub(crate) fn account_wall(set: &ConfigSet, account: &str) -> Duration {
    set.lanes
        .lane
        .iter()
        .filter(|l| l.enabled)
        .filter(|l| {
            let own = l.account.as_deref();
            own == Some(account)
                || own.is_some_and(|o| set.accounts.failover.iter().any(|e| e.from == o && e.to == account))
                || kads_dispatch::engine::side_accounts(set, l, own).iter().any(|a| a == account)
        })
        .map(|l| set.lane_wall(l).unwrap_or_else(kads_quota::protect::default_wall))
        .min()
        .unwrap_or_else(kads_quota::protect::default_wall)
}

fn quota_show(set: &ConfigSet, store: &Store, now: DateTime<Utc>, json_out: bool) -> Result<i32> {
    let view = QuotaView::load(store)?;
    let accounts: Vec<AccountView> = set
        .accounts
        .account
        .iter()
        .map(|acct| {
            // D-131: judged with the shortest wall of the enabled lanes that can start a session on
            // the account, as the dispatcher would for that lane (five hours when none can).
            let wall = account_wall(set, &acct.name);
            let verdict = kads_quota::admit_session(set, &view, &acct.name, false, now, wall);
            let blocks = view
                .blocks
                .iter()
                .filter(|b| b.account == acct.name && is_active(b.until, now))
                .map(|b| BlockView {
                    kind: b.kind,
                    window: b.window,
                    until: b.until,
                    reason: b.reason.clone(),
                    source: b.source.clone(),
                })
                .collect();
            let rules = kads_quota::protect::rules(acct);
            let mut protect: Vec<String> = rules.iter().map(|r| format!("protected {}", r.text)).collect();
            if let Some((start, end, _)) = kads_quota::protect::inside(&rules, now) {
                protect.push(format!(
                    "inside protected hours {} - {}",
                    kads_quota::protect::local_text(&rules, start),
                    kads_quota::protect::local_text(&rules, end)
                ));
            } else if let Some((start, end, _)) = kads_quota::protect::next_interval(&rules, now) {
                protect.push(format!(
                    "next protected hours {} - {}",
                    kads_quota::protect::local_text(&rules, start),
                    kads_quota::protect::local_text(&rules, end)
                ));
            }
            let seven_day = view
                .samples
                .iter()
                .filter(|s| s.account == acct.name && s.window == WindowKind::SevenDay)
                .max_by_key(|s| s.observed_at);
            let weekly_reserve = kads_quota::protect::rate_for(acct, &view.weekly_rates, now)
                .and_then(|rate| kads_quota::protect::reserve_line(acct, &rate, seven_day, now));
            AccountView {
                account: acct.name.clone(),
                enabled: acct.enabled,
                explain: verdict.explain(&acct.name),
                verdict,
                samples: sample_views(set, &view.samples, &acct.name, now),
                blocks,
                protect,
                weekly_reserve,
            }
        })
        .collect();

    if json_out {
        println!("{}", serde_json::to_string_pretty(&accounts)?);
        return Ok(0);
    }
    if accounts.is_empty() {
        println!("no accounts in accounts.toml");
    }
    for a in &accounts {
        let disabled = if a.enabled { "" } else { " (disabled)" };
        println!("{}{disabled}: {}", a.account, a.explain);
        for s in &a.samples {
            println!("  {}", sample_line(s));
        }
        for p in &a.protect {
            println!("  {p}");
        }
        if let Some(r) = &a.weekly_reserve {
            println!("  {r}");
        }
        if a.blocks.is_empty() {
            println!("  blocks: none");
        }
        for b in &a.blocks {
            let window = b.window.map_or_else(String::new, |w| format!(" {}", w.as_str()));
            let until = b.until.map_or_else(|| "no end".to_string(), fmt_local_full);
            println!("  block: {}{window} until {until} ({}; source {})", b.kind, b.reason, b.source);
        }
    }
    Ok(0)
}

fn quota_sample(
    set: &ConfigSet,
    store: &mut Store,
    now: DateTime<Utc>,
    account: &str,
    window: &str,
    pct: f64,
    resets: Option<&str>,
) -> Result<i32> {
    if set.account(account).is_none() {
        eprintln!("no account named '{account}' in accounts.toml");
        return Ok(1);
    }
    let window: WindowKind = match window.parse() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };
    if !pct.is_finite() || pct < 0.0 {
        eprintln!("pct must be a finite number, 0 or more");
        return Ok(1);
    }
    let resets_at = match resets {
        None => None,
        Some(s) => Some(
            DateTime::parse_from_rfc3339(s)
                .map(|t| t.with_timezone(&Utc))
                .with_context(|| format!("--resets '{s}' is not an RFC 3339 time"))?,
        ),
    };
    let sample = QuotaSample {
        account: account.to_string(),
        window,
        used_pct: pct,
        resets_at,
        observed_at: now,
        source: "operator".to_string(),
    };
    let events = apply_sample(store, set, &sample, now)?;
    println!("sample recorded: {account} {} at {pct:.1}%", window.as_str());
    for e in &events {
        println!("  {}", e.summary);
    }
    store.append_event(
        &operator(now, format!("quota sample {account} {} at {pct:.1}%", window.as_str()))
            .account(account)
            .data(json!({ "window": window.as_str(), "used_pct": pct, "resets_at": resets_at })),
    )?;
    Ok(0)
}

fn quota_probe(set: &ConfigSet, store: &mut Store, now: DateTime<Utc>) -> Result<i32> {
    let probes = build_probes(set);
    if probes.is_empty() {
        println!("no probes configured in quotas.toml");
        return Ok(0);
    }
    let mut errors = 0usize;
    let mut applied = 0usize;
    for probe in &probes {
        match probe.probe(now) {
            Ok(samples) => {
                println!("{}: {} sample(s)", probe.name(), samples.len());
                for s in &samples {
                    apply_sample(store, set, s, now)?;
                    applied += 1;
                    println!("  {} {} at {:.1}%", s.account, s.window.as_str(), s.used_pct);
                }
            }
            Err(e) => {
                errors += 1;
                println!("{}: error: {e}", probe.name());
            }
        }
    }
    store.append_event(&operator(now, format!("quota probe: {applied} sample(s) applied, {errors} error(s)")))?;
    Ok(if errors == 0 { 0 } else { 1 })
}

// ---------------------------------------------------------------------------------------------
// account
// ---------------------------------------------------------------------------------------------

pub fn account(ctx: &Ctx, now_arg: Option<&str>, cmd: AccountCmd) -> Result<i32> {
    let (set, store) = open(ctx)?;
    match cmd {
        AccountCmd::List => {
            let rows: Vec<Vec<String>> = set
                .accounts
                .account
                .iter()
                .map(|a| {
                    vec![
                        a.name.clone(),
                        a.provider.clone(),
                        if a.enabled { "yes".into() } else { "no".into() },
                        format!("{:.0}", a.brake_five_hour_pct),
                        a.config_dir.clone(),
                        if a.check_config_dir { "yes".into() } else { "no".into() },
                    ]
                })
                .collect();
            print!("{}", table(&["account", "provider", "enabled", "brake_5h", "config_dir", "check_dir"], &rows));
            Ok(0)
        }
        AccountCmd::Block { account, until, reason } => {
            let now = parse_now(now_arg)?;
            account_block(&set, &store, now, &account, &until, &reason)
        }
        AccountCmd::Unblock { account, kind } => {
            let now = parse_now(now_arg)?;
            account_unblock(&store, now, &account, kind.as_deref())
        }
        AccountCmd::Verify { account } => account_verify(&set, &account),
    }
}

/// `--until` is an RFC 3339 time, or a duration counted forward from now.
fn parse_until(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Ok(t.with_timezone(&Utc));
    }
    let d = parse_duration(text).map_err(|e| anyhow!("bad --until '{text}': not RFC 3339, and {e}"))?;
    now.checked_add_signed(d).ok_or_else(|| anyhow!("--until '{text}' is out of range"))
}

fn account_block(
    set: &ConfigSet,
    store: &Store,
    now: DateTime<Utc>,
    account: &str,
    until: &str,
    reason: &str,
) -> Result<i32> {
    if set.account(account).is_none() {
        eprintln!("no account named '{account}' in accounts.toml");
        return Ok(1);
    }
    let until = parse_until(until, now)?;
    if until <= now {
        eprintln!("--until {} is not after now", until.to_rfc3339());
        return Ok(1);
    }
    store.set_block(&AccountBlock {
        account: account.to_string(),
        kind: BlockKind::Manual,
        window: None,
        until: Some(until),
        reason: reason.to_string(),
        source: OPERATOR.to_string(),
        set_at: now,
    })?;
    println!("blocked {account} (manual) until {}: {reason}", fmt_local_full(until));
    store.append_event(
        &operator(now, format!("account {account} blocked (manual) until {}: {reason}", until.to_rfc3339()))
            .account(account)
            .data(json!({ "kind": "manual", "until": until, "reason": reason })),
    )?;
    Ok(0)
}

fn account_unblock(store: &Store, now: DateTime<Utc>, account: &str, kind: Option<&str>) -> Result<i32> {
    // Without --kind, identity blocks are left alone: they need the profile fixed first.
    let kinds: Vec<BlockKind> = match kind {
        Some(k) => vec![k.parse().map_err(|e: String| anyhow!(e))?],
        None => vec![BlockKind::Limit, BlockKind::Infra, BlockKind::Reserve, BlockKind::Manual],
    };
    let targets: Vec<AccountBlock> = store
        .blocks()?
        .into_iter()
        .filter(|b| b.account == account && kinds.contains(&b.kind))
        .collect();
    if targets.is_empty() {
        let which = kind.map_or_else(|| "limit, infra, reserve or manual".to_string(), str::to_string);
        println!("no {which} block to clear on {account}");
        return Ok(1);
    }
    for b in targets {
        store.clear_block(&b.account, b.kind, b.window)?;
        let window = b.window.map_or_else(String::new, |w| format!(" {}", w.as_str()));
        println!("cleared {} {}{window} block ({})", b.account, b.kind, b.reason);
        store.append_event(
            &operator(now, format!("account {account} unblocked: {} {}{window}", b.kind, b.reason))
                .account(account)
                .data(json!({ "kind": b.kind.as_str(), "window": b.window.map(|w| w.as_str()) })),
        )?;
    }
    Ok(0)
}

/// Runs the same check a session start runs. Starts nothing.
fn account_verify(set: &ConfigSet, account: &str) -> Result<i32> {
    let Some(acct) = set.account(account) else {
        eprintln!("no account named '{account}' in accounts.toml");
        return Ok(1);
    };
    let spec = AccountSpec {
        name: acct.name.clone(),
        config_dir: expand_home(&acct.config_dir),
        allow_default_dir: acct.allow_default_dir,
        check_config_dir: acct.check_config_dir,
        identity_command: acct.identity_command.clone(),
        expect_identity: acct.expect_identity.clone(),
    };
    match check_account(&spec) {
        Ok(proof) => {
            println!(
                "account {} verified: config_dir {} identity {}",
                proof.account,
                proof.config_dir.display(),
                proof.identity.as_deref().unwrap_or("-")
            );
            Ok(0)
        }
        Err(e) => {
            println!("account {account}: MISMATCH: {e}");
            Ok(1)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// autopilot
// ---------------------------------------------------------------------------------------------

pub fn autopilot(ctx: &Ctx, now_arg: Option<&str>, cmd: AutopilotCmd) -> Result<i32> {
    let (set, mut store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    match cmd {
        AutopilotCmd::On => {
            store.kv_delete(AUTOPILOT_OFF)?;
            println!("autopilot on");
            store.append_event(&operator(now, "autopilot switched on"))?;
        }
        AutopilotCmd::Off => {
            store.kv_set(AUTOPILOT_OFF, "true", now)?;
            println!("autopilot off");
            store.append_event(&operator(now, "autopilot switched off"))?;
        }
        AutopilotCmd::Run => {
            let sha = fix_base_sha(&set.repo);
            let oom = kads_train::last_train_oom(&store)?;
            let report = run_autopilot(&mut store, &set, now, &|| sha.clone(), oom)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            store.append_event(&operator(
                now,
                format!(
                    "autopilot run by operator: {} revived, {} requeued, {} alert(s)",
                    report.revived.len(),
                    report.diagnostics_requeued.len(),
                    report.alerts.len()
                ),
            ))?;
        }
    }
    Ok(0)
}

/// `git rev-parse <fix_base>` in the repository. None when the fix base is unset or git fails.
fn fix_base_sha(repo: &RepoFile) -> Option<String> {
    let base = repo.repo.fix_base.trim();
    if base.is_empty() {
        return None;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(&repo.repo.path)
        .args(["rev-parse", base])
        .envs(kads_adapters::gitsafe::ceiling_env(std::path::Path::new(&repo.repo.path)))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

// ---------------------------------------------------------------------------------------------
// worktree gc (D-104)
// ---------------------------------------------------------------------------------------------

pub fn worktree(ctx: &Ctx, now_arg: Option<&str>, cmd: WorktreeCmd) -> Result<i32> {
    let WorktreeCmd::Gc { dry_run, pressure, all, json } = cmd;
    let (set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    if !dry_run && !set.repo.worktree_gc.enabled {
        eprintln!("kads: [worktree_gc] enabled = false in repo.toml; only `kads worktree gc --dry-run` runs");
        return Ok(1);
    }
    let before = disk_free_gb(&set);
    let pressure = pressure || kads_train::worktree_gc::under_pressure(&set, before) || kads_train::worktree_gc::btrfs_pressure(&set);
    let report = kads_train::worktree_gc::run(&store, &set, kads_train::worktree_gc::Opts { now, dry_run, pressure })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let gb = kads_train::worktree_gc::gb;
        let rows: Vec<Vec<String>> = report
            .items
            .iter()
            .filter(|i| all || i.action != kads_train::worktree_gc::Action::Keep)
            .map(|i| {
                vec![
                    i.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    i.units.join(","),
                    i.class.clone(),
                    i.action.as_str().to_string(),
                    if i.bytes > 0 { gb(i.bytes) } else { String::new() },
                    if dry_run { String::new() } else { i.outcome.clone() },
                    i.reason.clone(),
                ]
            })
            .collect();
        println!("worktree root {}", report.root.display());
        if !rows.is_empty() {
            print!("{}", table(&["DIR", "UNITS", "CLASS", "ACTION", "SIZE", "OUTCOME", "REASON"], &rows));
        }
        if let Some(runs) = report.runs.as_ref().filter(|r| !r.items.is_empty()) {
            let rows: Vec<Vec<String>> = runs
                .items
                .iter()
                .map(|i| {
                    vec![
                        i.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        i.unit.clone(),
                        i.status.clone(),
                        i.files.to_string(),
                        gb(i.bytes),
                        i.outcome.clone(),
                    ]
                })
                .collect();
            println!("run folders {} (final units, older than {} d)", runs.root.display(), runs.keep_days);
            print!("{}", table(&["RUN", "UNIT", "STATUS", "FILES", "SIZE", "OUTCOME"], &rows));
        }
        if let Some(trees) = report.repair_trees.as_ref().filter(|t| t.items.iter().any(|i| all || i.action != "keep")) {
            let rows: Vec<Vec<String>> = trees
                .items
                .iter()
                .filter(|i| all || i.action != "keep")
                .map(|i| {
                    vec![
                        i.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        i.action.clone(),
                        if i.bytes > 0 { gb(i.bytes) } else { String::new() },
                        i.outcome.clone(),
                        i.reason.clone(),
                    ]
                })
                .collect();
            println!("repair trees {} (idle over {} h)", trees.root.display(), trees.keep_hours);
            print!("{}", table(&["TREE", "ACTION", "SIZE", "OUTCOME", "REASON"], &rows));
        }
        let fmt = |v: Option<f64>| v.map_or_else(|| "?".to_string(), |g| format!("{g:.1} GB"));
        println!("{}; free disk {} -> {}", report.summary(), fmt(before), fmt(disk_free_gb(&set)));
    }
    if !dry_run {
        store.append_event(&operator(now, format!("worktree gc by operator: {}", report.summary())))?;
    }
    let runs_failed = report.runs.as_ref().is_some_and(|r| r.items.iter().any(|i| i.outcome.starts_with("failed")))
        || report.repair_trees.as_ref().is_some_and(|t| t.items.iter().any(|i| i.outcome.starts_with("failed")));
    Ok(i32::from(runs_failed || report.items.iter().any(|i| i.outcome.starts_with("failed"))))
}

// ---------------------------------------------------------------------------------------------
// train
// ---------------------------------------------------------------------------------------------

/// Free disk at `repo.resources.disk_path`, or the repository path when that is unset.
fn disk_free_gb(set: &ConfigSet) -> Option<f64> {
    let res = &set.repo.resources;
    let root = if res.disk_path.is_empty() { set.repo.repo.path.as_str() } else { res.disk_path.as_str() };
    free_disk_gb(Path::new(root))
}

pub fn train(ctx: &Ctx, now_arg: Option<&str>, cmd: TrainCmd) -> Result<i32> {
    match cmd {
        TrainCmd::Run { dry_run, force } => train_run(ctx, now_arg, dry_run, force),
        TrainCmd::Sweep { train, kind, status } => {
            let (set, store) = open(ctx)?;
            let now = parse_now(now_arg)?;
            if let Err(e) = kads_train::sweep::record_manual(&store, &set.policy.sweep_gate, &train, &kind, &status, now) {
                eprintln!("kads: {e:#}");
                return Ok(1);
            }
            store.append_event(&operator(now, format!("terra sweep {kind} for {train} recorded {status}")))?;
            println!("recorded sweep {kind} for {train}: {status}");
            Ok(0)
        }
        TrainCmd::Repairs => train_repairs(ctx),
        TrainCmd::RepairQueue { base, train, source_head, worktree, spec } => {
            let (set, mut store) = open(ctx)?;
            let now = parse_now(now_arg)?;
            let text = std::fs::read_to_string(&spec).with_context(|| format!("reading {}", spec.display()))?;
            let value: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", spec.display()))?;
            let cfg = &set.repo.repair;
            let logs = ctx.home.join(&set.repo.paths.state_dir).join(&set.repo.paths.runs_dir).join("repairs");
            let site = kads_train::repair::CheckSite {
                wt: &worktree,
                repo: Path::new(&set.repo.repo.path),
                instance: &set.dir,
                logs: &logs,
            };
            let runner = match kads_train::repair::check_runner(cfg, &set.sandboxes.sandbox, site) {
                Ok(runner) => runner,
                Err(e) => {
                    eprintln!("kads: {e:#}");
                    return Ok(1);
                }
            };
            let job = Job { base: base.clone(), train };
            let at = kads_train::repair::Attempt { job: &job, wt: &worktree, source_head: &source_head, logs: &logs };
            match kads_train::repair::queue(&mut store, cfg, runner.as_ref(), at, &value, now) {
                Ok(row) => {
                    store.append_event(&operator(now, format!("train repair {} queued for {base}", row.id)))?;
                    println!("queued {} on {} (commit {}, branch {}, {})", row.id, row.base_name, row.commit, row.branch, row.status);
                    // stream/train: a repair waiting for review gets its review unit now.
                    match kads_train::review::request(&mut store, &set, &row, now) {
                        Ok(Some(id)) => println!("review {id} queued"),
                        Ok(None) => {}
                        Err(e) => eprintln!("kads: the review could not be queued yet (the train-watch job retries): {e:#}"),
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("kads: {e:#}");
                    Ok(1)
                }
            }
        }
        TrainCmd::RepairCheckout { rev } => {
            let (set, _store) = open(ctx)?;
            match kads_train::repair::checkout(&set.repo.repair, Path::new(&set.repo.repo.path), &rev) {
                Ok(path) => {
                    println!("{}", path.display());
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("kads: {e:#}");
                    Ok(1)
                }
            }
        }
        TrainCmd::SweepRun { train, kind, argv } => {
            let (set, store) = open(ctx)?;
            let now = parse_now(now_arg)?;
            match kads_train::sweep::sweep_run(&store, &set.policy.sweep_gate, &train, &kind, &argv, now) {
                Ok(code) => {
                    store.append_event(&operator(now, format!("terra sweep {kind} for {train} exited {code}")))?;
                    println!("sweep {kind} for {train} exited {code}");
                    Ok(code)
                }
                Err(e) => {
                    eprintln!("kads: {e:#}");
                    Ok(1)
                }
            }
        }
    }
}

/// `kads train repairs`: every repair row, oldest first. Read-only.
fn train_repairs(ctx: &Ctx) -> Result<i32> {
    let (_set, store) = open(ctx)?;
    let rows = store.repairs(None)?;
    if rows.is_empty() {
        println!("no verified repairs recorded");
        return Ok(0);
    }
    for r in rows {
        let short: String = r.commit.chars().take(12).collect();
        let note = r.superseded_by.as_deref().map(|id| format!(" (superseded by {id})")).unwrap_or_default();
        println!("{}  {:<10} {}  {}  {}{}", r.id, r.status, r.base_name, short, r.summary, note);
    }
    Ok(0)
}

fn train_run(ctx: &Ctx, now_arg: Option<&str>, dry_run: bool, force: bool) -> Result<i32> {
    let (set, mut store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let verdict = run_train(TrainCtx {
        repo: &set.repo,
        store: &mut store,
        now,
        force,
        dry_run,
        disk_free_gb: disk_free_gb(&set),
        cfg: Some(&set),
        sweep: Some(&set.policy.sweep_gate),
    })?;
    println!("{}", serde_json::to_string_pretty(&verdict)?);
    if dry_run {
        for line in kads_train::train::take_dry_run_report() {
            println!("{line}");
        }
    }
    if !dry_run {
        let flags = if force { " (forced)" } else { "" };
        store.append_event(&operator(now, format!("train run by operator{flags}: {}", verdict.label())))?;
    }
    Ok(match &verdict {
        TrainVerdict::Failed { .. } | TrainVerdict::Aborted { .. } => 1,
        _ => 0,
    })
}

/// Explains the merge train. Read-only. A CI policy counts as active only when it is in force now.
pub fn why_train(ctx: &Ctx, now_arg: Option<&str>) -> Result<i32> {
    let (set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let world = kads_train::sweep::dispatch_world(&set, &store, now, kads_dispatch::Resources::default())?;
    let active = kads_train::ci::policy_active(&set, &world);
    let text = kads_train::why_train(&store, &set.repo, &set.policy, &active, now);
    println!("{}", text.trim_end());
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// stage
// ---------------------------------------------------------------------------------------------

pub fn stage(ctx: &Ctx, now_arg: Option<&str>, cmd: StageCmd) -> Result<i32> {
    let (set, store) = open(ctx)?;
    match cmd {
        StageCmd::List => stage_list(&set, &store),
        StageCmd::Run { name } => stage_run(ctx, now_arg, &set, &store, &name),
    }
}

fn stage_list(set: &ConfigSet, store: &Store) -> Result<i32> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for s in &set.stages.stage {
        let last_run = store.kv_get(&format!("stage.{}.last_run", s.name))?.unwrap_or_else(|| "-".into());
        let last_error = store.kv_get(&format!("stage.{}.last_error", s.name))?.unwrap_or_else(|| "-".into());
        rows.push(vec![
            s.name.clone(),
            s.kind.clone(),
            if s.enabled { "yes".into() } else { "no".into() },
            s.schedule.clone(),
            last_run,
            last_error,
        ]);
    }
    if rows.is_empty() {
        println!("no stages in stages.toml");
        return Ok(0);
    }
    print!("{}", table(&["stage", "kind", "enabled", "schedule", "last_run", "last_error"], &rows));
    Ok(0)
}

fn stage_run(ctx: &Ctx, now_arg: Option<&str>, set: &ConfigSet, store: &Store, name: &str) -> Result<i32> {
    let now = parse_now(now_arg)?;
    let Some(cfg) = set.stages.stage.iter().find(|s| s.name == name) else {
        eprintln!("no stage named '{name}' in stages.toml");
        return Ok(1);
    };
    let registry = default_registry(&ctx.db_path(set));
    let log_dir = ctx.home.join(&set.repo.paths.state_dir).join("logs").join("stages");
    std::fs::create_dir_all(&log_dir).with_context(|| format!("cannot create {}", log_dir.display()))?;
    let quota = QuotaView::load(store)?;
    let account_ok = |account: &str| -> Result<(), String> {
        let verdict = admit(set, &quota, account, false, now);
        if verdict.is_ok() {
            Ok(())
        } else {
            Err(verdict.explain(account))
        }
    };
    let run = run_stage(cfg, store, &registry, &log_dir, &account_ok, now)?;
    println!("stage {name}: {} - {}", if run.ok { "ok" } else { "not ok" }, run.summary);
    if let Some(failure) = &run.failure {
        println!("failure: {failure}");
    }
    store.append_event(
        &operator(now, format!("stage run by operator: {name} {}", if run.ok { "ok" } else { "not ok" }))
            .data(json!({ "summary": run.summary, "failure": run.failure })),
    )?;
    Ok(if run.ok { 0 } else { 1 })
}

// ---------------------------------------------------------------------------------------------
// notify
// ---------------------------------------------------------------------------------------------

pub fn notify(ctx: &Ctx, now_arg: Option<&str>, check: bool, text: Option<&str>) -> Result<i32> {
    if !check {
        eprintln!("notify: pass --check to send one test line through the notify command");
        return Ok(1);
    }
    let set = ctx.load_config()?;
    let Some((prog, args)) = set.policy.notify.command.split_first() else {
        println!("no notify command configured");
        return Ok(1);
    };
    let now = parse_now(now_arg)?;
    let text = text.unwrap_or("kads notify test");
    let status = Command::new(prog)
        .args(args)
        .arg(text)
        .status()
        .with_context(|| format!("cannot start notify command {prog}"))?;
    let rc = status.code();
    println!("notify command rc={}", rc.map_or_else(|| "none (killed by a signal)".to_string(), |c| c.to_string()));
    let store = ctx.open_store(&set)?;
    store.append_event(&operator(now, format!("notify check sent: rc {rc:?}")).data(json!({ "rc": rc })))?;
    Ok(if rc == Some(0) { 0 } else { 1 })
}

// ---------------------------------------------------------------------------------------------
// unit
// ---------------------------------------------------------------------------------------------

/// The fields of `unit add`, borrowed from the parsed command line.
pub struct NewUnit<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub tier: Option<&'a str>,
    pub pct: Option<f64>,
    pub priority: i64,
    pub urgent: bool,
}

/// `kads queue rerank [--all|--stop|--status]` (stream/rest): record or withdraw the request the
/// `clef-pass` job's re-rank sweep reads, then print the progress.
pub fn queue(ctx: &Ctx, now_arg: Option<&str>, cmd: QueueCmd) -> Result<i32> {
    let QueueCmd::Rerank { all, stop, status, run_now } = cmd;
    let (set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    use kads_job::intake;
    if stop {
        let had = store.kv_get(intake::RERANK_KEY)?.is_some();
        store.kv_delete(intake::RERANK_KEY)?;
        println!("{}", if had { "re-rank request withdrawn" } else { "no re-rank request was recorded" });
    } else if !status {
        intake::request_rerank(&store, all, now)?;
        store.append_event(
            &EventRecord::new(
                EventKind::Operator,
                "operator",
                format!("queue rerank requested{}", if all { " (--all: ranked units too)" } else { "" }),
            )
            .at(now),
        )?;
        println!("re-rank requested{}; the clef-pass job ranks {} unit(s) per run", if all { " (all units, ranked ones too)" } else { "" }, set.policy.intake.rerank_batch);
        if run_now {
            let t = std::time::Instant::now();
            let r = intake::Intake::new(&set).clef_pass_report(&store, now)?;
            println!(
                "ran one clef-pass in {:.1} s: {} ranked ({} by the sweep), {} ms per rank, duplicates {:?}{}",
                t.elapsed().as_secs_f64(),
                r.ranked,
                r.swept,
                r.ms_per_call.map_or_else(|| "-".to_string(), |ms| format!("{ms:.0}")),
                r.duplicates,
                r.stopped.as_deref().map(|w| format!("; stopped: {w}")).unwrap_or_default()
            );
        }
    }
    let request = intake::rerank_request(&store)?;
    let (done, total) = intake::rank_progress(&store.list_units()?, request.as_ref());
    let on = intake::sweep_on(&set.policy, request.as_ref());
    println!(
        "Clef ranked {done} of {total} open unit(s) on scale {}; sweep {}",
        intake::CLEF_SCALE,
        if on { "on" } else { "off ([intake].backfill false, split queue, no request)" }
    );
    if let Some(text) = store.kv_get(intake::RERANK_PROGRESS_KEY)? {
        println!("last clef-pass: {text}");
    }
    if set.schedule.job.iter().all(|j| j.task != "clef-pass" || !j.enabled) {
        println!("note: no enabled schedule job runs task clef-pass; nothing ranks until one does");
    }
    Ok(0)
}

pub fn unit(ctx: &Ctx, now_arg: Option<&str>, cmd: UnitCmd) -> Result<i32> {
    match cmd {
        UnitCmd::Add { id, kind, title, tier, pct, priority, urgent } => unit_add(
            ctx,
            now_arg,
            &NewUnit { id: &id, kind: &kind, title: &title, tier: tier.as_deref(), pct, priority, urgent },
        ),
        UnitCmd::List { status, lane, json } => unit_list(ctx, status.as_deref(), lane.as_deref(), json),
        UnitCmd::Show { id } => {
            dispatch_cmds::why(ctx, now_arg, &WhyOpts { unit: Some(id), ..Default::default() })
        }
        UnitCmd::SetStatus { id, status, reason } => unit_set_status(ctx, now_arg, &id, &status, &reason),
        UnitCmd::Move { id, step, state, reason } => {
            crate::pipeline_cmds::unit_move(ctx, now_arg, &id, &step, &state, &reason)
        }
    }
}

fn unit_add(ctx: &Ctx, now_arg: Option<&str>, new: &NewUnit<'_>) -> Result<i32> {
    let (set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    if new.id.is_empty() || new.id.chars().any(char::is_whitespace) {
        eprintln!("unit id must be non-empty and contain no spaces");
        return Ok(1);
    }
    let kind: UnitKind = match new.kind.parse() {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };
    if let Some(t) = new.tier {
        if set.tier(t).is_none() {
            eprintln!("no tier named '{t}' in tiers.toml");
            return Ok(1);
        }
    }
    if store.get_unit(new.id)?.is_some() {
        eprintln!("unit {} already exists", new.id);
        return Ok(1);
    }
    if let Some(p) = new.pct {
        if !p.is_finite() {
            eprintln!("pct must be a finite number");
            return Ok(1);
        }
    }
    let mut unit = Unit::new(new.id, kind, new.title, now);
    unit.tier = new.tier.map(str::to_string);
    unit.pct = new.pct;
    unit.priority = new.priority;
    unit.urgent = new.urgent;
    unit.data = json!({ "source": "operator" });
    // D-89: an operator's unit passes intake too; a duplicate is kept dropped and reported.
    let admitted = kads_job::intake::Intake::new(&set).admit(&store, unit.clone(), kads_job::intake::Source::Operator, None, now)?;
    if let kads_job::intake::Admission::Duplicate { of, why, .. } = &admitted {
        println!("unit {} is a duplicate of {of} ({why}); kept as dropped, not queued", unit.id);
        return Ok(0);
    }
    println!("added unit {} ({kind}, {}): {}", unit.id, unit.status, unit.title);
    store.append_event(&operator(now, format!("unit added: {} ({kind}) {}", unit.id, unit.title)).unit(&unit.id))?;
    Ok(0)
}

fn unit_list(ctx: &Ctx, status: Option<&str>, lane: Option<&str>, json_out: bool) -> Result<i32> {
    let (set, store) = open(ctx)?;
    let status: Option<UnitStatus> = match status {
        None => None,
        Some(s) => match s.parse() {
            Ok(st) => Some(st),
            Err(e) => {
                eprintln!("{e}");
                return Ok(1);
            }
        },
    };
    let units: Vec<Unit> = store
        .list_units()?
        .into_iter()
        .filter(|u| match status {
            None => true,
            Some(s) => u.status == s,
        })
        .filter(|u| match lane {
            None => true,
            Some(l) => u.lane.as_deref() == Some(l),
        })
        .collect();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&units)?);
        return Ok(0);
    }
    if units.is_empty() {
        println!("no units match");
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = units
        .iter()
        .map(|u| {
            vec![
                u.id.clone(),
                u.kind.to_string(),
                crate::dispatch_cmds::unit_status_cell(&set, u),
                u.tier.clone().unwrap_or_else(|| "-".into()),
                u.pct.map_or_else(|| "-".into(), |p| format!("{p:.2}")),
                u.priority.to_string(),
                u.title.clone(),
            ]
        })
        .collect();
    print!("{}", table(&["id", "kind", "status", "tier", "pct", "priority", "title"], &rows));
    Ok(0)
}

fn unit_set_status(ctx: &Ctx, now_arg: Option<&str>, id: &str, status: &str, reason: &str) -> Result<i32> {
    let (_set, mut store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let new_status: UnitStatus = match status.parse() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };
    let Some(unit) = store.get_unit(id)? else {
        eprintln!("no unit named '{id}' in the store");
        return Ok(1);
    };
    let old = unit.status;
    store.set_status(id, new_status, reason, OPERATOR, now)?;
    println!("unit {id}: {old} -> {new_status} ({reason})");
    store.append_event(
        &operator(now, format!("unit {id} set to {new_status} by operator: {reason}"))
            .unit(id)
            .data(json!({ "from": old.as_str(), "to": new_status.as_str(), "reason": reason })),
    )?;
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// bench, digest, backup
// ---------------------------------------------------------------------------------------------

pub fn bench(ctx: &Ctx, now_arg: Option<&str>, since: Option<&str>, markdown: bool) -> Result<i32> {
    let (_set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let since = since.map(|s| parse_when(s, now)).transpose()?;
    let report = kads_stages::compute_benchmark(&store, since)?;
    if markdown {
        print!("{}", kads_stages::benchmark_markdown(&report));
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(0)
}

pub fn digest(ctx: &Ctx, now_arg: Option<&str>, since: Option<&str>, weekly: bool) -> Result<i32> {
    let (_set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let default = if weekly { "7d" } else { "1d" };
    let from = parse_when(since.unwrap_or(default), now)?;
    print!("{}", kads_stages::digest(&store, from, now, weekly)?);
    Ok(0)
}

pub fn backup(ctx: &Ctx, now_arg: Option<&str>, out_dir: &Path) -> Result<i32> {
    let (_set, store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let report = match kads_train::backup(&store, out_dir, now) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e:#}");
            return Ok(1);
        }
    };
    println!("snapshot {}", report.dir.display());
    for f in &report.files {
        println!("  {}", f.display());
    }
    println!(
        "trains {} members {} accepted {} events {}",
        report.trains, report.members, report.accepted, report.events
    );
    store.append_event(
        &operator(now, format!("backup written to {}", report.dir.display()))
            .data(json!({ "dir": report.dir, "events": report.events, "accepted": report.accepted })),
    )?;
    Ok(0)
}

#[cfg(test)]
mod account_wall_tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use kads_core::config::from_sources;

    use super::*;

    fn config(lanes: &str) -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
        sources.insert(
            "providers.toml".to_string(),
            "[[provider]]\nname = \"anthropic\"\nadapter = \"claude\"\nsandbox = \"cs\"\n\n[[model]]\nid = \"claude-a\"\nprovider = \"anthropic\"\n".to_string(),
        );
        sources.insert("sandboxes.toml".to_string(), "[[sandbox]]\nname = \"cs\"\nbackend = \"bwrap\"\nlimits = { wall = \"3h\" }\n".to_string());
        sources.insert(
            "accounts.toml".to_string(),
            "[[account]]\nname = \"personal\"\nprovider = \"anthropic\"\n\n[[account]]\nname = \"work\"\nprovider = \"anthropic\"\n\n\
[[failover]]\nfrom = \"personal\"\nto = \"work\"\n"
                .to_string(),
        );
        sources.insert("lanes.toml".to_string(), lanes.to_string());
        from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    /// D-131 (workguard2): `kads quota show` judges an account with the real wall of the lanes that
    /// can start on it (here a personal lane failing over to work: 3h), not an assumed 5h.
    #[test]
    fn the_wall_is_the_shortest_enabled_lane_wall_that_can_reach_the_account() {
        let lane = |name: &str, enabled: bool| {
            format!("[[lane]]\nname = \"{name}\"\nrole = \"fix\"\nkind = \"any\"\nenabled = {enabled}\nrunner = {{ model = \"claude-a\" }}\naccount = \"personal\"\n")
        };
        let set = config(&lane("L", true));
        assert_eq!(account_wall(&set, "work"), Duration::hours(3));
        assert_eq!(account_wall(&set, "personal"), Duration::hours(3));
        let set = config(&lane("L", false));
        assert_eq!(account_wall(&set, "work"), Duration::hours(5));
    }
}
