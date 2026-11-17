//! The `json-file` quota probe (D-56): one usage sample for an account and window, from JSON
//! pointers in a status file. A missing file, pointer or bad value is an error and no sample.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::WindowKind;
use kads_quota::pace::{load_paces, step_paces};
use kads_quota::{apply_sample, build_probes, JsonFileProbe, QuotaProbe};
use kads_store::Store;
use tempfile::TempDir;

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "openai"
check_config_dir = false
"#;

const PROVIDERS: &str = r#"
[[provider]]
name = "openai"
adapter = "fake"
"#;

/// A `json-file` probe at `path`, reading the weekly remaining percent and the epoch reset.
fn probe_at(path: &Path) -> JsonFileProbe {
    JsonFileProbe {
        name: "codex-weekly".to_string(),
        path: path.to_path_buf(),
        account: "codex".to_string(),
        window: WindowKind::SevenDay,
        used_pointer: None,
        remaining_pointer: Some("/last_usage/weekly_remaining_percent".to_string()),
        resets_at_pointer: Some("/last_usage/weekly_resets_at".to_string()),
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap()
}

/// A temp dir holding one status file with `text`.
fn status_file(text: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state.json");
    fs::write(&path, text).unwrap();
    (dir, path)
}

#[test]
fn remaining_70_is_used_30_with_the_iso_reset_stored() {
    let (_dir, path) = status_file(
        r#"{"last_usage": {"weekly_remaining_percent": 70, "weekly_resets_at": "2026-11-20T10:00:00Z"}}"#,
    );
    let samples = probe_at(&path).probe(now()).unwrap();
    assert_eq!(samples.len(), 1);
    let s = &samples[0];
    assert_eq!((s.account.as_str(), s.window, s.source.as_str()), ("codex", WindowKind::SevenDay, "json-file"));
    assert_eq!(s.used_pct, 30.0);
    assert_eq!(s.resets_at, Some(Utc.with_ymd_and_hms(2026, 11, 20, 10, 0, 0).unwrap()));
}

#[test]
fn an_epoch_reset_is_read_as_seconds() {
    let epoch = Utc.with_ymd_and_hms(2026, 11, 20, 10, 0, 0).unwrap().timestamp();
    let (_dir, path) = status_file(&format!(
        r#"{{"last_usage": {{"weekly_remaining_percent": 70, "weekly_resets_at": {epoch}}}}}"#
    ));
    let s = &probe_at(&path).probe(now()).unwrap()[0];
    assert_eq!(s.used_pct, 30.0);
    assert_eq!(s.resets_at, Some(Utc.with_ymd_and_hms(2026, 11, 20, 10, 0, 0).unwrap()));
}

#[test]
fn a_fractional_epoch_reset_keeps_its_fraction() {
    let (_dir, path) = status_file(r#"{"last_usage": {"weekly_remaining_percent": 50, "weekly_resets_at": 1795000000.5}}"#);
    let s = &probe_at(&path).probe(now()).unwrap()[0];
    assert_eq!(s.resets_at.map(|t| t.timestamp_millis()), Some(1_795_000_000_500));
}

#[test]
fn used_pointer_is_read_as_is() {
    let (_dir, path) = status_file(r#"{"usage": {"seven": 42.5}}"#);
    let probe = JsonFileProbe {
        used_pointer: Some("/usage/seven".to_string()),
        remaining_pointer: None,
        resets_at_pointer: None,
        ..probe_at(&path)
    };
    let s = &probe.probe(now()).unwrap()[0];
    assert_eq!((s.used_pct, s.resets_at), (42.5, None));
}

#[test]
fn a_missing_file_is_an_error_not_a_sample() {
    let dir = TempDir::new().unwrap();
    let err = probe_at(&dir.path().join("absent.json")).probe(now()).unwrap_err();
    assert!(err.starts_with("cannot read "), "{err}");
}

#[test]
fn a_missing_pointer_is_an_error_not_a_default() {
    // No remaining figure: the old Python default of 100 remaining would have guessed 0 used.
    let (_dir, path) = status_file(r#"{"last_usage": {"weekly_resets_at": 1795000000}}"#);
    let err = probe_at(&path).probe(now()).unwrap_err();
    assert!(err.contains("/last_usage/weekly_remaining_percent is not in the file"), "{err}");

    let (_dir2, path2) = status_file(r#"{"last_usage": {"weekly_remaining_percent": 70}}"#);
    let err = probe_at(&path2).probe(now()).unwrap_err();
    assert!(err.contains("/last_usage/weekly_resets_at is not in the file"), "{err}");
}

#[test]
fn a_bad_percent_is_an_error() {
    for text in [
        r#"{"last_usage": {"weekly_remaining_percent": 150, "weekly_resets_at": 1795000000}}"#,
        r#"{"last_usage": {"weekly_remaining_percent": -1, "weekly_resets_at": 1795000000}}"#,
        r#"{"last_usage": {"weekly_remaining_percent": "70", "weekly_resets_at": 1795000000}}"#,
        r#"{"last_usage": {"weekly_remaining_percent": null, "weekly_resets_at": 1795000000}}"#,
    ] {
        let (_dir, path) = status_file(text);
        let err = probe_at(&path).probe(now()).unwrap_err();
        assert!(err.contains("remaining_pointer /last_usage/weekly_remaining_percent is not a number in 0..=100"), "{err}");
    }
}

#[test]
fn a_bad_reset_is_an_error() {
    for text in [
        r#"{"last_usage": {"weekly_remaining_percent": 70, "weekly_resets_at": true}}"#,
        r#"{"last_usage": {"weekly_remaining_percent": 70, "weekly_resets_at": null}}"#,
        r#"{"last_usage": {"weekly_remaining_percent": 70, "weekly_resets_at": "next tuesday"}}"#,
        // A zone-less timestamp is not guessed to be UTC or local.
        r#"{"last_usage": {"weekly_remaining_percent": 70, "weekly_resets_at": "2026-11-20T10:00:00"}}"#,
    ] {
        let (_dir, path) = status_file(text);
        assert!(probe_at(&path).probe(now()).is_err(), "{text}");
    }
}

#[test]
fn the_file_must_be_json() {
    let (_dir, path) = status_file("not json");
    let err = probe_at(&path).probe(now()).unwrap_err();
    assert!(err.contains("is not JSON"), "{err}");
}

/// A config whose only probe is the codex `json-file` probe at `path`, and one pace table.
fn config_reading(path: &Path) -> ConfigSet {
    let quotas = format!(
        "[[probe]]\nname = \"codex-weekly\"\nkind = \"json-file\"\npath = \"{}\"\naccount = \"codex\"\nwindow = \"seven_day\"\nremaining_pointer = \"/last_usage/weekly_remaining_percent\"\nresets_at_pointer = \"/last_usage/weekly_resets_at\"\n",
        path.display()
    );
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), quotas);
    sources.insert("policy.toml".to_string(), "[[pace]]\naccount = \"codex\"\n".to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

#[test]
fn the_configured_probe_feeds_the_codex_pace() {
    // A weekly sample from the file, applied as the quota-probe job does, makes step_paces store a
    // pace for codex. Real time, because the sample is dated by the file's modification time.
    let now = Utc::now();
    let (_dir, path) = status_file(&format!(
        r#"{{"last_usage": {{"weekly_remaining_percent": 70, "weekly_resets_at": {}}}}}"#,
        (now + Duration::days(3)).timestamp()
    ));
    let cfg = config_reading(&path);
    let probes = build_probes(&cfg);
    assert_eq!(probes.len(), 1);
    let mut store = Store::open_in_memory().unwrap();
    for sample in probes[0].probe(now).unwrap() {
        apply_sample(&mut store, &cfg, &sample, now).unwrap();
    }
    let latest = store.latest_samples().unwrap();
    assert_eq!(latest.len(), 1);
    assert_eq!((latest[0].account.as_str(), latest[0].used_pct), ("codex", 30.0));

    // The first step stays at level 0, so it logs no change, but it stores the pace.
    step_paces(&store, &cfg, now).unwrap();
    let paces = load_paces(&store).unwrap();
    assert!(paces.contains_key("codex"), "{paces:?}");
    assert_eq!(paces["codex"].used, 30.0);
}

#[test]
fn a_probe_error_leaves_no_weekly_sample_and_no_pace() {
    let dir = TempDir::new().unwrap();
    let cfg = config_reading(&dir.path().join("absent.json"));
    let store = Store::open_in_memory().unwrap();
    let probes = build_probes(&cfg);
    assert!(probes[0].probe(Utc::now()).is_err());
    assert!(store.latest_samples().unwrap().is_empty());
    assert!(step_paces(&store, &cfg, Utc::now()).unwrap().is_empty());
    assert!(load_paces(&store).unwrap().is_empty());
}
