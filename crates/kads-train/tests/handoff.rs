//! The train failure hand-off, the postponement streak and the train watch (D-63). Ported from
//! `qwen/test_train_failure_handoff.py`, `qwen/test_train_watch_postponed.py` and
//! `qwen/test_train_sol_prompt.py`. Test names are the Python names in snake_case where a Python test
//! has the same behaviour. The trains run for real on a throwaway repository; the config is the
//! instance's (`instances/zene`), loaded read-only.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use kads_core::config::repo::{HandoffCfg, RepoFile, RepoSection};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitKind, UnitStatus, Verdict};
use kads_core::prompt::{compose_role, render_composition_in, PromptContext};
use kads_core::records::{AcceptedRow, EventRecord, Unit};
use kads_store::{EventFilter, Store};
use kads_train::doctor;
use kads_train::handoff::{self, Failure};
use kads_train::watch;
use kads_train::{run_train, TrainCtx, TrainVerdict};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// A bar whose output names no test and exits 1: the train fails ("bar exited rc 1 ...").
const FAILING_BAR: &str = "echo 'no ctest summary here'; exit 1";

fn instance_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene")
}

/// The instance's config, read-only, with the Terra sweep gate off (its summaries and git are not
/// under test here).
fn instance() -> ConfigSet {
    let mut set = ConfigSet::load(&instance_dir()).unwrap_or_else(|e| panic!("instance config rejected: {e:?}"));
    set.policy.sweep_gate.enabled = false;
    set
}

struct Fixture {
    _dir: TempDir,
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

/// main: base.txt. fix: created from main, checked out.
fn fixture() -> Fixture {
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
    let runs = dir.path().join("runs");
    Fixture { _dir: dir, repo_dir, runs }
}

/// A feature branch from `main` with one file, then back on `fix`. Returns its head.
fn feature(repo: &Path, branch: &str, file: &str, text: &str) -> String {
    git(repo, &["checkout", "-q", "-b", branch, "main"]);
    write(repo, file, text);
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", "fix"]);
    head
}

/// A repo config for a repository at `path` (no runs directory, no bar).
fn bare_repo(path: &Path) -> RepoFile {
    let mut r = RepoFile {
        repo: RepoSection {
            name: "train-test".into(),
            path: path.display().to_string(),
            base_branch: "main".into(),
            fix_base: "fix".into(),
            worktree_root: String::new(),
            upstream_base: None,
        },
        ..RepoFile::default()
    };
    r.commands.build = "true".into();
    r
}

fn repo_cfg(f: &Fixture, bar: &str) -> RepoFile {
    let mut r = bare_repo(&f.repo_dir);
    r.paths.runs_dir = f.runs.display().to_string();
    r.commands.build = "true".into();
    r.train.min_candidates = 1;
    r.train.bar_command = bar.into();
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

fn run_with(repo: &RepoFile, set: &ConfigSet, store: &mut Store, now: DateTime<Utc>) -> TrainVerdict {
    run_train(TrainCtx { repo, store, now, force: true, dry_run: false, disk_free_gb: None, cfg: Some(set), sweep: None })
        .unwrap()
}

/// The id of the newest `trains` row (the failure id of the train that just ended).
fn newest_train_id(store: &Store) -> i64 {
    store.conn().query_row("SELECT id FROM trains ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap()
}

/// The hand-off unit recorded for a failure, through its dedupe key.
fn handed_off(store: &Store, train: &str, failure_id: i64) -> Option<Unit> {
    let id = store.kv_get(&format!("train.handoff.failure.{train}.{failure_id}")).unwrap()?;
    store.get_unit(&id).unwrap()
}

fn notices(store: &Store) -> Vec<String> {
    store
        .events(&EventFilter { kind: Some(EventKind::Notify), ..EventFilter::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// One postponed or not-due attempt, as `train.rs` writes it.
fn attempt(store: &Store, at: DateTime<Utc>, verdict: &str, reason: &str) {
    let summary = if verdict == "postponed" { format!("train postponed: {reason}") } else { format!("no train due: {reason}") };
    store
        .append_event(
            &EventRecord::new(EventKind::Train, "train", summary)
                .at(at)
                .data(json!({ "train_verdict": verdict, "reason": reason, "base": "fix" })),
        )
        .unwrap();
}

/// A real run's `trains` row (promoted, failed or aborted), inserted as `record_train` does.
fn real_run(store: &Store, name: &str, at: DateTime<Utc>, verdict: &str, reason: &str) {
    let t = stamp(at);
    store
        .conn()
        .execute(
            "INSERT INTO trains (name, base, branch, started, finished, verdict, reason, sha, json) \
             VALUES (?1, 'fix', ?1, ?2, ?2, ?3, ?4, NULL, '{}')",
            (name, t.as_str(), verdict, reason),
        )
        .unwrap();
}

// ---- the failure hand-off ----------------------------------------------------------------------

#[test]
fn a_failed_train_is_handed_off_once_with_its_reason_and_bar_log() {
    let f = fixture();
    let mut repo = repo_cfg(&f, FAILING_BAR);
    repo.train.handoff.enabled = true;
    let set = instance();
    let a = feature(&f.repo_dir, "feat-a", "a.txt", "a\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(1));

    let verdict = run_with(&repo, &set, &mut store, now);
    let TrainVerdict::Failed { reason } = verdict else { panic!("expected Failed, got {verdict:?}") };
    assert!(reason.contains("bar exited rc 1"), "reason: {reason}");

    let failure_id = newest_train_id(&store);
    let unit = handed_off(&store, "train-1", failure_id).expect("one hand-off for the failure");
    assert_eq!(unit.step.as_deref(), Some("train-watch"), "the hand-off enters the configured step");
    assert_eq!(unit.data["job"], "failure");
    assert_eq!(unit.data["train"], "train-1");
    assert_eq!(unit.data["base"], "fix");
    assert_eq!(unit.data["attempt"], 1);
    assert_eq!(unit.data["reason"], reason.as_str());
    assert!(unit.data["bar_log"].as_str().unwrap().ends_with("bar.log"), "bar_log: {}", unit.data["bar_log"]);
    assert_eq!(unit.data["merges"][0]["branch"], "feat-a");

    // The doctor ladder does not run while the hand-off is on (the Python SOL-QUEUE replaced it).
    assert_eq!(store.kv_get(doctor::STREAK_KEY).unwrap(), None);
    assert_eq!(store.kv_get(doctor::PENDING_KEY).unwrap(), None);

    // The same failure, settled again, hands nothing else off.
    let failure = Failure {
        train: "train-1".into(),
        base: "fix".into(),
        reason: reason.clone(),
        failure_id,
        attempt: 1,
        bar_log: unit.data["bar_log"].as_str().unwrap().to_string(),
        merges: vec!["feat-a".into()],
        wt: f.repo_dir.clone(),
    };
    assert_eq!(handoff::failure(&mut store, &set, &repo, &failure, now).unwrap(), None);
}

#[test]
fn with_the_handoff_off_the_doctor_ladder_takes_the_failure_and_no_unit_is_made() {
    let f = fixture();
    let mut repo = repo_cfg(&f, FAILING_BAR);
    repo.train.handoff.enabled = false;
    let set = instance();
    let a = feature(&f.repo_dir, "feat-a", "a.txt", "a\n");
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();
    accept(&store, "u-a", "feat-a", &a, now - Duration::hours(1));

    assert!(matches!(run_with(&repo, &set, &mut store, now), TrainVerdict::Failed { .. }));
    assert!(store.kv_get(doctor::STREAK_KEY).unwrap().is_some(), "the doctor streak is recorded");
    assert!(handed_off(&store, "train-1", newest_train_id(&store)).is_none());
}

#[test]
fn an_unexpected_error_inside_the_train_hands_off_once_with_its_message() {
    // The train's worktree does not exist: git fails inside run_locked, which is the Rust form of an
    // exception inside the train. The verdict is Aborted, and the hand-off carries its message.
    let f = fixture();
    let mut repo = repo_cfg(&f, FAILING_BAR);
    repo.repo.path = f._dir.path().join("missing").display().to_string();
    repo.train.handoff.enabled = true;
    let set = instance();
    let now = Utc::now();
    let mut store = Store::open_in_memory().unwrap();

    let verdict = run_with(&repo, &set, &mut store, now);
    let TrainVerdict::Aborted { error } = verdict else { panic!("expected Aborted, got {verdict:?}") };
    assert!(!error.is_empty());

    // An abort before the train branch exists writes no `trains` row: its failure id is the time.
    let unit = handed_off(&store, "train-1", now.timestamp_millis()).expect("one hand-off for the abort");
    assert_eq!(unit.data["job"], "failure");
    assert_eq!(unit.data["reason"], error.as_str());
    assert_eq!(unit.data["attempt"], 1);
}

#[test]
fn a_merge_conflict_or_a_postponement_is_never_handed_off() {
    let f = fixture();
    let repo = repo_cfg(&f, FAILING_BAR);
    let set = instance();
    let mut store = Store::open_in_memory().unwrap();
    for reason in ["train merge conflict: src/a.cpp", "train postponed: Terra priority: x"] {
        let failure = Failure {
            train: "train-1".into(),
            base: "fix".into(),
            reason: reason.into(),
            failure_id: 7,
            attempt: 1,
            bar_log: String::new(),
            merges: vec![],
            wt: f.repo_dir.clone(),
        };
        assert_eq!(handoff::failure(&mut store, &set, &repo, &failure, Utc::now()).unwrap(), None, "{reason}");
    }
}

// ---- the postponement streak -------------------------------------------------------------------

#[test]
fn streak_starts_at_the_first_postponement_after_the_last_real_run() {
    // test_streak_starts_at_the_first_postponement_after_the_last_real_run
    let now = Utc::now();
    let store = Store::open_in_memory().unwrap();
    real_run(&store, "train-27", now - Duration::hours(20), "promoted", "");
    attempt(&store, now - Duration::hours(14), "postponed", "Terra priority: waiting for completed buttons sweeps");
    attempt(&store, now - Duration::hours(11), "postponed", "Terra priority: waiting for completed buttons sweeps");
    attempt(&store, now - Duration::hours(1), "postponed", "only 30 GB free");

    let streak = watch::postponement_streak(&store, now).unwrap().expect("a streak");
    assert!((streak.hours - 14.0).abs() < 0.1, "hours: {}", streak.hours);
    assert_eq!(streak.reason, "only 30 GB free", "the newest reason is the one reported");
}

#[test]
fn no_streak_after_a_real_run() {
    // test_no_streak_after_a_real_run
    let now = Utc::now();
    let store = Store::open_in_memory().unwrap();
    attempt(&store, now - Duration::hours(5), "postponed", "Terra priority: x");
    real_run(&store, "train-28", now - Duration::hours(1), "failed", "bar exited rc 1");
    assert_eq!(watch::postponement_streak(&store, now).unwrap(), None);
}

#[test]
fn nothing_to_merge_ends_a_streak() {
    // test_nothing_to_merge_ends_a_streak
    let now = Utc::now();
    let store = Store::open_in_memory().unwrap();
    attempt(&store, now - Duration::hours(9), "postponed", "x");
    attempt(&store, now - Duration::hours(2), "not_due", "nothing to merge");
    assert_eq!(watch::postponement_streak(&store, now).unwrap(), None);
}

// ---- the watch ---------------------------------------------------------------------------------

#[test]
fn a_postponed_train_past_the_threshold_is_told_once_and_its_next_train_handed_off() {
    // test_note_postponement_queues_a_postponed_job_for_the_next_train, through the watch tick.
    let now = Utc::now();
    let mut set = instance();
    set.repo.train.handoff.enabled = true;
    set.repo.train.watch = Some(kads_core::config::repo::WatchCfg::default());
    let mut store = Store::open_in_memory().unwrap();
    store.kv_set("fix_base", "050/m0-train-27", now).unwrap();
    attempt(&store, now - Duration::hours(14) - Duration::minutes(10), "postponed", "Terra priority: waiting");

    let summary = watch::tick(&mut store, &set, now).unwrap();
    assert!(summary.contains("postponed 14 h"), "summary: {summary}");
    let told: Vec<String> = notices(&store).into_iter().filter(|n| n.contains("postponed for")).collect();
    assert_eq!(told.len(), 1, "notices: {told:?}");
    assert!(told[0].contains("14 h") && told[0].contains("Terra priority: waiting"), "{}", told[0]);

    let id = store.kv_get("train.handoff.postponed.050/m0-train-28").unwrap().expect("next train handed off");
    let unit = store.get_unit(&id).unwrap().unwrap();
    assert_eq!(unit.step.as_deref(), Some("train-watch"));
    assert_eq!(unit.data["job"], "postponed");
    assert_eq!(unit.data["train"], "050/m0-train-28");
    assert_eq!(unit.data["base"], "050/m0-train-27");
    assert!(unit.data["why"].as_str().unwrap().contains("14 h"), "why: {}", unit.data["why"]);

    // The next pass says nothing new: one notice and one hand-off per streak and next train.
    watch::tick(&mut store, &set, now + Duration::minutes(5)).unwrap();
    assert_eq!(notices(&store).iter().filter(|n| n.contains("postponed for")).count(), 1);
}

#[test]
fn a_running_train_past_its_threshold_is_flagged_once() {
    let now = Utc::now();
    let mut set = instance();
    set.repo.train.watch = Some(kads_core::config::repo::WatchCfg::default());
    let mut store = Store::open_in_memory().unwrap();
    let started = stamp(now - Duration::hours(5));
    store.kv_set("train.lock", &format!("4242 {started}"), now).unwrap();

    assert!(watch::tick(&mut store, &set, now).unwrap().contains("running 5.0 h"));
    watch::tick(&mut store, &set, now + Duration::minutes(5)).unwrap();
    let flagged: Vec<String> = notices(&store).into_iter().filter(|n| n.contains("running for")).collect();
    assert_eq!(flagged.len(), 1, "notices: {flagged:?}");
}

#[test]
fn the_same_refusal_three_times_in_a_row_is_flagged_once() {
    // test_same_reason_with_different_hashes_counts_as_a_streak, as the watch's count.
    let now = Utc::now();
    let mut set = instance();
    set.repo.train.watch = Some(kads_core::config::repo::WatchCfg::default());
    let mut store = Store::open_in_memory().unwrap();
    real_run(&store, "train-28", now - Duration::hours(9), "failed", "gates that passed now fail: abc1234 3");
    real_run(&store, "train-28", now - Duration::hours(6), "failed", "gates that passed now fail: def5678 4");
    real_run(&store, "train-29", now - Duration::hours(1), "failed", "gates that passed now fail: 9999999 5");

    watch::tick(&mut store, &set, now).unwrap();
    let flagged: Vec<String> = notices(&store).into_iter().filter(|n| n.contains("refused")).collect();
    assert_eq!(flagged.len(), 1, "notices: {flagged:?}");
    assert!(flagged[0].contains("refused 3 times"), "{}", flagged[0]);
    watch::tick(&mut store, &set, now + Duration::minutes(5)).unwrap();
    assert_eq!(notices(&store).iter().filter(|n| n.contains("refused")).count(), 1);
}

#[test]
fn a_different_refusal_or_a_promotion_ends_the_repeat_run() {
    let now = Utc::now();
    let mut set = instance();
    set.repo.train.watch = Some(kads_core::config::repo::WatchCfg::default());
    let mut store = Store::open_in_memory().unwrap();
    real_run(&store, "train-28", now - Duration::hours(9), "failed", "gates that passed now fail: 3");
    real_run(&store, "train-28", now - Duration::hours(8), "promoted", "");
    real_run(&store, "train-29", now - Duration::hours(7), "failed", "gates that passed now fail: 3");
    real_run(&store, "train-30", now - Duration::hours(6), "failed", "other reason");
    real_run(&store, "train-31", now - Duration::hours(5), "failed", "gates that passed now fail: 3");
    watch::tick(&mut store, &set, now).unwrap();
    assert!(notices(&store).iter().all(|n| !n.contains("refused")));
}

#[test]
fn without_a_watch_table_nothing_is_told_and_nothing_is_handed_off() {
    let now = Utc::now();
    let mut set = instance();
    set.repo.train.watch = None;
    set.repo.train.handoff.enabled = true;
    let mut store = Store::open_in_memory().unwrap();
    store.kv_set("fix_base", "050/m0-train-27", now).unwrap();
    store.kv_set("train.lock", &format!("4242 {}", stamp(now - Duration::hours(50))), now).unwrap();
    attempt(&store, now - Duration::hours(30), "postponed", "x");

    assert_eq!(watch::tick(&mut store, &set, now).unwrap(), "disabled (no [train.watch])");
    assert!(notices(&store).is_empty());
    assert_eq!(store.kv_get("train.handoff.postponed.050/m0-train-28").unwrap(), None);
}

// ---- the supervise brief -----------------------------------------------------------------------

/// Renders the instance's train-supervise role prompt for `unit`, through the instance's own dispatcher.
fn render_supervise(set: &ConfigSet, unit: &Unit) -> String {
    let composition = compose_role(set, "train-supervise", "").expect("role composes");
    let mut ctx = PromptContext::sample(set, "train-supervise", Some("train-watch"), "sol-train");
    ctx.unit = serde_json::to_value(unit).unwrap();
    render_composition_in(&composition, &ctx, Some(&instance_dir())).expect("role renders").text
}

#[test]
fn the_persistent_session_is_authorized_to_edit_build_and_submit_repairs() {
    // test_persistent_session_is_authorized_to_edit_build_and_submit_repairs: the brief the failure
    // hand-off produces, rendered by the instance's train-supervise prompt.
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("wt");
    write(&wt, "build/CMakeCache.txt", "WANT_WASM:BOOL=ON\n");
    let legacy = dir.path().join("FIX-CMAKE-ARGS");
    fs::write(&legacy, "-DWANT_QT6=ON\n").unwrap();
    let bar = dir.path().join("bar.log");
    fs::write(&bar, "Start 3: SomeTest\n").unwrap();
    let mut repo = bare_repo(&wt);
    repo.train.handoff.configure_file = legacy.display().to_string();
    let set = instance();
    let mut store = Store::open_in_memory().unwrap();
    let failure = Failure {
        train: "050/m0-train-25".into(),
        base: "050/m0-train-24".into(),
        reason: "failed gates".into(),
        failure_id: 1,
        attempt: 1,
        bar_log: bar.display().to_string(),
        merges: vec!["bugs/qwen-one".into()],
        wt: wt.clone(),
    };
    let id = handoff::failure(&mut store, &set, &repo, &failure, Utc::now()).unwrap().expect("handed off");
    let unit = store.get_unit(&id).unwrap().unwrap();

    let prompt = render_supervise(&set, &unit);
    assert!(!prompt.contains("may build nothing here"));
    assert!(!prompt.contains("Your only output is the verdict"));
    assert!(prompt.contains("OWNER UPDATE 2026-11-05"));
    assert!(prompt.contains("\"repair\""));
    assert!(prompt.contains("\"targets\""));
    assert!(prompt.contains("-j12"));
    assert!(prompt.contains("-DWANT_WASM=ON"), "configure line: {}", unit.data["configure"]);
    assert!(prompt.contains("-DWANT_QT6=ON"));
    assert!(prompt.contains("050/m0-train-25"), "the failed train is named");
    assert!(prompt.contains("SomeTest"), "a test that was still running is named");
    assert!(prompt.contains("bugs/qwen-one"), "every merge is listed");
    assert!(!prompt.contains("{{"), "no unrendered placeholder");
}

#[test]
fn a_postponed_hand_off_renders_the_postponed_brief() {
    let now = Utc::now();
    let set = instance();
    let repo = bare_repo(Path::new("/nonexistent-train-worktree"));
    let mut store = Store::open_in_memory().unwrap();
    let id = handoff::postponed(&mut store, &set, &repo, "050/m0-train-28", "050/m0-train-27", 14.2, "Terra priority: x", json!({}), "", now)
        .unwrap()
        .expect("handed off");
    let unit = store.get_unit(&id).unwrap().unwrap();
    let prompt = render_supervise(&set, &unit);
    assert!(prompt.contains("NOT a failed train"), "the postponed brief is rendered");
    assert!(prompt.contains("the train has been postponed for 14 h"));
    assert!(!prompt.contains("OWNER UPDATE 2026-11-05"));
}

#[test]
fn inline_configure_args_give_the_same_configure_line_as_the_file() {
    // D-70: the same -D lines, from the legacy file or inline, make the same configure command.
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("wt");
    write(&wt, "build/CMakeCache.txt", "WANT_WASM:BOOL=OFF\n");
    let legacy = dir.path().join("FIX-CMAKE-ARGS");
    fs::write(
        &legacy,
        "# CachyOS fix-tree configure\n-DCMAKE_BUILD_TYPE:STRING=RelWithDebInfo\n  -DWANT_QT6:BOOL=ON  \n\
         -DCMAKE_CXX_FLAGS=-isystem /usr/include/cairo -Wno-error=deprecated-declarations\n",
    )
    .unwrap();
    let from_file = HandoffCfg { configure_file: legacy.display().to_string(), ..HandoffCfg::default() };
    let inline = HandoffCfg {
        configure_args: vec![
            "-DCMAKE_BUILD_TYPE:STRING=RelWithDebInfo".into(),
            "-DWANT_QT6:BOOL=ON".into(),
            "-DCMAKE_CXX_FLAGS=-isystem /usr/include/cairo -Wno-error=deprecated-declarations".into(),
        ],
        ..HandoffCfg::default()
    };
    let line = handoff::configure_command(&from_file, &wt);
    assert_eq!(handoff::configure_command(&inline, &wt), line);
    assert!(line.starts_with("cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE:STRING=RelWithDebInfo "), "line: {line}");
    assert!(line.ends_with(" -DWANT_WASM=OFF"), "line: {line}");
}

// ---- D-156: one supervise unit per train ---------------------------------------------------------

fn failure_of(f: &Fixture, train: &str, id: i64) -> Failure {
    Failure {
        train: train.into(),
        base: "fix".into(),
        reason: format!("bar exited rc 1 (attempt {id})"),
        failure_id: id,
        attempt: 1,
        bar_log: String::new(),
        merges: vec![],
        wt: f.repo_dir.clone(),
    }
}

#[test]
fn every_hand_off_of_an_open_train_joins_its_unit_and_one_after_close_makes_a_new_one() {
    use kads_job::agent_run::{supervise_cases, supervise_claim_key, supervise_closed_key};
    let f = fixture();
    let repo = repo_cfg(&f, FAILING_BAR);
    let set = instance();
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    let first = handoff::failure(&mut store, &set, &repo, &failure_of(&f, "050/m0-train-52", 1), now).unwrap().expect("unit");
    let second = handoff::failure(&mut store, &set, &repo, &failure_of(&f, "050/m0-train-52", 2), now).unwrap().expect("given");
    assert_eq!(second, first, "the second hand-off of the train joins the open unit");
    let cases = supervise_cases(&store, &first).unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].1["failure_id"], 2);
    let units = store.list_units().unwrap().len();
    assert_eq!(units, 1, "no second unit");
    // Another train has its own unit.
    let other = handoff::failure(&mut store, &set, &repo, &failure_of(&f, "050/m0-train-53", 1), now).unwrap().expect("unit");
    assert_ne!(other, first);

    // The session answered and closed; a case it had already claimed stays with it...
    store.kv_set(&supervise_closed_key(&first), "1", now).unwrap();
    store.kv_set(&supervise_claim_key(&first, 2), "session", now).unwrap();
    let third = handoff::failure(&mut store, &set, &repo, &failure_of(&f, "050/m0-train-52", 3), now).unwrap().expect("given");
    assert_eq!(third, first, "the session claimed case 2 first: it is the session's");
    // ...and one nobody has claimed goes to a new unit (the hand-off wins the claim).
    let fourth = handoff::failure(&mut store, &set, &repo, &failure_of(&f, "050/m0-train-52", 4), now).unwrap().expect("new unit");
    assert_ne!(fourth, first, "after the step closed, an unclaimed case makes a new unit");
    assert_eq!(store.kv_get(&supervise_claim_key(&first, 3)).unwrap().as_deref(), Some("handoff"));
    let later = handoff::failure(&mut store, &set, &repo, &failure_of(&f, "050/m0-train-52", 5), now).unwrap().expect("given");
    assert_eq!(later, fourth, "the new unit is now the train's open unit");
}
