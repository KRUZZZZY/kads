use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::policy::Budgets;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{issue_id, Unit};
use kads_job::ledger::{self, DiagnosticPlan, Gate, LedgerKind};
use kads_store::{EventFilter, Store};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap()
}

fn setup(unit_id: &str) -> Store {
    let store = Store::open_in_memory().unwrap();
    store.upsert_unit(&Unit::new(unit_id, UnitKind::Bug, "test unit", t0())).unwrap();
    store
}

/// One finished session, started `minutes` after t0.
fn session(store: &Store, unit_id: &str, kind: LedgerKind, minutes: i64) -> i64 {
    let at = t0() + Duration::minutes(minutes);
    let id = ledger::start(store, unit_id, kind, "model-a", "run/1", "group-1", at).unwrap();
    ledger::finish(store, id, Some(1.0), false, json!({"rc": 0})).unwrap();
    id
}

fn plan(changed: &str) -> DiagnosticPlan {
    DiagnosticPlan {
        decision: "retry".into(),
        root_cause: "the parser drops the trailing newline".into(),
        changed_plan: changed.into(),
        why_different: "the guard covers the empty-tail case".into(),
        tests: vec!["cargo test -p parser_tail".into()],
        blockers: vec![],
    }
}

const PLAN_A: &str = "add a guard in the parser loop before the EOF check";

fn budgets() -> Budgets {
    Budgets::default()
}

#[test]
fn defaults_are_8_2_2_2() {
    let b = budgets();
    assert_eq!(
        (b.max_new_sessions, b.implementation_attempts_per_checkpoint, b.max_diagnostics, b.max_integration_sessions),
        (8, 2, 2, 2)
    );
}

#[test]
fn checkpoint_cycle_and_diagnostic_budget() {
    let store = setup("608");
    let b = budgets();

    session(&store, "608", LedgerKind::Implementation, 1);
    session(&store, "608", LedgerKind::Implementation, 2);
    assert!(matches!(ledger::gate(&store, "608", &b, false, false).unwrap(), Gate::Diagnostic { .. }));

    // The diagnostic session itself spends a counted session, then its plan is approved.
    session(&store, "608", LedgerKind::Diagnostic, 3);
    let first = ledger::approve(&store, "608", &plan(PLAN_A), t0()).unwrap().unwrap();
    assert_eq!(ledger::gate(&store, "608", &b, false, false).unwrap(), Gate::Run);

    // Third and fourth implementation attempts trigger a diagnostic again.
    session(&store, "608", LedgerKind::Implementation, 4);
    session(&store, "608", LedgerKind::Implementation, 5);
    assert!(matches!(ledger::gate(&store, "608", &b, false, false).unwrap(), Gate::Diagnostic { .. }));
    session(&store, "608", LedgerKind::Diagnostic, 6);

    // Same plan with case and spacing changed: a repeated plan cannot reset the counter.
    let reason = ledger::approve(
        &store,
        "608",
        &plan("  ADD a   guard in the parser loop before the EOF check "),
        t0(),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(
        reason,
        format!("same plan as checkpoint {first}; a repeated plan cannot reset the counter")
    );

    // Two diagnostics are spent and the counter was not reset: the next trigger is refused.
    assert_eq!(
        ledger::gate(&store, "608", &b, false, false).unwrap(),
        Gate::Exhausted { reason: "diagnostic budget spent".into() }
    );
    assert_eq!(ledger::counts(&store, "608").unwrap().diagnostics, 2);
}

#[test]
fn eight_counted_sessions_exhaust_regardless_of_kind() {
    let store = setup("612");
    let b = budgets();
    for m in 0..8 {
        session(&store, "612", LedgerKind::Mechanical, m);
    }
    assert_eq!(
        ledger::gate(&store, "612", &b, false, false).unwrap(),
        Gate::Exhausted { reason: "8 of 8 work sessions used".into() }
    );
}

#[test]
fn cancelled_sessions_never_count() {
    let store = setup("613");
    let b = budgets();
    for m in 0..2 {
        let at = t0() + Duration::minutes(m);
        let id = ledger::start(&store, "613", LedgerKind::Implementation, "m", "r", "g", at).unwrap();
        ledger::finish(&store, id, None, true, json!({"reason": "usage limit"})).unwrap();
    }
    let c = ledger::counts(&store, "613").unwrap();
    assert_eq!((c.new_sessions, c.impl_since_checkpoint), (0, 0));
    assert_eq!(ledger::gate(&store, "613", &b, false, false).unwrap(), Gate::Run);
}

#[test]
fn historical_rows_trigger_checkpoint_but_not_total_cap() {
    let store = setup("614");
    let b = budgets();

    let mut ids = vec![];
    for m in 0..2 {
        ids.push(session(&store, "614", LedgerKind::Implementation, m));
    }
    for id in &ids {
        store.conn().execute("UPDATE ledger_events SET historical=1 WHERE id=?1", [id]).unwrap();
    }
    let c = ledger::counts(&store, "614").unwrap();
    assert_eq!((c.new_sessions, c.impl_since_checkpoint), (0, 2));
    assert!(matches!(ledger::gate(&store, "614", &b, false, false).unwrap(), Gate::Diagnostic { .. }));

    // Eight historical sessions do not use up the total cap.
    let store = setup("615");
    for m in 0..8 {
        let id = session(&store, "615", LedgerKind::Mechanical, m);
        store.conn().execute("UPDATE ledger_events SET historical=1 WHERE id=?1", [id]).unwrap();
    }
    assert_eq!(ledger::counts(&store, "615").unwrap().new_sessions, 0);
    assert_eq!(ledger::gate(&store, "615", &b, false, false).unwrap(), Gate::Run);
}

#[test]
fn port_aliases_share_one_ledger() {
    let store = setup("608-port3");
    session(&store, "608-port3", LedgerKind::Implementation, 1);
    session(&store, "608", LedgerKind::Implementation, 2);

    assert_eq!(issue_id("608-port3"), "608");
    let via_alias = ledger::counts(&store, "608").unwrap();
    assert_eq!(via_alias.new_sessions, 2);
    assert_eq!(via_alias.impl_since_checkpoint, 2);

    let b = budgets();
    assert!(matches!(
        ledger::gate(&store, "608-port3", &b, false, false).unwrap(),
        Gate::Diagnostic { .. }
    ));
    assert!(matches!(ledger::gate(&store, "608", &b, false, false).unwrap(), Gate::Diagnostic { .. }));

    let rows: Vec<String> = {
        let mut stmt = store.conn().prepare("SELECT issue FROM ledger_events").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(rows, vec!["608".to_string(), "608".to_string()]);
}

#[test]
fn integration_request_cap_is_two_plus_one_extra() {
    let store = setup("620");
    let b = budgets();

    // Integration requests skip the checkpoint logic even when implementation is due.
    session(&store, "620", LedgerKind::Implementation, 1);
    session(&store, "620", LedgerKind::Implementation, 2);
    assert_eq!(ledger::gate(&store, "620", &b, true, false).unwrap(), Gate::Run);

    session(&store, "620", LedgerKind::Integration, 3);
    assert_eq!(ledger::gate(&store, "620", &b, true, false).unwrap(), Gate::Run);
    session(&store, "620", LedgerKind::Integration, 4);
    assert_eq!(
        ledger::gate(&store, "620", &b, true, false).unwrap(),
        Gate::Exhausted { reason: "2 of 2 integration sessions used".into() }
    );
    assert_eq!(ledger::gate(&store, "620", &b, true, true).unwrap(), Gate::Run);
    session(&store, "620", LedgerKind::Integration, 5);
    assert_eq!(
        ledger::gate(&store, "620", &b, true, true).unwrap(),
        Gate::Exhausted { reason: "3 of 3 integration sessions used".into() }
    );
}

#[test]
fn disabled_budgets_always_run() {
    let store = setup("621");
    for m in 0..10 {
        session(&store, "621", LedgerKind::Implementation, m);
    }
    let off = Budgets { enabled: false, ..Budgets::default() };
    assert_eq!(ledger::gate(&store, "621", &off, false, false).unwrap(), Gate::Run);
}

#[test]
fn hold_sets_status_and_writes_one_holds_row() {
    let mut store = setup("630");
    let now = t0() + Duration::hours(1);

    assert!(ledger::hold(&mut store, "630", UnitStatus::BlockedBuild, "build red", Some("s1"), now).unwrap());
    assert!(!ledger::hold(&mut store, "630", UnitStatus::BlockedBuild, "build red", Some("s1"), now).unwrap());

    let holds: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM holds WHERE issue='630'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(holds, 1);

    let unit = store.get_unit("630").unwrap().unwrap();
    assert_eq!(unit.status, UnitStatus::BlockedBuild);
    assert_eq!(unit.status_reason, "build red [stamp s1]");
    assert_eq!(unit.data["blocked_stamp"], json!("s1"));

    let b = budgets();
    assert_eq!(
        ledger::gate(&store, "630", &b, false, false).unwrap(),
        Gate::Blocked { reason: "build red [stamp s1]".into() }
    );

    let held_log = store
        .events(&EventFilter { kind: Some(EventKind::Ledger), unit: Some("630".into()), ..Default::default() })
        .unwrap();
    assert_eq!(held_log.len(), 1);
    assert_eq!(held_log[0].summary, "held: blocked-build: build red");
}

#[test]
fn release_only_when_stamp_changes() {
    let mut store = setup("631");
    let now = t0() + Duration::hours(1);
    ledger::hold(&mut store, "631", UnitStatus::BlockedDiagnostic, "diag", Some("s1"), now).unwrap();

    assert!(!ledger::release_if_stamp_changed(&mut store, "631", "s1", now).unwrap());
    assert_eq!(store.get_unit("631").unwrap().unwrap().status, UnitStatus::BlockedDiagnostic);

    assert!(ledger::release_if_stamp_changed(&mut store, "631", "s2", now).unwrap());
    let unit = store.get_unit("631").unwrap().unwrap();
    assert_eq!(unit.status, UnitStatus::Queued);
    assert_eq!(unit.status_reason, "build stamp changed; released once");

    // Released once: a unit that is no longer blocked is left alone.
    assert!(!ledger::release_if_stamp_changed(&mut store, "631", "s3", now).unwrap());
}

#[test]
fn give_back_returns_lost_rounds() {
    let mut store = setup("640");
    session(&store, "640", LedgerKind::Implementation, 1);
    session(&store, "640", LedgerKind::Implementation, 2);
    session(&store, "640", LedgerKind::Implementation, 3);
    session(&store, "640", LedgerKind::Mechanical, 3);
    // Still running: not finished, so it is not given back.
    ledger::start(&store, "640", LedgerKind::Implementation, "m", "r", "g", t0() + Duration::minutes(4))
        .unwrap();
    // Review rows are never counted, so never given back.
    let review = ledger::start(&store, "640", LedgerKind::Review, "m", "r", "g", t0() + Duration::minutes(3))
        .unwrap();
    ledger::finish(&store, review, None, false, json!(null)).unwrap();

    let since = t0() + Duration::minutes(2);
    let now = t0() + Duration::hours(2);
    assert_eq!(ledger::give_back(&mut store, "640", since, "usage limit outage", now).unwrap(), 3);
    assert_eq!(ledger::counts(&store, "640").unwrap().new_sessions, 2);

    // Second call finds nothing left to give back.
    assert_eq!(ledger::give_back(&mut store, "640", since, "usage limit outage", now).unwrap(), 0);

    let log = store
        .events(&EventFilter { kind: Some(EventKind::Ledger), unit: Some("640".into()), ..Default::default() })
        .unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].data["count"], json!(3));
}

#[test]
fn finish_unknown_id_is_an_error() {
    let store = setup("650");
    assert!(ledger::finish(&store, 999_999, Some(1.0), false, json!(null)).is_err());
}

#[test]
fn infrastructure_is_never_counted() {
    let store = setup("651");
    ledger::record_infrastructure(&store, "651-port2", "socket reset", t0()).unwrap();
    let c = ledger::counts(&store, "651").unwrap();
    assert_eq!((c.new_sessions, c.impl_since_checkpoint, c.diagnostics, c.integrations), (0, 0, 0, 0));
}

#[test]
fn plan_validation_rejects_each_short_field() {
    let store = setup("660");
    let ok = plan(PLAN_A);
    assert!(ledger::approve(&store, "660", &ok, t0()).unwrap().is_ok());

    let cases: Vec<(DiagnosticPlan, &str)> = vec![
        (DiagnosticPlan { decision: "skip".into(), ..plan("a different and long enough plan") }, "decision"),
        (DiagnosticPlan { root_cause: "short".into(), ..plan("a different and long enough plan") }, "root_cause"),
        (DiagnosticPlan { changed_plan: "too short".into(), ..plan("x") }, "changed_plan"),
        (DiagnosticPlan { why_different: "why".into(), ..plan("another distinct plan text here") }, "why_different"),
        (DiagnosticPlan { tests: vec![], ..plan("another distinct plan text here") }, "tests"),
        (DiagnosticPlan { tests: vec!["cargo".into()], ..plan("another distinct plan text here") }, "test 'cargo'"),
    ];
    for (bad, field) in cases {
        let reason = ledger::approve(&store, "660", &bad, t0()).unwrap().unwrap_err();
        assert!(reason.contains(field), "expected '{field}' in '{reason}'");
    }
}

// Python: test_priority_recovery.py::test_overall_shared_budget_still_applies. The extra
// integration grant raises the integration cap only; the total work-session budget still refuses.
#[test]
fn the_extra_integration_grant_never_beats_the_total_work_session_cap() {
    let store = setup("622");
    let b = budgets();
    for m in 0..8 {
        session(&store, "622", LedgerKind::Mechanical, m);
    }
    assert_eq!(
        ledger::gate(&store, "622", &b, true, true).unwrap(),
        Gate::Exhausted { reason: "8 of 8 work sessions used".into() }
    );
    assert_eq!(
        ledger::gate(&store, "622", &b, false, true).unwrap(),
        Gate::Exhausted { reason: "8 of 8 work sessions used".into() }
    );
}

// Python: test_workflow.py::test_mechanical_bounce_is_not_the_one_correction. A mechanical session
// spends the total budget but is not an implementation attempt, so it does not reach the checkpoint.
#[test]
fn a_mechanical_session_counts_toward_the_cap_but_not_the_checkpoint() {
    let store = setup("623");
    let b = budgets();
    session(&store, "623", LedgerKind::Implementation, 1);
    session(&store, "623", LedgerKind::Mechanical, 2);
    let c = ledger::counts(&store, "623").unwrap();
    assert_eq!((c.new_sessions, c.impl_since_checkpoint), (2, 1));
    assert_eq!(ledger::gate(&store, "623", &b, false, false).unwrap(), Gate::Run);

    session(&store, "623", LedgerKind::Implementation, 3);
    assert!(matches!(ledger::gate(&store, "623", &b, false, false).unwrap(), Gate::Diagnostic { .. }));
}
