//! D-166: `[train] after_promote`, the command a promoted train runs once (installing its build).
//! Each test promotes a real train in a throwaway git repository with a fake hook script that
//! succeeds, fails, hangs or cannot start, and checks the promotion stands, the kv record, the
//! `train` event, the notice and what `kads why --train` / `kads health` read.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::repo::{RepoFile, RepoSection};
use kads_core::model::{EventKind, UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, Unit};
use kads_store::{EventFilter, Store};
use kads_train::integrated::{hook_state, hook_why_line, HookRecord, HookState, HOOK_KEY, HOOK_TAIL_LINES};
use kads_train::{run_train, TrainCtx, TrainVerdict};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    repo_dir: PathBuf,
    runs: PathBuf,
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

/// `main` with one file, `fix` from it (checked out), and two accepted feature branches.
fn fixture(store: &Store) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    git(&repo_dir, &["config", "user.name", "train-test"]);
    git(&repo_dir, &["config", "user.email", "train-test@example.invalid"]);
    write(&repo_dir, "base.txt", "base\n");
    commit(&repo_dir, "init");
    git(&repo_dir, &["branch", "fix", "main"]);
    git(&repo_dir, &["checkout", "-q", "fix"]);
    let now = Utc::now();
    for (unit, branch) in [("u-a", "feat-a"), ("u-b", "feat-b")] {
        git(&repo_dir, &["checkout", "-q", "-b", branch, "main"]);
        write(&repo_dir, &format!("{branch}.txt"), "x\n");
        let head = commit(&repo_dir, branch);
        git(&repo_dir, &["checkout", "-q", "fix"]);
        accept(store, unit, branch, &head, now - Duration::hours(1));
    }
    let runs = dir.path().join("runs");
    Fixture { dir, repo_dir, runs }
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
    let mut u = Unit::new(unit, UnitKind::Bug, format!("fix {unit}"), at);
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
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

/// An executable shell script outside the repository (so the worktree stays clean).
fn script(f: &Fixture, name: &str, body: &str) -> String {
    let p = f.dir.path().join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p.display().to_string()
}

fn promote(repo: &RepoFile, store: &mut Store) -> (String, String) {
    let v = run_train(TrainCtx {
        repo,
        store,
        now: Utc::now(),
        force: true,
        dry_run: false,
        disk_free_gb: None,
        cfg: None,
        sweep: None,
    })
    .unwrap();
    match v {
        TrainVerdict::Promoted { train, sha, .. } => (train, sha),
        other => panic!("expected Promoted, got {other:?}"),
    }
}

fn record(store: &Store) -> HookRecord {
    serde_json::from_str(&store.kv_get(HOOK_KEY).unwrap().expect("hook record")).unwrap()
}

fn events(store: &Store, kind: EventKind) -> Vec<kads_core::records::EventRecord> {
    store.events(&EventFilter { kind: Some(kind), limit: Some(100), ..Default::default() }).unwrap()
}

fn hook_events(store: &Store) -> Vec<kads_core::records::EventRecord> {
    events(store, EventKind::Train).into_iter().filter(|e| e.summary.contains("after_promote")).collect()
}

fn assert_still_promoted(store: &Store, train: &str) {
    assert_eq!(store.kv_get("fix_base").unwrap().as_deref(), Some(train), "the fix base moved to the train");
    for u in ["u-a", "u-b"] {
        assert_eq!(store.get_unit(u).unwrap().unwrap().status, UnitStatus::Integrated, "{u} integrated");
    }
}

#[test]
fn after_promote_success_fills_placeholders_and_runs_in_the_train_worktree() {
    let mut store = Store::open_in_memory().unwrap();
    let f = fixture(&store);
    let out = f.dir.path().join("hook.out");
    let hook = script(&f, "pin.sh", &format!("pwd > '{0}'; for a in \"$@\"; do echo \"$a\" >> '{0}'; done", out.display()));
    let mut repo = repo_cfg(&f);
    repo.train.after_promote = Some(vec![hook, "--train".into(), "{base}".into(), "{sha}".into(), "wt={worktree}".into()]);

    let (train, sha) = promote(&repo, &mut store);

    let lines: Vec<String> = fs::read_to_string(&out).unwrap().lines().map(str::to_string).collect();
    let wt = f.repo_dir.display().to_string();
    assert_eq!(
        fs::canonicalize(&lines[0]).unwrap(),
        fs::canonicalize(&f.repo_dir).unwrap(),
        "cwd is the train worktree"
    );
    assert_eq!(lines[1..], ["--train".to_string(), train.clone(), sha.clone(), format!("wt={wt}")]);
    assert_still_promoted(&store, &train);
    let rec = record(&store);
    assert_eq!((rec.base.as_str(), rec.sha.as_str(), rec.rc, rec.timed_out), (train.as_str(), sha.as_str(), 0, false));
    assert!(!rec.finished_at.is_empty());
    let ev = hook_events(&store);
    assert_eq!(ev.len(), 1, "one train event: {ev:?}");
    assert!(ev[0].summary.contains("succeeded"), "{}", ev[0].summary);
    assert!(events(&store, EventKind::Notify).is_empty(), "no notice on success");
    assert!(matches!(hook_state(&store, &repo), HookState::Ok(_)));
    assert!(hook_why_line(&store, &repo).starts_with(&format!("after_promote: ok for {train}")));
}

#[test]
fn after_promote_failure_keeps_the_promotion_records_the_tail_and_notifies_once() {
    let mut store = Store::open_in_memory().unwrap();
    let f = fixture(&store);
    let hook = script(&f, "fail.sh", "i=1; while [ $i -le 50 ]; do echo \"line $i\"; i=$((i+1)); done; echo 'install failed' >&2; exit 3");
    let mut repo = repo_cfg(&f);
    repo.train.after_promote = Some(vec![hook, "{base}".into()]);

    let (train, _) = promote(&repo, &mut store);

    assert_still_promoted(&store, &train);
    let rec = record(&store);
    assert_eq!((rec.rc, rec.timed_out), (3, false));
    let ev = hook_events(&store);
    assert_eq!(ev.len(), 1);
    assert!(ev[0].summary.contains("failed (rc 3)"), "{}", ev[0].summary);
    let tail = ev[0].data["after_promote"]["tail"].as_array().expect("tail").clone();
    assert_eq!(tail.len(), HOOK_TAIL_LINES);
    assert_eq!(tail.last().unwrap(), "install failed");
    assert_eq!(tail[0], "line 12", "the last 40 lines");
    assert_eq!(ev[0].data["after_promote"]["rc"], 3);
    let notices = events(&store, EventKind::Notify);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].summary.contains(&train) && notices[0].summary.contains("install failed"), "{}", notices[0].summary);
    assert_eq!(notices[0].data["severity"], "pipeline");
    assert!(matches!(hook_state(&store, &repo), HookState::Failed(_)));
    assert!(hook_why_line(&store, &repo).contains("FAILED"));
}

#[test]
fn after_promote_that_hangs_is_killed_with_its_children_at_the_timeout() {
    let mut store = Store::open_in_memory().unwrap();
    let f = fixture(&store);
    let marker = f.dir.path().join("child-survived");
    let hook = script(&f, "hang.sh", &format!("(sleep 3; touch '{}') & sleep 60", marker.display()));
    let mut repo = repo_cfg(&f);
    repo.train.after_promote = Some(vec![hook]);
    repo.train.after_promote_timeout = "1s".into();

    let started = Instant::now();
    let (train, _) = promote(&repo, &mut store);
    assert!(started.elapsed().as_secs() < 30, "the train did not wait for the hook: {:?}", started.elapsed());

    assert_still_promoted(&store, &train);
    let rec = record(&store);
    assert_eq!((rec.rc, rec.timed_out), (124, true));
    assert!(hook_events(&store)[0].summary.contains("timed out"));
    assert_eq!(events(&store, EventKind::Notify).len(), 1);
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert!(!marker.exists(), "the hook's process group was killed");
    assert!(matches!(hook_state(&store, &repo), HookState::Failed(_)));
}

#[test]
fn after_promote_that_cannot_start_is_a_failure_not_a_failed_train() {
    let mut store = Store::open_in_memory().unwrap();
    let f = fixture(&store);
    let mut repo = repo_cfg(&f);
    repo.train.after_promote = Some(vec![f.dir.path().join("no-such-program").display().to_string()]);

    let (train, _) = promote(&repo, &mut store);

    assert_still_promoted(&store, &train);
    assert_eq!(record(&store).rc, 127);
    assert_eq!(events(&store, EventKind::Notify).len(), 1);
}

#[test]
fn no_after_promote_runs_nothing_and_reads_off() {
    let mut store = Store::open_in_memory().unwrap();
    let f = fixture(&store);
    let repo = repo_cfg(&f);

    let (train, _) = promote(&repo, &mut store);

    assert_still_promoted(&store, &train);
    assert_eq!(store.kv_get(HOOK_KEY).unwrap(), None);
    assert!(hook_events(&store).is_empty());
    assert_eq!(hook_state(&store, &repo), HookState::Off);
    assert_eq!(hook_why_line(&store, &repo), "after_promote: not configured");
}

#[test]
fn a_fix_base_with_no_run_of_its_own_reads_not_run() {
    let store = Store::open_in_memory().unwrap();
    let mut repo = RepoFile::default();
    repo.train.after_promote = Some(vec!["pin".into(), "{base}".into()]);
    assert_eq!(hook_state(&store, &repo), HookState::NoBase);

    // The incident: the base moved on (train 52) while the last install was for train 35.
    let now = Utc::now();
    let old = HookRecord {
        base: "050/m0-train-35".into(),
        sha: "abc".into(),
        rc: 0,
        timed_out: false,
        started_at: "2026-11-18T00:00:00Z".into(),
        finished_at: "2026-11-18T00:01:00Z".into(),
        argv: vec!["pin".into(), "050/m0-train-35".into()],
        log: "/x".into(),
    };
    store.kv_set(HOOK_KEY, &serde_json::to_string(&old).unwrap(), now).unwrap();
    store.kv_set("fix_base", "050/m0-train-52", now).unwrap();
    match hook_state(&store, &repo) {
        HookState::NotRun { base, last } => {
            assert_eq!(base, "050/m0-train-52");
            assert_eq!(last.unwrap().base, "050/m0-train-35");
        }
        other => panic!("expected NotRun, got {other:?}"),
    }
    assert!(hook_why_line(&store, &repo).contains("NOT RUN for the current fix base 050/m0-train-52"));
}
