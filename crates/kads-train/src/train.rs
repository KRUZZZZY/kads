//! The merge train (area 05 §1, simplified).
//!
//! One train at a time, under the kv key `train.lock`. A train is due when enough accepted
//! work waits or the oldest has waited long enough. It forecasts conflicts against the fix
//! base, merges the rest onto a new train branch, builds (reverting the last merge when the
//! build breaks), runs the test bar against a baseline, checks the gates, and only then
//! moves the fix base. The fix base is the commit point: it is the last write.
//!
//! Simplified against area 05: no bisect, no crash analysis, no union merge driver, no
//! version ledger, no cohort wait. The bar parses ctest output only. The Terra sweep gate
//! (D-57, [`crate::sweep`]) is wired in: it postpones a train while Terra findings or sweeps are
//! open, picks required fixes first, and refuses a promotion that lacks one.

use crate::ci;
use crate::ci::why_lines as ci_why_lines;
use crate::doctor;
use crate::gate::{compare, CommandGate, Gate, GateRun, GateStatus};
use crate::port::queue_port_with_map;
use crate::verdict::TrainVerdict;
use crate::versions;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use kads_core::config::pipeline::StatusMap;
use crate::sweep::{self, GitContainment, Snapshot};
use kads_core::config::policy::{PolicyFile, SweepGateCfg};
use kads_core::config::repo::{GateCfg, RepoFile};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{AcceptedRow, EventRecord, Unit};
use kads_job::checks::{git, sh_contained, Contained, RESOURCE_RC, TIMEOUT_RC};
use kads_job::glob::any_match;
use crate::forecast::{self, Candidate};
use crate::handoff;
use crate::repair;
use kads_store::{EventFilter, RepairRecord, Store};
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// kv key of the train lock. Value: `<pid> <started RFC 3339>`.
pub const LOCK_KEY: &str = "train.lock";
const LOCK_STALE_H: i64 = 12;
const FIX_BASE_KEY: &str = "fix_base";
const GATES_KEY: &str = "gates.last";
const BAR_JOBS_KEY: &str = "train.bar_jobs";

/// Timeouts for the train's own commands. The repo config has no knobs for these.
const BUILD_TIMEOUT: Duration = Duration::from_secs(3600);
const FOCUSED_TIMEOUT: Duration = Duration::from_secs(1800);
const BAR_TIMEOUT: Duration = Duration::from_secs(7200);

/// ctest's per-test summary line, failing or throwing.
const FAILED_TEST_RE: &str = r"(?m)^\s*\d+/\d+\s+Test\s+#\d+:\s+(\S+)\s+.*\*\*\*(Failed|Exception)";
/// ctest's closing summary: "N% tests passed, F tests failed out of T".
const SUMMARY_RE: &str = r"(\d+)% tests passed, (\d+) tests failed out of (\d+)";
/// Env var that overrides `[train] process_rss_mb` (the same name PY merge_train reads).
const RSS_ENV: &str = "ZENE_TRAIN_PROCESS_RSS_MB";
/// Reason prefix of a train whose command was killed for its memory budget.
const RESOURCE_REASON: &str = "RESOURCE FAILURE";

pub struct TrainCtx<'a> {
    pub repo: &'a RepoFile,
    pub store: &'a mut Store,
    pub now: DateTime<Utc>,
    pub force: bool,
    pub dry_run: bool,
    pub disk_free_gb: Option<f64>,
    /// The config the train runs under. Its `[status_map]` moves a pipeline unit's position with the
    /// status the train writes (D-51). None writes statuses only, as the classic pipeline always did.
    pub cfg: Option<&'a ConfigSet>,
    /// `[sweep_gate]` (D-57). None, or a table with `enabled = false`, gates nothing.
    pub sweep: Option<&'a SweepGateCfg>,
}

#[derive(Clone, Copy)]
struct Opts<'a> {
    now: DateTime<Utc>,
    force: bool,
    dry_run: bool,
    disk_free_gb: Option<f64>,
    sweep: Option<&'a SweepGateCfg>,
    /// The config, for the hosted CI candidate push (D-82). None: no CI step runs.
    cfg: Option<&'a ConfigSet>,
}

/// A merge that is on the train branch right now.
#[derive(Debug, Clone)]
struct Merged {
    unit: String,
    branch: String,
    head: String,
    merge_sha: String,
    /// Merged with `-X ours` (a conflict only in generated files).
    generated: bool,
}

/// A member's final outcome, written to `train_members`.
#[derive(Debug, Clone)]
struct Settled {
    unit: String,
    branch: String,
    sha: String,
    outcome: &'static str,
}

/// Everything one train attempt has done so far.
#[derive(Default)]
struct Work {
    base: String,
    wt: PathBuf,
    name: Option<String>,
    started: Option<DateTime<Utc>>,
    logs: PathBuf,
    merged: Vec<Merged>,
    settled: Vec<Settled>,
    flaky: Vec<String>,
    notes: Vec<String>,
    seq: usize,
    /// The status map of the config the train runs under (D-51); None for the classic pipeline.
    map: Option<StatusMap>,
    /// The log of the last bar run (the hand-off's evidence).
    bar_log: PathBuf,
    /// The fix base's commit: state 0 of a bisection, and what a rebuilt train starts from.
    base_commit: String,
    /// Branches taken off because a test was pinned on them (D-140), for the culprit hand-off.
    culprits: Vec<handoff::Culprit>,
}

struct Planned {
    row: AcceptedRow,
    generated: bool,
}

struct Selection {
    /// Due-relevant candidates, in merge order (not yet cut to `max_merges`).
    candidates: Vec<AcceptedRow>,
    /// Why some accepted rows were left out.
    notes: Vec<String>,
}

enum Tree {
    Clean,
    Conflict(Vec<String>),
    Error(String),
}

/// Runs one train attempt. Returns the verdict; `Err` only for failures before the verdict
/// can be written (and then the lock is still released).
pub fn run_train(ctx: TrainCtx<'_>) -> Result<TrainVerdict> {
    let TrainCtx { repo, store, now, force, dry_run, disk_free_gb, cfg, sweep } = ctx;
    if let Some(held) = lock_block(store, now)? {
        return Ok(held);
    }
    // A dry run takes no lock and writes nothing.
    let _in_process = if dry_run {
        None
    } else {
        IN_PROCESS.store(true, std::sync::atomic::Ordering::SeqCst);
        store.kv_set(LOCK_KEY, &lock_value(now), now)?;
        Some(InProcess)
    };
    let opts = Opts { now, force, dry_run, disk_free_gb, sweep, cfg };
    let mut work = Work { map: cfg.map(|c| c.status_map()), ..Work::default() };
    // A train that died mid-way (its attempt record is left) is cleaned up before anything else.
    if !dry_run {
        match recover_crashed(store, now) {
            Ok(Some(done)) => work.notes.push(format!("previous attempt: {done}")),
            Ok(None) => {}
            Err(e) => work.notes.push(format!("previous attempt could not be recovered: {e:#}")),
        }
    }
    let verdict = match run_locked(repo, store, opts, &mut work) {
        Ok(v) => v,
        Err(e) => abort(store, now, &mut work, format!("{e:#}")),
    };
    // Settling happens before the lock is released. Its error is returned after the release, and
    // the verdict is already recorded in `trains`.
    let settled = if dry_run { Ok(()) } else { settle(store, repo, cfg, &verdict, &work, now) };
    if !dry_run {
        // The attempt ended. Its record goes only when the worktree is verified clean (D-168): a
        // cleanup that failed (a full disk) keeps it, so the next train's `recover_crashed` undoes it.
        match leftover(&work, &verdict) {
            None => {
                let _ = store.kv_delete(ATTEMPT_KEY);
            }
            Some(left) => keep_attempt(store, now, &work, &left),
        }
        store.kv_delete(LOCK_KEY)?;
    }
    settled?;
    Ok(verdict)
}

fn run_locked(repo: &RepoFile, store: &mut Store, o: Opts<'_>, w: &mut Work) -> Result<TrainVerdict> {
    // 1. Fix base and worktree.
    let base = fix_base(store, repo)?;
    if base.is_empty() {
        return Ok(TrainVerdict::Aborted {
            error: "no fix base: kv fix_base and [repo] fix_base are both empty".into(),
        });
    }
    if base == repo.repo.base_branch {
        return Ok(TrainVerdict::Aborted {
            error: format!("fix base '{base}' is the base branch; the train never touches it"),
        });
    }
    // 1a. A configured list file that is missing would silently drop the known failures, the
    // exclusions or the merge order (D-99): the train refuses to start and names it.
    let missing = repo.train.missing_list_files(Path::new(&repo.repo.path));
    if !missing.is_empty() {
        return Ok(TrainVerdict::Aborted { error: format!("train list file missing: {}", missing.join("; ")) });
    }
    let wt = worktree(repo);
    w.base = base.clone();
    w.wt = wt.clone();
    if !wt.is_dir() {
        bail!("the train worktree {} does not exist", wt.display());
    }
    // 1b. Terra sweep gate (D-57): before anything else, force included. No git runs before it refuses.
    let gate = sweep_gate_state(store, repo, o.sweep, &base)?;
    if let Some(snap) = &gate {
        if let Some(reason) = sweep::gate_reason(snap) {
            if !snap.advisory {
                return Ok(TrainVerdict::Postponed { reason, clears: SWEEP_CLEARS.into() });
            }
            w.notes.push(format!("sweep_gate (advisory): enforce would postpone this train: {reason}"));
        }
    }
    if let Some((lock, age)) = index_lock(&wt) {
        return Ok(TrainVerdict::Postponed {
            reason: format!("a git index.lock is held in the train worktree ({age} min old)"),
            clears: format!("the git command holding it ends; if none runs, remove {}", lock.display()),
        });
    }
    // 1c. A dirty worktree (D-168): the train's own leftovers (a train branch or a detached head) are
    // saved and cleaned; any other branch may be a person's work and postpones the train.
    let porcelain = git(&wt, &["status", "--porcelain"])?;
    if !porcelain.trim().is_empty() {
        match heal_dirty(store, repo, o, &wt, &base, &porcelain) {
            Heal::Cleaned(note) => w.notes.push(note),
            Heal::Postpone(v) => return Ok(v),
        }
    }

    // 2. Candidates, oldest first (first_file units lead). Verified repairs (D-58) pinned to this
    // base are read here too: they make a train due on their own.
    let sel = select(store, repo, &wt, &base)?;
    w.notes.extend(sel.notes);
    let base_commit = repair::resolve_base(&wt, &base).unwrap_or_default();
    let pending: Vec<RepairRecord> = if base_commit.is_empty() {
        Vec::new()
    } else {
        repair::pending_for(store, &base_commit)?
    };

    // 3. Due.
    let total = sel.candidates.len();
    if total == 0 && pending.is_empty() {
        return Ok(TrainVerdict::NotDue { reason: "nothing to merge".into() });
    }
    // 3b. Freshness gate (`[train.freshness]`, off when absent): an early train when enough waiting
    // branches have gone stale. A failing forecast is a note, never a refusal.
    let fresh_cands: Vec<Candidate> = sel.candidates.iter().map(candidate_of).collect();
    let (fresh, early) = forecast::gate(&wt, &base, &fresh_cands, repo.train.freshness.as_ref(), o.now, &mut w.notes);
    if let Some(reason) = &early {
        w.notes.push(format!("freshness: train due early - {reason}"));
    }
    let oldest = sel.candidates.iter().map(|c| c.at).min().unwrap_or(o.now);
    let age_h = hours(o.now - oldest);
    let min = repo.train.min_candidates as usize;
    let max_wait = repo.train.max_wait_h;
    if !o.force && pending.is_empty() && total < min && age_h < max_wait && early.is_none() {
        return Ok(TrainVerdict::NotDue {
            reason: format!(
                "{total} candidates (< min {min}), oldest {age_h:.1}h (< max_wait_h {max_wait:.1})"
            ),
        });
    }

    // 4. Disk, and 4b. btrfs chunk allocation (D-163), before the first git command that writes.
    if let Some((reason, clears)) = disk_block(repo, o) {
        return Ok(TrainVerdict::Postponed { reason, clears });
    }

    // 5. Dry run: each candidate against the fix base, not against the running train. The scan looks
    // at up to `scan_factor` x `max_merges` candidates, so a train fills its slots with branches that
    // merge cleanly instead of stopping at the first `max_merges` (stream/train).
    let max_merges = repo.train.max_merges as usize;
    let scan = max_merges.saturating_mul(repo.train.scan_factor.max(1) as usize);
    let containment = GitContainment { repo: PathBuf::from(&repo.repo.path) };
    let cands: Vec<AcceptedRow> = match &gate {
        Some(snap) if snap.advisory => {
            sweep::select_candidates_advisory(snap, &sel.candidates, scan, &containment, &mut w.notes)
        }
        Some(snap) => sweep::select_candidates(snap, &sel.candidates, scan, &containment)?,
        None => sel.candidates.into_iter().take(scan).collect(),
    };
    // 5b. Freshness order (`order`, on with the knob): the most exposed candidates merge first.
    let cands: Vec<AcceptedRow> = if fresh.as_ref().is_some_and(|f| f.order) {
        let fc: Vec<Candidate> = cands.iter().map(candidate_of).collect();
        let idx = forecast::order_indices(&wt, &base, &fc, o.now, &mut w.notes);
        if idx.iter().enumerate().any(|(pos, &i)| pos != i) {
            w.notes.push("freshness: most exposed branches merge first".into());
        }
        let mut slots: Vec<Option<AcceptedRow>> = cands.into_iter().map(Some).collect();
        idx.into_iter().filter_map(|i| slots[i].take()).collect()
    } else {
        cands
    };
    let union = union_args(repo)?;
    let mut plan: Vec<Planned> = Vec::new();
    let mut conflicts: Vec<(AcceptedRow, Vec<String>)> = Vec::new();
    let mut unscanned = 0usize;
    for row in cands {
        if plan.len() >= max_merges {
            unscanned += 1;
            continue;
        }
        match merge_tree(&wt, &base, &row.head, &union)? {
            Tree::Clean => plan.push(Planned { row, generated: false }),
            Tree::Conflict(files) => {
                let generated_only = !files.is_empty()
                    && files.iter().all(|f| any_match(&repo.train.generated_files, f));
                if generated_only {
                    plan.push(Planned { row, generated: true });
                } else {
                    conflicts.push((row, files));
                }
            }
            Tree::Error(msg) => w.notes.push(format!("dry run skipped {}: {msg}", row.branch)),
        }
    }
    if unscanned > 0 {
        w.notes.push(format!("{unscanned} candidate(s) wait for a later train: this one is full ({max_merges})"));
    }
    if !o.dry_run {
        for (row, files) in &conflicts {
            let reason = format!("train dry-run conflict: {}", summarize(files));
            let outcome = route_conflict(store, repo, w.map.as_ref(), &row.unit, &reason, &base, o.now, &mut w.notes)?;
            store.kv_set(&excluded_key(&row.branch), &base, wall(o.now))?;
            w.settled.push(Settled {
                unit: row.unit.clone(),
                branch: row.branch.clone(),
                sha: row.head.clone(),
                outcome,
            });
        }
    }

    // 6. Dry run stops here. What it would do, branch by branch, is kept for `kads train run --dry-run`
    // to print ([`take_dry_run_report`]); the verdict keeps its one line.
    if o.dry_run {
        let mut lines: Vec<String> = plan
            .iter()
            .map(|p| format!("merge     {} ({}){}", p.row.branch, p.row.unit, if p.generated { " [generated files: -X ours]" } else { "" }))
            .collect();
        for (row, files) in &conflicts {
            let n = conflict_count(store, &row.unit).unwrap_or(0);
            let next = if n >= repo.train.max_port_attempts { "held (port attempts spent)" } else { "sent back for a rebase" };
            lines.push(format!("conflict  {} ({}): {} -> {next}", row.branch, row.unit, summarize(files)));
        }
        lines.extend(pending.iter().map(|r| format!("repair    {} ({}) would be applied after the merges, or set aside if it does not apply", r.id, r.summary.chars().take(80).collect::<String>())));
        lines.extend(w.notes.iter().map(|n| format!("note      {n}")));
        if let Ok(mut slot) = DRY_RUN_REPORT.lock() {
            *slot = lines;
        }
        let held: Vec<String> = conflicts
            .iter()
            .filter(|(row, _)| conflict_count(store, &row.unit).unwrap_or(0) >= repo.train.max_port_attempts)
            .map(|(row, _)| row.unit.clone())
            .collect();
        let tail = if held.is_empty() { String::new() } else { format!(" ({} would be held: port attempts spent)", held.len()) };
        return Ok(TrainVerdict::Postponed {
            reason: format!("dry run: would merge {}, conflicts {}{tail}", plan.len(), conflicts.len()),
            clears: "-".into(),
        });
    }
    if plan.is_empty() && pending.is_empty() {
        return Ok(TrainVerdict::Postponed {
            reason: format!(
                "no candidate applies cleanly to {base} ({} conflict(s) sent back for a rebase)",
                conflicts.len()
            ),
            clears: "a port fix lands or the fix base moves".into(),
        });
    }

    // 7. Train branch. An existing branch with the same name is renamed, never deleted.
    let n = next_number(store, repo, &base)?;
    let name = repo.branches.train.replace("{n}", &n.to_string());
    if branch_exists(&wt, &name)? {
        let attempt = format!("{name}-attempt-{}", o.now.timestamp());
        git(&wt, &["branch", "-m", name.as_str(), attempt.as_str()])?;
        w.notes.push(format!("renamed existing {name} to {attempt}"));
    }
    w.name = Some(name.clone());
    w.started = Some(o.now);
    w.logs = log_dir(repo, o.cfg, o.now);
    w.bar_log = w.logs.join("bar.log");
    w.base_commit = base_commit.clone();
    git(&wt, &["checkout", "-b", name.as_str(), base.as_str()])?;
    // The attempt record: a train that dies from here on (a supervisor restart, a kill) is found and
    // cleaned up by the next train (see `recover_crashed`).
    let record = AttemptRec {
        name: name.clone(),
        base: base.clone(),
        wt: wt.display().to_string(),
        started: ts(o.now),
        logs: w.logs.display().to_string(),
        left: String::new(),
    };
    store.kv_set(ATTEMPT_KEY, &serde_json::to_string(&record)?, wall(o.now))?;

    // 8. Merge loop. A merge that fails is aborted and its unit is sent back for a rebase.
    for p in plan {
        merge_one(store, repo, o, w, p.row.unit, p.row.branch, p.row.head, p.generated)?;
    }

    // 8a. Verified repairs (D-58), applied after the candidate merges as the Python train did. A
    // repair that does not apply is set aside with a notice (stream/train): a stale pending repair
    // used to abort every later train.
    let applied = repair::apply_or_set_aside(store, &wt, &name, &pending, o.now, &mut w.notes)?;
    let applied_repairs: Vec<String> = applied.iter().map(|r| r.id.clone()).collect();
    if !applied_repairs.is_empty() {
        w.notes.push(format!("applied verified repairs: {}", applied_repairs.join(", ")));
    }
    if w.merged.is_empty() && applied.is_empty() {
        git(&wt, &["checkout", "-q", base.as_str()])?;
        return Ok(TrainVerdict::Postponed {
            reason: "nothing left to merge: every candidate conflicted and every pending repair was set aside".into(),
            clears: "a candidate that applies lands, or the fix base moves".into(),
        });
    }

    // 8b. Terra merged gate (D-57): the merged set must hold every required fix, and the gate must
    // still be clear. Checked again before promotion.
    if let Some(reason) = sweep_hold(&gate, &w.merged, &mut w.notes) {
        return Ok(TrainVerdict::Postponed { reason, clears: SWEEP_CLEARS.into() });
    }

    // 9-10. Build and full bar, until the bar passes on the final tree. A culprit (a merge that breaks
    // the build or a test) is found by bisection and taken off, and the train is built again and runs
    // the full bar again: nothing promotes on a bar that did not run on the tree that promotes.
    let mut budget = Budget { bisects: repo.train.bisect_per_run, drops: 0 };
    let mut bar_runs: u32 = 0;
    let mut pushed = String::new();
    loop {
        if let Some(v) = build_phase(store, repo, o, w, &mut budget, &applied)? {
            return Ok(v);
        }
        // 9b. Hosted CI candidate push (D-82): the candidate as built, before the bar, whatever the bar
        // later says. The train does not wait for CI and never fails on it: the step's line goes to the
        // notes. Once per candidate sha. A dry run pushes nothing.
        if let Some(set) = o.cfg {
            match rev_parse(&wt, "HEAD") {
                Ok(sha) if sha != pushed => {
                    let state = w.logs.join("ci");
                    let merged_units: Vec<String> = w.merged.iter().map(|m| m.unit.clone()).collect();
                    if let Some(line) = ci::push_candidate(&*store, repo, set, &state, o.now, &name, &sha, &merged_units) {
                        w.notes.push(line);
                    }
                    pushed = sha;
                }
                Ok(_) => {}
                Err(e) => w.notes.push(format!("hosted CI candidate push skipped: {e:#}")),
            }
        }
        if repo.train.bar_command.trim().is_empty() {
            break;
        }
        bar_runs += 1;
        match bar_phase(store, repo, o, w, &mut budget, &applied, bar_runs)? {
            Bar::Passed => break,
            Bar::Verdict(v) => return Ok(v),
            Bar::Dropped => {
                let max = repo.train.max_bar_runs.max(1);
                if bar_runs >= max {
                    let reason = format!(
                        "bar failed {bar_runs} time(s) (max_bar_runs {max}); the culprits found are off the train, and the tree without them has not had its full bar"
                    );
                    return finish_failed(store, o.now, w, reason);
                }
                w.notes.push(format!("full bar again (run {}) on the train without its culprits", bar_runs + 1));
            }
        }
    }

    // 11. Gates. Each gate runs (with its retries); the rows are compared with the last
    // good run. The new map is stored only when the comparison passes.
    let mut rows: BTreeMap<String, GateStatus> = BTreeMap::new();
    let mut excludes: Vec<String> = Vec::new();
    for (i, cfg) in repo.gate.iter().enumerate() {
        excludes.extend(cfg.exclude.iter().cloned());
        let gate = CommandGate::new(cfg.clone()).with_rss_mb(rss_limit_mb(repo));
        let mut last_run: Option<GateRun> = None;
        for attempt in 0..=cfg.retry {
            let log = w.logs.join(format!("gate-{i}-{attempt}.log"));
            let r = gate.run(&wt, &log);
            let ok = cfg.ok_exit.contains(&r.rc);
            last_run = Some(r);
            if ok {
                break;
            }
        }
        let Some(r) = last_run else { continue };
        if !cfg.ok_exit.contains(&r.rc) {
            return finish_failed(store, o.now, w, format!("gate {} exited {}", cfg.name, r.rc));
        }
        rows.extend(r.rows);
    }
    let last = load_gates(store)?;
    let cmp_cfg = GateCfg { exclude: excludes, ..GateCfg::default() };
    let run = GateRun { rc: 0, rows: rows.clone() };
    if let Err(e) = compare(&cmp_cfg, &run, &last) {
        return finish_failed(store, o.now, w, format!("gate regression: {e}"));
    }
    store.kv_set(GATES_KEY, &serde_json::to_string(&rows)?, wall(o.now))?;

    // 12. Promote. The fix base is written last; everything before it can be redone.
    if let Some(reason) = sweep_hold(&gate, &w.merged, &mut w.notes) {
        return Ok(TrainVerdict::Postponed { reason, clears: SWEEP_CLEARS.into() });
    }
    let name = w.name.clone().unwrap_or_default();
    // D-97: the flow's answer for the promotion. Shadow records a disagreement; on postpones.
    if let Some(cfg) = o.cfg {
        if let Some(why) = kads_dispatch::flow::gate_action(store, cfg, o.now, "train-promote", "train", &format!("promote {name}"), true) {
            return Ok(TrainVerdict::Postponed { reason: why, clears: "the flow rule's condition (kads flow status)".into() });
        }
    }
    let sha = rev_parse(&wt, "HEAD")?;
    // The display version is recorded before any status moves. An attempt that dies after this
    // point finds its own row on retry (same train, same sha), so the ledger stays idempotent.
    if let Some(vcfg) = repo.train.versions.as_ref() {
        let pairs: Vec<(String, String)> = w.merged.iter().map(|m| (m.unit.clone(), m.branch.clone())).collect();
        if let Err(e) = versions::promote(store, vcfg, &name, &w.base, &sha, &pairs, o.now) {
            return finish_failed(store, o.now, w, format!("version ledger refused: {e:#}"));
        }
    }
    for m in &w.merged {
        set_unit_status(store, w.map.as_ref(), &m.unit, UnitStatus::Integrated, &format!("merged into {name}"), o.now)?;
    }
    // D-118: accepted units the new base already holds (skipped as "already in", or sharing a merged branch).
    if let Err(e) = crate::integrated::after_promote(store, w.map.as_ref(), &wt, &name, &sha, wall(o.now)) {
        w.notes.push(format!("already-integrated scan failed: {e:#}"));
    }
    for u in store.units_with_status(&[UnitStatus::Deferred])? {
        let mut reset = u.clone();
        reset.escalation_level = 0;
        store.upsert_unit(&reset)?;
        set_unit_status(
            store,
            w.map.as_ref(),
            &u.id,
            UnitStatus::Queued,
            &format!("requeued at level 1 after {name} was promoted"),
            o.now,
        )?;
    }
    let merged: Vec<String> = w.merged.iter().map(|m| m.unit.clone()).collect();
    record_train(store, w, o.now, "promoted", "", &sha)?;
    store.kv_set(FIX_BASE_KEY, &name, wall(o.now))?;
    store.kv_set("fix_base.source", "kads", wall(o.now))?;
    // After the fix base write (the commit point): a crash before this leaves the repairs pending.
    repair::mark_promoted(store, &base_commit, &name, &applied_repairs, o.now)?;
    // D-166: the post-promotion command, after the commit point (its outcome never undoes the
    // promotion) and before the sweep gate, whose preflight wants the build it installs.
    match crate::integrated::run_hook(store, repo, &wt, &name, &sha, &w.logs.join("after-promote.log"), o.now) {
        Ok(Some(r)) if !r.ok() => w.notes.push(format!("after_promote rc {} (log {})", r.rc, r.log)),
        Ok(_) => {}
        Err(e) => w.notes.push(format!("after_promote result not recorded: {e:#}")),
    }
    if let Some(cfg) = o.sweep.filter(|c| c.enabled) {
        activate_sweep_gate(store, cfg, &name, o.now)?;
    }
    record_event(
        store,
        o.now,
        &format!("train {name} promoted at {sha}: {} merged", merged.len()),
        json!({
            "train": name,
            "sha": sha,
            "merged": merged,
            "reverted": w.settled.iter().filter(|s| s.outcome == "reverted").map(|s| s.unit.clone()).collect::<Vec<_>>(),
            "excluded": w.settled.iter().filter(|s| s.outcome == "excluded").map(|s| s.unit.clone()).collect::<Vec<_>>(),
            "flaky": w.flaky,
            "notes": w.notes,
        }),
    )?;
    if repo.train.remove_merged_worktrees {
        let (removed, kept) = remove_merged_worktrees(store, repo, &wt, &merged);
        if !removed.is_empty() || !kept.is_empty() {
            record_event(
                store,
                o.now,
                &format!("train {name}: removed {} merged worktree(s), kept {}", removed.len(), kept.len()),
                json!({ "train": name, "removed": removed, "kept": kept }),
            )?;
        }
    }
    Ok(TrainVerdict::Promoted { train: name, sha, merged })
}

// ----- build, bar, culprits (stream/train) ------------------------------------------------

/// What one train may still spend on finding culprits: bisections left (`bisect_per_run`) and the
/// merges already taken off (bounded by `max_reverts`).
struct Budget {
    bisects: u32,
    drops: u32,
}

/// The outcome of one full bar run.
enum Bar {
    /// No failure outside the baseline (flaky ones excepted).
    Passed,
    /// Culprits were taken off the train: it must be built and barred again.
    Dropped,
    /// The train ends here with this verdict.
    Verdict(TrainVerdict),
}

/// What a bisection found.
enum Bisected {
    /// The merge at this index of `w.merged` is the first that fails.
    Culprit(usize),
    /// The fix base already fails: no merge is to blame.
    Base,
    /// The merges pass and the verified repairs on top fail.
    Repairs,
    /// The check could not be judged (infrastructure); nothing is blamed.
    Unjudged(String),
}

/// Reason prefix of a train failure that is the machine's, not a merge's: nothing is blamed.
pub const INFRA_REASON: &str = "INFRASTRUCTURE";

/// Why a failed command is the machine's fault rather than the code's: a timeout, the memory budget,
/// a full disk, the out-of-memory killer, a git lock. None when the code may be to blame.
fn infra_failure(run: &Contained, log: &str) -> Option<String> {
    let c = &run.cmd;
    if c.timed_out || c.rc == TIMEOUT_RC {
        return Some("timed out".into());
    }
    if let Some(line) = &run.resource_failure {
        return Some(format!("over its memory budget ({line})"));
    }
    if c.rc == RESOURCE_RC {
        return Some("killed for its memory budget".into());
    }
    let low = log.to_ascii_lowercase();
    for (marker, why) in [
        ("no space left on device", "the disk is full"),
        ("disk quota exceeded", "the disk quota is spent"),
        ("cannot allocate memory", "out of memory"),
        ("out of memory", "out of memory"),
        ("killed signal terminated program", "a compiler was killed (out of memory)"),
        ("index.lock': file exists", "a git lock is held"),
        ("read-only file system", "the file system is read-only"),
    ] {
        if low.contains(marker) {
            return Some(why.into());
        }
    }
    if c.rc == 137 {
        return Some("killed (exit 137)".into());
    }
    None
}

/// Runs the build until it passes, taking off the merge that breaks it each time. The breaking merge
/// is found by bisection over the merges, the fix base first, so a broken base or a machine fault never
/// blames a merge. Returns a verdict when the train ends here.
fn build_phase(
    store: &mut Store,
    repo: &RepoFile,
    o: Opts<'_>,
    w: &mut Work,
    budget: &mut Budget,
    pending: &[RepairRecord],
) -> Result<Option<TrainVerdict>> {
    let cmd = train_build_command(store, repo)?;
    if cmd.trim().is_empty() {
        return Ok(None);
    }
    loop {
        w.seq += 1;
        let log = w.logs.join(format!("build-{}.log", w.seq));
        let run = run_fresh(&cmd, &w.wt, BUILD_TIMEOUT, &log, rss_limit_mb(repo));
        if run.cmd.rc == 0 && !run.cmd.timed_out {
            return Ok(None);
        }
        let text = fs::read_to_string(&log).unwrap_or_default();
        if let Some(why) = infra_failure(&run, &text) {
            let reason = format!("{INFRA_REASON}: the build {why}; no merge is blamed ({})", log.display());
            return finish_failed(store, o.now, w, reason).map(Some);
        }
        if budget.drops >= repo.train.max_reverts {
            let reason = format!("build still broken after {} revert(s) (max_reverts {})", budget.drops, repo.train.max_reverts);
            return finish_failed(store, o.now, w, reason).map(Some);
        }
        if w.merged.is_empty() {
            return finish_failed(store, o.now, w, format!("build fails (rc {}) with no merge left to revert", run.cmd.rc)).map(Some);
        }
        // D-103: a merge touching the file the compiler names is tried first, by reversal; it
        // spends no bisection.
        if try_pin_build(store, repo, o, w, &cmd, &text, pending)? {
            budget.drops += 1;
            continue;
        }
        if budget.bisects == 0 {
            let reason = format!("build broken (rc {}); bisect budget spent (bisect_per_run {}), no merge is blamed", run.cmd.rc, repo.train.bisect_per_run);
            return finish_failed(store, o.now, w, reason).map(Some);
        }
        budget.bisects -= 1;
        let rss = rss_limit_mb(repo);
        let found = bisect(w, !pending.is_empty(), |wt, logs, tag| {
            let log = logs.join(format!("bisect-build-{tag}.log"));
            let r = run_fresh(&cmd, wt, BUILD_TIMEOUT, &log, rss);
            if r.cmd.rc == 0 && !r.cmd.timed_out {
                return Ok(true);
            }
            let text = fs::read_to_string(&log).unwrap_or_default();
            match infra_failure(&r, &text) {
                Some(why) => Err(format!("the build {why} during the bisection ({})", log.display())),
                None => Ok(false),
            }
        })?;
        match found {
            Bisected::Culprit(i) => {
                let branch = w.merged[i].branch.clone();
                w.notes.push(format!("bisect: the build breaks at {branch}"));
                drop_merge(store, repo, o, w, i, "build broke after merge", pending)?;
                budget.drops += 1;
            }
            Bisected::Base => {
                let base = w.base.clone();
                return finish_failed(store, o.now, w, format!("the fix base {base} does not build; no merge is blamed")).map(Some);
            }
            Bisected::Repairs => {
                return finish_failed(store, o.now, w, "the merges build and the verified repairs on top do not; no merge is blamed".into()).map(Some);
            }
            Bisected::Unjudged(why) => {
                return finish_failed(store, o.now, w, format!("{INFRA_REASON}: {why}; no merge is blamed")).map(Some);
            }
        }
    }
}

/// One full bar run and what follows from it: each new failure (not in the baseline) is retried alone
/// (a pass is load, not the change), pinned by reversal to a merge touching a file named after it, or
/// bisected to the merge that introduces it. A culprit is taken off; a failure no merge introduces ends
/// the train without blaming anyone.
#[allow(clippy::too_many_arguments)]
fn bar_phase(
    store: &mut Store,
    repo: &RepoFile,
    o: Opts<'_>,
    w: &mut Work,
    budget: &mut Budget,
    pending: &[RepairRecord],
    run_no: u32,
) -> Result<Bar> {
    let jobs = bar_jobs(store, repo)?;
    let cmd = repo.train.bar_command.replace("{jobs}", &jobs.to_string());
    let log = if run_no <= 1 { w.logs.join("bar.log") } else { w.logs.join(format!("bar-{run_no}.log")) };
    w.bar_log = log.clone();
    let run = run_fresh(&cmd, &w.wt, BAR_TIMEOUT, &log, rss_limit_mb(repo));
    let c = &run.cmd;
    if c.timed_out {
        return finish_failed(store, o.now, w, format!("bar timed out after {}s", BAR_TIMEOUT.as_secs())).map(Bar::Verdict);
    }
    if let Some(line) = &run.resource_failure {
        return finish_failed(store, o.now, w, format!("{RESOURCE_REASON}: bar over its memory budget ({line})")).map(Bar::Verdict);
    }
    let text = fs::read_to_string(&log).unwrap_or_default();
    let failing = failing_tests(&text)?;
    if let Err(why) = judge_bar(&text, c.rc, &failing) {
        let reason = if c.rc != 0 && failing.is_empty() {
            bar_no_test_reason(c.rc, &text, &w.wt, !repo.train.full_build_command.trim().is_empty())
        } else {
            format!("bar output rejected: {why}")
        };
        return finish_failed(store, o.now, w, reason).map(Bar::Verdict);
    }
    let baseline: BTreeSet<String> = read_list(Path::new(&repo.repo.path), &repo.train.baseline_file)?.into_iter().collect();
    let mut dropped = false;
    for name in failing.difference(&baseline) {
        w.seq += 1;
        // Passing alone means the failure was load, not the change (D-114): the test is recorded as
        // flaky and the train goes on. Failing alone too, it is a real failure and is blamed below.
        match focused_passes(repo, &w.wt, &w.logs, name, w.seq) {
            Some((true, log)) => {
                w.notes.push(format!("{name} failed in the bar and passed alone ({}): flaky, not a failure", log.display()));
                w.flaky.push(name.clone());
                continue;
            }
            Some((false, log)) => w.notes.push(format!("{name} failed alone too ({})", log.display())),
            None => w.notes.push(format!("{name} not rerun alone: no [train] alone_command or [commands] test_focused")),
        }
        if try_pin(store, repo, o, w, name, pending)? {
            dropped = true;
            continue;
        }
        if budget.drops >= repo.train.max_reverts {
            w.notes.push(format!("cannot bisect {name}: {} merge(s) already taken off (max_reverts {})", budget.drops, repo.train.max_reverts));
        } else if !repo.commands.test_focused.trim().is_empty() && budget.bisects > 0 && !w.merged.is_empty() {
            budget.bisects -= 1;
            let build = repo.commands.build.clone();
            let focused = repo.commands.test_focused.replace("{tests}", name);
            let rss = rss_limit_mb(repo);
            let found = bisect(w, !pending.is_empty(), |wt, logs, tag| {
                if !build.trim().is_empty() {
                    let blog = logs.join(format!("bisect-build-{tag}.log"));
                    let b = run_fresh(&build, wt, BUILD_TIMEOUT, &blog, rss);
                    if b.cmd.rc != 0 || b.cmd.timed_out {
                        let text = fs::read_to_string(&blog).unwrap_or_default();
                        let why = infra_failure(&b, &text).unwrap_or_else(|| format!("does not build (rc {})", b.cmd.rc));
                        return Err(format!("a bisection step {why} ({})", blog.display()));
                    }
                }
                let flog = logs.join(format!("bisect-focused-{tag}.log"));
                let f = run_fresh(&focused, wt, FOCUSED_TIMEOUT, &flog, rss);
                if f.cmd.rc == 0 && !f.cmd.timed_out {
                    return Ok(true);
                }
                let text = fs::read_to_string(&flog).unwrap_or_default();
                match infra_failure(&f, &text) {
                    Some(why) => Err(format!("the focused test {why} ({})", flog.display())),
                    None => Ok(false),
                }
            })?;
            match found {
                Bisected::Culprit(i) => {
                    let branch = w.merged[i].branch.clone();
                    w.notes.push(format!("bisect: {name} first fails at {branch}"));
                    drop_merge(store, repo, o, w, i, &format!("pinned by test {name}"), pending)?;
                    budget.drops += 1;
                    dropped = true;
                    continue;
                }
                Bisected::Base => {
                    let listed = if repo.train.baseline_file.trim().is_empty() {
                        "set [train] baseline_file and list it there".to_string()
                    } else {
                        format!("list it in {}", repo.train.baseline_file)
                    };
                    let reason = format!("new failure {name} also fails on the fix base {}; no merge is blamed (fix it, or {listed})", w.base);
                    ensure_testfix(store, o.now, name)?;
                    return finish_failed(store, o.now, w, reason).map(Bar::Verdict);
                }
                Bisected::Repairs => {
                    let reason = format!("new failure {name} comes from the verified repairs on top of the merges; no merge is blamed");
                    return finish_failed(store, o.now, w, reason).map(Bar::Verdict);
                }
                Bisected::Unjudged(why) => {
                    return finish_failed(store, o.now, w, format!("{INFRA_REASON}: {why}; no merge is blamed")).map(Bar::Verdict);
                }
            }
        }
        ensure_testfix(store, o.now, name)?;
        return finish_failed(store, o.now, w, format!("unpinned new failure {name}")).map(Bar::Verdict);
    }
    Ok(if dropped { Bar::Dropped } else { Bar::Passed })
}

/// Finds the first merge whose state fails `good`, by bisection over the states the train branch went
/// through: the fix base (state 0), then after each merge. The base is checked first, and with
/// verified repairs on top the last merge state too (the head with repairs is the one known to fail).
/// The worktree is put back on the train branch whatever happens. `good` gets the worktree, the log
/// directory and a tag; `Err` from it means the state could not be judged.
fn bisect(
    w: &mut Work,
    with_repairs: bool,
    mut good: impl FnMut(&Path, &Path, &str) -> std::result::Result<bool, String>,
) -> Result<Bisected> {
    let name = w.name.clone().unwrap_or_default();
    let mut states: Vec<String> = vec![w.base_commit.clone()];
    states.extend(w.merged.iter().map(|m| m.merge_sha.clone()));
    let n = w.merged.len();
    let wt = w.wt.clone();
    let logs = w.logs.clone();
    let round = w.seq;
    let mut judge = |k: usize| -> Result<std::result::Result<bool, String>> {
        git(&wt, &["checkout", "-q", "--detach", states[k].as_str()])?;
        Ok(good(&wt, &logs, &format!("{round}-{k}")))
    };
    let result = (|| -> Result<Bisected> {
        match judge(0)? {
            Err(why) => return Ok(Bisected::Unjudged(why)),
            Ok(false) => return Ok(Bisected::Base),
            Ok(true) => {}
        }
        if with_repairs {
            match judge(n)? {
                Err(why) => return Ok(Bisected::Unjudged(why)),
                Ok(true) => return Ok(Bisected::Repairs),
                Ok(false) => {}
            }
        }
        let (mut lo, mut hi) = (0usize, n);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            match judge(mid)? {
                Err(why) => return Ok(Bisected::Unjudged(why)),
                Ok(true) => lo = mid,
                Ok(false) => hi = mid,
            }
        }
        Ok(Bisected::Culprit(hi - 1))
    })();
    git(&w.wt, &["checkout", "-q", name.as_str()])?;
    result
}

/// Takes merge `idx` off the train: the train branch is rebuilt from the fix base with the other
/// merges (in order) and the verified repairs, so the history stays a plain series of merges and a
/// later bisection sees no revert. The culprit goes to its port job with `reason`. A merge that no
/// longer applies in the new order is sent back for a rebase like any conflict.
fn drop_merge(
    store: &mut Store,
    repo: &RepoFile,
    o: Opts<'_>,
    w: &mut Work,
    idx: usize,
    reason: &str,
    pending: &[RepairRecord],
) -> Result<()> {
    let victim = w.merged.remove(idx);
    let name = w.name.clone().unwrap_or_default();
    git(&w.wt, &["reset", "-q", "--hard", w.base_commit.as_str()])?;
    let keep = std::mem::take(&mut w.merged);
    for m in keep {
        merge_one(store, repo, o, w, m.unit, m.branch, m.head, m.generated)?;
    }
    // D-140: a repair made for this culprit (its culprit hand-off) has nothing to apply to once the
    // culprit is off; it is set aside, so it neither aborts the rebuild nor brings the culprit back.
    let keep_repairs = repairs_without_culprit(store, &victim.unit, pending, &name, o.now, &mut w.notes)?;
    repair::apply(&w.wt, &name, &keep_repairs)?;
    if let Some(test) = reason.strip_prefix("pinned by test ") {
        match w.culprits.iter_mut().find(|c| c.unit == victim.unit && c.head == victim.head) {
            Some(c) => c.tests.push(test.to_string()),
            None => w.culprits.push(handoff::Culprit {
                unit: victim.unit.clone(),
                branch: victim.branch.clone(),
                head: victim.head.clone(),
                merge_sha: victim.merge_sha.clone(),
                tests: vec![test.to_string()],
                bar_log: w.bar_log.display().to_string(),
            }),
        }
    }
    let base = w.base.clone();
    // D-159: a test-pinned culprit that goes to the train supervisor (D-140) is not also queued as a
    // port job: the supervisor repairs it at once, and a fix lane redoing the same branch spent queue
    // capacity on work the repair makes void (2026-11-23/24: new-p10-89-port, Q050-305-port, ...). It
    // waits as port-pending until its repair brings it back. A head already handed off once (pinned
    // again after its repair) goes to its port job as before.
    let to_supervisor = o.cfg.is_some()
        && repo.train.handoff.enabled
        && repo.train.handoff.culprits
        && reason.starts_with("pinned by test ")
        && !handoff::culprit_handed_off(store, &victim.unit, &victim.head)?;
    if to_supervisor && store.get_unit(&victim.unit)?.is_some() {
        let why = format!("{reason}; handed to the train supervisor, no port job (D-159)");
        set_unit_status(store, w.map.as_ref(), &victim.unit, UnitStatus::PortPending, &why, o.now)?;
        w.notes.push(format!("{}: handed to the train supervisor, no port job", victim.unit));
    } else {
        port_pending(store, w.map.as_ref(), &victim.unit, reason, &base, o.now, &mut w.notes)?;
    }
    w.notes.push(format!("took {} off the train: {reason}", victim.branch));
    // The prevention job groups recurring culprit reasons (STRUCTURE.md item b).
    record_event(
        store,
        o.now,
        &format!("culprit {} taken off {name}: {reason}", victim.unit),
        json!({"culprit": victim.unit, "branch": victim.branch, "reason": reason, "train": name}),
    )?;
    w.settled.push(Settled { unit: victim.unit, branch: victim.branch, sha: victim.head, outcome: "reverted" });
    Ok(())
}

/// The repairs of `pending` still pending, without those made for `culprit` (D-140): those are set
/// aside (status `set-aside`, with a train event and a notice), because their culprit is off the train.
fn repairs_without_culprit(
    store: &mut Store,
    culprit: &str,
    pending: &[RepairRecord],
    train: &str,
    now: DateTime<Utc>,
    notes: &mut Vec<String>,
) -> Result<Vec<RepairRecord>> {
    let mut keep = Vec::new();
    for r in pending {
        let for_culprit = handoff::culprit_of_repair(store, &r.source_head)?.is_some_and(|(unit, _)| unit == culprit);
        if for_culprit {
            if store.set_repair_status(&r.id, kads_store::REPAIR_PENDING, kads_store::REPAIR_SET_ASIDE, now)? {
                let text = format!("Train repair {} ({}) set aside: its culprit {culprit} was taken off {train} again", r.id, r.summary);
                store.append_event(&EventRecord::new(EventKind::Train, "train", text.clone()).at(now).data(json!({ "repair": r.id, "culprit": culprit })))?;
                store.append_event(
                    &EventRecord::new(EventKind::Notify, "train", text).at(now).data(json!({ "severity": "pipeline", "category": "train" })),
                )?;
            }
            notes.push(format!("repair {} set aside: its culprit {culprit} is off the train", r.id));
            continue;
        }
        if store.repair(&r.id)?.is_some_and(|row| row.status == kads_store::REPAIR_PENDING) {
            keep.push(r.clone());
        }
    }
    Ok(keep)
}

/// Merges one branch onto the train branch. A merge that fails is aborted and its unit is sent back
/// for a rebase; a merge that changes nothing is settled as `noop`.
#[allow(clippy::too_many_arguments)]
fn merge_one(
    store: &mut Store,
    repo: &RepoFile,
    o: Opts<'_>,
    w: &mut Work,
    unit: String,
    branch: String,
    head: String,
    generated: bool,
) -> Result<()> {
    let wt = w.wt.clone();
    let before = rev_parse(&wt, "HEAD")?;
    let union = union_args(repo)?;
    let mut args: Vec<&str> = union.iter().map(String::as_str).collect();
    args.extend(["merge", "--no-ff", "--no-edit"]);
    if generated {
        args.extend(["-X", "ours"]);
    }
    args.push(head.as_str());
    let r = git_rc(&wt, &args)?;
    if r.rc != 0 {
        let files = git(&wt, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
        let _ = git_rc(&wt, &["merge", "--abort"]);
        ensure_clean(&wt)?;
        let why = if files.trim().is_empty() { r.stderr.trim().to_string() } else { summarize(&lines(&files)) };
        let base = w.base.clone();
        let outcome = route_conflict(store, repo, w.map.as_ref(), &unit, &format!("train merge conflict: {why}"), &base, o.now, &mut w.notes)?;
        w.settled.push(Settled { unit, branch, sha: head, outcome });
        return Ok(());
    }
    let after = rev_parse(&wt, "HEAD")?;
    if after == before {
        w.settled.push(Settled { unit, branch, sha: head, outcome: "noop" });
        return Ok(());
    }
    w.merged.push(Merged { unit, branch, head, merge_sha: after, generated });
    Ok(())
}

/// kv key of an issue's train-conflict count.
fn conflict_key(unit: &str) -> String {
    format!("train.conflicts.{}", kads_core::records::issue_id(unit))
}

/// How many trains have found this unit's issue conflicting so far.
fn conflict_count(store: &Store, unit: &str) -> Result<u32> {
    Ok(store.kv_get(&conflict_key(unit))?.and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Sends a conflicting unit back for a rebase onto `base` (its port job, or for a port unit a rework of
/// itself), counting the conflict against its issue. Past `[train] max_port_attempts` conflicts the
/// unit is held with the files as the reason, so an issue that conflicts with every train stops costing
/// sessions. Returns the member outcome (`excluded`, or `held`).
#[allow(clippy::too_many_arguments)]
fn route_conflict(
    store: &mut Store,
    repo: &RepoFile,
    map: Option<&StatusMap>,
    unit: &str,
    reason: &str,
    base: &str,
    now: DateTime<Utc>,
    notes: &mut Vec<String>,
) -> Result<&'static str> {
    let Some(u) = store.get_unit(unit)? else {
        return Ok("excluded");
    };
    let n = conflict_count(store, unit)? + 1;
    store.kv_set(&conflict_key(unit), &n.to_string(), now)?;
    let max = repo.train.max_port_attempts;
    if max > 0 && n > max {
        let why = format!("{reason}; conflicted with {n} trains (max_port_attempts {max}), held: rebase it onto {base} by hand or drop it");
        set_unit_status(store, map, unit, UnitStatus::Held, &why, now)?;
        notes.push(format!("{unit} held: {n} train conflicts"));
        return Ok("held");
    }
    if u.kind == UnitKind::Port {
        let mut port = u.clone();
        if let Some(obj) = port.data.as_object_mut() {
            obj.insert("target_base".into(), json!(base));
            obj.insert("reason".into(), json!(reason));
        }
        port.updated_at = now;
        store.upsert_unit(&port)?;
        set_unit_status(store, map, unit, UnitStatus::Rework, &format!("{reason}; rebase onto {base}"), now)?;
        return Ok("excluded");
    }
    port_pending(store, map, unit, reason, base, now, notes)?;
    Ok("excluded")
}

/// The last dry run's plan in this process, one line per branch and note.
static DRY_RUN_REPORT: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Takes the plan of the last dry run in this process (empty when none ran or it stopped early).
pub fn take_dry_run_report() -> Vec<String> {
    DRY_RUN_REPORT.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

// ----- crash recovery and locks (stream/train) --------------------------------------------

/// kv key of the train attempt in progress: written when the train branch is cut, removed when the
/// attempt ends. Present at the start of a train means the last one died mid-way.
pub const ATTEMPT_KEY: &str = "train.attempt";

/// The attempt in progress, as recorded in [`ATTEMPT_KEY`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AttemptRec {
    name: String,
    base: String,
    wt: String,
    started: String,
    logs: String,
    /// Set when the attempt ended (with its verdict recorded) but its cleanup left the worktree
    /// unclean (D-168): what was left. Empty for an attempt whose process died.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    left: String,
}

/// Whether the process that wrote a train lock is still the one running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockOwner {
    /// The writer is alive (same pid, same start time).
    Alive,
    /// The writer is gone: the lock is left over from a crash or a restart.
    Gone,
    /// An old-style lock without the start time: only its age can be judged.
    Unknown,
}

/// Start time of a process in clock ticks since boot (field 22 of `/proc/<pid>/stat`).
fn proc_start(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// Set while this process runs a train: a lock naming this process is stale when it is not set.
static IN_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Clears [`IN_PROCESS`] when the train ends, panics included.
struct InProcess;

impl Drop for InProcess {
    fn drop(&mut self) {
        IN_PROCESS.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The lock value this process writes: `<pid> <started> <process start ticks>`.
fn lock_value(now: DateTime<Utc>) -> String {
    let pid = std::process::id();
    format!("{pid} {} {}", ts(now), proc_start(pid).unwrap_or(0))
}

/// Who holds a train lock, judged from its value.
pub fn lock_owner(value: &str) -> LockOwner {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let (Some(pid), Some(start)) = (
        parts.first().and_then(|p| p.parse::<u32>().ok()),
        parts.get(2).and_then(|s| s.parse::<u64>().ok()),
    ) else {
        return LockOwner::Unknown;
    };
    if pid == std::process::id() && !IN_PROCESS.load(std::sync::atomic::Ordering::SeqCst) {
        return LockOwner::Gone;
    }
    match proc_start(pid) {
        Some(s) if s == start => LockOwner::Alive,
        _ => LockOwner::Gone,
    }
}

/// The age in minutes of a git `index.lock` in the worktree, when one exists.
fn index_lock(wt: &Path) -> Option<(PathBuf, i64)> {
    let dir = git(wt, &["rev-parse", "--absolute-git-dir"]).ok()?;
    let lock = PathBuf::from(dir.trim()).join("index.lock");
    let modified = fs::metadata(&lock).ok()?.modified().ok()?;
    let age = std::time::SystemTime::now().duration_since(modified).map(|d| d.as_secs() / 60).unwrap_or(0);
    Some((lock, i64::try_from(age).unwrap_or(i64::MAX)))
}

/// Minutes after which an `index.lock` left by a crashed train is removed.
const STALE_INDEX_LOCK_MIN: i64 = 10;

/// Cleans up after a train that died mid-way (its attempt record is still there): aborts any merge,
/// revert or cherry-pick, removes an `index.lock` older than ten minutes, resets the worktree when it
/// is still on the dead train's own branch and switches it back to the fix base, and records the
/// attempt as aborted. The dead train's branch stays (the next train renames it). Returns what was
/// done, or None when no attempt was left over.
fn recover_crashed(store: &Store, now: DateTime<Utc>) -> Result<Option<String>> {
    let Some(text) = store.kv_get(ATTEMPT_KEY)? else {
        return Ok(None);
    };
    let Ok(rec) = serde_json::from_str::<AttemptRec>(&text) else {
        store.kv_delete(ATTEMPT_KEY)?;
        return Ok(Some("an unreadable attempt record was dropped".into()));
    };
    let wt = PathBuf::from(&rec.wt);
    let mut done: Vec<String> = Vec::new();
    if wt.is_dir() {
        if let Some((lock, age)) = index_lock(&wt) {
            if age >= STALE_INDEX_LOCK_MIN && fs::remove_file(&lock).is_ok() {
                done.push(format!("removed a {age} min old git index.lock"));
            }
        }
        for op in ["merge", "revert", "cherry-pick"] {
            if git_rc(&wt, &[op, "--abort"]).is_ok_and(|o| o.rc == 0) {
                done.push(format!("aborted a {op}"));
            }
        }
        let head = git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
        let head = head.trim();
        if head == rec.name || head == "HEAD" {
            // Only the dead train's own branch (or a bisection's detached head) is reset. What the
            // reset throws away is saved first (D-168); a tree that cannot be saved is not reset.
            let porcelain = git(&wt, &["status", "--porcelain"]).unwrap_or_default();
            let mut saved_ok = true;
            if !porcelain.trim().is_empty() {
                let dir = PathBuf::from(&rec.logs).join("left-dirty");
                match save_forensics(&wt, &dir, &porcelain) {
                    Ok(()) => done.push(format!("saved the uncommitted changes to {}", dir.join(DIRTY_PATCH).display())),
                    Err(e) => {
                        saved_ok = false;
                        done.push(format!("not reset: the uncommitted changes could not be saved to {} ({e:#})", dir.display()));
                    }
                }
            }
            if saved_ok && git_rc(&wt, &["reset", "-q", "--hard"]).is_ok_and(|o| o.rc == 0) {
                done.push("reset the dead train's tree".into());
            }
            if saved_ok
                && git_rc(&wt, &["checkout", "-q", rec.base.as_str()]).is_ok_and(|o| o.rc == 0)
                && on_base_clean(&wt, &rec.base)
            {
                done.push(format!("switched back to {}", rec.base));
            }
        }
    } else {
        done.push(format!("worktree {} is missing", wt.display()));
    }
    let undone = if done.is_empty() { "nothing to undo".to_string() } else { done.join(", ") };
    if !rec.left.is_empty() {
        // The attempt ended with its verdict recorded; only its cleanup failed (D-168). No second
        // `trains` row: the event says what was cleaned now.
        let reason = format!("the worktree was left {} by its cleanup; recovered: {undone}", rec.left);
        record_event(store, now, &format!("train {} {reason}", rec.name), json!({ "train": rec.name, "recovered": done, "left": rec.left }))?;
        store.kv_delete(ATTEMPT_KEY)?;
        return Ok(Some(reason));
    }
    let reason = format!("crashed mid-train (the process that ran it is gone); recovered: {undone}");
    let started = DateTime::parse_from_rfc3339(&rec.started).ok().map(|t| t.with_timezone(&Utc));
    let w = Work {
        base: rec.base.clone(),
        wt,
        name: Some(rec.name.clone()),
        started,
        logs: PathBuf::from(&rec.logs),
        ..Work::default()
    };
    record_train(store, &w, now, "aborted", &reason, "")?;
    record_event(store, now, &format!("train {} {reason}", rec.name), json!({ "train": rec.name, "recovered": done }))?;
    store.kv_delete(ATTEMPT_KEY)?;
    Ok(Some(reason))
}

// ----- a dirty train worktree (D-168) ----------------------------------------------------

/// Reason of a train postponed because its worktree has uncommitted changes. Every such reason starts
/// with it (`kads health` counts them, [`dirty_streak`]).
pub const DIRTY_REASON: &str = "train worktree not clean";
/// What clears a dirty worktree the train leaves alone.
const DIRTY_CLEARS: &str = "clean or reset the train worktree";
/// File names of the evidence saved before a dirty worktree is cleaned.
const DIRTY_PATCH: &str = "dirty.patch";

/// What the dirty-worktree check decided.
enum Heal {
    /// Saved, cleaned and back on the fix base; the note says where the changes went.
    Cleaned(String),
    /// The train waits.
    Postpone(TrainVerdict),
}

/// Whether `head` (from `rev-parse --abbrev-ref HEAD`) is the train's own: a detached head (`HEAD`), or
/// a branch named by the `[branches] train` template (`050/m0-train-{n}`), also as renamed by a later
/// train (`<name>-attempt-<stamp>`).
pub fn is_train_head(template: &str, head: &str) -> bool {
    if head == "HEAD" {
        return true;
    }
    let t = template.trim();
    if t.is_empty() {
        return false;
    }
    let src = regex::escape(t).replace(r"\{n\}", r"\d+");
    Regex::new(&format!(r"^{src}(-attempt-\d+)?$")).is_ok_and(|re| re.is_match(head))
}

/// Why the disk is too full for the train to write anything: below `[resources] disk_floor_gb`, or a
/// btrfs floor (D-163). Returns the postpone reason and what clears it.
fn disk_block(repo: &RepoFile, o: Opts<'_>) -> Option<(String, String)> {
    if let Some(free) = o.disk_free_gb {
        let floor = repo.resources.disk_floor_gb;
        if free < floor {
            return Some((format!("only {free:.1} GB free"), format!("free disk above the floor ({floor:.1} GB)")));
        }
    }
    // Btrfs chunk allocation: a train writes refs and build trees; with metadata unable to grow those
    // writes fail with ENOSPC however much `df` shows.
    let set = o.cfg?;
    let res = &repo.resources;
    let root = if res.disk_path.trim().is_empty() { kads_job::brief::repo_path(set) } else { PathBuf::from(res.disk_path.trim()) };
    let reason = kads_quota::resources::btrfs_space(&root).and_then(|s| kads_quota::resources::btrfs::floor_reason(&s, res))?;
    Some((reason, "btrfs metadata headroom and unallocated space above their [resources] floors (btrfs balance)".into()))
}

/// Saves what a clean-up of `wt` would throw away into `dir`: `dirty.patch` (`git diff --binary HEAD`,
/// written by git itself so binary content survives), `status.txt` (`git status --porcelain`),
/// `untracked.txt` (the untracked, not ignored, files) and `head.txt`. Fails when any of it cannot be
/// written; the caller then cleans nothing.
fn save_forensics(wt: &Path, dir: &Path, porcelain: &str) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::write(dir.join("status.txt"), porcelain).context("writing status.txt")?;
    let head = git(wt, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let sha = git(wt, &["rev-parse", "HEAD"]).unwrap_or_default();
    fs::write(dir.join("head.txt"), format!("{}\n{}\n", head.trim(), sha.trim())).context("writing head.txt")?;
    let patch = dir.join(DIRTY_PATCH);
    let patch_arg = format!("--output={}", patch.display());
    let out = git_rc(wt, &["diff", "--binary", patch_arg.as_str(), "HEAD"])?;
    if out.rc != 0 {
        bail!("git diff HEAD exited {}: {}", out.rc, last_line(&out.stderr));
    }
    let untracked = git(wt, &["ls-files", "--others", "--exclude-standard"])?;
    fs::write(dir.join("untracked.txt"), untracked).context("writing untracked.txt")?;
    Ok(())
}

/// The last non-empty line of a command's output, for a one-line reason.
fn last_line(text: &str) -> String {
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
}

/// Whether the worktree is on `base` with nothing uncommitted: the branch itself, or (for a base that
/// is not a local branch) a detached head at its commit.
fn on_base_clean(wt: &Path, base: &str) -> bool {
    let clean = git(wt, &["status", "--porcelain"]).is_ok_and(|s| s.trim().is_empty());
    let head = git(wt, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let head = head.trim();
    let on = head == base
        || (head == "HEAD"
            && !branch_exists(wt, base).unwrap_or(true)
            && matches!((rev_parse(wt, "HEAD"), rev_parse(wt, &format!("{base}^{{commit}}"))), (Ok(a), Ok(b)) if a == b));
    clean && on
}

/// A short account of the worktree's state, for a reason that says it could not be cleaned.
fn worktree_state(wt: &Path) -> String {
    let head = git(wt, &["rev-parse", "--abbrev-ref", "HEAD"]).map(|h| h.trim().to_string()).unwrap_or_else(|_| "unreadable".into());
    match git(wt, &["status", "--porcelain"]) {
        Ok(s) => format!("HEAD {head}, {} uncommitted path(s)", s.lines().filter(|l| !l.trim().is_empty()).count()),
        Err(_) => format!("HEAD {head}, status unreadable"),
    }
}

/// Switches the worktree back to the fix base after an attempt and verifies it. When the checkout
/// leaves it elsewhere or dirty and it is still on the attempt's own branch (or a bisection's detached
/// head), that tree is the train's own work: it is reset and the checkout tried again. Any other branch
/// is left as it is. `Err` describes where the worktree was left.
fn back_to_base(wt: &Path, base: &str, name: &str) -> std::result::Result<(), String> {
    let first = git_rc(wt, &["checkout", "-q", base]);
    if on_base_clean(wt, base) {
        return Ok(());
    }
    let head = git(wt, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    if head.trim() == name || head.trim() == "HEAD" {
        let _ = git_rc(wt, &["reset", "-q", "--hard"]);
        let _ = git_rc(wt, &["checkout", "-q", base]);
        if on_base_clean(wt, base) {
            return Ok(());
        }
    }
    let why = match first {
        Ok(o) if o.rc != 0 => format!(" (checkout: {})", last_line(&o.stderr)),
        Err(e) => format!(" (checkout: {e:#})"),
        Ok(_) => String::new(),
    };
    Err(format!("{}{why}", worktree_state(wt)))
}

/// The dirty-worktree check at the start of a train (D-168). Cleans only the train's own leftovers: on
/// a train branch or a detached head, above the disk floors, with the changes saved first under the
/// train logs (`dirty-<stamp>/`). Then `reset --hard`, `clean -fd` (never `-x`: the ignored build tree
/// stays) and a checkout of the fix base, verified, and a `train` event naming the saved patch. Any
/// other branch, a dry run, a full disk, or a git step that fails postpones the train with a reason
/// that starts with [`DIRTY_REASON`] and says why.
fn heal_dirty(store: &Store, repo: &RepoFile, o: Opts<'_>, wt: &Path, base: &str, porcelain: &str) -> Heal {
    let postpone = |reason: String, clears: String| Heal::Postpone(TrainVerdict::Postponed { reason, clears });
    let head = match git_rc(wt, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        Ok(out) if out.rc == 0 => out.stdout.trim().to_string(),
        _ => return postpone(DIRTY_REASON.into(), DIRTY_CLEARS.into()),
    };
    if !is_train_head(&repo.branches.train, &head) {
        // Possibly a person's work: never touched.
        return postpone(DIRTY_REASON.into(), DIRTY_CLEARS.into());
    }
    let on = if head == "HEAD" { "a detached HEAD".to_string() } else { format!("train branch {head}") };
    if o.dry_run {
        return postpone(format!("{DIRTY_REASON} (on {on}; a real train saves the changes and cleans it)"), DIRTY_CLEARS.into());
    }
    if let Some((why, clears)) = disk_block(repo, o) {
        return postpone(format!("{DIRTY_REASON} (on {on}); not cleaned: {why}"), format!("{clears}; then the next train cleans it"));
    }
    let dir = train_logs_root(repo, o.cfg).join(format!("dirty-{}", o.now.format("%Y%m%dT%H%M%S%3fZ")));
    if let Err(e) = save_forensics(wt, &dir, porcelain) {
        return postpone(
            format!("{DIRTY_REASON} (on {on}); not cleaned: the changes could not be saved to {}: {e:#}", dir.display()),
            "free disk (the changes are saved before anything is cleaned); then the next train cleans it".into(),
        );
    }
    let steps: [&[&str]; 3] = [&["reset", "-q", "--hard"], &["clean", "-f", "-d", "-q"], &["checkout", "-q", base]];
    for args in steps {
        let failed = match git_rc(wt, args) {
            Ok(out) if out.rc == 0 => None,
            Ok(out) => Some(format!("exit {}: {}", out.rc, last_line(&out.stderr))),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(why) = failed {
            return postpone(
                format!("{DIRTY_REASON} (on {on}); cleaning failed at git {}: {why}", args.join(" ")),
                format!("the cause is fixed (a full disk?); the next train cleans it again (changes saved in {})", dir.display()),
            );
        }
    }
    if !on_base_clean(wt, base) {
        return postpone(
            format!("{DIRTY_REASON} (on {on}); cleaning left {} instead of a clean {base}", worktree_state(wt)),
            format!("clean the train worktree by hand (changes saved in {})", dir.display()),
        );
    }
    let patch = dir.join(DIRTY_PATCH);
    let files = porcelain.lines().filter(|l| !l.trim().is_empty()).count();
    let note = format!(
        "the train worktree was dirty on {on} ({files} path(s)): changes saved to {}, reset, cleaned and switched to {base}",
        patch.display()
    );
    let _ = record_event(
        store,
        o.now,
        &format!("train worktree cleaned: {note}"),
        json!({ "dirty_worktree": { "head": head, "base": base, "paths": files, "patch": patch.display().to_string(), "saved": dir.display().to_string() } }),
    );
    Heal::Cleaned(note)
}

/// What an ended attempt left in the worktree that the next train must clean up, or None when the
/// worktree is verified clean (D-168): uncommitted changes, a detached head, or (for a failed or aborted
/// attempt, which switches back to the fix base) still being on its own branch. A promoted train stays
/// on its branch (the new fix base), and a postponed one may: neither is left over.
fn leftover(w: &Work, verdict: &TrainVerdict) -> Option<String> {
    let name = w.name.as_deref()?;
    let porcelain = match git_rc(&w.wt, &["status", "--porcelain"]) {
        Ok(out) if out.rc == 0 => out.stdout,
        _ => return Some("in a state git could not read".into()),
    };
    let n = porcelain.lines().filter(|l| !l.trim().is_empty()).count();
    if n > 0 {
        return Some(format!("dirty ({n} uncommitted path(s))"));
    }
    let head = git(&w.wt, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let head = head.trim();
    if head == "HEAD" {
        return Some("on a detached HEAD".into());
    }
    if head == name && matches!(verdict, TrainVerdict::Failed { .. } | TrainVerdict::Aborted { .. }) {
        return Some(format!("on its own branch {name} instead of {}", w.base));
    }
    None
}

/// Keeps the attempt record of an attempt whose worktree was left unclean, marked with what was left,
/// so the next train's [`recover_crashed`] cleans it; and says so in a `train` event.
fn keep_attempt(store: &Store, now: DateTime<Utc>, w: &Work, left: &str) {
    let name = w.name.clone().unwrap_or_default();
    if let Ok(Some(text)) = store.kv_get(ATTEMPT_KEY) {
        if let Ok(mut rec) = serde_json::from_str::<AttemptRec>(&text) {
            rec.left = left.to_string();
            if let Ok(t) = serde_json::to_string(&rec) {
                let _ = store.kv_set(ATTEMPT_KEY, &t, wall(now));
            }
        }
    }
    let _ = record_event(
        store,
        now,
        &format!("train {name}: the worktree was left {left}; the attempt record is kept so the next train cleans it"),
        json!({ "attempt_kept": name, "left": left }),
    );
}

/// A run of train attempts postponed for a dirty worktree, newest last (D-168).
#[derive(Debug, Clone)]
pub struct DirtyStreak {
    /// Postponed attempts in a row, counting back from the newest attempt.
    pub count: usize,
    /// When the first of them was postponed.
    pub since: DateTime<Utc>,
    /// The newest one's reason.
    pub reason: String,
}

/// The current run of train attempts postponed with [`DIRTY_REASON`], from the `train` events: the
/// newest attempt events counted back until one that is anything else (another verdict, a train that
/// ran, a recovery, a cleaned worktree). None when the newest attempt was not such a postponement.
pub fn dirty_streak(store: &Store) -> Option<DirtyStreak> {
    let events = store.events(&EventFilter { kind: Some(EventKind::Train), limit: Some(200), ..Default::default() }).ok()?;
    let mut count = 0usize;
    let mut since = None;
    let mut reason = None;
    for e in events.iter().rev() {
        if let Some(v) = e.data.get("train_verdict").and_then(serde_json::Value::as_str) {
            let r = e.data.get("reason").and_then(serde_json::Value::as_str).unwrap_or("");
            if v == "postponed" && r.starts_with(DIRTY_REASON) {
                count += 1;
                since = Some(e.at);
                reason.get_or_insert_with(|| r.to_string());
                continue;
            }
            break;
        }
        if e.data.get("train").is_some() || e.data.get("dirty_worktree").is_some() {
            break;
        }
    }
    (count > 0).then(|| DirtyStreak { count, since: since.unwrap_or_default(), reason: reason.unwrap_or_default() })
}

/// The train worktree: `[train] worktree`, or the repository itself when that is unset.
pub fn train_worktree(repo: &RepoFile) -> PathBuf {
    worktree(repo)
}

// ----- Terra sweep gate (D-57) -----------------------------------------------------------

/// What a postponed train is told to wait for (the `clears` of the verdict).
const SWEEP_CLEARS: &str = "Terra findings have accepted fixes contained in the base, and each sweep kind completes";

/// The gate's snapshot for this base, or None when the gate is off or not yet active.
fn sweep_gate_state(store: &Store, repo: &RepoFile, cfg: Option<&SweepGateCfg>, base: &str) -> Result<Option<Snapshot>> {
    let Some(cfg) = cfg.filter(|c| c.enabled && sweep::active(c, base)) else {
        return Ok(None);
    };
    let excludes = sweep::excluded_branches(repo)?;
    let git = GitContainment { repo: PathBuf::from(&repo.repo.path) };
    Ok(Some(sweep::snapshot(store, cfg, base, &excludes, &git)?))
}

/// The refusal for a merged set under the gate, or None. Re-reads nothing: the gate state is the one
/// taken before the merges (accepted rows and sweep records do not change during a train).
fn merged_sweep_refusal(gate: &Option<Snapshot>, merged: &[Merged]) -> Option<String> {
    let snap = gate.as_ref()?;
    let branches: Vec<String> = merged.iter().map(|m| m.branch.clone()).collect();
    sweep::merged_gate(snap, &branches)
}

/// The enforce-mode refusal for the merged set at this point, or None. An advisory gate (D-81) never
/// refuses: what enforce would have refused goes to the train notes, and the train goes on.
fn sweep_hold(gate: &Option<Snapshot>, merged: &[Merged], notes: &mut Vec<String>) -> Option<String> {
    let reason = merged_sweep_refusal(gate, merged)?;
    if gate.as_ref().is_some_and(|s| s.advisory) {
        notes.push(format!("sweep_gate (advisory): enforce would postpone this train: {reason}"));
        return None;
    }
    Some(reason)
}

/// Records the activation of the Terra gate once: the first train promoted at or after
/// `activate_after_train`. Dispatch reads the gate from the store on each tick, so nothing is drained.
fn activate_sweep_gate(store: &Store, cfg: &SweepGateCfg, name: &str, now: DateTime<Utc>) -> Result<()> {
    const KEY: &str = "sweep_gate.activated";
    if !sweep::active(cfg, name) || store.kv_get(KEY)?.is_some() {
        return Ok(());
    }
    store.kv_set(KEY, &json!({ "base": name, "at": ts(now) }).to_string(), now)?;
    record_event(
        store,
        now,
        &format!("Terra sweep gate active from {name}: next trains wait for accepted fixes and completed sweeps"),
        json!({ "base": name, "activate_after_train": cfg.activate_after_train }),
    )
}

// ----- selection -----------------------------------------------------------------------

/// Accepted work that could merge now, in merge order. Rows are de-duplicated by branch,
/// keeping the newest. A branch is left out when it is listed in `exclude_file`, when a
/// conflict excluded it while this fix base was current, when its unit is not `accepted` now or
/// was accepted at another head ([`not_mergeable`], D-140), or when its head is already in the
/// base. A culprit whose verified repair is pending on this base is kept whatever its status and
/// merges first (D-140).
fn select(store: &Store, repo: &RepoFile, wt: &Path, base: &str) -> Result<Selection> {
    let root = Path::new(&repo.repo.path);
    let excluded: BTreeSet<String> = read_list(root, &repo.train.exclude_file)?.into_iter().collect();
    let first = read_list(root, &repo.train.first_file)?;

    let mut newest: BTreeMap<String, AcceptedRow> = BTreeMap::new();
    for row in store.accepted_rows()? {
        let keep_old = newest.get(&row.branch).is_some_and(|old| old.at > row.at);
        if !keep_old {
            newest.insert(row.branch.clone(), row);
        }
    }

    // D-140: a culprit whose verified repair is pending on this base comes back to the train with the
    // head the repair was made for, whatever its status (it is usually parked or in rework by then).
    let base_commit = repair::resolve_base(wt, base).unwrap_or_default();
    let mut carried: BTreeMap<String, (String, String)> = BTreeMap::new();
    if !base_commit.is_empty() {
        for r in repair::pending_for(store, &base_commit)? {
            if let Some((unit, head)) = handoff::culprit_of_repair(store, &r.source_head)? {
                carried.insert(unit, (head, r.id));
            }
        }
    }

    let mut notes = Vec::new();
    let mut out: Vec<((usize, usize), AcceptedRow)> = Vec::new();
    for (branch, row) in newest {
        if excluded.contains(&branch) {
            notes.push(format!("{branch}: listed in the exclude file"));
            continue;
        }
        if store.kv_get(&excluded_key(&branch))?.as_deref() == Some(base) {
            notes.push(format!("{branch}: conflicted with {base}; waits for the fix base to move"));
            continue;
        }
        let carry = carried.get(&row.unit).filter(|(head, _)| *head == row.head).map(|(_, id)| id.clone());
        if let Some(id) = &carry {
            notes.push(format!("{branch}: brought back by verified repair {id} (D-140)"));
        } else if let Some(u) = store.get_unit(&row.unit)? {
            if let Some(why) = not_mergeable(&u, &row) {
                notes.push(format!("{branch}: {why}"));
                continue;
            }
        }
        match git_rc(wt, &["merge-base", "--is-ancestor", row.head.as_str(), base])?.rc {
            0 => {
                notes.push(format!("{branch}: already in {base}"));
                continue;
            }
            1 => {}
            rc => {
                notes.push(format!("{branch}: head {} unusable (git rc {rc})", row.head));
                continue;
            }
        }
        let rank = first.iter().position(|u| *u == row.unit).unwrap_or(usize::MAX);
        // A carried culprit leads: its repair has nothing to apply to unless it is merged.
        out.push(((usize::from(carry.is_none()), rank), row));
    }
    out.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.at.cmp(&b.1.at))
            .then(a.1.branch.cmp(&b.1.branch))
    });
    Ok(Selection {
        candidates: out.into_iter().map(|(_, r)| r).collect(),
        notes,
    })
}

/// Why an accepted row's unit may not merge now, or None when it may (D-140). Only a unit whose current
/// status is `accepted` (or `integrating`) merges: a unit in rework, parked, out of budget, queued again,
/// port-pending or waiting on integration has an accepted row that is no longer its current work (the
/// live loop of 2026-11-20..23: a parked port was merged, pinned and taken off by every train). The
/// row's head must also be the head the unit was accepted at (`data.head_after`), when it is recorded;
/// a short head (an imported row) matches by prefix.
fn not_mergeable(u: &Unit, row: &AcceptedRow) -> Option<String> {
    if !matches!(u.status, UnitStatus::Accepted | UnitStatus::Integrating) {
        return Some(format!("unit is {}, not accepted", u.status));
    }
    let accepted = u.data.get("head_after").and_then(serde_json::Value::as_str).map(str::trim).unwrap_or_default();
    if !accepted.is_empty() && !row.head.is_empty() && !accepted.starts_with(row.head.as_str()) && !row.head.starts_with(accepted) {
        return Some(format!("accepted head {} is not the unit's head {accepted}", row.head));
    }
    None
}

/// The `-c core.attributesFile=...` pair that gives the train's merges the `union` driver for
/// `[train] union_files`, or nothing when the list is empty. The file is written once per list, under
/// the temp directory, named by the list's hash.
fn union_args(repo: &RepoFile) -> Result<Vec<String>> {
    let files = &repo.train.union_files;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    use sha2::{Digest, Sha256};
    let text: String = files.iter().map(|f| format!("{} merge=union\n", f.trim())).collect();
    let hash: String = Sha256::digest(text.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let path = std::env::temp_dir().join(format!("kads-train-union-{hash}.attributes"));
    if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(vec!["-c".into(), format!("core.attributesFile={}", path.display())])
}

fn merge_tree(wt: &Path, base: &str, head: &str, union: &[String]) -> Result<Tree> {
    let mut args: Vec<&str> = union.iter().map(String::as_str).collect();
    args.extend(["merge-tree", "--write-tree", base, head]);
    let o = git_rc(wt, &args)?;
    match o.rc {
        0 => Ok(Tree::Clean),
        1 => {
            // Output: the tree id, then `mode object stage<TAB>path` per conflicted file,
            // then a blank line and messages.
            let mut files: BTreeSet<String> = BTreeSet::new();
            for l in o.stdout.lines().skip(1).take_while(|l| !l.is_empty()) {
                if let Some((_, path)) = l.split_once('\t') {
                    files.insert(path.to_string());
                }
            }
            Ok(Tree::Conflict(files.into_iter().collect()))
        }
        rc => Ok(Tree::Error(format!("git merge-tree rc {rc}: {}", o.stderr.trim()))),
    }
}

// ----- lock, base, numbering ------------------------------------------------------------

/// Postponed when another train holds a lock younger than 12 h. A stale lock is taken over.
fn lock_block(store: &Store, now: DateTime<Utc>) -> Result<Option<TrainVerdict>> {
    let Some(value) = store.kv_get(LOCK_KEY)? else {
        return Ok(None);
    };
    // A lock naming its process and that process's start time is judged by whether that process
    // still runs: a dead train is taken over at once, a live one is never taken over, however long it
    // runs. Older locks keep the 12 h rule.
    match lock_owner(&value) {
        LockOwner::Gone => return Ok(None),
        LockOwner::Alive => {
            let since = value.split_whitespace().nth(1).unwrap_or("?").to_string();
            return Ok(Some(TrainVerdict::Postponed {
                reason: format!("another train is running since {since}"),
                clears: "when it finishes (a train whose process is gone is taken over at once)".into(),
            }));
        }
        LockOwner::Unknown => {}
    }
    let started = value
        .split_whitespace()
        .nth(1)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));
    match started {
        Some(t) if now - t < ChronoDuration::hours(LOCK_STALE_H) => Ok(Some(TrainVerdict::Postponed {
            reason: format!("another train is running since {}", ts(t)),
            clears: "when it finishes or after 12 h".into(),
        })),
        Some(_) => Ok(None),
        None => Ok(Some(TrainVerdict::Postponed {
            reason: format!("another train is running (unreadable lock {value:?})"),
            clears: "when it finishes; if nothing runs, delete the train.lock kv key".into(),
        })),
    }
}

/// The fix base the train would work on now: the kv `fix_base`, else the repo's configured base.
pub fn current_fix_base(store: &Store, repo: &RepoFile) -> Result<String> {
    fix_base(store, repo)
}

pub(crate) fn fix_base(store: &Store, repo: &RepoFile) -> Result<String> {
    Ok(match store.kv_get(FIX_BASE_KEY)? {
        Some(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => repo.repo.fix_base.trim().to_string(),
    })
}

fn worktree(repo: &RepoFile) -> PathBuf {
    if repo.train.worktree.trim().is_empty() {
        PathBuf::from(&repo.repo.path)
    } else {
        PathBuf::from(&repo.train.worktree)
    }
}

/// Number of the next train. From the base name when it matches the train pattern,
/// otherwise one more than the number of recorded trains.
fn next_number(store: &Store, repo: &RepoFile, base: &str) -> Result<u64> {
    let pat = &repo.branches.train;
    if pat.contains("{n}") {
        let src = regex::escape(pat).replace(r"\{n\}", r"(\d+)");
        let re = Regex::new(&format!("^{src}$"))?;
        if let Some(caps) = re.captures(base) {
            if let Ok(k) = caps[1].parse::<u64>() {
                return Ok(k + 1);
            }
        }
    }
    Ok(count_trains(store)? + 1)
}

/// The name of the train that follows `base`, as the train names it (`[branches].train` with the
/// next number).
pub(crate) fn next_train_name(store: &Store, repo: &RepoFile, base: &str) -> Result<String> {
    let n = next_number(store, repo, base)?;
    Ok(repo.branches.train.replace("{n}", &n.to_string()))
}

fn count_trains(store: &Store) -> Result<u64> {
    let mut stmt = store.conn().prepare("SELECT COUNT(*) FROM trains")?;
    let n: i64 = stmt.query_row([], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

fn branch_exists(wt: &Path, name: &str) -> Result<bool> {
    let full = format!("refs/heads/{name}");
    Ok(git_rc(wt, &["rev-parse", "--verify", "--quiet", full.as_str()])?.rc == 0)
}

/// The attempt's log directory. A relative `[paths] runs_dir` is under the instance's state directory
/// (as every other run's), never under the process's working directory: the trial found a train
/// started from another directory writing its logs there (stream/train).
fn log_dir(repo: &RepoFile, cfg: Option<&ConfigSet>, now: DateTime<Utc>) -> PathBuf {
    train_logs_root(repo, cfg).join(now.format("%Y%m%dT%H%M%S%3fZ").to_string())
}

/// `<runs_dir>/train`, the parent of every attempt's log directory (and of `dirty-<stamp>/`, D-168).
fn train_logs_root(repo: &RepoFile, cfg: Option<&ConfigSet>) -> PathBuf {
    let runs = PathBuf::from(&repo.paths.runs_dir);
    let root = match cfg {
        Some(set) if runs.is_relative() => set.dir.join(&repo.paths.state_dir).join(runs),
        _ => runs,
    };
    root.join("train")
}

// ----- build, bar, gates helpers ---------------------------------------------------------

/// Failing test names of a bar run: the per-test lines, and ctest's closing "The following tests
/// FAILED" list (which also names timeouts). A name in either counts once.
fn failing_tests(text: &str) -> Result<BTreeSet<String>> {
    let re = Regex::new(FAILED_TEST_RE)?;
    let mut names: BTreeSet<String> = re
        .captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect();
    if let Some((_, tail)) = text.split_once("The following tests FAILED") {
        let closing = Regex::new(r"\d+ - (\S+) \(")?;
        names.extend(closing.captures_iter(tail).filter_map(|c| c.get(1).map(|m| m.as_str().to_string())));
    }
    Ok(names)
}

/// Whether a bar run completed (PY `parse_bar`): a truncated, zero-test or inconsistent bar never
/// authorizes promotion. The exit code is not the timeout or resource kill; ctest's summary line
/// is present and counts at least one test; its failed count equals the failures parsed from the
/// output; and the exit code is 0 exactly when no failure is parsed.
fn judge_bar(text: &str, rc: i32, failing: &BTreeSet<String>) -> std::result::Result<(), String> {
    if rc == TIMEOUT_RC || rc == RESOURCE_RC {
        return Err(format!("exit {rc} is a timeout or a resource kill"));
    }
    let summary = Regex::new(SUMMARY_RE).expect("static regex");
    let Some(caps) = summary.captures(text) else {
        return Err(format!("no ctest summary line (exit {rc})"));
    };
    let failed: usize = caps[2].parse().unwrap_or(usize::MAX);
    let total: usize = caps[3].parse().unwrap_or(0);
    if total == 0 {
        return Err("the summary counts zero tests".into());
    }
    if failed != failing.len() {
        return Err(format!("the summary counts {failed} failed, {} parsed", failing.len()));
    }
    if (rc == 0) != failing.is_empty() {
        return Err(format!("exit {rc} disagrees with {} failing test(s)", failing.len()));
    }
    Ok(())
}

/// Per-process resident-memory budget of the train's commands, in MiB. The environment variable
/// `ZENE_TRAIN_PROCESS_RSS_MB` overrides `[train] process_rss_mb` (PY merge_train reads the same
/// variable). 0 is no budget.
fn rss_limit_mb(repo: &RepoFile) -> u64 {
    std::env::var(RSS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(repo.train.process_rss_mb)
}

/// Runs the focused test command for `name`. `None` when no command is configured, so the
/// test cannot be judged alone.
fn focused_passes(repo: &RepoFile, wt: &Path, logs: &Path, name: &str, tag: usize) -> Option<(bool, PathBuf)> {
    let cmd = alone_command(repo, name)?;
    let log = logs.join(format!("focused-{tag}.log"));
    let c = run_fresh(&cmd, wt, FOCUSED_TIMEOUT, &log, rss_limit_mb(repo)).cmd;
    Some((c.rc == 0 && !c.timed_out, log))
}

/// The command that reruns `name` alone (D-114): `[train] alone_command` with `{test}` and
/// `{test_re}` filled when set, else `[commands] test_focused` with `{tests}`. None when neither is set.
pub(crate) fn alone_command(repo: &RepoFile, name: &str) -> Option<String> {
    let alone = repo.train.alone_command.trim();
    if !alone.is_empty() {
        return Some(alone.replace("{test_re}", &anchored_re(name)).replace("{test}", name));
    }
    let tmpl = repo.commands.test_focused.trim();
    (!tmpl.is_empty()).then(|| tmpl.replace("{tests}", name))
}

/// `^name$` with the regex metacharacters of `name` escaped, for `ctest -R`.
pub(crate) fn anchored_re(name: &str) -> String {
    let mut out = String::from("^");
    for ch in name.chars() {
        if "\\.+*?()|[]{}^$".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('$');
    out
}

/// Confirms by reversal that the merge touching a file named after `name` is the cause:
/// reverts it, reruns the test alone, keeps the revert on a pass and undoes it otherwise.
/// Returns true when the culprit was reverted and its unit set port-pending.
fn try_pin(store: &mut Store, repo: &RepoFile, o: Opts, w: &mut Work, name: &str, pending: &[RepairRecord]) -> Result<bool> {
    if repo.commands.test_focused.trim().is_empty() {
        w.notes.push(format!("cannot confirm {name} by reversal: no test_focused command"));
        return Ok(false);
    }
    let range = format!("{}..HEAD", w.base);
    let merges = git(&w.wt, &["log", "--merges", "--format=%H", range.as_str()])?;
    let mut culprit: Option<usize> = None;
    for m in merges.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some(pos) = w.merged.iter().position(|x| x.merge_sha == m) else { continue };
        let files = git(&w.wt, &["diff", "--name-only", format!("{m}^1").as_str(), m])?;
        if files.lines().any(|f| f.contains(name)) {
            culprit = Some(pos);
            break;
        }
    }
    let Some(pos) = culprit else {
        w.notes.push(format!("no merge touches a file named after {name}"));
        return Ok(false);
    };
    let victim = w.merged[pos].clone();
    let pre = rev_parse(&w.wt, "HEAD")?;
    let rv = git_rc(&w.wt, &["revert", "-m", "1", "--no-edit", victim.merge_sha.as_str()])?;
    if rv.rc != 0 {
        let _ = git_rc(&w.wt, &["revert", "--abort"]);
        w.notes.push(format!("revert of {} for {name} conflicted", victim.branch));
        return Ok(false);
    }
    w.seq += 1;
    // The test runs on binaries built from the reverted tree, not on the train's.
    let built = repo.commands.build.trim().is_empty() || {
        let log = w.logs.join(format!("pin-build-{}.log", w.seq));
        let r = run_fresh(&repo.commands.build, &w.wt, BUILD_TIMEOUT, &log, rss_limit_mb(repo));
        r.cmd.rc == 0 && !r.cmd.timed_out
    };
    let cleared = built && matches!(focused_passes(repo, &w.wt, &w.logs, name, w.seq), Some((true, _)));
    git(&w.wt, &["reset", "-q", "--hard", pre.as_str()])?;
    if !cleared {
        w.notes.push(format!("reverting {} did not clear {name}; undone", victim.branch));
        return Ok(false);
    }
    // Confirmed: the train is rebuilt without the culprit (no revert commit stays on it).
    drop_merge(store, repo, o, w, pos, &format!("pinned by test {name}"), pending)?;
    Ok(true)
}

/// The bar's job count: the value the autopilot lowered it to after an out-of-memory train (kv
/// `train.bar_jobs`), else `[train] bar_jobs`.
fn bar_jobs(store: &Store, repo: &RepoFile) -> Result<u32> {
    Ok(store
        .kv_get(BAR_JOBS_KEY)?
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(repo.train.bar_jobs))
}

/// The command of the train's build step (D-103): `[train] full_build_command` with `{jobs}` replaced
/// by the bar's job count when it is set, else `[commands] build`. The whole tree contains the
/// default target, so the full build runs in place of the default one, not after it. Empty: no build
/// step.
fn train_build_command(store: &Store, repo: &RepoFile) -> Result<String> {
    let full = repo.train.full_build_command.trim();
    if full.is_empty() {
        return Ok(repo.commands.build.clone());
    }
    Ok(full.replace("{jobs}", &bar_jobs(store, repo)?.to_string()))
}

/// One compiler error location from a build log (D-103).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompileError {
    /// Relative to the worktree when the log names a path inside it; otherwise as the log has it.
    pub(crate) file: String,
    pub(crate) line: u32,
    pub(crate) message: String,
}

/// GCC / Clang `path:line:col: error: msg`, `path:line: error: msg` and `fatal error:`.
const COMPILE_ERROR_RE: &str = r"(?m)^\s*([^\s:][^:\n]*?):(\d+)(?::\d+)?:\s*(?:fatal\s+)?error:\s*(.*?)\s*$";

/// Compiler error locations of a build log, in log order, one per distinct file:line. Paths are made
/// relative to `wt` (an absolute path under it loses the prefix; a relative one loses leading `./` and
/// `../`, as ninja prints them from the build directory). Paths in a build directory (first component
/// `build*` or `cmake-build*`, or a `CMakeFiles` / `*_autogen` component) are generated and left out.
/// `In file included from` lines, notes and warnings are not errors and never match.
pub(crate) fn compile_errors(log: &str, wt: &Path) -> Vec<CompileError> {
    let ansi = Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("static regex");
    let clean = ansi.replace_all(log, "");
    let re = Regex::new(COMPILE_ERROR_RE).expect("static regex");
    let mut roots = vec![wt.to_path_buf()];
    if let Ok(c) = wt.canonicalize() {
        if c != wt {
            roots.push(c);
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for c in re.captures_iter(&clean) {
        let Some(file) = normalise_error_path(c[1].trim(), &roots) else { continue };
        let line: u32 = c[2].parse().unwrap_or(0);
        if seen.insert((file.clone(), line)) {
            out.push(CompileError { file, line, message: c[3].to_string() });
        }
    }
    out
}

/// A compile error's path relative to the worktree, or None for a generated (build directory) file.
fn normalise_error_path(raw: &str, roots: &[PathBuf]) -> Option<String> {
    let p = Path::new(raw);
    let rel: String = if p.is_absolute() {
        match roots.iter().find_map(|r| p.strip_prefix(r).ok()) {
            Some(inside) => inside.to_string_lossy().into_owned(),
            None => return Some(raw.to_string()),
        }
    } else {
        let mut rest = raw;
        while let Some(r) = rest.strip_prefix("./").or_else(|| rest.strip_prefix("../")) {
            rest = r;
        }
        rest.to_string()
    };
    let first = rel.split('/').next().unwrap_or("");
    let generated = first.starts_with("build")
        || first.starts_with("cmake-build")
        || rel.split('/').any(|c| c == "CMakeFiles" || c.ends_with("_autogen"));
    if rel.is_empty() || generated {
        return None;
    }
    Some(rel)
}

/// Whether a file a merge changed (worktree-relative) is the file a compile error names.
fn names_file(changed: &str, error_file: &str) -> bool {
    error_file == changed || error_file.ends_with(&format!("/{changed}"))
}

/// Merges tried by reversal for one build break, newest first.
const BUILD_PIN_TRIES: usize = 3;

/// D-103: pins a build break by reversal before any bisection. The merges (newest first, at most
/// [`BUILD_PIN_TRIES`]) whose changed files include a file the compiler names in `log_text` are
/// reverted one at a time and the build `cmd` rerun; the first whose reversal builds is taken off the
/// train. Each revert is undone as `try_pin` does (reset to the commit it started from, on the train
/// branch), and a confirmed culprit is dropped the normal way. False when nothing was pinned, so the
/// caller bisects.
#[allow(clippy::too_many_arguments)]
fn try_pin_build(
    store: &mut Store,
    repo: &RepoFile,
    o: Opts,
    w: &mut Work,
    cmd: &str,
    log_text: &str,
    pending: &[RepairRecord],
) -> Result<bool> {
    let errors = compile_errors(log_text, &w.wt);
    if errors.is_empty() {
        w.notes.push("build broke; no compile error location in its log to pin".into());
        return Ok(false);
    }
    let range = format!("{}..HEAD", w.base);
    let merges = git(&w.wt, &["log", "--merges", "--format=%H", range.as_str()])?;
    let mut touching: Vec<(usize, String)> = Vec::new();
    for m in merges.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some(pos) = w.merged.iter().position(|x| x.merge_sha == m) else { continue };
        let files = git(&w.wt, &["diff", "--name-only", format!("{m}^1").as_str(), m])?;
        let hit = errors.iter().find(|e| files.lines().map(str::trim).any(|f| !f.is_empty() && names_file(f, &e.file)));
        if let Some(e) = hit {
            touching.push((pos, e.file.clone()));
            if touching.len() >= BUILD_PIN_TRIES {
                break;
            }
        }
    }
    if touching.is_empty() {
        let first = &errors[0];
        w.notes.push(format!("build broke at {}:{}; no merge touches that file", first.file, first.line));
        return Ok(false);
    }
    for (pos, file) in touching {
        let victim = w.merged[pos].clone();
        let pre = rev_parse(&w.wt, "HEAD")?;
        let rv = git_rc(&w.wt, &["revert", "-m", "1", "--no-edit", victim.merge_sha.as_str()])?;
        if rv.rc != 0 {
            let _ = git_rc(&w.wt, &["revert", "--abort"]);
            w.notes.push(format!("revert of {} for the build break in {file} conflicted", victim.branch));
            continue;
        }
        w.seq += 1;
        let log = w.logs.join(format!("pin-build-{}.log", w.seq));
        let r = run_fresh(cmd, &w.wt, BUILD_TIMEOUT, &log, rss_limit_mb(repo));
        let built = r.cmd.rc == 0 && !r.cmd.timed_out;
        let infra = if built { None } else { infra_failure(&r, &fs::read_to_string(&log).unwrap_or_default()) };
        git(&w.wt, &["reset", "-q", "--hard", pre.as_str()])?;
        if let Some(why) = infra {
            w.notes.push(format!("the build {why} while {} was reverted; pinning stopped ({})", victim.branch, log.display()));
            return Ok(false);
        }
        if !built {
            w.notes.push(format!("reverting {} did not fix the build break in {file}; undone", victim.branch));
            continue;
        }
        // Confirmed: the train is rebuilt without the culprit (no revert commit stays on it).
        w.notes.push(format!("pin: the build breaks at {} ({file})", victim.branch));
        drop_merge(store, repo, o, w, pos, &format!("build broke after merge (pinned by reversal: {file})"), pending)?;
        return Ok(true);
    }
    Ok(false)
}

/// Why a bar that exited non-zero with no failing test parsed failed (D-103): the out-of-memory kill
/// first; then the first compiler error, when the bar's own build broke (no test ran, so nobody is
/// blamed here; the build step with `full_build_command` is where a compile break is pinned); else
/// the generic text.
pub(crate) fn bar_no_test_reason(rc: i32, text: &str, wt: &Path, full_build_set: bool) -> String {
    if is_oom_kill(rc, text) {
        return format!("{OOM_REASON} (rc {rc})");
    }
    if let Some(e) = compile_errors(text, wt).first() {
        let hint = if full_build_set {
            "the build step passed, so the bar builds more than [train] full_build_command; widen it so the train can blame the merge"
        } else {
            "set [train] full_build_command so the train can blame the merge"
        };
        return format!("bar build failed: {}:{}: {}; {hint}", e.file, e.line, e.message);
    }
    format!("bar exited rc {rc} with no failing test parsed from its output")
}

/// Puts a conflicting unit on its port job (F-180). If the port job cannot be queued, the
/// unit is only marked port-pending, and the train notes say why.
fn port_pending(
    store: &mut Store,
    map: Option<&StatusMap>,
    unit: &str,
    reason: &str,
    base: &str,
    now: DateTime<Utc>,
    notes: &mut Vec<String>,
) -> Result<()> {
    if store.get_unit(unit)?.is_none() {
        return Ok(());
    }
    if let Err(e) = queue_port_with_map(store, map, unit, reason, base, now) {
        notes.push(format!("port job for {unit} not queued: {e:#}"));
        set_unit_status(store, map, unit, UnitStatus::PortPending, reason, now)?;
    }
    Ok(())
}

/// Settles a finished attempt. A postponement or a no-run verdict is written as a Train event with
/// its reason (the watch reads the streak from these; `trains` holds real runs only). A failure or an
/// abort goes to the supervise step once when `[train.handoff]` is on, and then the doctor ladder does
/// not run (the Python SOL-QUEUE replaced it). Otherwise the doctor bookkeeping is as before: a Failed
/// verdict extends the streak and may store a pending request; a Promoted verdict clears the streak.
fn settle(
    store: &mut Store,
    repo: &RepoFile,
    cfg: Option<&ConfigSet>,
    verdict: &TrainVerdict,
    w: &Work,
    now: DateTime<Utc>,
) -> Result<()> {
    let settled = settle_verdict(store, repo, cfg, verdict, w, now);
    // D-140: after the verdict (a promotion has moved the fix base by now), each test-pinned culprit
    // goes to the supervise step once per (unit, head), with `[train.handoff] culprits` on.
    let handed = hand_off_culprits(store, repo, cfg, w, now);
    settled.and(handed)
}

/// Hands each culprit of this attempt to the supervise step (D-140). The repair is queued under the
/// fix base the next train is cut from, which is read after the verdict.
fn hand_off_culprits(store: &mut Store, repo: &RepoFile, cfg: Option<&ConfigSet>, w: &Work, now: DateTime<Utc>) -> Result<()> {
    let Some(cfg) = cfg.filter(|_| repo.train.handoff.enabled && repo.train.handoff.culprits) else {
        return Ok(());
    };
    if w.culprits.is_empty() {
        return Ok(());
    }
    let train = w.name.clone().unwrap_or_default();
    let base = fix_base(store, repo)?;
    let merges: Vec<String> = w.merged.iter().map(|m| m.branch.clone()).collect();
    // A hand-off that cannot be made (no train-watch trigger, a checkout that fails) never turns a
    // settled verdict into an error: it is written as a Train event and the next culprit is tried.
    for c in &w.culprits {
        if let Err(e) = handoff::culprit(store, cfg, repo, c, &train, &w.base, &base, &merges, &w.wt, now) {
            record_event(store, now, &format!("culprit hand-off of {} failed: {e:#}", c.unit), json!({"culprit": c.unit, "train": train}))?;
            // D-159: the culprit was kept out of the port queue for the supervisor; with no hand-off it
            // goes to its port job after all, so it is never left with nobody on it.
            let mut notes = Vec::new();
            let reason = format!("pinned by test {}", c.tests.join(", "));
            port_pending(store, w.map.as_ref(), &c.unit, &reason, &base, now, &mut notes)?;
        }
    }
    Ok(())
}

/// The verdict half of [`settle`].
fn settle_verdict(
    store: &mut Store,
    repo: &RepoFile,
    cfg: Option<&ConfigSet>,
    verdict: &TrainVerdict,
    w: &Work,
    now: DateTime<Utc>,
) -> Result<()> {
    match verdict {
        TrainVerdict::Postponed { reason, clears } => record_attempt(store, repo, "postponed", reason, Some(clears), now),
        TrainVerdict::NotDue { reason } => record_attempt(store, repo, "not_due", reason, None, now),
        TrainVerdict::Failed { reason } | TrainVerdict::Aborted { error: reason } => {
            if let Some(cfg) = cfg.filter(|_| repo.train.handoff.enabled) {
                // An abort before the train branch existed wrote no `trains` row: its train is the
                // next number, and its failure id is the time (a row id would name an older failure).
                let base = fix_base(store, repo)?;
                let (train, failure_id, attempt) = match &w.name {
                    Some(name) => (name.clone(), last_train_id(store)?.unwrap_or(0), train_attempts(store, name)?),
                    None => {
                        let name = next_train_name(store, repo, &base)?;
                        let attempt = train_attempts(store, &name)? + 1;
                        (name, now.timestamp_millis(), attempt)
                    }
                };
                // An abort before the train branch existed has no row, so its failure id is the time.
                // The same abort (a missing worktree, say) is handed off once per next train, not on
                // every scheduled run: its reason's signature is remembered (stream/train).
                let abort_key = format!("train.handoff.abort.{train}.{}", signature_id(reason));
                if w.name.is_none() && store.kv_get(&abort_key)?.is_some() {
                    if matches!(verdict, TrainVerdict::Aborted { .. }) {
                        record_attempt(store, repo, "aborted", reason, None, now)?;
                    }
                    return Ok(());
                }
                if w.name.is_none() {
                    store.kv_set(&abort_key, &ts(now), now)?;
                }
                let failure = handoff::Failure {
                    train,
                    base,
                    reason: reason.clone(),
                    failure_id,
                    attempt,
                    bar_log: if w.bar_log.as_os_str().is_empty() {
                        w.logs.join("bar.log").display().to_string()
                    } else {
                        w.bar_log.display().to_string()
                    },
                    merges: w.merged.iter().map(|m| m.branch.clone()).collect(),
                    wt: w.wt.clone(),
                };
                handoff::failure(store, cfg, repo, &failure, now)?;
            } else if let TrainVerdict::Failed { reason } = verdict {
                if let Some(req) = doctor::note_failure(store, repo, reason, now)? {
                    store.kv_set(doctor::PENDING_KEY, &serde_json::to_string(&req)?, now)?;
                }
            }
            // An abort before the train branch existed writes no `trains` row; its event keeps it
            // visible in `kads why --train` and to the watch.
            if matches!(verdict, TrainVerdict::Aborted { .. }) && w.name.is_none() {
                record_attempt(store, repo, "aborted", reason, None, now)?;
            }
            Ok(())
        }
        TrainVerdict::Promoted { .. } => doctor::note_promoted(store),
    }
}

/// Writes a postponement or a no-run verdict as a Train event: `train_verdict` (`postponed` or
/// `not_due`), the reason, and what clears a postponement.
fn record_attempt(
    store: &Store,
    repo: &RepoFile,
    verdict: &str,
    reason: &str,
    clears: Option<&String>,
    now: DateTime<Utc>,
) -> Result<()> {
    let summary = match verdict {
        "postponed" => format!("train postponed: {reason}"),
        "aborted" => format!("train aborted before it started: {reason}"),
        _ => format!("no train due: {reason}"),
    };
    let base = fix_base(store, repo)?;
    record_event(store, now, &summary, json!({ "train_verdict": verdict, "reason": reason, "clears": clears, "base": base }))
}

/// A stable failure id for an abort with no `trains` row: a hash of the reason's signature.
fn signature_id(reason: &str) -> i64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(doctor::signature(reason).as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes) & i64::MAX
}

/// Id of the newest `trains` row, the failure id of the train that just ended.
pub(crate) fn last_train_id(store: &Store) -> Result<Option<i64>> {
    let mut stmt = store.conn().prepare("SELECT id FROM trains ORDER BY id DESC LIMIT 1")?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows.into_iter().next())
}

/// Failed or aborted attempts of train `name` so far, this one included (the `attempt` of a hand-off).
fn train_attempts(store: &Store, name: &str) -> Result<u32> {
    let n: i64 = store.conn().query_row(
        "SELECT COUNT(*) FROM trains WHERE name = ?1 AND verdict IN ('failed', 'aborted')",
        [name],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(n).unwrap_or(0))
}

fn ensure_testfix(store: &mut Store, now: DateTime<Utc>, name: &str) -> Result<()> {
    let id = format!("testfix-{name}");
    if store.get_unit(&id)?.is_none() {
        let unit = Unit::new(id, UnitKind::TestFix, format!("train: test {name} fails on the train branch"), now);
        store.upsert_unit(&unit)?;
    }
    Ok(())
}

fn load_gates(store: &Store) -> Result<BTreeMap<String, GateStatus>> {
    match store.kv_get(GATES_KEY)? {
        None => Ok(BTreeMap::new()),
        Some(text) => serde_json::from_str(&text).context("kv gates.last is not a gate map"),
    }
}

// ----- recording -----------------------------------------------------------------------

/// Reason prefix of a Failed train whose bar was killed for memory. Stored in `trains.reason`, so
/// [`last_train_oom`] can read it back.
pub const OOM_REASON: &str = "bar killed for memory";

/// Whether a bar run that failed with no parsed test failure was killed for memory: exit 137 (128
/// plus SIGKILL, what the shell reports for a killed child), or its log says "out of memory".
/// A heuristic. A bar killed outright, with no shell in between, reports no exit code and is not
/// seen here.
pub fn is_oom_kill(rc: i32, log: &str) -> bool {
    rc == 137 || log.to_ascii_lowercase().contains("out of memory")
}

/// Id of the most recent train row when it ended as a failed bar killed for memory. One OOM kill
/// is identified by this id.
pub(crate) fn last_oom_train_id(store: &Store) -> Result<Option<i64>> {
    let mut stmt = store
        .conn()
        .prepare("SELECT id, COALESCE(verdict, ''), reason FROM trains ORDER BY id DESC LIMIT 1")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(match rows.into_iter().next() {
        Some((id, verdict, reason)) if verdict == "failed" && reason.starts_with(OOM_REASON) => Some(id),
        _ => None,
    })
}

/// Whether the most recent train (the last `trains` row) ended as a failed bar killed for memory.
/// Read by the supervisor's autopilot call (`last_train_oom`).
pub fn last_train_oom(store: &Store) -> Result<bool> {
    Ok(match last_train(store)? {
        Some((_, verdict, reason, _)) => verdict == "failed" && reason.starts_with(OOM_REASON),
        None => false,
    })
}

/// The time a write in the train is stamped with (D-113): the wall clock, never earlier than the
/// train's own `now` (its start; a test or `--now` may set it ahead of the clock).
fn wall(now: DateTime<Utc>) -> DateTime<Utc> {
    now.max(Utc::now())
}

/// Writes the trains row and its member rows for the current attempt.
fn record_train(
    store: &Store,
    w: &Work,
    now: DateTime<Utc>,
    verdict: &str,
    reason: &str,
    sha: &str,
) -> Result<()> {
    let name = w.name.clone().unwrap_or_default();
    // The row's end is the time of this write, not the train's start (D-113): a train that ran
    // for an hour reads so. `now` is the start the caller carries; a clock behind it still never
    // makes `finished` earlier than `started`.
    let start = w.started.unwrap_or(now);
    let started = ts(start);
    let finished = ts(wall(now).max(start));
    // `logs` names this attempt's run directory, so the backup can find the train's bar log.
    let details = serde_json::to_string(
        &json!({ "notes": w.notes, "flaky": w.flaky, "logs": w.logs.display().to_string() }),
    )?;
    let sha_col: Option<&str> = if sha.is_empty() { None } else { Some(sha) };
    let conn = store.conn();
    conn.execute(
        "INSERT INTO trains (name, base, branch, started, finished, verdict, reason, sha, json) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        (
            name.as_str(),
            w.base.as_str(),
            name.as_str(),
            started.as_str(),
            finished.as_str(),
            verdict,
            reason,
            sha_col,
            details.as_str(),
        ),
    )?;
    let train_id = conn.last_insert_rowid();
    for s in &w.settled {
        insert_member(store, train_id, &s.unit, &s.branch, &s.sha, s.outcome)?;
    }
    for m in &w.merged {
        insert_member(store, train_id, &m.unit, &m.branch, &m.head, "merged")?;
    }
    Ok(())
}

fn insert_member(
    store: &Store,
    train_id: i64,
    unit: &str,
    branch: &str,
    sha: &str,
    outcome: &str,
) -> Result<()> {
    store.conn().execute(
        "INSERT INTO train_members (train_id, unit, branch, sha, outcome) VALUES (?1, ?2, ?3, ?4, ?5)",
        (train_id, unit, branch, sha, outcome),
    )?;
    Ok(())
}

/// Remove the worktrees of merged units that KADS made (D-85): the unit's recorded `data.worktree`,
/// when it is a directory whose name starts with `kads-`. The branch and its commits are not
/// touched. The removal goes through the collector's guards (D-104,
/// [`crate::worktree_gc::remove_worktree`]): a tree with uncommitted changes outside the build
/// directory, a detached head on no branch, a process inside it, or a submodule alternates file that
/// borrows from it and cannot be repointed keeps it. A failure is skipped: disk hygiene never fails
/// a promoted train. Returns the paths removed and, separately, each kept path with its reason.
fn remove_merged_worktrees(store: &Store, repo: &RepoFile, train_wt: &Path, merged: &[String]) -> (Vec<String>, Vec<String>) {
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for id in merged {
        let Ok(Some(unit)) = store.get_unit(id) else { continue };
        let Some(path) = unit.data.get("worktree").and_then(serde_json::Value::as_str) else { continue };
        let dir = Path::new(path);
        let ours = dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("kads-"));
        if !ours || !dir.is_dir() {
            continue;
        }
        match crate::worktree_gc::remove_worktree(train_wt, dir, &repo.worktree_gc.build_dir) {
            Ok(_) => removed.push(path.to_string()),
            Err(why) => kept.push(format!("{path}: {why}")),
        }
    }
    (removed, kept)
}

fn record_event(store: &Store, now: DateTime<Utc>, summary: &str, data: serde_json::Value) -> Result<()> {
    store.append_event(&EventRecord::new(EventKind::Train, "train", summary).at(wall(now)).data(data))?;
    Ok(())
}

fn set_unit_status(
    store: &mut Store,
    map: Option<&StatusMap>,
    id: &str,
    status: UnitStatus,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    if store.get_unit(id)?.is_none() {
        return Ok(false);
    }
    let now = wall(now);
    match map {
        Some(map) => store.set_status_synced(id, status, reason, "train", now, map)?,
        None => store.set_status(id, status, reason, "train", now)?,
    }
    Ok(true)
}

/// Ends the attempt as Failed: switches back to the fix base, records the verdict.
/// The switch back is verified (D-168): a checkout that fails (a full disk) or leaves the tree dirty
/// is said in the reason, never claimed done; the attempt record then stays for the next train.
fn finish_failed(store: &Store, now: DateTime<Utc>, w: &Work, reason: String) -> Result<TrainVerdict> {
    let name = w.name.clone().unwrap_or_default();
    let back = back_to_base(&w.wt, &w.base, &name);
    let reason = match &back {
        Ok(()) => reason,
        Err(state) => format!("{reason}; the worktree could not be switched back to {}: {state}", w.base),
    };
    record_train(store, w, now, "failed", &reason, "")?;
    record_event(
        store,
        now,
        &format!("train {name} failed: {reason}"),
        json!({ "train": name, "base": w.base, "reason": reason, "notes": w.notes, "switched_back": back.is_ok() }),
    )?;
    Ok(TrainVerdict::Failed { reason })
}

/// Ends an attempt that broke mid-way. Best effort: aborts any merge or revert in progress,
/// switches back to the fix base, records the attempt. Returns Aborted.
fn abort(store: &mut Store, now: DateTime<Utc>, w: &mut Work, error: String) -> TrainVerdict {
    let Some(name) = w.name.clone() else {
        return TrainVerdict::Aborted { error };
    };
    let _ = git_rc(&w.wt, &["merge", "--abort"]);
    let _ = git_rc(&w.wt, &["revert", "--abort"]);
    let _ = git_rc(&w.wt, &["cherry-pick", "--abort"]);
    // Still on this attempt's own branch (or a bisection's detached head) after a failed switch: its
    // tree is the train's own work and is reset before switching back. Any other branch is left as it
    // is. Switched back only when verified (D-168): HEAD on the fix base and nothing uncommitted.
    let back = back_to_base(&w.wt, &w.base, &name);
    let switched = back.is_ok();
    let error = match back {
        Ok(()) => error,
        Err(state) => format!("{error}; the worktree could not be switched back to {}: {state}", w.base),
    };
    let _ = record_train(store, w, now, "aborted", &error, "");
    let _ = record_event(
        store,
        now,
        &format!("train {name} aborted: {error}"),
        json!({ "train": name, "switched_back": switched }),
    );
    TrainVerdict::Aborted { error }
}

// ----- diagnostics -----------------------------------------------------------------------

/// Plain-text account of the train state for `kads why --train`: the last train, the last
/// Train events, the lock, whether anything is due (with what clears it), the doctor streak
/// and pending request, and the CI status.
pub fn why_train(
    store: &Store,
    repo: &RepoFile,
    policy: &PolicyFile,
    ci_active: &dyn Fn(&str) -> bool,
    now: DateTime<Utc>,
) -> String {
    let mut out: Vec<String> = Vec::new();
    match last_train(store) {
        Ok(Some((name, verdict, reason, finished))) => {
            out.push(format!("last train: {name} {verdict} at {finished} ({reason})"))
        }
        Ok(None) => out.push("last train: none recorded".into()),
        Err(e) => out.push(format!("last train: unreadable ({e:#})")),
    }
    match store.events(&EventFilter {
        kind: Some(EventKind::Train),
        limit: Some(3),
        ..Default::default()
    }) {
        Ok(events) => {
            for e in events {
                out.push(format!("  {} {}", ts(e.at), e.summary));
            }
        }
        Err(e) => out.push(format!("train events: unreadable ({e})")),
    }
    match store.kv_get(LOCK_KEY) {
        Ok(Some(v)) => match lock_owner(&v) {
            LockOwner::Gone => out.push(format!("lock: left by a train whose process is gone ({v}); the next train takes it over and cleans up")),
            _ => out.push(format!("lock: held ({v})")),
        },
        Ok(None) => out.push("lock: none".into()),
        Err(e) => out.push(format!("lock: unreadable ({e})")),
    }
    match fix_base(store, repo) {
        Ok(base) if !base.is_empty() => match select(store, repo, &worktree(repo), &base) {
            Ok(sel) => {
                let total = sel.candidates.len();
                let pending = pending_repairs(store, repo, &base);
                out.push(format!("candidates: {total} (fix base {base})"));
                if total == 0 && pending.is_empty() {
                    out.push("due: no, nothing to merge (clears: an accepted unit lands)".into());
                } else if total == 0 {
                    out.push(format!("due: yes, {} verified repair(s) pending on {base}", pending.len()));
                } else {
                    let oldest = sel.candidates.iter().map(|c| c.at).min().unwrap_or(now);
                    let age_h = hours(now - oldest);
                    let min = repo.train.min_candidates as usize;
                    let max_wait = repo.train.max_wait_h;
                    let wt = worktree(repo);
                    let fresh_cands: Vec<Candidate> = sel.candidates.iter().map(candidate_of).collect();
                    let mut fresh_notes = Vec::new();
                    let (fresh, early) =
                        forecast::gate(&wt, &base, &fresh_cands, repo.train.freshness.as_ref(), now, &mut fresh_notes);
                    out.extend(fresh_notes);
                    if pending.is_empty() && total < min && age_h < max_wait && early.is_none() {
                        out.push(format!(
                            "due: no, {total} candidates (< min {min}), oldest {age_h:.1}h (< max_wait_h {max_wait:.1}); clears: another candidate lands or the oldest waits max_wait_h"
                        ));
                    } else if let Some(reason) = early.as_ref().filter(|_| pending.is_empty() && total < min && age_h < max_wait) {
                        out.push(format!("due: yes, freshness: {reason}"));
                    } else {
                        out.push("due: yes".into());
                    }
                    if let Some(fc) = &fresh {
                        out.push(format!(
                            "freshness: on (order {}, early train {})",
                            if fc.order { "on" } else { "off" },
                            if early.is_some() { "due" } else { "no" }
                        ));
                    }
                }
            }
            Err(e) => out.push(format!("candidates: unknown ({e:#})")),
        },
        Ok(_) => out.push("fix base: none configured".into()),
        Err(e) => out.push(format!("fix base: unreadable ({e})")),
    }
    if let Ok(base) = fix_base(store, repo) {
        let pending = pending_repairs(store, repo, &base);
        if !pending.is_empty() {
            let named: Vec<String> = pending.iter().map(|r| format!("{} ({})", r.id, r.summary)).collect();
            out.push(format!("repairs: {} verified repair(s) pending on {base}: {}", pending.len(), named.join("; ")));
        }
    }
    if let Ok(Some(text)) = store.kv_get(ATTEMPT_KEY) {
        out.push(format!("attempt in progress: {text}"));
    }
    out.extend(doctor::describe(store, repo));
    out.extend(ci_why_lines(store, policy, ci_active));
    out.extend(crate::ci_gate::why_line(store, policy, now));
    out.extend(sweep_why_lines(store, repo, &policy.sweep_gate));
    out.push(crate::integrated::hook_why_line(store, repo));
    out.join("\n")
}

/// A candidate row as the conflict forecast sees it: its unit, branch and the head the train merges.
fn candidate_of(row: &AcceptedRow) -> Candidate {
    Candidate { unit: row.unit.clone(), branch: row.branch.clone(), commit: row.head.clone() }
}

/// Pending repairs (D-58) for a fix base name, or none when the base does not resolve.
fn pending_repairs(store: &Store, repo: &RepoFile, base: &str) -> Vec<RepairRecord> {
    match repair::resolve_base(&worktree(repo), base) {
        Ok(commit) => repair::pending_for(store, &commit).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// The Terra gate's lines for `kads why --train`. Empty when the gate is off.
fn sweep_why_lines(store: &Store, repo: &RepoFile, cfg: &SweepGateCfg) -> Vec<String> {
    if !cfg.enabled {
        return Vec::new();
    }
    let base = match fix_base(store, repo) {
        Ok(base) => base,
        Err(e) => return vec![format!("terra gate: fix base unreadable ({e})")],
    };
    if !sweep::active(cfg, &base) {
        return vec![format!("terra gate: off for {base} (activates at train {})", cfg.activate_after_train)];
    }
    match sweep_gate_state(store, repo, Some(cfg), &base) {
        Ok(Some(snap)) => {
            let mode = if snap.advisory { " (advisory)" } else { "" };
            let mut lines = vec![format!(
                "terra gate{mode}: on for {base}: {} open, {} required, waiting {:?}, swept failed {:?}",
                snap.open.len(),
                snap.required.len(),
                snap.waiting,
                snap.swept_failed
            )];
            lines.push(match sweep::gate_reason(&snap) {
                Some(reason) if snap.advisory => {
                    format!("terra gate (advisory): does not hold the next train; enforce would hold it: {reason}")
                }
                Some(reason) => format!("terra gate: blocks the next train: {reason}"),
                None => "terra gate: clear".to_string(),
            });
            lines
        }
        Ok(None) => Vec::new(),
        Err(e) => vec![format!("terra gate: unreadable ({e:#})")],
    }
}

fn last_train(store: &Store) -> Result<Option<(String, String, String, String)>> {
    let mut stmt = store.conn().prepare(
        "SELECT name, COALESCE(verdict, ''), reason, COALESCE(finished, '') FROM trains ORDER BY id DESC LIMIT 1",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<Vec<(String, String, String, String)>, _>>()?;
    Ok(rows.into_iter().next())
}

// ----- git and file helpers --------------------------------------------------------------

/// Result of a git command where the exit code matters.
pub(crate) struct GitOut {
    pub(crate) rc: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

pub(crate) fn git_rc(dir: &Path, args: &[&str]) -> Result<GitOut> {
    // D-161: mutating commands only in a worktree root; discovery fenced at the parent.
    kads_adapters::gitsafe::guard(dir, args).map_err(anyhow::Error::msg)?;
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(kads_adapters::no_push_env())
        .envs(kads_adapters::gitsafe::ceiling_env(dir))
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    Ok(GitOut {
        rc: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn rev_parse(wt: &Path, rev: &str) -> Result<String> {
    Ok(git(wt, &["rev-parse", rev])?.trim().to_string())
}

pub(crate) fn ensure_clean(wt: &Path) -> Result<()> {
    if !git(wt, &["status", "--porcelain"])?.trim().is_empty() {
        bail!("worktree is not clean after aborting a merge");
    }
    Ok(())
}

/// Runs a train command with its log truncated first, so the log holds only this run. The command
/// is contained (see [`sh_contained`]): a timeout or leftover kills its whole session, and a process
/// over `rss_mb` MiB is a resource failure.
fn run_fresh(cmd: &str, wt: &Path, timeout: Duration, log: &Path, rss_mb: u64) -> Contained {
    let _ = fs::remove_file(log);
    sh_contained(cmd, wt, timeout, log, rss_mb)
}

/// Lines of a train list file, trimmed, without blanks and `#` comments. An empty `rel` is no
/// list; otherwise the path resolves as [`kads_core::config::repo::resolve_list_file`] (absolute as
/// is, else under `root`), and a missing file is an error, never an empty list (D-99).
pub(crate) fn read_list(root: &Path, rel: &str) -> Result<Vec<String>> {
    if rel.trim().is_empty() {
        return Ok(Vec::new());
    }
    let path = kads_core::config::repo::resolve_list_file(root, rel);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("train list file '{rel}' resolves to {}, which does not exist", path.display())
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn lines(text: &str) -> Vec<String> {
    text.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()
}

fn summarize(files: &[String]) -> String {
    if files.is_empty() {
        return "(files unknown)".into();
    }
    let shown: Vec<&str> = files.iter().take(5).map(String::as_str).collect();
    let more = files.len().saturating_sub(shown.len());
    if more > 0 {
        format!("{} (+{more} more)", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

fn excluded_key(branch: &str) -> String {
    format!("train.excluded.{branch}")
}

/// `drop-member` (DESIGN-ROLES §8): the train skips `branch` until the fix base moves. Records the
/// current fix base against the branch, which is the conflict rule `select` already applies. Returns
/// that base. Writes nothing else.
pub fn exclude_member(store: &Store, repo: &RepoFile, branch: &str, now: DateTime<Utc>) -> Result<String> {
    let base = fix_base(store, repo)?;
    if base.is_empty() {
        bail!("no fix base: kv fix_base and [repo] fix_base are both empty");
    }
    store.kv_set(&excluded_key(branch), &base, now)?;
    Ok(base)
}

/// The outcome of one gate in [`rerun_gates`].
#[derive(Debug, Clone, PartialEq)]
pub struct GateCheck {
    pub name: String,
    pub rc: i32,
    pub ok: bool,
    pub rows: BTreeMap<String, GateStatus>,
}

/// `rerun-gate` (DESIGN-ROLES §8): the repo's gates, run in the train worktree in file order, with
/// their rows returned. Nothing is recorded: no gate baseline, no train row, no fix base. Refused
/// while a train holds the lock. The lock is held for the run, so a train cannot start in the same
/// worktree meanwhile.
pub fn rerun_gates(store: &Store, repo: &RepoFile, now: DateTime<Utc>, logs: &Path) -> Result<Vec<GateCheck>> {
    if let Some(held) = store.kv_get(LOCK_KEY)? {
        bail!("a train holds the lock ({held}); gates not run");
    }
    fs::create_dir_all(logs).with_context(|| format!("cannot create {}", logs.display()))?;
    let wt = worktree(repo);
    store.kv_set(LOCK_KEY, &format!("{} {}", std::process::id(), ts(now)), now)?;
    let mut out = Vec::new();
    let mut run = || -> Result<()> {
        for (i, cfg) in repo.gate.iter().enumerate() {
            let log = logs.join(format!("gate-{i}.log"));
            let r = CommandGate::new(cfg.clone()).with_rss_mb(rss_limit_mb(repo)).run(&wt, &log);
            let ok = cfg.ok_exit.contains(&r.rc);
            out.push(GateCheck { name: cfg.name.clone(), rc: r.rc, ok, rows: r.rows });
        }
        Ok(())
    };
    let result = run();
    store.kv_delete(LOCK_KEY)?;
    result?;
    Ok(out)
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn hours(d: ChronoDuration) -> f64 {
    d.num_milliseconds() as f64 / 3_600_000.0
}

#[cfg(test)]
mod bar_tests {
    //! PY test_merge_train_runtime.py: the bar judgement (`judge_bar`), same inputs and expectations.
    use super::*;

    /// The failing set and the verdict of one bar output.
    fn judge(text: &str, rc: i32) -> std::result::Result<BTreeSet<String>, String> {
        let failing = failing_tests(text).unwrap();
        judge_bar(text, rc, &failing).map(|()| failing)
    }

    #[test]
    fn test_rejects_truncated_and_zero_test_bars() {
        for (text, rc) in [
            ("", 124),
            ("Start 1: Test", 0),
            ("100% tests passed, 0 tests failed out of 0", 0),
            ("100% tests passed, 0 tests failed out of 8", 124),
            ("90% tests passed, 1 tests failed out of 10", 8),
        ] {
            assert!(judge(text, rc).is_err(), "accepted rc {rc}: {text:?}");
        }
    }

    #[test]
    fn test_accepts_complete_pass_and_failure() {
        assert_eq!(judge("100% tests passed, 0 tests failed out of 8", 0).unwrap(), BTreeSet::new());
        let text = "90% tests passed, 1 tests failed out of 10\nThe following tests FAILED:\n  1 - Broken (Failed)";
        assert_eq!(judge(text, 8).unwrap(), BTreeSet::from(["Broken".to_string()]));
    }

    #[test]
    fn test_rejects_resource_trip_even_with_complete_summary() {
        assert!(judge("100% tests passed, 0 tests failed out of 8", RESOURCE_RC).is_err());
    }
}

#[cfg(test)]
mod compile_error_tests {
    //! D-103: compiler error locations from build logs, and the bar's reason when its build broke.
    use super::*;

    const WT: &str = "/work/zene-train";

    fn files(log: &str) -> Vec<(String, u32)> {
        compile_errors(log, Path::new(WT)).into_iter().map(|e| (e.file, e.line)).collect()
    }

    #[test]
    fn the_live_train_36_line_is_found() {
        let log = "tests/src/core/ExportWavWriteErrorTest.cpp:267:2: error: '#endif' without '#if'\n";
        let e = compile_errors(log, Path::new(WT));
        assert_eq!(
            e,
            vec![CompileError {
                file: "tests/src/core/ExportWavWriteErrorTest.cpp".into(),
                line: 267,
                message: "'#endif' without '#if'".into()
            }]
        );
    }

    #[test]
    fn gcc_absolute_path_under_the_worktree_is_made_relative() {
        let log = "/work/zene-train/src/core/Song.cpp:12:5: error: 'foo' was not declared in this scope\n";
        assert_eq!(files(log), vec![("src/core/Song.cpp".to_string(), 12)]);
    }

    #[test]
    fn ninja_relative_path_from_the_build_dir_loses_its_dotdots() {
        let log = "[412/2200] Building CXX object tests/CMakeFiles/x.dir/src/core/X.cpp.o\n\
                   FAILED: tests/CMakeFiles/x.dir/src/core/X.cpp.o\n\
                   /usr/bin/c++ -I../include -c ../tests/src/core/X.cpp\n\
                   ../tests/src/core/X.cpp:3:10: fatal error: missing.h: No such file or directory\n\
                   compilation terminated.\n\
                   ninja: build stopped: subcommand failed.\n";
        let e = compile_errors(log, Path::new(WT));
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].file, "tests/src/core/X.cpp");
        assert_eq!(e[0].message, "missing.h: No such file or directory");
    }

    #[test]
    fn clang_with_colour_and_make_noise() {
        let log = "\x1b[1m/work/zene-train/src/gui/A.cpp:7:1: \x1b[0m\x1b[0;1;31merror: \x1b[0m\x1b[1munknown type name 'Foo'\x1b[0m\n\
                   1 error generated.\n\
                   make[2]: *** [src/CMakeFiles/zene.dir/build.make:76: src/gui/A.cpp.o] Error 1\n\
                   make[1]: *** [CMakeFiles/Makefile2:1234: src/CMakeFiles/zene.dir/all] Error 2\n";
        assert_eq!(files(log), vec![("src/gui/A.cpp".to_string(), 7)]);
    }

    #[test]
    fn path_line_error_without_a_column() {
        let log = "src/core/B.cpp:44: error: expected ';' before '}' token\n";
        assert_eq!(files(log), vec![("src/core/B.cpp".to_string(), 44)]);
    }

    #[test]
    fn include_chains_notes_and_warnings_are_not_errors() {
        let log = "In file included from /work/zene-train/include/Engine.h:5,\n\
                   \x20                from /work/zene-train/src/core/C.cpp:3:\n\
                   /work/zene-train/include/Mixer.h:88:7: error: redefinition of 'class Mixer'\n\
                   /work/zene-train/include/Mixer.h:20:7: note: previous definition of 'class Mixer'\n\
                   /work/zene-train/src/core/C.cpp:9:3: warning: unused variable 'x' [-Wunused-variable]\n";
        assert_eq!(files(log), vec![("include/Mixer.h".to_string(), 88)]);
    }

    #[test]
    fn build_directory_and_system_paths() {
        let log = "/work/zene-train/build/src/moc_Foo.cpp:12:1: error: generated\n\
                   build/tests/x_autogen/mocs.cpp:3:1: error: generated too\n\
                   /usr/include/c++/14/bits/x.h:1:1: error: outside\n";
        // Generated files are dropped; a path outside the worktree is kept as is (it matches no merge).
        assert_eq!(files(log), vec![("/usr/include/c++/14/bits/x.h".to_string(), 1)]);
    }

    #[test]
    fn repeated_locations_count_once() {
        let log = "a/b.cpp:1:1: error: x\na/b.cpp:1:9: error: y\na/b.cpp:2:1: error: z\n";
        assert_eq!(files(log), vec![("a/b.cpp".to_string(), 1), ("a/b.cpp".to_string(), 2)]);
    }

    #[test]
    fn a_merge_file_names_the_error_by_path_or_suffix() {
        assert!(names_file("tests/src/core/X.cpp", "tests/src/core/X.cpp"));
        assert!(names_file("src/X.cpp", "/elsewhere/checkout/src/X.cpp"));
        assert!(!names_file("X.cpp", "src/AX.cpp"));
    }

    #[test]
    fn the_bar_reason_names_the_first_compile_error() {
        let log = "[1/9] Building CXX\n\
                   tests/src/core/ExportWavWriteErrorTest.cpp:267:2: error: '#endif' without '#if'\n\
                   ninja: build stopped: subcommand failed.\n";
        assert_eq!(
            bar_no_test_reason(2, log, Path::new(WT), false),
            "bar build failed: tests/src/core/ExportWavWriteErrorTest.cpp:267: '#endif' without '#if'; \
             set [train] full_build_command so the train can blame the merge"
        );
        assert!(bar_no_test_reason(2, log, Path::new(WT), true).contains("widen it"));
    }

    #[test]
    fn the_bar_reason_keeps_oom_first_and_the_generic_text_last() {
        let oom = "x.cpp:1:1: error: y\nc++: fatal error: Killed signal terminated program cc1plus\nout of memory\n";
        assert!(bar_no_test_reason(1, oom, Path::new(WT), false).starts_with(OOM_REASON));
        assert_eq!(
            bar_no_test_reason(2, "ctest: something odd\n", Path::new(WT), false),
            "bar exited rc 2 with no failing test parsed from its output"
        );
    }
}
