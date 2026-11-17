//! `Store::open_read_only` and `Store::max_event_id`: the GUI's read-only path.

use chrono::{DateTime, TimeZone, Utc};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_store::Store;

fn at(min: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap() + chrono::Duration::minutes(min)
}

fn event(min: i64) -> EventRecord {
    EventRecord::new(EventKind::Operator, "test", format!("event at {min}")).at(at(min))
}

fn unit(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Port, format!("Port {id}"), at(0));
    u.status = UnitStatus::Rework;
    u.lane = Some("fix-1".into());
    u
}

#[test]
fn open_read_only_reads_a_migrated_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("kads.db");
    {
        let store = Store::open(&path).unwrap();
        store.upsert_unit(&unit("u1")).unwrap();
        store.upsert_unit(&unit("u2")).unwrap();
    }
    let ro = Store::open_read_only(&path).unwrap();
    assert_eq!(ro.schema_version(), 3);
    let units = ro.list_units().unwrap();
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].id, "u1");
    assert_eq!(ro.get_unit("u2").unwrap().unwrap().title, "Port u2");
}

#[test]
fn writes_through_a_read_only_store_fail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    Store::open(&path).unwrap();
    let mut ro = Store::open_read_only(&path).unwrap();
    assert!(ro.append_event(&event(0)).is_err());
    assert!(ro.upsert_unit(&unit("u1")).is_err());
    assert!(ro.kv_set("k", "v", at(0)).is_err());
    assert!(ro.record_tick(at(0), &[]).is_err());
    assert_eq!(ro.list_units().unwrap().len(), 0);
}

#[test]
fn missing_file_is_an_error_and_is_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("kads.db");
    let Err(err) = Store::open_read_only(&path) else { panic!("missing file must fail") };
    assert!(err.to_string().contains(&path.display().to_string()));
    assert!(!path.exists());
}

#[test]
fn max_event_id_is_zero_when_empty_and_grows_with_appends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    let store = Store::open(&path).unwrap();
    assert_eq!(store.max_event_id().unwrap(), 0);
    let first = store.append_event(&event(0)).unwrap();
    assert_eq!(store.max_event_id().unwrap(), first);

    let ro = Store::open_read_only(&path).unwrap();
    assert_eq!(ro.max_event_id().unwrap(), first);

    let second = store.append_event(&event(1)).unwrap();
    assert!(second > first);
    assert_eq!(store.max_event_id().unwrap(), second);
    assert_eq!(ro.max_event_id().unwrap(), second);
}

#[test]
fn unmigrated_file_is_refused_with_the_migrate_hint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    // An empty SQLite file: user_version 0, so older than the three migrations this build knows.
    rusqlite::Connection::open(&path).unwrap();
    let Err(err) = Store::open_read_only(&path) else { panic!("old schema must fail") };
    let msg = err.to_string();
    assert!(msg.contains("store schema 0 is older than this build (3)"), "{msg}");
    assert!(msg.contains("run any kads command once to migrate"), "{msg}");
}

#[test]
fn schema_one_file_is_refused_read_only_until_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    {
        // A schema-1 store: user_version 1 (the tables are not needed for the version check).
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }
    let Err(err) = Store::open_read_only(&path) else { panic!("schema 1 must be refused") };
    let msg = err.to_string();
    assert!(msg.contains("store schema 1 is older than this build (3)"), "{msg}");
}
