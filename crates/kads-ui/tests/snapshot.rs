//! `snapshot::snapshot`: a read-only view model from a kads home. The home is a temp directory
//! holding the example config and a store made by `Store::open`.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use kads_core::model::UnitKind;
use kads_core::records::Unit;
use kads_store::Store;
use kads_ui::snapshot;
use serde_json::json;

/// The 29 top-level keys of the old Zene Status view model, in emitted order.
const KEYS: [&str; 29] = [
    "at", "day", "epoch", "lanes", "sessions", "accounts", "train", "health", "quotas", "machine",
    "builds", "top", "plan_value", "progress", "v24", "delivered", "totals", "numbers", "queue_line",
    "ladder", "tiers", "milestones", "events", "notes", "pipeline_notes", "background", "schedule",
    "attention", "headline",
];

fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene")
}

/// A temp home holding a copy of the example config files.
fn home_with_example_config() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    for entry in fs::read_dir(example_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "toml") {
            fs::copy(&path, home.path().join(path.file_name().unwrap())).unwrap();
        }
    }
    home
}

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

#[test]
fn snapshot_of_a_migrated_home_has_the_view_model_keys() {
    let home = home_with_example_config();
    let db = home.path().join("state").join("kads.db");
    drop(Store::open(&db).unwrap());

    let snap = snapshot::snapshot(home.path(), Some(fixed_now())).unwrap();
    assert_eq!(snap.event_id, 0);
    assert_eq!(snap.built_at, fixed_now());

    let obj = snap.vm.as_object().expect("view model is a JSON object");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let mut expected: Vec<&str> = KEYS.to_vec();
    expected.push("kads");
    assert_eq!(keys.len(), 30);
    for key in expected {
        assert!(obj.contains_key(key), "missing key {key}");
    }
}

#[test]
fn snapshot_event_id_follows_the_log() {
    let home = home_with_example_config();
    let db = home.path().join("state").join("kads.db");
    let store = Store::open(&db).unwrap();
    let id = store
        .append_event(&kads_core::records::EventRecord::new(
            kads_core::model::EventKind::Operator,
            "test",
            "snapshot probe",
        ))
        .unwrap();
    drop(store);

    let snap = snapshot::snapshot(home.path(), Some(fixed_now())).unwrap();
    assert_eq!(snap.event_id, id);
}

#[test]
fn missing_store_is_an_error_that_names_the_path() {
    let home = home_with_example_config();
    let db = home.path().join("state").join("kads.db");
    let err = snapshot::snapshot(home.path(), Some(fixed_now())).expect_err("store is missing");
    let msg = format!("{err:#}");
    assert!(msg.contains(&db.display().to_string()), "{msg}");
    assert!(!db.exists(), "a snapshot must not create the store");
}

#[test]
fn missing_config_is_an_error_not_a_panic() {
    let home = tempfile::tempdir().unwrap();
    assert!(snapshot::snapshot(home.path(), Some(fixed_now())).is_err());
}

#[test]
fn live_resources_reads_the_configured_disk_path() {
    let home = home_with_example_config();
    let cfg = kads_core::config::ConfigSet::load(home.path()).unwrap();
    let res = snapshot::live_resources(&cfg);
    let disk = Path::new(&cfg.repo.resources.disk_path);
    assert_eq!(res.disk_free_gb, kads_quota::resources::free_disk_gb(disk));
}

/// The example home with the `haiku-bugs` lane enabled and a `[sweep_gate]` that is in force: the
/// example repo's fix base is train 35, past activation (D-60).
fn home_with_sweep_gate() -> tempfile::TempDir {
    let home = home_with_example_config();
    let lanes_path = home.path().join("lanes.toml");
    let lanes = fs::read_to_string(&lanes_path).unwrap();
    let off = "name = \"haiku-bugs\"\nkind = \"bug\"\nenabled = false";
    assert_eq!(lanes.matches(off).count(), 1, "the example lane block changed");
    fs::write(&lanes_path, lanes.replace(off, "name = \"haiku-bugs\"\nkind = \"bug\"\nenabled = true")).unwrap();
    let policy_path = home.path().join("policy.toml");
    let mut policy = fs::read_to_string(&policy_path).unwrap();
    policy.push_str(
        "\n[sweep_gate]\nenabled = true\nactivate_after_train = 26\nitem_filter = 'unit.cluster starts_with \"gui-\"'\n",
    );
    fs::write(&policy_path, policy).unwrap();
    home
}

/// The status view model must show the sweep gate's refusal while the gate is exclusive. The
/// snapshot judges lanes on the same world the tick does, so the lane reads blocked, not free.
#[test]
fn status_snapshot_shows_the_sweep_gate_refusal_while_exclusive() {
    let home = home_with_sweep_gate();
    let store = Store::open(&home.path().join("state").join("kads.db")).unwrap();
    // An open Terra finding in a tier the lane does not take: the gate is exclusive.
    let mut terra = Unit::new("1101", UnitKind::Bug, "menu undo", fixed_now());
    terra.tier = Some("bug-hard".into());
    terra.data = json!({ "cluster": "gui-menu" });
    store.upsert_unit(&terra).unwrap();
    // An ordinary bug on the lane's tier, which the lane would take were the gate off.
    let mut ordinary = Unit::new("1102", UnitKind::Bug, "ordinary bug", fixed_now());
    ordinary.tier = Some("bug-easy".into());
    store.upsert_unit(&ordinary).unwrap();
    drop(store);

    let snap = snapshot::snapshot(home.path(), Some(fixed_now())).unwrap();
    let lanes = snap.vm["lanes"].as_array().expect("lanes rows");
    let row = lanes.iter().find(|r| r["name"] == "haiku-bugs").expect("the enabled lane row");
    assert_eq!(row["gate"], "sweep_gate", "{row}");
    assert_eq!(row["level"], "warn", "{row}");
    assert!(row["state"].as_str().unwrap().starts_with("blocked: sweep_gate"), "{row}");
    assert!(row["reason"].as_str().unwrap().starts_with("Terra priority: ordinary work is paused"), "{row}");
}
