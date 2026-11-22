//! Accepted units whose work is already in the fix base (D-118).
//!
//! A train marks `integrated` only the units it merged (`train.rs`, the promote step). Two kinds of
//! accepted unit are never in that list: a unit whose head is already an ancestor of the base
//! (`select` skips it with "already in <base>": merged by a Python-era train, imported as accepted,
//! or carried in by another branch), and a unit whose accepted row shares its branch with a newer
//! row of another unit (`select` keeps one row per branch, so a batch companion is never `merged`).
//! [`scan`] finds them by ancestry; [`mark`] writes them `integrated`, naming the base tip.
//! The train calls [`after_promote`] once its own members are written.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use kads_core::config::pipeline::StatusMap;
use kads_core::config::RepoFile;
use kads_core::model::UnitStatus;
use kads_core::records::AcceptedRow;
use kads_store::Store;
use serde::Serialize;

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
