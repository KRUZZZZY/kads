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
    if !dry_run {
        store.kv_set(LOCK_KEY, &format!("{} {}", std::process::id(), ts(now)), now)?;
    }
    let opts = Opts { now, force, dry_run, disk_free_gb, sweep, cfg };
    let mut work = Work { map: cfg.map(|c| c.status_map()), ..Work::default() };
    let verdict = match run_locked(repo, store, opts, &mut work) {
        Ok(v) => v,
        Err(e) => abort(store, now, &mut work, format!("{e:#}")),
    };
    // Settling happens before the lock is released. Its error is returned after the release, and
    // the verdict is already recorded in `trains`.
    let settled = if dry_run { Ok(()) } else { settle(store, repo, cfg, &verdict, &work, now) };
    if !dry_run {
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
    let wt = worktree(repo);
    w.base = base.clone();
    w.wt = wt.clone();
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
    if !git(&wt, &["status", "--porcelain"])?.trim().is_empty() {
        return Ok(TrainVerdict::Postponed {
            reason: "train worktree not clean".into(),
            clears: "clean or reset the train worktree".into(),
        });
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

    // 4. Disk.
    if let Some(free) = o.disk_free_gb {
        let floor = repo.resources.disk_floor_gb;
        if free < floor {
            return Ok(TrainVerdict::Postponed {
                reason: format!("only {free:.1} GB free"),
                clears: format!("free disk above the floor ({floor:.1} GB)"),
            });
        }
    }

    // 5. Dry run: each candidate against the fix base, not against the running train.
    let max_merges = repo.train.max_merges as usize;
    let containment = GitContainment { repo: PathBuf::from(&repo.repo.path) };
    let cands: Vec<AcceptedRow> = match &gate {
        Some(snap) if snap.advisory => {
            sweep::select_candidates_advisory(snap, &sel.candidates, max_merges, &containment, &mut w.notes)
        }
        Some(snap) => sweep::select_candidates(snap, &sel.candidates, max_merges, &containment)?,
        None => sel.candidates.into_iter().take(max_merges).collect(),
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
    let mut plan: Vec<Planned> = Vec::new();
    let mut conflicts: Vec<(AcceptedRow, Vec<String>)> = Vec::new();
    for row in cands {
        match merge_tree(&wt, &base, &row.head)? {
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
    if !o.dry_run {
        for (row, files) in &conflicts {
            let reason = format!("train dry-run conflict: {}", summarize(files));
            port_pending(store, w.map.as_ref(), &row.unit, &reason, &base, o.now, &mut w.notes)?;
            store.kv_set(&excluded_key(&row.branch), &base, o.now)?;
            w.settled.push(Settled {
                unit: row.unit.clone(),
                branch: row.branch.clone(),
                sha: row.head.clone(),
                outcome: "excluded",
            });
        }
    }

    // 6. Dry run stops here.
    if o.dry_run {
        return Ok(TrainVerdict::Postponed {
            reason: format!("dry run: would merge {}, conflicts {}", plan.len(), conflicts.len()),
            clears: "-".into(),
        });
    }
    if plan.is_empty() && pending.is_empty() {
        return Ok(TrainVerdict::Postponed {
            reason: format!(
                "no candidate applies cleanly to {base} ({} conflict(s) marked port-pending)",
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
    w.logs = log_dir(repo, o.now);
    git(&wt, &["checkout", "-b", name.as_str(), base.as_str()])?;

    // 8. Merge loop. A merge that fails is aborted and its unit goes port-pending.
    for p in plan {
        let before = rev_parse(&wt, "HEAD")?;
        let mut args = vec!["merge", "--no-ff", "--no-edit"];
        if p.generated {
            args.extend(["-X", "ours"]);
        }
        args.push(p.row.head.as_str());
        let r = git_rc(&wt, &args)?;
        if r.rc != 0 {
            let files = git(&wt, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
            let _ = git_rc(&wt, &["merge", "--abort"]);
            ensure_clean(&wt)?;
            let why = if files.trim().is_empty() {
                r.stderr.trim().to_string()
            } else {
                summarize(&lines(&files))
            };
            port_pending(
                store,
                w.map.as_ref(),
                &p.row.unit,
                &format!("train merge conflict: {why}"),
                &base,
                o.now,
                &mut w.notes,
            )?;
            w.settled.push(Settled {
                unit: p.row.unit.clone(),
                branch: p.row.branch.clone(),
                sha: p.row.head.clone(),
                outcome: "excluded",
            });
            continue;
        }
        let after = rev_parse(&wt, "HEAD")?;
        if after == before {
            w.settled.push(Settled {
                unit: p.row.unit.clone(),
                branch: p.row.branch.clone(),
                sha: p.row.head.clone(),
                outcome: "noop",
            });
            continue;
        }
        w.merged.push(Merged {
            unit: p.row.unit,
            branch: p.row.branch,
            head: p.row.head,
            merge_sha: after,
        });
    }

    // 8a. Verified repairs (D-58), applied after the candidate merges as the Python train did. A
    // conflicting repair errors here: the attempt aborts, the tree goes back to the base, and the
    // repair stays pending.
    let applied_repairs = repair::apply(&wt, &name, &pending)?;
    if !applied_repairs.is_empty() {
        w.notes.push(format!("applied verified repairs: {}", applied_repairs.join(", ")));
    }

    // 8b. Terra merged gate (D-57): the merged set must hold every required fix, and the gate must
    // still be clear. Checked again before promotion.
    if let Some(reason) = sweep_hold(&gate, &w.merged, &mut w.notes) {
        return Ok(TrainVerdict::Postponed { reason, clears: SWEEP_CLEARS.into() });
    }

    // 9. Build. A broken build reverts the last merge and retries, up to max_reverts.
    if !repo.commands.build.trim().is_empty() {
        let mut reverts: u32 = 0;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let log = w.logs.join(format!("build-{attempt}.log"));
            let c = run_fresh(&repo.commands.build, &wt, BUILD_TIMEOUT, &log, rss_limit_mb(repo)).cmd;
            if c.rc == 0 && !c.timed_out {
                break;
            }
            if reverts >= repo.train.max_reverts {
                return finish_failed(
                    store,
                    o.now,
                    w,
                    format!("build still broken after {reverts} revert(s) (max_reverts {})", repo.train.max_reverts),
                );
            }
            let Some(last) = w.merged.pop() else {
                return finish_failed(
                    store,
                    o.now,
                    w,
                    format!("build fails (rc {}) with no merge left to revert", c.rc),
                );
            };
            let rv = git_rc(&wt, &["revert", "-m", "1", "--no-edit", last.merge_sha.as_str()])?;
            if rv.rc != 0 {
                let _ = git_rc(&wt, &["revert", "--abort"]);
                return finish_failed(
                    store,
                    o.now,
                    w,
                    format!("revert of {} failed while fixing the build", last.branch),
                );
            }
            port_pending(store, w.map.as_ref(), &last.unit, "build broke after merge", &base, o.now, &mut w.notes)?;
            w.settled.push(Settled {
                unit: last.unit,
                branch: last.branch,
                sha: last.head,
                outcome: "reverted",
            });
            reverts += 1;
        }
    }

    // 9b. Hosted CI candidate push (D-82): the candidate as built, before the bar, whatever the bar
    // later says. The train does not wait for CI and never fails on it: the step's line goes to the
    // notes. A dry run pushes nothing.
    if let (false, Some(set)) = (o.dry_run, o.cfg) {
        let name = w.name.clone().unwrap_or_default();
        if !name.is_empty() {
            match rev_parse(&wt, "HEAD") {
                Ok(sha) => {
                    let state = w.logs.join("ci");
                    if let Some(line) = ci::push_candidate(&*store, repo, set, &state, o.now, &name, &sha) {
                        w.notes.push(line);
                    }
                }
                Err(e) => w.notes.push(format!("hosted CI candidate push skipped: {e:#}")),
            }
        }
    }

    // 10. Test bar. Only failures that are not in the baseline count.
    if !repo.train.bar_command.trim().is_empty() {
        let jobs = store
            .kv_get(BAR_JOBS_KEY)?
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(repo.train.bar_jobs);
        let cmd = repo.train.bar_command.replace("{jobs}", &jobs.to_string());
        let log = w.logs.join("bar.log");
        let run = run_fresh(&cmd, &wt, BAR_TIMEOUT, &log, rss_limit_mb(repo));
        let c = run.cmd;
        if c.timed_out {
            return finish_failed(store, o.now, w, format!("bar timed out after {}s", BAR_TIMEOUT.as_secs()));
        }
        if let Some(line) = &run.resource_failure {
            return finish_failed(store, o.now, w, format!("{RESOURCE_REASON}: bar over its memory budget ({line})"));
        }
        let text = fs::read_to_string(&log).unwrap_or_default();
        let failing = failing_tests(&text)?;
        if let Err(why) = judge_bar(&text, c.rc, &failing) {
            let reason = if c.rc != 0 && failing.is_empty() {
                if is_oom_kill(c.rc, &text) {
                    format!("{OOM_REASON} (rc {})", c.rc)
                } else {
                    format!("bar exited rc {} with no failing test parsed from its output", c.rc)
                }
            } else {
                format!("bar output rejected: {why}")
            };
            return finish_failed(store, o.now, w, reason);
        }
        let baseline: BTreeSet<String> = read_list(
            Path::new(&repo.repo.path),
            &repo.train.baseline_file,
        )?
        .into_iter()
        .collect();
        for name in failing.difference(&baseline) {
            w.seq += 1;
            // Passing alone means the failure was load, not the change.
            if focused_passes(repo, &w.wt, &w.logs, name, w.seq) == Some(true) {
                w.flaky.push(name.clone());
                continue;
            }
            if try_pin(store, repo, o, w, name)? {
                continue;
            }
            ensure_testfix(store, o.now, name)?;
            return finish_failed(store, o.now, w, format!("unpinned new failure {name}"));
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
    store.kv_set(GATES_KEY, &serde_json::to_string(&rows)?, o.now)?;

    // 12. Promote. The fix base is written last; everything before it can be redone.
    if let Some(reason) = sweep_hold(&gate, &w.merged, &mut w.notes) {
        return Ok(TrainVerdict::Postponed { reason, clears: SWEEP_CLEARS.into() });
    }
    let name = w.name.clone().unwrap_or_default();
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
    store.kv_set(FIX_BASE_KEY, &name, o.now)?;
    store.kv_set("fix_base.source", "kads", o.now)?;
    // After the fix base write (the commit point): a crash before this leaves the repairs pending.
    repair::mark_promoted(store, &base_commit, &name, &applied_repairs, o.now)?;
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
        let removed = remove_merged_worktrees(store, &wt, &merged);
        if !removed.is_empty() {
            record_event(
                store,
                o.now,
                &format!("train {name}: removed {} merged worktree(s)", removed.len()),
                json!({ "train": name, "removed": removed }),
            )?;
        }
    }
    Ok(TrainVerdict::Promoted { train: name, sha, merged })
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
/// conflict excluded it while this fix base was current, when its unit is port-pending or
/// waiting on integration, or when its head is already in the base.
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

    let mut notes = Vec::new();
    let mut out: Vec<(usize, AcceptedRow)> = Vec::new();
    for (branch, row) in newest {
        if excluded.contains(&branch) {
            notes.push(format!("{branch}: listed in the exclude file"));
            continue;
        }
        if store.kv_get(&excluded_key(&branch))?.as_deref() == Some(base) {
            notes.push(format!("{branch}: conflicted with {base}; waits for the fix base to move"));
            continue;
        }
        if let Some(u) = store.get_unit(&row.unit)? {
            if matches!(u.status, UnitStatus::PortPending | UnitStatus::IntegrationRequest) {
                notes.push(format!("{branch}: unit is {}", u.status));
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
        out.push((rank, row));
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

fn merge_tree(wt: &Path, base: &str, head: &str) -> Result<Tree> {
    let o = git_rc(wt, &["merge-tree", "--write-tree", base, head])?;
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

fn log_dir(repo: &RepoFile, now: DateTime<Utc>) -> PathBuf {
    PathBuf::from(&repo.paths.runs_dir)
        .join("train")
        .join(now.format("%Y%m%dT%H%M%S%3fZ").to_string())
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
fn focused_passes(repo: &RepoFile, wt: &Path, logs: &Path, name: &str, tag: usize) -> Option<bool> {
    let tmpl = repo.commands.test_focused.trim();
    if tmpl.is_empty() {
        return None;
    }
    let cmd = tmpl.replace("{tests}", name);
    let c = run_fresh(&cmd, wt, FOCUSED_TIMEOUT, &logs.join(format!("focused-{tag}.log")), rss_limit_mb(repo)).cmd;
    Some(c.rc == 0 && !c.timed_out)
}

/// Confirms by reversal that the merge touching a file named after `name` is the cause:
/// reverts it, reruns the test alone, keeps the revert on a pass and undoes it otherwise.
/// Returns true when the culprit was reverted and its unit set port-pending.
fn try_pin(store: &mut Store, repo: &RepoFile, o: Opts, w: &mut Work, name: &str) -> Result<bool> {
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
    if focused_passes(repo, &w.wt, &w.logs, name, w.seq) != Some(true) {
        git(&w.wt, &["reset", "--hard", pre.as_str()])?;
        w.notes.push(format!("reverting {} did not clear {name}; undone", victim.branch));
        return Ok(false);
    }
    w.merged.remove(pos);
    w.settled.push(Settled {
        unit: victim.unit.clone(),
        branch: victim.branch.clone(),
        sha: victim.head.clone(),
        outcome: "reverted",
    });
    let base = w.base.clone();
    port_pending(store, w.map.as_ref(), &victim.unit, &format!("pinned by test {name}"), &base, o.now, &mut w.notes)?;
    Ok(true)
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
                let failure = handoff::Failure {
                    train,
                    base,
                    reason: reason.clone(),
                    failure_id,
                    attempt,
                    bar_log: w.logs.join("bar.log").display().to_string(),
                    merges: w.merged.iter().map(|m| m.branch.clone()).collect(),
                    wt: w.wt.clone(),
                };
                handoff::failure(store, cfg, repo, &failure, now)?;
            } else if let TrainVerdict::Failed { reason } = verdict {
                if let Some(req) = doctor::note_failure(store, repo, reason, now)? {
                    store.kv_set(doctor::PENDING_KEY, &serde_json::to_string(&req)?, now)?;
                }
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
        _ => format!("no train due: {reason}"),
    };
    let base = fix_base(store, repo)?;
    record_event(store, now, &summary, json!({ "train_verdict": verdict, "reason": reason, "clears": clears, "base": base }))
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
    let started = ts(w.started.unwrap_or(now));
    let finished = ts(now);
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
/// when it is a directory whose name starts with `kads-`. `--force` because a build tree is untracked
/// content; the branch and its commits are not touched. A failure is skipped: disk hygiene never fails
/// a promoted train. Returns the paths removed.
fn remove_merged_worktrees(store: &Store, train_wt: &Path, merged: &[String]) -> Vec<String> {
    let mut removed = Vec::new();
    for id in merged {
        let Ok(Some(unit)) = store.get_unit(id) else { continue };
        let Some(path) = unit.data.get("worktree").and_then(serde_json::Value::as_str) else { continue };
        let dir = Path::new(path);
        let ours = dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("kads-"));
        if !ours || !dir.is_dir() {
            continue;
        }
        if git_rc(train_wt, &["worktree", "remove", "--force", path]).is_ok_and(|out| out.rc == 0) {
            removed.push(path.to_string());
        }
    }
    removed
}

fn record_event(store: &Store, now: DateTime<Utc>, summary: &str, data: serde_json::Value) -> Result<()> {
    store.append_event(&EventRecord::new(EventKind::Train, "train", summary).at(now).data(data))?;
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
    match map {
        Some(map) => store.set_status_synced(id, status, reason, "train", now, map)?,
        None => store.set_status(id, status, reason, "train", now)?,
    }
    Ok(true)
}

/// Ends the attempt as Failed: switches back to the fix base, records the verdict.
fn finish_failed(store: &Store, now: DateTime<Utc>, w: &Work, reason: String) -> Result<TrainVerdict> {
    let name = w.name.clone().unwrap_or_default();
    git(&w.wt, &["checkout", w.base.as_str()])?;
    record_train(store, w, now, "failed", &reason, "")?;
    record_event(
        store,
        now,
        &format!("train {name} failed: {reason}"),
        json!({ "train": name, "base": w.base, "reason": reason, "notes": w.notes }),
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
    let switched = matches!(git_rc(&w.wt, &["checkout", w.base.as_str()]), Ok(o) if o.rc == 0);
    let error = if switched {
        error
    } else {
        format!("{error}; the worktree could not be switched back to {}", w.base)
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
        Ok(Some(v)) => out.push(format!("lock: held ({v})")),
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
    out.extend(doctor::describe(store, repo));
    out.extend(ci_why_lines(store, policy, ci_active));
    out.extend(sweep_why_lines(store, repo, &policy.sweep_gate));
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
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(kads_adapters::no_push_env())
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

/// Lines of a repo-relative list file, trimmed, without blanks and `#` comments. A missing
/// file is an empty list; any other read error is an error.
pub(crate) fn read_list(root: &Path, rel: &str) -> Result<Vec<String>> {
    if rel.trim().is_empty() {
        return Ok(Vec::new());
    }
    let path = root.join(rel);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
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
