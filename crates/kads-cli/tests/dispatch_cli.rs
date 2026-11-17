//! End-to-end tests of `kads why`, `kads slots` and `kads plan` against a temporary home with the
//! example config. Units are seeded straight into the store. The clock is fixed with --now.
//! Live host resources and quota make outcomes environment-dependent, so these tests assert on
//! the presence of lane names and sections, not on which gate blocks.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{TimeZone, Utc};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_store::{EventFilter, Store};
use serde_json::Value;

const NOW: &str = "2026-11-16T12:00:00Z";

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .arg("--now")
        .arg(NOW)
        .args(args)
        .output()
        .expect("run kads")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

fn db_path(home: &Path) -> PathBuf {
    home.join("state").join("kads.db")
}

/// A fresh home with the example config, plus seeded units:
/// - `Q-FEAT`: queued feature, tier sonnet-high.
/// - `U-QA`: in review, held by duet-sonnet-haiku, tier sonnet-high.
/// - `P-PIN`: queued feature, tier sonnet-high, pinned to an account (advisory only).
/// - `T-NONE`: queued feature on a tier no lane serves.
fn seeded() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .arg("init")
        .output()
        .expect("run kads init");
    assert_eq!(code(&out), 0, "init failed: {}{}", stdout(&out), stderr(&out));

    let now = Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap();
    let store = Store::open(&db_path(&home)).expect("open store");
    let mut q = Unit::new("Q-FEAT", UnitKind::Feature, "queued feature", now);
    q.tier = Some("sonnet-high".to_string());
    let mut held = Unit::new("U-QA", UnitKind::Feature, "in review", now);
    held.status = UnitStatus::InQa;
    held.lane = Some("duet-sonnet-haiku".to_string());
    held.tier = Some("sonnet-high".to_string());
    let mut pinned = Unit::new("P-PIN", UnitKind::Feature, "pinned feature", now);
    pinned.tier = Some("sonnet-high".to_string());
    pinned.account_pin = Some("work".to_string());
    let mut orphan = Unit::new("T-NONE", UnitKind::Feature, "unserved tier", now);
    orphan.tier = Some("no-such-tier".to_string());
    for u in [&q, &held, &pinned, &orphan] {
        store.upsert_unit(u).expect("seed unit");
    }
    (tmp, home)
}

#[test]
fn why_names_the_lane_and_its_verdict() {
    let (_tmp, home) = seeded();
    let out = kads(&home, &["why", "duet-sonnet-deepseek"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.starts_with("kads why — "), "{text}");
    assert!(text.contains("duet-sonnet-deepseek"), "{text}");
    assert!(text.contains("why:"), "{text}");
}

#[test]
fn why_unknown_lane_fails() {
    let (_tmp, home) = seeded();
    let out = kads(&home, &["why", "no-such-lane"]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("no lane named 'no-such-lane'"), "{}", stderr(&out));
}

#[test]
fn why_unit_lists_the_lanes_that_could_take_it() {
    let (_tmp, home) = seeded();
    let out = kads(&home, &["why", "--unit", "Q-FEAT"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.lines().any(|l| l.starts_with("unit") && l.trim_end().ends_with("Q-FEAT")), "{text}");
    assert!(text.contains("lanes that could take it:"), "{text}");
    assert!(text.contains("duet-sonnet-deepseek"), "{text}");
    assert!(text.contains("dispatchable: a fix lane may start a session on it"), "{text}");
}

#[test]
fn why_unit_flags_advisory_pin_and_unserved_tier() {
    let (_tmp, home) = seeded();

    let pinned = stdout(&kads(&home, &["why", "--unit", "P-PIN"]));
    assert!(pinned.contains("work (advisory only, not used for routing)"), "{pinned}");

    let orphan = stdout(&kads(&home, &["why", "--unit", "T-NONE"]));
    assert!(orphan.contains("no enabled lane serves tier no-such-tier"), "{orphan}");

    let missing = kads(&home, &["why", "--unit", "NOPE"]);
    assert_eq!(code(&missing), 1);
}

#[test]
fn why_train_explains_the_train_and_exits_zero() {
    // Was a placeholder ("not built yet"); now the kads-train explanation of the merge train.
    let (_tmp, home) = seeded();
    let out = kads(&home, &["why", "--train"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("last train: none recorded"), "{}", stdout(&out));
    assert!(!stdout(&out).contains("not built yet"));
}

#[test]
fn why_json_has_plan_and_world_summary() {
    let (_tmp, home) = seeded();
    let out = kads(&home, &["why", "--json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let v: Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    assert!(v["plan"]["results"].is_array(), "{v}");
    assert!(v["plan"]["starts"].is_array(), "{v}");
    assert_eq!(v["world_summary"]["units"], serde_json::json!(4));
}

#[test]
fn slots_mentions_the_medium_group() {
    let (_tmp, home) = seeded();
    let out = kads(&home, &["slots"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("group 'medium'"), "{text}");
    assert!(text.contains("duet-sonnet-haiku"), "{text}");
    assert!(text.contains("lanes:"), "{text}");

    let json = kads(&home, &["slots", "--json"]);
    let v: Value = serde_json::from_str(&stdout(&json)).expect("valid JSON");
    assert!(v["groups"].as_array().unwrap().iter().any(|g| g["group"] == "medium"), "{v}");
}

#[test]
fn plan_json_parses() {
    let (_tmp, home) = seeded();
    let out = kads(&home, &["plan", "--json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let v: Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    assert!(v["results"].is_array(), "{v}");
    assert!(v["starts"].is_array(), "{v}");
    assert!(v["at"].is_string(), "{v}");
}

#[test]
fn plan_without_record_writes_nothing() {
    let (_tmp, home) = seeded();
    let store = Store::open(&db_path(&home)).unwrap();
    let events_before = store.events(&EventFilter::default()).unwrap().len();
    assert!(store.last_tick().unwrap().is_none());

    let out = kads(&home, &["plan"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("shadow mode: nothing written"), "{}", stdout(&out));
    assert!(stdout(&out).contains(" start"), "{}", stdout(&out));

    let store = Store::open(&db_path(&home)).unwrap();
    assert_eq!(store.events(&EventFilter::default()).unwrap().len(), events_before);
    assert!(store.last_tick().unwrap().is_none(), "a shadow plan must not record a tick");
}

#[test]
fn plan_record_appends_one_dispatch_event() {
    let (_tmp, home) = seeded();
    let store = Store::open(&db_path(&home)).unwrap();
    let before = store.events(&EventFilter::default()).unwrap().len();

    let out = kads(&home, &["plan", "--record"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("recorded tick 1; 1 dispatch event appended"), "{}", stdout(&out));

    let store = Store::open(&db_path(&home)).unwrap();
    let events = store.events(&EventFilter::default()).unwrap();
    assert_eq!(events.len(), before + 1);
    let last = events.last().unwrap();
    assert_eq!(last.kind.as_str(), "dispatch");
    assert_eq!(last.actor, "plan");
    assert!(last.summary.starts_with("shadow plan: "), "{}", last.summary);
    assert!(last.data["results"].is_array(), "{}", last.data);
    assert!(store.last_tick().unwrap().is_some(), "--record stores the tick");
}

#[test]
fn bad_now_is_rejected() {
    let (_tmp, home) = seeded();
    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .args(["--now", "tomorrow", "slots"])
        .output()
        .unwrap();
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("not an RFC 3339 time"), "{}", stderr(&out));
}
