//! D-168: a train worktree left dirty (2026-11-24: a full disk let `git checkout <base>` rewrite the
//! files but not HEAD or the index, and every later train postponed for 9 hours). The train cleans its
//! own leftovers (a train branch or a detached head) after saving them, leaves any other branch alone,
//! keeps the attempt record while a cleanup did not finish, and `kads health` sees the streak.

use chrono::{Duration, Utc};
use kads_core::config::repo::{GateCfg, RepoFile, RepoSection};
use kads_core::model::{EventKind, UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, EventRecord, Unit};
use kads_store::{EventFilter, Store};
use kads_train::train::{dirty_streak, is_train_head, DIRTY_REASON};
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

/// main: base.txt, shared.txt and a .gitignore that ignores build/. fix from main, checked out, with
/// an ignored build tree that must survive every clean-up.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    write(&repo, "base.txt", "base\n");
    write(&repo, "shared.txt", "line\n");
    write(&repo, ".gitignore", "build/\n");
    commit(&repo, "init");
    git(&repo, &["branch", "fix", "main"]);
    git(&repo, &["checkout", "-q", "fix"]);
    write(&repo, "build/keep.o", "object\n");
    Fixture { dir, repo }
}

fn feature(repo: &Path, branch: &str, files: &[(&str, &str)]) -> String {
    let back = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(repo, &["checkout", "-q", "-b", branch, "main"]);
    for (f, text) in files {
        write(repo, f, text);
    }
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", &back]);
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

fn accept(store: &Store, unit: &str, branch: &str, head: &str) {
    let at = Utc::now() - Duration::minutes(10);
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
    let mut u = Unit::new(unit, UnitKind::Bug, unit.to_string(), at);
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
}

fn run_with(repo: &RepoFile, store: &mut Store, disk_free_gb: Option<f64>) -> TrainVerdict {
    run_train(TrainCtx { repo, store, now: Utc::now(), force: true, dry_run: false, disk_free_gb, cfg: None, sweep: None }).unwrap()
}

fn run(repo: &RepoFile, store: &mut Store) -> TrainVerdict {
    run_with(repo, store, None)
}

fn head_of(dir: &Path) -> String {
    git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
}

fn porcelain(dir: &Path) -> String {
    git(dir, &["status", "--porcelain"])
}

fn dirty_dirs(f: &Fixture) -> Vec<PathBuf> {
    let root = f.dir.path().join("runs/train");
    let Ok(rd) = fs::read_dir(&root) else { return Vec::new() };
    rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("dirty-"))).collect()
}

fn train_events(store: &Store) -> Vec<EventRecord> {
    store.events(&EventFilter { kind: Some(EventKind::Train), ..Default::default() }).unwrap()
}

/// The incident: HEAD left on the dead train's branch, its tracked files rewritten (to the base's
/// content) and an untracked file next to them. The next train saves the changes, cleans the tree
/// (keeping the ignored build tree), goes back to the fix base and runs.
#[test]
fn a_dirty_train_branch_is_saved_cleaned_and_the_train_runs() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    git(&f.repo, &["checkout", "-q", "-b", "train-7", "fix"]);
    write(&f.repo, "shared.txt", "train-7 content\n");
    commit(&f.repo, "train-7 merge");
    write(&f.repo, "shared.txt", "line\n"); // the base's content, as the half-done checkout left it
    write(&f.repo, "stray.txt", "left behind\n");
    assert!(!porcelain(&f.repo).is_empty());
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a);

    let v = run(&repo, &mut store);
    let TrainVerdict::Promoted { merged, .. } = &v else { panic!("expected Promoted, got {v:?}") };
    assert_eq!(merged, &vec!["u-a".to_string()]);
    assert!(f.repo.join("build/keep.o").exists(), "the ignored build tree survives the clean-up");
    assert!(!f.repo.join("stray.txt").exists(), "untracked files are cleaned");

    let dirs = dirty_dirs(&f);
    assert_eq!(dirs.len(), 1, "one forensics folder: {dirs:?}");
    let patch = fs::read_to_string(dirs[0].join("dirty.patch")).unwrap();
    assert!(patch.contains("shared.txt") && patch.contains("-train-7 content"), "{patch}");
    let status = fs::read_to_string(dirs[0].join("status.txt")).unwrap();
    assert!(status.contains("shared.txt") && status.contains("stray.txt"), "{status}");
    assert_eq!(fs::read_to_string(dirs[0].join("untracked.txt")).unwrap().trim(), "stray.txt");
    assert!(fs::read_to_string(dirs[0].join("head.txt")).unwrap().starts_with("train-7\n"));

    let events = train_events(&store);
    let cleaned = events.iter().find(|e| e.summary.starts_with("train worktree cleaned")).expect("a cleaned event");
    assert!(cleaned.summary.contains(&dirs[0].join("dirty.patch").display().to_string()), "{}", cleaned.summary);
    assert_eq!(cleaned.data["dirty_worktree"]["head"], "train-7");
    assert!(dirty_streak(&store).is_none());
}

/// A detached head is the train's own too (a bisection's); a renamed attempt branch as well.
#[test]
fn train_heads_are_recognised_by_the_template() {
    assert!(is_train_head("050/m0-train-{n}", "050/m0-train-53"));
    assert!(is_train_head("050/m0-train-{n}", "050/m0-train-53-attempt-1764000000"));
    assert!(is_train_head("050/m0-train-{n}", "HEAD"));
    assert!(!is_train_head("050/m0-train-{n}", "050/m0-train-"));
    assert!(!is_train_head("050/m0-train-{n}", "050/m0-train-53x"));
    assert!(!is_train_head("050/m0-train-{n}", "docs/fork-readme"));
    assert!(!is_train_head("050/m0-train-{n}", "050/features-2026-10-06"));
    assert!(!is_train_head("", "train-1"));
}

/// Any other branch may be a person's work: the train postpones exactly as before and touches nothing.
#[test]
fn a_dirty_tree_on_another_branch_still_postpones_and_is_untouched() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    git(&f.repo, &["checkout", "-q", "-b", "owner-work", "fix"]);
    write(&f.repo, "shared.txt", "half-written idea\n");
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a);
    for _ in 0..2 {
        match run(&repo, &mut store) {
            TrainVerdict::Postponed { reason, clears } => {
                assert_eq!(reason, DIRTY_REASON);
                assert_eq!(clears, "clean or reset the train worktree");
            }
            other => panic!("expected Postponed, got {other:?}"),
        }
    }
    assert_eq!(head_of(&f.repo), "owner-work");
    assert_eq!(fs::read_to_string(f.repo.join("shared.txt")).unwrap(), "half-written idea\n");
    assert!(dirty_dirs(&f).is_empty(), "nothing saved: nothing was cleaned");
    let streak = dirty_streak(&store).expect("a streak");
    assert_eq!(streak.count, 2);
    assert_eq!(streak.reason, DIRTY_REASON);
}

/// Below the disk floor the train neither cleans nor saves anything (no git write before the floor).
#[test]
fn a_dirty_train_branch_is_not_cleaned_below_the_disk_floor() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    git(&f.repo, &["checkout", "-q", "-b", "train-3", "fix"]);
    write(&f.repo, "shared.txt", "dirt\n");
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a);
    match run_with(&repo, &mut store, Some(1.0)) {
        TrainVerdict::Postponed { reason, .. } => {
            assert!(reason.starts_with(DIRTY_REASON) && reason.contains("not cleaned: only 1.0 GB free"), "{reason}");
        }
        other => panic!("expected Postponed, got {other:?}"),
    }
    assert_eq!(head_of(&f.repo), "train-3");
    assert!(!porcelain(&f.repo).is_empty());
    assert!(dirty_dirs(&f).is_empty());
}

/// A cleaning step that fails postpones with a reason that says so; the changes are saved first.
#[test]
fn a_cleaning_step_that_fails_postpones_and_says_so() {
    let f = fixture();
    let repo = cfg(&f);
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    git(&f.repo, &["checkout", "-q", "-b", "train-3", "fix"]);
    write(&f.repo, "shared.txt", "dirt\n");
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a);
    // A fix base git cannot check out stands in for a checkout that fails (ENOSPC on 2026-11-24).
    store.kv_set("fix_base", "gone", Utc::now()).unwrap();
    match run(&repo, &mut store) {
        TrainVerdict::Postponed { reason, clears } => {
            assert!(reason.starts_with(DIRTY_REASON) && reason.contains("cleaning failed at git checkout -q gone"), "{reason}");
            assert!(clears.contains("changes saved in"), "{clears}");
        }
        other => panic!("expected Postponed, got {other:?}"),
    }
    let dirs = dirty_dirs(&f);
    assert_eq!(dirs.len(), 1, "saved before the clean-up began");
    assert!(fs::read_to_string(dirs[0].join("dirty.patch")).unwrap().contains("+dirt"));
    assert_eq!(dirty_streak(&store).expect("streak").count, 1);
}

/// A train whose own cleanup cannot switch back (a lock here; a full disk in the incident) says so,
/// never claims it switched back, and keeps its attempt record; the next train cleans it up without a
/// second `trains` row.
#[test]
fn the_attempt_record_is_kept_while_the_worktree_is_left_dirty() {
    let f = fixture();
    let mut repo = cfg(&f);
    repo.gate = vec![GateCfg {
        name: "breaks-the-tree".into(),
        command: "echo dirt >> shared.txt; touch \"$(git rev-parse --git-dir)/index.lock\"; exit 1".into(),
        ..GateCfg::default()
    }];
    let a = feature(&f.repo, "feat-a", &[("a.txt", "a\n")]);
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a);

    match run(&repo, &mut store) {
        TrainVerdict::Failed { reason } => {
            assert!(reason.contains("gate breaks-the-tree exited 1"), "{reason}");
            assert!(reason.contains("could not be switched back to fix"), "{reason}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let rec: serde_json::Value = serde_json::from_str(&store.kv_get("train.attempt").unwrap().expect("record kept")).unwrap();
    assert_eq!(rec["name"], "train-1");
    assert!(rec["left"].as_str().unwrap().starts_with("dirty"), "{rec}");
    assert!(train_events(&store).iter().any(|e| e.summary.contains("the attempt record is kept")));
    assert_eq!(store.kv_get("train.lock").unwrap(), None, "the lock is released all the same");

    // The lock goes (the disk is freed); the next train's recovery saves and cleans the tree.
    fs::remove_file(f.repo.join(".git/index.lock")).unwrap();
    repo.gate.clear();
    let _ = run(&repo, &mut store);
    assert_eq!(store.kv_get("train.attempt").unwrap(), None);
    let logs = PathBuf::from(rec["logs"].as_str().unwrap());
    let patch = fs::read_to_string(logs.join("left-dirty/dirty.patch")).unwrap();
    assert!(patch.contains("+dirt"), "{patch}");
    let rows: i64 = store.conn().query_row("SELECT COUNT(*) FROM trains WHERE name = 'train-1'", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1, "the recovery adds no second row for train-1");
    assert!(train_events(&store).iter().any(|e| e.summary.starts_with("train train-1 the worktree was left dirty")));
}
