//! A verified repair pinned to the current fix base makes the train due on its own (D-58), ported
//! from `qwen/test_merge_train_repairs_due.py`. Test names are the Python names in snake_case. Each
//! test runs the real train on a throwaway repository; verification commands go through a fake.

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::policy::SweepGateCfg;
use kads_core::config::repo::{RepairCfg, RepoFile, RepoSection};
use kads_core::model::{UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, Unit};
use kads_store::{RepairRecord, Store, REPAIR_PENDING, REPAIR_PROMOTED, REPAIR_SUPERSEDED};
use kads_train::repair::{self, Attempt, Job, Runner};
use kads_train::{run_train, TrainCtx, TrainVerdict};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const EPOCH: i64 = 1_800_000_000;
/// A fix base name in the production shape. A base named `fix` would clash with the `fix/<id>` repair branches.
const BASE: &str = "050/m0-train-25";

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(EPOCH, 0).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn commit(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// Accepts with `fix` as the base: `main` has base.txt; `fix` is created from it and checked out.
struct Fixture {
    _dir: TempDir,
    repo: PathBuf,
    runs: PathBuf,
    base: String,
}

/// `base_name` is the fix base branch; a name ending `train-<N>` lets the Terra gate apply.
fn fixture(base_name: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "train-test"]);
    git(&repo, &["config", "user.email", "train-test@example.invalid"]);
    write(&repo.join("base.txt"), "base\n");
    write(&repo.join("tests/upstream-modifications.txt"), "baseline\n");
    commit(&repo, "init");
    git(&repo, &["branch", base_name, "main"]);
    git(&repo, &["checkout", "-q", base_name]);
    let base = git(&repo, &["rev-parse", base_name]);
    let runs = dir.path().join("runs");
    Fixture { _dir: dir, repo, runs, base }
}

fn repo_cfg(f: &Fixture, base_name: &str) -> RepoFile {
    let mut r = RepoFile {
        repo: RepoSection {
            name: "train-test".into(),
            path: f.repo.display().to_string(),
            base_branch: "main".into(),
            fix_base: base_name.into(),
            worktree_root: String::new(),
            upstream_base: None,
        },
        ..RepoFile::default()
    };
    r.paths.runs_dir = f.runs.display().to_string();
    r.commands.build = "true".into();
    r.train.min_candidates = 2;
    r.train.bar_command = "echo '100% tests passed, 0 tests failed out of 2'".into();
    r
}

/// Records nothing and passes: the repair checks are not what these tests are about.
struct Pass;

impl Runner for Pass {
    fn run(&self, _argv: &[String], _cwd: &Path, _log: &Path) -> i32 {
        0
    }
}

fn repair_cfg(f: &Fixture) -> RepairCfg {
    RepairCfg {
        enabled: true,
        metadata_files: vec!["tests/upstream-modifications.txt".into()],
        trees_dir: f.repo.parent().unwrap().join("repair-trees").display().to_string(),
        ..RepairCfg::default()
    }
}

/// Queues a verified repair on `base` through its own worktree, as Sol does, and returns it.
fn queue_repair(f: &Fixture, store: &mut Store, base_name: &str) -> RepairRecord {
    let cfg = repair_cfg(f);
    let tree = repair::checkout(&cfg, &f.repo, base_name).unwrap();
    let source = git(&tree, &["rev-parse", "HEAD"]);
    write(&tree.join("tests/upstream-modifications.txt"), "baseline\nvendor.c\tprovenance\n");
    let job = Job { base: base_name.into(), train: "failed".into() };
    let spec = json!({"summary": "declare vendor source", "checks": []});
    let at = Attempt { job: &job, wt: &tree, source_head: &source, logs: &f.runs };
    repair::queue(store, &cfg, &Pass, at, &spec, now()).unwrap()
}

fn accept(store: &Store, unit: &str, branch: &str, head: &str) {
    store
        .add_accepted(&AcceptedRow {
            unit: unit.into(),
            branch: branch.into(),
            head: head.into(),
            verdict: Verdict::Accept,
            title: format!("fix {unit}"),
            reviewer: "reviewer".into(),
            kind: UnitKind::Bug,
            ci: false,
            at: now() - Duration::hours(1),
            batch_of: None,
        })
        .unwrap();
    // Reviewed and accepted, as the review job leaves it (D-140: only accepted units merge).
    let mut u = Unit::new(unit, UnitKind::Bug, format!("fix {unit}"), now());
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
}

fn feature(repo: &Path, branch: &str, file: &str, text: &str, from: &str) -> String {
    git(repo, &["checkout", "-q", "-b", branch, from]);
    write(&repo.join(file), text);
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", "-"]);
    head
}

fn run(repo: &RepoFile, store: &mut Store, sweep: Option<&SweepGateCfg>) -> TrainVerdict {
    run_train(TrainCtx { repo, store, now: now(), force: false, dry_run: false, disk_free_gb: None, cfg: None, sweep })
        .unwrap()
}

fn row(id: &str, base: &str, status: &str) -> RepairRecord {
    RepairRecord {
        id: id.into(),
        base: base.into(),
        base_name: BASE.into(),
        train: "failed".into(),
        source_head: "src".into(),
        commit: format!("c-{id}"),
        branch: format!("fix/{id}"),
        worktree: "/tmp/none".into(),
        summary: "s".into(),
        paths: vec!["tests/upstream-modifications.txt".into()],
        checks: json!([]),
        status: status.into(),
        supersedes: vec![],
        superseded_by: None,
        promoted_train: None,
        created: now(),
        updated: now(),
    }
}

#[test]
fn pending_current_base_repair_starts_without_candidates() {
    let f = fixture(BASE);
    let mut store = Store::open_in_memory().unwrap();
    let repair = queue_repair(&f, &mut store, BASE);
    let cfg = repo_cfg(&f, BASE);
    let verdict = run(&cfg, &mut store, None);
    assert!(matches!(verdict, TrainVerdict::Promoted { .. }), "{verdict:?}");
    assert_eq!(store.repair(&repair.id).unwrap().unwrap().status, REPAIR_PROMOTED);
    assert!(git(&f.repo, &["show", "HEAD:tests/upstream-modifications.txt"]).contains("vendor.c"));
}

#[test]
fn pending_repair_does_not_wait_for_ordinary_batch_threshold() {
    let f = fixture(BASE);
    let mut store = Store::open_in_memory().unwrap();
    let repair = queue_repair(&f, &mut store, BASE);
    let head = feature(&f.repo, "fix/one", "one.txt", "one\n", &f.base);
    accept(&store, "one", "fix/one", &head);
    let cfg = repo_cfg(&f, BASE); // min_candidates = 2, one candidate waits
    match run(&cfg, &mut store, None) {
        TrainVerdict::Promoted { merged, .. } => assert_eq!(merged, vec!["one".to_string()]),
        other => panic!("expected a promotion below the batch threshold, got {other:?}"),
    }
    assert_eq!(store.repair(&repair.id).unwrap().unwrap().status, REPAIR_PROMOTED);
}

#[test]
fn stale_and_completed_repairs_do_not_trigger_empty_train() {
    let rows = [
        row("stale", "old-sha", REPAIR_PENDING),
        row("done", "CURRENT", REPAIR_PROMOTED),
        row("replaced", "CURRENT", REPAIR_SUPERSEDED),
    ];
    for r in rows {
        let id = r.id.clone();
        let f = fixture(BASE);
        let mut store = Store::open_in_memory().unwrap();
        let mut r = r;
        if r.base == "CURRENT" {
            r.base = f.base.clone();
        }
        store.insert_repair(&r).unwrap();
        let cfg = repo_cfg(&f, BASE);
        let verdict = run(&cfg, &mut store, None);
        assert!(matches!(verdict, TrainVerdict::NotDue { .. }), "{id}: {verdict:?}");
    }
}

#[test]
fn empty_queue_does_not_trigger_train() {
    let f = fixture(BASE);
    let mut store = Store::open_in_memory().unwrap();
    let cfg = repo_cfg(&f, BASE);
    assert!(matches!(run(&cfg, &mut store, None), TrainVerdict::NotDue { .. }));
}

#[test]
fn terra_gate_still_blocks_pending_repairs() {
    // The base name must end in train-<N> for the gate to apply; 26 is its activation number.
    let f = fixture("050/m0-train-26");
    let mut store = Store::open_in_memory().unwrap();
    let repair = queue_repair(&f, &mut store, "050/m0-train-26");
    let sweep = SweepGateCfg {
        enabled: true,
        activate_after_train: 26,
        summary: f.runs.join("missing/{kind}/SUMMARY.md").display().to_string(),
        ..SweepGateCfg::default()
    };
    let cfg = repo_cfg(&f, "050/m0-train-26");
    match run(&cfg, &mut store, Some(&sweep)) {
        TrainVerdict::Postponed { reason, .. } => assert!(reason.contains("Terra priority"), "{reason}"),
        other => panic!("the Terra gate must hold the train, got {other:?}"),
    }
    assert_eq!(store.repair(&repair.id).unwrap().unwrap().status, REPAIR_PENDING);
}

#[test]
fn why_train_names_pending_repairs() {
    let f = fixture(BASE);
    let mut store = Store::open_in_memory().unwrap();
    let repair = queue_repair(&f, &mut store, BASE);
    let cfg = repo_cfg(&f, BASE);
    let policy = kads_core::config::policy::PolicyFile::default();
    let text = kads_train::why_train(&store, &cfg, &policy, &|_| false, now());
    assert!(text.contains("due: yes, 1 verified repair(s) pending"), "{text}");
    assert!(text.contains(&format!("repairs: 1 verified repair(s) pending on {BASE}: {} (declare vendor source)", repair.id)), "{text}");
}
