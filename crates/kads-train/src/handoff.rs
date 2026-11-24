//! The hand-off of a train failure, or of a long postponement, to the supervising session (the
//! Python `train_sol.note_failure` and `note_postponement`, owner 2026-11-03 and 2026-11-13).
//!
//! A hand-off is one unit of the trigger `train-watch` (kind `train-watch`), placed at
//! `[train.handoff].step`. Its `data.job` says which brief the supervise role renders: `failure` (the
//! train failed or aborted), `postponed` (the next train has not started for hours), `culprit` (D-140:
//! a branch the train took off because a test was pinned on it, with `[train.handoff] culprits` on) or
//! `repair-rejected`. The role prompt (`prompts/train-supervise-brief.md`) routes on it.
//!
//! Dedupe: a failure is handed off once per (train, failure id), the failure id being the `trains` row
//! (or the time, for an abort before the train branch existed). A postponed next train is handed off
//! once. Merge conflicts and postponements never hand off a failure (the Python rule of
//! `note_failure`).
//!
//! The brief data is what the Python `brief()` computed from the bar log and the merge list. The
//! ports are noted where they differ.

use crate::repair;
use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::config::repo::{HandoffCfg, RepoFile};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState};
use kads_job::pipeline;
use kads_store::{EventFilter, Store};
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// `data.job` of a failure hand-off.
pub const JOB_FAILURE: &str = "failure";
/// `data.job` of a postponed-train hand-off.
pub const JOB_POSTPONED: &str = "postponed";
/// `data.job` of a culprit hand-off (D-140): a branch a train took off because a test was pinned on it.
pub const JOB_CULPRIT: &str = "culprit";
/// Trigger kind the hand-off units are submitted under (pipeline.toml `[[trigger]]`).
pub const TRIGGER_KIND: &str = "train-watch";
/// Lines of the bar log the excerpt carries (the Python brief's tail when no error line matched).
const EXCERPT_LINES: usize = 40;
/// Most file names the brief lists.
const FILES_MAX: usize = 20;

/// One failed or aborted train, as the hand-off needs it.
#[derive(Debug, Clone)]
pub struct Failure {
    /// The train's branch name (`[branches].train` with its number).
    pub train: String,
    /// The fix base the train was cut from.
    pub base: String,
    /// The reason the train failed or aborted, as recorded.
    pub reason: String,
    /// The `trains` row of this attempt (or the time of an abort before the train branch existed).
    pub failure_id: i64,
    /// Failed or aborted attempts of this train, this one included.
    pub attempt: u32,
    /// The train's bar log.
    pub bar_log: String,
    /// Branches merged on the train, oldest first.
    pub merges: Vec<String>,
    /// The train worktree (its build directory holds the CMakeCache the configure line reads).
    pub wt: PathBuf,
}

/// kv key of the once-per-failure dedupe.
fn failure_key(train: &str, failure_id: i64) -> String {
    format!("train.handoff.failure.{train}.{failure_id}")
}

/// kv key of the once-per-next-train dedupe of a postponed hand-off.
fn postponed_key(train: &str) -> String {
    format!("train.handoff.postponed.{train}")
}

/// Hands a failed or aborted train to the supervise step. Returns the new unit id, or None when the
/// failure was already handed off or is not a failure that hands off (a merge conflict or a
/// postponement, as the Python `note_failure`).
pub fn failure(store: &mut Store, cfg: &ConfigSet, repo: &RepoFile, f: &Failure, now: DateTime<Utc>) -> Result<Option<String>> {
    let low = f.reason.to_lowercase();
    if low.contains("postponed") || low.contains("merge conflict") {
        return Ok(None);
    }
    let key = failure_key(&f.train, f.failure_id);
    if store.kv_get(&key)?.is_some() {
        return Ok(None);
    }
    let data = failure_data(store, repo, f)?;
    let id = submit(store, cfg, &repo.train.handoff, &f.train, data, now)?;
    store.kv_set(&key, &id, now)?;
    Ok(Some(id))
}

/// Hands a train that has been postponed for hours to the supervise step, once per next train.
/// `terra` is the gate state as JSON and `log_tail` the recent attempt lines (see [`log_tail`]).
#[allow(clippy::too_many_arguments)]
pub fn postponed(
    store: &mut Store,
    cfg: &ConfigSet,
    repo: &RepoFile,
    next: &str,
    base: &str,
    hours: f64,
    reason: &str,
    terra: Value,
    log_tail: &str,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let key = postponed_key(next);
    if store.kv_get(&key)?.is_some() {
        return Ok(None);
    }
    let data = json!({
        "job": JOB_POSTPONED,
        "train": next,
        "base": base,
        "hours": hours,
        "reason": reason,
        // The Python note_postponement wording: the postponed-brief reads it as the case.
        "why": format!("the train has been postponed for {hours:.0} h: {reason}"),
        "log_tail": log_tail,
        "terra": terra.to_string(),
        "history": [],
    });
    let id = submit(store, cfg, &repo.train.handoff, next, data, now)?;
    store.kv_set(&key, &id, now)?;
    Ok(Some(id))
}

/// kv key of the open hand-off unit of a train (D-156).
fn open_key(train: &str) -> String {
    format!("train.handoff.open.{train}")
}

/// The hand-off unit of `train` that is still open: at the hand-off step, waiting for or running its
/// supervise session (a held, finished or dropped unit is not open).
fn open_unit(store: &Store, handoff: &HandoffCfg, train: &str) -> Result<Option<String>> {
    let Some(id) = store.kv_get(&open_key(train))? else { return Ok(None) };
    let Some(unit) = store.get_unit(&id)? else { return Ok(None) };
    let open = unit.step.as_deref() == Some(handoff.step.as_str())
        && matches!(unit.state, Some(StepState::Pending | StepState::Waiting | StepState::Running));
    Ok(open.then_some(id))
}

/// Creates the hand-off unit at the configured step, or, D-156, gives the hand-off to the train's open
/// unit: one supervise session per train. Every hand-off of a train (its failure, each culprit, a CI
/// failure of its candidate, a rejected repair of it, a postponement) while the train's unit is waiting
/// or running is added to that unit as one more case (`kads_job::agent_run::supervise_case_key`); the
/// session sees it in its next prompt, or in a follow-up session right after its answer. A case that
/// arrives after the session has closed (it answered and found no new case) and that this call wins
/// the claim of goes to a new unit instead. The trigger's own `step` is replaced by
/// `[train.handoff].step`.
fn submit(store: &mut Store, cfg: &ConfigSet, handoff: &HandoffCfg, target: &str, data: Value, now: DateTime<Utc>) -> Result<String> {
    use kads_job::agent_run::{supervise_case_key, supervise_cases, supervise_claim_key, supervise_closed_key};
    if let Some(open) = open_unit(store, handoff, target)? {
        let n = supervise_cases(store, &open)?.last().map_or(1, |(n, _)| n + 1);
        store.kv_set(&supervise_case_key(&open, n), &data.to_string(), now)?;
        let closed = store.kv_get(&supervise_closed_key(&open))?.is_some();
        if !(closed && store.kv_insert_new(&supervise_claim_key(&open, n), "handoff", now)?) {
            let job = data.get("job").and_then(Value::as_str).unwrap_or("?");
            store.append_event(
                &kads_core::records::EventRecord::new(
                    EventKind::Train,
                    "train",
                    format!("hand-off ({job}) of {target} given to its open supervise unit {open} as case {} (one session per train, D-156)", n + 1),
                )
                .at(now)
                .unit(open.as_str())
                .data(json!({"train": target, "job": job, "case": n + 1})),
            )?;
            return Ok(open);
        }
    }
    let id = pipeline::submit_at(store, cfg, TRIGGER_KIND, target, now, data, Some(&handoff.step))?;
    store.kv_set(&open_key(target), &id, now)?;
    Ok(id)
}

/// The brief data of a failure: the Python `brief()` inputs (`why`, `log`, `error_excerpt`,
/// `running_tests`, `files`, `merges`, `worktree`, `configure`, `pending_repairs`, `history`), plus the
/// hand-off's own keys.
fn failure_data(store: &Store, repo: &RepoFile, f: &Failure) -> Result<Value> {
    let text = fs::read_to_string(&f.bar_log).unwrap_or_default();
    let excerpt = tail_lines(&text, EXCERPT_LINES);
    let base_commit = repair::resolve_base(&f.wt, &f.base).unwrap_or_default();
    let pending: Vec<Value> = if base_commit.is_empty() {
        Vec::new()
    } else {
        repair::pending_for(store, &base_commit)?
            .into_iter()
            .map(|r| json!({ "id": r.id, "summary": r.summary }))
            .collect()
    };
    // The failed train's branch is kept by the train; an abort before it existed falls back to the base.
    let (worktree, repair_tree, source_head) = repair_tree(repo, &[f.train.as_str(), f.base.as_str()]);
    Ok(json!({
        "job": JOB_FAILURE,
        "train": f.train,
        "base": f.base,
        "reason": f.reason,
        "bar_log": f.bar_log,
        "attempt": f.attempt,
        "failure_id": f.failure_id,
        "why": f.reason,
        "log": f.bar_log,
        "error_excerpt": excerpt,
        "running_tests": killed_tests(&text),
        "files": named_files(&excerpt),
        "merges": f.merges.iter().map(|b| json!({ "branch": b })).collect::<Vec<_>>(),
        "worktree": worktree,
        "repair_worktree": repair_tree,
        "source_head": source_head,
        "configure": configure_command(&repo.train.handoff, &f.wt),
        "pending_repairs": serde_json::to_string_pretty(&pending)?,
        "history": [],
    }))
}

/// The supervisor's private repair checkout for one incident (D-58), made at the first of `revs` that
/// resolves, when `[repair]` is on. Returns the brief's `worktree` text, the checkout path (empty when
/// none) and the commit it was made at. The session may edit only this checkout; the train worktree is
/// never handed out (stream/train).
fn repair_tree(repo: &RepoFile, revs: &[&str]) -> (String, String, String) {
    const OFF: &str = "(no repair checkout: [repair] enabled is false; report the diagnosis and do not edit)";
    if !repo.repair.enabled || repo.repair.trees_dir.trim().is_empty() {
        return (OFF.to_string(), String::new(), String::new());
    }
    let root = Path::new(&repo.repo.path);
    let Some(sha) = revs
        .iter()
        .find_map(|r| kads_job::checks::git(root, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return (format!("(no repair checkout: none of {revs:?} resolves)"), String::new(), String::new());
    };
    match repair::checkout(&repo.repair, root, &sha) {
        Ok(path) => {
            let p = path.display().to_string();
            (p.clone(), p, sha)
        }
        Err(e) => (format!("(no repair checkout: {e:#})"), String::new(), sha),
    }
}

/// One failed hosted CI run of a train candidate, as the supervisor hand-off needs it.
#[derive(Debug, Clone)]
pub struct CiIncident {
    /// The train the candidate was pushed for.
    pub train: String,
    /// The candidate sha CI ran on.
    pub sha: String,
    /// The workflow run that failed (its name and link).
    pub run_name: String,
    pub url: String,
    /// The CI failure unit queued for it.
    pub unit: String,
    /// The failed-job log on disk, and the lines of it the brief shows.
    pub log: String,
    pub excerpt: String,
}

/// Hands a failed hosted CI run to the supervise step (Sol), once per (sha, run name): the Python
/// `train_ci` passed the same case to `train_sol.note_failure`. The brief is the unblocker brief with
/// the CI reason as its `why`.
pub fn ci_failure(store: &mut Store, cfg: &ConfigSet, repo: &RepoFile, inc: &CiIncident, now: DateTime<Utc>) -> Result<Option<String>> {
    let key = format!("train.handoff.ci.{}.{}", inc.sha, inc.run_name);
    if store.kv_get(&key)?.is_some() {
        return Ok(None);
    }
    let why = format!(
        "Hosted CI {} failed at pinned SHA {} ({}); CI failure unit {} is queued for review and a fix; evidence {}. \
         Supervise its reproduction and fix; repair the train yourself only when the failure is in what the train merged. \
         Distinguish infrastructure from product failures; preserve tests, independent review and release gates.",
        inc.run_name, inc.sha, inc.url, inc.unit, inc.log
    );
    let (worktree, repair_tree, source_head) = repair_tree(repo, &[inc.sha.as_str()]);
    let data = json!({
        "job": JOB_FAILURE,
        "train": inc.train,
        "base": inc.train,
        "reason": why,
        "why": why,
        "bar_log": inc.log,
        "log": inc.log,
        "attempt": 1,
        "failure_id": 0,
        "error_excerpt": inc.excerpt,
        "running_tests": [],
        "files": named_files(&inc.excerpt),
        "merges": [],
        "worktree": worktree,
        "repair_worktree": repair_tree,
        "source_head": source_head,
        "configure": configure_command(&repo.train.handoff, Path::new(&repo.repo.path)),
        "pending_repairs": "[]",
        "history": [],
        "ci_run_name": inc.run_name,
        "ci_source_sha": inc.sha,
        "ci_url": inc.url,
        "ci_bugs": [inc.unit],
        "ci_evidence_log": inc.log,
    });
    let id = submit(store, cfg, &repo.train.handoff, &inc.train, data, now)?;
    store.kv_set(&key, &id, now)?;
    Ok(Some(id))
}

/// A branch a train took off because a test was pinned on it (D-140), as the culprit hand-off needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Culprit {
    /// The culprit's unit, branch and the head the train merged.
    pub unit: String,
    pub branch: String,
    pub head: String,
    /// The merge commit of the culprit on the train branch: the train tree WITH the culprit merged
    /// (the fix base, the merges before it, and the culprit). The repair checkout is made here.
    pub merge_sha: String,
    /// The tests pinned on it.
    pub tests: Vec<String>,
    /// The bar log the pinned test failed in.
    pub bar_log: String,
}

/// kv key of the once-per-(unit, head) dedupe of a culprit hand-off.
fn culprit_key(unit: &str, head: &str) -> String {
    format!("train.handoff.culprit.{unit}.{head}")
}

/// Whether this head of the culprit unit has been handed to the supervise step already (D-140).
pub fn culprit_handed_off(store: &Store, unit: &str, head: &str) -> Result<bool> {
    Ok(store.kv_get(&culprit_key(unit, head))?.is_some())
}

/// kv key that links a repair's `source_head` (the culprit's merge commit) to the culprit it repairs.
/// A pending repair on the current fix base whose source head has this link brings its culprit back
/// to the next train (`train::select`), so the repair delta has the culprit's code to apply to.
pub fn culprit_link_key(source_head: &str) -> String {
    format!("train.culprit.source.{source_head}")
}

/// The culprit a repair was made for: (unit, head), when its `source_head` is a culprit hand-off's.
pub fn culprit_of_repair(store: &Store, source_head: &str) -> Result<Option<(String, String)>> {
    if source_head.trim().is_empty() {
        return Ok(None);
    }
    let Some(text) = store.kv_get(&culprit_link_key(source_head))? else {
        return Ok(None);
    };
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let unit = v.get("unit").and_then(Value::as_str).unwrap_or_default();
    let head = v.get("head").and_then(Value::as_str).unwrap_or_default();
    if unit.is_empty() || head.is_empty() {
        return Ok(None);
    }
    Ok(Some((unit.to_string(), head.to_string())))
}

/// Hands a test-pinned culprit to the supervise step (D-140), once per (unit, head). Returns the new
/// unit id, or None when this head was already handed off. `train` is the train that took it off,
/// `train_base` the fix base that train was cut from, and `base` the fix base the next train is cut
/// from (the train itself when it promoted): a repair is queued under `base`. `merges` are the
/// branches left on the train. The supervisor's repair checkout is made at the culprit's merge
/// commit, so it holds the train tree with the culprit merged.
#[allow(clippy::too_many_arguments)]
pub fn culprit(
    store: &mut Store,
    cfg: &ConfigSet,
    repo: &RepoFile,
    c: &Culprit,
    train: &str,
    train_base: &str,
    base: &str,
    merges: &[String],
    wt: &Path,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let key = culprit_key(&c.unit, &c.head);
    if store.kv_get(&key)?.is_some() {
        return Ok(None);
    }
    let text = fs::read_to_string(&c.bar_log).unwrap_or_default();
    let excerpt = test_excerpt(&text, &c.tests);
    let base_commit = repair::resolve_base(wt, base).unwrap_or_default();
    let pending: Vec<Value> = if base_commit.is_empty() {
        Vec::new()
    } else {
        repair::pending_for(store, &base_commit)?
            .into_iter()
            .map(|r| json!({ "id": r.id, "summary": r.summary }))
            .collect()
    };
    let (worktree, repair_tree, source_head) = repair_tree(repo, &[c.merge_sha.as_str()]);
    let tests = c.tests.join(", ");
    let reason = format!("pinned by test {tests}");
    let why = format!(
        "{} ({}, head {}) was taken off {train} because {tests} failed with it merged and passed without it",
        c.unit, c.branch, c.head
    );
    let data = json!({
        "job": JOB_CULPRIT,
        "train": train,
        "train_base": train_base,
        "base": base,
        "reason": reason,
        "why": why,
        "culprit_unit": c.unit,
        "culprit_branch": c.branch,
        "culprit_head": c.head,
        "culprit_merge": c.merge_sha,
        "tests": c.tests,
        "bar_log": c.bar_log,
        "log": c.bar_log,
        "error_excerpt": excerpt,
        "files": named_files(&excerpt),
        "merges": merges.iter().map(|b| json!({ "branch": b })).collect::<Vec<_>>(),
        "worktree": worktree,
        "repair_worktree": repair_tree,
        "source_head": source_head,
        "configure": configure_command(&repo.train.handoff, wt),
        "pending_repairs": serde_json::to_string_pretty(&pending)?,
        "history": [],
    });
    let id = submit(store, cfg, &repo.train.handoff, train, data, now)?;
    store.kv_set(&key, &id, now)?;
    if !source_head.is_empty() {
        let link = json!({ "unit": c.unit, "branch": c.branch, "head": c.head, "handoff": id });
        store.kv_set(&culprit_link_key(&source_head), &link.to_string(), now)?;
    }
    Ok(Some(id))
}

/// The bar-log lines that name one of `tests` (at most [`EXCERPT_LINES`]), else the log's tail.
fn test_excerpt(text: &str, tests: &[String]) -> String {
    let named: Vec<&str> = text.lines().filter(|l| tests.iter().any(|t| !t.is_empty() && l.contains(t.as_str()))).collect();
    if named.is_empty() {
        return tail_lines(text, EXCERPT_LINES);
    }
    named[named.len().saturating_sub(EXCERPT_LINES)..].join("\n")
}

/// `data.job` of a hand-off that returns a rejected repair to the supervisor.
pub const JOB_REJECTED: &str = "repair-rejected";

/// Returns a repair its review rejected to the supervise step, with the review as the error to fix,
/// once per repair. The brief is the correction brief: same repair checkout, same JSON format.
pub fn repair_rejected(
    store: &mut Store,
    cfg: &ConfigSet,
    repo: &RepoFile,
    rec: &kads_store::RepairRecord,
    review: &str,
    round: u32,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let key = format!("train.handoff.rejected.{}", rec.id);
    if store.kv_get(&key)?.is_some() {
        return Ok(None);
    }
    let error = format!("review round {round} rejected repair {} ({}): {review}", rec.id, rec.summary);
    let data = json!({
        "job": JOB_REJECTED,
        "train": rec.train,
        "base": rec.base_name,
        "reason": error,
        "why": error,
        "verification_error": error,
        "worktree": rec.worktree,
        "repair_worktree": rec.worktree,
        "source_head": rec.source_head,
        "repair_id": rec.id,
        "review_round": round,
        "history": [],
    });
    let id = submit(store, cfg, &repo.train.handoff, &rec.train, data, now)?;
    store.kv_set(&key, &id, now)?;
    Ok(Some(id))
}

/// The configure command of the brief: `cmake -S . -B build -G Ninja <-D lines> -DWANT_WASM=<ON|OFF>`.
/// The `-D` options come from `configure_args` when it is set, else from the `-D` lines of
/// `configure_file`; WASM is read from the train build's CMakeCache.
pub fn configure_command(handoff: &HandoffCfg, wt: &Path) -> String {
    let options: Vec<String> = if handoff.configure_args.is_empty() {
        fs::read_to_string(&handoff.configure_file)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("-D"))
            .map(str::to_string)
            .collect()
    } else {
        handoff.configure_args.iter().map(|a| a.trim().to_string()).collect()
    };
    let cache = fs::read_to_string(wt.join("build/CMakeCache.txt")).unwrap_or_default();
    let wasm = if cache.contains("WANT_WASM:BOOL=ON") { "ON" } else { "OFF" };
    let mut argv: Vec<String> = ["cmake", "-S", ".", "-B", "build", "-G", "Ninja"].iter().map(|s| s.to_string()).collect();
    argv.extend(options);
    argv.push(format!("-DWANT_WASM={wasm}"));
    argv.iter().map(|a| shell_word(a)).collect::<Vec<_>>().join(" ")
}

/// Quotes one word the way Python's `shlex.quote` does: safe words stay bare, anything else is
/// single-quoted.
pub fn shell_word(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }
}

/// Tests that had started but not finished when the bar stopped (a resource kill names no test). The
/// Python `killed_tests`.
pub fn killed_tests(text: &str) -> Vec<String> {
    let started = Regex::new(r"Start\s+\d+: (\S+)").expect("static regex");
    let done = Regex::new(r"Test\s+#\d+: (\S+)").expect("static regex");
    let finished: Vec<&str> = done.captures_iter(text).map(|c| c.get(1).map_or("", |m| m.as_str())).collect();
    started
        .captures_iter(text)
        .map(|c| c.get(1).map_or("", |m| m.as_str()).to_string())
        .filter(|t| !finished.contains(&t.as_str()))
        .collect()
}

/// File names that appear in the excerpt, each once, in order. The Python brief used
/// `td.named_files`, which is not ported; this matches source and build file names by extension.
pub fn named_files(text: &str) -> Vec<String> {
    let re = Regex::new(r"[A-Za-z0-9_./-]+\.(?:cpp|cc|cxx|hpp|h|cmake|txt|sh|py|json|md)\b").expect("static regex");
    let mut out: Vec<String> = Vec::new();
    for m in re.find_iter(text) {
        let name = m.as_str().to_string();
        if !out.contains(&name) {
            out.push(name);
        }
        if out.len() == FILES_MAX {
            break;
        }
    }
    out
}

/// The last `n` lines of `text`.
fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The last 25 train attempt and outcome lines, newest last: the postponed brief's log tail (the
/// Python tail of merge-train.log, which KADS keeps as Train events).
pub fn log_tail(store: &Store) -> Result<String> {
    let events = store.events(&EventFilter { kind: Some(EventKind::Train), ..EventFilter::default() })?;
    let start = events.len().saturating_sub(25);
    Ok(events[start..]
        .iter()
        .map(|e| format!("[{}] {}", e.at.format("%m-%d %H:%M:%S"), e.summary))
        .collect::<Vec<_>>()
        .join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn killed_tests_are_the_started_ones_without_a_result() {
        let text = "1/3 Test #1: A ...   Passed\n Start 2: B\n Start 3: C\n3/3 Test #3: C ...  Passed\n";
        assert_eq!(killed_tests(text), vec!["B".to_string()]);
    }

    #[test]
    fn shell_word_quotes_only_what_needs_it() {
        assert_eq!(shell_word("-DWANT_QT6=ON"), "-DWANT_QT6=ON");
        assert_eq!(shell_word("-DX=a b"), "'-DX=a b'");
        assert_eq!(shell_word("it's"), "'it'\"'\"'s'");
    }
}
