//! D-161 / D-162: a unit worktree that is not a real worktree root never lets git reach the
//! repository around it, and a machine failure re-queues the unit instead of blaming it.
//!
//! The incident (2026-11-24 23:19): `kads-3503/` held only `build/`, no `.git`; its parent directory
//! was the owner's own repository with uncommitted work, and `git stash push -u` run "in" the unit
//! worktree stashed 14,234 of the owner's files.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_adapters::{AccountSpec, Caps, CancelToken, FakeAdapter, FakeStep};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{Unit, INFRA_REST_TARGET};
use kads_job::checks;
use kads_job::infra;
use kads_job::ledger;
use kads_job::run::{run_fix, FixJob, FixOutcome};
use kads_store::{EventFilter, Store};
use serde_json::json;
use tempfile::TempDir;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 24, 23, 19, 0).unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
    /// The worktree root, which is itself the owner's repository with uncommitted work.
    owner: PathBuf,
    cfg: ConfigSet,
}

/// The source repository, and a worktree root that is a git repository with one committed file,
/// one modified tracked file and one untracked file (the owner's workspace).
fn fixture(prepare: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("product");
    let owner = dir.path().join("program");
    let cfg_dir = dir.path().join("config");
    for d in [&repo, &owner, &cfg_dir] {
        fs::create_dir_all(d).unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/lib.txt"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);

    git(&owner, &["init", "-q"]);
    fs::write(owner.join("notes.md"), "committed\n").unwrap();
    git(&owner, &["add", "-A"]);
    git(&owner, &["commit", "-q", "-m", "owner"]);
    fs::write(owner.join("notes.md"), "owner's uncommitted edit\n").unwrap();
    fs::write(owner.join("draft.txt"), "owner's untracked file\n").unwrap();

    let mut sources = BTreeMap::new();
    sources.insert(
        "repo.toml".to_string(),
        format!(
            r#"
[repo]
name = "test"
path = "{}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[commands]
prepare = "{prepare}"

[report]
dir = "reports"

[product]
description = "a test product"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = "sh tests/t.sh"
timeout_s = 60
"#,
            repo.display(),
            owner.display(),
        ),
    );
    sources.insert(
        "tiers.toml".to_string(),
        r#"
[[tier]]
name = "bug-easy"
kind = "bug"

[ladder]
bug = ["bug-easy", "defer"]
"#
        .to_string(),
    );
    let cfg = from_sources(&cfg_dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    Fixture { dir, repo, owner, cfg }
}

fn unit(id: &str, round: u32) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("Unit {id}"), t0());
    u.tier = Some("bug-easy".to_string());
    u.round = round;
    u.data = json!({ "text": "src/lib.txt still says base", "acceptance": "src/lib.txt reads fixed" });
    u
}

fn account(fx: &Fixture) -> AccountSpec {
    AccountSpec {
        name: "work".to_string(),
        config_dir: fx.dir.path().join("cfg-work"),
        allow_default_dir: false,
        check_config_dir: false,
        identity_command: Vec::new(),
        expect_identity: String::new(),
    }
}

fn fix_at(fx: &Fixture, store: &mut Store, runner: &FakeAdapter, id: &str, now: DateTime<Utc>) -> FixOutcome {
    run_fix(FixJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: "fix-1".to_string(),
        unit: id.to_string(),
        model: "claude-a".to_string(),
        account: Some(account(fx)),
        caps: Caps::default(),
        now,
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_fix failed: {e:#}"))
}

/// The owner's repository is exactly as the fixture left it: nothing stashed, both edits on disk.
fn assert_owner_untouched(owner: &Path) {
    assert_eq!(git(owner, &["stash", "list"]), "", "the owner's repository has a stash");
    assert_eq!(fs::read_to_string(owner.join("notes.md")).unwrap(), "owner's uncommitted edit\n");
    assert_eq!(fs::read_to_string(owner.join("draft.txt")).unwrap(), "owner's untracked file\n");
}

fn notices(store: &Store) -> Vec<kads_core::records::EventRecord> {
    store.events(&EventFilter { kind: Some(EventKind::Notify), ..Default::default() }).unwrap()
}

/// `<worktree_root>/kads-<unit>` with only a `build/` directory, as after the disk-full crash.
fn broken_worktree(fx: &Fixture, id: &str) -> PathBuf {
    let wt = fx.owner.join(format!("kads-{id}"));
    fs::create_dir_all(wt.join("build")).unwrap();
    fs::write(wt.join("build/CMakeCache.txt"), "cache\n").unwrap();
    fs::write(wt.join("leftover.txt"), "dirty\n").unwrap();
    wt
}

#[test]
fn mutating_git_in_a_directory_without_git_is_refused_and_never_reaches_the_parent_repo() {
    let fx = fixture("");
    let child = broken_worktree(&fx, "3503");
    let err = checks::git(&child, &["stash", "push", "-u", "-m", "kads-pre"]).unwrap_err();
    assert!(format!("{err:#}").contains("refusing to run git here"), "{err:#}");
    assert!(format!("{err:#}").contains("has no .git"), "{err:#}");
    for args in [&["reset", "--hard"][..], &["clean", "-fdx"], &["checkout", "--", "."], &["-c", "a=b", "merge", "main"]] {
        assert!(checks::git(&child, args).is_err(), "{args:?} ran");
    }
    // Reading commands are fenced at the parent too: git finds no repository instead of the owner's.
    let status = checks::git(&child, &["status", "--porcelain"]).unwrap_err();
    assert!(format!("{status:#}").contains("not a git repository"), "{status:#}");
    assert_owner_untouched(&fx.owner);
    assert!(kads_adapters::gitsafe::assert_worktree_root(&fx.owner).is_ok());
    assert!(kads_adapters::gitsafe::assert_worktree_root(&fx.repo).is_ok());
}

#[test]
fn a_subdirectory_of_a_repository_is_not_a_worktree_root() {
    let fx = fixture("");
    fs::create_dir_all(fx.repo.join("src/inner/.git")).unwrap();
    // `.git` is there but is not a repository: git names no top level for it.
    let problem = kads_adapters::gitsafe::worktree_root_problem(&fx.repo.join("src/inner")).expect("a problem");
    assert!(problem.contains("rev-parse"), "{problem}");
    assert!(checks::git(&fx.repo.join("src/inner"), &["reset", "--hard"]).is_err());
}

#[test]
fn a_broken_unit_worktree_is_moved_aside_and_made_again_and_the_owner_repo_is_untouched() {
    let fx = fixture("");
    let wt = broken_worktree(&fx, "3503");
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("3503", 0)).unwrap();
    // The session writes nothing: the point is what happens before it.
    let runner = FakeAdapter::new(vec![FakeStep::default()]);

    let out = fix_at(&fx, &mut store, &runner, "3503", t0());
    assert_eq!(out, FixOutcome::Retry { round: 1 }, "the session ran on a fresh worktree");
    assert_eq!(runner.calls().len(), 1);

    assert_owner_untouched(&fx.owner);
    // The new worktree is a real one on the unit's branch.
    assert!(wt.join(".git").is_file(), "worktree made again");
    assert!(kads_adapters::gitsafe::worktree_root_problem(&wt).is_none());
    assert_eq!(fs::read_to_string(wt.join("src/lib.txt")).unwrap(), "base\n");
    // The broken directory was moved, not deleted.
    let broken: Vec<PathBuf> = fs::read_dir(fx.owner.join(".kads-broken")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(broken.len(), 1, "{broken:?}");
    let name = broken[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("kads-3503-"), "{name}");
    assert_eq!(fs::read_to_string(broken[0].join("build/CMakeCache.txt")).unwrap(), "cache\n");
    assert_eq!(fs::read_to_string(broken[0].join("leftover.txt")).unwrap(), "dirty\n");

    let events = store.events(&EventFilter { kind: Some(EventKind::Housekeeping), ..Default::default() }).unwrap();
    assert!(
        events.iter().any(|e| e.summary.contains("broken worktree") && e.summary.contains(".kads-broken")),
        "{:?}",
        events.iter().map(|e| e.summary.clone()).collect::<Vec<_>>()
    );
    // Not blamed: no hold, no blocked-build.
    let u = store.get_unit("3503").unwrap().unwrap();
    assert_ne!(u.status, UnitStatus::BlockedBuild);
}

#[test]
fn a_disk_full_prepare_requeues_the_unit_and_pauses_dispatch_with_one_notice() {
    let fx = fixture("echo 'cmake: write error: No space left on device' >&2; exit 1");
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("608", 2)).unwrap();
    let runner = FakeAdapter::new(vec![FakeStep::default(), FakeStep::default()]);

    let out = fix_at(&fx, &mut store, &runner, "608", t0());
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "infra: disk full".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued, "back in the queue, not blocked-build");
    assert_eq!(u.round, 2, "the round is kept");
    assert_eq!(u.lane, None);
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 0, "not a counted attempt");
    assert!(runner.calls().is_empty(), "no session started");

    let rest = store.rests().unwrap().into_iter().find(|r| r.target == INFRA_REST_TARGET).expect("infra hold");
    assert_eq!(rest.until, t0() + Duration::minutes(10));
    assert!(rest.reason.contains("disk full"), "{}", rest.reason);
    assert_eq!(notices(&store).len(), 1);
    assert_eq!(notices(&store)[0].data["category"], "pipeline");

    // A second failure while the hold runs is the same incident: same hold, no second notice.
    let out = fix_at(&fx, &mut store, &runner, "608", t0() + Duration::minutes(2));
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "infra: disk full".to_string() });
    let rest = store.rests().unwrap().into_iter().find(|r| r.target == INFRA_REST_TARGET).unwrap();
    assert_eq!(rest.until, t0() + Duration::minutes(10));
    assert_eq!(notices(&store).len(), 1);

    // After the hold ends, a repeat doubles it and notifies again.
    let later = t0() + Duration::minutes(15);
    fix_at(&fx, &mut store, &runner, "608", later);
    let rest = store.rests().unwrap().into_iter().find(|r| r.target == INFRA_REST_TARGET).unwrap();
    assert_eq!(rest.until, later + Duration::minutes(20));
    assert_eq!(notices(&store).len(), 2);
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::Queued);
}

#[test]
fn a_prepare_that_fails_for_the_unit_still_holds_blocked_build() {
    let fx = fixture("echo 'error: undefined reference to foo' >&2; exit 2");
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("608", 0)).unwrap();
    let runner = FakeAdapter::new(vec![FakeStep::default()]);
    let out = fix_at(&fx, &mut store, &runner, "608", t0());
    assert!(matches!(out, FixOutcome::Held { status: UnitStatus::BlockedBuild, .. }), "{out:?}");
    assert!(store.rests().unwrap().iter().all(|r| r.target != INFRA_REST_TARGET));
}

#[test]
fn a_stale_index_lock_is_removed_and_a_fresh_one_is_kept() {
    let fx = fixture("");
    let wt = fx.dir.path().join("wt");
    git(&fx.repo, &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "b1", "main"]);
    let gitdir = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]));
    let lock = gitdir.join("index.lock");

    fs::write(&lock, "").unwrap();
    assert_eq!(infra::clear_stale_index_lock_aged(&wt, StdDuration::from_secs(600)), None, "a fresh lock is kept");
    assert!(lock.exists());

    // Eleven minutes old.
    let old = std::time::SystemTime::now() - StdDuration::from_secs(660);
    fs::File::options().write(true).open(&lock).unwrap().set_modified(old).unwrap();
    let store = Store::open_in_memory().unwrap();
    let removed = infra::clear_stale_index_lock(&store, "u1", &wt, t0()).unwrap();
    assert_eq!(removed.as_deref(), Some(lock.as_path()));
    assert!(!lock.exists());
    let events = store.events(&EventFilter { kind: Some(EventKind::Housekeeping), ..Default::default() }).unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].summary.contains("index.lock"), "{}", events[0].summary);
}
