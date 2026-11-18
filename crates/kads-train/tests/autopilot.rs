//! Autopilot tests (area 05 §4) against an in-memory store. The config is the sample instance
//! with the budgets and bar job counts pinned, so the tests do not depend on tuning.

use std::path::Path;

use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, LaneRole, UnitKind, UnitStatus};
use kads_core::records::{SessionRecord, Unit};
use kads_job::ledger::{build_stamp, hold};
use kads_store::{EventFilter, Store};
use kads_train::{run_autopilot, AutopilotReport, OOM_REASON};
use serde_json::json;

const FLOOR_ALERT: &str = "merge train OOM at the bar_jobs floor; a person is needed";
const STALL_ALERT: &str = "fix loop stalled";
const TRAIN_ALERT: &str = "no train promoted for 72 h";

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn cfg() -> ConfigSet {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let mut set = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("example config rejected: {e:?}"));
    set.policy.budgets.max_auto_revives = 2;
    set.policy.budgets.diagnostic_retry_after_h = 6.0;
    set.repo.train.bar_jobs = 8;
    set.repo.train.bar_jobs_floor = 2;
    set
}

/// Inserts a bug unit with `status`, created and status-since at `since`.
fn put(store: &Store, id: &str, status: UnitStatus, reason: &str, since: DateTime<Utc>) {
    let mut u = Unit::new(id, UnitKind::Bug, format!("fix {id}"), since);
    u.status = status;
    u.status_reason = reason.to_string();
    u.status_since = since;
    store.upsert_unit(&u).unwrap();
}

fn status_of(store: &Store, id: &str) -> UnitStatus {
    store.get_unit(id).unwrap().expect("unit exists").status
}

fn run(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    base: &str,
    oom: bool,
) -> AutopilotReport {
    let base = base.to_string();
    let base_fn = move || Some(base.clone());
    run_autopilot(store, cfg, now, &base_fn, oom).unwrap()
}

fn events_of(store: &Store, kind: EventKind) -> Vec<kads_core::records::EventRecord> {
    store
        .events(&EventFilter { kind: Some(kind), ..Default::default() })
        .unwrap()
}

fn promoted_at(store: &Store, at: DateTime<Utc>) {
    let s = at.to_rfc3339_opts(SecondsFormat::Millis, true);
    store
        .conn()
        .execute(
            "INSERT INTO trains (name, base, branch, started, finished, verdict, reason) \
             VALUES ('train-1', 'base', 'train-1', ?1, ?1, 'promoted', '')",
            [s.as_str()],
        )
        .unwrap();
}

/// One merge train killed for memory: a failed `trains` row. Each kill is one row.
fn oom_kill(store: &Store, at: DateTime<Utc>) {
    let s = at.to_rfc3339_opts(SecondsFormat::Millis, true);
    store
        .conn()
        .execute(
            "INSERT INTO trains (name, base, branch, started, finished, verdict, reason) \
             VALUES ('train-oom', 'base', 'train-oom', ?1, ?1, 'failed', ?2)",
            (s.as_str(), format!("{OOM_REASON} (rc 137)")),
        )
        .unwrap();
}

fn session_at(store: &Store, unit: &str, at: DateTime<Utc>) {
    store
        .start_session(&SessionRecord {
            id: 0,
            unit: unit.into(),
            lane: "lane-1".into(),
            role: LaneRole::Fix,
            purpose: "implementation".into(),
            account: None,
            model: "model".into(),
            adapter: "adapter".into(),
            started: at,
            finished: None,
            state: "running".into(),
            rc: None,
            run_dir: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            pid: None,
            detail: String::new(),
        })
        .unwrap();
}

// ----- off switch -----------------------------------------------------------------------

#[test]
fn off_switch_does_nothing() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    store.kv_set("autopilot.off", "true", t0()).unwrap();
    put(&store, "Q-0", UnitStatus::Queued, "", t0());
    hold(&mut store, "Q-0", UnitStatus::BlockedBuild, "build broke", Some("base1"), t0()).unwrap();

    let r = run(&mut store, &cfg, t0(), "base2", true);

    assert_eq!(r.skipped, vec!["autopilot is off".to_string()]);
    assert!(r.revived.is_empty() && r.alerts.is_empty() && r.bar_jobs.is_none());
    assert_eq!(status_of(&store, "Q-0"), UnitStatus::BlockedBuild);
    assert!(events_of(&store, EventKind::Supervisor).is_empty());
}

// ----- F-036: revive blocked builds -----------------------------------------------------

#[test]
fn revives_when_base_moved_and_no_own_commits() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-1", UnitStatus::Queued, "", t0());
    hold(&mut store, "Q-1", UnitStatus::BlockedBuild, "build broke", Some("base1"), t0()).unwrap();

    let r = run(&mut store, &cfg, t0() + Duration::hours(1), "base2", false);

    assert_eq!(r.revived, vec!["Q-1".to_string()]);
    assert_eq!(status_of(&store, "Q-1"), UnitStatus::Queued);
    let u = store.get_unit("Q-1").unwrap().unwrap();
    assert!(u.status_reason.contains("revived (1/2)"), "reason: {}", u.status_reason);
    assert_eq!(store.kv_get("autopilot.revives.Q-1").unwrap().as_deref(), Some("1"));
}

#[test]
fn units_with_own_commits_are_left_alone() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-2", UnitStatus::Queued, "", t0());
    let mut u = store.get_unit("Q-2").unwrap().unwrap();
    u.data = json!({"head_after": "296266a01bedef5af9e36f3cc5ffee04501bb65e"});
    store.upsert_unit(&u).unwrap();
    hold(&mut store, "Q-2", UnitStatus::BlockedBuild, "build broke", Some("base1"), t0()).unwrap();

    let r = run(&mut store, &cfg, t0() + Duration::hours(1), "base2", false);

    assert!(r.revived.is_empty());
    assert!(r.skipped.contains(&"Q-2: has its own commits".to_string()), "{:?}", r.skipped);
    assert_eq!(status_of(&store, "Q-2"), UnitStatus::BlockedBuild);
}

#[test]
fn revive_budget_of_two_is_respected() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-3", UnitStatus::Queued, "", t0());
    let mut at = t0();

    for (blocked_on, moved_to) in [("base1", "base2"), ("base2", "base3")] {
        hold(&mut store, "Q-3", UnitStatus::BlockedBuild, "build broke", Some(blocked_on), at).unwrap();
        at += Duration::hours(1);
        let r = run(&mut store, &cfg, at, moved_to, false);
        assert_eq!(r.revived, vec!["Q-3".to_string()], "revive after base {moved_to}");
    }
    assert_eq!(store.kv_get("autopilot.revives.Q-3").unwrap().as_deref(), Some("2"));

    hold(&mut store, "Q-3", UnitStatus::BlockedBuild, "build broke", Some("base3"), at).unwrap();
    at += Duration::hours(1);
    let r = run(&mut store, &cfg, at, "base4", false);

    assert!(r.revived.is_empty());
    assert!(r.skipped.contains(&"Q-3: revive budget spent (2/2)".to_string()), "{:?}", r.skipped);
    assert_eq!(status_of(&store, "Q-3"), UnitStatus::BlockedBuild);
}

#[test]
fn same_base_is_not_revived() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-4", UnitStatus::Queued, "", t0());
    hold(&mut store, "Q-4", UnitStatus::BlockedBuild, "build broke", Some("base1"), t0()).unwrap();

    let r = run(&mut store, &cfg, t0() + Duration::hours(1), "base1", false);

    assert!(r.revived.is_empty());
    assert!(r.skipped.contains(&"Q-4: fix base unchanged".to_string()), "{:?}", r.skipped);
    assert_eq!(status_of(&store, "Q-4"), UnitStatus::BlockedBuild);
    assert!(store.kv_get("autopilot.revives.Q-4").unwrap().is_none());
}

// ----- F-037: retry blocked diagnostics -------------------------------------------------

#[test]
fn diagnostic_retry_once_after_six_hours_and_keeps_real_verdicts() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    let now = t0();
    put(&store, "D-1", UnitStatus::BlockedDiagnostic, "diagnostic found no verdict", now - Duration::hours(7));
    put(&store, "D-2", UnitStatus::BlockedDiagnostic, "split verdict: two concerns", now - Duration::hours(7));
    put(&store, "D-3", UnitStatus::BlockedDiagnostic, "diagnostic found no verdict", now - Duration::hours(1));

    let r = run(&mut store, &cfg, now, "base1", false);

    assert_eq!(r.diagnostics_requeued, vec!["D-1".to_string()]);
    assert_eq!(status_of(&store, "D-1"), UnitStatus::Queued);
    let d1 = store.get_unit("D-1").unwrap().unwrap();
    assert_eq!(d1.data["needs_diagnostic"], json!(true));
    assert!(store.kv_get("autopilot.diag_retry.D-1").unwrap().is_some());
    assert_eq!(status_of(&store, "D-2"), UnitStatus::BlockedDiagnostic, "split verdict is kept");
    assert!(r.skipped.iter().any(|s| s.starts_with("D-2: real verdict kept")), "{:?}", r.skipped);
    assert_eq!(status_of(&store, "D-3"), UnitStatus::BlockedDiagnostic, "too recent to retry");

    // D-1 blocks again, long after its first retry: the marker keeps it from a second one.
    let mut again = store.get_unit("D-1").unwrap().unwrap();
    again.status = UnitStatus::BlockedDiagnostic;
    again.status_since = now - Duration::hours(9);
    store.upsert_unit(&again).unwrap();
    let r2 = run(&mut store, &cfg, now + Duration::hours(1), "base1", false);
    assert!(r2.diagnostics_requeued.is_empty());
    assert_eq!(status_of(&store, "D-1"), UnitStatus::BlockedDiagnostic);
}

// ----- F-038: OOM-adaptive bar jobs -----------------------------------------------------

#[test]
fn oom_halves_bar_jobs_to_the_floor_and_alerts() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    let now = t0();

    oom_kill(&store, now);
    let r1 = run(&mut store, &cfg, now, "base1", true);
    assert_eq!(r1.bar_jobs, Some((8, 4)));
    assert!(r1.alerts.is_empty());
    assert_eq!(store.kv_get("train.bar_jobs").unwrap().as_deref(), Some("4"));

    // The same kill again (no newer train row) halves nothing and alerts nothing.
    let again = run(&mut store, &cfg, now + Duration::minutes(30), "base1", true);
    assert_eq!(again.bar_jobs, None, "one kill halves once");
    assert!(again.alerts.is_empty());
    assert_eq!(store.kv_get("train.bar_jobs").unwrap().as_deref(), Some("4"));

    oom_kill(&store, now + Duration::hours(1));
    let r2 = run(&mut store, &cfg, now + Duration::hours(1), "base1", true);
    assert_eq!(r2.bar_jobs, Some((4, 2)));
    assert_eq!(r2.alerts, vec![FLOOR_ALERT.to_string()]);
    assert_eq!(store.kv_get("train.bar_jobs").unwrap().as_deref(), Some("2"));

    oom_kill(&store, now + Duration::hours(2));
    let r3 = run(&mut store, &cfg, now + Duration::hours(2), "base1", true);
    assert_eq!(r3.bar_jobs, Some((2, 2)), "never below the floor");
    assert_eq!(r3.alerts, vec![FLOOR_ALERT.to_string()]);

    let r4 = run(&mut store, &cfg, now + Duration::hours(3), "base1", false);
    assert_eq!(r4.bar_jobs, None, "no OOM, no change");
}

// ----- F-034: stall alerts --------------------------------------------------------------

#[test]
fn stall_alerts_fire_and_repeat_at_most_once_a_day() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    let now = t0();
    put(&store, "Q-9", UnitStatus::Queued, "", now);
    promoted_at(&store, now - Duration::hours(73));

    let r1 = run(&mut store, &cfg, now, "base1", false);
    assert_eq!(r1.alerts.len(), 2, "{:?}", r1.alerts);
    assert!(r1.alerts.iter().any(|a| a.starts_with(STALL_ALERT)));
    assert!(r1.alerts.contains(&TRAIN_ALERT.to_string()));

    let r2 = run(&mut store, &cfg, now + Duration::hours(1), "base1", false);
    assert!(r2.alerts.is_empty(), "de-duplicated within 24 h: {:?}", r2.alerts);

    let r3 = run(&mut store, &cfg, now + Duration::hours(25), "base1", false);
    assert_eq!(r3.alerts.len(), 2, "repeats after 24 h: {:?}", r3.alerts);
}

#[test]
fn recent_session_and_recent_promotion_raise_no_stall_alert() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    let now = t0();
    put(&store, "Q-10", UnitStatus::Queued, "", now);
    session_at(&store, "Q-10", now - Duration::minutes(30));
    promoted_at(&store, now - Duration::hours(10));

    let r = run(&mut store, &cfg, now, "base1", false);

    assert!(r.alerts.is_empty(), "{:?}", r.alerts);
}

#[test]
fn train_alert_without_any_promotion_is_measured_from_the_oldest_unit() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    let now = t0();
    put(&store, "Q-11", UnitStatus::Waiting, "", now - Duration::hours(73));

    let r = run(&mut store, &cfg, now, "base1", false);

    assert_eq!(r.alerts, vec![TRAIN_ALERT.to_string()]);
}

// ----- records --------------------------------------------------------------------------

#[test]
fn each_run_logs_a_supervisor_event_and_each_alert_a_notify_event() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    let now = t0();
    put(&store, "Q-12", UnitStatus::Queued, "", now);
    promoted_at(&store, now - Duration::hours(73));

    let r = run(&mut store, &cfg, now, "base1", true);

    let sup = events_of(&store, EventKind::Supervisor);
    assert_eq!(sup.len(), 1);
    assert_eq!(sup[0].actor, "autopilot");

    let notes = events_of(&store, EventKind::Notify);
    assert_eq!(notes.len(), r.alerts.len());
    assert!(notes.iter().all(|e| e.actor == "autopilot" && e.data["severity"] == json!("pipeline")));
}

// ----- D-66: a blocked build is released by its build inputs, not by a new fix base ----------

/// A tree with one commit, as the blocked unit's worktree would be.
fn tree_with_commit() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.cpp"), "int a = 1;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    dir
}

fn commit_source(dir: &Path, body: &str) {
    std::fs::write(dir.join("src/a.cpp"), body).unwrap();
    for args in [&["add", "."][..], &["commit", "-qm", "new implementation"][..]] {
        let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success();
        assert!(ok);
    }
}

/// Holds `id` as blocked on the build stamp of `tree` at base `base1`, and records the tree.
fn block_on_tree(store: &mut Store, id: &str, tree: &Path) {
    let stamp = build_stamp(Some(tree), Some("base1")).unwrap();
    hold(store, id, UnitStatus::BlockedBuild, "missing target", Some(&stamp), t0()).unwrap();
    let mut unit = store.get_unit(id).unwrap().unwrap();
    unit.data["blocked_tree"] = json!(tree.display().to_string());
    store.upsert_unit(&unit).unwrap();
}

#[test]
fn a_new_fix_base_alone_does_not_release_a_build_blocked_on_its_tree() {
    // PY test_build_failure_waits_for_actual_changed_inputs.
    let tree = tree_with_commit();
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-T", UnitStatus::Queued, "", t0());
    block_on_tree(&mut store, "Q-T", tree.path());

    let r = run(&mut store, &cfg, t0() + Duration::hours(1), "unrelated-new-train", false);
    assert!(r.revived.is_empty(), "{:?}", r.revived);
    assert_eq!(status_of(&store, "Q-T"), UnitStatus::BlockedBuild);
    assert!(r.skipped.contains(&"Q-T: build inputs unchanged".to_string()), "{:?}", r.skipped);

    // A build cache appearing is a real input change.
    std::fs::create_dir_all(tree.path().join("build")).unwrap();
    std::fs::write(tree.path().join("build/CMakeCache.txt"), "WANT_WASM=ON\n").unwrap();
    let r = run(&mut store, &cfg, t0() + Duration::hours(2), "unrelated-new-train", false);
    assert_eq!(r.revived, vec!["Q-T".to_string()], "{:?}", r.skipped);
    assert_eq!(status_of(&store, "Q-T"), UnitStatus::Queued);
}

#[test]
fn a_source_commit_releases_a_build_blocked_unit_and_no_change_does_not() {
    // PY test_source_change_unblocks_while_no_change_does_not, for the build-blocked kind.
    let tree = tree_with_commit();
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-S", UnitStatus::Queued, "", t0());
    block_on_tree(&mut store, "Q-S", tree.path());

    let r = run(&mut store, &cfg, t0() + Duration::hours(1), "base1", false);
    assert!(r.revived.is_empty(), "{:?}", r.revived);
    assert_eq!(status_of(&store, "Q-S"), UnitStatus::BlockedBuild);

    commit_source(tree.path(), "int a = 2;\n");
    let r = run(&mut store, &cfg, t0() + Duration::hours(2), "base1", false);
    assert_eq!(r.revived, vec!["Q-S".to_string()], "{:?}", r.skipped);
}

#[test]
fn a_unit_with_no_tree_keeps_the_base_move_revive() {
    let mut store = Store::open_in_memory().unwrap();
    let cfg = cfg();
    put(&store, "Q-N", UnitStatus::Queued, "", t0());
    hold(&mut store, "Q-N", UnitStatus::BlockedBuild, "worktree failed", Some("base1"), t0()).unwrap();
    let r = run(&mut store, &cfg, t0() + Duration::hours(1), "base2", false);
    assert_eq!(r.revived, vec!["Q-N".to_string()]);
}

// ---- [self_heal] (STRUCTURE.md item e) ----

const STALE: &str = "merge conflict; conflicted with 3 trains (max_port_attempts 2), held: rebase it onto base by hand or drop it";

fn healing() -> ConfigSet {
    let mut set = cfg();
    set.policy.self_heal.enabled = true;
    set.policy.self_heal.stale_base_requeues = 1;
    set.policy.self_heal.extra_sessions = 2;
    set
}

#[test]
fn self_heal_is_off_by_default() {
    let mut store = Store::open_in_memory().unwrap();
    put(&store, "S1", UnitStatus::Held, STALE, t0() - Duration::hours(1));
    put(&store, "E1", UnitStatus::Exhausted, "8 of 8 work sessions used", t0() - Duration::hours(1));
    let r = run(&mut store, &cfg(), t0(), "abc", false);
    assert!(r.requeued_stale.is_empty() && r.escalated_exhausted.is_empty() && r.parked.is_empty());
    assert_eq!(status_of(&store, "S1"), UnitStatus::Held);
    assert_eq!(status_of(&store, "E1"), UnitStatus::Exhausted);
}

#[test]
fn a_stale_base_hold_goes_back_to_its_fix_lane_once() {
    let mut store = Store::open_in_memory().unwrap();
    let set = healing();
    put(&store, "S1", UnitStatus::Held, STALE, t0() - Duration::hours(1));
    put(&store, "H1", UnitStatus::Held, "needs a person: credentials", t0() - Duration::hours(1));
    store.kv_set("train.conflicts.S1", "3", t0()).unwrap();
    let r = run(&mut store, &set, t0(), "abc", false);
    assert_eq!(r.requeued_stale, vec!["S1".to_string()]);
    assert_eq!(status_of(&store, "S1"), UnitStatus::Rework);
    assert_eq!(status_of(&store, "H1"), UnitStatus::Held, "a hold that is not a stale base stays for a person");
    let u = store.get_unit("S1").unwrap().unwrap();
    assert!(u.data["notes"].as_str().unwrap().contains("Merge the current fix base"));
    assert_eq!(store.kv_get("train.conflicts.S1").unwrap().as_deref(), Some("0"), "the train counts afresh");
    // Held for the same reason again: the one requeue is spent.
    put(&store, "S1", UnitStatus::Held, STALE, t0());
    let r = run(&mut store, &set, t0() + Duration::hours(1), "abc", false);
    assert!(r.requeued_stale.is_empty());
    assert!(r.skipped.iter().any(|s| s.contains("S1") && s.contains("spent")), "{:?}", r.skipped);
    assert_eq!(status_of(&store, "S1"), UnitStatus::Held);
}

#[test]
fn a_budget_exhausted_unit_is_escalated_once_then_parked_with_its_evidence() {
    let mut store = Store::open_in_memory().unwrap();
    let set = healing();
    put(&store, "E1", UnitStatus::Exhausted, "8 of 8 work sessions used", t0() - Duration::hours(1));
    let mut u = store.get_unit("E1").unwrap().unwrap();
    u.tier = Some("bug-easy".into());
    u.data = json!({"fix_run_dir": "/runs/E1.r3"});
    store.upsert_unit(&u).unwrap();

    let r = run(&mut store, &set, t0(), "abc", false);
    assert_eq!(r.escalated_exhausted, vec!["E1".to_string()]);
    let u = store.get_unit("E1").unwrap().unwrap();
    assert_eq!(u.tier.as_deref(), Some("bug"), "one rung up");
    assert_eq!(u.data[kads_job::ledger::EXTRA_SESSIONS_KEY], 2);
    assert_eq!(u.status, UnitStatus::Queued);

    // Exhausted again after the extra sessions: parked, with the run directory as evidence.
    let mut u = u;
    u.status = UnitStatus::Exhausted;
    u.status_reason = "10 of 10 work sessions used".into();
    store.upsert_unit(&u).unwrap();
    let r = run(&mut store, &set, t0() + Duration::hours(1), "abc", false);
    assert_eq!(r.parked, vec!["E1".to_string()]);
    let u = store.get_unit("E1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Parked);
    assert!(u.status_reason.contains("/runs/E1.r3"), "{}", u.status_reason);
}
