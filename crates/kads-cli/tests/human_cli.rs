//! End-to-end tests for `kads resolve` and `kads resolve --list` (DESIGN-ROLES §3): a unit that
//! enters a human step is held and shown by `why --unit`; `resolve` refuses an outcome the unit was
//! not parked with (exit 1, nothing written), and a good one routes the unit and records the person
//! as a dossier run. Each test runs the built `kads` binary against a home under the cargo target
//! tmp directory, at a fixed clock. No model is called and no notice is sent.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kads_core::model::StepState;
use kads_store::Store;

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

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("human_cli").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_ok(home: &Path, args: &[&str]) -> Output {
    let out = kads(home, args);
    assert_eq!(code(&out), 0, "kads {args:?} failed:\n{}{}", stdout(&out), stderr(&out));
    out
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).unwrap()
}

/// A home with one human step: a `review` submission waits for `reviewer`, who approves (the unit
/// completes) or rejects (the unit is dropped).
fn human_home(name: &str) -> PathBuf {
    let home = scratch(name).join("home");
    run_ok(&home, &["init"]);
    std::fs::write(
        home.join("roles.toml"),
        "[[role]]\nname = \"reviewer\"\nkind = \"human\"\nengine = \"\"\noutcomes = [\"approve\", \"reject\"]\n",
    )
    .unwrap();
    std::fs::write(
        home.join("pipeline.toml"),
        "[pipeline]\nname = \"human-flow\"\nversion = 1\nentry = [\"ask\"]\n\n\
         [[trigger]]\non = \"manual\"\nsubmit = { kind = \"review\", target = \"{arg}\" }\n\n\
         [[step]]\nname = \"ask\"\nrole = \"reviewer\"\nnext = { approve = \"complete\", reject = \"drop\" }\n",
    )
    .unwrap();
    run_ok(&home, &["config", "check"]);
    home
}

#[test]
fn resolve_lists_refuses_a_bad_outcome_and_routes_a_good_one() {
    let home = human_home("approve");
    let out = run_ok(&home, &["submit", "review", "src/lib.rs"]);
    let id = stdout(&out).trim().to_string();
    assert!(id.starts_with("review-20261116120000-"), "id {id}");

    let listed = run_ok(&home, &["resolve", "--list"]);
    assert!(stdout(&listed).contains(&id), "{}", stdout(&listed));
    assert!(stdout(&listed).contains("approve, reject"), "{}", stdout(&listed));

    let why = run_ok(&home, &["why", "--unit", &id]);
    assert!(
        stdout(&why).contains(&format!("awaiting a person: kads resolve {id} <outcome>")),
        "{}",
        stdout(&why)
    );

    // Not one of the outcomes the unit was parked with: exit 1, the accepted ones listed, nothing written.
    let bad = kads(&home, &["resolve", &id, "maybe"]);
    assert_eq!(code(&bad), 1, "{}{}", stdout(&bad), stderr(&bad));
    assert!(stderr(&bad).contains("approve, reject"), "{}", stderr(&bad));
    let held = store(&home).get_unit(&id).unwrap().unwrap();
    assert_eq!(held.state, Some(StepState::Held));
    assert!(store(&home).runs_for_unit(&id).unwrap().is_empty());

    let good = run_ok(&home, &["resolve", &id, "approve", "--note", "looks fine"]);
    assert!(stdout(&good).contains("complete/done"), "{}", stdout(&good));

    let unit = store(&home).get_unit(&id).unwrap().unwrap();
    assert_eq!(unit.state, Some(StepState::Done));
    let runs = store(&home).runs_for_unit(&id).unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].agent.starts_with("human:"), "{}", runs[0].agent);
    assert_eq!(runs[0].outcome.as_deref(), Some("approve"));
    let output: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(Path::new(runs[0].run_dir.as_deref().unwrap()).join("output.json")).unwrap())
            .unwrap();
    assert_eq!(output["note"], serde_json::json!("looks fine"));

    let after = run_ok(&home, &["resolve", "--list"]);
    assert!(stdout(&after).contains("no unit is awaiting a person"), "{}", stdout(&after));
}

#[test]
fn a_rejection_drops_the_unit_and_resolve_without_arguments_is_a_usage_error() {
    let home = human_home("reject");
    let id = stdout(&run_ok(&home, &["submit", "review", "src/main.rs"])).trim().to_string();

    let usage = kads(&home, &["resolve"]);
    assert_eq!(code(&usage), 1);
    assert!(stderr(&usage).contains("usage: kads resolve"), "{}", stderr(&usage));

    let out = run_ok(&home, &["resolve", &id, "reject"]);
    assert!(stdout(&out).contains("drop/dropped"), "{}", stdout(&out));
    assert_eq!(store(&home).get_unit(&id).unwrap().unwrap().state, Some(StepState::Dropped));

    // A unit that is not awaiting a person is refused.
    let again = kads(&home, &["resolve", &id, "approve"]);
    assert_eq!(code(&again), 1);
    assert!(stderr(&again).contains("not awaiting a person"), "{}", stderr(&again));
}

#[test]
fn resolve_of_an_unknown_unit_exits_1() {
    let home = human_home("unknown");
    let out = kads(&home, &["resolve", "nope-1", "approve"]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("no unit named 'nope-1'"), "{}", stderr(&out));
}
