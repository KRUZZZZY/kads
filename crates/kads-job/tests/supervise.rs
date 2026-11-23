//! Long-lived `supervise` steps on the generic runner (DESIGN-ROLES §3, D-47): sessions are child
//! runs; `continue`, compaction and the daily ceilings decide whether a session is replaced. Every
//! session is a FakeAdapter step; no model is called.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{CancelToken, Caps, FakeAdapter, FakeStep, Usage};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind};
use kads_core::records::Unit;
use kads_job::agent_run::{run_step, StepJob, StepOutcome};
use kads_job::pipeline;
use kads_store::{EventFilter, Store};
use tempfile::TempDir;

const PIPELINE: &str = r#"
[pipeline]
name = "boss-flow"
version = 1
entry = ["boss"]

[[step]]
name = "boss"
role = "boss"
next = { done = "complete", "*" = "hold:boss-unclear" }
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

const BOSS_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["outcome"],
  "properties": {
    "outcome": {"type": "string", "enum": ["done", "continue"]},
    "summary": {"type": "string"}
  }
}"#;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

/// The supervise policy under test, as `[role.supervise]` keys.
#[derive(Clone, Copy)]
struct Policy {
    max_session_tokens: u64,
    max_restarts_per_day: u32,
    cost_ceiling_usd_per_day: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { max_session_tokens: 254_000, max_restarts_per_day: 5, cost_ceiling_usd_per_day: 20.0 }
    }
}

struct Env {
    dir: TempDir,
}

impl Env {
    fn new(policy: Policy) -> (Env, ConfigSet) {
        let env = Env { dir: tempfile::tempdir().unwrap() };
        env.write("prompts/boss.md", "Supervise {{ unit.id }}.\n");
        env.write("schemas/boss.json", BOSS_SCHEMA);
        let roles = format!(
            r#"
[[role]]
name = "boss"
kind = "supervise"
agents = ["agent-a"]
prompt = "prompts/boss.md"
output = "schemas/boss.json"
output_to = "unit"
timeout = "1h"

[role.supervise]
heartbeat = "10m"
max_session_tokens = {}
max_restarts_per_day = {}
cost_ceiling_usd_per_day = {:?}
max_sessions = 1
"#,
            policy.max_session_tokens, policy.max_restarts_per_day, policy.cost_ceiling_usd_per_day
        );
        let repo = format!(
            "[repo]\nname = \"test\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"main\"\n\n[report]\ndir = \"reports\"\n\n[product]\ndescription = \"a test product\"\n",
            env.path().join("repo").display()
        );
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), repo);
        sources.insert("roles.toml".to_string(), roles);
        sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
        sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
        sources.insert("agents.toml".to_string(), AGENTS.to_string());
        let cfg = from_sources(env.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
        (env, cfg)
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
}

/// A scripted session that answers `report`, using `usage` for its tokens and cost.
fn answer(report: Option<&str>, usage: Usage) -> FakeStep {
    FakeStep { report: report.map(str::to_string), usage, ..FakeStep::default() }
}

fn place(store: &mut Store, cfg: &ConfigSet, id: &str, step: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("unit {id}"), t0());
    unit.pipeline = Some("boss-flow".to_string());
    store.upsert_unit(&unit).unwrap();
    pipeline::enter(store, cfg, id, step, t0(), "test").unwrap();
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

/// The step's parent run (the one with no parent) and its child runs, in order.
fn parent_and_children(store: &Store, unit: &str) -> (i64, Vec<kads_core::records::RunRecord>) {
    let runs = store.runs_for_unit(unit).unwrap();
    let parent = runs.iter().find(|r| r.parent_run.is_none() && r.step == "boss").expect("parent run");
    let kids = store
        .run_children(parent.id)
        .unwrap()
        .iter()
        .map(|c| store.get_run(c.child_run).unwrap().expect("child run"))
        .collect();
    (parent.id, kids)
}

fn ceiling_notices(store: &Store) -> usize {
    store
        .events(&EventFilter { kind: Some(EventKind::Notify), ..Default::default() })
        .unwrap()
        .iter()
        .filter(|e| e.data.get("category").and_then(|c| c.as_str()) == Some("ceiling"))
        .count()
}

/// Texts of the pipeline-severity, pipeline-category notices.
fn pipeline_notices(store: &Store) -> Vec<String> {
    store
        .events(&EventFilter { kind: Some(EventKind::Notify), ..Default::default() })
        .unwrap()
        .iter()
        .filter(|e| e.data.get("category").and_then(|c| c.as_str()) == Some("pipeline"))
        .filter(|e| e.data.get("severity").and_then(|c| c.as_str()) == Some("pipeline"))
        .map(|e| e.summary.clone())
        .collect()
}

/// A train hand-off unit, as `kads-train/src/handoff.rs` submits one (`data.job`, `train`, `reason`).
fn place_handoff(store: &mut Store, cfg: &ConfigSet, id: &str, job: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("unit {id}"), t0());
    unit.pipeline = Some("boss-flow".to_string());
    unit.data = serde_json::json!({
        "job": job,
        "train": "050/m0-train-36",
        "reason": "bar failed: ctest ran at the source root",
    });
    store.upsert_unit(&unit).unwrap();
    pipeline::enter(store, cfg, id, "boss", t0(), "test").unwrap();
}

#[test]
fn a_failed_train_answer_without_owner_decision_is_relayed_once() {
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    place_handoff(&mut store, &cfg, "tw", "failure");
    let fake = FakeAdapter::new(vec![answer(
        Some(r#"{"outcome":"done","summary":"The bar ran ctest at the source root. Set the test dir.","exclude":[],"urgent":[],"repair":{"summary":"point the bar at build/tests"}}"#),
        Usage::default(),
    )]);

    let out = run(&env, &mut store, &cfg, &fake, "tw", "boss");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    let notices = pipeline_notices(&store);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let text = &notices[0];
    assert!(text.contains("train 050/m0-train-36 failed (bar failed: ctest ran at the source root)"), "{text}");
    assert!(text.contains("Sol: The bar ran ctest at the source root. Set the test dir."), "{text}");
    assert!(text.contains("Repair queued: point the bar at build/tests"), "{text}");
}

#[test]
fn a_culprit_answer_is_relayed_once_naming_the_culprit() {
    // D-140: the answer to a culprit hand-off is relayed like a failure's, naming the culprit.
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    place_handoff(&mut store, &cfg, "tw", "culprit");
    let mut unit = store.get_unit("tw").unwrap().unwrap();
    unit.data["culprit_unit"] = serde_json::json!("new-p12-221-port");
    unit.data["reason"] = serde_json::json!("pinned by test NoteCanvasComplexityGate");
    store.upsert_unit(&unit).unwrap();
    let fake = FakeAdapter::new(vec![answer(
        Some(r#"{"outcome":"done","summary":"The canvas loop was quadratic. Repaired.","repair":{"summary":"cache the note index"}}"#),
        Usage::default(),
    )]);

    run(&env, &mut store, &cfg, &fake, "tw", "boss");
    let notices = pipeline_notices(&store);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let text = &notices[0];
    assert!(
        text.contains("culprit new-p12-221-port taken off train 050/m0-train-36 (pinned by test NoteCanvasComplexityGate)"),
        "{text}"
    );
    assert!(text.contains("Sol: The canvas loop was quadratic. Repaired."), "{text}");
    assert!(text.contains("Repair queued: cache the note index"), "{text}");
}

#[test]
fn a_failed_train_answer_with_no_summary_says_so() {
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    place_handoff(&mut store, &cfg, "tw", "failure");
    let fake = FakeAdapter::new(vec![answer(Some(r#"{"outcome":"done"}"#), Usage::default())]);

    run(&env, &mut store, &cfg, &fake, "tw", "boss");
    let notices = pipeline_notices(&store);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Sol gave no summary"), "{}", notices[0]);
    assert!(!notices[0].contains("Repair queued"), "{}", notices[0]);
}

#[test]
fn a_postponed_answer_with_an_empty_owner_decision_sends_nothing() {
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    place_handoff(&mut store, &cfg, "tw", "postponed");
    let fake = FakeAdapter::new(vec![answer(Some(r#"{"outcome":"done","summary":"Still waiting.","owner_decision":"  "}"#), Usage::default())]);

    run(&env, &mut store, &cfg, &fake, "tw", "boss");
    assert!(pipeline_notices(&store).is_empty());
}

#[test]
fn an_answer_with_owner_decision_sends_one_notice_not_two() {
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    // Even on a failure hand-off, the owner_decision notice takes precedence over the relay.
    place_handoff(&mut store, &cfg, "tw", "failure");
    let fake = FakeAdapter::new(vec![answer(
        Some(r#"{"outcome":"done","summary":"Two lanes conflict.","owner_decision":"Pick which lane ships first."}"#),
        Usage::default(),
    )]);

    run(&env, &mut store, &cfg, &fake, "tw", "boss");
    let notices = pipeline_notices(&store);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0], "tw: Two lanes conflict. Needs you: Pick which lane ships first.");
}

#[test]
fn continue_twice_then_done_is_three_child_sessions_and_routes_done() {
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "b", "boss");
    let fake = FakeAdapter::new(vec![
        answer(Some(r#"{"outcome":"continue"}"#), Usage::default()),
        answer(Some(r#"{"outcome":"continue"}"#), Usage::default()),
        answer(Some(r#"{"outcome":"done"}"#), Usage::default()),
    ]);

    let out = run(&env, &mut store, &cfg, &fake, "b", "boss");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(fake.calls().len(), 3);

    let (_, kids) = parent_and_children(&store, "b");
    assert_eq!(kids.len(), 3);
    assert!(kids.iter().all(|k| k.step == "session" && k.role == "boss"));
    // The second session starts from a digest of the first; the first starts from the brief alone.
    let second_prompt = fs::read_to_string(PathBuf::from(kids[1].run_dir.clone().unwrap()).join("prompt.md")).unwrap();
    assert!(second_prompt.contains("Supervisor digest: session 1 ended (continue)"), "{second_prompt}");
    let first_prompt = fs::read_to_string(PathBuf::from(kids[0].run_dir.clone().unwrap()).join("prompt.md")).unwrap();
    assert!(!first_prompt.contains("Supervisor digest"));
    let child_dir = PathBuf::from(kids[0].run_dir.clone().unwrap());
    assert!(child_dir.to_string_lossy().contains("/children/"), "{}", child_dir.display());
    assert!(child_dir.file_name().unwrap().to_string_lossy().ends_with("-session"));
}

#[test]
fn a_restart_ceiling_of_one_holds_the_unit_and_notifies_once() {
    let (env, cfg) = Env::new(Policy { max_restarts_per_day: 1, ..Policy::default() });
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "b", "boss");
    let fake = FakeAdapter::new(vec![
        answer(Some(r#"{"outcome":"continue"}"#), Usage::default()),
        answer(Some(r#"{"outcome":"continue"}"#), Usage::default()),
        answer(Some(r#"{"outcome":"done"}"#), Usage::default()),
    ]);

    let out = run(&env, &mut store, &cfg, &fake, "b", "boss");
    match &out {
        StepOutcome::Held { reason } => {
            assert!(reason.starts_with("supervisor ceiling reached: restarts 1 today"), "{reason}");
        }
        other => panic!("expected a hold, got {other:?}"),
    }
    // One restart was allowed; the second session that would be a restart was not started.
    assert_eq!(fake.calls().len(), 2);
    let unit = store.get_unit("b").unwrap().unwrap();
    assert_eq!((unit.step.as_deref(), unit.state), (Some("boss"), Some(StepState::Held)));
    assert_eq!(ceiling_notices(&store), 1);
}

#[test]
fn compaction_replaces_a_session_that_exceeds_the_token_budget() {
    let (env, cfg) = Env::new(Policy { max_session_tokens: 1_000, ..Policy::default() });
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "b", "boss");
    // The first session reaches 5,000 tokens and never answers: it is replaced, not routed.
    let big = Usage { input: 5_000, ..Usage::default() };
    let fake = FakeAdapter::new(vec![
        answer(None, big),
        answer(Some(r#"{"outcome":"done"}"#), Usage { input: 200, ..Usage::default() }),
    ]);

    let out = run(&env, &mut store, &cfg, &fake, "b", "boss");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(fake.calls().len(), 2);
    let (_, kids) = parent_and_children(&store, "b");
    assert_eq!(kids.len(), 2);
    assert!(kids[0].record.to_string().contains("restart: compaction"), "{}", kids[0].record);
}

#[test]
fn a_declared_done_routes_even_over_the_token_budget() {
    let (env, cfg) = Env::new(Policy { max_session_tokens: 1_000, ..Policy::default() });
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "b", "boss");
    let fake = FakeAdapter::new(vec![answer(Some(r#"{"outcome":"done"}"#), Usage { input: 5_000, ..Usage::default() })]);

    let out = run(&env, &mut store, &cfg, &fake, "b", "boss");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(fake.calls().len(), 1);
}

#[test]
fn spend_beyond_the_daily_ceiling_holds_before_the_next_session() {
    let (env, cfg) = Env::new(Policy { cost_ceiling_usd_per_day: 0.5, ..Policy::default() });
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "b", "boss");
    let spent = Usage { input: 10, cost_usd: 1.0, ..Usage::default() };
    let fake = FakeAdapter::new(vec![answer(Some(r#"{"outcome":"continue"}"#), spent)]);

    let out = run(&env, &mut store, &cfg, &fake, "b", "boss");
    match &out {
        StepOutcome::Held { reason } => assert!(reason.starts_with("supervisor ceiling reached: spend $1.00"), "{reason}"),
        other => panic!("expected a hold, got {other:?}"),
    }
    assert_eq!(fake.calls().len(), 1, "the ceiling is checked before the next session starts");
    assert_eq!(ceiling_notices(&store), 1);
}
