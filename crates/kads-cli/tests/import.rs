//! `kads import-legacy` against the legacy-qwen fixture: the fixture is a trimmed copy of the
//! real `qwen/` directory (see `tests/fixtures/legacy-qwen`). The source must never change.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use kads_cli::import::{import_legacy, FINGERPRINT_KEY};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_store::{EventFilter, Store};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-qwen")
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn open_store(dir: &tempfile::TempDir) -> Store {
    Store::open(&dir.path().join("kads.db")).expect("open store")
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .conn()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .expect("count rows")
}

fn import_events(store: &Store) -> usize {
    store
        .events(&EventFilter {
            kind: Some(EventKind::Import),
            ..EventFilter::default()
        })
        .expect("events")
        .len()
}

/// Sha256 of every file under `root`, keyed by relative path.
fn hash_tree(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let digest = Sha256::digest(fs::read(&path).expect("read file"));
                let rel = path.strip_prefix(root).expect("under root");
                out.insert(rel.display().to_string(), format!("{digest:x}"));
            }
        }
    }
    out
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let dst = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &dst);
        } else {
            fs::copy(&path, &dst).expect("copy file");
        }
    }
}

/// One line per unit (`id status tier lane`), then the table counts and status counts.
fn summary(store: &Store) -> String {
    let mut lines: Vec<String> = store
        .list_units()
        .expect("units")
        .iter()
        .map(|u| {
            format!(
                "{} {} {} {}",
                u.id,
                u.status,
                u.tier.as_deref().unwrap_or("-"),
                u.lane.as_deref().unwrap_or("-")
            )
        })
        .collect();
    lines.sort();
    lines.push("# counts".to_string());
    lines.push(format!("units {}", count(store, "units")));
    lines.push(format!("accepted {}", count(store, "accepted")));
    lines.push(format!("quota_samples {}", count(store, "quota_samples")));
    lines.push(format!("account_blocks {}", count(store, "account_blocks")));
    lines.push(format!("ledger_events {}", count(store, "ledger_events")));
    lines.push(format!("checkpoints {}", count(store, "checkpoints")));
    lines.push(format!("holds {}", count(store, "holds")));
    lines.push(format!("import_events {}", import_events(store)));
    for (status, n) in store.count_by_status().expect("status counts") {
        lines.push(format!("status {status} {n}"));
    }
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for u in store.list_units().expect("units") {
        *kinds.entry(u.kind.to_string()).or_insert(0) += 1;
    }
    for (kind, n) in kinds {
        lines.push(format!("kind {kind} {n}"));
    }
    lines.join("\n") + "\n"
}

#[test]
fn import_populates_every_category() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, &fixture(), now(), false).unwrap();
    assert!(report.changed);
    assert!(!store.list_units().unwrap().is_empty(), "units");
    assert!(!store.accepted_rows().unwrap().is_empty(), "accepted rows");
    assert!(count(&store, "quota_samples") > 0, "quota samples");
    assert!(!store.blocks().unwrap().is_empty(), "account blocks");
    assert!(count(&store, "ledger_events") > 0, "ledger events");
    assert_eq!(import_events(&store), 1, "one import event");
}

#[test]
fn golden_summary() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    import_legacy(&mut store, &fixture(), now(), false).unwrap();
    let got = summary(&store);
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-import.golden");
    if std::env::var("KADS_BLESS").as_deref() == Ok("1") {
        fs::write(&golden, &got).expect("write golden");
        return;
    }
    let want = fs::read_to_string(&golden)
        .expect("golden file missing; generate it with KADS_BLESS=1");
    assert_eq!(got, want);
}

#[test]
fn second_import_of_same_source_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    import_legacy(&mut store, &fixture(), now(), false).unwrap();
    let before = summary(&store);
    let later = Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap();
    let second = import_legacy(&mut store, &fixture(), later, false).unwrap();
    assert!(!second.changed);
    assert_eq!(summary(&store), before, "store unchanged by a second import");
    assert_eq!(import_events(&store), 1);
}

#[test]
fn source_directory_is_byte_identical_after_import() {
    let before = hash_tree(&fixture());
    assert!(!before.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    import_legacy(&mut store, &fixture(), now(), false).unwrap();
    assert_eq!(hash_tree(&fixture()), before);
}

#[test]
fn rework_account_is_an_advisory_pin_never_a_failover() {
    // The fixture's only account-tagged rework is "work"; change it to "personal" in a copy.
    let src = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), src.path());
    let path = src.path().join("rework/Q050-235.2.json");
    let mut rec: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(rec["claude_account"], "work");
    rec["claude_account"] = Value::from("personal");
    fs::write(&path, serde_json::to_vec_pretty(&rec).unwrap()).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    import_legacy(&mut store, src.path(), now(), false).unwrap();
    let unit = store
        .get_unit("Q050-235.2")
        .unwrap()
        .expect("unit from the rework record");
    assert_eq!(unit.account_pin.as_deref(), Some("personal"));
    assert_eq!(unit.failover_account, None);
    assert_eq!(unit.status, UnitStatus::Rework);
}

#[test]
fn legacy_queue_status_kind_and_priority_are_mapped() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, &fixture(), now(), false).unwrap();
    let unit = |id: &str| store.get_unit(id).unwrap().unwrap_or_else(|| panic!("unit {id}"));
    // CI bug rows whose queue_status is "accepted".
    assert_eq!(unit("ci-0ff72c5279856e5d").status, UnitStatus::Accepted);
    assert_eq!(unit("ci-748342d46d7e9dd9").status, UnitStatus::Accepted);
    // A bug row whose queue_status is "retry" (in the fixture's BUG-INVENTORY.jsonl).
    assert_eq!(unit("ci-6d61162ce0abfd39").status, UnitStatus::Retry);
    // A rework record on the feature-only lane duet-opus-deepseek.
    let rework = unit("Q050-235.2");
    assert_eq!(rework.kind, UnitKind::Feature);
    assert_eq!(rework.status, UnitStatus::Rework);
    // A feature row with priority "P2" is 40.
    assert_eq!(unit("Q050-498.1").priority, 40);
    // The five CI accepted rows name inventory units. Five ACCEPTED.tsv rows and four
    // FEATURES-ACCEPTED.tsv rows (Q050-014 excluded, it has a state record) name units that
    // are not in any inventory: nine units are created. Q050-014 is already Accepted from its
    // state record, so nothing is promoted.
    assert_eq!(report.created_from_accepted_row, 9);
    assert_eq!(report.promoted_by_accepted_row, 0);
    assert_eq!(report.status_by_legacy_queue_status.get("retry"), Some(&1));
    assert_eq!(report.status_by_legacy_queue_status.get("accepted"), Some(&5));
}

#[test]
fn accepted_row_promotes_a_queued_unit() {
    // Q050-221.2 is queued (ready) in the fixture; an accepted row for it must promote it.
    let src = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), src.path());
    let path = src.path().join("ACCEPTED.tsv");
    let mut text = fs::read_to_string(&path).unwrap();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(
        "Q050-221.2\tfeat/050-Q050-221.2-oc\t0123456789abcdef\tACCEPT\tSeeded pattern settings\treviewed-by:luna\n",
    );
    fs::write(&path, text).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();
    let unit = store.get_unit("Q050-221.2").unwrap().expect("unit");
    assert_eq!(unit.status, UnitStatus::Accepted);
    assert_eq!(unit.status_reason, "accepted row ACCEPT 0123456789ab");
    assert_eq!(unit.branch.as_deref(), Some("feat/050-Q050-221.2-oc"));
    assert_eq!(report.promoted_by_accepted_row, 1);
    assert_eq!(report.created_from_accepted_row, 9);
}

#[test]
fn dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, &fixture(), now(), true).unwrap();
    assert!(report.dry_run);
    assert!(report.changed);
    assert!(report.units > 0, "the report is still computed");
    assert_eq!(import_events(&store), 0);
    assert!(store.list_units().unwrap().is_empty());
    assert_eq!(count(&store, "ledger_events"), 0);
    assert!(store.kv_get(FINGERPRINT_KEY).unwrap().is_none());
}

const LADDER: &str = r#"{"tiers": [
  {"tier": "haiku-max", "below": 0.15},
  {"tier": "sonnet-high", "below": 0.35},
  {"tier": "opus-medium", "below": 0.6},
  {"tier": "opus-xhigh", "below": 1.01}
]}"#;

#[test]
fn untiered_feature_takes_its_tier_from_the_ladder_percentile() {
    // D-18: the first ladder rung whose `below` is above the percentile (Python `start(pct)`).
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("FEATURE-LADDER.json"), LADDER).unwrap();
    let rows = [
        r#"{"queue_id":"LOW","title":"a","queue_status":"queued","pct":0.1}"#,
        r#"{"queue_id":"MID","title":"b","queue_status":"queued","pct":0.5}"#,
        r#"{"queue_id":"TOP","title":"c","queue_status":"queued","pct":0.99}"#,
        r#"{"queue_id":"NOPCT","title":"d","queue_status":"queued"}"#,
        r#"{"queue_id":"TIERED","title":"e","queue_status":"queued","pct":0.1,"feature_tier":"opus-xhigh"}"#,
    ];
    fs::write(src.path().join("FEATURE-INVENTORY.jsonl"), rows.join("\n")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();

    assert_eq!(report.tier_from_pct, 3);
    assert_eq!(report.untiered_no_pct, 1);
    let get = |id: &str| store.get_unit(id).unwrap().expect("unit");
    assert_eq!(get("LOW").tier.as_deref(), Some("haiku-max"));
    assert_eq!(get("MID").tier.as_deref(), Some("opus-medium"));
    assert_eq!(get("TOP").tier.as_deref(), Some("opus-xhigh"));
    assert_eq!(get("LOW").data["tier_source"], "imported: ladder start(pct)");
    assert_eq!(get("NOPCT").tier, None);
    // A tier the source gave is kept, and no tier_source is recorded for it.
    assert_eq!(get("TIERED").tier.as_deref(), Some("opus-xhigh"));
    assert!(get("TIERED").data.get("tier_source").is_none());
}

#[test]
fn bug_pct_comes_from_the_direct_rank_then_the_rank_file_only_when_missing() {
    // BUG-RANK-DIRECT.json wins per id; BUG-RANK.json fills what it does not name. A pct the
    // inventory row gives is kept. An out-of-range value is not a percentile and is dropped.
    let src = tempfile::tempdir().unwrap();
    let rows = [
        r#"{"cluster":"B-BOTH","title":"a","queue_status":"queued"}"#,
        r#"{"cluster":"B-RANK","title":"b","queue_status":"queued"}"#,
        r#"{"cluster":"B-HAS","title":"c","queue_status":"queued","bug_pct":0.5}"#,
        r#"{"cluster":"B-BAD","title":"d","queue_status":"queued"}"#,
        r#"{"cluster":"B-NONE","title":"e","queue_status":"queued"}"#,
    ];
    fs::write(src.path().join("BUG-INVENTORY.jsonl"), rows.join("\n")).unwrap();
    fs::write(
        src.path().join("BUG-RANK.json"),
        r#"{"B-BOTH": 0.9, "B-RANK": 0.7, "B-HAS": 0.9, "B-BAD": 0.3}"#,
    )
    .unwrap();
    fs::write(
        src.path().join("BUG-RANK-DIRECT.json"),
        r#"{"B-BOTH": 0.2, "B-HAS": 0.9, "B-BAD": 1.5}"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();

    assert_eq!(report.bug_pct_from_rank, 3, "B-BOTH, B-RANK and B-BAD took a pct");
    let get = |id: &str| store.get_unit(id).unwrap().expect("unit");
    assert_eq!(get("B-BOTH").pct, Some(0.2), "direct wins over the rank file");
    assert_eq!(get("B-BOTH").data["pct_source"], "imported: BUG-RANK-DIRECT.json");
    assert_eq!(get("B-RANK").pct, Some(0.7));
    assert_eq!(get("B-RANK").data["pct_source"], "imported: BUG-RANK.json");
    assert_eq!(get("B-HAS").pct, Some(0.5), "the inventory pct is kept");
    assert!(get("B-HAS").data.get("pct_source").is_none());
    assert_eq!(get("B-BAD").pct, Some(0.3), "an out-of-range direct value is dropped");
    assert_eq!(get("B-NONE").pct, None);
}

#[test]
fn feature_pct_from_task_difficulty_fills_only_a_missing_pct_before_the_ladder() {
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("FEATURE-LADDER.json"), LADDER).unwrap();
    let rows = [
        r#"{"queue_id":"TD-LOW","title":"a","queue_status":"queued"}"#,
        r#"{"queue_id":"ROW-WINS","title":"b","queue_status":"queued","pct":0.9}"#,
        r#"{"queue_id":"TD-NONE","title":"c","queue_status":"queued"}"#,
        r#"{"queue_id":"TD-OUT","title":"d","queue_status":"queued"}"#,
    ];
    fs::write(src.path().join("FEATURE-INVENTORY.jsonl"), rows.join("\n")).unwrap();
    fs::write(
        src.path().join("TASK-DIFFICULTY.json"),
        r#"{"tasks": {
            "TD-LOW": {"rank": 1, "pct": 0.1},
            "ROW-WINS": {"rank": 2, "pct": 0.1},
            "TD-OUT": {"rank": 3, "pct": 2.0}
        }}"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();

    assert_eq!(report.pct_from_task_difficulty, 1, "only TD-LOW had no pct and a valid one");
    assert_eq!(report.tier_from_pct, 2, "TD-LOW and ROW-WINS are tiered from their pct");
    assert_eq!(report.untiered_no_pct, 2, "TD-NONE and TD-OUT stay untiered");
    let get = |id: &str| store.get_unit(id).unwrap().expect("unit");
    assert_eq!(get("TD-LOW").pct, Some(0.1));
    assert_eq!(get("TD-LOW").tier.as_deref(), Some("haiku-max"));
    assert_eq!(get("TD-LOW").data["pct_source"], "imported: TASK-DIFFICULTY.json");
    assert_eq!(get("ROW-WINS").pct, Some(0.9), "the row's pct is kept");
    assert_eq!(get("ROW-WINS").tier.as_deref(), Some("opus-xhigh"));
    assert!(get("ROW-WINS").data.get("pct_source").is_none());
    assert_eq!(get("TD-NONE").tier, None);
    assert_eq!(get("TD-OUT").tier, None);
}

#[test]
fn reimport_does_not_overwrite_a_fix_base_kads_promoted() {
    let src = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), src.path());
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    import_legacy(&mut store, src.path(), now(), false).unwrap();
    let legacy_base = fs::read_to_string(fixture().join("FIX-BASE")).unwrap().trim().to_string();
    assert_eq!(store.kv_get("fix_base").unwrap().as_deref(), Some(legacy_base.as_str()));
    assert_eq!(store.kv_get("fix_base.source").unwrap().as_deref(), Some("import"));

    // KADS promotes a train (kads-train sets the source to "kads"); the legacy FIX-BASE then changes.
    store.kv_set("fix_base", "kads-train-7", now()).unwrap();
    store.kv_set("fix_base.source", "kads", now()).unwrap();
    fs::write(src.path().join("FIX-BASE"), "050/legacy-after-promotion\n").unwrap();
    let later = Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap();
    let second = import_legacy(&mut store, src.path(), later, false).unwrap();
    assert!(second.changed, "the source changed, so the import ran");
    assert_eq!(store.kv_get("fix_base").unwrap().as_deref(), Some("kads-train-7"), "promoted base kept");
    assert_eq!(store.kv_get("fix_base.source").unwrap().as_deref(), Some("kads"));
}

#[test]
fn accepted_rows_carry_their_legacy_time_never_the_import_clock() {
    // Two rows, two sources of legacy time: a unit with a state record (its `finished` time) and a
    // unit with none (the accepted file's modification time). Neither may take the import clock.
    let src = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), src.path());
    fs::write(
        src.path().join("state/Q050-999.1.json"),
        r#"{"cluster": "Q050-999.1", "title": "Seeded", "finished": "2026-11-10T09:00:00Z"}"#,
    )
    .unwrap();
    let feat = src.path().join("FEATURES-ACCEPTED.tsv");
    let mut text = fs::read_to_string(&feat).unwrap();
    text.push_str("Q050-999.1\tfeat/050-Q050-999.1-oc\tcafe00000001\tACCEPT\tSeeded\treviewed-by:luna\n");
    fs::write(&feat, text).unwrap();
    let accepted = src.path().join("ACCEPTED.tsv");
    let mut text = fs::read_to_string(&accepted).unwrap();
    text.push_str("2999\tbugs/qwen-2999\tcafe00000002\tACCEPT\tSeeded\n");
    fs::write(&accepted, text).unwrap();
    let file_time = Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&accepted)
        .unwrap()
        .set_modified(file_time.into())
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    import_legacy(&mut store, src.path(), now(), false).unwrap();
    let rows = store.accepted_rows().unwrap();
    let at = |unit: &str| rows.iter().find(|r| r.unit == unit).expect(unit).at;
    assert_eq!(at("Q050-999.1"), Utc.with_ymd_and_hms(2026, 11, 10, 9, 0, 0).unwrap());
    assert_eq!(at("2999"), file_time);
    assert!(rows.iter().all(|r| r.at != now()), "no accepted row is stamped with the import clock");
    let unit = store.get_unit("2999").unwrap().expect("unit created from the row");
    assert_eq!(unit.status_since, file_time, "the status moved when the row was accepted");
}

// Python: test_workflow.py::test_feature_spec_recovery_skips_blank_queue_lines. Blank and
// whitespace-only lines in the legacy queue are skipped: the import is the same as the clean file.
#[test]
fn blank_lines_in_a_legacy_jsonl_queue_are_skipped() {
    let clean_dir = tempfile::tempdir().unwrap();
    let mut clean = open_store(&clean_dir);
    let clean_report = import_legacy(&mut clean, &fixture(), now(), false).unwrap();

    let src = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), src.path());
    let queue = src.path().join("CLAUDE-QUEUE.jsonl");
    let text = fs::read_to_string(&queue).unwrap();
    let mut padded = String::from("\n");
    for line in text.lines() {
        padded.push_str(line);
        padded.push_str("\n\n   \n");
    }
    fs::write(&queue, padded).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(&dir);
    let report = import_legacy(&mut store, src.path(), now(), false).unwrap();
    assert_eq!(summary(&store), summary(&clean));
    assert_eq!(report.status_by_legacy_queue_status, clean_report.status_by_legacy_queue_status);
    assert_eq!(report.created_from_accepted_row, clean_report.created_from_accepted_row);
    assert!(!report.skipped.iter().any(|s| s.file.contains("CLAUDE-QUEUE")), "{:?}", report.skipped);
}

// ---- D-89: import-new passes intake and reports unreadable rows ---------------------------

#[test]
fn import_new_dedupes_against_the_store_and_reports_unreadable_rows() {
    use kads_cli::import::import_new;
    use kads_core::records::Unit;
    let db = tempfile::tempdir().unwrap();
    let mut store = open_store(&db);
    let mut known = Unit::new("700", UnitKind::Bug, "Crash when a clip is deleted twice", now());
    known.file = Some("src/core/Clip.cpp".into());
    known.data = serde_json::json!({ "line": 40 });
    store.upsert_unit(&known).unwrap();
    let src = tempfile::tempdir().unwrap();
    let rows = [
        r#"{"cluster": "701", "title": "Crash when a clip is deleted twice", "file": "src/core/Clip.cpp", "line": 44, "queue_status": "queued"}"#,
        r#"{"cluster": "702", "title": "Tempo map loses its last point", "file": "src/core/Tempo.cpp", "line": 9, "queue_status": "queued"}"#,
        "{not json",
    ];
    fs::write(src.path().join("BUG-INVENTORY.jsonl"), rows.join("\n")).unwrap();
    let got = import_new(&mut store, src.path(), now(), None).unwrap();
    assert_eq!((got.added, got.duplicates, got.skipped), (1, 1, 1), "{got:?}");
    let dup = store.get_unit("701").unwrap().expect("kept, not lost");
    assert_eq!(dup.status, UnitStatus::Dropped);
    assert_eq!(dup.merged_into.as_deref(), Some("700"));
    let fresh = store.get_unit("702").unwrap().unwrap();
    assert_ne!(fresh.status, UnitStatus::Dropped);
    assert_eq!(fresh.data["intake"]["decision"], serde_json::json!("queued"));
    let events = store.events(&EventFilter { limit: Some(50), ..Default::default() }).unwrap();
    assert!(events.iter().any(|e| e.kind == EventKind::Import && e.summary.contains("1 legacy row(s) not taken in")), "{events:?}");
    // The same source again is a no-op.
    let again = import_new(&mut store, src.path(), now(), None).unwrap();
    assert!(!again.changed);
}
