//! Git subprocess safety for unit worktrees (D-161).
//!
//! Unit worktrees live under a directory that may itself be a git repository holding someone's
//! uncommitted work. A worktree directory that lost its `.git` (a crash, a full disk) makes git walk
//! up to that parent repository, and a `git stash push -u` there once stashed 14,234 of the owner's
//! files (2026-11-24). Two guards, used by every git wrapper KADS has:
//!
//! * [`assert_worktree_root`]: before a mutating git command, the directory must hold `.git` and be
//!   its own top level. On mismatch the command is refused and never runs.
//! * [`ceiling_env`]: every git subprocess run in a directory gets `GIT_CEILING_DIRECTORIES` set to
//!   that directory's parent, so repository discovery can never climb out of it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Subcommands that change the tree, the index, the stash or refs. A command whose first
/// non-option word is one of these is guarded by [`assert_worktree_root`].
const MUTATING: &[&str] = &[
    "add", "am", "apply", "branch", "checkout", "checkout-index", "cherry-pick", "clean", "commit", "gc", "merge",
    "mv", "prune", "pull", "read-tree", "rebase", "reset", "restore", "revert", "rm", "stash", "switch", "tag",
    "update-index", "update-ref", "worktree",
];

/// The subcommand of a git argument list: the first word after any leading global options
/// (`-c key=value`, `-C dir`, `--no-pager`, ...).
pub fn git_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        match a {
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            _ if a.starts_with('-') => i += 1,
            _ => return Some(a),
        }
    }
    None
}

/// Whether `args` is a git command that writes (see [`MUTATING`]). `worktree list` and
/// `stash list`/`stash show` only read.
pub fn git_mutates(args: &[&str]) -> bool {
    let Some(sub) = git_subcommand(args) else { return false };
    if !MUTATING.contains(&sub) {
        return false;
    }
    let pos = args.iter().position(|a| *a == sub).unwrap_or(0);
    let next = args.get(pos + 1).copied().unwrap_or("");
    match sub {
        "worktree" => next != "list",
        "stash" => !matches!(next, "list" | "show"),
        "branch" => !args[pos + 1..].iter().any(|a| matches!(*a, "--show-current" | "--list" | "--contains" | "--merged")),
        _ => true,
    }
}

/// `dir` canonicalised, or `dir` itself when it cannot be (it does not exist).
fn canonical(dir: &Path) -> PathBuf {
    fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// `GIT_CEILING_DIRECTORIES` for a git subprocess run in `dir`: the canonical parent of `dir`, so
/// git looks for a repository in `dir` and never above it. Empty when `dir` has no parent.
pub fn ceiling_env(dir: &Path) -> Vec<(String, String)> {
    let abs = canonical(dir);
    match abs.parent() {
        Some(parent) if parent != Path::new("") => {
            vec![("GIT_CEILING_DIRECTORIES".to_string(), parent.to_string_lossy().into_owned())]
        }
        _ => Vec::new(),
    }
}

/// Why `dir` is not a git worktree root, or None when it is: `<dir>/.git` exists (a directory for
/// the main checkout, a file for a linked worktree) and `git rev-parse --show-toplevel`, run in
/// `dir` with discovery fenced at its parent, canonicalises to `dir`.
pub fn worktree_root_problem(dir: &Path) -> Option<String> {
    if !dir.is_dir() {
        return Some(format!("{} is not a directory", dir.display()));
    }
    if !dir.join(".git").exists() {
        return Some(format!("{} has no .git", dir.display()));
    }
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .envs(ceiling_env(dir))
        .stdin(Stdio::null())
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => return Some(format!("cannot run git rev-parse in {}: {e}", dir.display())),
    };
    if !out.status.success() {
        return Some(format!(
            "git rev-parse --show-toplevel failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let top = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let (top, here) = (canonical(&top), canonical(dir));
    (top != here).then(|| format!("{} is not a worktree root (git top level is {})", here.display(), top.display()))
}

/// Ok when `dir` is a git worktree root (see [`worktree_root_problem`]); else an error naming the
/// problem. Every mutating git command on a worktree is preceded by this check.
pub fn assert_worktree_root(dir: &Path) -> Result<(), String> {
    match worktree_root_problem(dir) {
        None => Ok(()),
        Some(p) => Err(format!("refusing to run git here: {p}")),
    }
}

/// The guard for a git wrapper about to run `args` in `cwd`: a mutating command needs `cwd` to be a
/// worktree root. Returns the refusal text when it is not.
pub fn guard(cwd: &Path, args: &[&str]) -> Result<(), String> {
    if git_mutates(args) {
        assert_worktree_root(cwd).map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subcommand_skips_global_options() {
        assert_eq!(git_subcommand(&["-c", "user.name=x", "-c", "a=b", "merge", "--no-edit"]), Some("merge"));
        assert_eq!(git_subcommand(&["--no-pager", "log"]), Some("log"));
        assert_eq!(git_subcommand(&[]), None);
    }

    #[test]
    fn mutating_commands_are_recognised() {
        assert!(git_mutates(&["stash", "push", "-u", "-m", "kads-pre"]));
        assert!(git_mutates(&["stash"]));
        assert!(!git_mutates(&["stash", "list"]));
        assert!(git_mutates(&["-c", "user.name=kads-fix", "merge", "--no-edit", "base"]));
        assert!(git_mutates(&["worktree", "add", "x", "b"]));
        assert!(!git_mutates(&["worktree", "list", "--porcelain"]));
        assert!(!git_mutates(&["branch", "--show-current"]));
        assert!(!git_mutates(&["status", "--porcelain"]));
        assert!(!git_mutates(&["rev-parse", "HEAD"]));
        assert!(git_mutates(&["reset", "--hard"]));
        assert!(git_mutates(&["clean", "-fdx"]));
    }
}
