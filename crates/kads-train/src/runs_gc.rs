//! Retention for run folders (D-164).
//!
//! Every session writes a folder under `<state_dir>/<runs_dir>` (`<unit>.r<round>`,
//! `<unit>.review.r<round>[.<n>]`, `<unit>.diag.r<round>`, or a pipeline unit's `<unit>/`). Nothing
//! removed them: on 2026-11-24 the zene instance held 83 GB in 1,456 folders (multi-GB test logs,
//! bun `.so` caches, build output). The worktree collector (task `worktree-gc`, `kads worktree gc`)
//! now also prunes them:
//!
//! - Only a folder whose unit is final ([`UnitStatus::is_final`]: integrated, dropped, driver
//!   error, no result), not live (no running session, in-flight dispatch or running step state),
//!   with no process working inside it, and with nothing in it modified for
//!   `[worktree_gc] runs_keep_days` days. A folder that names no unit is never touched.
//! - Inside it, small text artefacts stay: files of at most [`KEEP_MAX_BYTES`] with a text
//!   extension ([`KEEP_EXT`]: proof, result and outcome JSON, `*.md`, logs, small patches) or with no
//!   extension and no NUL byte in their first 8 KiB. Every other file and symlink is deleted, then
//!   the directories left empty. The folder itself stays.
//! - Deletion is `std::fs::remove_file` / `remove_dir`, never a shell `rm` (on this box `rm` may be
//!   a trash wrapper that moves files and frees nothing).
//!
//! A dry run plans the same and deletes nothing. One `housekeeping` event per real run.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::{EventRecord, Unit};
use kads_store::Store;
use serde::Serialize;
use serde_json::json;

use crate::worktree_gc::{class_of, gb, Class, ACTOR};

/// The largest file kept in a pruned folder.
pub const KEEP_MAX_BYTES: u64 = 1 << 20;

/// Extensions of the text artefacts kept (when at most [`KEEP_MAX_BYTES`]).
pub const KEEP_EXT: &[&str] = &["json", "jsonl", "md", "txt", "log", "toml", "yaml", "yml", "patch", "diff", "csv", "xml", "html"];

/// One run folder pruned (or, in a dry run, to be pruned).
#[derive(Debug, Clone, Serialize)]
pub struct RunsItem {
    pub dir: PathBuf,
    pub unit: String,
    pub status: String,
    /// Files and symlinks deleted (to delete).
    pub files: usize,
    /// Bytes they hold on disk.
    pub bytes: u64,
    /// `pruned`, `would prune`, or `failed: ...`.
    pub outcome: String,
}

/// The result of one pruning pass.
#[derive(Debug, Clone, Serialize)]
pub struct RunsReport {
    pub root: PathBuf,
    pub keep_days: f64,
    pub dry_run: bool,
    pub items: Vec<RunsItem>,
    pub freed: u64,
    pub notes: Vec<String>,
}

impl RunsReport {
    pub fn summary(&self) -> String {
        let verb = if self.dry_run { "would free" } else { "freed" };
        let failed = self.items.iter().filter(|i| i.outcome.starts_with("failed")).count();
        let mut line = format!("run folders: {verb} {} in {} folder(s) older than {} d", gb(self.freed), self.items.len() - failed, self.keep_days);
        if failed > 0 {
            line.push_str(&format!(", {failed} failed"));
        }
        for n in &self.notes {
            line.push_str(&format!("; {n}"));
        }
        line
    }
}

/// The runs root: `[paths] runs_dir`, under the instance's state directory when relative.
pub fn runs_root(cfg: &ConfigSet) -> PathBuf {
    let runs = PathBuf::from(&cfg.repo.paths.runs_dir);
    if runs.is_relative() {
        cfg.dir.join(&cfg.repo.paths.state_dir).join(runs)
    } else {
        runs
    }
}

/// The run-folder slug of a unit id (as the session runner names folders): characters outside
/// `[A-Za-z0-9_.-]` become `-`.
fn slug(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' }).collect()
}

/// The unit a folder name belongs to: the name itself, else the name with trailing `.<segment>`s
/// cut one at a time (`Q050-183.2.review.r1.2` -> `Q050-183.2`). The longest match wins, so
/// `5039-port.r1` is `5039-port`, not `5039`.
pub fn unit_for<'a>(name: &str, by_slug: &HashMap<String, &'a Unit>) -> Option<&'a Unit> {
    let mut cand = name;
    loop {
        if let Some(u) = by_slug.get(cand) {
            return Some(u);
        }
        cand = &cand[..cand.rfind('.')?];
    }
}

fn looks_text(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else { return false };
    let mut buf = [0u8; 8192];
    let Ok(n) = f.read(&mut buf) else { return false };
    !buf[..n].contains(&0)
}

/// Whether a file stays in a pruned folder.
pub fn keep_file(path: &Path, meta: &fs::Metadata) -> bool {
    if !meta.is_file() || meta.len() > KEEP_MAX_BYTES {
        return false;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => KEEP_EXT.contains(&ext.to_ascii_lowercase().as_str()),
        None => looks_text(path),
    }
}

/// A folder's contents: the files and symlinks to delete, their bytes, its directories (deepest
/// last) and its newest modification time. Symlinks are not followed.
struct Walk {
    victims: Vec<PathBuf>,
    bytes: u64,
    dirs: Vec<PathBuf>,
    newest: Option<SystemTime>,
}

fn walk(dir: &Path) -> Walk {
    let mut w = Walk { victims: Vec::new(), bytes: 0, dirs: Vec::new(), newest: None };
    let mut seen = HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if let Ok(m) = meta.modified() {
            w.newest = Some(w.newest.map_or(m, |n| n.max(m)));
        }
        if meta.is_dir() {
            if p != dir {
                w.dirs.push(p.clone());
            }
            if let Ok(rd) = fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
            continue;
        }
        if keep_file(&p, &meta) {
            continue;
        }
        if meta.nlink() <= 1 || seen.insert((meta.dev(), meta.ino())) {
            w.bytes += meta.blocks() * 512;
        }
        w.victims.push(p);
    }
    w
}

/// Prune the run folders of final units older than `[worktree_gc] runs_keep_days` (D-164).
/// `cwds` are the working directories of running processes ([`crate::worktree_gc::process_cwds`]).
pub fn prune(store: &Store, cfg: &ConfigSet, now: DateTime<Utc>, dry_run: bool, cwds: &[(u32, PathBuf)]) -> Result<RunsReport> {
    let keep_days = cfg.repo.worktree_gc.runs_keep_days;
    let root = runs_root(cfg);
    let mut report = RunsReport { root: root.clone(), keep_days, dry_run, items: Vec::new(), freed: 0, notes: Vec::new() };
    if keep_days <= 0.0 {
        report.notes.push("pruning off (runs_keep_days = 0)".into());
        return Ok(report);
    }
    if !root.is_dir() {
        report.notes.push(format!("no runs directory {}", root.display()));
        return Ok(report);
    }
    let units = store.list_units()?;
    let by_slug: HashMap<String, &Unit> = units.iter().map(|u| (slug(&u.id), u)).collect();
    let mut live: BTreeSet<String> = store.running_sessions()?.into_iter().map(|s| s.unit).collect();
    live.extend(store.live_in_flight(&kads_store::pid_exists)?.into_iter().map(|e| e.record.unit));
    let cutoff: SystemTime = (now - chrono::Duration::seconds((keep_days * 86_400.0) as i64)).into();

    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(unit) = unit_for(&name, &by_slug) else { continue };
        if !unit.status.is_final() || class_of(unit) == Class::Live || live.contains(&unit.id) {
            continue;
        }
        let canon = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if cwds.iter().any(|(_, c)| c.starts_with(&canon) || c.starts_with(&dir)) {
            continue;
        }
        let w = walk(&dir);
        if w.newest.is_some_and(|t| t > cutoff) || w.victims.is_empty() {
            continue;
        }
        let mut item = RunsItem {
            dir: dir.clone(),
            unit: unit.id.clone(),
            status: unit.status.as_str().to_string(),
            files: w.victims.len(),
            bytes: w.bytes,
            outcome: if dry_run { "would prune".into() } else { String::new() },
        };
        if !dry_run {
            let mut errors = Vec::new();
            for v in &w.victims {
                if let Err(e) = fs::remove_file(v) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        errors.push(format!("{}: {e}", v.display()));
                    }
                }
            }
            // Deepest first: a directory left empty goes; one that still holds a kept file stays.
            let mut sub = w.dirs.clone();
            sub.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
            for d in sub {
                let _ = fs::remove_dir(d);
            }
            item.outcome = if errors.is_empty() {
                "pruned".into()
            } else {
                format!("failed: {} of {} file(s) not deleted, first {}", errors.len(), w.victims.len(), errors[0])
            };
        }
        if !item.outcome.starts_with("failed") {
            report.freed += item.bytes;
        }
        report.items.push(item);
    }
    report.items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.dir.cmp(&b.dir)));
    if !dry_run && !report.items.is_empty() {
        store.append_event(&EventRecord::new(EventKind::Housekeeping, ACTOR, report.summary()).at(now).data(json!({
            "runs_root": report.root,
            "keep_days": keep_days,
            "folders": report.items.len(),
            "bytes_freed": report.freed,
            "failed": report.items.iter().filter(|i| i.outcome.starts_with("failed")).map(|i| i.dir.display().to_string()).collect::<Vec<_>>(),
        })))?;
    }
    Ok(report)
}
