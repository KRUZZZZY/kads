//! Retention for train repair checkouts (D-180).
//!
//! `kads train repair-checkout` (and the supervisor's repair tooling) makes one full checkout per
//! repair attempt under `[repair] trees_dir`, and nothing removed them: on 2026-11-27 the zene
//! instance held 69 of them (70 GB, ~1 GB each) going back to train 27. The worktree collector
//! (task `worktree-gc`, `kads worktree gc`) now also removes the ones that hold nothing worth
//! keeping. A tree is removed only when every one of these holds:
//!
//! - `[worktree_gc] repair_trees_keep_hours` is above 0 (0, the default, turns this off);
//! - it is a linked git worktree (anything else under `trees_dir` is never touched);
//! - nothing in it or in its git admin files (HEAD, index, reflog) changed for that many hours,
//!   and no process works inside it;
//! - it has no uncommitted change outside `[worktree_gc] build_dir`;
//! - no repair record naming it is still in `review` (a rejected repair is redone in its tree);
//! - its own commits (base..HEAD, base being the revision it was checked out at, read from the
//!   directory name `<rev>-<stamp>`, else its merge base with the fix base) are each already in the
//!   current fix base or on the branch of a repair recorded from it (`git cherry`, so a cherry-picked
//!   or `commit-tree` copy counts).
//!
//! Removal is `git worktree remove --force` from the repository plus `git worktree prune`, after
//! repointing any alternates file that names the tree. A dry run plans the same and removes nothing.
//! One `housekeeping` event per tree removed.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_store::Store;
use serde::Serialize;
use serde_json::json;

use crate::train::git_rc;
use crate::worktree_gc::{admin_dir, alternates_into, canon, common_of, dirty_outside, disk_usage, gb, process_in, repoint_alternates, ACTOR};

/// One repair tree and what the collector did (or would do) with it.
#[derive(Debug, Clone, Serialize)]
pub struct TreeItem {
    pub dir: PathBuf,
    /// `remove` or `keep`.
    pub action: String,
    pub reason: String,
    /// Bytes a removal frees (measured only for trees to remove).
    pub bytes: u64,
    /// After execution: `removed`, `kept: ...` or `failed: ...`; `would remove` in a dry run.
    pub outcome: String,
}

/// The result of one pass over `[repair] trees_dir`.
#[derive(Debug, Clone, Serialize)]
pub struct TreesReport {
    pub root: PathBuf,
    pub keep_hours: f64,
    pub dry_run: bool,
    pub items: Vec<TreeItem>,
    pub freed: u64,
    pub notes: Vec<String>,
}

impl TreesReport {
    pub fn removed(&self) -> usize {
        self.items.iter().filter(|i| i.action == "remove" && !i.outcome.starts_with("failed") && !i.outcome.starts_with("kept")).count()
    }

    pub fn summary(&self) -> String {
        let verb = if self.dry_run { "would free" } else { "freed" };
        let mut line = format!(
            "repair trees: {verb} {} in {} of {} tree(s) idle {} h",
            gb(self.freed),
            self.removed(),
            self.items.len(),
            self.keep_hours
        );
        let failed = self.items.iter().filter(|i| i.outcome.starts_with("failed")).count();
        if failed > 0 {
            line.push_str(&format!(", {failed} failed"));
        }
        for n in &self.notes {
            line.push_str(&format!("; {n}"));
        }
        line
    }
}

/// The revision a repair tree was checked out at: its directory name less the trailing
/// `-<digits>` stamp ([`crate::repair::checkout`] names trees `<last path segment of rev>-<stamp>`).
pub fn rev_of_name(name: &str) -> Option<&str> {
    let (rev, stamp) = name.rsplit_once('-')?;
    (!rev.is_empty() && !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit())).then_some(rev)
}

fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    git_rc(dir, args).ok().filter(|o| o.rc == 0).map(|o| o.stdout.trim().to_string())
}

/// The commit `rev` names in `wt`: the revision itself, else a branch whose last segments are `rev`
/// (`m0-train-35` -> `050/m0-train-35`).
fn resolve_rev(wt: &Path, rev: &str) -> Option<String> {
    if let Some(c) = git_ok(wt, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]) {
        return Some(c);
    }
    let refs = git_ok(wt, &["for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes"])?;
    let suffix = format!("/{rev}");
    let name = refs.lines().find(|r| r.ends_with(&suffix))?;
    git_ok(wt, &["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")])
}

/// The `+` lines of `git cherry <upstream> HEAD <base>`: own commits whose patch `upstream` lacks.
/// None when git cannot answer.
fn missing_from(wt: &Path, upstream: &str, base: &str) -> Option<BTreeSet<String>> {
    let o = git_rc(wt, &["cherry", upstream, "HEAD", base]).ok().filter(|o| o.rc == 0)?;
    Some(o.stdout.lines().filter_map(|l| l.strip_prefix("+ ")).map(|s| s.trim().to_string()).collect())
}

/// The newest change among the tree's top directory, its `.git` file and its admin files.
fn last_touch(wt: &Path, admin: &Path) -> Option<DateTime<Utc>> {
    let paths = [wt.to_path_buf(), wt.join(".git"), admin.join("HEAD"), admin.join("index"), admin.join("logs").join("HEAD")];
    paths.iter().filter_map(|p| fs::symlink_metadata(p).ok()?.modified().ok()).max().map(DateTime::<Utc>::from)
}

/// Why `wt` must stay, or None when it may go. `fix_base` is the fix base commit; `review` the
/// trees named by a repair still in review; `branches` the repair branches recorded from `wt`.
fn keep_reason(wt: &Path, cfg: &ConfigSet, now: DateTime<Utc>, cwds: &[(u32, PathBuf)], fix_base: Option<&str>, review: &BTreeSet<PathBuf>, branches: &[String]) -> Option<String> {
    let gc = &cfg.repo.worktree_gc;
    let Some(admin) = admin_dir(wt) else {
        return Some("not a linked git worktree".into());
    };
    if let Some(pid) = process_in(cwds, wt) {
        return Some(format!("process {pid} runs in it"));
    }
    let age_h = last_touch(wt, &admin).map(|t| (now - t).num_seconds() as f64 / 3600.0);
    match age_h {
        Some(h) if h < gc.repair_trees_keep_hours => return Some(format!("touched {h:.1} h ago (keep {} h)", gc.repair_trees_keep_hours)),
        None => return Some("cannot read its modification times".into()),
        _ => {}
    }
    if review.contains(&canon(wt)) {
        return Some("a repair from it is still in review".into());
    }
    match dirty_outside(wt, &gc.build_dir) {
        Ok(lines) if !lines.is_empty() => return Some(format!("uncommitted changes ({} path(s))", lines.len())),
        Ok(_) => {}
        Err(e) => return Some(format!("cannot read its status: {e:#}")),
    }
    let Some(fix_base) = fix_base else {
        return Some("no fix base to compare its commits with".into());
    };
    let name = wt.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let base = rev_of_name(&name)
        .and_then(|r| resolve_rev(wt, r))
        .or_else(|| git_ok(wt, &["merge-base", "HEAD", fix_base]));
    let Some(base) = base else {
        return Some("cannot find the revision it was checked out at".into());
    };
    let Some(mut missing) = missing_from(wt, fix_base, &base) else {
        return Some("git cherry against the fix base failed".into());
    };
    for b in branches {
        if missing.is_empty() {
            break;
        }
        if let Some(on_branch) = missing_from(wt, b, &base) {
            missing.retain(|c| on_branch.contains(c));
        }
    }
    if !missing.is_empty() {
        return Some(format!("{} own commit(s) in neither the fix base nor a repair branch", missing.len()));
    }
    None
}

/// Remove one tree: alternates repointed, then `git worktree remove --force` from `repo` and prune.
fn remove_tree(repo: &Path, wt: &Path) -> std::result::Result<(), String> {
    let admin = admin_dir(wt).ok_or("not a linked git worktree")?;
    let common = common_of(&admin).ok_or("no commondir")?;
    let refs = alternates_into(&common, &admin, wt);
    if refs.iter().any(|r| r.repoint.is_none()) {
        return Err("an alternates file names it and cannot be repointed".into());
    }
    if !refs.is_empty() {
        repoint_alternates(&refs).map_err(|e| format!("{e:#}"))?;
    }
    let text = wt.to_string_lossy().into_owned();
    match git_rc(repo, &["worktree", "remove", "--force", "--force", text.as_str()]) {
        Ok(o) if o.rc == 0 => {}
        Ok(o) => return Err(format!("git worktree remove refused: {}", o.stderr.trim())),
        Err(e) => return Err(format!("git worktree remove: {e:#}")),
    }
    let _ = git_rc(repo, &["worktree", "prune"]);
    Ok(())
}

/// Remove the repair trees that hold nothing worth keeping (D-180). `cwds` are the working
/// directories of running processes ([`crate::worktree_gc::process_cwds`]).
pub fn prune(store: &Store, cfg: &ConfigSet, now: DateTime<Utc>, dry_run: bool, cwds: &[(u32, PathBuf)]) -> Result<TreesReport> {
    let keep_hours = cfg.repo.worktree_gc.repair_trees_keep_hours;
    let root = PathBuf::from(cfg.repo.repair.trees_dir.trim());
    let mut report = TreesReport { root: root.clone(), keep_hours, dry_run, items: Vec::new(), freed: 0, notes: Vec::new() };
    if keep_hours <= 0.0 {
        report.notes.push("off (repair_trees_keep_hours = 0)".into());
        return Ok(report);
    }
    if root.as_os_str().is_empty() || !root.is_dir() {
        report.notes.push(format!("no repair trees directory {}", root.display()));
        return Ok(report);
    }
    let repo = kads_job::brief::repo_path(cfg);
    // Never the repository or the train worktree, whatever trees_dir says.
    let mut fenced: BTreeSet<PathBuf> = BTreeSet::from([canon(&repo)]);
    if !cfg.repo.train.worktree.trim().is_empty() {
        fenced.insert(canon(Path::new(&cfg.repo.train.worktree)));
    }
    let fix_base = crate::train::current_fix_base(store, &cfg.repo)
        .ok()
        .filter(|b| !b.is_empty())
        .and_then(|b| git_ok(&repo, &["rev-parse", "--verify", "--quiet", &format!("{b}^{{commit}}")]));
    if fix_base.is_none() {
        report.notes.push("fix base unresolved: nothing removed".into());
    }
    let repairs = store.repairs(None)?;
    let review: BTreeSet<PathBuf> = repairs
        .iter()
        .filter(|r| r.status == kads_store::REPAIR_REVIEW)
        .map(|r| canon(Path::new(&r.worktree)))
        .collect();

    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let c = canon(&dir);
        if fenced.contains(&c) {
            continue;
        }
        let branches: Vec<String> = repairs.iter().filter(|r| canon(Path::new(&r.worktree)) == c).map(|r| r.branch.clone()).collect();
        let mut item = match keep_reason(&dir, cfg, now, cwds, fix_base.as_deref(), &review, &branches) {
            Some(why) => TreeItem { dir: dir.clone(), action: "keep".into(), reason: why, bytes: 0, outcome: String::new() },
            None => TreeItem {
                dir: dir.clone(),
                action: "remove".into(),
                reason: "idle, clean, and its own commits are in the fix base or a repair branch".into(),
                bytes: disk_usage(&dir),
                outcome: if dry_run { "would remove".into() } else { String::new() },
            },
        };
        if item.action == "remove" && !dry_run {
            // A session may have started in it while the others were measured.
            item.outcome = match process_in(&crate::worktree_gc::process_cwds(), &dir) {
                Some(pid) => format!("kept: process {pid} runs in it"),
                None => match remove_tree(&repo, &dir) {
                    Ok(()) => "removed".into(),
                    Err(e) => format!("failed: {e}"),
                },
            };
            if item.outcome == "removed" {
                store.append_event(&EventRecord::new(EventKind::Housekeeping, ACTOR, format!("removed repair tree {} ({})", dir.display(), gb(item.bytes))).at(now).data(json!({
                    "dir": dir,
                    "bytes_freed": item.bytes,
                    "reason": item.reason,
                })))?;
            }
        }
        if item.action == "remove" && (item.outcome == "removed" || item.outcome == "would remove") {
            report.freed += item.bytes;
        }
        report.items.push(item);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::rev_of_name;

    #[test]
    fn the_checkout_revision_is_the_name_less_its_stamp() {
        assert_eq!(rev_of_name("0d5aa1933f48b3783d61160b1945f7222e6f9893-1795205895263392913"), Some("0d5aa1933f48b3783d61160b1945f7222e6f9893"));
        assert_eq!(rev_of_name("m0-train-35-1794800358225163647"), Some("m0-train-35"));
        assert_eq!(rev_of_name("scratch"), None);
        assert_eq!(rev_of_name("notes-v2"), None);
        assert_eq!(rev_of_name("-123"), None);
    }
}
