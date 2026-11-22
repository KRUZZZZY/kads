//! `kads doctor`: health rules over the config and the store. Each rule yields findings, each
//! `bad`, `warn` or `info`, with the fix that clears it. Exit 1 when any finding is bad. Read-only.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use kads_core::config::policy::{CiCfg, ReviewCfg};
use kads_core::config::providers::ModelCfg;
use kads_core::config::quotas::{QuotaDefaults, ReserveCfg};
use kads_core::config::repo::{Commands, Paths, Product, RepoSection, Rules, TrainCfg};
use kads_core::config::stages::StageNeeds;
use kads_core::config::validate::runner_models;
use kads_core::config::{ConfigSet, RoleKind};
use kads_core::model::{BlockKind, LaneRole, OnStale, UnitStatus, WindowKind};
use kads_core::records::{issue_id, Unit};
use kads_core::timeutil::fmt_duration;
use kads_quota::QuotaView;
use kads_store::Store;
use kads_train::doctor::PENDING_KEY;
use serde::Serialize;

use crate::ctx::Ctx;
use crate::dispatch_cmds::{parse_now, tick};
use crate::supervisor::is_kads_run;

/// What the supervisor pid file says (REL-b). `Alive` names a live `kads run`; `Stale` is a file
/// that names no such process (the text is the pid as written, or "unreadable").
enum PidFile {
    Absent,
    Alive,
    Stale(String),
}

fn pid_file_state(path: &Path) -> PidFile {
    let Ok(text) = fs::read_to_string(path) else {
        return PidFile::Absent;
    };
    match text.trim().parse::<u32>() {
        Ok(pid) if is_kads_run(pid) => PidFile::Alive,
        Ok(pid) => PidFile::Stale(format!("pid {pid}")),
        Err(_) => PidFile::Stale("unreadable pid".to_string()),
    }
}

/// Ordered most severe first, so a sort by severity lists the bad findings first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Bad,
    Warn,
    Info,
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Severity::Bad => "bad",
            Severity::Warn => "warn",
            Severity::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub rule: &'static str,
    pub message: String,
    pub fix: String,
}

pub(crate) fn finding(severity: Severity, rule: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Finding {
    Finding { severity, rule, message: message.into(), fix: fix.into() }
}

pub fn run(ctx: &Ctx, now_arg: Option<&str>, json: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let pid_path = ctx.home.join(&set.repo.paths.state_dir).join(crate::supervisor::PID_FILE);
    let pid = pid_file_state(&pid_path);
    let mut findings = collect(&set, &store, now, matches!(pid, PidFile::Alive))?;
    // D-86: the live configuration, written as a flow and searched exhaustively.
    let (live, notes) = kads_core::prove::derive(&set);
    match kads_core::prove::Model::compile(&live) {
        Ok(model) => {
            let report = kads_core::prove::check(&model);
            let stuck: Vec<&kads_core::prove::Finding> =
                report.findings.iter().filter(|f| !matches!(f.check.as_str(), "dead-rule" | "dead-state")).collect();
            if !stuck.is_empty() || !notes.is_empty() {
                let mut lines: Vec<String> = notes.clone();
                lines.extend(stuck.iter().map(|f| format!("{} [{}]: {}", f.law, f.check, f.message)));
                findings.push(finding(
                    Severity::Warn,
                    "flow-proof",
                    format!("the rules as configured cannot always finish work: {}", lines.join("; ")),
                    "run `kads prove` for the shortest run that shows it",
                ));
            }
        }
        Err(errs) => findings.push(finding(
            Severity::Warn,
            "flow-proof",
            format!("the live configuration could not be written as a flow: {}", errs.join("; ")),
            "run `kads prove --show`",
        )),
    }
    if let PidFile::Stale(text) = &pid {
        findings.push(finding(
            Severity::Warn,
            "pid-file",
            format!(
                "stale pid file {}: {text} is not a running kads run; the supervisor is not running",
                pid_path.display()
            ),
            "start the supervisor with `kads run`, or delete the stale pid file",
        ));
    }
    // Stable sort: within one severity, findings keep the order the rules produced them in.
    findings.sort_by_key(|f| f.severity);
    if json {
        println!("{}", serde_json::to_string_pretty(&findings)?);
    } else {
        print_text(&findings);
    }
    Ok(if findings.iter().any(|f| f.severity == Severity::Bad) { 1 } else { 0 })
}

fn print_text(findings: &[Finding]) {
    if findings.is_empty() {
        println!("doctor: no findings");
        return;
    }
    let count = |s: Severity| findings.iter().filter(|f| f.severity == s).count();
    println!(
        "doctor: {} finding(s): {} bad, {} warn, {} info",
        findings.len(),
        count(Severity::Bad),
        count(Severity::Warn),
        count(Severity::Info)
    );
    for f in findings {
        println!("[{}] {}: {}", f.severity.label(), f.rule, f.message);
        println!("      fix: {}", f.fix);
    }
}

/// Every rule, in order. Each rule reads only; `tick` reads the live resources the dispatcher
/// reads. `supervisor_pid_file` says whether a live supervisor runs (its pid file names a live
/// `kads run`; the doctor job inside a running supervisor passes `true`): then a supervisor that is
/// not ticking is a bad finding.
pub fn collect(
    set: &ConfigSet,
    store: &Store,
    now: DateTime<Utc>,
    supervisor_pid_file: bool,
) -> Result<Vec<Finding>> {
    let view = QuotaView::load(store)?;
    let mut out = Vec::new();
    out.extend(config_rule(set));
    out.extend(stage_graph_rule(set));
    out.extend(limit_clearing_rule(set, &view, now));
    out.extend(brake_window_rule(set));
    out.extend(stale_quota_rule(set, &view, now));
    out.extend(policy_rules(set, now));
    out.extend(checkpoint_rule(set));
    out.extend(identity_rule(&view));
    out.extend(pending_doctor_rule(store)?);
    out.extend(dependency_rule(store)?);
    // D-118 / D-119: every unit has a way out, and every review has an eligible reviewer.
    out.extend(crate::stuck::no_exit_rule(store)?);
    out.extend(crate::stuck::stuck_rule(store, now)?);
    out.extend(crate::stuck::in_base_rule(store, set));
    out.extend(crate::review_cover::rule(set, &store.list_units()?));
    out.extend(lane_ready_rule(set, store, now)?);
    out.extend(slot_group_rule(set));
    out.extend(per_lane_caps_rule(set));
    out.extend(lane_account_rule(set));
    out.extend(unverified_provider_rule(set));
    out.extend(unread_rule(set));
    out.extend(sandbox_rule(set));
    out.extend(heartbeat_rule(set, store, now, supervisor_pid_file)?);
    out.extend(expired_rules(&view, store, now)?);
    out.extend(lane_idle_rule(set, store, now)?);
    Ok(out)
}

/// Rule `heartbeat` (D-45). A stale tick while a supervisor pid file exists is bad: the supervisor
/// is not ticking. Any other stale beat is a warning, and so is a tick stale without a pid file.
/// A beat that has never happened is not stale.
fn heartbeat_rule(
    set: &ConfigSet,
    store: &Store,
    now: DateTime<Utc>,
    supervisor_pid_file: bool,
) -> Result<Vec<Finding>> {
    let beats = kads_ui::heartbeat(store, now, &set.policy.reliability)?;
    let mut out = Vec::new();
    for (name, beat) in beats.named() {
        if name == "tick" && supervisor_pid_file && (beat.at.is_none() || beat.stale) {
            let last = match beat.at {
                Some(_) => format!("last tick {} (limit {})", beat.age_text(), fmt_duration(beat.limit)),
                None => "no tick recorded".to_string(),
            };
            out.push(finding(
                Severity::Bad,
                "heartbeat",
                format!("supervisor not ticking: a supervisor pid file exists but {last}"),
                "check that the supervisor process is alive with `kads status`; restart it with `kads run` if it is not",
            ));
        } else if beat.stale {
            out.push(finding(
                Severity::Warn,
                "heartbeat",
                format!("heartbeat {name} is stale: last {} (limit {})", beat.age_text(), fmt_duration(beat.limit)),
                heartbeat_fix(name),
            ));
        }
    }
    Ok(out)
}

fn heartbeat_fix(name: &str) -> &'static str {
    match name {
        "tick" => "start the supervisor with `kads run`; a tick is written at every cycle",
        "session" => "check the dispatch lanes with `kads why`; sessions start only when a lane can take a unit",
        "accept" => "check the review lanes with `kads why`; an accept needs a review that finishes",
        "train" => "check the merge train job in schedule.toml and `kads log --kind train`",
        _ => "check the quota probe: `kads quota probe`, or the quota-probe job in schedule.toml",
    }
}

/// Rule `expired`: a block or rest whose `until` has passed but is still stored, and a held unit
/// whose `data.hold_until` has passed. The dispatcher ignores each of them; the rule catches a
/// regression in whatever should have cleared them.
fn expired_rules(view: &QuotaView, store: &Store, now: DateTime<Utc>) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for b in view.blocks.iter().filter(|b| b.until.is_some_and(|u| u < now)) {
        let until = b.until.map_or_else(String::new, |u| u.to_rfc3339());
        out.push(finding(
            Severity::Warn,
            "expired",
            format!("expired block still present: {} {} until {until}", b.account, b.kind.as_str()),
            format!("run `kads account unblock {} --kind {}`; REL-b clears expired blocks on its own", b.account, b.kind.as_str()),
        ));
    }
    for r in store.rests()?.iter().filter(|r| r.until < now) {
        out.push(finding(
            Severity::Warn,
            "expired",
            format!("expired rest still present: {} until {}", r.target, r.until.to_rfc3339()),
            "the dispatcher ignores it; REL-b clears expired rests on its own",
        ));
    }
    for u in store.list_units()?.iter().filter(|u| u.status == UnitStatus::Held) {
        let Some(until) = u.data.get("hold_until").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Ok(until) = DateTime::parse_from_rfc3339(until).map(|t| t.with_timezone(&Utc)) else {
            continue;
        };
        if until < now {
            out.push(finding(
                Severity::Warn,
                "expired",
                format!("unit {} is held past its hold_until {}", u.id, until.to_rfc3339()),
                format!("release it with `kads unit set-status {} queued --reason \"hold expired\"`, or extend data.hold_until", u.id),
            ));
        }
    }
    Ok(out)
}

/// Rule `lane-idle`: an enabled lane with no session start in `[reliability].lane_idle_days`, or
/// none on record. Info only.
fn lane_idle_rule(set: &ConfigSet, store: &Store, now: DateTime<Utc>) -> Result<Vec<Finding>> {
    let days = set.policy.reliability.lane_idle_days as i64;
    let mut out = Vec::new();
    for lane in set.lanes.lane.iter().filter(|l| l.enabled) {
        match store.last_session_start(Some(&lane.name))? {
            None => out.push(finding(
                Severity::Info,
                "lane-idle",
                format!("lane {} has no session on record", lane.name),
                "check that its units and gates let it start: `kads why <LANE>`",
            )),
            Some(last) if (now - last).num_days() >= days => out.push(finding(
                Severity::Info,
                "lane-idle",
                format!("lane {} has started nothing for {} days", lane.name, (now - last).num_days()),
                "check that its units and gates let it start: `kads why <LANE>`",
            )),
            Some(_) => {}
        }
    }
    Ok(out)
}

/// Rule `sandbox`: an agent that runs with backend `none` and is not marked `unsandboxed` is bad;
/// one that is marked is a warning that names the agent and its note. Profiles whose settings the
/// backend cannot enforce (an allowlist with bwrap, landlock, which is deferred) and bwrap missing
/// while a profile needs it are warnings.
fn sandbox_rule(set: &ConfigSet) -> Vec<Finding> {
    let mut out = Vec::new();
    for agent in &set.agents.agent {
        let Some(sb) = agent.sandbox.as_deref().and_then(|n| set.sandbox(n)) else { continue };
        if sb.backend != "none" {
            continue;
        }
        if agent.unsandboxed {
            let note = agent.note.trim();
            let note = if note.is_empty() { "no note given" } else { note };
            out.push(finding(
                Severity::Warn,
                "sandbox",
                format!("agent {} runs unsandboxed (sandbox {} has backend none): {note}", agent.name, sb.name),
                "give the agent a bwrap or haiku-exec profile where one fits, and keep the note current",
            ));
        } else {
            out.push(finding(
                Severity::Bad,
                "sandbox",
                format!("agent {} uses sandbox {} with backend none and is not marked unsandboxed", agent.name, sb.name),
                "set backend = \"bwrap\" (or haiku-exec) on the profile, or set unsandboxed = true on the agent with a note",
            ));
        }
    }
    for sb in &set.sandboxes.sandbox {
        if sb.backend == "bwrap" && sb.net.starts_with("allowlist:") {
            out.push(finding(
                Severity::Warn,
                "sandbox",
                format!("sandbox {} allowlists {} but bwrap cannot enforce an allowlist: network is allowed", sb.name, sb.net),
                "use net = \"deny\" or \"allow\"; the allowlist is recorded only (D-41)",
            ));
        }
        if sb.backend == "landlock" {
            out.push(finding(
                Severity::Warn,
                "sandbox",
                format!("sandbox {} uses the landlock backend, which is deferred (D-35): sessions under it are held", sb.name),
                "use backend = \"bwrap\" or \"haiku-exec\"",
            ));
        }
    }
    if set.sandboxes.sandbox.iter().any(|s| s.backend == "bwrap") {
        if let Err(e) = kads_adapters::sandbox::bwrap_check() {
            out.push(finding(
                Severity::Warn,
                "sandbox",
                format!("bwrap is not usable ({e}) but a sandbox profile uses it: sessions under it are held"),
                "install bubblewrap and enable unprivileged user namespaces, then run `kads sandbox test <profile>`",
            ));
        }
    }
    out
}

/// Rule `unread-keys`: one info finding listing the keys that the CONFIG.md appendix marks as
/// parsed but not read, when the live config sets any of them away from its default.
fn unread_rule(set: &ConfigSet) -> Vec<Finding> {
    let keys = unread_settings(set);
    if keys.is_empty() {
        return Vec::new();
    }
    vec![finding(
        Severity::Info,
        "unread-keys",
        format!(
            "{} config keys are parsed but not acted on yet (see CONFIG.md appendix): {}",
            keys.len(),
            keys.join(", ")
        ),
        "remove the key, or leave it at its default until the CONFIG.md appendix no longer lists it",
    )]
}

/// The appendix keys (CONFIG.md notation) that the live config sets to a non-default value. Each
/// value is compared with the default of its struct, or with the serde default where the struct has
/// no `Default` impl. Keys that code reads are not here; they are not in the appendix either.
fn unread_settings(set: &ConfigSet) -> Vec<&'static str> {
    let mut hit: BTreeSet<&'static str> = BTreeSet::new();
    let mut mark = |changed: bool, label: &'static str| {
        if changed {
            hit.insert(label);
        }
    };
    let repo = &set.repo;
    mark(repo.repo.upstream_base != RepoSection::default().upstream_base, "[repo].upstream_base");
    let commands = Commands::default();
    mark(repo.commands.configure != commands.configure, "[commands].configure");
    mark(repo.commands.lint != commands.lint, "[commands].lint");
    mark(repo.commands.test != commands.test, "[commands].test");
    mark(repo.rules.checklist_section != Rules::default().checklist_section, "[rules].checklist_section");
    let product = Product::default();
    mark(repo.product.language != product.language, "[product].language");
    mark(repo.product.realtime_rule != product.realtime_rule, "[product].realtime_rule");
    mark(repo.paths.legacy_dir != Paths::default().legacy_dir, "[paths].legacy_dir");
    let train = TrainCfg::default();
    mark(repo.train.cohort_max_wait_h != train.cohort_max_wait_h, "[train].cohort_max_wait_h");

    let model = ModelCfg::default();
    for m in &set.providers.model {
        mark(m.shared_channel != model.shared_channel, "[[model]].shared_channel");
        mark(m.paid != model.paid, "[[model]].paid");
    }
    let quota = QuotaDefaults::default();
    mark(set.quotas.defaults.poll_s != quota.poll_s, "[defaults].poll_s");
    mark(set.quotas.defaults.max_age_s != quota.max_age_s, "[defaults].max_age_s");
    let reserve = ReserveCfg::default();
    mark(set.quotas.reserve.enabled != reserve.enabled, "[reserve].enabled");
    mark(set.quotas.reserve.cutoff_pct != reserve.cutoff_pct, "[reserve].cutoff_pct");
    mark(set.quotas.reserve.horizon_h != reserve.horizon_h, "[reserve].horizon_h");
    for profile in set.pairings.profile.values() {
        // Default: unset.
        mark(profile.provider_route.is_some(), "[profile.<name>].provider_route");
        // Serde default: true.
        mark(!profile.lean, "[profile.<name>].lean");
    }
    for tier in &set.tiers.tier {
        // Default: unset.
        mark(tier.below.is_some(), "[[tier]].below");
    }
    // Ladders default to empty lists.
    mark(!set.tiers.ladder.doctor.is_empty(), "[ladder].doctor");
    mark(set.policy.review.platform_note != ReviewCfg::default().platform_note, "[review].platform_note");
    mark(set.policy.ci.trigger_pattern != CiCfg::default().trigger_pattern, "[ci].trigger_pattern");
    for stage in &set.stages.stage {
        mark(stage.needs.gpu != StageNeeds::default().gpu, "[[stage]].needs.gpu");
    }
    for job in &set.schedule.job {
        // Serde default: 0.
        mark(job.jitter_s != 0, "[[job]].jitter_s");
    }
    let rel = &set.policy.reliability;
    mark(rel.external_usage_pct != 5.0, "[reliability].external_usage_pct");
    mark(rel.session_lost_after != "30m", "[reliability].session_lost_after");
    hit.into_iter().collect()
}

/// Rule `config`: warnings from loading the config set.
fn config_rule(set: &ConfigSet) -> Vec<Finding> {
    set.warnings.iter().map(|w| finding(Severity::Warn, "config", w.clone(), config_fix(w))).collect()
}

/// The fix hint for a config warning. Most warnings name no file (`tier X has no enabled lane`),
/// so only a warning that names a `.toml` file may say to fix the file it names.
fn config_fix(warning: &str) -> &'static str {
    if warning.contains(".toml") {
        "fix the file named in the warning; see `kads config check`"
    } else {
        "enable a lane that lists this tier, or leave it if its work is meant to stay off; see `kads config check`"
    }
}

/// Rule `stage-graph`: a signal or input that nothing enabled produces, or two producers.
fn stage_graph_rule(set: &ConfigSet) -> Vec<Finding> {
    kads_stages::check_graph(&set.stages.stage, &set.policy.policy)
        .into_iter()
        .map(|p| {
            if p.message.contains("more than one") {
                finding(Severity::Warn, "stage-graph", format!("{}: {}", p.stage, p.message), "keep one enabled producer per output")
            } else if p.message.contains("signal.") {
                finding(
                    Severity::Bad,
                    "stage-graph",
                    format!("{}: blocked by a condition that has no producer: {}", p.stage, p.message),
                    format!(
                        "enable the stage that outputs the signal (see `kads stage list`), or `kads policy disable {}`",
                        p.stage
                    ),
                )
            } else {
                finding(
                    Severity::Bad,
                    "stage-graph",
                    format!("{}: {}", p.stage, p.message),
                    "enable a stage that outputs this input, or disable the stage that reads it",
                )
            }
        })
        .collect()
}

/// Rule `limit-clearing`: an active Limit with no end, or one more than 7 days away, on an account
/// with no probed quota window. Nothing would ever lift it.
fn limit_clearing_rule(set: &ConfigSet, view: &QuotaView, now: DateTime<Utc>) -> Vec<Finding> {
    let mut out = Vec::new();
    for b in view.blocks.iter().filter(|b| b.kind == BlockKind::Limit) {
        let active = match b.until {
            None => true,
            Some(u) => u > now,
        };
        if !active {
            continue;
        }
        let far = match b.until {
            None => true,
            Some(u) => u - now > Duration::days(7),
        };
        if !far {
            continue;
        }
        let probed = set.quotas.window.iter().any(|w| {
            w.account == b.account && !w.probe.is_empty() && set.quotas.probe.iter().any(|p| p.name == w.probe)
        });
        if probed {
            continue;
        }
        let until = b.until.map_or_else(|| "none".to_string(), |u| u.to_rfc3339());
        out.push(finding(
            Severity::Bad,
            "limit-clearing",
            format!(
                "limit on {} until {until} has no clearing path: configure a probe or `kads account unblock`",
                b.account
            ),
            format!(
                "add a [[window]] with a probe for {} in quotas.toml, or run `kads account unblock {} --kind limit`",
                b.account, b.account
            ),
        ));
    }
    out
}

/// Rule `brake` (REL-a finding, REL-b fix): an account whose five-hour brake can fire (below 100%,
/// or with a dated period) but has no `[[window]]` for its five-hour window. Admission only tests a
/// brake against a configured window's samples, so such a brake never fires, and nothing says so.
fn brake_window_rule(set: &ConfigSet) -> Vec<Finding> {
    set.accounts
        .account
        .iter()
        .filter(|a| a.brake_five_hour_pct < 100.0 || !a.period.is_empty())
        .filter(|a| {
            !set.quotas
                .window
                .iter()
                .any(|w| w.account == a.name && w.window == WindowKind::FiveHour)
        })
        .map(|a| {
            finding(
                Severity::Warn,
                "brake",
                format!("brake on account {} can never fire: no five_hour window is configured", a.name),
                format!(
                    "add a [[window]] with account = \"{}\" and window = \"five_hour\" (with a probe) to quotas.toml",
                    a.name
                ),
            )
        })
        .collect()
}

/// Rule `quota-stale`: a configured window with no sample, or whose latest sample is older than
/// its `stale_after_s`.
fn stale_quota_rule(set: &ConfigSet, view: &QuotaView, now: DateTime<Utc>) -> Vec<Finding> {
    let defaults = &set.quotas.defaults;
    let mut out = Vec::new();
    for w in &set.quotas.window {
        let stale_after = w.stale_after_s.unwrap_or(defaults.stale_after_s);
        let on_stale = w.on_stale.unwrap_or(defaults.on_stale);
        let latest = view
            .samples
            .iter()
            .filter(|s| s.account == w.account && s.window == w.window)
            .max_by_key(|s| s.observed_at);
        let problem = match latest {
            None => Some("no sample yet".to_string()),
            Some(s) => {
                let age = (now - s.observed_at).num_seconds();
                (age > stale_after as i64).then(|| {
                    format!(
                        "latest sample is {} old (stale after {stale_after}s)",
                        kads_core::timeutil::fmt_duration(Duration::seconds(age))
                    )
                })
            }
        };
        let Some(problem) = problem else { continue };
        let effect = match on_stale {
            OnStale::AssumeLimited => format!("on_stale = assume_limited, so lanes on {} are blocked", w.account),
            OnStale::AssumeOk => "on_stale = assume_ok, so lanes on this window still start".to_string(),
            OnStale::UseLast if latest.is_none() => format!(
                "on_stale = use_last, and there is no sample to use, so {} is not limited by this window",
                w.account
            ),
            OnStale::UseLast => format!(
                "on_stale = use_last, so the last known sample of {} still decides its limit and brake",
                w.account
            ),
        };
        out.push(finding(
            Severity::Warn,
            "quota-stale",
            format!("quota {} {}: {problem}; {effect}", w.account, w.window.as_str()),
            format!(
                "run `kads quota probe`, or `kads quota sample {} {} <PCT>`, or fix the probe in quotas.toml",
                w.account,
                w.window.as_str()
            ),
        ));
    }
    out
}

/// A policy's `expires` is RFC 3339, or a date that runs to the end of that day (UTC).
fn parse_expiry(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Some(t.with_timezone(&Utc));
    }
    let date = NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok()?;
    let end = date.and_hms_opt(23, 59, 59)?;
    Some(Utc.from_utc_datetime(&end))
}

/// Rule `checkpoint` (D-44): a generic work step whose `max_rounds` is above the implementation
/// checkpoint, and which declares no `diagnose` route, loses its last rounds to the checkpoint. The
/// integrate kind is not warned: its sessions are gated by the integration cap, not the checkpoint.
fn checkpoint_rule(set: &ConfigSet) -> Vec<Finding> {
    let budgets = &set.policy.budgets;
    if !budgets.enabled {
        return Vec::new();
    }
    let limit = budgets.implementation_attempts_per_checkpoint;
    let mut out = Vec::new();
    for step in &set.pipeline.step {
        let Some(role) = set.role(&step.role) else { continue };
        if role.kind != RoleKind::Work || role.engine != "generic" || step.next.contains_key("diagnose") {
            continue;
        }
        let Some(max) = step.max_rounds.filter(|&m| m > limit) else { continue };
        out.push(finding(
            Severity::Warn,
            "checkpoint",
            format!(
                "step {}: max_rounds {max} is above implementation_attempts_per_checkpoint {limit}; round {} would be held at the checkpoint",
                step.name,
                limit + 1
            ),
            format!(
                "add a `diagnose` route to step {} in pipeline.toml, or raise [budgets] implementation_attempts_per_checkpoint to {max} in policy.toml",
                step.name
            ),
        ));
    }
    out
}

/// Rules `policy-expiry` and `ci`.
fn policy_rules(set: &ConfigSet, now: DateTime<Utc>) -> Vec<Finding> {
    let mut out = Vec::new();
    for p in set.policy.policy.iter().filter(|p| p.enabled) {
        let Some(expires) = &p.expires else { continue };
        match parse_expiry(expires) {
            Some(t) if now > t => out.push(finding(
                Severity::Warn,
                "policy-expiry",
                format!("policy {} expired {}", p.name, t.to_rfc3339()),
                format!("disable it with `kads policy disable {}`, or extend its expires", p.name),
            )),
            Some(_) => {}
            None => out.push(finding(
                Severity::Warn,
                "policy-expiry",
                format!("policy {} has an unreadable expires value '{expires}'", p.name),
                "use an RFC 3339 time or a YYYY-MM-DD date",
            )),
        }
    }
    if set.policy.ci.enabled && set.policy.ci.push_policy.trim().is_empty() {
        out.push(finding(
            Severity::Bad,
            "ci",
            "CI is enabled without a push_policy",
            "set push_policy in the [ci] table of policy.toml, or set ci.enabled = false",
        ));
    }
    out
}

/// Rule `identity`: an account whose identity check failed. Dispatch stops on it.
fn identity_rule(view: &QuotaView) -> Vec<Finding> {
    view.blocks
        .iter()
        .filter(|b| b.kind == BlockKind::Identity)
        .map(|b| {
            finding(
                Severity::Bad,
                "identity",
                format!("account {} has an identity block: {}", b.account, b.reason),
                format!(
                    "fix the account profile, run `kads account verify {}`, then `kads account unblock {} --kind identity`",
                    b.account, b.account
                ),
            )
        })
        .collect()
}

/// Rule `doctor-pending`: a train doctor request is waiting for a decision.
fn pending_doctor_rule(store: &Store) -> Result<Vec<Finding>> {
    let Some(text) = store.kv_get(PENDING_KEY)? else {
        return Ok(Vec::new());
    };
    let shown: String = text.chars().take(200).collect();
    Ok(vec![finding(
        Severity::Warn,
        "doctor-pending",
        format!("a train doctor request is pending: {shown}"),
        "read it with `kads why --train`, then decide it",
    )])
}

/// Rule `dependencies`: units in `waiting` whose dependencies name no existing unit. A split
/// unit's parent id is the usual cause.
fn dependency_rule(store: &Store) -> Result<Vec<Finding>> {
    let units: Vec<Unit> = store.list_units()?;
    let mut known: BTreeSet<String> = BTreeSet::new();
    for u in &units {
        known.insert(u.id.clone());
        known.insert(u.issue_id());
    }
    let mut stranded: Vec<String> = Vec::new();
    for u in units.iter().filter(|u| u.status == UnitStatus::Waiting) {
        let missing: Vec<&str> = u
            .depends_on
            .iter()
            .filter(|d| !known.contains(d.as_str()) && !known.contains(&issue_id(d)))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            stranded.push(format!("{} (missing {})", u.id, missing.join(", ")));
        }
    }
    if stranded.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![finding(
        Severity::Warn,
        "dependencies",
        format!("{} unit(s) waiting on dependencies that do not exist: {}", stranded.len(), stranded.join("; ")),
        "correct depends_on for these units; a split unit's parent id may no longer exist",
    )])
}

/// Rule `lane-ready`: for each enabled fix lane, the ready units it could take, and the gate that
/// decides its start now. Info only.
fn lane_ready_rule(set: &ConfigSet, store: &Store, now: DateTime<Utc>) -> Result<Vec<Finding>> {
    let (world, plan) = tick(set, store, now)?;
    let mut out = Vec::new();
    for lane in set.lanes.lane.iter().filter(|l| l.enabled && l.role == LaneRole::Fix) {
        let ready: Vec<&str> = world
            .units
            .iter()
            .filter(|u| u.status.is_fix_dispatchable())
            .filter(|u| kads_dispatch::queue::lane_takes_kind(set, lane, u))
            .filter(|u| {
                lane.tiers.is_empty() || u.tier.as_deref().is_some_and(|t| lane.tiers.iter().any(|x| x == t))
            })
            .map(|u| u.id.as_str())
            .collect();
        let result = plan.results.iter().find(|r| r.lane == lane.name);
        let gate = match result {
            Some(r) if r.passed => "start".to_string(),
            Some(r) => format!("{}: {}", r.gate, r.reason),
            None => "no gate result".to_string(),
        };
        let tiers = if lane.tiers.is_empty() { "any".to_string() } else { lane.tiers.join(", ") };
        let queue_empty = result.is_some_and(|r| !r.passed && r.gate == "queue_has_work_for_tiers");
        let message = match result {
            // The gate starts the lane: say what it could take, or that no unit matches its tiers.
            Some(r) if r.passed && !ready.is_empty() => format!(
                "lane {} could take {} ready unit(s): {}; gate: {gate}",
                lane.name,
                ready.len(),
                ready.join(", ")
            ),
            Some(r) if r.passed => format!(
                "lane {} cannot start: no ready unit matches its tiers (tiers: {tiers}); gate: start",
                lane.name
            ),
            // Only the queue gate means "nothing to take"; any other gate names what holds the lane.
            _ if queue_empty => {
                format!("lane {} has no ready unit it could take (tiers: {tiers}); gate: {gate}", lane.name)
            }
            _ => {
                let waiting = if ready.is_empty() {
                    String::new()
                } else {
                    format!("; {} ready unit(s) waiting: {}", ready.len(), ready.join(", "))
                };
                format!("lane {} cannot start: {gate}{waiting}", lane.name)
            }
        };
        let fix = lane_ready_fix(result.is_some_and(|r| r.passed), queue_empty);
        out.push(finding(Severity::Info, "lane-ready", message, fix));
    }
    Ok(out)
}

/// The fix hint for a `lane-ready` finding. It follows the gate: queueing work only helps a lane
/// whose queue gate found nothing; a passing gate needs nothing; any other gate is cleared by the
/// change `kads why` names (a model slot, a policy, a dependency), not by queueing a unit.
fn lane_ready_fix(passed: bool, queue_empty: bool) -> &'static str {
    if queue_empty {
        "queue a unit in the lane's tiers, or disable the lane with `kads lane disable`"
    } else if passed {
        "the gate passes; `kads why <LANE>` shows the unit it would take. To keep it idle, run `kads lane disable <LANE>`"
    } else {
        "see `kads why <LANE>`: it names the change that clears this gate"
    }
}

/// Rule `slot-group`: lanes that share a slot group where a member holds its slot while in review.
/// One unit under review then serialises the whole group.
fn slot_group_rule(set: &ConfigSet) -> Vec<Finding> {
    let mut groups: BTreeMap<&str, Vec<&kads_core::config::lanes::Lane>> = BTreeMap::new();
    for lane in set.lanes.lane.iter().filter(|l| !l.slot_group.is_empty()) {
        groups.entry(lane.slot_group.as_str()).or_default().push(lane);
    }
    let mut out = Vec::new();
    for (group, members) in groups {
        if members.len() < 2 {
            continue;
        }
        let holders: Vec<&str> =
            members.iter().filter(|l| l.holds_slot_in_review).map(|l| l.name.as_str()).collect();
        if holders.is_empty() {
            continue;
        }
        out.push(finding(
            Severity::Info,
            "slot-group",
            format!(
                "slot group {group} has {} lanes, and {} hold a slot in review: a unit under review serialises the group",
                members.len(),
                holders.join(", ")
            ),
            "set holds_slot_in_review = false on those lanes unless the serialisation is intended",
        ));
    }
    out
}

/// Rule `unverified-provider`: a provider whose `unverified` note is set (providers.toml), and that an
/// enabled lane's role runs through, by one of the role's agents or their subagents. Info only: the
/// note reminds the owner to check the provider's command (spec/REAL-TRIAL.md), it is not a fault.
/// Each provider is reported once.
fn unverified_provider_rule(set: &ConfigSet) -> Vec<Finding> {
    let mut reported: BTreeSet<&str> = BTreeSet::new();
    let mut out = Vec::new();
    for lane in set.lanes.lane.iter().filter(|l| l.enabled) {
        for role_name in set.lane_roles(lane) {
            let Some(role) = set.role(&role_name) else { continue };
            for agent_name in &role.agents {
                let Some(agent) = set.agent_view(agent_name) else { continue };
                let runners = std::iter::once(&agent.runner).chain(agent.subagent.iter().map(|s| &s.runner));
                for runner in runners {
                    for model in runner_models(set, runner) {
                        let Some(provider) = set.model_provider(&model) else { continue };
                        if provider.unverified.is_empty() || !reported.insert(provider.name.as_str()) {
                            continue;
                        }
                        out.push(finding(
                            Severity::Info,
                            "unverified-provider",
                            format!("provider '{}' is unverified: {}", provider.name, provider.unverified),
                            "check the provider's command as spec/REAL-TRIAL.md describes, then clear its unverified key",
                        ));
                    }
                }
            }
        }
    }
    out
}

/// Rule `per-lane-caps` (D-50): every enabled lane that carries a cap of its own, that is a
/// `max_open` above 0, a `slot_group`, or a model with `slots` or `slots_by_kind` limits. An instance
/// meant to be bounded only by `[global]` gets one info line saying so.
fn per_lane_caps_rule(set: &ConfigSet) -> Vec<Finding> {
    let mut capped = Vec::new();
    for lane in set.lanes.lane.iter().filter(|l| l.enabled) {
        let mut why: Vec<String> = Vec::new();
        if lane.open_cap().is_some() {
            why.push(format!("max_open {}", lane.max_open));
        }
        if !lane.slot_group.is_empty() {
            why.push(format!("slot_group {}", lane.slot_group));
        }
        for (_, model, _) in set.lane_models(lane) {
            let Some(m) = set.model(&model) else {
                continue;
            };
            if m.slots > 0 {
                why.push(format!("model {model} slots {}", m.slots));
            }
            if !m.slots_by_kind.is_empty() {
                let kinds: Vec<String> = m.slots_by_kind.iter().map(|(k, v)| format!("{k} {v}")).collect();
                why.push(format!("model {model} slots_by_kind {}", kinds.join(", ")));
            }
        }
        why.dedup();
        if !why.is_empty() {
            capped.push(format!("{} ({})", lane.name, why.join("; ")));
        }
    }
    if capped.is_empty() {
        return vec![finding(
            Severity::Info,
            "per-lane-caps",
            "no per-lane caps: every enabled lane has max_open 0, no slot_group, and no model slot limit; only the [global] caps apply",
            "none needed",
        )];
    }
    vec![finding(
        Severity::Info,
        "per-lane-caps",
        format!("{} enabled lane(s) carry a per-lane cap: {}", capped.len(), capped.join(", ")),
        "set max_open = 0 on lanes that should be bounded only by [global] (D-50), or leave the caps as they are",
    )]
}

/// Rule `lane-account` (D-56): an enabled lane whose sessions resolve to no account at all. The
/// lane's own account, each candidate agent's account and each agent's provider default are all
/// unset, so quota admission and pacing never see its sessions. Info only, one line per lane.
fn lane_account_rule(set: &ConfigSet) -> Vec<Finding> {
    set.lanes
        .lane
        .iter()
        .filter(|l| l.enabled)
        .filter(|lane| set.lane_agents(lane).iter().all(|agent| set.session_account(lane, Some(agent)).is_none()))
        .map(|lane| {
            finding(
                Severity::Info,
                "lane-account",
                format!("lane {}: sessions run under no account, so quota and pacing do not apply", lane.name),
                "set account on the lane (lanes.toml), on its agent (agents.toml), or default_account on the provider (providers.toml)",
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_date_runs_to_end_of_day() {
        let t = parse_expiry("2026-11-16").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-11-16T23:59:59+00:00");
        assert_eq!(parse_expiry("2026-11-16T10:00:00Z").unwrap().to_rfc3339(), "2026-11-16T10:00:00+00:00");
        assert!(parse_expiry("soon").is_none());
    }

    #[test]
    fn severity_sorts_bad_first() {
        let mut v = [Severity::Info, Severity::Bad, Severity::Warn];
        v.sort();
        assert_eq!(v, [Severity::Bad, Severity::Warn, Severity::Info]);
    }

    // Gate outcomes seen on the real legacy import (2026-11-16): duet-features passes its gate,
    // duet-deepseek-haiku fails queue_has_work_for_tiers, duet-opus-deepseek is blocked at
    // model_slots. Before the fix every one of them was told to queue a unit.
    #[test]
    fn lane_ready_fix_follows_the_gate() {
        // duet-features: the gate passes, so queueing work is not the advice.
        let passing = lane_ready_fix(true, false);
        assert!(!passing.contains("queue a unit"), "{passing}");
        // duet-deepseek-haiku: the queue is empty for its tiers, so the queue advice applies.
        assert!(lane_ready_fix(false, true).contains("queue a unit"));
        // duet-opus-deepseek: blocked at model_slots, so the advice points at kads why.
        let blocked = lane_ready_fix(false, false);
        assert!(blocked.contains("kads why"), "{blocked}");
        assert!(!blocked.contains("queue a unit"), "{blocked}");
    }

    // Config warnings from kads-core name no file: `tier bug-easy has no enabled lane` on the
    // real import. The fix must not point at a file that the warning does not name.
    #[test]
    fn config_fix_only_points_at_a_file_the_warning_names() {
        let no_file = config_fix("tier bug-easy has no enabled lane");
        assert!(!no_file.contains("file named"), "{no_file}");
        assert!(no_file.contains("enable a lane"), "{no_file}");
        assert!(config_fix("lanes.toml: lane x lists an unknown tier").contains("file named"));
    }

    /// The example instance, loaded and then made to carry no per-lane cap (D-50).
    fn example_without_lane_caps() -> ConfigSet {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
        let mut set = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("example rejected: {e:#?}"));
        for lane in &mut set.lanes.lane {
            lane.max_open = 0;
            lane.slot_group.clear();
        }
        for model in set.providers.model.iter_mut() {
            model.slots = 0;
            model.slots_by_kind.clear();
        }
        set
    }

    /// The Zene instance, loaded read-only. Its Clef provider (`ollama-local`) serves the enabled triage
    /// lane through the `clef` agent. The provider is verified (adapter `clef`), so it has no note.
    fn instance_zene() -> ConfigSet {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
        ConfigSet::load(&dir).unwrap_or_else(|e| panic!("instance rejected: {e:#?}"))
    }

    #[test]
    fn unverified_provider_is_an_info_finding() {
        // The instance's provider carries no note now, so the note is set here on the same provider;
        // the rule and its message are what is tested.
        let mut set = instance_zene();
        for provider in &mut set.providers.provider {
            if provider.name == "ollama-local" {
                provider.unverified = "Clef contract differs from the assumed clef-run command (test note)".into();
            }
        }
        let findings = unverified_provider_rule(&set);
        assert_eq!(findings.len(), 1, "{findings:#?}");
        let f = &findings[0];
        assert_eq!((f.rule, f.severity), ("unverified-provider", Severity::Info));
        assert!(
            f.message.starts_with("provider 'ollama-local' is unverified: Clef contract differs from the assumed clef-run command"),
            "{}",
            f.message
        );
    }

    #[test]
    fn without_the_unverified_key_there_is_no_unverified_finding() {
        let mut set = instance_zene();
        for provider in &mut set.providers.provider {
            provider.unverified.clear();
        }
        assert!(unverified_provider_rule(&set).is_empty());
    }

    #[test]
    fn per_lane_caps_reports_none_when_only_the_global_cap_applies() {
        let set = example_without_lane_caps();
        let findings = per_lane_caps_rule(&set);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule, "per-lane-caps");
        assert_eq!(findings[0].severity, Severity::Info);
        assert!(findings[0].message.starts_with("no per-lane caps"), "{}", findings[0].message);
    }

    #[test]
    fn per_lane_caps_lists_each_lane_that_still_has_one() {
        let mut set = example_without_lane_caps();
        // The rule reads enabled lanes only, so the lane under test is enabled.
        set.lanes.lane[0].enabled = true;
        set.lanes.lane[0].max_open = 2;
        let name = set.lanes.lane[0].name.clone();
        let findings = per_lane_caps_rule(&set);
        assert_eq!(findings.len(), 1);
        assert!(findings[0].message.starts_with("1 enabled lane(s) carry a per-lane cap"), "{}", findings[0].message);
        assert!(findings[0].message.contains(&format!("{name} (max_open 2)")), "{}", findings[0].message);
    }

    /// A lane that no account reaches: its only agent has no account, and its provider no default.
    #[test]
    fn lane_account_names_a_lane_no_account_reaches() {
        let mut set = instance_zene();
        for agent in &mut set.agents.agent {
            if agent.name == "sol-train" {
                agent.account = None;
            }
        }
        for provider in &mut set.providers.provider {
            if provider.name == "openai-codex" {
                provider.default_account = None;
            }
        }
        let findings = lane_account_rule(&set);
        assert_eq!(findings.len(), 1, "{findings:#?}");
        let f = &findings[0];
        assert_eq!((f.rule, f.severity), ("lane-account", Severity::Info));
        assert_eq!(
            f.message,
            "lane train-sol: sessions run under no account, so quota and pacing do not apply"
        );
    }

    /// On the instance every enabled lane resolves an account (its own, its agent's, or a provider's
    /// default), so the rule has nothing to say.
    #[test]
    fn lane_account_is_silent_when_every_lane_resolves_one() {
        assert!(lane_account_rule(&instance_zene()).is_empty());
    }
}
