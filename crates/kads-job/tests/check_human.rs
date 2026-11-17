//! Check roles and human roles through the step router (DESIGN-ROLES §3, §5.6). Check runs go
//! through the generic runner with no session: a command check reads the stage contract on stdin,
//! `internal:submit_check` reads a worktree, `internal:score` writes a decision. A human step holds
//! the unit and notifies once. No model is called; the store is in memory and every script and
//! repository is a temporary one under the cargo target tmp directory.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind};
use kads_core::records::Unit;
use kads_job::agent_run::StepOutcome;
use kads_job::check_run;
use kads_job::human;
use kads_job::pipeline;
use kads_store::{DecisionFilter, EventFilter, Store};
use serde_json::{json, Value};

const REPO: &str = r#"
[repo]
name = "test"
path = "/nonexistent/repo"
base_branch = "main"
fix_base = "main"
worktree_root = "/nonexistent/worktrees"

[report]
dir = "reports"

[product]
description = "a test product"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = "true"
timeout_s = 60
"#;

const TIERS: &str = r#"
[[tier]]
name = "easy"
below = 0.4

[[tier]]
name = "medium"
below = 0.7
"#;

/// The pipeline every test uses. `gate` (a command check) routes to `submit` on pass and to `fix` on
/// fail; `submit` (the submit checks) to `ask` (a person) or `fix`; `ask` to `score` on approve and
/// `fix` on reject; `score` (the scorer) to `complete`.
const PIPELINE: &str = r#"
[pipeline]
name = "checks"
version = 1
entry = ["gate"]

[[step]]
name = "gate"
role = "gate"
next = { pass = "submit", fail = "fix" }

[[step]]
name = "submit"
role = "tidy"
next = { pass = "ask", fail = "fix" }

[[step]]
name = "ask"
role = "reviewer"
next = { approve = "score", reject = "fix" }

[[step]]
name = "score"
role = "score"
next = { pass = "complete", fail = "fix" }

[[step]]
name = "fix"
role = "fixer"
next = { pass = "complete" }
"#;

fn roles(gate_command: &[String]) -> String {
    let argv = gate_command.iter().map(|a| format!("\"{a}\"")).collect::<Vec<_>>().join(", ");
    format!(
        r#"
[[role]]
name = "gate"
kind = "check"
engine = "command"
command = [{argv}]

[[role]]
name = "tidy"
kind = "check"
engine = "internal:submit_check"

[[role]]
name = "reviewer"
kind = "human"
engine = ""
outcomes = ["approve", "reject"]

[[role]]
name = "score"
kind = "check"
engine = "internal:score"
fallback = "route:medium"

[[role]]
name = "fixer"
kind = "work"
engine = "internal:fix"
outcomes = ["pass"]
"#
    )
}

fn config(gate_command: &[String]) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), REPO.to_string());
    sources.insert("roles.toml".to_string(), roles(gate_command));
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    sources.insert("tiers.toml".to_string(), TIERS.to_string());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("check_human").join("config");
    from_sources(&dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

/// A fresh scratch directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("check_human").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An executable `sh` script under a fresh directory; the path is its argv[0].
fn script(name: &str, body: &str) -> String {
    let dir = scratch(name);
    let path = dir.join("check.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// A pipeline bug unit placed at `step` through the router.
fn unit_at(store: &mut Store, cfg: &ConfigSet, id: &str, step: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("unit {id}"), t0());
    unit.pipeline = Some("checks".to_string());
    store.upsert_unit(&unit).unwrap();
    pipeline::enter(store, cfg, id, step, t0(), "test").unwrap();
}

fn unit(store: &Store, id: &str) -> Unit {
    store.get_unit(id).unwrap().expect("unit exists")
}

fn events(store: &Store, id: &str, kind: EventKind) -> Vec<kads_core::records::EventRecord> {
    store
        .events(&EventFilter { unit: Some(id.to_string()), kind: Some(kind), ..Default::default() })
        .unwrap()
}

fn routed(outcome: &str, to: &str) -> StepOutcome {
    StepOutcome::Routed { outcome: outcome.to_string(), to: to.to_string() }
}

#[test]
fn a_command_check_that_passes_routes_pass_and_its_run_has_no_prompt() {
    let cmd = script("pass", "cat > /dev/null\necho '{\"ok\": true, \"outputs\": {\"outcome\": \"pass\"}}'");
    let cfg = config(&[cmd]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("pass-runs");
    unit_at(&mut store, &cfg, "u-pass", "gate");

    let out = check_run::run_check(&mut store, &cfg, &runs, "u-pass", "gate", t0()).unwrap();
    assert_eq!(out, routed("pass", "submit:waiting"));
    assert_eq!(unit(&store, "u-pass").step.as_deref(), Some("submit"));

    let run = store.runs_for_unit("u-pass").unwrap().pop().expect("a dossier run");
    assert_eq!(run.role, "gate");
    assert_eq!(run.outcome.as_deref(), Some("pass"));
    let dir = PathBuf::from(run.run_dir.expect("run directory"));
    assert!(!dir.join("prompt.md").exists(), "a check has no prompt");
    let result: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("output.json")).unwrap()).unwrap();
    assert_eq!(result["outcome"], json!("pass"));
}

#[test]
fn a_command_check_that_fails_routes_fail_with_its_summary_in_the_notes() {
    // Reporting ok:false is a failure even without an outcome, and so is a non-zero exit.
    let not_ok = script("fail-not-ok", "cat > /dev/null\necho '{\"ok\": false, \"summary\": \"tests red\"}'");
    let cfg = config(&[not_ok]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("fail-runs");
    unit_at(&mut store, &cfg, "u-red", "gate");

    let out = check_run::run_check(&mut store, &cfg, &runs, "u-red", "gate", t0()).unwrap();
    assert_eq!(out, routed("fail", "fix:waiting"));
    assert_eq!(unit(&store, "u-red").data["notes"], json!("tests red"));

    let exits = script("fail-exit", "cat > /dev/null\necho 'boom' >&2\nexit 3");
    let cfg = config(&[exits]);
    unit_at(&mut store, &cfg, "u-exit", "gate");
    let out = check_run::run_check(&mut store, &cfg, &runs, "u-exit", "gate", t0()).unwrap();
    assert_eq!(out, routed("fail", "fix:waiting"));
    let notes = unit(&store, "u-exit").data["notes"].as_str().unwrap().to_string();
    assert!(notes.contains("exit status 3"), "{notes}");
}

#[test]
fn a_check_only_runs_for_a_unit_waiting_at_its_step() {
    let cmd = script("claimed", "cat > /dev/null\necho '{\"ok\": true}'");
    let cfg = config(&[cmd]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("claimed-runs");
    unit_at(&mut store, &cfg, "u-moved", "submit");
    let out = check_run::run_check(&mut store, &cfg, &runs, "u-moved", "gate", t0()).unwrap();
    assert_eq!(out, StepOutcome::NotAvailable);
    assert_eq!(unit(&store, "u-moved").step.as_deref(), Some("submit"));
}

#[test]
fn the_supervisor_cycle_runs_waiting_checks_up_to_its_cap() {
    let cmd = script("cycle", "cat > /dev/null\necho '{\"ok\": true, \"outputs\": {\"outcome\": \"pass\"}}'");
    let cfg = config(&[cmd]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("cycle-runs");
    unit_at(&mut store, &cfg, "c-1", "gate");
    unit_at(&mut store, &cfg, "c-2", "gate");
    unit_at(&mut store, &cfg, "c-3", "gate");

    // Two runs fill the cap; the third unit waits for the next cycle, and the submit checks it would
    // reach next are not reached either.
    assert_eq!(check_run::run_waiting(&mut store, &cfg, &runs, t0(), 2).unwrap(), 2);
    assert_eq!(store.units_at("gate", Some(StepState::Waiting)).unwrap().len(), 1);
    assert_eq!(unit(&store, "c-1").step.as_deref(), Some("submit"));
    assert_eq!(unit(&store, "c-2").step.as_deref(), Some("submit"));
    assert_eq!(check_run::run_waiting(&mut store, &cfg, &runs, t0(), 1).unwrap(), 1);
    assert_eq!(unit(&store, "c-3").step.as_deref(), Some("submit"));
}

#[test]
fn internal_score_assigns_tiers_from_pct_and_writes_a_decision() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("score-runs");

    let mut parent = Unit::new("P", UnitKind::Bug, "parent", t0());
    parent.pipeline = Some("checks".to_string());
    store.upsert_unit(&parent).unwrap();
    let records = [json!({"id": "A", "title": "a"}), json!({"id": "B", "title": "b"}), json!({"id": "C", "title": "c"})];
    let children = pipeline::emit_children(&mut store, &cfg, "P", "findings", &records, t0()).unwrap();
    let [a, b, c] = [children[0].clone(), children[1].clone(), children[2].clone()];
    for (id, pct) in [(&a, Some(0.2)), (&b, None), (&c, Some(0.9))] {
        let mut child = unit(&store, id);
        child.pct = pct;
        store.upsert_unit(&child).unwrap();
    }
    // The unit being scored is at the score step; its siblings are still pending.
    pipeline::enter(&mut store, &cfg, &a, "score", t0(), "test").unwrap();

    let out = check_run::run_check(&mut store, &cfg, &runs, &a, "score", t0()).unwrap();
    assert_eq!(out, routed("pass", "complete:done"));
    assert_eq!(unit(&store, &a).tier.as_deref(), Some("easy"), "pct 0.2 is below the first cut point 0.4");
    assert_eq!(unit(&store, &b).tier.as_deref(), Some("medium"), "no pct: the role's route:medium fallback");
    assert_eq!(unit(&store, &c).tier.as_deref(), Some("medium"), "pct 0.9 is above every cut point: the fallback");

    let decisions = store.decisions(&DecisionFilter { unit: Some("P".to_string()), ..Default::default() }).unwrap();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].model, "internal:score");
    assert_eq!(decisions[0].role, "score");
    assert!(decisions[0].valid && !decisions[0].fallback);
    assert_eq!(decisions[0].input_ids.len(), 3);
}

#[test]
fn internal_submit_check_without_a_report_fails_with_notes() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("submit-runs");
    let repo = scratch("submit-repo");
    let status = Command::new("git").arg("-C").arg(&repo).arg("init").arg("-q").status().expect("run git");
    assert!(status.success());

    let mut u = Unit::new("u-sub", UnitKind::Bug, "submit", t0());
    u.pipeline = Some("checks".to_string());
    u.data = json!({"worktree": repo.display().to_string()});
    store.upsert_unit(&u).unwrap();
    pipeline::enter(&mut store, &cfg, "u-sub", "submit", t0(), "test").unwrap();

    let out = check_run::run_check(&mut store, &cfg, &runs, "u-sub", "submit", t0()).unwrap();
    assert_eq!(out, routed("fail", "fix:waiting"));
    let notes = unit(&store, "u-sub").data["notes"].as_str().unwrap().to_string();
    assert!(notes.contains("- report: missing"), "{notes}");
}

#[test]
fn a_check_with_no_worktree_fails_with_a_reason() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("no-wt-runs");
    unit_at(&mut store, &cfg, "u-nowt", "submit");
    // The default worktree is under the configured root, which does not exist here.
    let out = check_run::run_check(&mut store, &cfg, &runs, "u-nowt", "submit", t0()).unwrap();
    assert_eq!(out, routed("fail", "fix:waiting"));
    assert!(unit(&store, "u-nowt").data["notes"].as_str().unwrap().contains("no worktree"));
}

#[test]
fn a_human_step_holds_the_unit_and_notifies_once() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    unit_at(&mut store, &cfg, "h-1", "ask");

    let u = unit(&store, "h-1");
    assert_eq!((u.step.as_deref(), u.state), (Some("ask"), Some(StepState::Held)));
    assert_eq!(u.status_reason, "awaiting human: reviewer (ask)");
    assert_eq!(u.data["human"]["role"], json!("reviewer"));
    assert_eq!(u.data["human"]["step"], json!("ask"));
    assert_eq!(u.data["human"]["outcomes"], json!(["approve", "reject"]));
    assert!(u.data["human"]["since"].is_string());

    let notes = events(&store, "h-1", EventKind::Notify);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].data["severity"], json!("pipeline"));
    assert!(notes[0].summary.contains("kads resolve h-1 <outcome>"), "{}", notes[0].summary);

    let waiting = human::awaiting(&store).unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].unit, "h-1");
    assert_eq!(waiting[0].outcomes, vec!["approve".to_string(), "reject".to_string()]);
}

#[test]
fn resolve_refuses_an_outcome_the_unit_was_not_parked_with_and_writes_nothing() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("resolve-runs");
    unit_at(&mut store, &cfg, "r-1", "ask");
    let before = store.events(&EventFilter { unit: Some("r-1".into()), ..Default::default() }).unwrap().len();

    let err = human::resolve(&mut store, &cfg, &runs, "r-1", "maybe", "", "tester", t0()).unwrap_err();
    assert!(err.to_string().contains("approve, reject"), "{err}");
    let u = unit(&store, "r-1");
    assert_eq!(u.state, Some(StepState::Held));
    assert_eq!(store.events(&EventFilter { unit: Some("r-1".into()), ..Default::default() }).unwrap().len(), before);
    assert!(store.runs_for_unit("r-1").unwrap().is_empty());
}

#[test]
fn resolve_routes_by_the_outcome_and_records_the_person_as_the_run_agent() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("resolve-ok-runs");
    unit_at(&mut store, &cfg, "r-2", "ask");

    let done = human::resolve(&mut store, &cfg, &runs, "r-2", "reject", "not this one", "tester", t0()).unwrap();
    assert_eq!((done.placed.step.as_str(), done.placed.state), ("fix", StepState::Waiting));
    let u = unit(&store, "r-2");
    assert!(u.data.get("human").is_none(), "the hold record is gone");
    assert_eq!(u.data["human_resolved"]["outcome"], json!("reject"));

    let run = store.get_run(done.run_id).unwrap().expect("the human run");
    assert_eq!(run.agent, "human:tester");
    assert_eq!(run.outcome.as_deref(), Some("reject"));
    let dir = PathBuf::from(run.run_dir.expect("run directory"));
    let output: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("output.json")).unwrap()).unwrap();
    assert_eq!(output, json!({"outcome": "reject", "note": "not this one"}));

    let ops = events(&store, "r-2", EventKind::Operator);
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert!(ops[0].summary.contains("resolved at ask by tester: reject"));
    assert!(human::awaiting(&store).unwrap().is_empty());
}

#[test]
fn a_unit_held_for_a_person_is_not_resolved_twice() {
    let cfg = config(&["unused".to_string()]);
    let mut store = Store::open_in_memory().unwrap();
    let runs = scratch("twice-runs");
    unit_at(&mut store, &cfg, "r-3", "ask");
    human::resolve(&mut store, &cfg, &runs, "r-3", "approve", "", "tester", t0()).unwrap();
    let again = human::resolve(&mut store, &cfg, &runs, "r-3", "approve", "", "tester", t0()).unwrap_err();
    assert!(again.to_string().contains("not awaiting a person"), "{again}");
}
