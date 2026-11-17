//! The sandbox wrapper around a real subprocess (DESIGN-ROLES §9, D-41). A `command` session runs a
//! shell script; the bubblewrap tests skip, printing "skipped: bwrap unavailable", when the box cannot
//! create the namespaces. Nothing here opens a network connection: the network test only reads
//! `/proc/net/dev` inside the namespace.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use kads_adapters::sandbox::{bwrap_check, scan_violations, wrap, SandboxCtx};
use kads_adapters::{run, AccountSpec, CancelToken, Caps, Outcome, ScriptAdapter, SessionRequest};
use kads_core::config::sandboxes::{EnvSpec, FsSpec, Limits, Sandbox, WorktreeSpec};
use kads_core::model::LaneRole;

/// Whether bubblewrap works here. Prints the skip line when it does not.
fn bwrap_available(test: &str) -> bool {
    match bwrap_check() {
        Ok(()) => true,
        Err(e) => {
            println!("skipped: bwrap unavailable ({test}): {e}");
            false
        }
    }
}

/// A fresh directory under the cargo target tmp directory.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sandbox-adapter").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn profile(name: &str, backend: &str, net: &str, write: &[&str]) -> Sandbox {
    Sandbox {
        name: name.into(),
        backend: backend.into(),
        worktree: WorktreeSpec::default(),
        fs: FsSpec { read: vec![], write: write.iter().map(|s| s.to_string()).collect() },
        net: net.into(),
        env: EnvSpec { allow: vec!["PATH".into(), "HOME".into(), "LANG".into()], from_account: true },
        limits: Limits::default(),
        note: String::new(),
    }
}

fn sctx(run_dir: &Path, worktree: &Path, repo: &Path, accounts: Vec<PathBuf>, unsandboxed: bool) -> SandboxCtx {
    SandboxCtx {
        worktree: Some(worktree.to_path_buf()),
        run_dir: run_dir.to_path_buf(),
        tmp: run_dir.join("tmp"),
        repo_root: repo.to_path_buf(),
        instance: run_dir.parent().unwrap().to_path_buf(),
        account_dirs: accounts,
        unit_branch: "bugs/kads-probe".into(),
        adapter: "command".into(),
        unsandboxed,
        git_write: Vec::new(),
        extra_ro: Vec::new(),
    }
}

/// A git command in `cwd`, asserting success. Local only.
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").current_dir(cwd).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository with one commit on `main`, and a linked worktree of it on `branch` at `wt`.
fn linked_worktree(dir: &Path, branch: &str) -> (PathBuf, PathBuf) {
    let repo = dir.join("repo");
    let wt = dir.join("wt");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["worktree", "add", "-q", "-b", branch, wt.to_str().unwrap(), "main"]);
    (repo, wt)
}

/// A `command` session running `script` with `sh -c`, cwd at `cwd`, wrapped by `prefix`.
fn session(run_dir: &Path, cwd: &Path, script: &str, env: BTreeMap<String, String>, prefix: Vec<String>, env_allow: Option<Vec<String>>, account: Option<AccountSpec>) -> SessionRequest {
    SessionRequest {
        unit: "u".into(),
        lane: "lane".into(),
        role: LaneRole::Fix,
        purpose: "probe".into(),
        model: "command".into(),
        effort: None,
        prompt: String::new(),
        cwd: cwd.to_path_buf(),
        run_dir: run_dir.to_path_buf(),
        write: true,
        resume: None,
        account,
        caps: Caps::default(),
        env,
        command: vec!["sh".into(), "-c".into(), script.into()],
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: prefix,
        env_allow,
        duet: None,
    }
}

fn log_text(run_dir: &Path) -> String {
    fs::read_to_string(run_dir.join("session.log")).unwrap_or_default()
}

#[test]
fn the_prefix_wraps_the_command_and_the_env_allowlist_drops_a_variable() {
    // No bubblewrap needed: a plain prefix and the environment filter.
    let dir = scratch("prefix-env");
    let run_dir = dir.join("run");
    let mut env = BTreeMap::new();
    env.insert("KT_SECRET".to_string(), "s3cr3t".to_string());
    let script = "echo \"PREFIX=${KT_PREFIX-unset}\"; echo \"SECRET=${KT_SECRET-unset}\"";

    // Control: nothing filtered, so the caller's variable reaches the child.
    let open = session(&run_dir, &dir, script, env.clone(), vec!["env".into(), "KT_PREFIX=yes".into()], None, None);
    let r = run(&ScriptAdapter, &open, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 });
    let log = log_text(&run_dir);
    assert!(log.contains("PREFIX=yes"), "prefix must wrap the command: {log}");
    assert!(log.contains("SECRET=s3cr3t"), "unfiltered env keeps the variable: {log}");

    // With the allowlist: the variable is dropped, PATH and the session token are kept.
    let mut prof = profile("plain", "none", "deny", &[]);
    prof.env.allow = vec!["PATH".into()];
    prof.env.from_account = false;
    let mut c = sctx(&run_dir, &dir, &dir, vec![], true);
    c.unsandboxed = true;
    let wrapper = wrap(&prof, &c).unwrap();
    assert_eq!(
        wrapper.env_allow,
        Some(["PATH", "KADS_SESSION", "KADS_HOME", "KADS_BIN", "KADS_NOW"].iter().map(|s| s.to_string()).collect())
    );
    let mut env2 = env.clone();
    env2.insert("KADS_SESSION".to_string(), "tok".to_string());
    let filtered = session(&run_dir, &dir, script, env2, vec![], wrapper.env_allow.clone(), None);
    let r = run(&ScriptAdapter, &filtered, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 });
    let log = log_text(&run_dir);
    assert!(log.contains("SECRET=unset"), "env_allow must drop the parent variable: {log}");
}

#[test]
fn a_bwrap_session_writes_its_worktree_and_is_refused_outside_it_and_in_home() {
    if !bwrap_available("worktree writes") {
        return;
    }
    let dir = scratch("bwrap-writes");
    let repo = dir.join("repo");
    let wt = dir.join("wt");
    let run_dir = dir.join("run");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&wt).unwrap();
    let home = std::env::var("HOME").unwrap_or_else(|_| "/nonexistent-home".into());
    let home_probe = format!("{home}/.kads-adapter-probe-{}", std::process::id());

    let prof = profile("worktree-rw", "bwrap", "deny", &["{worktree}", "{run_dir}", "{tmp}"]);
    let c = sctx(&run_dir, &wt, &repo, vec![], false);
    let wrapper = wrap(&prof, &c).unwrap();
    assert!(wrapper.prefix.iter().any(|a| a == "--unshare-net"), "{:?}", wrapper.prefix);

    // The paths are spelled into the script: the environment allowlist would drop variables.
    let script = format!(
        "printf inside > '{wt}/ok.txt' && echo INSIDE_OK; \
         printf outside > '{repo}/outside.txt'; echo OUTSIDE_RC=$?; \
         printf home > '{home_probe}'; echo HOME_RC=$?; true",
        wt = wt.display(),
        repo = repo.display(),
    );
    let req = session(&run_dir, &wt, &script, BTreeMap::new(), wrapper.prefix.clone(), wrapper.env_allow.clone(), None);
    let r = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 }, "{}", log_text(&run_dir));

    assert_eq!(fs::read_to_string(wt.join("ok.txt")).unwrap(), "inside", "the worktree is writable");
    assert!(!repo.join("outside.txt").exists(), "the repository outside the worktree is read-only");
    assert!(!Path::new(&home_probe).exists(), "$HOME is read-only");

    let log = log_text(&run_dir);
    assert!(log.contains("INSIDE_OK"), "{log}");
    assert!(!log.contains("OUTSIDE_RC=0") && !log.contains("HOME_RC=0"), "{log}");
    let violations = scan_violations(&log);
    let paths: Vec<&str> = violations.iter().map(|v| v.path.as_str()).collect();
    assert!(
        paths.iter().any(|p| p.ends_with("/repo/outside.txt")),
        "the refused repository write is a recorded violation: {paths:?}\n{log}"
    );
    assert!(
        paths.iter().any(|p| p.starts_with(&home)),
        "the refused $HOME write is a recorded violation: {paths:?}\n{log}"
    );
}

#[test]
fn a_bwrap_session_commits_from_a_linked_worktree_and_git_config_stays_read_only() {
    if !bwrap_available("git commit") {
        return;
    }
    let dir = scratch("bwrap-commit");
    let run_dir = dir.join("run");
    let branch = "bugs/kads-commit-probe";
    let (repo, wt) = linked_worktree(&dir, branch);
    let common = fs::canonicalize(repo.join(".git")).unwrap();
    let config_before = fs::read_to_string(common.join("config")).unwrap();

    // A restricted root: fs.read is a system set, so the repository is visible only through the git binds.
    let mut prof = profile("worktree-rw-git", "bwrap", "deny", &["{worktree}", "{run_dir}", "{tmp}"]);
    prof.fs.read = vec!["/usr".into(), "/etc".into()];
    let mut c = sctx(&run_dir, &wt, &repo, vec![], false);
    c.git_write = kads_adapters::sandbox::git_write_paths(&wt);
    assert!(!c.git_write.is_empty(), "a linked worktree has git paths");
    let wrapper = wrap(&prof, &c).unwrap();

    let script = format!(
        "printf probe > probe.txt && git add -A && git -c user.name=t -c user.email=t@t commit -q -m 'jail commit'; echo COMMIT_RC=$?; \
         printf tamper >> '{config}'; echo CONFIG_RC=$?; true",
        config = common.join("config").display(),
    );
    let req = session(&run_dir, &wt, &script, BTreeMap::new(), wrapper.prefix.clone(), wrapper.env_allow.clone(), None);
    let r = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 }, "{}", log_text(&run_dir));

    let log = log_text(&run_dir);
    assert!(log.contains("COMMIT_RC=0"), "the commit succeeds inside the jail: {log}");
    assert!(!log.contains("CONFIG_RC=0"), "the common config is read-only: {log}");
    assert_eq!(fs::read_to_string(common.join("config")).unwrap(), config_before, "config is unchanged");
    let subjects = git(&repo, &["log", "--format=%s", branch]);
    assert!(subjects.lines().next() == Some("jail commit"), "the commit is on the branch: {subjects}");
}

#[test]
fn a_restricted_profile_runs_the_kads_binary_only_when_extra_ro_has_it() {
    if !bwrap_available("kads binary") {
        return;
    }
    let dir = scratch("bwrap-kads-bin");
    let run_dir = dir.join("run");
    let wt = dir.join("wt");
    let repo = dir.join("repo");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&repo).unwrap();
    // A stand-in for the kads binary: a copy of `true` under the target directory, outside the system set.
    let bin = dir.join("bin").join("kads");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::copy("/usr/bin/true", &bin).unwrap();
    let script = format!("'{}' --help; echo KADS_RC=$?; true", bin.display());

    let mut prof = profile("restricted", "bwrap", "deny", &["{worktree}", "{run_dir}", "{tmp}"]);
    prof.fs.read = vec!["/usr".into()];

    // Control: without extra_ro the binary is not visible inside the restricted root.
    let c = sctx(&run_dir, &wt, &repo, vec![], false);
    let wrapper = wrap(&prof, &c).unwrap();
    let req = session(&run_dir, &wt, &script, BTreeMap::new(), wrapper.prefix.clone(), wrapper.env_allow.clone(), None);
    run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert!(!log_text(&run_dir).contains("KADS_RC=0"), "{}", log_text(&run_dir));

    // With extra_ro: the session starts the binary.
    let mut c = sctx(&run_dir, &wt, &repo, vec![], false);
    c.extra_ro = vec![bin.clone()];
    let wrapper = wrap(&prof, &c).unwrap();
    let req = session(&run_dir, &wt, &script, BTreeMap::new(), wrapper.prefix.clone(), wrapper.env_allow.clone(), None);
    let r = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 }, "{}", log_text(&run_dir));
    assert!(log_text(&run_dir).contains("KADS_RC=0"), "{}", log_text(&run_dir));
}

#[test]
fn a_bwrap_session_has_only_the_loopback_interface_when_net_is_deny() {
    if !bwrap_available("network namespace") {
        return;
    }
    let dir = scratch("bwrap-net");
    let run_dir = dir.join("run");
    let wt = dir.join("wt");
    let repo = dir.join("repo");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&repo).unwrap();
    let prof = profile("no-net", "bwrap", "deny", &["{worktree}", "{run_dir}", "{tmp}"]);
    let wrapper = wrap(&prof, &sctx(&run_dir, &wt, &repo, vec![], false)).unwrap();
    let req = session(&run_dir, &wt, "cat /proc/net/dev; true", BTreeMap::new(), wrapper.prefix.clone(), wrapper.env_allow.clone(), None);
    let r = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 });
    let names: Vec<String> = log_text(&run_dir)
        .lines()
        .filter_map(|l| l.split_once(':').map(|(n, _)| n.trim().to_string()))
        .filter(|n| !n.is_empty() && !n.contains(' ') && !n.contains('|'))
        .collect();
    assert!(!names.is_empty(), "the interface table was read");
    assert!(names.iter().all(|n| n == "lo"), "only lo may be visible with net = deny: {names:?}");
}

#[test]
fn a_bwrap_session_cannot_write_its_account_directory() {
    if !bwrap_available("credentials") {
        return;
    }
    let dir = scratch("bwrap-account");
    let run_dir = dir.join("run");
    let wt = dir.join("wt");
    let repo = dir.join("repo");
    let account_dir = dir.join("acc");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&account_dir).unwrap();
    fs::write(account_dir.join(".credentials.json"), "{}").unwrap();
    // The profile lists the account directory as writable on purpose: the read-only mount must win.
    let acc = account_dir.display().to_string();
    let prof = profile("creds", "bwrap", "deny", &["{worktree}", "{run_dir}", "{tmp}", &acc]);
    let wrapper = wrap(&prof, &sctx(&run_dir, &wt, &repo, vec![account_dir.clone()], false)).unwrap();
    let account = AccountSpec {
        name: "acct".into(),
        config_dir: account_dir.clone(),
        allow_default_dir: true,
        check_config_dir: true,
        identity_command: vec![],
        expect_identity: String::new(),
    };
    let script = "printf x > \"$CLAUDE_CONFIG_DIR/probe-token\"; echo ACC_RC=$?; \
                  echo \"KEPT=$(cat \"$CLAUDE_CONFIG_DIR/.credentials.json\")\"; true";
    let req = session(&run_dir, &wt, script, BTreeMap::new(), wrapper.prefix.clone(), wrapper.env_allow.clone(), Some(account));
    let r = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 }, "{}", log_text(&run_dir));
    assert!(!account_dir.join("probe-token").exists(), "the account directory is read-only");
    let log = log_text(&run_dir);
    assert!(!log.contains("ACC_RC=0"), "{log}");
    assert!(log.contains("KEPT={}"), "the credentials stay readable: {log}");
}

#[test]
fn a_haiku_exec_profile_is_refused_for_a_non_claude_adapter() {
    let dir = scratch("haiku-refused");
    let mut c = sctx(&dir.join("run"), &dir, &dir, vec![], false);
    c.adapter = "opencode".into();
    let err = wrap(&profile("h", "haiku-exec", "deny", &[]), &c).unwrap_err();
    assert!(err.contains("claude"), "{err}");
    let bogus = wrap(&profile("l", "landlock", "deny", &[]), &c).unwrap_err();
    assert_eq!(bogus, "landlock backend is deferred (D-35)");
}

#[test]
fn from_account_false_keeps_the_account_variables_out_of_the_env() {
    // A profile that does not mount the account keeps CLAUDE_CONFIG_DIR out of the allowlist.
    let dir = scratch("no-account-env");
    let mut prof = profile("p", "none", "deny", &[]);
    prof.env.from_account = false;
    let mut c = sctx(&dir.join("run"), &dir, &dir, vec![dir.join("acc")], true);
    c.unsandboxed = true;
    let allow = wrap(&prof, &c).unwrap().env_allow.unwrap();
    assert!(!allow.iter().any(|k| k == "CLAUDE_CONFIG_DIR"), "{allow:?}");
    assert!(allow.iter().any(|k| k == "KADS_SESSION"));
}
