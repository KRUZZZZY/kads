//! Decision models on an inline pipeline: scan -> triage (decide) -> fix. A scan creates children;
//! each child reaches triage, where the decide role answers about its siblings. Every session is a
//! FakeAdapter step, so no model is called. Schemas, tiers and prompts are real files in a temp
//! config directory, so validation runs as it does in production.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{CancelToken, Caps, FakeAdapter, FakeStep};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_job::agent_run::{run_step, StepJob, StepOutcome};
use kads_job::decide;
use kads_job::pipeline;
use kads_store::{DecisionFilter, EventFilter, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

const PIPELINE: &str = r#"
[pipeline]
name = "decide-flow"
version = 1
entry = ["scan"]

[[step]]
name = "scan"
role = "scan"
next = { done = "triage", empty = "complete" }

[[step]]
name = "triage"
role = "triage"
next = { done = "fix", "*" = "hold:triage-stuck" }

[[step]]
name = "fix"
role = "fixer"
next = { pass = "complete", "*" = "hold:fix-stuck" }
"#;

const TIERS: &str = r#"
[[tier]]
name = "bug-easy"
kind = "bug"

[[tier]]
name = "bug-hard"
kind = "bug"
"#;

const PROVIDERS: &str = r#"
[[provider]]
name = "fake"
adapter = "fake"

[[model]]
id = "m"
provider = "fake"
"#;

const AGENTS: &str = r#"
[[agent]]
name = "agent-a"
runner = { model = "m" }
unsandboxed = true
"#;

const FINDINGS_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["findings"],
  "properties": {
    "findings": {
      "type": "array",
      "items": {"type": "object", "required": ["title"], "properties": {"title": {"type": "string"}}}
    }
  }
}"#;

const TRIAGE_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["items"],
  "properties": {
    "items": {
      "type": "array",
      "items": {
        "type": "object",
        "required": ["id"],
        "properties": {
          "id": {"type": "string"},
          "difficulty": {"type": "number"},
          "tier": {"type": "string"},
          "priority": {"type": "integer"},
          "duplicate_of": {},
          "rationale": {"type": "string"}
        }
      }
    },
    "merge": {"type": "array", "items": {"type": "array", "items": {"type": "string"}}}
  }
}"#;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        let env = Env { dir: tempfile::tempdir().unwrap() };
        env.write("prompts/scan.md", "Scan for {{ unit.id }}.\n");
        env.write("prompts/triage.md", "Triage the findings of {{ unit.id }}.\n");
        env.write("prompts/fixer.md", "Fix {{ unit.title }}.\n");
        env.write("schemas/findings.json", FINDINGS_SCHEMA);
        env.write("schemas/triage.json", TRIAGE_SCHEMA);
        env
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn runs(&self) -> PathBuf {
        self.path().join("runs")
    }

    fn repo_toml(&self) -> String {
        format!(
            r#"
[repo]
name = "test"
path = "{}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[report]
dir = "reports"

[product]
description = "a test product"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = ""
timeout_s = 60
"#,
            self.path().join("repo").display(),
            self.path().join("worktrees").display()
        )
    }

    fn roles_toml(&self, triage_fallback: &str) -> String {
        format!(
            r#"
[[role]]
name = "scan"
kind = "scan"
agents = ["agent-a"]
prompt = "prompts/scan.md"
output = "schemas/findings.json"
output_to = "findings"

[[role]]
name = "triage"
kind = "decide"
agents = ["agent-a"]
prompt = "prompts/triage.md"
output = "schemas/triage.json"
fallback = "{triage_fallback}"

[[role]]
name = "fixer"
kind = "work"
agents = ["agent-a"]
prompt = "prompts/fixer.md"
checks = []
"#
        )
    }

    fn config(&self, triage_fallback: &str) -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), self.repo_toml());
        sources.insert("roles.toml".to_string(), self.roles_toml(triage_fallback));
        sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
        sources.insert("tiers.toml".to_string(), TIERS.to_string());
        sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
        sources.insert("agents.toml".to_string(), AGENTS.to_string());
        from_sources(self.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }
}

fn answer(report: &str) -> FakeStep {
    FakeStep { report: Some(report.to_string()), ..FakeStep::default() }
}

/// A parent `p` at `scan` with three children `p.1`, `p.2`, `p.3`, each waiting at `triage`.
fn scanned(env: &Env, store: &mut Store, cfg: &ConfigSet) {
    let mut unit = Unit::new("p", UnitKind::Bug, "scan p", t0());
    unit.pipeline = Some("decide-flow".to_string());
    store.upsert_unit(&unit).unwrap();
    pipeline::enter(store, cfg, "p", "scan", t0(), "test").unwrap();
    let fake = FakeAdapter::new(vec![answer(r#"{"findings":[{"title":"one"},{"title":"two"},{"title":"three"}]}"#)]);
    let out = run(env, store, cfg, &fake, "p", "scan");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "scan:waiting".into() });
    for id in ["p.1", "p.2", "p.3"] {
        let c = unit_at(store, id);
        assert_eq!((c.step.as_deref(), c.state), (Some("triage"), Some(StepState::Waiting)), "{id}");
    }
}

fn run(env: &Env, store: &mut Store, cfg: &ConfigSet, fake: &FakeAdapter, unit: &str, step: &str) -> StepOutcome {
    run_step(StepJob {
        cfg,
        store,
        runner: fake,
        runs_root: env.runs(),
        unit: unit.to_string(),
        step: step.to_string(),
        lane: Some("lane-1".to_string()),
        agent: "agent-a".to_string(),
        model: "m".to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap()
}

fn unit_at(store: &Store, id: &str) -> Unit {
    store.get_unit(id).unwrap().expect("unit exists")
}

fn events(store: &Store, unit: &str, kind: EventKind) -> Vec<String> {
    store
        .events(&EventFilter { unit: Some(unit.into()), kind: Some(kind), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

#[test]
fn a_valid_decision_sets_tiers_and_merges_in_one_transaction() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let fake = FakeAdapter::new(vec![answer(
        r#"{"items":[
            {"id":"p.1","difficulty":0.35,"tier":"bug-easy","priority":2,"rationale":"one-line null check"},
            {"id":"p.2","difficulty":0.8,"tier":"bug-hard","rationale":"needs a refactor"},
            {"id":"p.3","difficulty":0.4,"tier":"bug-easy","duplicate_of":"p.1","rationale":"same as p.1"}
        ]}"#,
    )]);

    let out = run(&env, &mut store, &cfg, &fake, "p.1", "triage");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "fix:waiting".into() });
    assert_eq!(fake.calls().len(), 1);

    let one = unit_at(&store, "p.1");
    assert_eq!(one.tier.as_deref(), Some("bug-easy"));
    assert_eq!(one.pct, Some(0.35));
    assert_eq!(one.priority, 2);
    assert_eq!(one.data["decision_rationale"], json!("one-line null check"));
    let two = unit_at(&store, "p.2");
    assert_eq!((two.tier.as_deref(), two.pct), (Some("bug-hard"), Some(0.8)));
    assert_eq!(two.priority, 50, "no priority in the answer keeps the default");

    // The later duplicate is merged into the earlier id and dropped (D-30).
    let three = unit_at(&store, "p.3");
    assert_eq!(three.merged_into.as_deref(), Some("p.1"));
    assert_eq!(three.state, Some(StepState::Dropped));
    assert_eq!(three.status, UnitStatus::Dropped);
    assert!(three.status_reason.starts_with("merged into p.1"), "{}", three.status_reason);

    // One decision row and one ledger event for the whole answer.
    let rows = store.decisions(&DecisionFilter { unit: Some("p".into()), ..Default::default() }).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert!(row.valid && !row.fallback, "{row:?}");
    assert_eq!((row.role.as_str(), row.model.as_str()), ("triage", "m"));
    assert_eq!(row.input_ids, vec!["p.1", "p.2", "p.3"]);
    assert_eq!(row.applied["items"].as_array().map(Vec::len), Some(3));
    assert_eq!(row.applied["merged"], json!([{"id": "p.3", "into": "p.1"}]));
    assert!(row.prompt_sha.is_some() && row.run.is_some(), "{row:?}");
    assert_eq!(row.rationale, "one-line null check; needs a refactor; same as p.1");
    assert_eq!(events(&store, "p", EventKind::Ledger), vec!["decision applied: 3 items, 1 merged".to_string()]);

    // The run's dossier lists the decision.
    let run_json: Value = serde_json::from_str(
        &fs::read_to_string(env.runs().join("p.1").join("01-triage").join("record.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(run_json["decisions"], json!([{"id": row.id, "valid": true, "fallback": false}]));
}

#[test]
fn a_merge_pair_drops_the_later_child_into_the_earlier_one() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let fake = FakeAdapter::new(vec![answer(
        r#"{"items":[{"id":"p.1","difficulty":0.2,"tier":"bug-easy"}],"merge":[["p.3","p.2"]]}"#,
    )]);

    let out = run(&env, &mut store, &cfg, &fake, "p.1", "triage");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "fix:waiting".into() });
    let two = unit_at(&store, "p.2");
    assert_eq!((two.merged_into.as_deref(), two.state), (None, Some(StepState::Waiting)), "earlier stays");
    let three = unit_at(&store, "p.3");
    assert_eq!((three.merged_into.as_deref(), three.state), (Some("p.2"), Some(StepState::Dropped)));
}

#[test]
fn an_unknown_id_is_retried_once_then_the_route_fallback_is_applied_and_the_children_proceed() {
    let env = Env::new();
    let cfg = env.config("route:bug-easy");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let bad = r#"{"items":[{"id":"p.9","difficulty":0.1,"tier":"bug-easy"}]}"#;
    let fake = FakeAdapter::new(vec![answer(bad), answer(bad)]);

    let out = run(&env, &mut store, &cfg, &fake, "p.1", "triage");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "fix:waiting".into() });
    assert_eq!(fake.calls().len(), 2, "one retry with the validator's errors, then the fallback");

    // Every child without a tier gets the fallback's tier; the unit is not wedged.
    for id in ["p.1", "p.2", "p.3"] {
        assert_eq!(unit_at(&store, id).tier.as_deref(), Some("bug-easy"), "{id}");
    }
    let one = unit_at(&store, "p.1");
    assert_eq!((one.step.as_deref(), one.state), (Some("fix"), Some(StepState::Waiting)));
    assert_eq!(unit_at(&store, "p.2").step.as_deref(), Some("triage"), "a sibling still goes through triage");

    let rows = store.decisions(&DecisionFilter { unit: Some("p".into()), ..Default::default() }).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(!rows[0].valid && rows[0].fallback, "{:?}", rows[0]);
    assert_eq!(rows[0].raw_output, bad);
    assert!(rows[0].rationale.contains("'p.9'"), "{}", rows[0].rationale);
    assert_eq!(rows[0].applied["fallback"], json!("route:bug-easy"));
    let fallback_events = events(&store, "p", EventKind::Supervisor);
    assert!(
        fallback_events.iter().any(|s| s.starts_with("decision fallback: route:bug-easy: item 'p.9'")),
        "{fallback_events:?}"
    );
}

#[test]
fn schema_invalid_twice_takes_the_fallback_too() {
    let env = Env::new();
    let cfg = env.config("route:bug-hard");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let fake = FakeAdapter::new(vec![answer("I will not answer in JSON."), answer("still no JSON")]);

    let out = run(&env, &mut store, &cfg, &fake, "p.1", "triage");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "fix:waiting".into() });
    assert_eq!(fake.calls().len(), 2);
    assert_eq!(unit_at(&store, "p.1").tier.as_deref(), Some("bug-hard"));

    let rows = store.decisions(&DecisionFilter { unit: Some("p".into()), ..Default::default() }).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].valid && rows[0].fallback);
    assert_eq!(rows[0].raw_output, "still no JSON");
}

#[test]
fn a_hold_fallback_holds_the_unit_that_made_the_decision() {
    let env = Env::new();
    let cfg = env.config("hold:needs-human");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let fake = FakeAdapter::new(vec![answer("no json"), answer("no json")]);

    let out = run(&env, &mut store, &cfg, &fake, "p.1", "triage");
    assert_eq!(out, StepOutcome::Held { reason: "needs-human".into() });
    let held = unit_at(&store, "p.1");
    assert_eq!((held.step.as_deref(), held.state), (Some("triage"), Some(StepState::Held)));
    assert_eq!(held.status, UnitStatus::Held);
    assert_eq!(unit_at(&store, "p.2").tier, None, "nothing was decided");

    let rows = store.decisions(&DecisionFilter { unit: Some("p".into()), ..Default::default() }).unwrap();
    assert!(!rows[0].valid && rows[0].fallback);
    assert_eq!(rows[0].applied["fallback"], json!("hold:needs-human"));
}

#[test]
fn a_sibling_of_a_decided_child_goes_on_without_a_session() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let first = FakeAdapter::new(vec![answer(r#"{"items":[{"id":"p.1","tier":"bug-easy"},{"id":"p.2","tier":"bug-hard"}]}"#)]);
    assert!(matches!(run(&env, &mut store, &cfg, &first, "p.1", "triage"), StepOutcome::Routed { .. }));

    let second = FakeAdapter::new(vec![answer("never used")]);
    let out = run(&env, &mut store, &cfg, &second, "p.2", "triage");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "fix:waiting".into() });
    assert!(second.calls().is_empty(), "the batch already decided p.2");
}

#[test]
fn a_decision_that_merges_the_deciding_unit_into_a_sibling_drops_it_and_routes_nothing() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let fake = FakeAdapter::new(vec![answer(r#"{"items":[{"id":"p.1","tier":"bug-easy"}],"merge":[["p.1","p.2"]]}"#)]);

    let out = run(&env, &mut store, &cfg, &fake, "p.2", "triage");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "triage:dropped".into() });
    let dropped = unit_at(&store, "p.2");
    assert_eq!((dropped.merged_into.as_deref(), dropped.state), (Some("p.1"), Some(StepState::Dropped)));
    assert_eq!(unit_at(&store, "p.1").tier.as_deref(), Some("bug-easy"));
}

#[test]
fn semantic_violations_are_all_reported_and_write_nothing() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let parent = unit_at(&store, "p");
    let decision = json!({
        "items": [
            {"id": "p.1", "tier": "no-such-tier"},
            {"id": "p.2", "difficulty": 1.5},
            {"id": "p.2", "tier": "bug-easy"},
            {"id": "p.7", "tier": "bug-easy"},
            {"id": "p.3", "duplicate_of": "p.3"}
        ],
        "merge": [["p.1", "p.1"], ["p.1"]]
    });
    let errs = decide::check_decision(&store, &cfg, &parent, cfg.role("triage").unwrap(), &decision).unwrap_err();
    let all = errs.join("\n");
    for needle in [
        "tier \"no-such-tier\" is not defined",
        "difficulty 1.5 is not a number in [0,1]",
        "'p.2': decided twice",
        "'p.7': 'p.7' is not a child unit",
        "duplicate_of names the item itself",
        "'p.1' cannot merge with itself",
        "merge 1: needs exactly two ids",
    ] {
        assert!(all.contains(needle), "missing {needle:?} in:\n{all}");
    }

    // Applying the same answer fails the same way and touches nothing.
    let applied = decide::apply_decision(&mut store, &cfg, &parent, cfg.role("triage").unwrap(), &decision, None, "m", None, None, None, t0());
    assert!(applied.is_err());
    assert_eq!(unit_at(&store, "p.1").tier, None);
    assert!(store.decisions(&DecisionFilter::default()).unwrap().is_empty());
}

#[test]
fn a_fallback_outcome_is_the_declared_outcome_or_a_hold() {
    let env = Env::new();
    let cfg = env.config("keep");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    let parent = unit_at(&store, "p");
    let role = cfg.role("triage").unwrap();
    let errs = vec!["item 'x': not a child".to_string()];
    let outcome = decide::apply_fallback(&mut store, &cfg, &parent, role, "junk", &errs, None, "m", None, t0()).unwrap();
    assert_eq!(outcome, "done", "keep routes by the declared outcome");
    assert_eq!(unit_at(&store, "p.1").tier, None, "keep changes nothing");
    let rows = store.decisions(&DecisionFilter::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].rationale, "item 'x': not a child");

}

#[test]
fn a_child_already_past_the_decision_is_neither_retiered_nor_merged() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    scanned(&env, &mut store, &cfg);
    // p.3 has moved on to its fix step while the decision is still to be made.
    pipeline::operator_move(&mut store, &cfg, "p.3", "fix", StepState::Waiting, "test: moved on", t0()).unwrap();
    let parent = unit_at(&store, "p");
    let decision = json!({"items": [{"id": "p.1", "tier": "bug-easy"}, {"id": "p.3", "tier": "bug-hard"}], "merge": [["p.1", "p.3"]]});
    let role = cfg.role("triage").unwrap();

    let errs = decide::check_decision(&store, &cfg, &parent, role, &decision).unwrap_err();
    let all = errs.join("\n");
    assert!(all.contains("'p.3' is at fix/waiting and no longer awaits this decision"), "{all}");
    assert!(all.contains("merge 0: 'p.3' is at fix/waiting"), "{all}");

    assert!(decide::apply_decision(&mut store, &cfg, &parent, role, &decision, None, "m", None, None, None, t0()).is_err());
    assert_eq!(unit_at(&store, "p.1").tier, None, "nothing was written");
    assert_eq!(unit_at(&store, "p.3").merged_into, None);
    assert_eq!(unit_at(&store, "p.3").state, Some(StepState::Waiting));
}
