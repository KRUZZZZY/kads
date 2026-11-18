//! stream/train: every supervisor (Sol) repair is reviewed by a different model before a train may apply
//! it. Accepted: it becomes pending (the next train applies it and runs its full bar and gates).
//! Rejected: it goes back to the supervisor with the review, up to `[repair] max_review_rounds`, and
//! then it is held and a person is told. The config is the instance's (`instances/zene`).

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState};
use kads_store::{EventFilter, RepairRecord, Store, REPAIR_PENDING, REPAIR_REJECTED, REPAIR_REVIEW};
use kads_train::review;
use serde_json::json;
use std::path::Path;

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000, 0).unwrap()
}

fn instance() -> ConfigSet {
    let mut set = ConfigSet::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene")).expect("instance loads");
    set.policy.sweep_gate.enabled = false;
    set.repo.repair.enabled = false;
    set.repo.repo.path = std::env::temp_dir().display().to_string();
    set
}

fn record(id: &str) -> RepairRecord {
    RepairRecord {
        id: id.into(),
        base: "b0".into(),
        base_name: "050/m0-train-35".into(),
        train: "050/m0-train-36".into(),
        source_head: "s0".into(),
        commit: format!("c-{id}"),
        branch: format!("fix/{id}"),
        worktree: "/tmp/kads-sol-wt".into(),
        summary: format!("repair {id}"),
        paths: vec!["src/a.cpp".into()],
        checks: json!([]),
        status: REPAIR_REVIEW.into(),
        supersedes: vec![],
        superseded_by: None,
        promoted_train: None,
        created: now(),
        updated: now(),
    }
}

/// Finishes the review unit of `repair` with `outcome`, as the pipeline would after the session.
fn verdict(store: &mut Store, repair: &str, outcome: &str) {
    let id = store.kv_get(&format!("repair.review.unit.{repair}")).unwrap().expect("review unit");
    let mut u = store.get_unit(&id).unwrap().unwrap();
    u.data["prev"] = json!({"step": "repair-review", "outcome": outcome});
    u.state = Some(StepState::Done);
    store.upsert_unit(&u).unwrap();
}

fn status(store: &Store, id: &str) -> String {
    store.repair(id).unwrap().unwrap().status
}

#[test]
fn a_repair_waits_for_review_and_an_accept_makes_it_pending() {
    let set = instance();
    let mut store = Store::open_in_memory().unwrap();
    store.insert_repair(&record("r1")).unwrap();
    let rec = store.repair("r1").unwrap().unwrap();
    let id = review::request(&mut store, &set, &rec, now()).unwrap().expect("review queued");
    let unit = store.get_unit(&id).unwrap().unwrap();
    assert_eq!(unit.step.as_deref(), Some("repair-review"));
    assert_eq!(unit.state, Some(StepState::Waiting));
    assert_eq!(unit.data["repair_id"], "r1");
    // Nothing is decided while the review runs; the train sees no pending repair.
    assert!(review::reconcile(&mut store, &set, now()).unwrap().is_empty());
    assert_eq!(status(&store, "r1"), REPAIR_REVIEW);
    verdict(&mut store, "r1", "accept");
    assert_eq!(review::reconcile(&mut store, &set, now()).unwrap(), vec!["repair r1 accepted".to_string()]);
    assert_eq!(status(&store, "r1"), REPAIR_PENDING);
}

#[test]
fn a_rejected_repair_goes_back_to_the_supervisor_then_is_held_after_the_last_round() {
    let mut set = instance();
    set.repo.repair.max_review_rounds = 2;
    let mut store = Store::open_in_memory().unwrap();

    store.insert_repair(&record("r1")).unwrap();
    review::reconcile(&mut store, &set, now()).unwrap(); // requests the missing review unit
    verdict(&mut store, "r1", "reject");
    let lines = review::reconcile(&mut store, &set, now()).unwrap();
    assert_eq!(lines, vec!["repair r1 rejected, back to the supervisor (round 1)".to_string()]);
    assert_eq!(status(&store, "r1"), REPAIR_REJECTED);
    let back: Vec<_> = store.list_units().unwrap().into_iter().filter(|u| u.data["job"] == "repair-rejected").collect();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].step.as_deref(), Some("train-watch"), "Sol gets it back");
    assert_eq!(back[0].data["worktree"], "/tmp/kads-sol-wt", "in the same repair checkout");
    assert!(back[0].data["verification_error"].as_str().unwrap().contains("review round 1 rejected repair r1"));

    // The corrected repair is rejected too: the last round holds it and tells a person.
    store.insert_repair(&record("r2")).unwrap();
    review::reconcile(&mut store, &set, now()).unwrap();
    verdict(&mut store, "r2", "reject");
    let lines = review::reconcile(&mut store, &set, now()).unwrap();
    assert_eq!(lines, vec!["repair r2 rejected, held (round 2)".to_string()]);
    let notices: Vec<String> = store
        .events(&EventFilter { kind: Some(EventKind::Notify), ..EventFilter::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect();
    assert!(notices.iter().any(|n| n.contains("rejected by review 2 time(s)") && n.contains("a person is needed")), "{notices:?}");
    assert_eq!(store.list_units().unwrap().iter().filter(|u| u.data["job"] == "repair-rejected").count(), 1, "no third round");
}

#[test]
fn without_a_review_step_a_verified_repair_is_pending_at_once() {
    let mut set = instance();
    set.repo.repair.review_step = String::new();
    let mut store = Store::open_in_memory().unwrap();
    store.insert_repair(&record("r1")).unwrap();
    let rec = store.repair("r1").unwrap().unwrap();
    assert_eq!(review::request(&mut store, &set, &rec, now()).unwrap(), None);
    assert!(review::reconcile(&mut store, &set, now()).unwrap().is_empty());
}
