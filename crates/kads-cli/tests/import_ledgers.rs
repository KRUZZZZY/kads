//! `import-legacy` seeds the version ledger and the repair queue from the Python ledgers
//! (`TRAIN-VERSIONS.json`, `merge/SOL-REPAIRS.json`). The fixtures are written by each test with
//! invented values in the same shape; no live data is used.

use std::fs;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_cli::import::import_legacy;
use kads_core::model::EventKind;
use kads_store::{EventFilter, Store, REPAIR_PENDING, REPAIR_PROMOTED, REPAIR_SUPERSEDED};
use kads_train::versions::{current, history};
use kads_core::config::repo::VersionsCfg;
use serde_json::{json, Value};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 9, 0, 0).unwrap()
}

fn sha(c: char) -> String {
    std::iter::repeat_n(c, 40).collect()
}

fn versions_fixture() -> Value {
    json!({
        "schema": 1,
        "milestone": [0, 4],
        "stage": "alpha",
        "milestone_name": "Test milestone",
        "baseline": "050/base",
        "baseline_sha": sha('a'),
        "history": [
            {"milestone": "0.4", "feature_train": 0, "revision": 1, "stage": "alpha",
             "display_version": "0.4.0.1-alpha", "version": "0.4.0-alpha.1", "train_label": "0.1",
             "train": "050/m0-train-1", "sha": sha('b'), "base": "050/base", "kind": "maintenance",
             "feature_items": [], "evidence": "invented evidence", "feature_merge_evidence": []},
            {"milestone": "0.4", "feature_train": 1, "revision": 0, "stage": "alpha",
             "display_version": "0.4.1.0-alpha", "version": "0.4.1-alpha.0", "train_label": "1.0",
             "train": "050/m0-train-2", "sha": sha('c'), "base": "050/m0-train-1", "kind": "feature",
             "feature_items": ["Q050-1"], "evidence": null, "feature_merge_evidence": null}
        ]
    })
}

fn repairs_fixture() -> Value {
    json!([
        {"id": "repair-old", "train": "050/m0-train-1", "base": sha('d'), "source_head": sha('e'),
         "commit": sha('f'), "branch": "fix/repair-old", "worktree": "/invented/wt", "summary": "first try",
         "paths": ["src/a.cpp"], "checks": [], "status": "superseded", "at": "2026-11-01T10:00:00",
         "source": null, "superseded_by": "repair-new"},
        {"id": "repair-new", "train": "050/m0-train-1", "base": sha('d'), "source_head": sha('e'),
         "commit": sha('1'), "branch": "fix/repair-new", "worktree": "/invented/wt", "summary": "corrected",
         "paths": ["src/a.cpp", "tests/x.txt"], "checks": [{"verdict": "ok"}], "status": "pending",
         "at": "2026-11-02T10:00:00", "source": "invented-agent"},
        {"id": "repair-done", "train": "050/m0-train-1", "base": sha('9'), "source_head": sha('8'),
         "commit": sha('7'), "branch": "fix/repair-done", "worktree": "/invented/wt", "summary": "applied",
         "paths": ["docs/x.md"], "checks": [], "status": "promoted", "promoted_train": "050/m0-train-2",
         "at": "2026-10-30T09:00:00", "source": null}
    ])
}

/// A legacy directory with both ledgers, from the given JSON values.
fn legacy(versions: &Value, repairs: &Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("TRAIN-VERSIONS.json"), versions.to_string()).unwrap();
    fs::create_dir_all(dir.path().join("merge")).unwrap();
    fs::write(dir.path().join("merge/SOL-REPAIRS.json"), repairs.to_string()).unwrap();
    dir
}

fn open(dir: &Path) -> Store {
    Store::open(&dir.join("kads.db")).unwrap()
}

fn ledger_events(store: &Store) -> usize {
    let events = store.events(&EventFilter { kind: Some(EventKind::Import), ..EventFilter::default() }).unwrap();
    events.iter().filter(|e| e.summary.starts_with("legacy ledgers")).count()
}

fn no_seed() -> VersionsCfg {
    VersionsCfg {
        milestone: [0, 4],
        stage: "alpha".into(),
        feature_cluster_prefixes: vec!["Q050-".into()],
        feature_branch_prefixes: vec!["feat/050-".into()],
        seed: None,
    }
}

#[test]
fn first_import_seeds_both_ledgers_and_a_second_changes_nothing() {
    let src = legacy(&versions_fixture(), &repairs_fixture());
    let home = tempfile::tempdir().unwrap();
    let mut store = open(home.path());

    let first = import_legacy(&mut store, src.path(), now(), false).unwrap();
    assert_eq!(first.ledgers.versions, "written");
    assert_eq!(first.ledgers.version_rows, 3, "the seed row and two history rows");
    assert_eq!(first.ledgers.current_version.as_deref(), Some("0.4.1.0-alpha"));
    assert_eq!((first.ledgers.repairs_read, first.ledgers.repairs_added, first.ledgers.repairs_present), (3, 3, 0));
    assert_eq!(ledger_events(&store), 1);

    // The version ledger has the seed first and the newest row last, so no seed block is needed.
    let rows = history(&store, &no_seed()).unwrap();
    assert_eq!(rows.iter().map(|r| r.train.as_str()).collect::<Vec<_>>(), ["050/base", "050/m0-train-1", "050/m0-train-2"]);
    assert_eq!(rows[0].kind, "seed");
    assert_eq!(current(&store, &no_seed(), None, None).unwrap().id.display_version, "0.4.1.0-alpha");
    assert_eq!(rows[1].evidence, Some(json!("invented evidence")));

    // The repair queue keeps each status, the supersession both ways, and the promotion.
    let old = store.repair("repair-old").unwrap().unwrap();
    assert_eq!((old.status.as_str(), old.superseded_by.as_deref()), (REPAIR_SUPERSEDED, Some("repair-new")));
    let new = store.repair("repair-new").unwrap().unwrap();
    assert_eq!((new.status.as_str(), new.supersedes.as_slice()), (REPAIR_PENDING, ["repair-old".to_string()].as_slice()));
    assert_eq!(new.paths, vec!["src/a.cpp".to_string(), "tests/x.txt".to_string()]);
    assert_eq!(new.base_name, "", "the Python queue never recorded a base name");
    let done = store.repair("repair-done").unwrap().unwrap();
    assert_eq!((done.status.as_str(), done.promoted_train.as_deref()), (REPAIR_PROMOTED, Some("050/m0-train-2")));
    assert_eq!(done.created, done.updated);

    // A second import of the same files: both ledgers are left as they are, and no event is written.
    let again = import_legacy(&mut store, src.path(), now(), false).unwrap();
    assert_eq!(again.ledgers.versions, "kept");
    assert_eq!((again.ledgers.repairs_added, again.ledgers.repairs_present), (0, 3));
    assert_eq!(history(&store, &no_seed()).unwrap().len(), 3);
    assert_eq!(ledger_events(&store), 1);
}

#[test]
fn a_dry_run_reports_the_same_counts_and_writes_nothing() {
    let src = legacy(&versions_fixture(), &repairs_fixture());
    let home = tempfile::tempdir().unwrap();
    let mut store = open(home.path());
    let dry = import_legacy(&mut store, src.path(), now(), true).unwrap().ledgers;
    assert_eq!(dry.versions, "written");
    assert_eq!((dry.repairs_read, dry.repairs_added, dry.repairs_present), (3, 3, 0));
    assert!(history(&store, &no_seed()).unwrap().is_empty());
    assert!(store.repairs(None).unwrap().is_empty());
    assert_eq!(ledger_events(&store), 0);
}

#[test]
fn a_history_that_does_not_chain_is_skipped_with_its_reason_and_writes_no_versions() {
    let mut versions = versions_fixture();
    versions["history"][1]["base"] = json!("050/elsewhere");
    let src = legacy(&versions, &repairs_fixture());
    let home = tempfile::tempdir().unwrap();
    let mut store = open(home.path());
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();
    assert_eq!(report.ledgers.versions, "refused");
    assert!(report.skipped.iter().any(|s| s.file == "TRAIN-VERSIONS.json" && s.reason.contains("has base 050/elsewhere")));
    assert!(history(&store, &no_seed()).unwrap().is_empty());
    // The repair queue is independent of the version ledger and still imports.
    assert_eq!(report.ledgers.repairs_added, 3);
}

#[test]
fn version_words_that_disagree_with_their_numbers_are_refused() {
    let mut versions = versions_fixture();
    versions["history"][0]["display_version"] = json!("0.4.9.9-alpha");
    let src = legacy(&versions, &json!([]));
    let home = tempfile::tempdir().unwrap();
    let mut store = open(home.path());
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();
    assert_eq!(report.ledgers.versions, "skipped");
    assert!(report.skipped.iter().any(|s| s.reason.contains("disagree")), "{:?}", report.skipped);
    assert!(history(&store, &no_seed()).unwrap().is_empty());
}

#[test]
fn a_repair_with_an_unknown_status_skips_the_repair_file_and_writes_nothing() {
    let mut repairs = repairs_fixture();
    repairs[1]["status"] = json!("applied");
    let src = legacy(&versions_fixture(), &repairs);
    let home = tempfile::tempdir().unwrap();
    let mut store = open(home.path());
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();
    assert!(report.skipped.iter().any(|s| s.file == "merge/SOL-REPAIRS.json" && s.reason.contains("'applied'")));
    assert!(store.repairs(None).unwrap().is_empty());
    // The version ledger is a separate file and still seeds.
    assert_eq!(report.ledgers.versions, "written");
}

#[test]
fn a_missing_ledger_file_is_absent_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut store = open(home.path());
    let report = import_legacy(&mut store, dir.path(), now(), false).unwrap();
    assert_eq!(report.ledgers.versions, "absent");
    assert_eq!(report.ledgers.repairs_read, 0);
    assert!(report.skipped.iter().all(|s| !s.file.ends_with(".json") || s.reason.contains("missing")));
}
