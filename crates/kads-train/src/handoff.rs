//! The hand-off of a train failure, or of a long postponement, to the supervising session (the
//! Python `train_sol.note_failure` and `note_postponement`, owner 2026-11-03 and 2026-11-13).
//!
//! A hand-off is one unit of the trigger `train-watch` (kind `train-watch`), placed at
//! `[train.handoff].step`. Its `data.job` says which brief the supervise role renders: `failure` (the
//! train failed or aborted) or `postponed` (the next train has not started for hours). The role prompt
//! (`prompts/train-supervise-brief.md`) routes on it.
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
use kads_core::model::EventKind;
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

/// Creates the hand-off unit at the configured step. The trigger's own `step` is replaced by
/// `[train.handoff].step`.
fn submit(store: &mut Store, cfg: &ConfigSet, handoff: &HandoffCfg, target: &str, data: Value, now: DateTime<Utc>) -> Result<String> {
    pipeline::submit_at(store, cfg, TRIGGER_KIND, target, now, data, Some(&handoff.step))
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
    let worktree = if repo.repair.enabled && !repo.repair.trees_dir.trim().is_empty() {
        repo.repair.trees_dir.clone()
    } else {
        "(no repair checkout: [repair] enabled is false; report the diagnosis and do not edit)".to_string()
    };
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
        "configure": configure_command(&repo.train.handoff, &f.wt),
        "pending_repairs": serde_json::to_string_pretty(&pending)?,
        "history": [],
    }))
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
