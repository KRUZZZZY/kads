//! D-118: `kads doctor migrate-stuck` moves each legacy class once, with one audit event per unit,
//! and resets only imported budgets.

use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_cli::stuck::{apply, no_exit_rule, plan};
use kads_core::config::ConfigSet;
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_store::{EventFilter, Store};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap()
}

fn put(store: &Store, id: &str, status: UnitStatus, reason: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, id, t0());
    u.status = status;
    u.status_reason = reason.to_string();
    store.upsert_unit(&u).unwrap();
    u
}

/// One counted ledger row; `imported` rows carry the legacy event key, as import-legacy writes them.
fn ledger(store: &Store, issue: &str, kind: &str, imported: bool) {
    let data = if imported { json!({"key": format!("/legacy/{issue}"), "kind": kind}) } else { json!({"outcome": "fixed"}) };
    store
        .conn()
        .execute(
            "INSERT INTO ledger_events (issue, kind, alias, at, state, historical, cancelled, data) \
             VALUES (?1, ?2, ?1, '2026-11-04T12:00:00.000Z', 'finished', 0, 0, ?3)",
            rusqlite::params![issue, kind, data.to_string()],
        )
        .unwrap();
}

fn cfg() -> ConfigSet {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    ConfigSet::load(&dir).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn each_class_moves_once_and_only_imported_budgets_reset() {
    let cfg = cfg();
    let mut store = Store::open_in_memory().unwrap();
    put(&store, "b1", UnitStatus::Waiting, "imported: was batched");
    let mut dep = put(&store, "b2", UnitStatus::Waiting, "imported: was batched");
    dep.depends_on = vec!["elsewhere".into()]; // waits on something: not the migration's to move
    store.upsert_unit(&dep).unwrap();
    put(&store, "c1", UnitStatus::Waiting, "legacy: claimed");
    put(&store, "d1", UnitStatus::DriverError, "legacy outcome driver-error");
    ledger(&store, "d1", "implementation", true);
    put(&store, "d2", UnitStatus::DriverError, "fail step: agent crashed"); // a real KADS failure stays
    put(&store, "p1", UnitStatus::Parked, "budget spent again after one escalation (diagnostic budget spent); evidence: last run -, 0 review(s)");
    for kind in ["implementation", "implementation", "diagnostic", "implementation", "diagnostic"] {
        ledger(&store, "p1", kind, true);
    }
    let mut p1 = store.get_unit("p1").unwrap().unwrap();
    p1.data = json!({"budget_extra_sessions": 2});
    store.upsert_unit(&p1).unwrap();
    // Budget spent by KADS itself: parked on purpose, not migrated.
    put(&store, "p2", UnitStatus::Parked, "budget spent on the top rung (2 of 2 work sessions used); evidence: last run -, 0 review(s)");
    ledger(&store, "p2", "implementation", true);
    ledger(&store, "p2", "implementation", false);

    let moves = plan(&store).unwrap();
    let got: Vec<(&str, &str, UnitStatus, u32)> =
        moves.iter().map(|m| (m.unit.as_str(), m.class, m.to, m.ledger_rows)).collect();
    assert_eq!(
        got,
        vec![
            ("b1", "batched", UnitStatus::Queued, 0),
            ("c1", "claimed", UnitStatus::Queued, 0),
            ("d1", "legacy-outcome", UnitStatus::Queued, 1),
            ("p1", "import-budget", UnitStatus::Queued, 5),
        ]
    );
    assert_eq!(no_exit_rule(&store).unwrap().len(), 1);

    apply(&mut store, &cfg, &moves, t0()).unwrap();
    for id in ["b1", "c1", "d1", "p1"] {
        assert_eq!(store.get_unit(id).unwrap().unwrap().status, UnitStatus::Queued, "{id}");
    }
    assert_eq!(store.get_unit("d2").unwrap().unwrap().status, UnitStatus::DriverError);
    assert_eq!(store.get_unit("p2").unwrap().unwrap().status, UnitStatus::Parked);
    assert!(store.get_unit("p1").unwrap().unwrap().data.get("budget_extra_sessions").is_none());
    let counts = kads_job::ledger::counts(&store, "p1").unwrap();
    assert_eq!((counts.new_sessions, counts.diagnostics), (0, 0), "imported rows no longer count");
    let p2 = kads_job::ledger::counts(&store, "p2").unwrap();
    assert_eq!(p2.new_sessions, 2, "untouched");

    // One status event per moved unit, by the migration.
    let events = store.events(&EventFilter { kind: Some(kads_core::model::EventKind::UnitStatus), ..Default::default() }).unwrap();
    assert_eq!(events.iter().filter(|e| e.actor == "migrate-stuck").count(), 4);

    // Idempotent: nothing left to move, and the no-exit rule is quiet.
    assert!(plan(&store).unwrap().is_empty());
    assert!(no_exit_rule(&store).unwrap().is_empty());
}
