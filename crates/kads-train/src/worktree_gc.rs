//! The worktree garbage collector (D-104).
//!
//! Every unit gets a git worktree `<[repo] worktree_root>/kads-<unit>` with a build tree in it
//! (several GB). The train removes the worktrees of the units it merged (D-85), but only when a
//! train promotes; when trains fail for days the worktrees pile up and the `disk_floor` gate stops
//! every start. This collector frees them on a schedule (task `worktree-gc`) and from the command
//! line (`kads worktree gc [--dry-run]`), in two levels:
//!
//! 1. **Strip the build directory** (`<wt>/<build_dir>`; the prepare command rebuilds it): units at
//!    rest (accepted, held, parked, deferred, exhausted) and units idle past `idle_hours`.
//! 2. **Remove the whole worktree** (`git worktree remove`, then `git worktree prune`; the branch and
//!    its commits stay): units that are final, accepted units whose head is in the fix base, and
//!    `kads-*` directories no unit names once older than `idle_hours`.
//!
//! Safety rules, each checked here, not by the caller:
//! - Only direct children of the worktree root named `kads-*` are looked at; the repository, the
//!   train worktree and anything under `[repair] trees_dir` are excluded even if they match.
//! - A directory with a live unit (a running session row, an in-flight dispatch, a running status
//!   or step state) or with any process whose working directory is inside it is never touched.
//! - A whole worktree is removed only when it is a git worktree, has no uncommitted change outside
//!   the build directory (tracked, untracked or in a submodule), and its head is on a branch.
//!   Otherwise only its build directory is stripped and the reason is noted.
//! - Submodule alternates (`git submodule update --reference`): an `objects/info/alternates` file
//!   anywhere in the common git directory that points into the victim's module store is repointed
//!   at `<common>/modules/<path>/objects` and verified first; one that cannot be repointed (or does
//!   not verify) keeps the worktree.
//!
//! Every action is an audit event (`housekeeping`, actor `worktree-gc`) with the bytes freed. A dry
//! run plans the same and writes nothing. Each run also prunes the run folders of final units
//! ([`crate::runs_gc`], D-164).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::repo::WorktreeGcCfg;
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_store::Store;
use serde::Serialize;
use serde_json::json;

use crate::train::git_rc;

/// Actor name on the audit events.
pub const ACTOR: &str = "worktree-gc";

/// What the collector does with one directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Keep,
    StripBuild,
    Remove,
}

impl Action {
    pub fn as_str(&self) -> &'static str {
        match self {
            Action::Keep => "keep",
            Action::StripBuild => "strip-build",
            Action::Remove => "remove",
        }
    }
}

/// The class of a unit for the collector, from most to least protected. A directory several units
/// name takes the most protected class among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    /// A session is running or being prepared, or the unit is mid-review: never touched.
    Live,
    /// Waiting for review or being merged: its tree and build are needed as they are.
    Keep,
    /// Waiting to be worked on again: the build goes once the unit is idle past `idle_hours`.
    Idle,
    /// At rest (accepted, held for a person, parked, deferred, exhausted): the build goes.
    Rest,
    /// Final, or its work is in the fix base: the whole worktree goes.
    Done,
}

/// The collector class of a unit status (the state -> action table of D-104). A pipeline state of
/// `running` makes any unit live.
pub fn class_of(unit: &Unit) -> Class {
    if unit.status.is_running() || unit.state == Some(StepState::Running) {
        return Class::Live;
    }
    if unit.merged_into.is_some() {
        return Class::Done;
    }
    match unit.status {
        UnitStatus::Fixing | UnitStatus::Reviewing | UnitStatus::Negctl => Class::Live,
        UnitStatus::InQa | UnitStatus::FeatureVerify | UnitStatus::Integrating => Class::Keep,
        UnitStatus::Waiting
        | UnitStatus::Queued
        | UnitStatus::Retry
        | UnitStatus::Precheck
        | UnitStatus::Rework
        | UnitStatus::Escalated
        | UnitStatus::PortPending
        | UnitStatus::IntegrationRequest
        | UnitStatus::BlockedBuild
        | UnitStatus::BlockedDiagnostic
        | UnitStatus::BuildFailed => Class::Idle,
        UnitStatus::Accepted
        | UnitStatus::Held
        | UnitStatus::HumanQueue
        | UnitStatus::Parked
        | UnitStatus::Deferred
        | UnitStatus::FrontierExhausted
        | UnitStatus::Exhausted => Class::Rest,
        UnitStatus::Integrated | UnitStatus::Dropped | UnitStatus::DriverError | UnitStatus::NoResult => Class::Done,
    }
}

/// How one run is made.
#[derive(Debug, Clone, Copy)]
pub struct Opts {
    pub now: DateTime<Utc>,
    /// Plan and report only; nothing is removed and no event is written.
    pub dry_run: bool,
    /// Disk pressure: the idle age for build stripping is 0. Whole-worktree rules do not change.
    pub pressure: bool,
}

/// One `kads-*` directory and what the collector did (or would do) with it.
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub dir: PathBuf,
    pub units: Vec<String>,
    /// `live`, `keep`, `idle`, `rest`, `done` or `orphan`.
    pub class: String,
    pub action: Action,
    pub reason: String,
    /// Bytes the action frees (measured before acting; a dry run measures too).
    pub bytes: u64,
    /// After execution: what happened (`stripped`, `removed`, `kept: ...`, `failed: ...`).
    pub outcome: String,
    /// Alternates files repointed (or, in a dry run, to be repointed) before a removal.
    pub repointed: Vec<String>,
}

/// The result of one run.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub root: PathBuf,
    pub dry_run: bool,
    pub pressure: bool,
    pub items: Vec<Item>,
    /// Bytes freed (dry run: bytes that would be freed).
    pub freed: u64,
    /// Notes that are not about one directory (an unreadable root, a skipped run).
    pub notes: Vec<String>,
    /// Run-folder retention (D-164), set by [`run`]; `freed` includes its bytes.
    pub runs: Option<crate::runs_gc::RunsReport>,
    /// Repair-tree retention (D-180), set by [`run`]; `freed` includes its bytes.
    pub repair_trees: Option<crate::repair_trees_gc::TreesReport>,
}

impl Report {
    /// One line for the job event and the CLI footer.
    pub fn summary(&self) -> String {
        let count = |a: Action| self.items.iter().filter(|i| i.action == a && !i.outcome.starts_with("kept") && !i.outcome.starts_with("failed")).count();
        let verb = if self.dry_run { "would free" } else { "freed" };
        let mut line = format!(
            "{verb} {}: {} build dir(s) stripped, {} worktree(s) removed, {} kept of {} kads-* dir(s){}",
            gb(self.freed),
            count(Action::StripBuild),
            count(Action::Remove),
            self.items.iter().filter(|i| i.action == Action::Keep).count(),
            self.items.len(),
            if self.pressure { " (disk pressure)" } else { "" }
        );
        let failed = self.items.iter().filter(|i| i.outcome.starts_with("failed")).count();
        if failed > 0 {
            line.push_str(&format!("; {failed} failed"));
        }
        for n in &self.notes {
            line.push_str(&format!("; {n}"));
        }
        if let Some(r) = &self.runs {
            line.push_str(&format!("; {}", r.summary()));
        }
        if let Some(t) = self.repair_trees.as_ref().filter(|t| t.keep_hours > 0.0) {
            line.push_str(&format!("; {}", t.summary()));
        }
        line
    }
}

/// Bytes as GB with one decimal.
pub fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// The paths the collector must never touch, besides everything not named `kads-*`.
struct Fence {
    exact: Vec<PathBuf>,
    under: Vec<PathBuf>,
}

impl Fence {
    fn of(cfg: &ConfigSet, repo: &Path) -> Fence {
        let mut exact = vec![canon(repo)];
        if !cfg.repo.train.worktree.trim().is_empty() {
            exact.push(canon(Path::new(cfg.repo.train.worktree.trim())));
        }
        let mut under = Vec::new();
        if !cfg.repo.repair.trees_dir.trim().is_empty() {
            under.push(canon(Path::new(cfg.repo.repair.trees_dir.trim())));
        }
        Fence { exact, under }
    }

    fn blocks(&self, dir: &Path) -> Option<String> {
        let c = canon(dir);
        if self.exact.contains(&c) {
            return Some("the repository or the train worktree".into());
        }
        if self.under.iter().any(|p| c.starts_with(p)) {
            return Some("under [repair] trees_dir".into());
        }
        None
    }
}

pub(crate) fn canon(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The candidate directories: direct children of `root` whose name starts with `kads-`, that are
/// real directories (not symlinks). Sorted.
pub fn candidates(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("reading {}", root.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(kads_job::run::WORKTREE_PREFIX) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// The working directories of every process but this one (one /proc pass). Unreadable entries
/// (other users' processes) are skipped: KADS sessions run as this user.
pub fn process_cwds() -> Vec<(u32, PathBuf)> {
    let me = std::process::id();
    let Ok(dir) = fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        if let Ok(cwd) = fs::read_link(entry.path().join("cwd")) {
            out.push((pid, cwd));
        }
    }
    out
}

pub(crate) fn process_in(cwds: &[(u32, PathBuf)], dir: &Path) -> Option<u32> {
    let c = canon(dir);
    cwds.iter().find(|(_, cwd)| cwd.starts_with(&c) || cwd.starts_with(dir)).map(|(pid, _)| *pid)
}

/// Disk usage of a tree in bytes (allocated blocks), not following symlinks; a hard-linked file is
/// counted once.
pub fn disk_usage(path: &Path) -> u64 {
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if meta.nlink() > 1 && !meta.is_dir() && !seen.insert((meta.dev(), meta.ino())) {
            continue;
        }
        total += meta.blocks() * 512;
        if meta.is_dir() {
            if let Ok(rd) = fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
    }
    total
}

/// The newest modification time among `paths`.
fn newest_mtime(paths: &[PathBuf]) -> Option<DateTime<Utc>> {
    paths
        .iter()
        .filter_map(|p| fs::symlink_metadata(p).ok()?.modified().ok())
        .max()
        .map(|t: SystemTime| DateTime::<Utc>::from(t))
}

/// The admin directory of a linked worktree (`gitdir:` in its `.git` file). None for anything else.
pub fn admin_dir(wt: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(wt.join(".git")).ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let p = PathBuf::from(line);
    let p = if p.is_absolute() { p } else { wt.join(p) };
    p.is_dir().then(|| canon(&p))
}

/// The common git directory of a linked worktree's admin dir (its `commondir` file).
pub(crate) fn common_of(admin: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(admin.join("commondir")).ok()?;
    let p = PathBuf::from(text.trim());
    let p = if p.is_absolute() { p } else { admin.join(p) };
    Some(canon(&p))
}

/// An alternates line that points into a worktree about to be removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AltRef {
    /// The `objects/info/alternates` file.
    pub file: PathBuf,
    /// The line as written.
    pub line: String,
    /// The object directory it names.
    pub target: PathBuf,
    /// `<common>/modules/<path>/objects` when the line names the victim's module store and that
    /// directory exists; None when it cannot be repointed.
    pub repoint: Option<PathBuf>,
}

/// Lexical normalisation (`.` and `..` resolved without touching the disk).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Every `objects/info/alternates` file under the common git directory: its own, and each module
/// store's under `<common>/modules` and `<common>/worktrees/*/modules` (any depth). Object
/// directories are not walked into. The victim's own admin dir is skipped (it goes with it).
pub fn alternates_files(common: &Path, skip: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let own = common.join("objects/info/alternates");
    if own.is_file() {
        out.push(own);
    }
    let mut roots = vec![common.join("modules")];
    if let Ok(rd) = fs::read_dir(common.join("worktrees")) {
        for e in rd.flatten() {
            if skip.is_some_and(|s| canon(&e.path()) == s) {
                continue;
            }
            roots.push(e.path().join("modules"));
        }
    }
    let mut stack: Vec<PathBuf> = roots.into_iter().filter(|r| r.is_dir()).collect();
    while let Some(dir) = stack.pop() {
        let alt = dir.join("objects/info/alternates");
        if alt.is_file() {
            out.push(alt);
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            if matches!(name.to_str(), Some("objects" | "refs" | "logs" | "hooks" | "info" | "lfs")) {
                continue;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            }
        }
    }
    out.sort();
    out
}

/// The alternates lines anywhere in `common` that point into the worktree `wt` (admin dir `admin`):
/// into its module store (`<admin>/modules/...`, repointable to `<common>/modules/...`), elsewhere in
/// its admin dir, or into the worktree directory itself (not repointable).
pub fn alternates_into(common: &Path, admin: &Path, wt: &Path) -> Vec<AltRef> {
    let admin = canon(admin);
    let wt_c = canon(wt);
    let store = admin.join("modules");
    let mut out = Vec::new();
    for file in alternates_files(common, Some(&admin)) {
        let Ok(text) = fs::read_to_string(&file) else { continue };
        let objects = file.parent().and_then(Path::parent).unwrap_or(Path::new("/")).to_path_buf();
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let raw = PathBuf::from(t);
            let target = normalize(&if raw.is_absolute() { raw } else { objects.join(raw) });
            let real = canon(&target);
            let hit = |p: &Path| real.starts_with(p) || target.starts_with(p);
            if !(hit(&admin) || hit(&wt_c) || target.starts_with(wt)) {
                continue;
            }
            let repoint = [&real, &target]
                .iter()
                .find_map(|p| p.strip_prefix(&store).ok())
                .map(|rest| common.join("modules").join(rest))
                .filter(|p| p.is_dir());
            out.push(AltRef { file: file.clone(), line: line.to_string(), target, repoint });
        }
    }
    out
}

/// Repoint the alternates lines in `refs` (each must have `repoint`) and verify each borrowing
/// store still reads its HEAD tree. On any failure every file is restored and the error returned.
/// A backup `alternates.kads-gc.bak` is left next to each file changed.
pub fn repoint_alternates(refs: &[AltRef]) -> Result<Vec<String>> {
    let mut by_file: BTreeMap<PathBuf, Vec<&AltRef>> = BTreeMap::new();
    for r in refs {
        by_file.entry(r.file.clone()).or_default().push(r);
    }
    let mut originals: Vec<(PathBuf, String)> = Vec::new();
    let restore = |originals: &[(PathBuf, String)]| {
        for (f, text) in originals {
            let _ = fs::write(f, text);
        }
    };
    let mut done = Vec::new();
    for (file, lines) in &by_file {
        let text = fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
        let mut new = String::new();
        for line in text.lines() {
            match lines.iter().find(|r| r.line == line) {
                Some(r) => {
                    let Some(to) = &r.repoint else {
                        restore(&originals);
                        anyhow::bail!("{} names {} and cannot be repointed", file.display(), r.target.display());
                    };
                    new.push_str(&to.display().to_string());
                }
                None => new.push_str(line),
            }
            new.push('\n');
        }
        let bak = file.with_file_name("alternates.kads-gc.bak");
        if let Err(e) = fs::write(&bak, &text) {
            restore(&originals);
            return Err(e).with_context(|| format!("writing {}", bak.display()));
        }
        originals.push((file.clone(), text));
        if let Err(e) = fs::write(file, &new) {
            restore(&originals);
            return Err(e).with_context(|| format!("writing {}", file.display()));
        }
        // The borrowing store: the git dir that owns `objects/info/alternates`.
        let git_dir = file.ancestors().nth(3).unwrap_or(Path::new("/")).to_path_buf();
        let verify = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&git_dir)
            .args(["ls-tree", "-r", "--full-tree", "HEAD"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .status();
        if !verify.is_ok_and(|s| s.success()) {
            restore(&originals);
            anyhow::bail!("{} no longer reads its HEAD tree after repointing {}; restored", git_dir.display(), file.display());
        }
        done.push(file.display().to_string());
    }
    Ok(done)
}

/// Uncommitted changes outside `build_dir` (tracked, untracked and inside submodules), as the
/// porcelain lines. Err when git cannot read the tree.
pub fn dirty_outside(wt: &Path, build_dir: &str) -> Result<Vec<String>> {
    // GIT_OPTIONAL_LOCKS=0: status must not refresh the index (a dry run writes nothing, and the
    // index's mtime is one of the activity stamps the orphan rule reads).
    let out = std::process::Command::new("git")
        .args(["status", "--porcelain=v1", "--untracked-files=normal", "--ignore-submodules=none"])
        .current_dir(wt)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .envs(kads_adapters::gitsafe::ceiling_env(wt))
        .stdin(std::process::Stdio::null())
        .output()
        .context("running git status")?;
    if !out.status.success() {
        anyhow::bail!("git status failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let b = build_dir.trim_end_matches('/');
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.len() > 3)
        .filter(|l| {
            let path = l[3..].trim_matches('"');
            let path = path.rsplit(" -> ").next().unwrap_or(path);
            !(path == b || path.starts_with(&format!("{b}/")))
        })
        .map(str::to_string)
        .collect())
}

/// Why the whole worktree `wt` must not be removed, or None. Checks: it is a linked git worktree,
/// no uncommitted change outside the build directory, its head is on a branch, and every alternates
/// line into it can be repointed.
pub fn removal_block(wt: &Path, build_dir: &str) -> Option<String> {
    let Some(admin) = admin_dir(wt) else {
        return Some("not a linked git worktree (no gitdir in .git)".into());
    };
    match dirty_outside(wt, build_dir) {
        Ok(lines) if !lines.is_empty() => {
            let shown: Vec<_> = lines.iter().take(3).map(|l| l.trim()).collect();
            return Some(format!("uncommitted changes ({} path(s): {})", lines.len(), shown.join(", ")));
        }
        Ok(_) => {}
        Err(e) => return Some(format!("cannot read its status: {e:#}")),
    }
    // A detached head whose commits are on no branch would be lost with the worktree's reflog.
    match git_rc(wt, &["symbolic-ref", "-q", "HEAD"]) {
        Ok(o) if o.rc == 0 => {}
        _ => match git_rc(wt, &["for-each-ref", "--count=1", "--contains", "HEAD", "refs/heads", "refs/remotes"]) {
            Ok(o) if o.rc == 0 && !o.stdout.trim().is_empty() => {}
            _ => return Some("detached HEAD with commits on no branch".into()),
        },
    }
    let Some(common) = common_of(&admin) else {
        return Some("its admin dir has no commondir".into());
    };
    let refs = alternates_into(&common, &admin, wt);
    if let Some(r) = refs.iter().find(|r| r.repoint.is_none()) {
        return Some(format!("alternates {} names {} and cannot be repointed", r.file.display(), r.target.display()));
    }
    None
}

/// Remove the whole worktree `wt` with every guard: the removal checks ([`removal_block`]), no
/// process inside it, alternates repointed and verified, then `git worktree remove --force` (only
/// after the tree and every submodule were found clean; `--force` because a build tree and
/// submodules always make git refuse otherwise) and `git worktree prune`. `git_from` is any checkout
/// of the repository. Ok(repointed files) on removal, Err(reason) when kept.
pub fn remove_worktree(git_from: &Path, wt: &Path, build_dir: &str) -> std::result::Result<Vec<String>, String> {
    if let Some(why) = removal_block(wt, build_dir) {
        return Err(why);
    }
    if let Some(pid) = process_in(&process_cwds(), wt) {
        return Err(format!("process {pid} runs in it"));
    }
    let admin = admin_dir(wt).ok_or("not a linked git worktree")?;
    let common = common_of(&admin).ok_or("no commondir")?;
    let refs = alternates_into(&common, &admin, wt);
    let repointed = if refs.is_empty() { Vec::new() } else { repoint_alternates(&refs).map_err(|e| format!("{e:#}"))? };
    let text = wt.to_string_lossy().into_owned();
    match git_rc(git_from, &["worktree", "remove", "--force", text.as_str()]) {
        Ok(o) if o.rc == 0 => {}
        Ok(o) => return Err(format!("git worktree remove refused: {}", o.stderr.trim())),
        Err(e) => return Err(format!("git worktree remove: {e:#}")),
    }
    let _ = git_rc(git_from, &["worktree", "prune"]);
    Ok(repointed)
}

/// Whether git tracks any file under `<wt>/<build_dir>` (then it is not a build tree to strip).
fn build_tracked(wt: &Path, build_dir: &str) -> bool {
    git_rc(wt, &["ls-files", "--", build_dir]).is_ok_and(|o| o.rc == 0 && !o.stdout.trim().is_empty())
}

/// Remove `<wt>/<build_dir>` when it is a real directory with no tracked file in it.
fn strip_build(wt: &Path, build_dir: &str) -> std::result::Result<(), String> {
    let b = wt.join(build_dir);
    match fs::symlink_metadata(&b) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a directory (a link is never followed)", b.display())),
        Err(_) => return Err("no build directory".into()),
    }
    if build_tracked(wt, build_dir) {
        return Err(format!("{build_dir}/ holds tracked files"));
    }
    fs::remove_dir_all(&b).map_err(|e| format!("removing {}: {e}", b.display()))
}

/// Units naming each candidate directory: by `data.worktree`, and by the default name
/// `kads-<slug(id)>` under `root`.
fn units_by_dir(units: &[Unit], root: &Path) -> BTreeMap<PathBuf, Vec<Unit>> {
    let root_c = canon(root);
    let mut out: BTreeMap<PathBuf, Vec<Unit>> = BTreeMap::new();
    for u in units {
        let mut dirs = BTreeSet::new();
        if let Some(p) = u.data.get("worktree").and_then(serde_json::Value::as_str) {
            dirs.insert(canon(Path::new(p)));
        }
        dirs.insert(root_c.join(kads_job::run::worktree_dir_name(&u.id)));
        for d in dirs {
            out.entry(d).or_default().push(u.clone());
        }
    }
    out
}

/// The last sign of activity on a unit: its status change or its newest session start or end.
fn last_activity(store: &Store, unit: &Unit) -> DateTime<Utc> {
    let mut t = unit.status_since;
    if let Ok(sessions) = store.sessions_for_unit(&unit.id) {
        for s in sessions {
            t = t.max(s.started);
            if let Some(f) = s.finished {
                t = t.max(f);
            }
        }
    }
    t
}

fn hours(d: chrono::Duration) -> f64 {
    d.num_seconds() as f64 / 3600.0
}

/// Plan a run: one item per `kads-*` directory with the action and its reason. Reads only (git
/// status, sizes); nothing is changed.
pub fn plan(store: &Store, cfg: &ConfigSet, o: Opts) -> Result<Report> {
    let gc = &cfg.repo.worktree_gc;
    let repo = kads_job::brief::repo_path(cfg);
    let root = kads_job::run::worktree_root(cfg, &repo);
    let mut report = Report { root: root.clone(), dry_run: o.dry_run, pressure: o.pressure, items: Vec::new(), freed: 0, notes: Vec::new(), runs: None, repair_trees: None };
    if !root.is_dir() {
        report.notes.push(format!("worktree root {} is not a directory", root.display()));
        return Ok(report);
    }
    let fence = Fence::of(cfg, &repo);
    let units = store.list_units()?;
    let by_dir = units_by_dir(&units, &root);
    let mut live: BTreeSet<String> = store.running_sessions()?.into_iter().map(|s| s.unit).collect();
    live.extend(store.live_in_flight(&kads_store::pid_exists)?.into_iter().map(|e| e.record.unit));
    let cwds = process_cwds();
    let base = crate::train::current_fix_base(store, &cfg.repo).unwrap_or_default();

    for dir in candidates(&root)? {
        let mut item = Item {
            dir: dir.clone(),
            units: Vec::new(),
            class: String::new(),
            action: Action::Keep,
            reason: String::new(),
            bytes: 0,
            outcome: String::new(),
            repointed: Vec::new(),
        };
        if let Some(why) = fence.blocks(&dir) {
            item.class = "fenced".into();
            item.reason = format!("never touched: {why}");
            report.items.push(item);
            continue;
        }
        let owners = by_dir.get(&canon(&dir)).cloned().unwrap_or_default();
        item.units = owners.iter().map(|u| u.id.clone()).collect();
        decide(store, gc, o, &dir, &owners, &live, &cwds, &base, &repo, &mut item);
        if item.action != Action::Keep {
            if item.action == Action::Remove {
                if let Some(why) = removal_block(&dir, &gc.build_dir) {
                    item.reason = format!("{}; whole removal blocked: {why}", item.reason);
                    item.action = if gc.strip_build { Action::StripBuild } else { Action::Keep };
                } else if let (Some(admin), true) = (admin_dir(&dir), o.dry_run) {
                    if let Some(common) = common_of(&admin) {
                        item.repointed = alternates_into(&common, &admin, &dir).iter().map(|r| r.file.display().to_string()).collect();
                    }
                }
            }
            if item.action == Action::StripBuild && !dir.join(&gc.build_dir).is_dir() {
                item.action = Action::Keep;
                item.reason = format!("{}; no {} directory to strip", item.reason, gc.build_dir);
            } else if item.action == Action::StripBuild && build_tracked(&dir, &gc.build_dir) {
                item.action = Action::Keep;
                item.reason = format!("{}; {}/ holds tracked files, never stripped", item.reason, gc.build_dir);
            }
            item.bytes = match item.action {
                Action::Remove => disk_usage(&dir) + admin_dir(&dir).map_or(0, |a| disk_usage(&a)),
                Action::StripBuild => disk_usage(&dir.join(&gc.build_dir)),
                Action::Keep => 0,
            };
        }
        report.items.push(item);
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn decide(
    store: &Store,
    gc: &WorktreeGcCfg,
    o: Opts,
    dir: &Path,
    owners: &[Unit],
    live: &BTreeSet<String>,
    cwds: &[(u32, PathBuf)],
    base: &str,
    repo: &Path,
    item: &mut Item,
) {
    let idle_h = if o.pressure { 0.0 } else { gc.idle_hours };
    if let Some(pid) = process_in(cwds, dir) {
        item.class = "live".into();
        item.reason = format!("process {pid} runs in it");
        return;
    }
    if owners.is_empty() {
        item.class = "orphan".into();
        let mut stamps = vec![dir.to_path_buf(), dir.join(".git")];
        if let Some(a) = admin_dir(dir) {
            stamps.extend([a.join("HEAD"), a.join("index"), a.join("logs/HEAD")]);
        }
        let age = newest_mtime(&stamps).map_or(f64::INFINITY, |t| hours(o.now - t));
        if gc.remove_orphans && age >= gc.idle_hours {
            item.action = Action::Remove;
            item.reason = format!("no unit names it; untouched for {age:.0} h (idle_hours {})", gc.idle_hours);
        } else if gc.strip_build && age >= idle_h {
            item.action = Action::StripBuild;
            item.reason = if o.pressure {
                format!("no unit names it; {age:.1} h old (build stripped under disk pressure)")
            } else {
                format!("no unit names it; {age:.0} h old (remove_orphans is off)")
            };
        } else {
            item.reason = format!("no unit names it; {age:.1} h old, under idle_hours {}", gc.idle_hours);
        }
        return;
    }
    if let Some(u) = owners.iter().find(|u| live.contains(&u.id)) {
        item.class = "live".into();
        item.reason = format!("unit {} has a session running or being prepared", u.id);
        return;
    }
    let mut class = owners.iter().map(class_of).min().unwrap_or(Class::Keep);
    // An accepted unit whose head is already in the fix base is done.
    if class == Class::Rest && !base.is_empty() && owners.iter().all(|u| u.status == UnitStatus::Accepted) {
        let head = git_rc(dir, &["rev-parse", "HEAD"]).ok().filter(|o| o.rc == 0).map(|o| o.stdout.trim().to_string());
        if let Some(head) = head {
            if git_rc(repo, &["merge-base", "--is-ancestor", head.as_str(), base]).is_ok_and(|o| o.rc == 0) {
                class = Class::Done;
                item.reason = format!("accepted and its head is in the fix base {base}");
            }
        }
    }
    let states: Vec<String> = owners.iter().map(|u| format!("{} {}", u.id, u.status)).collect();
    let states = states.join(", ");
    item.class = format!("{class:?}").to_lowercase();
    match class {
        Class::Live => item.reason = format!("running: {states}"),
        Class::Keep => item.reason = format!("needed as is: {states}"),
        Class::Idle => {
            let since = owners.iter().map(|u| last_activity(store, u)).max().unwrap_or(o.now);
            let age = hours(o.now - since);
            if gc.strip_build && age >= idle_h {
                item.action = Action::StripBuild;
                item.reason = if o.pressure && age < gc.idle_hours {
                    format!("waiting ({states}), idle {age:.1} h; disk pressure drops the idle age")
                } else {
                    format!("waiting ({states}), idle {age:.0} h (idle_hours {})", gc.idle_hours)
                };
            } else {
                item.reason = format!("waiting ({states}), idle {age:.1} h, under idle_hours {}", gc.idle_hours);
            }
        }
        Class::Rest => {
            if gc.strip_build {
                item.action = Action::StripBuild;
            }
            item.reason = format!("at rest: {states}");
        }
        Class::Done => {
            if item.reason.is_empty() {
                item.reason = format!("final: {states}");
            }
            item.action = if gc.remove_terminal {
                Action::Remove
            } else if gc.strip_build {
                Action::StripBuild
            } else {
                Action::Keep
            };
        }
    }
    if item.action == Action::Keep && !gc.strip_build && matches!(class, Class::Idle | Class::Rest) {
        item.reason.push_str("; strip_build is off");
    }
}

/// Plan and, unless a dry run, act: strip or remove each planned directory, re-checking for a live
/// process (and a live session) right before, and write one audit event per action.
pub fn run(store: &Store, cfg: &ConfigSet, o: Opts) -> Result<Report> {
    let mut report = plan(store, cfg, o)?;
    // D-164: run folders of final units, after the worktrees (a plan error above stops both).
    let runs = crate::runs_gc::prune(store, cfg, o.now, o.dry_run, &process_cwds())?;
    let runs_freed = runs.freed;
    report.runs = Some(runs);
    // D-180: repair checkouts under [repair] trees_dir.
    let trees = crate::repair_trees_gc::prune(store, cfg, o.now, o.dry_run, &process_cwds())?;
    let trees_freed = trees.freed;
    report.repair_trees = Some(trees);
    if o.dry_run {
        report.freed = report.items.iter().map(|i| i.bytes).sum::<u64>() + runs_freed + trees_freed;
        return Ok(report);
    }
    report.freed += runs_freed + trees_freed;
    let gc = &cfg.repo.worktree_gc;
    let repo = kads_job::brief::repo_path(cfg);
    for item in report.items.iter_mut().filter(|i| i.action != Action::Keep) {
        // Sessions may have started while the plan was measured.
        let mut live: BTreeSet<String> = store.running_sessions()?.into_iter().map(|s| s.unit).collect();
        live.extend(store.live_in_flight(&kads_store::pid_exists)?.into_iter().map(|e| e.record.unit));
        let busy_unit = item.units.iter().find(|u| {
            live.contains(*u) || store.get_unit(u).ok().flatten().is_some_and(|x| class_of(&x) == Class::Live)
        });
        if let Some(u) = busy_unit {
            item.outcome = format!("kept: unit {u} went live");
            continue;
        }
        if let Some(pid) = process_in(&process_cwds(), &item.dir) {
            item.outcome = format!("kept: process {pid} runs in it");
            continue;
        }
        let result = match item.action {
            Action::StripBuild => strip_build(&item.dir, &gc.build_dir).map(|()| "stripped".to_string()),
            Action::Remove => remove_worktree(&repo, &item.dir, &gc.build_dir).map(|rep| {
                item.repointed = rep;
                "removed".to_string()
            }),
            Action::Keep => continue,
        };
        let freed = match &result {
            Ok(_) => item.bytes,
            Err(_) => 0,
        };
        item.outcome = match &result {
            Ok(s) => s.clone(),
            Err(e) => format!("failed: {e}"),
        };
        report.freed += freed;
        let summary = match &result {
            Ok(_) if item.action == Action::Remove => format!("removed worktree {} ({}): {}", item.dir.display(), gb(freed), item.reason),
            Ok(_) => format!("stripped {}/{} ({}): {}", item.dir.display(), gc.build_dir, gb(freed), item.reason),
            Err(e) => format!("could not {} {}: {e}", item.action.as_str(), item.dir.display()),
        };
        let mut ev = EventRecord::new(EventKind::Housekeeping, ACTOR, summary).at(o.now).data(json!({
            "dir": item.dir,
            "units": item.units,
            "class": item.class,
            "action": item.action.as_str(),
            "outcome": item.outcome,
            "reason": item.reason,
            "bytes_freed": freed,
            "repointed_alternates": item.repointed,
            "pressure": o.pressure,
        }));
        if let Some(u) = item.units.first() {
            ev = ev.unit(u.clone());
        }
        store.append_event(&ev)?;
    }
    Ok(report)
}

/// Whether free disk (`free_gb`) is below the floor plus the collector's margin.
pub fn under_pressure(cfg: &ConfigSet, free_gb: Option<f64>) -> bool {
    free_gb.is_some_and(|f| f < cfg.repo.resources.disk_floor_gb + cfg.repo.worktree_gc.pressure_margin_gb)
}

/// D-163: the disk path (the repository when unset) is on btrfs and its metadata headroom or
/// unallocated space is under its `[resources]` floor. Counts as disk pressure for the collector.
pub fn btrfs_pressure(cfg: &ConfigSet) -> bool {
    let res = &cfg.repo.resources;
    let root = if res.disk_path.trim().is_empty() { kads_job::brief::repo_path(cfg) } else { PathBuf::from(res.disk_path.trim()) };
    kads_quota::resources::btrfs_space(&root).is_some_and(|s| !kads_quota::resources::btrfs::floors_broken(&s, res).is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_table_covers_every_status() {
        let now = Utc::now();
        for s in UnitStatus::ALL {
            let mut u = Unit::new("U", kads_core::model::UnitKind::Bug, "t", now);
            u.status = *s;
            let c = class_of(&u);
            match s {
                UnitStatus::Fixing | UnitStatus::Reviewing | UnitStatus::Negctl => assert_eq!(c, Class::Live, "{s}"),
                UnitStatus::InQa | UnitStatus::FeatureVerify | UnitStatus::Integrating => assert_eq!(c, Class::Keep, "{s}"),
                UnitStatus::Accepted | UnitStatus::Held | UnitStatus::HumanQueue => assert_eq!(c, Class::Rest, "{s}"),
                UnitStatus::Integrated | UnitStatus::Dropped => assert_eq!(c, Class::Done, "{s}"),
                UnitStatus::Queued | UnitStatus::Rework | UnitStatus::PortPending => assert_eq!(c, Class::Idle, "{s}"),
                _ => {}
            }
        }
        let mut u = Unit::new("U", kads_core::model::UnitKind::Bug, "t", now);
        u.status = UnitStatus::Accepted;
        u.state = Some(StepState::Running);
        assert_eq!(class_of(&u), Class::Live, "a running step state is live whatever the status");
    }

    #[test]
    fn normalize_resolves_dots() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
    }
}
