//! stream/train: the merge train left on by itself. Culprits are found by bisection (never the last
//! merge by default), a broken base or a machine fault blames nobody, the full bar runs again on the
//! tree that promotes, conflicts fill the train with clean branches and are bounded per issue, and a
//! train that died mid-way is cleaned up by the next one.

use chrono::{Duration, Utc};
use kads_core::config::repo::{RepoFile, RepoSection};
use kads_core::model::{UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, Unit};
use kads_store::Store;
use kads_train::{run_train, TrainCtx, TrainVerdict};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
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

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    write(&repo, "base.txt", "base\n");
    write(&repo, "shared.txt", "line\n");
    commit(&repo, "init");
    git(&repo, &["branch", "fix", "main"]);
    git(&repo, &["checkout", "-q", "fix"]);
    Fixture { dir, repo }
}

fn feature(repo: &Path, branch: &str, files: &[(&str, &str)]) -> String {
    git(repo, &["checkout", "-q", "-b", branch, "main"]);
    for (f, text) in files {
        write(repo, f, text);
    }
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", "fix"]);
    head
}

fn cfg(f: &Fixture) -> RepoFile {
    let mut r = RepoFile {
        repo: RepoSection {
            name: "t".into(),
            path: f.repo.display().to_string(),
            base_branch: "main".into(),
            fix_base: "fix".into(),
            worktree_root: String::new(),
            upstream_base: None,
        },
        ..RepoFile::default()
    };
    r.paths.runs_dir = f.dir.path().join("runs").display().to_string();
    r.commands.build = "true".into();
    r.train.min_candidates = 1;
    r.train.bar_command = "echo '100% tests passed, 0 tests failed out of 2'".into();
    r
}

fn accept(store: &Store, unit: &str, branch: &str, head: &str, mins_ago: i64) {
    let at = Utc::now() - Duration::minutes(mins_ago);
    store
        .add_accepted(&AcceptedRow {
            unit: unit.into(),
            branch: branch.into(),
            head: head.into(),
            verdict: Verdict::Accept,
            title: unit.into(),
            reviewer: "r".into(),
            kind: UnitKind::Bug,
            ci: false,
            at,
            batch_of: None,
        })
        .unwrap();
    // Reviewed and accepted, as the review job leaves it (D-140: only accepted units merge).
    let mut u = Unit::new(unit, UnitKind::Bug, unit.to_string(), at);
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
}

fn run(repo: &RepoFile, store: &mut Store) -> TrainVerdict {
    run_train(TrainCtx { repo, store, now: Utc::now(), force: true, dry_run: false, disk_free_gb: None, cfg: None, sweep: None }).unwrap()
}

fn merged(v: &TrainVerdict) -> Vec<String> {
    match v {
        TrainVerdict::Promoted { merged, .. } => merged.clone(),
        other => panic!("expected Promoted, got {other:?}"),
    }
}

fn status(store: &Store, id: &str) -> UnitStatus {
    store.get_unit(id).unwrap().unwrap().status
}

/// Three branches, the middle one breaks the build: bisection finds it, the last (innocent) merge stays.
#[test]
fn the_build_culprit_is_bisected_not_the_last_merge() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.commands.build = "test ! -e broken".into();
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo, "feat-b", &[("broken", "x\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 30);
    accept(&store, "u-b", "feat-b", &b, 20);
    accept(&store, "u-c", "feat-c", &c, 10);
    let v = run(&repo, &mut store);
    assert_eq!(merged(&v), vec!["u-a".to_string(), "u-c".to_string()]);
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending);
    assert_eq!(status(&store, "u-c"), UnitStatus::Integrated, "the innocent last merge is kept");
    let log = git(&f.repo, &["log", "--format=%s", "fix..train-1"]);
    assert!(!log.contains("Revert"), "the train is rebuilt without the culprit, no revert commit: {log}");
}

/// The fix base itself does not build: the train fails and no merge is blamed.
#[test]
fn a_base_that_does_not_build_blames_no_merge() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.commands.build = "test -e builds".into();
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 10);
    match run(&repo, &mut store) {
        TrainVerdict::Failed { reason } => assert!(reason.contains("does not build; no merge is blamed"), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(status(&store, "u-a"), UnitStatus::Accepted, "nobody is sent back");
    assert_eq!(git(&f.repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "fix");
}

/// A build that fails for the machine (a full disk) blames no merge and is reported as infrastructure.
#[test]
fn an_infrastructure_build_failure_blames_no_merge() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.commands.build = "echo 'fatal error: No space left on device'; exit 1".into();
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 10);
    match run(&repo, &mut store) {
        TrainVerdict::Failed { reason } => {
            assert!(reason.starts_with("INFRASTRUCTURE: the build the disk is full"), "{reason}")
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(status(&store, "u-a"), UnitStatus::Accepted);
}

const BAR_ON_SHARED: &str = r#"if grep -q broken shared.txt; then echo '  1/2 Test #1: test_shared ..........***Failed    0.01 sec'; echo '50% tests passed, 1 tests failed out of 2'; exit 1; fi; echo '100% tests passed, 0 tests failed out of 2'"#;

/// A new bar failure that no file name points at is bisected to its merge; the train is rebuilt
/// without it and the full bar runs again on that tree before it promotes.
#[test]
fn a_bar_failure_is_bisected_and_the_full_bar_runs_again() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.train.bar_command = BAR_ON_SHARED.into();
    repo.commands.test_focused = "! grep -q broken shared.txt".into();
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo, "feat-b", &[("shared.txt", "broken\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 30);
    accept(&store, "u-b", "feat-b", &b, 20);
    accept(&store, "u-c", "feat-c", &c, 10);
    let v = run(&repo, &mut store);
    assert_eq!(merged(&v), vec!["u-a".to_string(), "u-c".to_string()]);
    let u = store.get_unit("u-b").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::PortPending);
    assert_eq!(u.status_reason, "pinned by test test_shared");
    let runs = f.dir.path().join("runs").join("train");
    let attempt = fs::read_dir(&runs).unwrap().next().unwrap().unwrap().path();
    assert!(attempt.join("bar.log").exists() && attempt.join("bar-2.log").exists(), "two full bars ran");
}

/// A new failure that fails on the fix base as well is not any merge's fault.
#[test]
fn a_failure_already_on_the_base_blames_no_merge() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.train.bar_command = BAR_ON_SHARED.into();
    repo.commands.test_focused = "! grep -q broken shared.txt".into();
    write(&f.repo, "shared.txt", "broken\n");
    commit(&f.repo, "the base already breaks it");
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 10);
    match run(&repo, &mut store) {
        TrainVerdict::Failed { reason } => assert!(reason.contains("also fails on the fix base"), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(status(&store, "u-a"), UnitStatus::Accepted);
}

/// With one slot, a conflicting first candidate no longer takes it: the train scans on and merges the
/// clean one, and the conflicting unit is sent back for a rebase.
#[test]
fn a_train_fills_its_slots_with_clean_branches() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.train.max_merges = 1;
    write(&f.repo, "shared.txt", "base moved\n");
    commit(&f.repo, "base moves");
    let x = feature(&f.repo, "feat-x", &[("shared.txt", "X\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-x", "feat-x", &x, 30);
    accept(&store, "u-c", "feat-c", &c, 10);
    let v = run(&repo, &mut store);
    assert_eq!(merged(&v), vec!["u-c".to_string()]);
    assert_eq!(status(&store, "u-x"), UnitStatus::PortPending);
}

/// An issue that has conflicted with `max_port_attempts` trains is held, not ported again.
#[test]
fn conflicts_are_bounded_per_issue() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.train.max_port_attempts = 2;
    write(&f.repo, "shared.txt", "base moved\n");
    commit(&f.repo, "base moves");
    let x = feature(&f.repo, "feat-x", &[("shared.txt", "X\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-x", "feat-x", &x, 30);
    accept(&store, "u-c", "feat-c", &c, 10);
    store.kv_set("train.conflicts.u-x", "2", Utc::now()).unwrap();
    let _ = merged(&run(&repo, &mut store));
    let u = store.get_unit("u-x").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Held);
    assert!(u.status_reason.contains("conflicted with 3 trains (max_port_attempts 2)"), "{}", u.status_reason);
    assert!(store.get_unit("u-x-port").unwrap().is_none(), "no port job is queued for a held unit");
}

/// A train whose process died mid-merge: its lock names a process that is gone and its attempt record
/// is left. The next train takes the lock at once, aborts the merge, puts the worktree back on the fix
/// base, records the dead attempt, and runs.
#[test]
fn a_train_that_died_mid_way_is_recovered_by_the_next() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("shared.txt", "A\n")]);
    let b = feature(&f.repo, "feat-b", &[("shared.txt", "B\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    // The dead train: on its own branch, in the middle of a conflicting merge.
    git(&f.repo, &["checkout", "-q", "-b", "train-1", "fix"]);
    git(&f.repo, &["merge", "--no-ff", "--no-edit", &a]);
    let _ = Command::new("git").args(["merge", "--no-ff", "--no-edit", &b]).current_dir(&f.repo).output();
    assert!(f.repo.join(".git/MERGE_HEAD").exists(), "the fixture is mid-merge");
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    store.kv_set("train.lock", &format!("999999999 {} 12345", now.to_rfc3339()), now).unwrap();
    let rec = serde_json::json!({"name": "train-1", "base": "fix", "wt": f.repo.display().to_string(),
        "started": now.to_rfc3339(), "logs": f.dir.path().join("runs/dead").display().to_string()});
    store.kv_set("train.attempt", &rec.to_string(), now).unwrap();
    accept(&store, "u-c", "feat-c", &c, 10);

    let v = run(&repo, &mut store);
    assert_eq!(merged(&v), vec!["u-c".to_string()]);
    let rows: Vec<(String, String)> = {
        let mut stmt = store.conn().prepare("SELECT verdict, reason FROM trains ORDER BY id").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(rows[0].0, "aborted");
    assert!(rows[0].1.contains("crashed mid-train") && rows[0].1.contains("aborted a merge"), "{}", rows[0].1);
    assert_eq!(rows[1].0, "promoted");
    assert_eq!(store.kv_get("train.attempt").unwrap(), None);
    assert_eq!(store.kv_get("train.lock").unwrap(), None);
    // The dead attempt's branch is kept as it was; the recorded attempt moves the numbering on.
    assert!(!git(&f.repo, &["branch", "--list", "train-1"]).is_empty(), "the dead branch is kept");
    let TrainVerdict::Promoted { train, .. } = &v else { unreachable!() };
    assert_eq!(train, "train-2");
}

/// A git index.lock in the train worktree postpones the train with the path to clear.
#[test]
fn a_git_lock_postpones() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 10);
    fs::write(f.repo.join(".git/index.lock"), "").unwrap();
    match run(&repo, &mut store) {
        TrainVerdict::Postponed { reason, clears } => {
            assert!(reason.contains("git index.lock"), "{reason}");
            assert!(clears.contains("index.lock"), "{clears}");
        }
        other => panic!("expected Postponed, got {other:?}"),
    }
    assert_eq!(store.kv_get("train.lock").unwrap(), None);
}

/// A live lock written by this process while a train runs is never taken over; a lock of a process
/// that is gone is taken over at once (no 12 h wait).
#[test]
fn a_dead_lock_is_taken_over_at_once() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 10);
    let now = Utc::now();
    store.kv_set("train.lock", &format!("999999999 {} 1", now.to_rfc3339()), now).unwrap();
    assert_eq!(merged(&run(&repo, &mut store)), vec!["u-a".to_string()]);
    assert_eq!(kads_train::train::lock_owner(&format!("999999999 {} 1", now.to_rfc3339())), kads_train::train::LockOwner::Gone);
    assert_eq!(kads_train::train::lock_owner(&format!("999 {}", now.to_rfc3339())), kads_train::train::LockOwner::Unknown);
}

/// A pending repair that no longer applies is set aside (with a notice) instead of aborting this and
/// every later train; the repairs that apply are applied and promoted.
#[test]
fn a_pending_repair_that_does_not_apply_is_set_aside() {
    use kads_store::{RepairRecord, REPAIR_PENDING};
    let f = fixture();
    let repo = cfg(&f);
    let base = git(&f.repo, &["rev-parse", "fix"]);
    // Two repairs on top of the base that both rewrite shared.txt: the second cannot apply after the first.
    let mut commits = Vec::new();
    for (i, text) in ["one\n", "two\n"].iter().enumerate() {
        git(&f.repo, &["checkout", "-q", "--detach", "fix"]);
        write(&f.repo, "shared.txt", text);
        commits.push(commit(&f.repo, &format!("repair {i}")));
    }
    git(&f.repo, &["checkout", "-q", "fix"]);
    let mut store = Store::open_in_memory().unwrap();
    for (i, c) in commits.iter().enumerate() {
        store
            .insert_repair(&RepairRecord {
                id: format!("r{i}"),
                base: base.clone(),
                base_name: "fix".into(),
                train: "t".into(),
                source_head: base.clone(),
                commit: c.clone(),
                branch: format!("fix/r{i}"),
                worktree: String::new(),
                summary: format!("repair {i}"),
                paths: vec!["shared.txt".into()],
                checks: serde_json::json!([]),
                status: REPAIR_PENDING.into(),
                supersedes: vec![],
                superseded_by: None,
                promoted_train: None,
                created: Utc::now() + Duration::seconds(i as i64),
                updated: Utc::now(),
            })
            .unwrap();
    }
    let v = run(&repo, &mut store);
    assert!(matches!(v, TrainVerdict::Promoted { .. }), "{v:?}");
    assert_eq!(store.repair("r0").unwrap().unwrap().status, "promoted");
    assert_eq!(store.repair("r1").unwrap().unwrap().status, "set-aside");
    let notices: Vec<String> = store
        .events(&kads_store::EventFilter { kind: Some(kads_core::model::EventKind::Notify), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect();
    assert!(notices.iter().any(|n| n.contains("r1") && n.contains("set aside")), "{notices:?}");
}

/// D-103: a "full build" that compiles the test sources, as a shell stand-in for the compiler. It
/// fails like GCC when `tests/T.cpp` carries a stray `#endif`, naming the file by its absolute path
/// (as CMake passes sources), and checks `{jobs}` was replaced by the bar's job count.
const FULL_BUILD: &str = r#"[ {jobs} = 8 ] || { echo "jobs not replaced: {jobs}"; exit 3; }; if grep -q '^#endif' tests/T.cpp; then echo "[3/9] Building CXX object tests/CMakeFiles/t.dir/T.cpp.o"; echo "$PWD/tests/T.cpp:2:2: error: '#endif' without '#if'"; echo 'ninja: build stopped: subcommand failed.'; exit 1; fi"#;

fn train_summaries(store: &Store) -> Vec<String> {
    store
        .events(&kads_store::EventFilter { kind: Some(kads_core::model::EventKind::Train), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

/// D-103: a merge that breaks only a target the default build does not make (a test source) is
/// caught by `full_build_command`, pinned by reversal to the merge that touched the file the
/// compiler names, and taken off; the innocent merges after it promote.
#[test]
fn a_test_target_break_is_pinned_to_its_merge_by_the_full_build() {
    let f = fixture();
    write(&f.repo, "tests/T.cpp", "int t() { return 0; }\n");
    commit(&f.repo, "test source");
    git(&f.repo, &["branch", "-f", "main", "fix"]);
    let mut repo = cfg(&f);
    repo.commands.build = "true".into(); // the default target never sees tests/
    repo.train.full_build_command = FULL_BUILD.into();
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo, "feat-b", &[("tests/T.cpp", "int t() { return 0; }\n#endif\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 30);
    accept(&store, "u-b", "feat-b", &b, 20);
    accept(&store, "u-c", "feat-c", &c, 10);
    let v = run(&repo, &mut store);
    assert_eq!(merged(&v), vec!["u-a".to_string(), "u-c".to_string()]);
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending);
    let events = train_summaries(&store);
    assert!(
        events.iter().any(|s| s.contains("culprit u-b") && s.contains("build broke after merge (pinned by reversal: tests/T.cpp)")),
        "{events:?}"
    );
    let log = git(&f.repo, &["log", "--format=%s", "fix..train-1"]);
    assert!(!log.contains("Revert"), "no revert commit stays on the train: {log}");
    assert!(git(&f.repo, &["status", "--porcelain"]).is_empty());
}

/// D-103: a full-tree break whose log names no file is still bisected with the full build command.
#[test]
fn a_full_build_break_with_no_location_is_bisected_with_the_full_build() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.commands.build = "true".into();
    repo.train.full_build_command = "[ {jobs} = 8 ] && test ! -e tests/broken".into();
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let b = feature(&f.repo, "feat-b", &[("tests/broken", "x\n")]);
    let c = feature(&f.repo, "feat-c", &[("c.txt", "c\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, 30);
    accept(&store, "u-b", "feat-b", &b, 20);
    accept(&store, "u-c", "feat-c", &c, 10);
    let v = run(&repo, &mut store);
    assert_eq!(merged(&v), vec!["u-a".to_string(), "u-c".to_string()]);
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending);
    let events = train_summaries(&store);
    assert!(events.iter().any(|s| s.contains("culprit u-b") && s.ends_with("build broke after merge")), "{events:?}");
}

/// D-103: without `full_build_command` the build step is unchanged (the default target passes), and
/// a bar whose own build breaks fails the train naming the first compile error, not the generic text.
#[test]
fn without_the_key_a_bar_build_break_names_the_compile_error() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.commands.build = "true".into();
    repo.train.bar_command = r#"if [ -e tests/T.cpp ]; then echo "tests/src/core/ExportWavWriteErrorTest.cpp:267:2: error: '#endif' without '#if'"; exit 2; fi; echo '100% tests passed, 0 tests failed out of 2'"#.into();
    let b = feature(&f.repo, "feat-b", &[("tests/T.cpp", "#endif\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-b", "feat-b", &b, 10);
    match run(&repo, &mut store) {
        TrainVerdict::Failed { reason } => assert_eq!(
            reason,
            "bar build failed: tests/src/core/ExportWavWriteErrorTest.cpp:267: '#endif' without '#if'; set [train] full_build_command so the train can blame the merge"
        ),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(status(&store, "u-b"), UnitStatus::Accepted, "nobody is blamed by the bar");
}
