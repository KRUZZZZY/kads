//! The repair checks' jail (D-58, D-64): the argv a check runs under a sandbox profile. These tests
//! build the bwrap prefix and the shell line and inspect them; nothing here executes bwrap.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use kads_core::config::repo::RepairCfg;
use kads_core::config::sandboxes::{EnvSpec, FsSpec, Limits, Sandbox, WorktreeSpec};
use kads_train::repair::{self, CheckSite};

fn profile(net: &str) -> Sandbox {
    Sandbox {
        name: "worktree-rw".into(),
        backend: "bwrap".into(),
        worktree: WorktreeSpec::default(),
        fs: FsSpec {
            read: vec!["/usr".into()],
            write: vec!["{worktree}".into(), "{run_dir}".into(), "{tmp}".into()],
        },
        net: net.into(),
        env: EnvSpec { allow: vec!["PATH".into(), "HOME".into()], from_account: false },
        limits: Limits::default(),
        note: String::new(),
    }
}

/// A repair fixture: the worktree, its build tests directory, the instance home and the logs.
struct Dirs {
    _dir: tempfile::TempDir,
    wt: std::path::PathBuf,
    repo: std::path::PathBuf,
    instance: std::path::PathBuf,
    logs: std::path::PathBuf,
}

fn dirs() -> Dirs {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("wt");
    let repo = dir.path().join("repo");
    let instance = dir.path().join("home");
    let logs = instance.join("state").join("runs").join("repairs");
    fs::create_dir_all(wt.join("build").join("tests")).unwrap();
    fs::create_dir_all(&repo).unwrap();
    Dirs { _dir: dir, wt, repo, instance, logs }
}

fn site(d: &Dirs) -> CheckSite<'_> {
    CheckSite { wt: &d.wt, repo: &d.repo, instance: &d.instance, logs: &d.logs }
}

/// The POSIX quoting the runner applies to one word (the same rule as `shell_join`).
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn cfg() -> RepairCfg {
    RepairCfg {
        enabled: true,
        sandbox: "worktree-rw".into(),
        env: BTreeMap::from([("QT_QPA_PLATFORM".to_string(), "offscreen".to_string())]),
        ..RepairCfg::default()
    }
}

#[test]
fn a_check_is_wrapped_with_the_worktree_as_the_only_writable_tree() {
    let d = dirs();
    let runner = repair::jailed_runner(&cfg(), &profile("deny"), site(&d)).unwrap();
    let wt = d.wt.display().to_string();

    assert_eq!(runner.prefix.first().map(String::as_str), Some("bwrap"), "{:?}", runner.prefix);
    assert_eq!(runner.prefix.last().map(String::as_str), Some("--"), "{:?}", runner.prefix);
    // The worktree is bound read-write, and bwrap starts there.
    let bind = runner.prefix.windows(3).any(|w| w[0] == "--bind" && w[1] == wt && w[2] == wt);
    assert!(bind, "worktree not bound writable: {:?}", runner.prefix);
    let chdir = runner.prefix.windows(2).any(|w| w[0] == "--chdir" && w[1] == wt);
    assert!(chdir, "bwrap chdir is not the worktree: {:?}", runner.prefix);
    // The run and temp directories are writable too; the instance home is not bound writable.
    let logs = d.logs.display().to_string();
    assert!(runner.prefix.windows(3).any(|w| w[0] == "--bind" && w[1] == logs), "{:?}", runner.prefix);
    let home = d.instance.display().to_string();
    assert!(!runner.prefix.windows(3).any(|w| w[0] == "--bind" && w[1] == home), "{:?}", runner.prefix);
}

#[test]
fn the_network_follows_the_profile() {
    let d = dirs();
    let denied = repair::jailed_runner(&cfg(), &profile("deny"), site(&d)).unwrap();
    assert!(denied.prefix.iter().any(|w| w == "--unshare-net"), "{:?}", denied.prefix);
    let open = repair::jailed_runner(&cfg(), &profile("allow"), site(&d)).unwrap();
    assert!(!open.prefix.iter().any(|w| w == "--unshare-net"), "{:?}", open.prefix);
}

#[test]
fn the_command_line_runs_the_argv_in_the_check_directory_under_a_cleared_environment() {
    let d = dirs();
    let runner = repair::jailed_runner(&cfg(), &profile("deny"), site(&d)).unwrap();
    let argv: Vec<String> = ["ctest", "-R", "^Fix's$", "-j1"].iter().map(|s| s.to_string()).collect();
    let cwd = d.wt.join("build").join("tests");
    let line = runner.command_line(&argv, &cwd);

    let tmp = d.logs.join("tmp").display().to_string();
    assert!(line.starts_with(&format!("{} {} ", quote("env"), quote("-i"))), "{line}");
    assert!(line.contains(&quote(&format!("TMPDIR={tmp}"))), "{line}");
    assert!(line.contains(&quote("QT_QPA_PLATFORM=offscreen")), "{line}");
    assert!(line.contains(&quote("GIT_CONFIG_COUNT=2")), "no-push variables missing: {line}");
    // The inner command: cd into the check directory, then the argv, each word quoted.
    let inner = format!("cd {} && {}", quote(&cwd.display().to_string()), argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
    assert!(line.ends_with(&format!(" {} {} {}", quote("sh"), quote("-c"), quote(&inner))), "{line}");
}

#[test]
fn only_the_allowlist_and_the_repair_values_reach_the_check() {
    let d = dirs();
    let runner = repair::jailed_runner(&cfg(), &profile("deny"), site(&d)).unwrap();
    // Host variables pass only as filter_env keeps them: the profile's names, PATH and HOME, the KADS
    // plumbing, and the no-push set. The repair values and TMPDIR are added on top.
    let kept = [
        "PATH",
        "HOME",
        "KADS_SESSION",
        "KADS_HOME",
        "KADS_BIN",
        "KADS_NOW",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_CONFIG_KEY_1",
        "GIT_CONFIG_VALUE_1",
        "QT_QPA_PLATFORM",
        "TMPDIR",
    ];
    for key in runner.env.keys() {
        assert!(kept.contains(&key.as_str()), "unexpected variable {key} reached the check");
    }
    assert_eq!(runner.env.get("QT_QPA_PLATFORM").map(String::as_str), Some("offscreen"));
    assert!(!runner.env.contains_key("LMMS_PLUGIN_DIR"));
}

#[test]
fn an_unnamed_profile_is_the_unjailed_default_and_an_unknown_one_is_refused() {
    let d = dirs();
    // Unset: no profile is looked up, so an empty list is fine (the D-58 unjailed runner).
    assert!(repair::check_runner(&RepairCfg::default(), &[], site(&d)).is_ok());
    // Set but absent from sandboxes.toml: refused, nothing runs.
    let missing = RepairCfg { sandbox: "nope".into(), ..RepairCfg::default() };
    let err = repair::check_runner(&missing, &[profile("deny")], site(&d)).err().expect("refused");
    assert!(format!("{err:#}").contains("is not a profile"), "{err:#}");
    // Set and present: the jailed runner.
    assert!(repair::check_runner(&cfg(), &[profile("deny")], site(&d)).is_ok());
}

#[test]
fn building_the_jail_writes_no_worktree_file_and_creates_only_the_run_directories() {
    let d = dirs();
    let before: Vec<_> = fs::read_dir(&d.wt).unwrap().flatten().map(|e| e.file_name()).collect();
    repair::jailed_runner(&cfg(), &profile("deny"), site(&d)).unwrap();
    let after: Vec<_> = fs::read_dir(&d.wt).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(before.len(), after.len(), "the worktree gained entries");
    assert!(Path::new(&d.logs.join("tmp")).is_dir(), "the temp directory was not created");
}
