//! Sandbox wrappers for sessions (DESIGN-ROLES §9, D-41).
//!
//! A `[[sandbox]]` profile from sandboxes.toml becomes two things: an argv prefix that wraps the
//! session command, and an environment allowlist. Backends:
//!
//! - `bwrap`: bubblewrap. Namespaces for user, pid, ipc and uts always; network when `net` is
//!   `deny` or `loopback`. The filesystem is read-only (the whole root, or a system set plus
//!   `fs.read` when that is given); only `fs.write` paths are bound read-write; account config
//!   directories are bound read-only last, so they stay read-only even inside a writable path.
//! - `haiku-exec`: no prefix. The write jail is the claude wrapper's own (claude adapter only).
//! - `none`: no prefix. Only for an agent that is marked `unsandboxed = true`.
//! - `landlock`: refused. Deferred (D-35).
//!
//! bubblewrap cannot report the operations it denied, so violations are best effort: they are
//! read from the session log after the run (see [`scan_violations`]).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use kads_core::config::sandboxes::Sandbox;
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Directories a `bwrap` profile with its own `fs.read` gets read-only, when they exist.
const SYSTEM_DIRS: [&str; 6] = ["/usr", "/bin", "/lib", "/lib64", "/etc", "/opt"];

/// Where a session's paths point. Built by the caller once the worktree and run directory exist.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxCtx {
    /// The worktree the session works in; `None` when the run has none (mode `none`, or a
    /// read-only step that uses the repository itself).
    pub worktree: Option<PathBuf>,
    pub run_dir: PathBuf,
    pub tmp: PathBuf,
    pub repo_root: PathBuf,
    /// The instance home (`{instance}`).
    pub instance: PathBuf,
    /// Account config directories, mounted read-only.
    pub account_dirs: Vec<PathBuf>,
    /// The unit's branch (`{unit.branch}`).
    pub unit_branch: String,
    /// The adapter id the agent runs under (`claude`, `command`, ...).
    pub adapter: String,
    /// The agent's `unsandboxed` flag. Required for backend `none`.
    pub unsandboxed: bool,
    /// Paths a commit from a linked worktree needs read-write (D-42), from [`git_write_paths`]. Bound
    /// only when the profile's worktree is writable; empty otherwise.
    pub git_write: Vec<PathBuf>,
    /// Paths mounted read-only in addition to the profile's own: the kads binary for the session's
    /// MCP server (D-42), and the repo config of a writable linked worktree (R6b, [`git_config_path`]).
    /// A path that does not exist is noted and not mounted.
    pub extra_ro: Vec<PathBuf>,
}

/// What wrapping one session adds: the argv prefix, the environment allowlist and notes that
/// the dossier records (the backend's limits, and anything it could not enforce).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wrapper {
    pub prefix: Vec<String>,
    pub env_allow: Option<Vec<String>>,
    pub notes: Vec<String>,
}

/// A denied operation found in a session log. Best effort: see the module comment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Violation {
    pub path: String,
    pub line: String,
}

/// Build the wrapper for one session under `profile`. Creates the run directory and its temp
/// directory, which the profile binds.
pub fn wrap(profile: &Sandbox, ctx: &SandboxCtx) -> Result<Wrapper, String> {
    wrap_with(profile, ctx, false)
}

/// [`wrap`] with the worktree bound read-only even when the profile writes it (D-61: a duet's lead
/// turns, whose worker turns keep the writable binding). The git admin paths of the worktree are
/// bound read-only as well, so the session can still read the history. Only the `bwrap` backend
/// binds a worktree, so any other backend is refused.
pub fn wrap_read_only_worktree(profile: &Sandbox, ctx: &SandboxCtx) -> Result<Wrapper, String> {
    if profile.backend != "bwrap" {
        return Err(format!(
            "sandbox {}: a read-only worktree needs backend bwrap (this one is {})",
            profile.name, profile.backend
        ));
    }
    wrap_with(profile, ctx, true)
}

fn wrap_with(profile: &Sandbox, ctx: &SandboxCtx, read_only_worktree: bool) -> Result<Wrapper, String> {
    let mut w = Wrapper { prefix: Vec::new(), env_allow: Some(env_allow(profile, ctx)), notes: Vec::new() };
    match profile.backend.as_str() {
        "bwrap" => bwrap(profile, ctx, &mut w, read_only_worktree)?,
        "haiku-exec" => {
            if ctx.adapter != "claude" {
                return Err(format!(
                    "sandbox {}: backend haiku-exec wraps the claude adapter only (this agent runs {})",
                    profile.name, ctx.adapter
                ));
            }
            w.notes.push("write jail delegated to the haiku-exec wrapper (claude adapter only)".into());
        }
        "none" => {
            if !ctx.unsandboxed {
                return Err(format!(
                    "sandbox {}: backend none needs unsandboxed = true on the agent",
                    profile.name
                ));
            }
            w.notes.push("UNSANDBOXED".into());
        }
        "landlock" => return Err("landlock backend is deferred (D-35)".into()),
        other => return Err(format!("sandbox {}: unknown backend '{other}'", profile.name)),
    }
    Ok(w)
}

/// The environment names a session keeps: the profile's allowlist, the session token, and the
/// account's directory and name when the profile mounts the account.
fn env_allow(profile: &Sandbox, ctx: &SandboxCtx) -> Vec<String> {
    let mut allow: Vec<String> = profile.env.allow.clone();
    if profile.env.from_account && !ctx.account_dirs.is_empty() {
        allow.push("CLAUDE_CONFIG_DIR".into());
        allow.push("KADS_ACCOUNT".into());
    }
    // The session token and the KADS plumbing its MCP server reads (home, binary, clock).
    for key in ["KADS_SESSION", "KADS_HOME", "KADS_BIN", "KADS_NOW"] {
        allow.push(key.into());
    }
    let mut seen = Vec::new();
    allow.retain(|k| {
        if seen.contains(k) {
            false
        } else {
            seen.push(k.clone());
            true
        }
    });
    allow
}

/// Whether the profile leaves the session's worktree writable: `{worktree}` is in `fs.write` and the
/// worktree is not marked read-only.
pub fn writes_worktree(profile: &Sandbox) -> bool {
    !profile.worktree.readonly && profile.fs.write.iter().any(|e| e.trim() == "{worktree}")
}

/// The paths a commit made from the linked worktree `wt` needs read-write (D-42): its git admin dir
/// (index, HEAD, logs) and, under the common dir, `objects/`, `refs/`, `logs/` and `packed-refs` when
/// present. `config` and `hooks` are not included, so they stay read-only. Empty when `wt` is not a
/// git worktree, or when it is the main checkout (its admin dir is the common dir, which is not bound
/// whole); a commit then fails inside the jail with git's own error.
pub fn git_write_paths(wt: &Path) -> Vec<PathBuf> {
    let Some((admin, common)) = git_dirs(wt) else { return Vec::new() };
    if admin == common {
        return Vec::new();
    }
    // The common dir as a whole (it holds the admin dir): git takes `packed-refs.lock` and other lock
    // files directly in it, which cannot be bound one by one because they do not exist yet (seen on
    // the first real Zene session, 2026-11-18). `config` and `hooks` are bound read-only again on
    // top of it (see [`git_read_only_paths`] and `bwrap`).
    let _ = admin;
    vec![common]
}

/// What stays read-only inside the writable git common dir of `wt`: the repository `config` and its
/// `hooks`, so a session cannot change how git behaves for the next one. Empty for the main checkout.
pub fn git_read_only_paths(wt: &Path) -> Vec<PathBuf> {
    let Some((admin, common)) = git_dirs(wt) else { return Vec::new() };
    if admin == common {
        return Vec::new();
    }
    ["config", "hooks"].iter().map(|name| common.join(name)).filter(|p| p.exists()).collect()
}

/// The repo-level config a linked worktree `wt` reads (`<common-dir>/config`), when it exists (R6b).
/// It is mounted read-only next to the git paths of [`git_write_paths`], so git inside the jail sees
/// the repository's own settings. `None` for the main checkout or a path that is not a worktree.
pub fn git_config_path(wt: &Path) -> Option<PathBuf> {
    let (admin, common) = git_dirs(wt)?;
    if admin == common {
        return None;
    }
    let config = common.join("config");
    config.is_file().then_some(config)
}

/// The admin dir and the common dir of the git worktree `wt`, both canonical. `None` when `wt` is
/// not inside a git repository.
fn git_dirs(wt: &Path) -> Option<(PathBuf, PathBuf)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(["rev-parse", "--git-dir", "--git-common-dir"])
        .envs(crate::gitsafe::ceiling_env(wt))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let (Some(admin), Some(common)) = (lines.next(), lines.next()) else { return None };
    // Relative answers are relative to `wt`; joining an absolute path yields that path.
    let resolve = |p: &str| {
        let joined = wt.join(p.trim());
        fs::canonicalize(&joined).unwrap_or(joined)
    };
    Some((resolve(admin), resolve(common)))
}

/// The fs entry that names the session's account directories (`SandboxCtx::account_dirs`).
pub const ACCOUNT: &str = "{account}";

/// The directory the bwrap profile replaces with an empty tmpfs (`--tmpfs /tmp`).
const MASKED_TMP: &str = "/tmp";

/// Refuse a path that lies under [`MASKED_TMP`]: inside the jail that directory is an empty tmpfs,
/// so a session would see its own repository missing, and a write it made there would vanish with
/// the jail. Only path components count, so `/tmpx` is not refused.
pub fn check_not_under_masked_tmp(path: &Path) -> Result<(), String> {
    if path.starts_with(MASKED_TMP) {
        return Err(format!(
            "path {} is under /tmp, which the sandbox replaces with an empty tmpfs; move the instance/repo out of /tmp",
            path.display()
        ));
    }
    Ok(())
}

fn bwrap(profile: &Sandbox, ctx: &SandboxCtx, w: &mut Wrapper, read_only_worktree: bool) -> Result<(), String> {
    let name = profile.name.as_str();
    // The worktree is bound read-only when the profile says so, or when the caller asks for it (D-61).
    let worktree_ro = profile.worktree.readonly || read_only_worktree;
    // Checked before anything is created: a refused run leaves no directories behind.
    if let Some(wt) = &ctx.worktree {
        check_not_under_masked_tmp(wt)?;
    }
    check_not_under_masked_tmp(&ctx.run_dir)?;
    check_not_under_masked_tmp(&ctx.repo_root)?;
    let mut p: Vec<String> = [
        "bwrap",
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match profile.net.as_str() {
        "deny" | "loopback" => p.push("--unshare-net".into()),
        "allow" => {}
        other if other.starts_with("allowlist:") => {
            w.notes.push("allowlist not enforceable by bwrap; network allowed".into());
        }
        other => return Err(format!("sandbox {name}: unknown net policy '{other}'")),
    }

    fs::create_dir_all(&ctx.run_dir)
        .map_err(|e| format!("sandbox {name}: run dir {}: {e}", ctx.run_dir.display()))?;
    fs::create_dir_all(&ctx.tmp).map_err(|e| format!("sandbox {name}: tmp {}: {e}", ctx.tmp.display()))?;

    let mut read_only: Vec<String> = Vec::new();
    let mut writable: Vec<String> = Vec::new();
    // `{account}` in fs.write: the session's own account directories are writable (a CLI that keeps its
    // login, session store and token refresh there). Without it they are bound read-only, last.
    let account_rw = profile.fs.write.iter().any(|e| e.trim() == ACCOUNT);
    for entry in &profile.fs.write {
        if entry.trim() == ACCOUNT {
            continue;
        }
        let path = expand(entry, ctx).map_err(|e| format!("sandbox {name}: fs.write '{entry}': {e}"))?;
        if entry.trim() == "{worktree}" && worktree_ro {
            read_only.push(path);
        } else if !entry.contains('{') && !Path::new(&path).exists() {
            // A fixed path (a tool's cache or login directory) that is not on this machine: bubblewrap
            // cannot bind what does not exist, and the session does not need it (D-73).
            w.notes.push(format!("fs.write {path}: not present, not mounted"));
        } else {
            writable.push(path);
        }
    }
    let chdir = match &ctx.worktree {
        Some(wt) => wt.display().to_string(),
        None => ctx.run_dir.display().to_string(),
    };

    if profile.fs.read.is_empty() {
        p.extend(["--ro-bind", "/", "/"].map(String::from));
    } else {
        // bubblewrap keeps the host's root view unless told otherwise, so an empty root comes first:
        // only the directories bound below exist inside the sandbox.
        p.extend(["--tmpfs", "/"].map(String::from));
        for dir in SYSTEM_DIRS {
            if Path::new(dir).exists() {
                p.extend(["--ro-bind", dir, dir].map(String::from));
            }
        }
        for entry in &profile.fs.read {
            // The account directories are mounted below (read-only, or read-write with `{account}` in fs.write).
            if entry.trim() == ACCOUNT {
                continue;
            }
            let path = expand(entry, ctx).map_err(|e| format!("sandbox {name}: fs.read '{entry}': {e}"))?;
            let at = Path::new(&path);
            if at.is_symlink() {
                // A launcher such as `~/.local/bin/claude` is a symlink: the target is bound read-only and
                // the link is recreated, so a program that resolves its own path (node, a versioned
                // binary) finds its files where they really are.
                match fs::canonicalize(at) {
                    Ok(target) => {
                        let target = target.display().to_string();
                        let link = fs::read_link(at).map(|l| l.display().to_string()).unwrap_or_else(|_| target.clone());
                        p.extend(["--ro-bind".to_string(), target.clone(), target]);
                        p.extend(["--symlink".to_string(), link, path]);
                    }
                    Err(_) => w.notes.push(format!("fs.read {path}: a dangling link, not mounted")),
                }
            } else if at.exists() {
                p.extend(["--ro-bind".to_string(), path.clone(), path]);
            } else {
                w.notes.push(format!("fs.read {path}: not present, not mounted"));
            }
        }
    }
    p.extend(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"].map(String::from));

    // Read-only mounts first, then the writable ones, then the account directories: a later mount
    // of the same path wins, so an account stays read-only even inside a writable path.
    for path in &read_only {
        p.extend(["--ro-bind".to_string(), path.clone(), path.clone()]);
    }
    for path in &ctx.extra_ro {
        let d = path.display().to_string();
        if Path::new(&d).exists() {
            p.extend(["--ro-bind".to_string(), d.clone(), d]);
        } else {
            w.notes.push(format!("extra_ro {d}: not present, not mounted"));
        }
    }
    // The chdir is read-only unless a writable bind covers it; a read-only worktree is bound above already.
    if !writable.contains(&chdir) && !read_only.contains(&chdir) {
        p.extend(["--ro-bind".to_string(), chdir.clone(), chdir.clone()]);
    }
    for path in &writable {
        p.extend(["--bind".to_string(), path.clone(), path.clone()]);
    }
    // The git paths of a writable worktree (D-42) come after the fs.write binds and before the account
    // directories, so an account mount still wins if it ever overlaps one of them.
    // Read-only when the worktree is: the same paths, so a read-only session can still run git.
    if writes_worktree(profile) && ctx.worktree.is_some() {
        let flag = if worktree_ro { "--ro-bind" } else { "--bind" };
        for path in &ctx.git_write {
            let d = path.display().to_string();
            p.extend([flag.to_string(), d.clone(), d]);
        }
        // Read-only again inside the git paths: the repository config and hooks.
        if let Some(wt) = &ctx.worktree {
            for path in git_read_only_paths(wt) {
                let d = path.display().to_string();
                p.extend(["--ro-bind".to_string(), d.clone(), d]);
            }
        }
    }
    // An account with no config directory (an API-key login such as opencode-go) has an empty path:
    // there is nothing to bind, and bubblewrap refuses an empty bind path (seen on the first generic
    // role run on DeepSeek, stream/intake 2026-11-18).
    let account_flag = if account_rw { "--bind" } else { "--ro-bind" };
    for dir in ctx.account_dirs.iter().filter(|d| !d.as_os_str().is_empty()) {
        let d = dir.display().to_string();
        p.extend([account_flag.to_string(), d.clone(), d]);
    }
    // With an empty root the directories that hold the binds are created inside a tmpfs, which is
    // writable. Remounting the root read-only after every bind closes that; the binds are submounts,
    // so the writable ones stay writable.
    if !profile.fs.read.is_empty() {
        p.extend(["--remount-ro", "/"].map(String::from));
    }
    p.push("--chdir".into());
    p.push(chdir);
    p.push("--".into());
    w.prefix = p;
    Ok(())
}

/// Expand `{worktree}`, `{run_dir}`, `{tmp}`, `{repo.root}`, `{instance}`, `{unit.branch}` and a leading `~/`.
/// An unknown placeholder, or one with no value in this run, is an error.
pub fn expand(text: &str, ctx: &SandboxCtx) -> Result<String, String> {
    let mut out = String::new();
    // A leading `~/` is the home directory of the user KADS runs as (D-73).
    let mut rest = match text.strip_prefix("~/") {
        Some(tail) => {
            let home = std::env::var("HOME").map_err(|_| "`~/` needs HOME to be set".to_string())?;
            out.push_str(home.trim_end_matches('/'));
            out.push('/');
            tail
        }
        None => text,
    };
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        out.push_str(&rest[..open]);
        let key = &rest[open + 1..open + close];
        let value = match key {
            "worktree" => match &ctx.worktree {
                Some(p) => p.display().to_string(),
                None => return Err("{worktree} is unresolved: this run has no worktree".into()),
            },
            "run_dir" => ctx.run_dir.display().to_string(),
            "tmp" => ctx.tmp.display().to_string(),
            "repo.root" => ctx.repo_root.display().to_string(),
            "instance" => ctx.instance.display().to_string(),
            "unit.branch" => {
                if ctx.unit_branch.is_empty() {
                    return Err("{unit.branch} is unresolved: the unit has no branch".into());
                }
                ctx.unit_branch.clone()
            }
            other => return Err(format!("unknown placeholder {{{other}}}")),
        };
        out.push_str(&value);
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Whether bubblewrap runs here: `bwrap --version` works and an unprivileged user namespace can
/// be created. Runs two local commands and no network traffic.
pub fn bwrap_check() -> Result<(), String> {
    let version = Command::new("bwrap")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("bwrap not found: {e}"))?;
    if !version.status.success() {
        return Err(format!("bwrap --version failed: {}", String::from_utf8_lossy(&version.stderr).trim()));
    }
    let probe = Command::new("bwrap")
        .args(["--unshare-user", "--ro-bind", "/", "/", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("bwrap probe: {e}"))?;
    if !probe.status.success() {
        return Err(format!(
            "bwrap cannot create a user namespace: {}",
            String::from_utf8_lossy(&probe.stderr).trim()
        ));
    }
    Ok(())
}

/// Denied operations in a session log: lines that report a read-only filesystem or a permission
/// error and name a path. Best effort, since bubblewrap does not report what it denied.
pub fn scan_violations(log: &str) -> Vec<Violation> {
    static PATH: OnceLock<Regex> = OnceLock::new();
    let path = PATH.get_or_init(|| Regex::new(r#"/[^\s:'"`,;()<>]+"#).expect("path regex"));
    let mut out = Vec::new();
    for line in log.lines() {
        let denied = line.contains("Read-only file system")
            || line.contains("Permission denied")
            || line.contains("EROFS");
        if !denied {
            continue;
        }
        if let Some(m) = path.find(line) {
            let line: String = line.chars().take(300).collect();
            out.push(Violation { path: m.as_str().to_string(), line });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kads_core::config::sandboxes::{EnvSpec, FsSpec, Limits, WorktreeSpec};

    fn profile(backend: &str) -> Sandbox {
        Sandbox {
            name: "p".into(),
            backend: backend.into(),
            worktree: WorktreeSpec::default(),
            fs: FsSpec { read: vec![], write: vec!["{worktree}".into(), "{run_dir}".into(), "{tmp}".into()] },
            net: "deny".into(),
            env: EnvSpec { allow: vec!["PATH".into(), "HOME".into()], from_account: true },
            limits: Limits::default(),
            note: String::new(),
        }
    }

    fn ctx(dir: &Path) -> SandboxCtx {
        SandboxCtx {
            worktree: Some(dir.join("wt")),
            run_dir: dir.join("run"),
            tmp: dir.join("run").join("tmp"),
            repo_root: dir.join("repo"),
            instance: dir.join("inst"),
            account_dirs: vec![],
            unit_branch: "bugs/kads-1".into(),
            adapter: "command".into(),
            unsandboxed: false,
            git_write: vec![],
            extra_ro: vec![],
        }
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/kads-adapters-sandbox-unit").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bwrap_prefix_binds_the_whole_root_read_only_and_only_the_write_paths_rw() {
        let dir = tmp_dir("prefix");
        let c = ctx(&dir);
        let w = wrap(&profile("bwrap"), &c).unwrap();
        let p = &w.prefix;
        assert_eq!(p[0], "bwrap");
        for flag in ["--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-uts", "--unshare-net", "--die-with-parent"] {
            assert!(p.iter().any(|a| a == flag), "missing {flag}: {p:?}");
        }
        assert!(p.windows(3).any(|t| t[0] == "--ro-bind" && t[1] == "/" && t[2] == "/"), "{p:?}");
        let wt = c.worktree.clone().unwrap().display().to_string();
        assert!(p.windows(3).any(|t| t[0] == "--bind" && t[1] == wt && t[2] == wt), "{p:?}");
        assert!(p.windows(2).any(|t| t[0] == "--chdir" && t[1] == wt), "{p:?}");
        assert_eq!(p.last().unwrap(), "--");
        assert!(c.run_dir.is_dir() && c.tmp.is_dir(), "run dir and tmp are created");
        assert!(w.notes.is_empty(), "{:?}", w.notes);
    }

    #[test]
    fn an_account_without_a_config_dir_binds_nothing() {
        let dir = tmp_dir("no-account-dir");
        let mut c = ctx(&dir);
        c.account_dirs = vec![PathBuf::new()];
        let w = wrap(&profile("bwrap"), &c).unwrap();
        assert!(!w.prefix.iter().any(|a| a.is_empty()), "no empty argument: {:?}", w.prefix);
    }

    #[test]
    fn git_paths_bind_after_the_worktree_and_extra_ro_before_it() {
        let dir = tmp_dir("git-prefix");
        let mut c = ctx(&dir);
        let admin = dir.join("repo/.git/worktrees/w1");
        let objects = dir.join("repo/.git/objects");
        c.git_write = vec![admin.clone(), objects.clone()];
        let kads = dir.join("kads");
        fs::write(&kads, "bin").unwrap();
        c.extra_ro = vec![kads.clone(), dir.join("missing-kads")];
        let w = wrap(&profile("bwrap"), &c).unwrap();
        let p = &w.prefix;
        let pos = |flag: &str, path: &Path| {
            let s = path.display().to_string();
            p.windows(3).position(|t| t[0] == flag && t[1] == s && t[2] == s)
        };
        let wt = c.worktree.clone().unwrap();
        let wt_rw = pos("--bind", &wt).expect("worktree rw");
        assert!(pos("--bind", &admin).unwrap() > wt_rw, "{p:?}");
        assert!(pos("--bind", &objects).unwrap() > wt_rw, "{p:?}");
        assert!(pos("--ro-bind", &kads).is_some(), "{p:?}");
        assert!(pos("--ro-bind", &kads).unwrap() < wt_rw, "{p:?}");
        assert!(w.notes.iter().any(|n| n.contains("missing-kads")), "{:?}", w.notes);
        // No fs.read here, so the root is ro-bound and no --remount-ro is needed.
        assert!(!p.iter().any(|a| a == "--remount-ro"), "{p:?}");
        // A read-only worktree gets no git binds: the commit is refused there, as before.
        let mut ro = profile("bwrap");
        ro.worktree.readonly = true;
        ro.fs.write = vec!["{run_dir}".into()];
        let w = wrap(&ro, &c).unwrap();
        assert!(!w.prefix.iter().any(|a| *a == admin.display().to_string()), "{:?}", w.prefix);
    }

    #[test]
    fn git_write_paths_is_the_common_dir_with_config_and_hooks_read_only() {
        let dir = tmp_dir("git-paths");
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git").current_dir(cwd).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"]);
        let wt = dir.join("wt");
        git(&repo, &["worktree", "add", "-q", "-b", "bugs/paths", wt.to_str().unwrap(), "main"]);
        let paths = git_write_paths(&wt);
        let common = fs::canonicalize(repo.join(".git")).unwrap();
        // The common dir is bound whole, so git can take its lock files there; config and hooks are
        // the read-only companions.
        assert_eq!(paths, vec![common.clone()], "{paths:?}");
        let ro = git_read_only_paths(&wt);
        assert!(ro.contains(&common.join("config")), "{ro:?}");
        assert!(ro.iter().all(|p| p.ends_with("config") || p.ends_with("hooks")), "{ro:?}");
        assert!(git_read_only_paths(&repo).is_empty());
        assert!(git_write_paths(&repo).is_empty(), "the main checkout gets no git binds");
        assert!(git_write_paths(&dir.join("not-a-repo")).is_empty());
        // R6b: the repo's config is the read-only companion of the git paths (not one of them).
        assert_eq!(git_config_path(&wt), Some(common.join("config")));
        assert_eq!(git_config_path(&repo), None, "the main checkout has no linked config to add");
    }

    #[test]
    fn net_allow_adds_no_unshare_and_allowlist_is_noted() {
        let dir = tmp_dir("net");
        let c = ctx(&dir);
        let mut allow = profile("bwrap");
        allow.net = "allow".into();
        assert!(!wrap(&allow, &c).unwrap().prefix.iter().any(|a| a == "--unshare-net"));
        let mut list = profile("bwrap");
        list.net = "allowlist:[\"api.example\"]".into();
        let w = wrap(&list, &c).unwrap();
        assert!(!w.prefix.iter().any(|a| a == "--unshare-net"));
        assert_eq!(w.notes, vec!["allowlist not enforceable by bwrap; network allowed".to_string()]);
        let mut bad = profile("bwrap");
        bad.net = "internet".into();
        assert!(wrap(&bad, &c).unwrap_err().contains("unknown net policy"));
    }

    #[test]
    fn a_system_fs_read_set_replaces_the_whole_root_bind() {
        let dir = tmp_dir("fsread");
        let c = ctx(&dir);
        let mut prof = profile("bwrap");
        prof.fs.read = vec!["{repo.root}/.git/objects".into(), "/definitely/not/here".into()];
        let w = wrap(&prof, &c).unwrap();
        assert!(!w.prefix.windows(3).any(|t| t[0] == "--ro-bind" && t[1] == "/" && t[2] == "/"), "{:?}", w.prefix);
        assert!(w.prefix.windows(2).any(|t| t[0] == "--tmpfs" && t[1] == "/"), "an empty root comes first: {:?}", w.prefix);
        let remount = w.prefix.windows(2).position(|t| t[0] == "--remount-ro" && t[1] == "/");
        let last_bind = w.prefix.windows(3).rposition(|t| t[0] == "--ro-bind" || t[0] == "--bind");
        assert!(remount.is_some() && remount > last_bind, "the root is read-only after every bind: {:?}", w.prefix);
        assert!(w.prefix.windows(3).any(|t| t[0] == "--ro-bind" && t[1] == "/usr"), "{:?}", w.prefix);
        assert!(w.notes.iter().any(|n| n.contains("/definitely/not/here")), "{:?}", w.notes);
    }

    #[test]
    fn readonly_worktree_is_ro_bound_and_account_dirs_are_ro_last() {
        let dir = tmp_dir("ro");
        let mut c = ctx(&dir);
        let account = dir.join("acc");
        fs::create_dir_all(&account).unwrap();
        c.account_dirs = vec![account.clone()];
        let mut prof = profile("bwrap");
        prof.worktree.readonly = true;
        prof.fs.write = vec!["{worktree}".into(), "{run_dir}".into(), account.display().to_string()];
        let w = wrap(&prof, &c).unwrap();
        let wt = c.worktree.clone().unwrap().display().to_string();
        assert!(w.prefix.windows(3).any(|t| t[0] == "--ro-bind" && t[1] == wt), "{:?}", w.prefix);
        assert!(!w.prefix.windows(3).any(|t| t[0] == "--bind" && t[1] == wt), "{:?}", w.prefix);
        // The account path occurs as `--ro-bind acc acc`; its last occurrence must be that mount,
        // after every writable bind (so it wins over a writable parent or a listed write path).
        let acc = account.display().to_string();
        let last = w.prefix.iter().rposition(|a| *a == acc).unwrap();
        assert_eq!(w.prefix[last - 2], "--ro-bind", "account mount must be read-only and last: {:?}", w.prefix);
        let writable_after = w.prefix.windows(3).enumerate().any(|(i, t)| i > last - 2 && t[0] == "--bind");
        assert!(!writable_after, "{:?}", w.prefix);
        let env = w.env_allow.unwrap();
        assert!(env.contains(&"CLAUDE_CONFIG_DIR".to_string()) && env.contains(&"KADS_SESSION".to_string()), "{env:?}");
    }

    #[test]
    fn a_read_only_worktree_binds_it_and_its_git_paths_read_only_and_leaves_the_rest_alone() {
        let dir = tmp_dir("lead-ro");
        let mut c = ctx(&dir);
        let gitdir = dir.join("repo").join(".git").join("worktrees").join("wt");
        c.git_write = vec![gitdir.clone()];
        let prof = profile("bwrap");
        let worker = wrap(&prof, &c).unwrap().prefix;
        let lead = wrap_read_only_worktree(&prof, &c).unwrap().prefix;
        let wt = c.worktree.clone().unwrap().display().to_string();
        let git = gitdir.display().to_string();
        let run = c.run_dir.display().to_string();
        let has = |p: &[String], flag: &str, path: &str| p.windows(3).any(|t| t[0] == flag && t[1] == path);

        // The worker keeps the writable binds of the worktree and its git paths.
        assert!(has(&worker, "--bind", &wt) && has(&worker, "--bind", &git), "{worker:?}");
        // The lead binds both read-only, and neither writable.
        assert!(has(&lead, "--ro-bind", &wt) && has(&lead, "--ro-bind", &git), "{lead:?}");
        assert!(!has(&lead, "--bind", &wt) && !has(&lead, "--bind", &git), "{lead:?}");
        // The run directory stays writable for the lead.
        assert!(has(&lead, "--bind", &run), "{lead:?}");
        // Otherwise the argv is the same: two --bind tokens become --ro-bind, nothing else moves.
        let count = |p: &[String], flag: &str| p.iter().filter(|a| a.as_str() == flag).count();
        assert_eq!(count(&lead, "--bind") + 2, count(&worker, "--bind"), "{lead:?}\n{worker:?}");
        assert_eq!(count(&lead, "--ro-bind"), count(&worker, "--ro-bind") + 2, "{lead:?}\n{worker:?}");
        assert_eq!(lead.len(), worker.len());
        assert_eq!(lead.last().unwrap(), "--");
        assert!(lead.windows(2).any(|t| t[0] == "--chdir" && t[1] == wt), "{lead:?}");
    }

    #[test]
    fn a_read_only_worktree_is_refused_for_a_backend_that_binds_no_worktree() {
        let dir = tmp_dir("lead-ro-refused");
        let c = ctx(&dir);
        let err = wrap_read_only_worktree(&profile("haiku-exec"), &c).unwrap_err();
        assert!(err.contains("needs backend bwrap"), "{err}");
    }

    #[test]
    fn placeholders_expand_and_unresolved_ones_are_errors() {
        let dir = tmp_dir("placeholders");
        let mut c = ctx(&dir);
        assert_eq!(expand("{repo.root}/.git", &c).unwrap(), format!("{}/.git", dir.join("repo").display()));
        assert_eq!(expand("x-{unit.branch}", &c).unwrap(), "x-bugs/kads-1");
        assert!(expand("{nope}", &c).unwrap_err().contains("unknown placeholder"));
        c.worktree = None;
        assert!(expand("{worktree}", &c).unwrap_err().contains("unresolved"));
        let mut prof = profile("bwrap");
        assert!(wrap(&prof, &c).unwrap_err().contains("{worktree}"));
        prof.fs.write = vec!["{run_dir}".into()];
        assert!(wrap(&prof, &c).is_ok(), "a run with no worktree wraps when no profile path needs one");
    }

    #[test]
    fn none_needs_unsandboxed_and_says_so() {
        let dir = tmp_dir("none");
        let mut c = ctx(&dir);
        let err = wrap(&profile("none"), &c).unwrap_err();
        assert!(err.contains("unsandboxed = true"), "{err}");
        c.unsandboxed = true;
        let w = wrap(&profile("none"), &c).unwrap();
        assert!(w.prefix.is_empty());
        assert_eq!(w.notes, vec!["UNSANDBOXED".to_string()]);
    }

    #[test]
    fn haiku_exec_is_for_the_claude_adapter_only() {
        let dir = tmp_dir("haiku");
        let mut c = ctx(&dir);
        let err = wrap(&profile("haiku-exec"), &c).unwrap_err();
        assert!(err.contains("claude"), "{err}");
        c.adapter = "claude".into();
        let w = wrap(&profile("haiku-exec"), &c).unwrap();
        assert!(w.prefix.is_empty());
        assert_eq!(w.notes, vec!["write jail delegated to the haiku-exec wrapper (claude adapter only)".to_string()]);
    }

    #[test]
    fn landlock_is_refused_as_deferred_and_unknown_backends_fail() {
        let dir = tmp_dir("landlock");
        let c = ctx(&dir);
        assert_eq!(wrap(&profile("landlock"), &c).unwrap_err(), "landlock backend is deferred (D-35)");
        assert!(wrap(&profile("docker"), &c).unwrap_err().contains("unknown backend"));
    }

    #[test]
    fn env_allow_always_keeps_the_session_token() {
        let dir = tmp_dir("env");
        let c = ctx(&dir);
        let mut prof = profile("none");
        prof.env.allow = vec!["LANG".into()];
        prof.env.from_account = false;
        let mut uns = c.clone();
        uns.unsandboxed = true;
        let env = wrap(&prof, &uns).unwrap().env_allow.unwrap();
        assert_eq!(
            env,
            vec!["LANG".to_string(), "KADS_SESSION".to_string(), "KADS_HOME".to_string(), "KADS_BIN".to_string(), "KADS_NOW".to_string()]
        );
    }

    #[test]
    fn violations_come_from_denied_lines_that_name_a_path() {
        let log = "ok line\n\
            sh: 1: cannot create /home/u/repo/outside.txt: Read-only file system\n\
            sh: 2: /etc/x: Permission denied\n\
            sh: 3: plain failure with no path: Read-only file system\n\
            just some output /tmp/fine\n";
        let v = scan_violations(log);
        let paths: Vec<&str> = v.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths, vec!["/home/u/repo/outside.txt", "/etc/x"]);
        assert!(v[0].line.contains("Read-only file system"));
    }

    #[test]
    fn a_bwrap_run_under_tmp_is_refused_before_anything_is_created() {
        let dir = tmp_dir("under-tmp");
        // The worktree lies under /tmp: refused with the path named.
        let mut c = ctx(&dir);
        c.worktree = Some(PathBuf::from("/tmp/kads-refusal-probe/wt"));
        let err = wrap(&profile("bwrap"), &c).unwrap_err();
        assert_eq!(
            err,
            "path /tmp/kads-refusal-probe/wt is under /tmp, which the sandbox replaces with an empty tmpfs; move the instance/repo out of /tmp"
        );
        assert!(!c.tmp.exists(), "the refusal comes before the run directory is created");

        // The repository root and the run directory are checked the same way.
        let mut c = ctx(&dir);
        c.repo_root = PathBuf::from("/tmp/kads-refusal-probe/repo");
        assert!(wrap(&profile("bwrap"), &c).unwrap_err().contains("path /tmp/kads-refusal-probe/repo is under /tmp"));
        let mut c = ctx(&dir);
        c.run_dir = PathBuf::from("/tmp/kads-refusal-probe/run");
        c.tmp = c.run_dir.join("tmp");
        assert!(wrap(&profile("bwrap"), &c).unwrap_err().contains("path /tmp/kads-refusal-probe/run is under /tmp"));
        assert!(!Path::new("/tmp/kads-refusal-probe").exists(), "a refused run creates nothing under /tmp");

        // A path that only starts with the same letters is not under /tmp.
        assert!(check_not_under_masked_tmp(Path::new("/tmpx/wt")).is_ok());
        assert!(check_not_under_masked_tmp(Path::new("/home/u/instance")).is_ok());
        assert!(check_not_under_masked_tmp(Path::new("/tmp")).is_err());
    }
}
