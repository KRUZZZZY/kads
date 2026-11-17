//! End-to-end tests for `kads decisions` and `kads decisions --report`: the built binary runs against
//! a home with a two-step pipeline, seeded through the store (units, runs and decision rows). No
//! model is called. The clock is fixed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::model::{StepState, UnitKind};
use kads_core::records::{DecisionRecord, Unit};
use kads_job::dossier::RunWriter;
use kads_store::Store;
use serde_json::{json, Value};

const NOW: &str = "2026-11-16T12:00:00Z";

const ROLES: &str = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nengine = \"internal:scan\"\n\
outcomes = [\"done\"]\nprompt = \"prompts/scan.md\"\n\n\
[[role]]\nname = \"triage\"\nkind = \"decide\"\nengine = \"internal:triage\"\n\
outcomes = [\"done\"]\nprompt = \"prompts/scan.md\"\n\n\
[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"internal:fix\"\n\
outcomes = [\"pass\"]\nprompt = \"prompts/fix.md\"\n";

const PIPELINE: &str = "[pipeline]\nname = \"decide-cli\"\nversion = 1\nentry = [\"scan\"]\n\n\
[[trigger]]\non = \"manual\"\nsubmit = { kind = \"code-review\", target = \"{arg}\" }\n\n\
[[step]]\nname = \"scan\"\nrole = \"scan\"\nnext = { done = \"triage\" }\n\n\
[[step]]\nname = \"triage\"\nrole = \"triage\"\nnext = { done = \"fix\" }\n\n\
[[step]]\nname = \"fix\"\nrole = \"fix\"\nnext = { pass = \"complete\" }\n";

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 11, 0, 0).unwrap()
}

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

fn run_ok(home: &Path, args: &[&str]) -> Output {
    let out = kads(home, args);
    assert_eq!(out.status.code(), Some(0), "kads {args:?} failed:\n{}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
    out
}

fn home(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("decisions_cli").join(name);
    let _ = fs::remove_dir_all(&dir);
    let home = dir.join("home");
    run_ok(&home, &["init"]);
    fs::write(home.join("roles.toml"), ROLES).unwrap();
    fs::write(home.join("pipeline.toml"), PIPELINE).unwrap();
    fs::create_dir_all(home.join("prompts")).unwrap();
    fs::write(home.join("prompts/scan.md"), "Scan {{ unit.id }}.\n").unwrap();
    fs::write(home.join("prompts/fix.md"), "Fix {{ unit.id }}.\n").unwrap();
    run_ok(&home, &["config", "check"]);
    home
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).unwrap()
}

fn child(id: &str, tier: &str, state: StepState, parent: &str) -> Unit {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("child {id}"), t0());
    unit.pipeline = Some("decide-cli".into());
    unit.parent = Some(parent.into());
    unit.step = Some("fix".into());
    unit.state = Some(state);
    unit.tier = Some(tier.into());
    unit.pct = Some(0.3);
    unit
}

/// A fix run for `unit`, finished `done`.
fn fix_run(store: &Store, runs: &Path, unit: &Unit, minutes: i64) {
    let mut run = RunWriter::start(
        store,
        runs,
        unit,
        "decide-cli",
        "fix",
        "fix",
        "sonnet",
        Some("lane-1"),
        1,
        None,
        None,
        t0() + Duration::minutes(minutes),
    )
    .unwrap();
    run.finish(store, "done", Some("pass"), t0() + Duration::minutes(minutes + 1)).unwrap();
}

/// A fix run for `unit` that ended with `outcome` (a run that was not an attempt, such as a limit).
fn fix_run_ended(store: &Store, runs: &Path, unit: &Unit, minutes: i64, state: &str, outcome: &str) {
    let mut run = RunWriter::start(
        store,
        runs,
        unit,
        "decide-cli",
        "fix",
        "fix",
        "sonnet",
        Some("lane-1"),
        1,
        None,
        None,
        t0() + Duration::minutes(minutes),
    )
    .unwrap();
    run.finish(store, state, Some(outcome), t0() + Duration::minutes(minutes + 1)).unwrap();
}

fn decision(parent: &str, role: &str, valid: bool, fallback: bool, applied: Value, at: DateTime<Utc>) -> DecisionRecord {
    DecisionRecord {
        id: 0,
        unit: parent.into(),
        run: None,
        role: role.into(),
        model: "luna".into(),
        prompt_sha: None,
        input_ids: vec!["P.1".into(), "P.2".into(), "P.3".into()],
        raw_output: "{}".into(),
        applied,
        valid,
        fallback,
        rationale: "one-line null check".into(),
        latency_ms: Some(900),
        cost_usd: Some(0.01),
        at,
    }
}

/// Parent P with children P.1 (bug-easy, complete after one fix run), P.2 (bug-easy, still waiting)
/// and P.3 (bug-hard, complete after two fix runs). Two decisions: an applied one and a fallback.
fn seed(home: &Path) {
    let store = store(home);
    let runs = home.join("state").join("runs");
    let mut parent = Unit::new("P", UnitKind::Bug, "parent", t0());
    parent.pipeline = Some("decide-cli".into());
    parent.step = Some("scan".into());
    parent.state = Some(StepState::Waiting);
    store.upsert_unit(&parent).unwrap();

    let one = child("P.1", "bug-easy", StepState::Done, "P");
    let two = child("P.2", "bug-easy", StepState::Waiting, "P");
    let three = child("P.3", "bug-hard", StepState::Done, "P");
    for unit in [&one, &two, &three] {
        store.upsert_unit(unit).unwrap();
    }
    fix_run(&store, &runs, &one, 5);
    fix_run(&store, &runs, &three, 10);
    fix_run(&store, &runs, &three, 20);

    store
        .add_decision(&decision(
            "P",
            "triage",
            true,
            false,
            json!({"items": [
                {"id": "P.1", "tier": "bug-easy", "pct": 0.3},
                {"id": "P.2", "tier": "bug-easy", "pct": 0.2},
                {"id": "P.3", "tier": "bug-hard", "pct": 0.9}
            ], "merged": []}),
            t0() + Duration::minutes(1),
        ))
        .unwrap();
    store
        .add_decision(&decision(
            "P",
            "triage",
            false,
            true,
            json!({"fallback": "route:bug-easy", "items": [], "note": ""}),
            t0() + Duration::minutes(2),
        ))
        .unwrap();
}

#[test]
fn decisions_lists_each_decision_with_its_result() {
    let home = home("list");
    seed(&home);
    let out = stdout(&run_ok(&home, &["decisions"]));
    assert!(out.contains("RESULT") && out.contains("RATIONALE"), "{out}");
    assert!(out.contains("applied"), "{out}");
    assert!(out.contains("fallback route:bug-easy"), "{out}");
    assert!(out.contains("one-line null check"), "{out}");
    assert_eq!(out.lines().count(), 3, "header and two rows: {out}");
}

#[test]
fn decisions_filters_by_unit_role_and_time() {
    let home = home("filters");
    seed(&home);
    assert!(stdout(&run_ok(&home, &["decisions", "--unit", "Q-404"])).contains("no decisions"));
    assert!(stdout(&run_ok(&home, &["decisions", "--role", "fix"])).contains("no decisions"));
    // The decisions were made at 11:01 and 11:02; the clock is 12:00, so 30 minutes back sees none.
    assert!(stdout(&run_ok(&home, &["decisions", "--since", "30m"])).contains("no decisions"));
    let all = stdout(&run_ok(&home, &["decisions", "--unit", "P", "--role", "triage", "--since", "2h"]));
    assert_eq!(all.lines().count(), 3, "{all}");
}

#[test]
fn decisions_json_is_one_array_of_the_decision_records() {
    let home = home("json");
    seed(&home);
    let rows: Value = serde_json::from_str(&stdout(&run_ok(&home, &["decisions", "--json"]))).unwrap();
    let rows = rows.as_array().expect("an array");
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0]["valid"].clone(), rows[0]["fallback"].clone()), (json!(true), json!(false)));
    assert_eq!((rows[1]["valid"].clone(), rows[1]["fallback"].clone()), (json!(false), json!(true)));
    assert_eq!(rows[0]["applied"]["items"].as_array().map(Vec::len), Some(3));
}

#[test]
fn report_groups_decided_children_by_tier_against_their_outcome() {
    let home = home("report");
    seed(&home);
    let rows: Value = serde_json::from_str(&stdout(&run_ok(&home, &["decisions", "--report", "--json"]))).unwrap();
    let rows = rows.as_array().expect("an array");
    assert_eq!(rows.len(), 2, "{rows:?}");

    let easy = &rows[0];
    assert_eq!(easy["tier"], json!("bug-easy"));
    assert_eq!((easy["n"].clone(), easy["completed"].clone()), (json!(2), json!(1)));
    assert_eq!(easy["complete_pct"], json!(50.0));
    assert_eq!(easy["mean_rounds"], json!(1.0), "P.1 took one fix run to complete");

    let hard = &rows[1];
    assert_eq!(hard["tier"], json!("bug-hard"));
    assert_eq!((hard["n"].clone(), hard["completed"].clone()), (json!(1), json!(1)));
    assert_eq!(hard["complete_pct"], json!(100.0));
    assert_eq!(hard["mean_rounds"], json!(2.0), "P.3 took two fix runs to complete");

    let table = stdout(&run_ok(&home, &["decisions", "--report"]));
    assert!(table.contains("bug-easy") && table.contains("50%") && table.contains("1.00"), "{table}");
    assert!(table.contains("bug-hard") && table.contains("100%") && table.contains("2.00"), "{table}");
}

#[test]
fn report_does_not_count_runs_that_were_not_attempts() {
    let home = home("not-attempts");
    seed(&home);
    let store = store(&home);
    let runs = home.join("state").join("runs");
    // P.4 is bug-mid. A usage limit ended its first fix run, which is not an attempt; the second
    // fix run completed it. One round, not two.
    let four = child("P.4", "bug-mid", StepState::Done, "P");
    store.upsert_unit(&four).unwrap();
    fix_run_ended(&store, &runs, &four, 30, "failed", "limit");
    fix_run(&store, &runs, &four, 40);
    store
        .add_decision(&decision(
            "P",
            "triage",
            true,
            false,
            json!({"items": [{"id": "P.4", "tier": "bug-mid", "pct": 0.5}], "merged": []}),
            t0() + Duration::minutes(3),
        ))
        .unwrap();

    let rows: Value = serde_json::from_str(&stdout(&run_ok(&home, &["decisions", "--report", "--json"]))).unwrap();
    let rows = rows.as_array().expect("an array");
    let mid = rows.iter().find(|r| r["tier"] == json!("bug-mid")).expect("a bug-mid row");
    assert_eq!((mid["n"].clone(), mid["completed"].clone()), (json!(1), json!(1)));
    assert_eq!(mid["mean_rounds"], json!(1.0), "the limit run is not an attempt: {mid}");
}

#[test]
fn report_with_no_decided_children_says_so() {
    let home = home("empty-report");
    let out = stdout(&run_ok(&home, &["decisions", "--report"]));
    assert!(out.contains("no decided children"), "{out}");
}
