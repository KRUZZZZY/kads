//! Verified train repairs (D-58), ported from `qwen/test_train_sol_repairs.py`. Test names are the
//! Python names in snake_case. Git runs on a throwaway repository (the `git` binary). Verification
//! commands go through a table-driven [`Fake`] runner, as the Python tests mock `verify_repair`
//! and `subprocess`, except where a test needs the real `ctest`.

use chrono::{TimeZone, Utc};
use kads_core::config::repo::RepairCfg;
use kads_store::{RepairRecord, Store, REPAIR_PENDING, REPAIR_PROMOTED, REPAIR_SUPERSEDED};
use kads_train::repair::{self, Attempt, Check, Job, Runner, Spec};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// The config the Python constants give (train_sol.py), with a trees dir under the fixture.
fn py_cfg(trees: &Path) -> RepairCfg {
    RepairCfg {
        enabled: true,
        build_jobs: 12,
        gate_checks: vec!["tests/no-upstream-regression-gate.sh".into(), "tests/evidence-gate.sh".into()],
        allowed_gates: vec![
            "tests/no-upstream-regression-gate.sh".into(),
            "tests/evidence-gate.sh".into(),
            "tests/fork-sources-gate.sh".into(),
            "tests/no-tautology-gate.sh".into(),
            "tests/unregistered-tests-gate.sh".into(),
        ],
        metadata_files: vec![
            "tests/upstream-modifications.txt".into(),
            "tests/fork-sources.txt".into(),
            "tests/evidence-gate-exempt.txt".into(),
            "tests/all-sources.txt".into(),
        ],
        trees_dir: trees.display().to_string(),
        ..RepairCfg::default()
    }
}

/// Records every argv it is asked to run. Return codes come from `rcs` in order, then `default`.
struct Fake {
    rcs: RefCell<VecDeque<i32>>,
    default: i32,
    calls: RefCell<Vec<Vec<String>>>,
}

impl Fake {
    fn ok() -> Fake {
        Fake { rcs: RefCell::new(VecDeque::new()), default: 0, calls: RefCell::new(Vec::new()) }
    }
    fn failing() -> Fake {
        Fake { rcs: RefCell::new(VecDeque::new()), default: 1, calls: RefCell::new(Vec::new()) }
    }
    fn with_rcs(rcs: &[i32]) -> Fake {
        Fake { rcs: RefCell::new(rcs.iter().copied().collect()), default: 0, calls: RefCell::new(Vec::new()) }
    }
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.borrow().clone()
    }
}

impl Runner for Fake {
    fn run(&self, argv: &[String], _cwd: &Path, _log: &Path) -> i32 {
        self.calls.borrow_mut().push(argv.to_vec());
        self.rcs.borrow_mut().pop_front().unwrap_or(self.default)
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn now() -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000, 0).unwrap()
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

struct Env {
    _dir: TempDir,
    repo: PathBuf,
    logs: PathBuf,
    store: Store,
    cfg: RepairCfg,
    base: String,
    source: String,
    job: Job,
}

/// setUp: `base` holds tests/upstream-modifications.txt; `failed` adds one feature on top. The
/// repository is the repair worktree, as in the Python tests.
fn setup() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("tree");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "base"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    write(&repo.join("tests/upstream-modifications.txt"), "baseline\n");
    git(&repo, &["add", "tests/upstream-modifications.txt"]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-qb", "failed"]);
    write(&repo.join("failed-candidate-only.txt"), "feature from the failed train\n");
    git(&repo, &["add", "failed-candidate-only.txt"]);
    git(&repo, &["commit", "-qm", "failed feature"]);
    let source = git(&repo, &["rev-parse", "HEAD"]);
    let logs = dir.path().join("runs");
    let cfg = py_cfg(&dir.path().join("repairs"));
    Env {
        store: Store::open_in_memory().unwrap(),
        _dir: dir,
        repo,
        logs,
        cfg,
        base,
        source,
        job: Job { base: "base".into(), train: "failed".into() },
    }
}

fn repair_json() -> Value {
    json!({"summary": "declare vendor source", "checks": []})
}

/// Appends the Python test's declaration (`vendor.c`) and queues it with verification passing.
fn queue_ok(e: &mut Env) -> RepairRecord {
    let p = e.repo.join("tests/upstream-modifications.txt");
    let text = fs::read_to_string(&p).unwrap();
    write(&p, &format!("{text}vendor.c\tprovenance\n"));
    queue_with(e, &repair_json(), &Fake::ok()).unwrap()
}

fn queue_with(e: &mut Env, spec: &Value, runner: &Fake) -> anyhow::Result<RepairRecord> {
    let at = Attempt { job: &e.job, wt: &e.repo, source_head: &e.source, logs: &e.logs };
    repair::queue(&mut e.store, &e.cfg, runner, at, spec, now())
}

fn status_clean(repo: &Path) -> String {
    git(repo, &["status", "--porcelain"])
}

#[test]
fn verified_repair_is_preserved_and_queued() {
    let mut e = setup();
    let row = queue_ok(&mut e);
    assert_eq!(row.base, e.base);
    assert_eq!(row.source_head, e.source);
    assert_eq!(git(&e.repo, &["rev-parse", &format!("{}^", row.commit)]), e.source);
    assert_eq!(
        git(&e.repo, &["diff-tree", "--no-commit-id", "--name-only", "-r", &row.commit]),
        "tests/upstream-modifications.txt"
    );
    let stored = e.store.repair(&row.id).unwrap().unwrap();
    assert_eq!(stored.status, REPAIR_PENDING);
    assert_eq!(status_clean(&e.repo), "");
}

#[test]
fn next_train_gets_only_repair_not_failed_candidate() {
    let mut e = setup();
    let row = queue_ok(&mut e);
    git(&e.repo, &["checkout", "-qb", "next", "base"]);
    write(&e.repo.join("new-selection.txt"), "new selected feature\n");
    git(&e.repo, &["add", "new-selection.txt"]);
    git(&e.repo, &["commit", "-qm", "new selection"]);
    let pending = repair::pending_for(&e.store, &e.base).unwrap();
    assert_eq!(pending.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), vec![row.id.clone()]);
    let applied = repair::apply(&e.repo, "next", &pending).unwrap();
    assert_eq!(applied, vec![row.id]);
    assert!(fs::read_to_string(e.repo.join("tests/upstream-modifications.txt")).unwrap().contains("vendor.c"));
    assert!(!e.repo.join("failed-candidate-only.txt").exists());
    assert!(e.repo.join("new-selection.txt").exists());
}

#[test]
fn failed_verification_does_not_queue_and_keeps_work() {
    let mut e = setup();
    let p = e.repo.join("tests/upstream-modifications.txt");
    write(&p, "repair\n");
    let err = queue_with(&mut e, &repair_json(), &Fake::failing()).unwrap_err();
    assert!(format!("{err:#}").contains("verification failed"), "{err:#}");
    assert!(e.store.repairs(None).unwrap().is_empty());
    assert_eq!(fs::read_to_string(&p).unwrap(), "repair\n");
    assert_ne!(git(&e.repo, &["rev-parse", "HEAD"]), e.source);
}

#[test]
fn source_change_requires_targeted_ctest() {
    let e = setup();
    let runner = Fake::ok();
    let spec = Spec { summary: "fix".into(), checks: vec![], supersedes: vec![] };
    let logs = e.logs.clone();
    let err = repair::verify(&e.cfg, &runner, &e.repo, &spec, &["src/core/Fix.cpp".into()], &logs).unwrap_err();
    assert!(format!("{err:#}").contains("targeted ctest"), "{err:#}");
    assert!(runner.calls().is_empty(), "nothing runs before the refusal");
}

#[test]
fn zero_test_matches_are_an_error() {
    let e = setup();
    let (argv, cwd) = repair::ctest_command(&e.cfg, &e.repo, "^RealTest$");
    assert!(argv.iter().any(|a| a == "--no-tests=error"));
    assert_eq!(cwd, e.repo.join("build/tests"));
    assert!(argv.iter().any(|a| a == "-j1"));
}

#[test]
fn command_is_structured_and_cannot_be_shell_text() {
    let e = setup();
    let shell = json!({"kind": "shell", "command": "touch /tmp/unchecked"});
    let empty = json!({"kind": "ctest", "regex": ""});
    let unknown_gate = json!({"kind": "gate", "script": "/tmp/unchecked.sh"});
    assert!(repair::parse_check(&shell, &e.cfg).is_err());
    assert!(repair::parse_check(&empty, &e.cfg).is_err());
    assert!(repair::parse_check(&unknown_gate, &e.cfg).is_err());
    // A registered gate and a targeted ctest are accepted.
    assert_eq!(
        repair::parse_check(&json!({"kind": "gate", "script": "tests/evidence-gate.sh"}), &e.cfg).unwrap(),
        Check::Gate { script: "tests/evidence-gate.sh".into() }
    );
    assert!(repair::parse_check(&json!({"kind": "ctest", "regex": "^X$", "targets": ["X"]}), &e.cfg).is_ok());
}

#[test]
fn existing_declarations_supported_but_gate_rules_not_rewritten() {
    let mut e = setup();
    write(&e.repo.join("tests/example-gate.sh"), "exit 0\n");
    let err = queue_with(&mut e, &repair_json(), &Fake::ok()).unwrap_err();
    assert!(format!("{err:#}").contains("gate enforcement"), "{err:#}");
    assert!(e.store.repairs(None).unwrap().is_empty());
}

#[test]
fn conflicting_repair_aborts_cleanly_and_is_retained() {
    let mut e = setup();
    let row = queue_ok(&mut e);
    git(&e.repo, &["checkout", "-qb", "next", "base"]);
    write(&e.repo.join("tests/upstream-modifications.txt"), "conflicting contents\n");
    git(&e.repo, &["add", "tests/upstream-modifications.txt"]);
    git(&e.repo, &["commit", "-qm", "conflict"]);
    let pending = repair::pending_for(&e.store, &e.base).unwrap();
    let err = repair::apply(&e.repo, "next", &pending).unwrap_err();
    assert!(format!("{err:#}").contains("preserved"), "{err:#}");
    assert_eq!(status_clean(&e.repo), "");
    assert_eq!(e.store.repair(&row.id).unwrap().unwrap().status, REPAIR_PENDING);
}

#[test]
fn promoted_repair_is_not_applied_again() {
    let mut e = setup();
    let row = queue_ok(&mut e);
    let changed = repair::mark_promoted(&mut e.store, &e.base, "next", std::slice::from_ref(&row.id), now()).unwrap();
    assert_eq!(changed, 1);
    assert_eq!(e.store.repair(&row.id).unwrap().unwrap().status, REPAIR_PROMOTED);
    // Nothing pending on the base, so nothing is applied: the tree is untouched.
    git(&e.repo, &["checkout", "-qb", "next", "base"]);
    let pending = repair::pending_for(&e.store, &e.base).unwrap();
    assert!(pending.is_empty());
    assert!(repair::apply(&e.repo, "next", &pending).unwrap().is_empty());
    assert!(!fs::read_to_string(e.repo.join("tests/upstream-modifications.txt")).unwrap().contains("vendor.c"));
}

#[test]
fn wrong_base_does_not_apply_old_repair() {
    let mut e = setup();
    queue_ok(&mut e);
    git(&e.repo, &["checkout", "-qb", "next", "base"]);
    let pending = repair::pending_for(&e.store, "other-base-commit").unwrap();
    assert!(pending.is_empty());
    assert!(repair::apply(&e.repo, "next", &pending).unwrap().is_empty());
    assert!(!fs::read_to_string(e.repo.join("tests/upstream-modifications.txt")).unwrap().contains("vendor.c"));
}

#[test]
fn repair_after_failed_check_includes_all_corrections() {
    let mut e = setup();
    write(&e.repo.join("tests/upstream-modifications.txt"), "first repair\n");
    assert!(queue_with(&mut e, &repair_json(), &Fake::failing()).is_err());
    write(&e.repo.join("tests/evidence-gate-exempt.txt"), "vendor-data.h\tcoefficients\n");
    let row = queue_with(&mut e, &repair_json(), &Fake::ok()).unwrap();
    assert_eq!(git(&e.repo, &["rev-parse", &format!("{}^", row.commit)]), e.source);
    let mut paths = row.paths.clone();
    paths.sort();
    assert_eq!(paths, vec!["tests/evidence-gate-exempt.txt".to_string(), "tests/upstream-modifications.txt".to_string()]);
}

#[test]
fn checkout_preserves_existing_repair_tree() {
    let e = setup();
    let marker = e.repo.join("unfinished.txt");
    write(&marker, "keep me");
    let new = repair::checkout(&e.cfg, &e.repo, "failed").unwrap();
    assert_ne!(new, e.repo);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep me");
    assert!(new.join(".git").exists());
}

#[test]
fn source_verification_rebuilds_before_running_ctest() {
    let e = setup();
    let runner = Fake::ok();
    let spec = Spec {
        summary: "fix".into(),
        checks: vec![Check::Ctest { regex: "^Regression$".into(), targets: vec!["zene".into(), "Regression".into()] }],
        supersedes: vec![],
    };
    let proof = repair::verify(&e.cfg, &runner, &e.repo, &spec, &["src/Fix.cpp".into()], &e.logs).unwrap();
    let calls = runner.calls();
    let heads: Vec<&str> = calls.iter().map(|c| c[0].as_str()).collect();
    assert_eq!(heads, vec!["bash", "bash", "cmake", "ctest"]);
    assert!(calls[2].iter().any(|a| a == "Regression"));
    assert!(calls[2].iter().any(|a| a == "-j12"));
    assert_eq!(proof.len(), 4);
}

#[test]
fn failed_build_does_not_run_stale_test_binary() {
    let e = setup();
    let runner = Fake::with_rcs(&[0, 0, 1]);
    let spec = Spec {
        summary: "fix".into(),
        checks: vec![Check::Ctest { regex: "^Regression$".into(), targets: vec!["Regression".into()] }],
        supersedes: vec![],
    };
    let err = repair::verify(&e.cfg, &runner, &e.repo, &spec, &["src/Fix.cpp".into()], &e.logs).unwrap_err();
    assert!(format!("{err:#}").contains("verification failed"), "{err:#}");
    let calls = runner.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2][0], "cmake");
}

#[test]
fn actual_zero_test_ctest_is_rejected() {
    let e = setup();
    write(&e.repo.join("build/tests/CTestTestfile.cmake"), "");
    let (argv, cwd) = repair::ctest_command(&e.cfg, &e.repo, "^Missing$");
    let status = Command::new(&argv[0]).args(&argv[1..]).current_dir(&cwd).status().expect("spawn ctest");
    assert!(!status.success());
}

#[test]
fn conflicting_pending_repair_can_be_replaced_without_deleting_history() {
    let mut e = setup();
    let first = queue_ok(&mut e);
    let p = e.repo.join("tests/upstream-modifications.txt");
    let text = fs::read_to_string(&p).unwrap();
    write(&p, &format!("{text}second.c\tcorrected provenance\n"));
    let spec = json!({"summary": "declare vendor source", "checks": [], "supersedes": [first.id]});
    let second = queue_with(&mut e, &spec, &Fake::ok()).unwrap();
    let old = e.store.repair(&first.id).unwrap().unwrap();
    assert_eq!(old.status, REPAIR_SUPERSEDED);
    assert_eq!(old.superseded_by.as_deref(), Some(second.id.as_str()));
    assert_eq!(e.store.repair(&second.id).unwrap().unwrap().status, REPAIR_PENDING);
    assert_eq!(git(&e.repo, &["rev-parse", &first.branch]), first.commit);
}

#[test]
fn invalid_supersession_never_replaces_existing_repair() {
    let mut e = setup();
    queue_ok(&mut e);
    let before = e.store.repairs(None).unwrap();
    let head = git(&e.repo, &["rev-parse", "HEAD"]);
    let p = e.repo.join("tests/upstream-modifications.txt");
    let text = fs::read_to_string(&p).unwrap();
    write(&p, &format!("{text}extra.c\tnot queued\n"));
    let spec = json!({"summary": "declare vendor source", "checks": [], "supersedes": ["unknown"]});
    let err = queue_with(&mut e, &spec, &Fake::ok()).unwrap_err();
    assert!(format!("{err:#}").contains("not pending"), "{err:#}");
    assert_eq!(e.store.repairs(None).unwrap(), before);
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), head, "refused before any commit");
}
