//! Train record of promoted trains (PY test_train_backup.py, the cases this tree can express).

use std::fs;
use std::path::Path;

use chrono::{TimeZone, Utc};
use kads_core::config::repo::{VersionSeed, VersionsCfg};
use kads_store::Store;
use kads_train::versions::promote;
use kads_train::{train_record, verify_train_record};
use serde_json::{json, Value};
use tempfile::TempDir;

const RAW: &str = "99% tests passed, 1 tests failed out of 10\n";

fn cfg() -> VersionsCfg {
    VersionsCfg {
        milestone: [0, 4],
        stage: "alpha".into(),
        feature_cluster_prefixes: vec!["Q050-".into()],
        feature_branch_prefixes: vec!["feat/050-".into()],
        seed: Some(VersionSeed { train: "050/m0-train-1".into(), sha: "a".repeat(40), feature_train: 0, revision: 1 }),
    }
}

/// A store with the seed train and one promoted train (2) whose bar log sits in `logs/`.
fn store_with_train(root: &Path) -> (Store, String) {
    let store = Store::open_in_memory().unwrap();
    let logs = root.join("logs/train-2");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("bar.log"), RAW).unwrap();
    let sha = "b".repeat(40);
    let now = Utc.with_ymd_and_hms(2026, 11, 17, 9, 0, 0).unwrap();
    promote(&store, &cfg(), "050/m0-train-2", "050/m0-train-1", &sha, &[], now).unwrap();
    let details = json!({ "notes": [], "flaky": [], "logs": logs.display().to_string() }).to_string();
    store
        .conn()
        .execute(
            "INSERT INTO trains (name, base, branch, started, finished, verdict, reason, sha, json) \
             VALUES ('050/m0-train-2', '050/m0-train-1', '050/m0-train-2', '2026-11-17T08:00:00Z', \
             '2026-11-17T08:30:00Z', 'promoted', '', ?1, ?2)",
            (sha.as_str(), details.as_str()),
        )
        .unwrap();
    (store, sha)
}

#[test]
fn test_snapshot_pins_source_and_failure_evidence() {
    // PY also pins CI status and an unmerged repair patch. KADS keeps neither in this tree, so
    // those two parts are not checked here (TEST-PORT keeps the row GAP).
    let root = TempDir::new().unwrap();
    let (store, sha) = store_with_train(root.path());
    let out = root.path().join("out");
    let report = train_record(&store, Some(&cfg()), &out, Utc.with_ymd_and_hms(2026, 11, 17, 10, 0, 0).unwrap()).unwrap();
    assert_eq!(report.trains, 2);
    assert_eq!(report.evidence, 1);
    let row = report.dir.join("trains/m0-train-2");
    let source: Value = serde_json::from_str(&fs::read_to_string(row.join("source.json")).unwrap()).unwrap();
    assert_eq!(source["sha"], sha);
    let version: Value = serde_json::from_str(&fs::read_to_string(row.join("version.json")).unwrap()).unwrap();
    assert_eq!(version["display_version"], "0.4.0.2-alpha");
    assert!(!row.join("evidence/bar.log").exists(), "the raw log is gone; only the .gz remains");
    assert!(row.join("evidence/bar.log.gz").is_file());
    // Missing evidence stays missing: the seed train has no trains row, so no entry.
    let seed_index: Value = serde_json::from_str(&fs::read_to_string(report.dir.join("trains/m0-train-1/evidence-index.json")).unwrap()).unwrap();
    assert_eq!(seed_index, json!([]));
    assert_eq!(verify_train_record(&report.dir).unwrap(), 1);
}

#[test]
fn test_compression_is_reproducible_and_original_bytes_can_be_verified() {
    let root = TempDir::new().unwrap();
    let (store, _) = store_with_train(root.path());
    let at = |h| Utc.with_ymd_and_hms(2026, 11, 17, h, 0, 0).unwrap();
    let first = train_record(&store, Some(&cfg()), &root.path().join("a"), at(10)).unwrap();
    let second = train_record(&store, Some(&cfg()), &root.path().join("b"), at(11)).unwrap();
    let gz = |r: &Path| fs::read(r.join("trains/m0-train-2/evidence/bar.log.gz")).unwrap();
    assert_eq!(gz(&first.dir), gz(&second.dir), "mtime 0: the same bytes every time");
    let index: Value = serde_json::from_str(&fs::read_to_string(first.dir.join("trains/m0-train-2/evidence-index.json")).unwrap()).unwrap();
    let entry = &index[0];
    assert_eq!(entry["file"], "evidence/bar.log.gz");
    assert_eq!(entry["bytes"], RAW.len());
    let original = {
        use std::io::Read;
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&gz(&first.dir)[..]).read_to_end(&mut out).unwrap();
        out
    };
    assert_eq!(original, RAW.as_bytes());
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(&original).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(entry["sha256_uncompressed"], digest.as_str());
    // A tampered evidence file fails verification.
    fs::write(first.dir.join("trains/m0-train-2/evidence/bar.log.gz"), b"not gzip").unwrap();
    assert!(verify_train_record(&first.dir).is_err());
}

#[test]
fn test_missing_validation_history_fails_closed() {
    let root = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let out = root.path().join("out");
    let now = Utc.with_ymd_and_hms(2026, 11, 17, 10, 0, 0).unwrap();
    let no_config = train_record(&store, None, &out, now).unwrap_err().to_string();
    assert!(no_config.contains("refusing an empty backup"), "{no_config}");
    let mut seedless = cfg();
    seedless.seed = None;
    let no_history = train_record(&store, Some(&seedless), &out, now).unwrap_err().to_string();
    assert!(no_history.contains("promotion history"), "{no_history}");
    assert!(!out.exists() || fs::read_dir(&out).unwrap().next().is_none(), "nothing written");
}
