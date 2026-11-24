//! D-140: a branch a train takes off because a test was pinned on it is handed to the supervise step
//! (`data.job = "culprit"`) once per (unit, head) with `[train.handoff] culprits` on; a verified repair
//! made for it brings it back to the next train; and a unit whose current status is not `accepted`
//! (parked, rework, queued again) is never a train candidate, whatever its old accepted rows say.
//! The trains run for real on a throwaway repository; the config is the instance's, read-only.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::repo::{RepairCfg, RepoFile, RepoSection};
use kads_core::config::ConfigSet;
use kads_core::prompt::{compose_role, render_composition_in, PromptContext};
use kads_core::model::{UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, Unit};
use kads_store::{Store, REPAIR_PENDING, REPAIR_PROMOTED, REPAIR_SET_ASIDE};
use kads_train::handoff;
use kads_train::repair::{self, Attempt, Job, Runner};
use kads_train::{run_train, TrainCtx, TrainVerdict};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// A fix base in the production shape (a base named `fix` would clash with the `fix/<id>` repair branches).
const BASE: &str = "050/m0-train-25";
/// The bar fails `test_shared` while shared.txt says "broken"; the focused test is the same check.
const BAR: &str = r#"if grep -q broken shared.txt; then echo '  1/2 Test #1: test_shared ..........***Failed    0.01 sec'; echo '50% tests passed, 1 tests failed out of 2'; exit 1; fi; echo '100% tests passed, 0 tests failed out of 2'"#;
const FOCUSED: &str = "! grep -q broken shared.txt";

fn instance_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene")
}

fn instance() -> ConfigSet {
    let mut set = ConfigSet::load(&instance_dir()).unwrap_or_else(|e| panic!("instance config rejected: {e:?}"));
    set.policy.sweep_gate.enabled = false;
    set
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

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
}

/// main: base.txt and shared.txt; the fix base is cut from it and checked out.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "train-test"]);
    git(&repo, &["config", "user.email", "train-test@example.invalid"]);
    write(&repo.join("base.txt"), "base\n");
    write(&repo.join("shared.txt"), "line\n");
    commit(&repo, "init");
    git(&repo, &["branch", BASE, "main"]);
    git(&repo, &["checkout", "-q", BASE]);
    Fixture { dir, repo }
}

fn feature(repo: &Path, branch: &str, file: &str, text: &str) -> String {
    git(repo, &["checkout", "-q", "-b", branch, "main"]);
    write(&repo.join(file), text);
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", BASE]);
    head
}

fn repair_cfg(f: &Fixture) -> RepairCfg {
    RepairCfg { enabled: true, trees_dir: f.dir.path().join("repair-trees").display().to_string(), ..RepairCfg::default() }
}

fn repo_cfg(f: &Fixture, culprits: bool) -> RepoFile {
    let mut r = RepoFile {
        repo: RepoSection {
            name: "train-test".into(),
            path: f.repo.display().to_string(),
            base_branch: "main".into(),
            fix_base: BASE.into(),
            worktree_root: String::new(),
            upstream_base: None,
        },
        ..RepoFile::default()
    };
    r.branches.train = "050/m0-train-{n}".into();
    r.paths.runs_dir = f.dir.path().join("runs").display().to_string();
    r.commands.build = "true".into();
    r.commands.test_focused = FOCUSED.into();
    r.train.min_candidates = 1;
    r.train.bar_command = BAR.into();
    r.train.handoff.enabled = true;
    r.train.handoff.culprits = culprits;
    r.repair = repair_cfg(f);
    r
}

/// An accepted row, and its unit as the review job leaves it (`accepted`, `head_after` = the head).
fn accept(store: &Store, unit: &str, kind: UnitKind, branch: &str, head: &str, at: DateTime<Utc>) {
    store
        .add_accepted(&AcceptedRow {
            unit: unit.into(),
            branch: branch.into(),
            head: head.into(),
            verdict: Verdict::Accept,
            title: format!("fix {unit}"),
            reviewer: "reviewer".into(),
            kind,
            ci: false,
            at,
            batch_of: None,
        })
        .unwrap();
    let mut u = store.get_unit(unit).unwrap().unwrap_or_else(|| Unit::new(unit, kind, format!("fix {unit}"), at));
    u.status = UnitStatus::Accepted;
    u.data["head_after"] = json!(head);
    store.upsert_unit(&u).unwrap();
}

fn set_status(store: &Store, unit: &str, status: UnitStatus) {
    let mut u = store.get_unit(unit).unwrap().unwrap();
    u.status = status;
    store.upsert_unit(&u).unwrap();
}

fn status(store: &Store, unit: &str) -> UnitStatus {
    store.get_unit(unit).unwrap().unwrap().status
}

fn run(repo: &RepoFile, set: &ConfigSet, store: &mut Store, now: DateTime<Utc>) -> TrainVerdict {
    run_train(TrainCtx { repo, store, now, force: true, dry_run: false, disk_free_gb: None, cfg: Some(set), sweep: None }).unwrap()
}

fn promoted(v: TrainVerdict) -> (String, Vec<String>) {
    match v {
        TrainVerdict::Promoted { train, merged, .. } => (train, merged),
        other => panic!("expected Promoted, got {other:?}"),
    }
}

/// The culprit hand-off units in the store.
fn culprit_units(store: &Store) -> Vec<Unit> {
    store
        .units_shared()
        .unwrap()
        .iter()
        .filter(|u| u.data.get("job").and_then(|j| j.as_str()) == Some(handoff::JOB_CULPRIT))
        .cloned()
        .collect()
}

struct Pass;

impl Runner for Pass {
    fn run(&self, _argv: &[String], _cwd: &Path, _log: &Path) -> i32 {
        0
    }
}

#[test]
fn a_test_pinned_culprit_is_handed_off_once_per_head_with_its_repair_checkout() {
    let f = fixture();
    let repo = repo_cfg(&f, true);
    let set = instance();
    let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
    let b = feature(&f.repo, "feat-b", "shared.txt", "broken\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", UnitKind::Port, "feat-b", &b, now - Duration::hours(1));

    let (train, merged) = promoted(run(&repo, &set, &mut store, now));
    assert_eq!(merged, vec!["u-a".to_string()], "the culprit is off the train");
    // D-159: a culprit the supervisor takes is not also sent to the fix queue (no port job, no rebase
    // rework): it waits, port-pending, for its repair.
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending, "the supervisor has it; the fix queue does not");
    assert!(store.get_unit("u-b-port").unwrap().is_none(), "no port job");

    let units = culprit_units(&store);
    assert_eq!(units.len(), 1, "exactly one culprit hand-off");
    let h = &units[0];
    assert_eq!(h.step.as_deref(), Some("train-watch"), "the hand-off enters the configured step");
    assert_eq!(h.data["culprit_unit"], "u-b");
    assert_eq!(h.data["culprit_branch"], "feat-b");
    assert_eq!(h.data["culprit_head"], b.as_str());
    assert_eq!(h.data["tests"], json!(["test_shared"]));
    assert_eq!(h.data["reason"], "pinned by test test_shared");
    assert_eq!(h.data["train"], train.as_str());
    assert_eq!(h.data["train_base"], BASE);
    assert_eq!(h.data["base"], train.as_str(), "the repair is queued under the base the next train is cut from");
    assert_eq!(h.data["merges"], json!([{ "branch": "feat-a" }]));
    assert!(Path::new(h.data["bar_log"].as_str().unwrap()).exists(), "bar_log: {}", h.data["bar_log"]);
    assert!(h.data["error_excerpt"].as_str().unwrap().contains("test_shared"));
    // The repair checkout is the train tree WITH the culprit merged.
    let tree = PathBuf::from(h.data["repair_worktree"].as_str().unwrap());
    assert!(tree.starts_with(f.dir.path().join("repair-trees")), "tree: {}", tree.display());
    assert_eq!(fs::read_to_string(tree.join("shared.txt")).unwrap(), "broken\n");
    assert!(tree.join("a.txt").exists(), "the merge before the culprit is in the checkout");
    let source = h.data["source_head"].as_str().unwrap().to_string();
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]), source);
    assert_eq!(git(&f.repo, &["rev-parse", &format!("{source}^2")]), b, "the source head merges the culprit's head");
    assert_eq!(handoff::culprit_of_repair(&store, &source).unwrap(), Some(("u-b".to_string(), b.clone())));

    // The same head pinned again on the next train is not handed off again.
    let c = feature(&f.repo, "feat-c", "c.txt", "c\n");
    accept(&store, "u-c", UnitKind::Bug, "feat-c", &c, now);
    accept(&store, "u-b", UnitKind::Port, "feat-b", &b, now);
    let (_, merged) = promoted(run(&repo, &set, &mut store, now + Duration::hours(3)));
    assert_eq!(merged, vec!["u-c".to_string()]);
    assert_eq!(culprit_units(&store).len(), 1, "no second hand-off for the same head");
    assert_eq!(status(&store, "u-b"), UnitStatus::Rework, "a head pinned again after its hand-off goes to the fix queue, as before");
}

#[test]
fn without_the_culprits_key_or_the_handoff_no_culprit_is_handed_off() {
    for (enabled, culprits) in [(true, false), (false, true)] {
        let f = fixture();
        let mut repo = repo_cfg(&f, culprits);
        repo.train.handoff.enabled = enabled;
        let set = instance();
        let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
        let b = feature(&f.repo, "feat-b", "shared.txt", "broken\n");
        let now = Utc::now();
        let mut store = Store::open_in_memory().unwrap();
        accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(2));
        accept(&store, "u-b", UnitKind::Port, "feat-b", &b, now - Duration::hours(1));
        let (_, merged) = promoted(run(&repo, &set, &mut store, now));
        assert_eq!(merged, vec!["u-a".to_string()]);
        assert!(culprit_units(&store).is_empty(), "enabled {enabled}, culprits {culprits}");
        assert!(store.kv_get(&format!("train.handoff.culprit.u-b.{b}")).unwrap().is_none());
    }
}

#[test]
fn a_verified_culprit_repair_brings_the_parked_culprit_back_and_promotes_it() {
    let f = fixture();
    let repo = repo_cfg(&f, true);
    let set = instance();
    let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
    let b = feature(&f.repo, "feat-b", "shared.txt", "broken\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", UnitKind::Port, "feat-b", &b, now - Duration::hours(1));
    let (train, _) = promoted(run(&repo, &set, &mut store, now));
    let h = culprit_units(&store).pop().expect("handed off");
    // Its budget is spent: the culprit is parked.
    set_status(&store, "u-b", UnitStatus::Parked);

    // Sol repairs it in the checkout and queues the repair under the new base, as the brief says.
    let tree = PathBuf::from(h.data["repair_worktree"].as_str().unwrap());
    let source = h.data["source_head"].as_str().unwrap().to_string();
    write(&tree.join("shared.txt"), "fixed\n");
    let job = Job { base: h.data["base"].as_str().unwrap().to_string(), train: train.clone() };
    let logs = f.dir.path().join("repair-logs");
    let at = Attempt { job: &job, wt: &tree, source_head: &source, logs: &logs };
    let spec = json!({ "summary": "keep shared.txt valid with feat-b", "checks": [{ "kind": "ctest", "regex": "^test_shared$", "targets": ["test_shared"] }] });
    let rec = repair::queue(&mut store, &repair_cfg(&f), &Pass, at, &spec, now).unwrap();
    assert_eq!(rec.status, REPAIR_PENDING);

    let (next, merged) = promoted(run(&repo, &set, &mut store, now + Duration::hours(3)));
    assert_eq!(merged, vec!["u-b".to_string()], "the repair brings its culprit back");
    assert_eq!(status(&store, "u-b"), UnitStatus::Integrated);
    assert_eq!(store.repair(&rec.id).unwrap().unwrap().status, REPAIR_PROMOTED);
    assert_eq!(git(&f.repo, &["show", &format!("{next}:shared.txt")]), "fixed");
}

#[test]
fn a_culprit_repair_that_does_not_clear_the_test_is_set_aside_and_the_culprit_stays_off() {
    let f = fixture();
    let repo = repo_cfg(&f, true);
    let set = instance();
    let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
    let b = feature(&f.repo, "feat-b", "shared.txt", "broken\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", UnitKind::Port, "feat-b", &b, now - Duration::hours(1));
    let (train, _) = promoted(run(&repo, &set, &mut store, now));
    let h = culprit_units(&store).pop().expect("handed off");
    set_status(&store, "u-b", UnitStatus::Parked);

    // A repair that leaves the test failing (it touches another file only).
    let tree = PathBuf::from(h.data["repair_worktree"].as_str().unwrap());
    let source = h.data["source_head"].as_str().unwrap().to_string();
    write(&tree.join("notes.txt"), "tried\n");
    let job = Job { base: h.data["base"].as_str().unwrap().to_string(), train };
    let logs = f.dir.path().join("repair-logs");
    let at = Attempt { job: &job, wt: &tree, source_head: &source, logs: &logs };
    let spec = json!({ "summary": "does not help", "checks": [{ "kind": "ctest", "regex": "^test_shared$", "targets": ["test_shared"] }] });
    let rec = repair::queue(&mut store, &repair_cfg(&f), &Pass, at, &spec, now).unwrap();

    let c = feature(&f.repo, "feat-c", "c.txt", "c\n");
    accept(&store, "u-c", UnitKind::Bug, "feat-c", &c, now);
    let (_, merged) = promoted(run(&repo, &set, &mut store, now + Duration::hours(3)));
    assert_eq!(merged, vec!["u-c".to_string()], "the culprit is pinned and taken off again");
    assert_eq!(store.repair(&rec.id).unwrap().unwrap().status, REPAIR_SET_ASIDE);
    assert_eq!(culprit_units(&store).len(), 1, "the same head is not handed off again");

    // Parked, with its repair set aside: the next train does not pick it up.
    set_status(&store, "u-b", UnitStatus::Parked);
    let d = feature(&f.repo, "feat-d", "d.txt", "d\n");
    accept(&store, "u-d", UnitKind::Bug, "feat-d", &d, now + Duration::hours(4));
    let (_, merged) = promoted(run(&repo, &set, &mut store, now + Duration::hours(5)));
    assert_eq!(merged, vec!["u-d".to_string()]);
    assert_eq!(status(&store, "u-b"), UnitStatus::Parked);
}

#[test]
fn a_unit_that_is_not_accepted_now_is_not_a_candidate_whatever_its_old_accepted_row() {
    // The live loop of 2026-11-20..23: new-p12-221-port was parked (budget spent) and every train still
    // merged its old accepted head, pinned the same test on it and took it off.
    let f = fixture();
    let repo = repo_cfg(&f, false);
    let set = instance();
    let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
    let p = feature(&f.repo, "feat-p", "p.txt", "p\n");
    let r = feature(&f.repo, "feat-r", "r.txt", "r\n");
    let q = feature(&f.repo, "feat-q", "q.txt", "q\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(4));
    accept(&store, "u-p", UnitKind::Port, "feat-p", &p, now - Duration::hours(3));
    accept(&store, "u-r", UnitKind::Port, "feat-r", &r, now - Duration::hours(2));
    accept(&store, "u-q", UnitKind::Bug, "feat-q", &q, now - Duration::hours(1));
    set_status(&store, "u-p", UnitStatus::Parked);
    set_status(&store, "u-r", UnitStatus::Rework);
    set_status(&store, "u-q", UnitStatus::Exhausted);

    let (_, merged) = promoted(run(&repo, &set, &mut store, now));
    assert_eq!(merged, vec!["u-a".to_string()], "only the accepted unit merges");
    assert_eq!(status(&store, "u-p"), UnitStatus::Parked, "a parked unit is left alone");
    assert_eq!(status(&store, "u-r"), UnitStatus::Rework);
    assert_eq!(status(&store, "u-q"), UnitStatus::Exhausted);
}

#[test]
fn a_rework_accepted_again_merges_its_new_head() {
    // A legitimately accepted rework is not dropped: its newest accepted row and status agree.
    let f = fixture();
    let repo = repo_cfg(&f, false);
    let set = instance();
    let old = feature(&f.repo, "feat-w", "w.txt", "w1\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-w", UnitKind::Port, "feat-w", &old, now - Duration::hours(3));
    set_status(&store, "u-w", UnitStatus::Rework);
    git(&f.repo, &["checkout", "-q", "feat-w"]);
    write(&f.repo.join("w.txt"), "w2\n");
    let new = commit(&f.repo, "rework");
    git(&f.repo, &["checkout", "-q", BASE]);
    accept(&store, "u-w", UnitKind::Port, "feat-w", &new, now - Duration::hours(1));

    let (train, merged) = promoted(run(&repo, &set, &mut store, now));
    assert_eq!(merged, vec!["u-w".to_string()]);
    assert_eq!(git(&f.repo, &["show", &format!("{train}:w.txt")]), "w2");
}

#[test]
fn an_accepted_unit_whose_head_moved_since_its_accept_waits() {
    // The newest accepted row names one head and the unit records another (a later run moved it): the
    // row is not the unit's current work.
    let f = fixture();
    let repo = repo_cfg(&f, false);
    let set = instance();
    let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
    let m = feature(&f.repo, "feat-m", "m.txt", "m\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-m", UnitKind::Bug, "feat-m", &m, now - Duration::hours(1));
    let mut u = store.get_unit("u-m").unwrap().unwrap();
    u.data["head_after"] = json!("0123456789abcdef0123456789abcdef01234567");
    store.upsert_unit(&u).unwrap();

    let (_, merged) = promoted(run(&repo, &set, &mut store, now));
    assert_eq!(merged, vec!["u-a".to_string()]);
}

#[test]
fn a_culprit_hand_off_renders_the_culprit_brief() {
    let f = fixture();
    let repo = repo_cfg(&f, true);
    let set = instance();
    let a = feature(&f.repo, "feat-a", "a.txt", "a\n");
    let b = feature(&f.repo, "feat-b", "shared.txt", "broken\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", UnitKind::Bug, "feat-a", &a, now - Duration::hours(2));
    accept(&store, "u-b", UnitKind::Port, "feat-b", &b, now - Duration::hours(1));
    let (train, _) = promoted(run(&repo, &set, &mut store, now));
    let unit = culprit_units(&store).pop().expect("handed off");

    let composition = compose_role(&set, "train-supervise", "").expect("role composes");
    let mut ctx = PromptContext::sample(&set, "train-supervise", Some("train-watch"), "sol-train");
    ctx.unit = serde_json::to_value(&unit).unwrap();
    let prompt = render_composition_in(&composition, &ctx, Some(&instance_dir())).expect("role renders").text;
    assert!(prompt.contains("a CULPRIT, not a failed train"), "the culprit brief is rendered");
    assert!(prompt.contains("Make test_shared pass WITH feat-b merged"));
    assert!(prompt.contains("NEVER weaken"));
    assert!(prompt.contains("\"action\"") && prompt.contains("repair-queue"));
    assert!(prompt.contains(&format!("\"base\": \"{train}\"")), "the repair base is the next train's base");
    assert!(prompt.contains(unit.data["repair_worktree"].as_str().unwrap()));
    assert!(prompt.contains("^test_shared$"), "the pinned test is the required ctest check");
    assert!(!prompt.contains("OWNER UPDATE 2026-11-05"), "not the failure brief");
    assert!(!prompt.contains("{{"), "no unrendered placeholder");
}
