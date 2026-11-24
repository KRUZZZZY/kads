//! Machine failures are not the unit's (D-161, D-162).
//!
//! * [`classify`] reads a failure's text and names an infrastructure cause: a full disk, a quota, a
//!   ref git could not write, a stale `index.lock`, a read-only file system, no memory.
//! * [`hold`] records one: an account-independent rest on [`INFRA_REST_TARGET`] (gate `infra_hold`)
//!   of 10 minutes, doubled on each repeat within two hours of the last one ending, at most 2 hours,
//!   and one pipeline notice per hold.
//! * [`recover_worktree`] moves a unit worktree directory that is not a real worktree root aside to
//!   `<worktree_root>/.kads-broken/<name>-<timestamp>` (never deleted) and prunes the source repo's
//!   worktree list, so the worktree is made afresh.
//! * [`clear_stale_index_lock`] removes a worktree's `index.lock` older than 10 minutes that no live
//!   git process is using.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, SystemTime};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use kads_core::model::{EventKind, Severity};
use kads_core::records::{EventRecord, Rest, INFRA_REST_TARGET};
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// kv key: the last infrastructure hold, as JSON ([`HoldState`]).
pub const HOLD_KEY: &str = "infra.hold";
/// The first hold's length.
pub const FIRST_HOLD_MIN: i64 = 10;
/// The longest hold.
pub const MAX_HOLD_MIN: i64 = 120;
/// A failure within this long after the last hold ended counts as a repeat (the hold doubles).
pub const REPEAT_WITHIN_MIN: i64 = 120;
/// An `index.lock` older than this, with no live git process on the worktree, is stale.
pub const STALE_LOCK_AGE: StdDuration = StdDuration::from_secs(600);

/// The infrastructure cause named by a failure's text, or None when the text names none.
pub fn classify(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    if lower.contains("no space left on device") || text.contains("ENOSPC") {
        return Some("disk full");
    }
    if lower.contains("disk quota exceeded") || text.contains("EDQUOT") {
        return Some("disk quota exceeded");
    }
    if lower.contains("couldn't set 'refs") || lower.contains("could not set 'refs") {
        return Some("git could not write a ref");
    }
    if lower.contains("index.lock") && lower.contains("file exists") {
        return Some("stale git index.lock");
    }
    if lower.contains("read-only file system") || text.contains("EROFS") {
        return Some("read-only file system");
    }
    if lower.contains("cannot allocate memory") || text.contains("ENOMEM") {
        return Some("out of memory");
    }
    None
}

/// [`classify`] on `text` and, when it names nothing, on the last 64 KiB of `log` (a prepare log).
pub fn classify_with_log(text: &str, log: Option<&Path>) -> Option<&'static str> {
    classify(text).or_else(|| log.and_then(|l| classify(&kads_adapters::tail(l, 64 * 1024))))
}

/// The last infrastructure hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HoldState {
    pub set_at: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub minutes: i64,
    pub cause: String,
}

/// The hold length after `prev` at `now`: 10 minutes, or double the last when it ended less than
/// [`REPEAT_WITHIN_MIN`] ago, capped at [`MAX_HOLD_MIN`].
pub fn next_minutes(prev: Option<&HoldState>, now: DateTime<Utc>) -> i64 {
    match prev {
        Some(p) if now - p.until <= Duration::minutes(REPEAT_WITHIN_MIN) => (p.minutes * 2).clamp(FIRST_HOLD_MIN, MAX_HOLD_MIN),
        _ => FIRST_HOLD_MIN,
    }
}

/// Records an infrastructure failure: sets (or keeps) the dispatch-wide infra hold and, for a new
/// hold, writes one `rest` event and one pipeline notice. Returns when the hold ends. A hold still
/// running is kept as it is (several sessions failing on one full disk are one incident).
pub fn hold(store: &Store, cause: &str, unit: &str, detail: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let prev: Option<HoldState> = store.kv_get(HOLD_KEY)?.and_then(|t| serde_json::from_str(&t).ok());
    if let Some(p) = prev.as_ref().filter(|p| p.until > now) {
        return Ok(p.until);
    }
    let minutes = next_minutes(prev.as_ref(), now);
    let until = now + Duration::minutes(minutes);
    let reason = format!("infrastructure: {cause} ({unit}); new starts wait {minutes} min");
    store.set_rest(&Rest { target: INFRA_REST_TARGET.to_string(), until, reason: reason.clone() })?;
    let state = HoldState { set_at: now, until, minutes, cause: cause.to_string() };
    store.kv_set(HOLD_KEY, &serde_json::to_string(&state)?, now)?;
    let short: String = detail.chars().take(300).collect();
    store.append_event(
        &EventRecord::new(EventKind::Rest, "infra", reason.clone())
            .at(now)
            .unit(unit)
            .data(json!({ "target": INFRA_REST_TARGET, "until": until, "minutes": minutes, "cause": cause, "detail": short })),
    )?;
    store.append_event(
        &EventRecord::new(
            EventKind::Notify,
            "infra",
            format!("KADS infra hold: {cause} on {unit}; unit re-queued, new starts paused {minutes} min"),
        )
        .at(now)
        .data(json!({ "severity": Severity::Pipeline.as_str(), "category": "pipeline", "check": "infra_hold", "cause": cause })),
    )?;
    Ok(until)
}

/// What [`recover_worktree`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Recovered {
    pub path: PathBuf,
    pub moved_to: PathBuf,
    pub problem: String,
}

/// When `wt` exists but is not a real worktree root (no `.git`, or git names another top level),
/// moves it aside to `<parent>/.kads-broken/<name>-<timestamp>` and runs `git worktree prune` in
/// `repo`. Nothing is deleted. None when `wt` is absent or sound.
pub fn recover_worktree(repo: &Path, wt: &Path, now: DateTime<Utc>) -> Result<Option<Recovered>> {
    if !wt.exists() {
        return Ok(None);
    }
    let Some(problem) = kads_adapters::gitsafe::worktree_root_problem(wt) else { return Ok(None) };
    // git could not answer because the machine is in trouble: the tree may be fine, so it stays.
    if classify(&problem).is_some() {
        anyhow::bail!("cannot check worktree {}: {problem}", wt.display());
    }
    let parent = wt.parent().unwrap_or(Path::new("/"));
    let name = wt.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "worktree".to_string());
    let broken = parent.join(".kads-broken");
    fs::create_dir_all(&broken)?;
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let mut moved_to = broken.join(format!("{name}-{stamp}"));
    let mut n = 1;
    while moved_to.exists() {
        moved_to = broken.join(format!("{name}-{stamp}-{n}"));
        n += 1;
    }
    fs::rename(wt, &moved_to).map_err(|e| anyhow::anyhow!("moving broken worktree {} aside: {e}", wt.display()))?;
    // Prune the registration whose directory is gone, so `worktree add` can make it again.
    let _ = crate::checks::git(repo, &["worktree", "prune"]);
    Ok(Some(Recovered { path: wt.to_path_buf(), moved_to, problem }))
}

/// The event for a worktree [`recover_worktree`] moved aside. The unit is not blamed.
pub fn record_recovered(store: &Store, unit: &str, r: &Recovered, now: DateTime<Utc>) -> Result<()> {
    store.append_event(
        &EventRecord::new(
            EventKind::Housekeeping,
            "infra",
            format!("{unit}: broken worktree {} moved to {} ({}); it is made again", r.path.display(), r.moved_to.display(), r.problem),
        )
        .at(now)
        .unit(unit)
        .data(json!({ "worktree": r.path.display().to_string(), "moved_to": r.moved_to.display().to_string(), "problem": r.problem })),
    )?;
    Ok(())
}

/// The git directory of worktree `wt`: `.git` itself, or the `gitdir:` a linked worktree's `.git`
/// file names.
fn git_dir_of(wt: &Path) -> Option<PathBuf> {
    let dotgit = wt.join(".git");
    if dotgit.is_dir() {
        return Some(dotgit);
    }
    let text = fs::read_to_string(&dotgit).ok()?;
    let dir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let p = PathBuf::from(dir);
    Some(if p.is_absolute() { p } else { wt.join(p) })
}

/// Whether a live `git` process works in `wt` (its cwd is inside it, or its command line names it).
fn git_running_in(wt: &Path) -> bool {
    let Ok(wt) = fs::canonicalize(wt) else { return false };
    let wt_text = wt.to_string_lossy().into_owned();
    let Ok(entries) = fs::read_dir("/proc") else { return false };
    for e in entries.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let dir = e.path();
        let comm = fs::read_to_string(dir.join("comm")).unwrap_or_default();
        if !comm.trim().starts_with("git") {
            continue;
        }
        if fs::read_link(dir.join("cwd")).is_ok_and(|c| c.starts_with(&wt)) {
            return true;
        }
        let cmd = fs::read(dir.join("cmdline")).unwrap_or_default();
        if String::from_utf8_lossy(&cmd).contains(&wt_text) {
            return true;
        }
    }
    false
}

/// Removes `wt`'s `index.lock` when it is older than `min_age` and no live git process works in
/// `wt`. Returns the removed path.
pub fn clear_stale_index_lock_aged(wt: &Path, min_age: StdDuration) -> Option<PathBuf> {
    let lock = git_dir_of(wt)?.join("index.lock");
    let modified = fs::metadata(&lock).and_then(|m| m.modified()).ok()?;
    let age = SystemTime::now().duration_since(modified).unwrap_or_default();
    if age < min_age || git_running_in(wt) {
        return None;
    }
    fs::remove_file(&lock).ok()?;
    Some(lock)
}

/// [`clear_stale_index_lock_aged`] at [`STALE_LOCK_AGE`], with a `housekeeping` event when a lock
/// was removed.
pub fn clear_stale_index_lock(store: &Store, unit: &str, wt: &Path, now: DateTime<Utc>) -> Result<Option<PathBuf>> {
    let Some(lock) = clear_stale_index_lock_aged(wt, STALE_LOCK_AGE) else { return Ok(None) };
    store.append_event(
        &EventRecord::new(EventKind::Housekeeping, "infra", format!("{unit}: removed stale {}", lock.display()))
            .at(now)
            .unit(unit)
            .data(json!({ "worktree": wt.display().to_string(), "lock": lock.display().to_string() })),
    )?;
    Ok(Some(lock))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifier_names_machine_failures() {
        assert_eq!(classify("fatal: write error: No space left on device"), Some("disk full"));
        assert_eq!(classify("error: ENOSPC"), Some("disk full"));
        assert_eq!(classify("Disk quota exceeded"), Some("disk quota exceeded"));
        assert_eq!(
            classify("fatal: couldn't set 'refs/heads/kads/fix-3503'"),
            Some("git could not write a ref")
        );
        assert_eq!(
            classify("fatal: Unable to create '/r/.git/worktrees/kads-1/index.lock': File exists."),
            Some("stale git index.lock")
        );
        assert_eq!(classify("cp: cannot create: Read-only file system"), Some("read-only file system"));
        assert_eq!(classify("fork: Cannot allocate memory"), Some("out of memory"));
    }

    #[test]
    fn classifier_leaves_unit_failures_alone() {
        assert_eq!(classify("error: CONFLICT (content): Merge conflict in src/a.cpp"), None);
        assert_eq!(classify("prepare failed (EXIT=2, /runs/x/prepare.log)"), None);
        assert_eq!(classify("undefined reference to `foo'"), None);
        assert_eq!(classify("index.lock"), None);
    }

    #[test]
    fn hold_length_doubles_on_repeats_and_is_capped() {
        let t0 = DateTime::parse_from_rfc3339("2026-11-24T23:00:00Z").unwrap().with_timezone(&Utc);
        assert_eq!(next_minutes(None, t0), 10);
        let mut prev = HoldState { set_at: t0, until: t0 + Duration::minutes(10), minutes: 10, cause: "disk full".into() };
        assert_eq!(next_minutes(Some(&prev), t0 + Duration::minutes(15)), 20);
        prev.minutes = 80;
        assert_eq!(next_minutes(Some(&prev), t0 + Duration::minutes(15)), 120);
        prev.minutes = 120;
        assert_eq!(next_minutes(Some(&prev), t0 + Duration::minutes(15)), 120);
        // Long after the last hold ended: back to the first length.
        assert_eq!(next_minutes(Some(&prev), t0 + Duration::hours(5)), 10);
    }
}
