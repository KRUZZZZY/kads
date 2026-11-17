//! `Store::commit_accept` writes the unit, the accepted row, the review row and the events in
//! one transaction.

use chrono::{DateTime, TimeZone, Utc};
use kads_core::model::{EventKind, UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, EventRecord, Unit};
use kads_store::Store;
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn accepted(unit: &str) -> AcceptedRow {
    AcceptedRow {
        unit: unit.to_string(),
        branch: format!("bugs/kads-{unit}"),
        head: "abc1234".to_string(),
        verdict: Verdict::Accept,
        title: "Fix the thing".to_string(),
        reviewer: "luna".to_string(),
        kind: UnitKind::Bug,
        ci: false,
        at: t0(),
        batch_of: None,
    }
}

fn accepted_unit(store: &Store) -> Unit {
    let mut unit = Unit::new("608", UnitKind::Bug, "Fix the thing", t0());
    unit.status = UnitStatus::Accepted;
    unit.round = 2;
    unit.data = json!({"reviewed": true});
    store.upsert_unit(&unit).unwrap();
    unit
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .conn()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn success_writes_every_row() {
    let mut store = Store::open_in_memory().unwrap();
    let mut unit = accepted_unit(&store);
    unit.status = UnitStatus::Accepted;
    let review = json!({"stage": "code", "model": "luna-5", "verdict": "ACCEPT"});
    let events = vec![
        EventRecord::new(EventKind::Verdict, "luna", "accepted 608").at(t0()).unit("608"),
        EventRecord::new(EventKind::UnitStatus, "luna", "in-qa -> accepted").at(t0()).unit("608"),
    ];

    store
        .commit_accept(&unit, &accepted("608"), &review, &events)
        .expect("commit_accept");

    let stored = store.get_unit("608").unwrap().unwrap();
    assert_eq!(stored.status, UnitStatus::Accepted);
    assert_eq!(store.accepted_rows().unwrap().len(), 1);
    assert_eq!(count(&store, "reviews"), 1);
    let (stage, round, model, verdict): (String, i64, String, Option<String>) = store
        .conn()
        .query_row(
            "SELECT stage, round, model, verdict FROM reviews WHERE unit = '608'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((stage.as_str(), round, model.as_str()), ("code", 2, "luna-5"));
    assert_eq!(verdict.as_deref(), Some("ACCEPT"));
    let stored_events = store
        .events(&Default::default())
        .unwrap()
        .into_iter()
        .filter(|e| e.unit.as_deref() == Some("608"))
        .count();
    assert_eq!(stored_events, 2);
}

#[test]
fn a_failing_event_insert_rolls_back_every_write() {
    let mut store = Store::open_in_memory().unwrap();
    let before = accepted_unit(&store);
    assert_eq!(before.status, UnitStatus::Accepted);
    // Start from a unit in review so a rollback is visible.
    let mut in_review = before.clone();
    in_review.status = UnitStatus::Reviewing;
    store.upsert_unit(&in_review).unwrap();

    store
        .conn()
        .execute_batch(
            "CREATE TRIGGER refuse_events BEFORE INSERT ON events \
             BEGIN SELECT RAISE(ABORT, 'event refused'); END;",
        )
        .unwrap();

    let mut unit = in_review.clone();
    unit.status = UnitStatus::Accepted;
    let events = vec![EventRecord::new(EventKind::Verdict, "luna", "accepted 608").at(t0()).unit("608")];
    let result = store.commit_accept(&unit, &accepted("608"), &json!({}), &events);
    assert!(result.is_err(), "the event insert must fail the whole commit");

    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::Reviewing);
    assert_eq!(store.accepted_rows().unwrap().len(), 0);
    assert_eq!(count(&store, "reviews"), 0);
}
