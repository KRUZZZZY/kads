//! `Store::claim_position` and `Store::apply_unit_updates`: each is one transaction, and a claim
//! on a position the unit is no longer at changes nothing.

use chrono::{TimeZone, Utc};
use kads_core::model::{EventKind, StepState, UnitKind};
use kads_core::records::{DecisionRecord, EventRecord, Unit};
use kads_store::{DecisionFilter, EventFilter, Store};
use serde_json::json;

fn t0() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn waiting_unit(store: &Store, id: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, "claim me", t0());
    unit.pipeline = Some("p".into());
    unit.step = Some("fix".into());
    unit.state = Some(StepState::Waiting);
    store.upsert_unit(&unit).unwrap();
}

#[test]
fn a_second_claim_of_the_same_position_returns_false_and_changes_nothing() {
    let mut store = Store::open_in_memory().unwrap();
    waiting_unit(&store, "u");

    assert!(store
        .claim_position("u", "fix", StepState::Waiting, StepState::Running, Some("lane-1"), t0())
        .unwrap());
    assert!(!store
        .claim_position("u", "fix", StepState::Waiting, StepState::Running, Some("lane-2"), t0())
        .unwrap());

    let unit = store.get_unit("u").unwrap().unwrap();
    assert_eq!((unit.step.as_deref(), unit.state), (Some("fix"), Some(StepState::Running)));
    assert_eq!(unit.lane.as_deref(), Some("lane-1"), "the losing claim did not take the lane");
    let moves = store
        .events(&EventFilter { unit: Some("u".into()), kind: Some(EventKind::UnitStatus), ..Default::default() })
        .unwrap();
    assert_eq!(moves.len(), 1, "only the winning claim wrote an event: {moves:?}");
    assert_eq!(moves[0].data["to_state"], json!("running"));
}

#[test]
fn a_claim_at_another_step_or_state_is_refused() {
    let mut store = Store::open_in_memory().unwrap();
    waiting_unit(&store, "u");
    assert!(!store
        .claim_position("u", "review", StepState::Waiting, StepState::Running, None, t0())
        .unwrap());
    assert!(!store
        .claim_position("u", "fix", StepState::Held, StepState::Running, None, t0())
        .unwrap());
    assert_eq!(store.get_unit("u").unwrap().unwrap().state, Some(StepState::Waiting));
}

#[test]
fn a_claim_on_a_missing_unit_is_an_error() {
    let mut store = Store::open_in_memory().unwrap();
    assert!(store
        .claim_position("nope", "fix", StepState::Waiting, StepState::Running, None, t0())
        .is_err());
}

#[test]
fn apply_unit_updates_writes_units_events_and_the_decision_together() {
    let mut store = Store::open_in_memory().unwrap();
    waiting_unit(&store, "u");
    let mut unit = store.get_unit("u").unwrap().unwrap();
    unit.tier = Some("bug-easy".into());
    let event = EventRecord::new(EventKind::Ledger, "test", "applied").at(t0()).unit("u");
    let decision = DecisionRecord {
        id: 0,
        unit: "parent".into(),
        run: None,
        role: "triage".into(),
        model: "m".into(),
        prompt_sha: None,
        input_ids: vec!["u".into()],
        raw_output: "{}".into(),
        applied: json!({"items": []}),
        valid: true,
        fallback: false,
        rationale: String::new(),
        latency_ms: None,
        cost_usd: None,
        at: t0(),
    };

    let id = store.apply_unit_updates(std::slice::from_ref(&unit), std::slice::from_ref(&event), &decision).unwrap();
    assert!(id > 0);
    assert_eq!(store.get_unit("u").unwrap().unwrap().tier.as_deref(), Some("bug-easy"));
    assert_eq!(store.decisions(&DecisionFilter::default()).unwrap().len(), 1);
    assert_eq!(
        store.events(&EventFilter { unit: Some("u".into()), ..Default::default() }).unwrap().len(),
        1
    );
}

#[test]
fn apply_unit_updates_keeps_nothing_when_one_write_fails() {
    let mut store = Store::open_in_memory().unwrap();
    waiting_unit(&store, "u");
    let unit = store.get_unit("u").unwrap().unwrap();
    let event = EventRecord::new(EventKind::Ledger, "test", "applied").at(t0()).unit("u");
    // A trigger makes the decision insert (the second write) fail after the unit row is written.
    let bad = DecisionRecord {
        id: 0,
        unit: "parent".into(),
        run: None,
        role: "triage".into(),
        model: "m".into(),
        prompt_sha: None,
        input_ids: vec![],
        raw_output: "{}".into(),
        applied: json!({}),
        valid: true,
        fallback: false,
        rationale: String::new(),
        latency_ms: None,
        cost_usd: None,
        at: t0(),
    };
    store
        .conn()
        .execute("CREATE TRIGGER fail_decisions BEFORE INSERT ON decisions BEGIN SELECT RAISE(ABORT, 'boom'); END;", [])
        .unwrap();

    assert!(store.apply_unit_updates(std::slice::from_ref(&unit), std::slice::from_ref(&event), &bad).is_err());
    let after = store.get_unit("u").unwrap().unwrap();
    assert_eq!(after.tier, None, "the unit write was rolled back with the failed decision");
    assert!(store.events(&EventFilter { unit: Some("u".into()), ..Default::default() }).unwrap().is_empty());
}
