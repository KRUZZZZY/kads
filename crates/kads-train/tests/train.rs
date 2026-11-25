//! Train tests against throwaway git repositories. Each test builds `main`, a fix base
//! `fix` (created from `main`), and feature branches from `main`, then runs the real train.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::repo::{FreshnessCfg, GateCfg, RepoFile, RepoSection};
use kads_core::model::{UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, Unit};
use kads_store::Store;
use kads_train::{compare, run_train, GateRun, GateStatus, TrainCtx, TrainVerdict};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    repo_dir: PathBuf,
    runs: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, file: &str, text: &str) {
    let p = dir.join(file);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn commit(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// main: base.txt, shared.txt, README.md. fix: created from main, checked out.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    git(&repo_dir, &["config", "user.name", "train-test"]);
    git(&repo_dir, &["config", "user.email", "train-test@example.invalid"]);
    write(&repo_dir, "base.txt", "base\n");
    write(&repo_dir, "shared.txt", "line\n");
    write(&repo_dir, "README.md", "orig\n");
    commit(&repo_dir, "init");
    git(&repo_dir, &["branch", "fix", "main"]);
    git(&repo_dir, &["checkout", "-q", "fix"]);
    let runs = dir.path().join("runs");
    Fixture { _dir: dir, repo_dir, runs }
}

/// A feature branch from `main` with the given files, then back on `fix`. Returns its head.
fn feature(repo: &Path, branch: &str, files: &[(&str, &str)]) -> String {
    git(repo, &["checkout", "-q", "-b", branch, "main"]);
    for (f, text) in files {
        write(repo, f, text);
    }
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", "fix"]);
    head
}

fn repo_cfg(f: &Fixture) -> RepoFile {
    let mut r = RepoFile {
        repo: RepoSection {
            name: "train-test".into(),
            path: f.repo_dir.display().to_string(),
            base_branch: "main".into(),
            fix_base: "fix".into(),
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

fn accept(store: &Store, unit: &str, branch: &str, head: &str, at: DateTime<Utc>) {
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
            at,
            batch_of: None,
        })
        .unwrap();
    // Reviewed and accepted, as the review job leaves it (D-140: only accepted units merge).
    let mut u = Unit::new(unit, UnitKind::Bug, format!("fix {unit}"), at);
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
}

fn run(repo: &RepoFile, store: &mut Store, now: DateTime<Utc>, force: bool, dry_run: bool) -> TrainVerdict {
    run_train(TrainCtx { repo, store, now, force, dry_run, disk_free_gb: None, cfg: None, sweep: None }).unwrap()
}

fn status(store: &Store, id: &str) -> UnitStatus {
    store.get_unit(id).unwrap().expect("unit exists").status
}

fn kv(store: &Store, key: &str) -> Option<String> {
    store.kv_get(key).unwrap()
}

fn strings(store: &Store, sql: &str) -> Vec<String> {
    let mut stmt = store.conn().prepare(sql).unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn branch_of(dir: &Path) -> String {
    git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
}

fn promoted_parts(v: TrainVerdict) -> (String, Vec<String>) {
    match v {
        TrainVerdict::Promoted { train, merged, .. } => (train, merged),
        other => panic!("expected Promoted, got {other:?}"),
    }
}

// 1. Below min_candidates and young: not due. force trains anyway.
#[test]
fn not_due_below_min_then_force_trains() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.min_candidates = 3;
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(1));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    match run(&repo, &mut store, now, false, false) {
        TrainVerdict::NotDue { reason } => {
            assert!(reason.contains("2 candidates (< min 3)"), "reason: {reason}");
        }
        other => panic!("expected NotDue, got {other:?}"),
    }
    assert_eq!(kv(&store, "fix_base"), None, "a not-due run must not move the base");

    let (train, merged) = promoted_parts(run(&repo, &mut store, now, true, false));
    assert_eq!(train, "train-1");
    assert_eq!(merged, vec!["u-a".to_string(), "u-b".to_string()]);
}

// 2. Happy path: two clean branches, a passing bar and gate.
#[test]
fn happy_path_promotes_and_leaves_main_alone() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.gate = vec![GateCfg {
        name: "lint".into(),
        command: "echo '  2  lint  PASS'".into(),
        ..GateCfg::default()
    }];
    let main_before = git(&f.repo_dir, &["rev-parse", "main"]);
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    let v = run(&repo, &mut store, now, false, false);
    let TrainVerdict::Promoted { train, sha, merged } = v else {
        panic!("expected Promoted");
    };
    assert_eq!(train, "train-1");
    assert_eq!(merged, vec!["u-a".to_string(), "u-b".to_string()]);
    assert_eq!(sha, git(&f.repo_dir, &["rev-parse", "HEAD"]));

    assert_eq!(kv(&store, "fix_base").as_deref(), Some("train-1"));
    assert_eq!(status(&store, "u-a"), UnitStatus::Integrated);
    assert_eq!(status(&store, "u-b"), UnitStatus::Integrated);
    assert_eq!(git(&f.repo_dir, &["rev-parse", "main"]), main_before, "main must not move");
    assert_eq!(strings(&store, "SELECT verdict FROM trains"), vec!["promoted".to_string()]);
    assert_eq!(
        strings(&store, "SELECT outcome FROM train_members ORDER BY rowid"),
        vec!["merged".to_string(), "merged".to_string()]
    );
    assert_eq!(kv(&store, "gates.last").as_deref(), Some(r#"{"2":"PASS"}"#));
    assert_eq!(kv(&store, "train.lock"), None, "lock released");
}

// 3. Two branches edit the same line: the second cannot merge and goes port-pending.
#[test]
fn merge_conflict_puts_second_unit_port_pending() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let a = feature(&f.repo_dir, "feat-a", &[("shared.txt", "A\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("shared.txt", "B\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    let (train, merged) = promoted_parts(run(&repo, &mut store, now, false, false));
    assert_eq!(merged, vec!["u-a".to_string()]);
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending);
    assert_eq!(kv(&store, "fix_base").as_deref(), Some(train.as_str()));
    assert_eq!(git(&f.repo_dir, &["show", "HEAD:shared.txt"]), "A");
}

// 4. A conflict only in a generated file is merged with -X ours.
#[test]
fn generated_only_conflict_merges_with_ours() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.generated_files = vec!["README.md".into()];
    // The base moves ahead on README.md, so a branch from main conflicts with it.
    write(&f.repo_dir, "README.md", "fixed\n");
    commit(&f.repo_dir, "fix: regenerate README");
    let g = feature(&f.repo_dir, "feat-g", &[("README.md", "feature\n"), ("g.txt", "g\n")]);
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-g", "feat-g", &g, now - Duration::hours(2));
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));

    let (train, merged) = promoted_parts(run(&repo, &mut store, now, false, false));
    assert_eq!(merged, vec!["u-g".to_string(), "u-c".to_string()]);
    assert_eq!(git(&f.repo_dir, &["show", &format!("{train}:README.md")]), "fixed");
    assert!(f.repo_dir.join("g.txt").exists(), "the generated-only branch still lands its other files");
}

// 5. The build breaks on the second branch: that merge is reverted, the rest promotes.
#[test]
fn broken_build_reverts_last_merge() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.commands.build = "test ! -e broken".into();
    let a = feature(&f.repo_dir, "feat-a", &[("ok.txt", "ok\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("broken", "x\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    let (train, merged) = promoted_parts(run(&repo, &mut store, now, false, false));
    assert_eq!(merged, vec!["u-a".to_string()]);
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending);
    assert!(!f.repo_dir.join("broken").exists());
    assert!(f.repo_dir.join("ok.txt").exists());
    assert_eq!(kv(&store, "fix_base").as_deref(), Some(train.as_str()));
}

// 6. A new bar failure pinned to the merge that added tests/test_x.sh, confirmed by reversal.
#[test]
fn new_bar_failure_is_pinned_by_reversal() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.bar_command = r#"if [ -e tests/test_x.sh ]; then echo '  1/2 Test #1: test_x ..........***Failed    0.01 sec'; echo '50% tests passed, 1 tests failed out of 2'; exit 1; fi; echo '100% tests passed, 0 tests failed out of 2'"#.into();
    repo.commands.test_focused = "test ! -e tests/{tests}.sh".into();
    let t = feature(&f.repo_dir, "feat-t", &[("tests/test_x.sh", "exit 1\n")]);
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-t", "feat-t", &t, now - Duration::hours(2));
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));

    let (_train, merged) = promoted_parts(run(&repo, &mut store, now, false, false));
    assert_eq!(merged, vec!["u-c".to_string()]);
    assert_eq!(status(&store, "u-t"), UnitStatus::PortPending);
    assert_eq!(
        store.get_unit("u-t").unwrap().unwrap().status_reason,
        "pinned by test test_x"
    );
    assert!(!f.repo_dir.join("tests/test_x.sh").exists(), "the confirmed revert is kept");
}

// 7. A gate that PASSed last time now FAILs: Failed, back on the base, base unchanged.
#[test]
fn gate_regression_fails_and_keeps_base() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.gate = vec![GateCfg {
        name: "lint".into(),
        command: "echo '  2  lint  FAIL'".into(),
        ..GateCfg::default()
    }];
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    store.kv_set("fix_base", "fix", now).unwrap();
    store.kv_set("gates.last", r#"{"2":"PASS"}"#, now).unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    repo.train.min_candidates = 1;

    match run(&repo, &mut store, now, false, false) {
        TrainVerdict::Failed { reason } => assert!(reason.contains("gate regression"), "reason: {reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(branch_of(&f.repo_dir), "fix", "worktree back on the fix base");
    assert_eq!(kv(&store, "fix_base").as_deref(), Some("fix"));
    assert_eq!(kv(&store, "gates.last").as_deref(), Some(r#"{"2":"PASS"}"#));
    assert_eq!(strings(&store, "SELECT verdict FROM trains"), vec!["failed".to_string()]);
    assert_eq!(status(&store, "u-a"), UnitStatus::Accepted, "a failed train leaves units as they were");
}

// 8. A live lock postpones with a clearing condition; a dirty worktree postpones too.
#[test]
fn lock_and_dirty_worktree_postpone() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    let held = format!("999 {}", (now - Duration::hours(1)).to_rfc3339());
    store.kv_set("train.lock", &held, now).unwrap();
    match run(&repo, &mut store, now, false, false) {
        TrainVerdict::Postponed { reason, clears } => {
            assert!(reason.contains("another train is running"), "reason: {reason}");
            assert!(clears.contains("12 h"), "clears: {clears}");
        }
        other => panic!("expected Postponed, got {other:?}"),
    }
    assert_eq!(kv(&store, "train.lock").as_deref(), Some(held.as_str()), "a held lock is not taken over");

    // A stale lock (older than 12 h) is taken over and released afterwards.
    store.kv_set("train.lock", &format!("999 {}", (now - Duration::hours(13)).to_rfc3339()), now).unwrap();
    assert!(matches!(run(&repo, &mut store, now, false, false), TrainVerdict::Promoted { .. }));
    assert_eq!(kv(&store, "train.lock"), None);

    // Dirty worktree.
    let f2 = fixture();
    let repo2 = repo_cfg(&f2);
    let a2 = feature(&f2.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let mut store2 = Store::open_in_memory().unwrap();
    accept(&store2, "u-a", "feat-a", &a2, now - Duration::hours(2));
    write(&f2.repo_dir, "untracked.txt", "dirt\n");
    match run(&repo2, &mut store2, now, false, false) {
        TrainVerdict::Postponed { reason, clears } => {
            assert_eq!(reason, "train worktree not clean");
            assert_eq!(clears, "clean or reset the train worktree");
        }
        other => panic!("expected Postponed, got {other:?}"),
    }
    assert_eq!(kv(&store2, "train.lock"), None);
}

// 9. A deferred unit goes back to the queue at level 1 when a train promotes.
#[test]
fn deferred_unit_is_requeued_on_promotion() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));
    let mut deferred = Unit::new("u-def", UnitKind::Bug, "waits for the next base", now);
    deferred.status = UnitStatus::Deferred;
    deferred.escalation_level = 3;
    store.upsert_unit(&deferred).unwrap();

    let _ = promoted_parts(run(&repo, &mut store, now, false, false));
    let after = store.get_unit("u-def").unwrap().unwrap();
    assert_eq!(after.status, UnitStatus::Queued);
    assert_eq!(after.escalation_level, 0);
}

// Extra: a dry run forecasts and changes nothing.
#[test]
fn dry_run_forecasts_without_touching_git_or_state() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    match run(&repo, &mut store, now, false, true) {
        TrainVerdict::Postponed { reason, clears } => {
            assert_eq!(reason, "dry run: would merge 2, conflicts 0");
            assert_eq!(clears, "-");
        }
        other => panic!("expected Postponed, got {other:?}"),
    }
    assert_eq!(kv(&store, "fix_base"), None);
    assert_eq!(kv(&store, "train.lock"), None);
    assert_eq!(status(&store, "u-a"), UnitStatus::Accepted);
    assert_eq!(git(&f.repo_dir, &["branch", "--list", "train-1"]), "");
    assert_eq!(branch_of(&f.repo_dir), "fix");
}

// Extra: the comparison rules in isolation.
#[test]
fn compare_rules() {
    let mut cfg = GateCfg {
        name: "g".into(),
        command: String::new(),
        exclude: vec!["1".into()],
        ..GateCfg::default()
    };
    let last: BTreeMap<String, GateStatus> =
        [("1".to_string(), GateStatus::Pass), ("2".to_string(), GateStatus::Pass)].into_iter().collect();
    let run_of = |rc: i32, rows: &[(&str, GateStatus)]| GateRun {
        rc,
        rows: rows.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
    };

    // Excluded gate 1 may fail; gate 2 passes.
    let ok = run_of(0, &[("1", GateStatus::Fail), ("2", GateStatus::Pass)]);
    assert!(compare(&cfg, &ok, &last).is_ok());

    // Gate 2 regresses.
    let bad = run_of(0, &[("1", GateStatus::Pass), ("2", GateStatus::Fail)]);
    assert!(compare(&cfg, &bad, &last).is_err());

    // Gate 2 missing now.
    let missing = run_of(0, &[("1", GateStatus::Pass)]);
    assert!(compare(&cfg, &missing, &last).unwrap_err().contains("missing"));

    // Exit code outside ok_exit.
    let rc3 = run_of(3, &[("1", GateStatus::Pass), ("2", GateStatus::Pass)]);
    assert!(compare(&cfg, &rc3, &last).is_err());
    cfg.ok_exit = vec![0, 3];
    assert!(compare(&cfg, &rc3, &last).is_ok());

    // A new gate that fails does not block.
    let new_fail = run_of(0, &[("1", GateStatus::Pass), ("2", GateStatus::Pass), ("9", GateStatus::Fail)]);
    assert!(compare(&cfg, &new_fail, &last).is_ok());
}

// 16. The version ledger is written by a promotion and a refused ledger stops it before the fix base moves.
fn versioned(repo: &mut RepoFile, seed_train: &str) {
    use kads_core::config::repo::{VersionSeed, VersionsCfg};
    repo.train.versions = Some(VersionsCfg {
        milestone: [0, 4],
        stage: "alpha".into(),
        feature_cluster_prefixes: vec!["Q050-".into()],
        feature_branch_prefixes: vec!["feat/050-".into()],
        seed: Some(VersionSeed { train: seed_train.into(), sha: "0".repeat(40), feature_train: 0, revision: 0 }),
    });
}

#[test]
fn a_promoted_train_records_its_display_version() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    versioned(&mut repo, "fix");
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    let v = run(&repo, &mut store, now, true, false);
    let TrainVerdict::Promoted { train, sha, .. } = v else { panic!("expected Promoted, got {v:?}") };
    let ledger: serde_json::Value = serde_json::from_str(&kv(&store, "train.versions").unwrap()).unwrap();
    let last = ledger["history"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["train"], train.as_str());
    assert_eq!(last["sha"], sha.as_str());
    assert_eq!(last["display_version"], "0.4.0.1-alpha");
    assert_eq!(last["kind"], "maintenance");
}

#[test]
fn a_refused_version_stops_the_promotion_before_the_fix_base_moves() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    // The seed names a train that is not the fix base, so the ledger refuses this promotion.
    versioned(&mut repo, "some-other-train");
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    let v = run(&repo, &mut store, now, true, false);
    match v {
        TrainVerdict::Failed { reason } => assert!(reason.contains("version ledger refused"), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(kv(&store, "fix_base"), None, "the fix base did not move");
}

// Freshness (`[train.freshness]`): two waiting branches are fewer than min_candidates, and the fix base
// has moved under both (the same content, so the dry run merges them cleanly). Only the knob makes a
// train due early; without it the run is NotDue, as before.
#[test]
fn freshness_early_train_is_due_only_with_the_knob() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.min_candidates = 3;
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    write(&f.repo_dir, "a.txt", "a\n");
    write(&f.repo_dir, "b.txt", "b\n");
    commit(&f.repo_dir, "base moves under both");
    let accepted = Utc::now();
    let later = accepted + Duration::hours(4); // the candidates have waited four hours
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, accepted);
    accept(&store, "u-b", "feat-b", &b, accepted);

    match run(&repo, &mut store, later, false, true) {
        TrainVerdict::NotDue { reason } => assert!(reason.contains("2 candidates (< min 3)"), "reason: {reason}"),
        other => panic!("expected NotDue without the knob, got {other:?}"),
    }
    let policy = kads_core::config::policy::PolicyFile::default();
    let why = kads_train::why_train(&store, &repo, &policy, &|_| false, later);
    assert!(why.contains("due: no, 2 candidates (< min 3)"), "why: {why}");
    assert!(!why.contains("freshness:"), "no freshness line without the knob: {why}");

    repo.train.freshness = Some(FreshnessCfg { enabled: true, min_stale: 2, min_behind: 1, ..FreshnessCfg::default() });
    match run(&repo, &mut store, later, false, true) {
        TrainVerdict::Postponed { reason, .. } => assert_eq!(reason, "dry run: would merge 2, conflicts 0"),
        other => panic!("expected the early train to reach the dry run, got {other:?}"),
    }
    let why = kads_train::why_train(&store, &repo, &policy, &|_| false, later);
    assert!(why.contains("due: yes, freshness: 2 waiting branches are stale"), "why: {why}");
    assert!(why.contains("freshness: on (order on, early train due)"), "why: {why}");
    assert_eq!(kv(&store, "fix_base"), None, "a dry run moves nothing");
}

// Python: test_successful_rebuild_does_not_report_failure. A build that breaks on the merged set is
// reverted and the train promotes: nothing is recorded as a failed train, and no doctor streak or
// pending request is left behind.
#[test]
fn a_promoted_train_after_a_revert_leaves_no_doctor_streak() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.commands.build = "test ! -e broken".into();
    let a = feature(&f.repo_dir, "feat-a", &[("ok.txt", "ok\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("broken", "x\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(1));

    let (_train, merged) = promoted_parts(run(&repo, &mut store, now, false, false));
    assert_eq!(merged, vec!["u-a".to_string()]);
    assert_eq!(kv(&store, kads_train::doctor::STREAK_KEY), None, "no streak");
    assert_eq!(kv(&store, kads_train::doctor::PENDING_KEY), None, "no pending request");
    let verdicts = strings(&store, "SELECT COALESCE(verdict, '') FROM trains");
    assert!(!verdicts.is_empty(), "the promoted train is recorded");
    assert!(verdicts.iter().all(|v| v != "failed"), "{verdicts:?}");
}

// Python: test_failed_dry_run_does_not_queue_repair. A dry run that errors writes nothing: no lock,
// no train row, and the doctor streak it found is left as it was.
#[test]
fn a_dry_run_that_errors_never_extends_the_doctor_streak() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.worktree = f.repo_dir.join("no-such-worktree").display().to_string();
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(2));
    store.kv_set(kads_train::doctor::STREAK_KEY, "seeded", now).unwrap();

    match run(&repo, &mut store, now, false, true) {
        TrainVerdict::Aborted { .. } => {}
        other => panic!("expected Aborted, got {other:?}"),
    }
    assert_eq!(kv(&store, kads_train::doctor::STREAK_KEY).as_deref(), Some("seeded"));
    assert_eq!(kv(&store, kads_train::doctor::PENDING_KEY), None);
    assert_eq!(kv(&store, "train.lock"), None, "a dry run takes no lock");
    assert!(strings(&store, "SELECT COALESCE(verdict, '') FROM trains").is_empty());
}

// Python: test_test_fix_job_has_the_worktree_required_by_the_driver (queue half only). A new
// failure that no merge can be pinned to queues one TestFix unit named after the test.
#[test]
fn an_unpinned_new_failure_queues_one_testfix_unit() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.bar_command = r#"if [ -e c.txt ]; then echo '  1/2 Test #1: test_y ..........***Failed    0.01 sec'; echo '50% tests passed, 1 tests failed out of 2'; exit 1; fi; echo '100% tests passed, 0 tests failed out of 2'"#.into();
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));

    match run(&repo, &mut store, now, true, false) {
        TrainVerdict::Failed { reason } => assert_eq!(reason, "unpinned new failure test_y"),
        other => panic!("expected Failed, got {other:?}"),
    }
    let testfix: Vec<Unit> = store
        .list_units()
        .unwrap()
        .into_iter()
        .filter(|u| u.kind == UnitKind::TestFix)
        .collect();
    assert_eq!(testfix.len(), 1, "one test-fix unit");
    assert_eq!(testfix[0].id, "testfix-test_y");
}

// D-99: a configured list file that is missing is not an empty list. The train refuses to start
// and names the key and the path it resolved to; before, the 12 known failures of train-36 were
// silently dropped this way.
#[test]
fn a_missing_train_list_file_refuses_the_train() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.baseline_file = "merge/baseline-failures.txt".into();
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));
    let before = git(&f.repo_dir, &["rev-parse", "fix"]);

    match run(&repo, &mut store, now, true, false) {
        TrainVerdict::Aborted { error } => {
            assert!(error.contains("baseline_file"), "{error}");
            assert!(error.contains(&f.repo_dir.join("merge/baseline-failures.txt").display().to_string()), "{error}");
        }
        other => panic!("expected Aborted, got {other:?}"),
    }
    assert_eq!(git(&f.repo_dir, &["rev-parse", "fix"]), before, "nothing merged");
    assert_eq!(status(&store, "u-c"), UnitStatus::Accepted);
}

// D-99: an absolute list file outside the product repo is read; a failure it lists is known.
#[test]
fn an_absolute_baseline_file_outside_the_repo_is_read() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    repo.train.bar_command = r#"if [ -e c.txt ]; then echo '  1/2 Test #1: test_y ..........***Failed    0.01 sec'; echo '50% tests passed, 1 tests failed out of 2'; exit 1; fi; echo '100% tests passed, 0 tests failed out of 2'"#.into();
    let lists = tempfile::tempdir().unwrap();
    let baseline = lists.path().join("baseline-failures.txt");
    fs::write(&baseline, "# known\ntest_y\n").unwrap();
    repo.train.baseline_file = baseline.display().to_string();
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));

    let (_train, merged) = promoted_parts(run(&repo, &mut store, now, true, false));
    assert_eq!(merged, vec!["u-c".to_string()]);
}

// D-113: the trains row's `finished` is the time the row is written, not the train's start.
#[test]
fn a_train_row_finishes_after_it_starts() {
    let f = fixture();
    let mut repo = repo_cfg(&f);
    // A bar that takes a moment, so the end is measurably after the start.
    repo.train.bar_command = "sleep 1; echo '100% tests passed, 0 tests failed out of 2'".into();
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(1));
    promoted_parts(run(&repo, &mut store, now, true, false));
    let (started, finished): (String, String) = store
        .conn()
        .query_row("SELECT started, finished FROM trains", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    let parse = |t: &str| DateTime::parse_from_rfc3339(t).unwrap().with_timezone(&Utc);
    assert!(parse(&finished) > parse(&started), "finished {finished} must be after started {started}");
    assert!(parse(&finished) - parse(&started) >= Duration::milliseconds(900));
    // The unit's integration is stamped when it is written too, not at the train's start.
    let u = store.get_unit("u-a").unwrap().unwrap();
    assert!(u.updated_at > now, "status write stamped {} is not after the start {now}", u.updated_at);
}

// D-113: a clock behind the train's `now` (a test or `--now` ahead of it) never makes the row end
// before it starts.
#[test]
fn a_train_started_in_the_future_still_finishes_after_it_starts() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let now = Utc::now() + Duration::days(3);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(1));
    promoted_parts(run(&repo, &mut store, now, true, false));
    let (started, finished): (String, String) = store
        .conn()
        .query_row("SELECT started, finished FROM trains", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert!(finished >= started, "finished {finished} before started {started}");
}

/// A bar that fails `name` while `marker` is absent in the worktree; the train's alone rerun is
/// `alone`.
fn alone_repo(f: &Fixture, alone: &str) -> RepoFile {
    let mut repo = repo_cfg(f);
    repo.train.bar_command = r#"echo '  1/2 Test #1: Load_Gate ..........***Failed    0.01 sec'; echo '50% tests passed, 1 tests failed out of 2'; exit 1"#.into();
    repo.train.alone_command = alone.into();
    repo
}

// D-114: an unpinned new failure that passes when rerun alone is recorded as flaky, and the train
// promotes; the rerun gets the anchored name.
#[test]
fn a_new_failure_that_passes_alone_is_flaky_not_a_failure() {
    let f = fixture();
    let seen = f.runs.join("alone-arg");
    fs::create_dir_all(&f.runs).unwrap();
    let repo = alone_repo(&f, &format!("printf '%s|%s' '{{test_re}}' '{{test}}' > {}; true", seen.display()));
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));
    let (_train, merged) = promoted_parts(run(&repo, &mut store, now, true, false));
    assert_eq!(merged, vec!["u-c".to_string()]);
    assert_eq!(fs::read_to_string(&seen).unwrap(), "^Load_Gate$|Load_Gate");
    let json: String = store.conn().query_row("SELECT json FROM trains", [], |r| r.get(0)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["flaky"], serde_json::json!(["Load_Gate"]));
    assert!(v["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("passed alone")));
    assert!(store.list_units().unwrap().iter().all(|u| u.kind != UnitKind::TestFix), "no test-fix unit for a flake");
}

// D-114: failing alone too, the failure stands (and the note says it was rerun alone).
#[test]
fn a_new_failure_that_also_fails_alone_fails_the_train() {
    let f = fixture();
    let repo = alone_repo(&f, "false");
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));
    match run(&repo, &mut store, now, true, false) {
        TrainVerdict::Failed { reason } => assert_eq!(reason, "unpinned new failure Load_Gate"),
        other => panic!("expected Failed, got {other:?}"),
    }
    let json: String = store.conn().query_row("SELECT json FROM trains", [], |r| r.get(0)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["flaky"], serde_json::json!([]));
    assert!(v["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("failed alone too")));
}

/// D-170: a unit awaiting its spot check is not accepted yet. A sampled accept writes no accepted row,
/// and a unit that was accepted before (an older row) and is back in QA for its spot check is left
/// out of the train's candidates, like any unit that is not `accepted` now.
#[test]
fn a_unit_awaiting_its_spot_check_is_no_train_candidate() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let a = feature(&f.repo_dir, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo_dir, "feat-b", &[("b.txt", "b\n")]);
    let c = feature(&f.repo_dir, "feat-c", &[("c.txt", "c\n")]);
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(3));
    accept(&store, "u-b", "feat-b", &b, now - Duration::hours(2));
    accept(&store, "u-c", "feat-c", &c, now - Duration::hours(1));
    let mut held = store.get_unit("u-c").unwrap().unwrap();
    held.status = UnitStatus::InQa;
    held.status_reason = "awaiting spot check by sol-qa".into();
    held.data = serde_json::json!({ "spot_check": { "by": "sol-qa", "first_lane": "vibe-qa" }, "head_after": c });
    store.upsert_unit(&held).unwrap();

    // Three accepted rows, two accepted units: the dry run would merge only those two.
    match run(&repo, &mut store, now, false, true) {
        TrainVerdict::Postponed { reason, .. } => assert_eq!(reason, "dry run: would merge 2, conflicts 0"),
        other => panic!("expected Postponed, got {other:?}"),
    }
    // Once the spot checker accepts (the unit is `accepted` again), it is a candidate.
    held.status = UnitStatus::Accepted;
    held.data = serde_json::json!({ "head_after": c });
    store.upsert_unit(&held).unwrap();
    match run(&repo, &mut store, now, false, true) {
        TrainVerdict::Postponed { reason, .. } => assert_eq!(reason, "dry run: would merge 3, conflicts 0"),
        other => panic!("expected Postponed, got {other:?}"),
    }
}
