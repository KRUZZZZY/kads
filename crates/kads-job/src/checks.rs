//! Negative control (F-137, D-06) and submit checks (F-131, F-134, F-135).
//!
//! Every command runs through [`sh`], which gives it its own process group so a timeout
//! kills the whole group. Timeouts are never treated as red (area 08 P11).

use crate::glob::any_match;
use crate::scope_guard::{self, ScopeInput};
use anyhow::{bail, Context, Result};
use kads_core::config::repo::{NegctlCfg, RuleMode, SubmitRule};
use kads_core::model::UnitKind;
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Exit code reported for a command killed by its timeout.
pub const TIMEOUT_RC: i32 = 124;

/// Result of one shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cmd {
    pub rc: i32,
    pub timed_out: bool,
}

/// Runs `sh -c cmd` in `cwd` in its own process group, appending stdout and stderr to
/// `log`. On timeout the whole group is killed and the result is rc 124 with
/// `timed_out` set.
pub fn sh(cmd: &str, cwd: &Path, timeout: Duration, log: &Path) -> Cmd {
    sh_env(cmd, cwd, timeout, log, &std::collections::BTreeMap::new())
}

/// [`sh`] with extra environment variables set for the command (they override inherited ones).
pub fn sh_env(
    cmd: &str,
    cwd: &Path,
    timeout: Duration,
    log: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> Cmd {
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
    let spawned = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .envs(env)
        .envs(kads_adapters::no_push_env())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            append_line(log, &format!("spawn failed: {e}"));
            return Cmd { rc: 127, timed_out: false };
        }
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Cmd { rc: status.code().unwrap_or(-1), timed_out: false };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_group(child.id());
                    let _ = child.wait();
                    append_line(log, &format!("timed out after {}s", timeout.as_secs_f64()));
                    return Cmd { rc: TIMEOUT_RC, timed_out: true };
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                kill_group(child.id());
                let _ = child.wait();
                return Cmd { rc: -1, timed_out: false };
            }
        }
    }
}

fn kill_group(pid: u32) {
    // The child was started with process_group(0), so its pgid equals its pid.
    // SAFETY: plain libc call with a negative pid (process group) and SIGKILL.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

fn append_line(log: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{line}");
    }
}

/// Exit code of a contained command killed for its resident-memory budget (PY merge_train: 125).
pub const RESOURCE_RC: i32 = 125;
/// Log marker written when a contained command is killed for its memory budget.
pub const RESOURCE_MARK: &str = "TRAIN RESOURCE FAILURE";
/// Log marker written when a contained command hits its timeout.
pub const TIMEOUT_MARK: &str = "TRAIN COMMAND TIMEOUT";

/// Outcome of [`sh_contained`]: the shell result, and the memory kill when one fired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contained {
    pub cmd: Cmd,
    /// `pid=<n> rss=<bytes>` of the process that broke the budget. None when no budget fired.
    pub resource_failure: Option<String>,
}

/// Like [`sh`], but the command's whole session is contained (merge train commands only).
///
/// The command starts a new session (`setsid`), so a descendant that moved into its own
/// process group still belongs to it. On timeout every session member is killed (rc 124,
/// `TRAIN COMMAND TIMEOUT` in the log). After the shell exits, anything left in the session
/// is killed too; its rc is the shell's. A process over `rss_limit_mb` MiB of resident
/// memory (0 = no budget) kills the session: rc 125, `TRAIN RESOURCE FAILURE` in the log.
///
/// Linux only: the session is read from `/proc`. Elsewhere this is plain [`sh`] with no budget.
#[cfg(target_os = "linux")]
pub fn sh_contained(cmd: &str, cwd: &Path, timeout: Duration, log: &Path, rss_limit_mb: u64) -> Contained {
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
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .envs(kads_adapters::no_push_env())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    // SAFETY: setsid is async-signal-safe and runs in the forked child before exec; it touches
    // no shared state. The child becomes a session and process-group leader (pgid = pid).
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            append_line(log, &format!("spawn failed: {e}"));
            return Contained { cmd: Cmd { rc: 127, timed_out: false }, resource_failure: None };
        }
    };
    let sid = child.id() as libc::pid_t;
    let limit = rss_limit_mb.saturating_mul(1024 * 1024);
    let deadline = Instant::now() + timeout;
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break Contained {
                    cmd: Cmd { rc: status.code().unwrap_or(-1), timed_out: false },
                    resource_failure: None,
                };
            }
            Ok(None) => {}
            Err(_) => {
                kill_session(sid);
                let _ = child.wait();
                break Contained { cmd: Cmd { rc: -1, timed_out: false }, resource_failure: None };
            }
        }
        if limit > 0 {
            if let Some(m) = session_members(sid).into_iter().find(|m| m.rss > limit) {
                let line = format!("pid={} rss={}", m.pid, m.rss);
                append_line(log, &format!("{RESOURCE_MARK}: {line}"));
                kill_session(sid);
                let _ = child.wait();
                break Contained {
                    cmd: Cmd { rc: RESOURCE_RC, timed_out: false },
                    resource_failure: Some(line),
                };
            }
        }
        if Instant::now() >= deadline {
            append_line(log, &format!("{TIMEOUT_MARK} after {}s", timeout.as_secs_f64()));
            kill_session(sid);
            let _ = child.wait();
            break Contained { cmd: Cmd { rc: TIMEOUT_RC, timed_out: true }, resource_failure: None };
        }
        thread::sleep(Duration::from_millis(50));
    };
    // Leftovers: a background child that outlived the shell (or a killed run) is still in the session.
    kill_session(sid);
    result
}

/// Off Linux there is no session to read, so a contained command is a plain [`sh`] with no budget.
#[cfg(not(target_os = "linux"))]
pub fn sh_contained(cmd: &str, cwd: &Path, timeout: Duration, log: &Path, _rss_limit_mb: u64) -> Contained {
    Contained { cmd: sh(cmd, cwd, timeout, log), resource_failure: None }
}

/// A process of a session: pid, and resident memory in bytes.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
struct Member {
    pid: libc::pid_t,
    rss: u64,
}

/// Live processes (not zombies) whose session is `sid`. Read from `/proc/<pid>/stat`.
#[cfg(target_os = "linux")]
fn session_members(sid: libc::pid_t) -> Vec<Member> {
    // SAFETY: sysconf with a constant name is a plain query.
    let page = match unsafe { libc::sysconf(libc::_SC_PAGESIZE) } {
        p if p > 0 => p as u64,
        _ => 4096,
    };
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else { return out };
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<libc::pid_t>().ok()) else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else { continue };
        // After the last ')' come fields 3.. of stat: state(3), ppid(4), ..., session(6), ..., rss(24).
        let Some((_, rest)) = stat.rsplit_once(')') else { continue };
        let f: Vec<&str> = rest.split_whitespace().collect();
        if f.len() < 22 || f[0] == "Z" || f[3].parse::<libc::pid_t>().ok() != Some(sid) {
            continue;
        }
        let rss_pages: u64 = f[21].parse().unwrap_or(0);
        out.push(Member { pid, rss: rss_pages * page });
    }
    out
}

/// SIGKILLs every live member of session `sid`. Only pids read as members of that session are
/// signalled, never a pid taken from elsewhere.
#[cfg(target_os = "linux")]
fn kill_session(sid: libc::pid_t) {
    for m in session_members(sid) {
        // SAFETY: plain libc call; the pid was just read as a member of session `sid`.
        unsafe {
            libc::kill(m.pid, libc::SIGKILL);
        }
    }
}

/// Runs `git args` in `cwd` and returns stdout. A non-zero exit is an error carrying
/// stderr.
///
/// D-161: a mutating command runs only when `cwd` is a worktree root (`kads_adapters::gitsafe`),
/// and repository discovery is fenced at `cwd`'s parent (`GIT_CEILING_DIRECTORIES`).
pub fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    kads_adapters::gitsafe::guard(cwd, args).map_err(anyhow::Error::msg)?;
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .envs(kads_adapters::no_push_env())
        .envs(kads_adapters::gitsafe::ceiling_env(cwd))
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn non_empty_lines(s: &str) -> Vec<String> {
    s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// Files changed on the branch relative to `base`, repo-root relative.
fn changed_files(wt: &Path, base: &str) -> Result<Vec<String>> {
    let range = format!("{base}..HEAD");
    Ok(non_empty_lines(&git(wt, &["diff", "--name-only", "--no-renames", range.as_str()])?))
}

fn porcelain(wt: &Path) -> Result<String> {
    git(wt, &["status", "--porcelain"])
}

/// Text every "leftover edits could not be set aside" error starts with. The fix step holds the unit
/// on it instead of re-queueing it (a retry meets the same tree and fails the same way).
pub const LEFTOVER_STUCK: &str = "leftover edits could not be set aside";

/// Sets aside the edits an earlier session left in a unit worktree before the next session starts:
/// `pre-leftover.patch` in `run_dir`, then `git stash push -u -m kads-pre`. Returns whether anything
/// was stashed.
///
/// Intent-to-add entries (`git add -N`, shown as ` A` in `status --porcelain`) are staged for real
/// first. Git refuses to stash a tree that has one ("Entry '...' not uptodate. Cannot merge."), and
/// a session that ended mid-edit often leaves one; without this the unit failed the same way on every
/// start, forever (2026-11-28, new-p8-89: 20+ starts across three lanes and two accounts, none of
/// which began a session). Staging an intent-to-add entry only records the file's current content in
/// the index; nothing in the working tree changes.
///
/// When the stash still fails, every changed and untracked file is copied to
/// `pre-leftover-rescue.tar` in `run_dir` before the error is returned, so nothing is lost, and the
/// error starts with [`LEFTOVER_STUCK`].
pub fn set_aside_leftovers(wt: &Path, run_dir: &Path) -> Result<bool> {
    let dirty = porcelain(wt)?;
    if dirty.trim().is_empty() {
        return Ok(false);
    }
    stage_intent_to_add(wt)?;
    fs::create_dir_all(run_dir)?;
    fs::write(run_dir.join("pre-leftover.patch"), git(wt, &["diff", "HEAD"])?)?;
    match git(wt, &["stash", "push", "-u", "-m", "kads-pre"]) {
        Ok(_) => Ok(true),
        Err(e) => {
            let tar = run_dir.join("pre-leftover-rescue.tar");
            let kept = match rescue_leftovers(wt, &tar) {
                Ok(n) => format!("{n} file(s) saved to {}", tar.display()),
                Err(r) => format!("rescue copy failed too: {r:#}"),
            };
            bail!("{LEFTOVER_STUCK}: {e:#}; {kept}")
        }
    }
}

/// Stages the content of every intent-to-add entry. Those are the paths `git diff` (index against
/// tree) reports as added.
fn stage_intent_to_add(wt: &Path) -> Result<()> {
    let listed = git(wt, &["diff", "--name-only", "-z", "--diff-filter=A"])?;
    let paths: Vec<&str> = listed.split('\0').filter(|p| !p.is_empty()).collect();
    if paths.is_empty() {
        return Ok(());
    }
    let mut args = vec!["add", "--"];
    args.extend(paths);
    git(wt, &args)?;
    Ok(())
}

/// Copies every modified, staged and untracked (not ignored) file of `wt` into a tar. Returns the
/// number of files.
fn rescue_leftovers(wt: &Path, tar: &Path) -> Result<usize> {
    let mut names: Vec<u8> = Vec::new();
    let mut count = 0usize;
    for args in [&["diff", "--name-only", "-z", "HEAD"][..], &["ls-files", "-o", "--exclude-standard", "-z"]] {
        let out = git(wt, args)?;
        for p in out.split('\0').filter(|p| !p.is_empty()) {
            if wt.join(p).exists() {
                names.extend_from_slice(p.as_bytes());
                names.push(0);
                count += 1;
            }
        }
    }
    if count == 0 {
        return Ok(0);
    }
    let list = tar.with_extension("list");
    fs::write(&list, &names)?;
    let status = Command::new("tar")
        .arg("-cf")
        .arg(tar)
        .args(["--null", "-C"])
        .arg(wt)
        .arg("-T")
        .arg(&list)
        .status()
        .context("running tar")?;
    let _ = fs::remove_file(&list);
    if !status.success() {
        bail!("tar exited with {status}");
    }
    Ok(count)
}

fn is_product(path: &str, product: &[String], not_product: &[String]) -> bool {
    any_match(product, path) && !any_match(not_product, path)
}

/// Puts each file back to the state at `rev`. A file that exists at `rev` is checked out
/// from it; a file that does not (added by the branch) is removed from index and tree.
fn set_to(wt: &Path, rev: &str, files: &[String]) -> Result<()> {
    for f in files {
        let spec = format!("{rev}:{f}");
        let exists = Command::new("git")
            .args(["cat-file", "-e", spec.as_str()])
            .current_dir(wt)
            .envs(kads_adapters::no_push_env())
            .envs(kads_adapters::gitsafe::ceiling_env(wt))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| format!("checking {spec}"))?
            .success();
        if exists {
            git(wt, &["checkout", rev, "--", f.as_str()])?;
        } else {
            git(wt, &["rm", "-q", "-f", "--ignore-unmatch", "--", f.as_str()])?;
            let p = wt.join(f);
            if p.exists() {
                fs::remove_file(&p).with_context(|| format!("removing {}", p.display()))?;
            }
        }
    }
    Ok(())
}

/// Restores the product files to HEAD when dropped, unless the explicit restore finished.
/// Covers panics and any early exit between the revert and the explicit restore.
struct Restore<'a> {
    wt: &'a Path,
    files: &'a [String],
    done: bool,
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = set_to(self.wt, "HEAD", self.files);
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub enum Negctl {
    /// Tests fail without the product change and pass with it.
    Proven { detail: String },
    /// Tests pass without the product change: they prove nothing.
    NotProven { detail: String },
    /// The check could not decide (no product change, build failure, timeout, ...).
    NotJudged { reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct NegctlResult {
    pub verdict: Negctl,
    pub product_files: Vec<String>,
    pub test_files: Vec<String>,
    pub reverted_build_rc: Option<i32>,
    pub reverted_test_rc: Option<i32>,
    pub restored_build_rc: Option<i32>,
    pub restored_test_rc: Option<i32>,
    pub tree_clean: bool,
}

fn not_judged(reason: impl Into<String>) -> Negctl {
    Negctl::NotJudged { reason: reason.into() }
}

fn build_command(cfg: &NegctlCfg) -> String {
    cfg.build_command.replace("{targets}", "")
}

fn test_command(cfg: &NegctlCfg, regex: &str, junit: &Path) -> String {
    cfg.test_command
        .replace("{regex}", regex)
        .replace("{junit}", &junit.display().to_string())
}

/// Runs the negative control on the branch checked out at `wt` against `base`.
///
/// Reverts the product files to `base`, runs the build and the selected tests (they must
/// fail), restores the product files to HEAD and runs them again (they must pass). Writes
/// `run_dir/negctl/result.json`. The product files are always restored.
pub fn negctl(wt: &Path, base: &str, cfg: &NegctlCfg, run_dir: &Path) -> NegctlResult {
    let dir = run_dir.join("negctl");
    let _ = fs::create_dir_all(&dir);
    let mut res = NegctlResult {
        verdict: not_judged("not run"),
        product_files: Vec::new(),
        test_files: Vec::new(),
        reverted_build_rc: None,
        reverted_test_rc: None,
        restored_build_rc: None,
        restored_test_rc: None,
        tree_clean: false,
    };
    res.verdict = run_negctl(wt, base, cfg, &dir, &mut res);
    if let Ok(json) = serde_json::to_string_pretty(&res) {
        let _ = fs::write(dir.join("result.json"), json);
    }
    res
}

fn run_negctl(wt: &Path, base: &str, cfg: &NegctlCfg, dir: &Path, res: &mut NegctlResult) -> Negctl {
    let timeout = Duration::from_secs(cfg.timeout_s);
    res.tree_clean = porcelain(wt).map(|s| s.trim().is_empty()).unwrap_or(false);

    let changed = match changed_files(wt, base) {
        Ok(c) => c,
        Err(e) => return not_judged(format!("git diff failed: {e}")),
    };
    res.product_files = changed
        .iter()
        .filter(|f| is_product(f, &cfg.product_globs, &cfg.not_product_globs))
        .cloned()
        .collect();
    res.test_files = changed.iter().filter(|f| any_match(&cfg.test_globs, f)).cloned().collect();

    if res.product_files.is_empty() {
        return not_judged("no product change");
    }
    if res.test_files.is_empty() {
        return not_judged("no changed test");
    }
    if !res.tree_clean {
        return not_judged("worktree is dirty before the check");
    }
    if cfg.test_command.trim().is_empty() {
        return not_judged("no test_command configured");
    }

    let stems: Vec<String> = res
        .test_files
        .iter()
        .filter_map(|f| Path::new(f).file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    let regex = stems.join("|");

    let range = format!("{base}..HEAD");
    let mut patch_args: Vec<&str> = vec!["diff", range.as_str(), "--"];
    patch_args.extend(res.product_files.iter().map(String::as_str));
    match git(wt, &patch_args) {
        Ok(patch) => {
            if let Err(e) = fs::write(dir.join("product.patch"), patch) {
                return not_judged(format!("could not save product.patch: {e}"));
            }
        }
        Err(e) => return not_judged(format!("could not save product.patch: {e}")),
    }

    let files = res.product_files.clone();
    let mut guard = Restore { wt, files: &files, done: false };

    let red_verdict = red_phase(wt, base, cfg, dir, &files, &regex, timeout, res);

    // Step 6: restore always, then rebuild and rerun the selected tests on the change.
    if let Err(e) = set_to(wt, "HEAD", &files) {
        return not_judged(format!("could not restore product files: {e}"));
    }
    guard.done = true;
    let mut restored_build_failed = false;
    if !cfg.build_command.trim().is_empty() {
        let c = sh(&build_command(cfg), wt, timeout, &dir.join("build-restored.log"));
        res.restored_build_rc = Some(c.rc);
        restored_build_failed = c.timed_out || c.rc != 0;
    }
    let junit = dir.join("green.xml");
    let c = sh(&test_command(cfg, &regex, &junit), wt, timeout, &dir.join("test-restored.log"));
    res.restored_test_rc = Some(c.rc);
    let restored_test_timed_out = c.timed_out;

    // Step 7: the worktree must be clean again, then the verdict.
    res.tree_clean = porcelain(wt).map(|s| s.trim().is_empty()).unwrap_or(false);
    if !res.tree_clean {
        return not_judged("worktree not clean after restore");
    }
    if let Some(v) = red_verdict {
        return v;
    }
    if restored_build_failed {
        return not_judged("the build fails with the change restored");
    }
    if restored_test_timed_out {
        return not_judged("the test command timed out with the change restored");
    }
    if res.restored_test_rc != Some(0) {
        return not_judged("the tests also fail with the change restored");
    }
    if res.reverted_test_rc == Some(0) {
        return Negctl::NotProven {
            detail: "selected tests pass without the product change: they do not prove the fix"
                .into(),
        };
    }
    Negctl::Proven {
        detail: format!(
            "tests fail without the change (rc {}) and pass with it",
            res.reverted_test_rc.unwrap_or(-1)
        ),
    }
}

/// Reverts the product files and runs the build and the tests. Returns `Some` when the
/// check cannot be judged from here (build failure, timeout); `None` when the reverted
/// test result is ready to judge.
#[allow(clippy::too_many_arguments)]
fn red_phase(
    wt: &Path,
    base: &str,
    cfg: &NegctlCfg,
    dir: &Path,
    files: &[String],
    regex: &str,
    timeout: Duration,
    res: &mut NegctlResult,
) -> Option<Negctl> {
    if let Err(e) = set_to(wt, base, files) {
        return Some(not_judged(format!("could not revert product files: {e}")));
    }
    if !cfg.build_command.trim().is_empty() {
        let c = sh(&build_command(cfg), wt, timeout, &dir.join("build-reverted.log"));
        res.reverted_build_rc = Some(c.rc);
        if c.timed_out {
            return Some(not_judged("the build timed out without the change"));
        }
        if c.rc != 0 {
            return Some(not_judged(
                "the build fails without the change; a build failure is not proof (D-06)",
            ));
        }
    }
    let junit = dir.join("red.xml");
    let c = sh(&test_command(cfg, regex, &junit), wt, timeout, &dir.join("test-reverted.log"));
    res.reverted_test_rc = Some(c.rc);
    if c.timed_out {
        return Some(not_judged("the test command timed out without the change"));
    }
    None
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub enum Level {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckItem {
    pub level: Level,
    pub label: String,
    pub detail: String,
}

fn item(level: Level, label: &str, detail: impl Into<String>) -> CheckItem {
    CheckItem { level, label: label.to_string(), detail: detail.into() }
}

pub struct SubmitInput<'a> {
    pub wt: &'a Path,
    pub base: &'a str,
    pub unit_id: &'a str,
    pub kind: UnitKind,
    pub report_dir: &'a str,
    pub test_globs: &'a [String],
    pub product_globs: &'a [String],
    pub not_product_globs: &'a [String],
    /// `[[negctl.submit_rule]]` pattern rules. Empty: no pattern rows.
    pub submit_rules: &'a [SubmitRule],
    pub external_command: &'a str,
    pub run_dir: &'a Path,
    pub timeout: Duration,
    /// The scope guard (D-68): `None` when `[scope_guard]` is off or the unit is a feature.
    pub scope: Option<ScopeInput<'a>>,
}
/// Added lines of a diff: `{file: [(hunk function context, added line)]}`.
pub type AddedLines = BTreeMap<String, Vec<(String, String)>>;

/// Parses a -U0 diff into the added lines of each file, each with its hunk's function context
/// (the text after the second `@@`). PY `submit_check.added_by_file`.
pub fn added_by_file(diff: &str) -> AddedLines {
    let mut out: AddedLines = BTreeMap::new();
    let mut cur: Option<String> = None;
    let mut ctx = String::new();
    for l in diff.lines() {
        if let Some(f) = l.strip_prefix("+++ b/") {
            cur = Some(f.to_string());
        } else if l.starts_with("@@") {
            ctx = l.rsplit("@@").next().unwrap_or("").trim().to_string();
        } else if let Some(f) = cur.as_ref().filter(|_| l.starts_with('+') && !l.starts_with("+++")) {
            out.entry(f.clone()).or_default().push((ctx.clone(), l[1..].to_string()));
        }
    }
    out
}

/// Whether `rule` reads the added lines of `file`: its `files` globs, or every file when none are set.
fn rule_reads(rule: &SubmitRule, file: &str) -> bool {
    rule.files.is_empty() || any_match(&rule.files, file)
}

fn truncate_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The added lines (in the rule's files) that match the rule's line pattern, with the hunk context
/// filter and the comment filter applied. Each hit is `file [context]: line`. Errors on a bad pattern.
pub fn rule_hits(rule: &SubmitRule, added: &AddedLines) -> Result<Vec<String>, String> {
    let line = Regex::new(&rule.line).map_err(|e| format!("rule {}: bad line pattern: {e}", rule.name))?;
    let context = match rule.context.trim() {
        "" => None,
        pat => Some(Regex::new(pat).map_err(|e| format!("rule {}: bad context pattern: {e}", rule.name))?),
    };
    let mut hits = Vec::new();
    for (file, lines) in added.iter().filter(|(f, _)| rule_reads(rule, f)) {
        for (ctx, text) in lines {
            let t = text.trim();
            if !rule.include_comments && (t.starts_with("//") || t.starts_with('*') || t.starts_with("/*")) {
                continue;
            }
            if context.as_ref().is_some_and(|c| !c.is_match(ctx)) {
                continue;
            }
            if line.is_match(t) {
                hits.push(format!("{file} [{}]: {}", truncate_chars(ctx, 50), truncate_chars(t, 70)));
            }
        }
    }
    Ok(hits)
}

/// The pattern rule rows of a submit check (PY `submit_check.check`, realtime/POSIX/GUI rows).
/// A rule with `kinds` set applies only to those kinds. A forbid rule passes with no hit; a require
/// rule applies only when a changed file matches its `files` and passes with one hit in them.
fn rule_items(rules: &[SubmitRule], kind: UnitKind, changed: &[String], diff: &AddedLines) -> Vec<CheckItem> {
    let mut items = Vec::new();
    for rule in rules.iter().filter(|r| r.kinds.is_empty() || r.kinds.contains(&kind)) {
        let label = if rule.label.trim().is_empty() { rule.name.clone() } else { rule.label.clone() };
        let bad = if rule.fail { Level::Fail } else { Level::Warn };
        let hint = if rule.hint.trim().is_empty() { String::new() } else { format!(" - {}", rule.hint) };
        let hits = match rule_hits(rule, diff) {
            Ok(h) => h,
            Err(e) => {
                items.push(item(Level::Fail, &label, e));
                continue;
            }
        };
        match rule.mode {
            RuleMode::Forbid => {
                if hits.is_empty() {
                    items.push(item(Level::Pass, &label, ""));
                } else {
                    let more = if hits.len() > 4 { format!(" (+{} more)", hits.len() - 4) } else { String::new() };
                    items.push(item(bad, &label, format!("{}{more}{hint}", hits[..hits.len().min(4)].join("; "))));
                }
            }
            RuleMode::Require => {
                if rule.files.is_empty() || !changed.iter().any(|f| any_match(&rule.files, f)) {
                    continue;
                }
                if hits.is_empty() {
                    let files = rule.files.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
                    items.push(item(bad, &label, format!("no matching line in the added lines of {files}{hint}")));
                } else {
                    items.push(item(Level::Pass, &label, ""));
                }
            }
        }
    }
    items
}


fn verdict_words(kind: UnitKind) -> &'static [&'static str] {
    match kind {
        UnitKind::Feature => &["IMPLEMENTED", "BLOCKED"],
        _ => &["FIXED", "ALREADY-FIXED", "FALSE-POSITIVE", "NEEDS-CONTEXT", "BLOCKED"],
    }
}

/// First allowed verdict word that appears as a whole token in `text`. Tokens are runs of
/// ASCII letters, digits and hyphens, and matching is case-sensitive.
fn find_verdict(text: &str, allowed: &'static [&'static str]) -> Option<&'static str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|t| !t.is_empty())
        .find_map(|t| allowed.iter().copied().find(|w| *w == t))
}

fn last_lines(path: &Path, n: usize) -> String {
    match fs::read_to_string(path) {
        Ok(s) => {
            let all: Vec<&str> = s.lines().collect();
            let start = all.len().saturating_sub(n);
            all[start..].join("\n")
        }
        Err(_) => "(no output)".to_string(),
    }
}

/// Submit checks for a unit branch. Returns one item per check; use [`failures`] to see
/// which ones block the submit.
pub fn submit_check(inp: &SubmitInput) -> Vec<CheckItem> {
    let mut items = Vec::new();
    let wt = inp.wt;

    // Commits on the branch.
    let range = format!("{}..HEAD", inp.base);
    match git(wt, &["rev-list", "--count", range.as_str()]) {
        Ok(s) => match s.trim().parse::<u64>() {
            Ok(n) if n > 0 => items.push(item(Level::Pass, "commits", format!("{n} commit(s)"))),
            _ => items.push(item(Level::Fail, "commits", "no commits")),
        },
        Err(e) => items.push(item(Level::Fail, "commits", format!("could not count commits: {e}"))),
    }

    // Clean worktree.
    match porcelain(wt) {
        Ok(s) if s.trim().is_empty() => items.push(item(Level::Pass, "clean tree", "worktree clean")),
        Ok(s) => {
            let head: Vec<&str> = s.lines().take(5).collect();
            items.push(item(Level::Fail, "clean tree", format!("worktree not clean: {}", head.join("; "))));
        }
        Err(e) => items.push(item(Level::Fail, "clean tree", format!("git status failed: {e}"))),
    }

    // Report.
    let report: PathBuf = wt.join(inp.report_dir).join(format!("cluster-{}.md", inp.unit_id));
    let allowed = verdict_words(inp.kind);
    let mut verdict: Option<&'static str> = None;
    let mut report_text = String::new();
    match fs::read_to_string(&report) {
        Err(_) => items.push(item(Level::Fail, "report", format!("missing {}", report.display()))),
        Ok(text) => {
            items.push(item(Level::Pass, "report", report.display().to_string()));
            report_text.clone_from(&text);
            let head: Vec<&str> = text.lines().take(6).collect();
            verdict = find_verdict(&head.join("\n"), allowed);
            match verdict {
                Some(v) => items.push(item(Level::Pass, "verdict", v)),
                None => items.push(item(
                    Level::Fail,
                    "verdict",
                    format!("no verdict word ({}) in the first 6 lines", allowed.join(", ")),
                )),
            }
            if text.contains("Self-check") {
                items.push(item(Level::Pass, "self-check", "Self-check section present"));
            } else {
                items.push(item(Level::Fail, "self-check", "report has no Self-check section (F-135)"));
            }
        }
    }

    // Regression test, or claim closure without one (F-131).
    match changed_files(wt, inp.base) {
        Ok(changed) => {
            let tests = changed.iter().filter(|f| any_match(inp.test_globs, f)).count();
            let product_changed = changed
                .iter()
                .any(|f| is_product(f, inp.product_globs, inp.not_product_globs));
            if tests > 0 {
                items.push(item(Level::Pass, "tests", format!("{tests} test file(s) added or changed")));
            } else if matches!(verdict, Some("ALREADY-FIXED") | Some("FALSE-POSITIVE")) && !product_changed {
                items.push(item(
                    Level::Pass,
                    "tests",
                    "claim closure needs no new regression (F-131)",
                ));
            } else {
                items.push(item(Level::Fail, "tests", "no test added or changed"));
            }
        }
        Err(e) => items.push(item(Level::Fail, "tests", format!("git diff failed: {e}"))),
    }

    // Scope guard (PY scope_guard.py, D-68): one row, only when it has something to say.
    if let Some(scope) = &inp.scope {
        let range = format!("{}..HEAD", inp.base);
        let numstat = git(wt, &["diff", "--numstat", range.as_str()]);
        match (changed_files(wt, inp.base), numstat) {
            (Ok(changed), Ok(numstat)) => {
                if let Some((level, detail)) = scope_guard::evaluate(
                    scope.cfg,
                    &scope.finding,
                    &changed,
                    &numstat,
                    &report_text,
                    inp.product_globs,
                    inp.not_product_globs,
                ) {
                    items.push(item(level, "patch stays inside the finding's scope", detail));
                }
            }
            (Err(e), _) | (_, Err(e)) => {
                items.push(item(Level::Warn, "scope guard", e.to_string().chars().take(120).collect::<String>()));
            }
        }
    }

    // Pattern rules over the added lines of the diff (none configured: no rows).
    if !inp.submit_rules.is_empty() {
        let range = format!("{}..HEAD", inp.base);
        match (changed_files(wt, inp.base), git(wt, &["diff", "-U0", "--no-renames", range.as_str()])) {
            (Ok(changed), Ok(diff)) => {
                items.extend(rule_items(inp.submit_rules, inp.kind, &changed, &added_by_file(&diff)));
            }
            (Err(e), _) | (_, Err(e)) => items.push(item(Level::Fail, "submit rules", format!("git diff failed: {e}"))),
        }
    }

    // External command.
    if !inp.external_command.trim().is_empty() {
        let log = inp.run_dir.join("submit").join("external.log");
        let _ = fs::remove_file(&log);
        let c = sh(inp.external_command, wt, inp.timeout, &log);
        if c.rc == 0 && !c.timed_out {
            items.push(item(Level::Pass, "external check", "passed"));
        } else {
            let why = if c.timed_out { "timed out" } else { "failed" };
            items.push(item(
                Level::Fail,
                "external check",
                format!("{why} (rc {})\n{}", c.rc, last_lines(&log, 20)),
            ));
        }
    }

    items
}

/// The items that block the submit.
pub fn failures(items: &[CheckItem]) -> Vec<&CheckItem> {
    items.iter().filter(|i| i.level == Level::Fail).collect()
}
