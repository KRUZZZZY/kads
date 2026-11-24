//! Accepted units whose work is already in the fix base (D-118).
//!
//! A train marks `integrated` only the units it merged (`train.rs`, the promote step). Two kinds of
//! accepted unit are never in that list: a unit whose head is already an ancestor of the base
//! (`select` skips it with "already in <base>": merged by a Python-era train, imported as accepted,
//! or carried in by another branch), and a unit whose accepted row shares its branch with a newer
//! row of another unit (`select` keeps one row per branch, so a batch companion is never `merged`).
//! [`scan`] finds them by ancestry; [`mark`] writes them `integrated`, naming the base tip.
//! The train calls [`after_promote`] once its own members are written.
//!
//! The same module runs the configured post-promotion command (D-166, `[train] after_promote`):
//! [`run_hook`] runs it once after the fix base moves, records the result in kv [`HOOK_KEY`] and
//! as a `train` event, and sends one notice when it fails; [`hook_state`] is what `kads why --train`
//! and `kads health` read.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::pipeline::StatusMap;
use kads_core::config::RepoFile;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::{AcceptedRow, EventRecord};
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::train::git_rc;

/// An accepted unit and the head of its latest accepted row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InBase {
    pub unit: String,
    pub branch: String,
    pub head: String,
}

/// The accepted units against one base.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BaseScan {
    /// The base as named (`050/m0-train-41`) and its tip commit.
    pub base: String,
    pub tip: String,
    /// Heads that are ancestors of the tip: the work is in the base.
    pub in_base: Vec<InBase>,
    /// Heads present in the repo but not in the base: still to merge.
    pub open: Vec<InBase>,
    /// Heads the repo does not have: reported, never moved.
    pub missing: Vec<InBase>,
    /// Accepted units with no accepted row at all.
    pub no_row: Vec<String>,
}

/// Where the train works: `[train] worktree`, else the repo path (as `train.rs` reads it).
pub fn train_dir(repo: &RepoFile) -> PathBuf {
    if repo.train.worktree.trim().is_empty() {
        PathBuf::from(&repo.repo.path)
    } else {
        PathBuf::from(&repo.train.worktree)
    }
}

/// The latest accepted row of each unit (latest `at`; on a tie the later row).
fn latest_rows(store: &Store) -> Result<BTreeMap<String, AcceptedRow>> {
    let mut out: BTreeMap<String, AcceptedRow> = BTreeMap::new();
    for row in store.accepted_rows()? {
        if out.get(&row.unit).is_some_and(|old| old.at > row.at) {
            continue;
        }
        out.insert(row.unit.clone(), row);
    }
    Ok(out)
}

/// Classify every `accepted` unit against the commit `rev` (shown as `base`) in the git directory
/// `dir`. One `git rev-list` of
/// the base answers ancestry for every head (full or abbreviated); only heads outside it are looked
/// up, to tell an open head from a missing one.
pub fn scan(store: &Store, dir: &Path, base: &str, rev: &str) -> Result<BaseScan> {
    let tip = git_rc(dir, &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")])?;
    if tip.rc != 0 {
        bail!("base {base} ({rev}) does not resolve in {}", dir.display());
    }
    let tip = tip.stdout.trim().to_string();
    let list = git_rc(dir, &["rev-list", &tip])?;
    if list.rc != 0 {
        bail!("git rev-list {tip} failed: {}", list.stderr.trim());
    }
    let mut history: Vec<&str> = list.stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    history.sort_unstable();
    let contains = |head: &str| {
        let h = head.trim().to_ascii_lowercase();
        if h.len() < 7 {
            return false;
        }
        let i = history.partition_point(|c| *c < h.as_str());
        history.get(i).is_some_and(|c| c.starts_with(&h))
    };

    let rows = latest_rows(store)?;
    let mut out = BaseScan { base: base.to_string(), tip, ..BaseScan::default() };
    for u in store.units_with_status(&[UnitStatus::Accepted])? {
        let Some(row) = rows.get(&u.id) else {
            out.no_row.push(u.id);
            continue;
        };
        let item = InBase { unit: u.id.clone(), branch: row.branch.clone(), head: row.head.clone() };
        if contains(&row.head) {
            out.in_base.push(item);
        } else if git_rc(dir, &["cat-file", "-e", &format!("{}^{{commit}}", row.head.trim())])?.rc == 0 {
            out.open.push(item);
        } else {
            out.missing.push(item);
        }
    }
    Ok(out)
}

/// The reason written on a unit found in the base.
pub fn reason(scan: &BaseScan, item: &InBase) -> String {
    let tip: String = scan.tip.chars().take(12).collect();
    format!("already in {} ({tip}): accepted head {} is an ancestor (D-118)", scan.base, item.head)
}

/// Write every unit of `scan.in_base` `integrated` (one `unit_status` event each, by `actor`).
/// Units that are no longer `accepted` are left alone. Returns the units moved.
pub fn mark(
    store: &mut Store,
    map: Option<&StatusMap>,
    scan: &BaseScan,
    actor: &str,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let mut moved = Vec::new();
    for item in &scan.in_base {
        if store.get_unit(&item.unit)?.map(|u| u.status) != Some(UnitStatus::Accepted) {
            continue;
        }
        let why = reason(scan, item);
        match map {
            Some(map) => store.set_status_synced(&item.unit, UnitStatus::Integrated, &why, actor, now, map)?,
            None => store.set_status(&item.unit, UnitStatus::Integrated, &why, actor, now)?,
        }
        moved.push(item.unit.clone());
    }
    Ok(moved)
}

/// The promote hook: after a train named `base` is promoted at commit `tip` and its members are
/// written, every other accepted unit whose head the new base contains is marked too.
pub fn after_promote(
    store: &mut Store,
    map: Option<&StatusMap>,
    dir: &Path,
    base: &str,
    tip: &str,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let found = scan(store, dir, base, tip)?;
    mark(store, map, &found, "train", now)
}

// ----- the post-promotion command (D-166) --------------------------------------------------

/// kv key holding the last `[train] after_promote` result (JSON [`HookRecord`]).
pub const HOOK_KEY: &str = "train.after_promote.last";
/// Lines of the command's output kept in the event and the notice.
pub const HOOK_TAIL_LINES: usize = 40;
/// Exit code recorded for a command killed by its timeout.
pub const HOOK_TIMEOUT_RC: i32 = 124;
/// Exit code recorded for a command that could not be started.
pub const HOOK_SPAWN_RC: i32 = 127;

/// One run of the post-promotion command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookRecord {
    /// The promoted branch (`{base}`).
    pub base: String,
    pub sha: String,
    /// Exit code; 124 on timeout, 127 when it could not be started, -1 when killed by a signal.
    pub rc: i32,
    pub timed_out: bool,
    pub started_at: String,
    pub finished_at: String,
    /// The argv as run (placeholders filled).
    pub argv: Vec<String>,
    /// The file holding its whole output.
    pub log: String,
}

impl HookRecord {
    pub fn ok(&self) -> bool {
        self.rc == 0 && !self.timed_out
    }

    fn outcome(&self, timeout: Duration) -> String {
        if self.timed_out {
            format!("timed out after {}s and was killed", timeout.as_secs())
        } else if self.ok() {
            "succeeded (rc 0)".to_string()
        } else {
            format!("failed (rc {})", self.rc)
        }
    }
}

/// `argv` with `{base}`, `{sha}` and `{worktree}` filled.
pub fn fill_hook(argv: &[String], base: &str, sha: &str, worktree: &Path) -> Vec<String> {
    let wt = worktree.display().to_string();
    argv.iter()
        .map(|a| a.replace("{base}", base).replace("{sha}", sha).replace("{worktree}", &wt))
        .collect()
}

/// Runs `[train] after_promote` for the promoted `base` at `sha` in the train worktree `dir`, its
/// output to `log`. Never fails the promotion: the result is written to kv [`HOOK_KEY`] and as a
/// `train` event (with the last [`HOOK_TAIL_LINES`] lines of output when it did not succeed), and a
/// failure or timeout sends one notice. None when no command is configured. `Err` only when the
/// result could not be stored.
pub fn run_hook(
    store: &Store,
    repo: &RepoFile,
    dir: &Path,
    base: &str,
    sha: &str,
    log: &Path,
    now: DateTime<Utc>,
) -> Result<Option<HookRecord>> {
    let Some(argv) = repo.train.after_promote.as_ref().filter(|a| !a.is_empty()) else {
        return Ok(None);
    };
    let timeout = repo.train.after_promote_timeout();
    let argv = fill_hook(argv, base, sha, dir);
    let started = stamp(now);
    let (rc, timed_out) = exec(&argv, dir, timeout, log);
    let rec = HookRecord {
        base: base.to_string(),
        sha: sha.to_string(),
        rc,
        timed_out,
        started_at: rfc(started),
        finished_at: rfc(stamp(now)),
        argv,
        log: log.display().to_string(),
    };
    let at = stamp(now);
    store.kv_set(HOOK_KEY, &serde_json::to_string(&rec)?, at)?;
    let outcome = rec.outcome(timeout);
    let summary = format!("train {base} after_promote {outcome}");
    let mut data = json!({
        "train": base,
        "sha": sha,
        "after_promote": {
            "argv": rec.argv,
            "rc": rec.rc,
            "timed_out": rec.timed_out,
            "log": rec.log,
        },
    });
    if !rec.ok() {
        let tail = tail_lines(log, HOOK_TAIL_LINES);
        data["after_promote"]["tail"] = json!(tail);
        let last = tail.iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
        let text = format!(
            "train {base} promoted, but its after_promote command {outcome}: {}{}; log {}",
            rec.argv.join(" "),
            if last.is_empty() { String::new() } else { format!(" (last line: {})", cut(&last, 200)) },
            rec.log
        );
        store.append_event(&EventRecord::new(EventKind::Train, "train", &summary).at(at).data(data))?;
        store.append_event(
            &EventRecord::new(EventKind::Notify, "train", &text)
                .at(at)
                .data(json!({ "severity": "pipeline", "category": "pipeline" })),
        )?;
    } else {
        store.append_event(&EventRecord::new(EventKind::Train, "train", &summary).at(at).data(data))?;
    }
    Ok(Some(rec))
}

/// What the last post-promotion run says about the current fix base.
#[derive(Debug, Clone, PartialEq)]
pub enum HookState {
    /// `[train] after_promote` is not set.
    Off,
    /// Set, but no fix base has been promoted (kv `fix_base` unset).
    NoBase,
    /// The current fix base's run succeeded.
    Ok(HookRecord),
    /// The current fix base's run failed or timed out.
    Failed(HookRecord),
    /// The current fix base has no run (the last one, if any, was for another base).
    NotRun { base: String, last: Option<HookRecord> },
}

/// The post-promotion state of the current fix base (kv `fix_base` against kv [`HOOK_KEY`]).
pub fn hook_state(store: &Store, repo: &RepoFile) -> HookState {
    if repo.train.after_promote.as_ref().is_none_or(|a| a.is_empty()) {
        return HookState::Off;
    }
    let base = match store.kv_get("fix_base") {
        Ok(Some(b)) if !b.trim().is_empty() => b.trim().to_string(),
        _ => return HookState::NoBase,
    };
    let last: Option<HookRecord> =
        store.kv_get(HOOK_KEY).ok().flatten().and_then(|t| serde_json::from_str(&t).ok());
    match last {
        Some(r) if r.base == base && r.ok() => HookState::Ok(r),
        Some(r) if r.base == base => HookState::Failed(r),
        last => HookState::NotRun { base, last },
    }
}

/// The `kads why --train` line of the post-promotion command.
pub fn hook_why_line(store: &Store, repo: &RepoFile) -> String {
    match hook_state(store, repo) {
        HookState::Off => "after_promote: not configured".into(),
        HookState::NoBase => "after_promote: configured; no train promoted yet".into(),
        HookState::Ok(r) => format!("after_promote: ok for {} ({}) at {}", r.base, short(&r.sha), r.finished_at),
        HookState::Failed(r) => format!(
            "after_promote: FAILED for {} ({}) at {}: {}; log {}",
            r.base,
            short(&r.sha),
            r.finished_at,
            if r.timed_out { "timed out".to_string() } else { format!("rc {}", r.rc) },
            r.log
        ),
        HookState::NotRun { base, last } => format!(
            "after_promote: NOT RUN for the current fix base {base}{}",
            last.map(|r| format!(" (last run: {} rc {} at {})", r.base, r.rc, r.finished_at)).unwrap_or_default()
        ),
    }
}

/// Runs `argv` (no shell) in `cwd`, in its own process group, stdout and stderr appended to `log`.
/// The whole group is killed at `timeout`. Returns (rc, timed out).
fn exec(argv: &[String], cwd: &Path, timeout: Duration, log: &Path) -> (i32, bool) {
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let (stdout, stderr) = match OpenOptions::new().create(true).append(true).open(log) {
        Ok(f) => match f.try_clone() {
            Ok(g) => (Stdio::from(f), Stdio::from(g)),
            Err(_) => (Stdio::from(f), Stdio::null()),
        },
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    let spawned = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .envs(kads_adapters::no_push_env())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            append_line(log, &format!("after_promote: could not start {}: {e}", argv[0]));
            return (HOOK_SPAWN_RC, false);
        }
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            // The child is reaped here, so its pid may be reused: nothing is killed after this.
            Ok(Some(status)) => return (status.code().unwrap_or(-1), false),
            Ok(None) if Instant::now() >= deadline => {
                kill_group(child.id());
                let _ = child.wait();
                append_line(log, &format!("after_promote: timed out after {}s; process group killed", timeout.as_secs()));
                return (HOOK_TIMEOUT_RC, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => {
                kill_group(child.id());
                let _ = child.wait();
                return (-1, false);
            }
        }
    }
}

fn kill_group(pid: u32) {
    // The child was started with process_group(0), so its pgid is its pid.
    // SAFETY: a plain libc call with a negative pid (the process group) and SIGKILL.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

fn append_line(log: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{line}");
    }
}

/// The last `n` lines of `path` (lossy UTF-8; none when it cannot be read).
fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else { return Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].iter().map(|l| cut(l, 500)).collect()
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// The wall clock, never earlier than `now` (as the train stamps its writes, D-113).
fn stamp(now: DateTime<Utc>) -> DateTime<Utc> {
    now.max(Utc::now())
}

fn rfc(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}
