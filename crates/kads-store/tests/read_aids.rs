//! D-105: the read aids. `list_units` answers from its parsed copy only while no unit was written,
//! by this connection or any other; `events` with `after_id` reads only newer events; the aids are
//! created outside the numbered migrations, so the schema version an older binary checks is unchanged.

use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_store::{EventFilter, Store};

fn at(min: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap() + chrono::Duration::minutes(min)
}

fn unit(id: &str, title: &str) -> Unit {
    Unit::new(id, UnitKind::Bug, title, at(0))
}

fn titles(store: &Store) -> Vec<String> {
    store.list_units().unwrap().into_iter().map(|u| u.title).collect()
}

#[test]
fn repeated_lists_share_one_parse_until_a_unit_is_written() {
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("a", "A")).unwrap();
    let first = store.units_shared().unwrap();
    let second = store.units_shared().unwrap();
    assert!(Arc::ptr_eq(&first, &second), "no write between: the parsed copy is shared");

    store.upsert_unit(&unit("b", "B")).unwrap();
    let third = store.units_shared().unwrap();
    assert!(!Arc::ptr_eq(&second, &third), "an insert is seen");
    assert_eq!(titles(&store), ["A", "B"]);

    store.set_status("a", UnitStatus::Held, "test", "test", at(1)).unwrap();
    assert_eq!(store.get_unit("a").unwrap().unwrap().status, UnitStatus::Held);
    assert_eq!(store.list_units().unwrap()[0].status, UnitStatus::Held, "an update is seen");

    store.conn().execute("DELETE FROM units WHERE id = 'b'", []).unwrap();
    assert_eq!(titles(&store), ["A"], "a delete through the raw connection is seen");
}

#[test]
fn a_write_by_another_connection_is_seen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    let reader = Store::open(&path).unwrap();
    let writer = Store::open(&path).unwrap();
    writer.upsert_unit(&unit("a", "A")).unwrap();
    assert_eq!(titles(&reader), ["A"]);
    let mut changed = unit("a", "A2");
    changed.status = UnitStatus::Fixing;
    writer.upsert_unit(&changed).unwrap();
    assert_eq!(titles(&reader), ["A2"], "the other connection's update raised the version");
    writer.upsert_unit(&unit("b", "B")).unwrap();
    assert_eq!(titles(&reader), ["A2", "B"]);
}

#[test]
fn units_read_inside_a_transaction_are_not_cached() {
    let store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("a", "A")).unwrap();
    assert_eq!(titles(&store), ["A"]);
    store.conn().execute_batch("BEGIN").unwrap();
    store.upsert_unit(&unit("a", "uncommitted")).unwrap();
    assert_eq!(titles(&store), ["uncommitted"], "the transaction sees its own write");
    store.conn().execute_batch("ROLLBACK").unwrap();
    assert_eq!(titles(&store), ["A"], "the rolled-back write was never cached");
}

#[test]
fn the_read_aids_leave_the_schema_version_alone_and_are_created_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    let version = Store::open(&path).unwrap().schema_version();
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version(), version, "no numbered migration: an older binary still opens it");
    let names: Vec<String> = {
        let mut stmt = store
            .conn()
            .prepare("SELECT name FROM sqlite_master WHERE name LIKE 'units_version%' OR name LIKE 'idx_events_kind%' OR name = 'idx_quota_samples_latest' ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(
        names,
        [
            "idx_events_kind_at",
            "idx_events_kind_id",
            "idx_quota_samples_latest",
            "units_version",
            "units_version_del",
            "units_version_ins",
            "units_version_upd"
        ]
    );
}

#[test]
fn a_read_only_handle_on_a_store_without_the_aids_still_lists_units() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    {
        let store = Store::open(&path).unwrap();
        store.upsert_unit(&unit("a", "A")).unwrap();
        // As a store last written by a binary before D-105 would be.
        store
            .conn()
            .execute_batch(
                "DROP TRIGGER units_version_ins; DROP TRIGGER units_version_upd; DROP TRIGGER units_version_del; DROP TABLE units_version;",
            )
            .unwrap();
    }
    let ro = Store::open_read_only(&path).unwrap();
    assert_eq!(titles(&ro), ["A"]);
    assert_eq!(titles(&ro), ["A"]);
}

#[test]
fn after_id_reads_only_newer_events() {
    let store = Store::open_in_memory().unwrap();
    let ids: Vec<i64> = (0..5)
        .map(|i| {
            let kind = if i % 2 == 0 { EventKind::Notify } else { EventKind::Operator };
            store.append_event(&EventRecord::new(kind, "test", format!("e{i}")).at(at(i))).unwrap()
        })
        .collect();
    let all = store.events(&EventFilter { kind: Some(EventKind::Notify), ..EventFilter::default() }).unwrap();
    let newer = store
        .events(&EventFilter { kind: Some(EventKind::Notify), after_id: Some(ids[0]), ..EventFilter::default() })
        .unwrap();
    assert_eq!(all.iter().map(|e| e.summary.as_str()).collect::<Vec<_>>(), ["e0", "e2", "e4"]);
    assert_eq!(newer.iter().map(|e| e.summary.as_str()).collect::<Vec<_>>(), ["e2", "e4"]);
}
