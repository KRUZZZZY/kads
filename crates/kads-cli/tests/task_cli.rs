//! End-to-end tests for the task dossier commands: `kads task`, `tasks`, `export`, `prompt render`,
//! `prompt diff` and `config history`. Each test runs the built `kads` binary against a home under
//! the cargo target tmp directory, with a fixed clock. Runs are written with `RunWriter`. No model
//! is called.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::model::{EventKind, StepState, UnitKind};
use kads_core::prompt::Rendered;
use kads_core::records::{DecisionRecord, EventRecord, Unit};
use kads_job::dossier::{sha256_hex, RunWriter};
use kads_store::Store;
use serde_json::{json, Value};

const NOW: &str = "2026-11-16T12:00:00Z";

const ROLES: &str = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nengine = \"internal:scan\"\n\
outcomes = [\"done\"]\nprompt = \"prompts/scan.md\"\n\n\
[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"internal:fix\"\n\
outcomes = [\"pass\"]\nprompt = \"prompts/fix.md\"\n";

const PIPELINE: &str = "[pipeline]\nname = \"cli-flow\"\nversion = 1\nentry = [\"scan\"]\n\n\
[[trigger]]\non = \"manual\"\nsubmit = { kind = \"code-review\", target = \"{arg}\" }\n\n\
[[step]]\nname = \"scan\"\nrole = \"scan\"\nnext = { done = \"fix\" }\n\n\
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

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn run_ok(home: &Path, args: &[&str]) -> Output {
    let out = kads(home, args);
    assert_eq!(out.status.code(), Some(0), "kads {args:?} failed:\n{}{}", stdout(&out), stderr(&out));
    out
}

/// A home with the example config, a two-step pipeline and one prompt file per role.
fn home(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("task_cli").join(name);
    let _ = fs::remove_dir_all(&dir);
    let home = dir.join("home");
    run_ok(&home, &["init"]);
    fs::write(home.join("roles.toml"), ROLES).unwrap();
    fs::write(home.join("pipeline.toml"), PIPELINE).unwrap();
    fs::create_dir_all(home.join("prompts")).unwrap();
    fs::write(home.join("prompts/scan.md"), "Scan unit {{ unit.id }} in round {{ round }}.\nBe brief.\n").unwrap();
    fs::write(home.join("prompts/fix.md"), "Fix {{ unit.id }}.\n").unwrap();
    run_ok(&home, &["config", "check"]);
    home
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).unwrap()
}

fn runs_root(home: &Path) -> PathBuf {
    home.join("state").join("runs")
}

fn rendered(text: &str) -> Rendered {
    Rendered {
        text: text.to_string(),
        sha256: sha256_hex(text.as_bytes()),
        sources: vec!["prompts/scan.md".into()],
        variant: None,
    }
}

/// Unit Q050-9: scan (done, pass) then fix (pass) with a partner child run under fix, and one
/// decision and one status event. Unit Q050-10: a single failed scan.
fn seed(home: &Path) {
    let store = store(home);
    let runs = runs_root(home);

    let mut unit = Unit::new("Q050-9", UnitKind::Bug, "Fix the thing", t0());
    unit.pipeline = Some("cli-flow".into());
    unit.step = Some("fix".into());
    unit.state = Some(StepState::Running);
    unit.lane = Some("haiku-bugs".into());
    store.upsert_unit(&unit).unwrap();

    let mut scan = RunWriter::start(
        &store, &runs, &unit, "cli-flow", "scan", "scan", "luna", None, 1, None, Some("cfg-1"), t0(),
    )
    .unwrap();
    scan.write_prompt(&rendered("Scan unit Q050-9 in round 1.\nBe brief.\n")).unwrap();
    scan.write_output(&json!({"findings": 3})).unwrap();
    scan.set("model", json!("luna")).unwrap();
    scan.set("tokens", json!({"input": 1200, "output": 300})).unwrap();
    scan.set("cost_usd", json!(0.42)).unwrap();
    scan.set("summary", json!("3 findings")).unwrap();
    scan.finish(&store, "done", Some("pass"), t0() + Duration::minutes(2)).unwrap();

    let mut fix = RunWriter::start(
        &store, &runs, &unit, "cli-flow", "fix", "fix", "sonnet", Some("haiku-bugs"), 1, None, None,
        t0() + Duration::minutes(3),
    )
    .unwrap();
    fix.write_prompt(&rendered("Fix Q050-9.\n")).unwrap();
    let mut partner = RunWriter::start(
        &store, &runs, &unit, "cli-flow", "partner", "partner", "worker", Some("haiku-bugs"), 1,
        Some(fix.run_id), None, t0() + Duration::minutes(4),
    )
    .unwrap();
    partner.set("model", json!("deepseek")).unwrap();
    partner.set("cost_usd", json!(0.10)).unwrap();
    partner.finish(&store, "done", Some("pass"), t0() + Duration::minutes(5)).unwrap();
    fix.add_child(&store, &partner, "partner", "delegate", "kads").unwrap();
    fix.write_diff("--- a/x\n+++ b/x\n").unwrap();
    fix.finish(&store, "done", Some("pass"), t0() + Duration::minutes(8)).unwrap();

    store
        .add_decision(&DecisionRecord {
            id: 0,
            unit: "Q050-9".into(),
            run: Some(fix.run_id),
            role: "review".into(),
            model: "luna".into(),
            prompt_sha: None,
            input_ids: vec![],
            raw_output: "{\"verdict\":\"accept\"}".into(),
            applied: json!({"verdict": "accept"}),
            valid: true,
            fallback: false,
            rationale: "The fix is minimal and the test passes".into(),
            latency_ms: None,
            cost_usd: None,
            at: t0() + Duration::minutes(8),
        })
        .unwrap();
    store
        .append_event(&EventRecord::new(EventKind::UnitStatus, "operator", "fix started").unit("Q050-9").at(t0()))
        .unwrap();

    let mut other = Unit::new("Q050-10", UnitKind::Bug, "Another thing", t0());
    other.pipeline = Some("cli-flow".into());
    other.step = Some("scan".into());
    store.upsert_unit(&other).unwrap();
    let mut failed = RunWriter::start(
        &store, &runs, &other, "cli-flow", "scan", "scan", "luna", None, 1, None, None, t0(),
    )
    .unwrap();
    failed.finish(&store, "failed", Some("fail"), t0() + Duration::minutes(1)).unwrap();
}

fn json_out(out: &Output) -> Value {
    serde_json::from_str(&stdout(out)).unwrap_or_else(|e| panic!("not JSON ({e}):\n{}", stdout(out)))
}

#[test]
fn task_text_shows_both_steps_and_the_child() {
    let home = home("task-text");
    seed(&home);
    let out = run_ok(&home, &["task", "Q050-9"]);
    let text = stdout(&out);
    assert!(text.starts_with("Q050-9  bug  Fix the thing"), "{text}");
    assert!(text.contains("pipeline  cli-flow  step fix  state running"), "{text}");
    assert!(text.contains("01 scan  run 1"), "{text}");
    assert!(text.contains("02 fix  run 2"), "{text}");
    assert!(text.contains("child partner  mode=delegate source=kads  model=deepseek"), "{text}");
    assert!(text.contains("cost=$0.42"), "{text}");
    assert!(text.contains("tokens=1200/300"), "{text}");
    assert!(text.contains("The fix is minimal"), "{text}");
    assert!(text.contains("fix started"), "{text}");
}

#[test]
fn task_md_is_a_task_card_with_a_numbered_timeline() {
    let home = home("task-md");
    seed(&home);
    let out = run_ok(&home, &["task", "Q050-9", "--md"]);
    let md = stdout(&out);
    assert!(md.starts_with("# Fix the thing (Q050-9)\n"), "{md}");
    assert!(md.contains("- scan `state/runs/Q050-9/01-scan`"), "run dirs are home-relative: {md}");
    assert!(!md.contains(&home.display().to_string()), "no absolute home path in the card: {md}");
    assert!(md.contains("| Unit | `Q050-9` |"), "{md}");
    assert!(md.contains("1. scan — luna — pass — 3 findings — $0.42"), "{md}");
    assert!(md.contains("2. fix — sonnet — pass"), "{md}");
    assert!(md.contains("   - partner (delegate, deepseek) — $0.10"), "{md}");
    assert!(md.contains("## Outcome"), "{md}");
    assert!(md.contains("- Last step: fix done (pass)"), "{md}");
    assert!(md.contains("`"), "run dirs are listed: {md}");
}

#[test]
fn task_json_has_runs_children_decisions_and_events() {
    let home = home("task-json");
    seed(&home);
    let v = json_out(&run_ok(&home, &["task", "Q050-9", "--json"]));
    assert_eq!(v["unit"]["id"], json!("Q050-9"));
    assert_eq!(v["runs"].as_array().unwrap().len(), 2, "top-level runs: {v}");
    assert_eq!(v["children"].as_array().unwrap().len(), 1);
    assert_eq!(v["children"][0]["link"]["name"], json!("partner"));
    assert_eq!(v["decisions"].as_array().unwrap().len(), 1);
    assert!(!v["events"].as_array().unwrap().is_empty());
    assert_eq!(v["runs"][0]["record"]["run_id"], json!(1));
    assert!(v["legacy"].is_null());
}

#[test]
fn task_for_a_unit_without_runs_shows_the_legacy_dossier() {
    let home = home("task-legacy");
    let store = store(&home);
    let mut unit = Unit::new("1247", UnitKind::Bug, "Old unit", t0());
    unit.data = json!({"legacy_state": {"outcome": "accepted"}});
    store.upsert_unit(&unit).unwrap();
    let out = run_ok(&home, &["task", "1247"]);
    let text = stdout(&out);
    assert!(text.contains("no runs recorded; legacy dossier"), "{text}");
    let v = json_out(&run_ok(&home, &["task", "1247", "--json"]));
    assert_eq!(v["legacy"]["legacy"], json!(true));
    assert_eq!(v["runs"].as_array().unwrap().len(), 0);
}

#[test]
fn task_for_an_unknown_unit_fails() {
    let home = home("task-missing");
    let out = kads(&home, &["task", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("no unit 'nope'"));
}

#[test]
fn tasks_filters_by_step_and_outcome() {
    let home = home("tasks");
    seed(&home);
    let by_step = json_out(&run_ok(&home, &["tasks", "--step", "fix", "--json"]));
    let rows = by_step.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{by_step}");
    assert_eq!(rows[0]["unit"], json!("Q050-9"));

    let text = stdout(&run_ok(&home, &["tasks", "--step", "scan"]));
    assert!(text.contains("Q050-9"), "{text}");
    assert!(text.contains("Q050-10"), "{text}");

    let failed = json_out(&run_ok(&home, &["tasks", "--outcome", "fail", "--json"]));
    assert_eq!(failed.as_array().unwrap().len(), 1);
    assert_eq!(failed[0]["unit"], json!("Q050-10"));

    let none = stdout(&run_ok(&home, &["tasks", "--step", "integrate"]));
    assert_eq!(none.trim(), "no tasks match");
}

#[test]
fn export_writes_one_json_object_per_line() {
    let home = home("export");
    seed(&home);
    let out = run_ok(&home, &["export"]);
    let mut counts = std::collections::BTreeMap::new();
    for line in stdout(&out).lines() {
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("bad line ({e}): {line}"));
        *counts.entry(v["type"].as_str().unwrap().to_string()).or_insert(0) += 1;
    }
    assert_eq!(counts.get("unit"), Some(&2));
    assert_eq!(counts.get("run"), Some(&4), "scan, fix, partner, failed scan");
    assert_eq!(counts.get("decision"), Some(&1));

    let bad = kads(&home, &["export", "--format", "csv"]);
    assert_eq!(bad.status.code(), Some(1));
}

#[test]
fn prompt_render_follows_the_prompt_file_and_journals_the_change() {
    let home = home("prompt-render");
    seed(&home);
    let first = stdout(&run_ok(&home, &["prompt", "render", "--unit", "Q050-9", "--step", "scan", "--agent", "lane:haiku-bugs"]));
    assert!(first.contains("Scan unit Q050-9 in round 1."), "{first}");
    assert!(first.contains("-- sha256: "), "{first}");
    assert!(first.contains("-- sources: prompts/scan.md"), "{first}");
    let first_sha = first.lines().find(|l| l.starts_with("-- sha256: ")).unwrap().to_string();

    // The baseline is stored on the first render; nothing is journaled yet.
    assert_eq!(stdout(&run_ok(&home, &["config", "history"])).trim(), "no config changes");

    fs::write(home.join("prompts/scan.md"), "Scan unit {{ unit.id }} in round {{ round }}.\nBe thorough.\n").unwrap();
    let second = stdout(&run_ok(&home, &["prompt", "render", "--unit", "Q050-9", "--step", "scan", "--agent", "lane:haiku-bugs"]));
    assert!(second.contains("Be thorough."), "{second}");
    let second_sha = second.lines().find(|l| l.starts_with("-- sha256: ")).unwrap().to_string();
    assert_ne!(first_sha, second_sha);

    let history = stdout(&run_ok(&home, &["config", "history"]));
    assert!(history.contains("prompts/scan.md  prompt prompts/scan.md changed"), "{history}");
    assert!(history.contains("-Be brief."), "{history}");
    assert!(history.contains("+Be thorough."), "{history}");
}

#[test]
fn prompt_render_names_an_unknown_unit() {
    let home = home("prompt-render-missing");
    let out = kads(&home, &["prompt", "render", "--unit", "nope", "--step", "scan", "--agent", "lane:haiku-bugs"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("no unit 'nope'"));
}

#[test]
fn prompt_diff_shows_the_changed_line() {
    let home = home("prompt-diff");
    let store = store(&home);
    let runs = runs_root(&home);
    let unit = Unit::new("Q050-20", UnitKind::Bug, "Diff me", t0());
    store.upsert_unit(&unit).unwrap();

    let mut a = RunWriter::start(&store, &runs, &unit, "p", "scan", "scan", "luna", None, 1, None, None, t0()).unwrap();
    a.write_prompt(&rendered("Scan carefully.\nBe brief.\n")).unwrap();
    a.finish(&store, "done", Some("pass"), t0()).unwrap();
    let mut b = RunWriter::start(&store, &runs, &unit, "p", "scan", "scan", "luna", None, 2, None, None, t0()).unwrap();
    b.write_prompt(&rendered("Scan carefully.\nBe thorough.\n")).unwrap();
    b.finish(&store, "done", Some("pass"), t0()).unwrap();
    drop(store);

    let out = run_ok(&home, &["prompt", "diff", &a.run_id.to_string(), &b.run_id.to_string()]);
    let text = stdout(&out);
    assert!(text.contains("-Be brief."), "{text}");
    assert!(text.contains("+Be thorough."), "{text}");
    assert!(!text.contains("-Scan carefully."), "{text}");

    let same = stdout(&run_ok(&home, &["prompt", "diff", &a.run_id.to_string(), &a.run_id.to_string()]));
    assert!(same.contains("no difference"), "{same}");
}

#[test]
fn clock_is_fixed_for_since_filters() {
    // `--since 1d` is measured back from the fixed clock, so a run finished on 2026-11-16 11:08
    // is inside a one-day window and outside a window that starts after it.
    let home = home("since");
    seed(&home);
    let inside = stdout(&run_ok(&home, &["tasks", "--since", "1d", "--json"]));
    let rows: Value = serde_json::from_str(&inside).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    let recent = Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap() - Duration::minutes(5);
    let later = stdout(&run_ok(&home, &["tasks", "--since", &recent.to_rfc3339(), "--json"]));
    assert_eq!(serde_json::from_str::<Value>(&later).unwrap().as_array().unwrap().len(), 0);
}
