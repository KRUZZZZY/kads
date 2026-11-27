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

// ---- D-156: one supervise session per train; D-157: a limit keeps the digest ---------------------

/// The case prompt shows which hand-off it renders.
const CASE_PROMPT: &str = "Supervise {{ unit.id }}: {{ unit.data.job }} {{ unit.data.culprit_unit | default('-') }}.\n";

/// Adds one more hand-off of the same train to the unit while the first session runs, as
/// `kads-train/src/handoff.rs` does from the train process (its own store connection).
struct AddsCaseWhileRunning {
    inner: FakeAdapter,
    db: PathBuf,
    unit: String,
    added: std::sync::atomic::AtomicBool,
}

impl kads_job::run::SessionRunner for AddsCaseWhileRunning {
    fn run(&self, req: &kads_adapters::SessionRequest, cancel: &CancelToken) -> Result<kads_adapters::SessionResult, kads_adapters::AdapterError> {
        if !self.added.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let other = Store::open(&self.db).unwrap();
            let case = serde_json::json!({"job": "culprit", "train": "050/m0-train-52", "culprit_unit": "Q050-305"});
            other.kv_set(&kads_job::agent_run::supervise_case_key(&self.unit, 1), &case.to_string(), t0()).unwrap();
        }
        self.inner.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        "fake".to_string()
    }
}

/// The prompt of each session of the unit's last step run, in order.
fn session_prompts(store: &Store, unit: &str) -> Vec<String> {
    let runs = store.runs_for_unit(unit).unwrap();
    let parent = runs.iter().rfind(|r| r.parent_run.is_none() && r.step == "boss").expect("parent run");
    store
        .run_children(parent.id)
        .unwrap()
        .iter()
        .map(|c| store.get_run(c.child_run).unwrap().expect("child run"))
        .map(|k| fs::read_to_string(PathBuf::from(k.run_dir.unwrap()).join("prompt.md")).unwrap())
        .collect()
}

fn restarts_today(store: &Store) -> u32 {
    store.kv_get("supervise.restarts.boss.2026-11-16").unwrap().and_then(|v| v.parse().ok()).unwrap_or(0)
}

#[test]
fn every_case_of_the_train_so_far_is_in_the_first_prompt_and_the_notice_names_them_all() {
    let (env, cfg) = Env::new(Policy::default());
    env.write("prompts/boss.md", CASE_PROMPT);
    let mut store = Store::open_in_memory().unwrap();
    place_handoff(&mut store, &cfg, "tw", "failure");
    let case = serde_json::json!({"job": "culprit", "train": "050/m0-train-36", "culprit_unit": "new-p10-89"});
    store.kv_set(&kads_job::agent_run::supervise_case_key("tw", 1), &case.to_string(), t0()).unwrap();
    let fake = FakeAdapter::new(vec![answer(Some(r#"{"outcome":"done","summary":"Both fixed."}"#), Usage::default())]);

    let out = run(&env, &mut store, &cfg, &fake, "tw", "boss");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(fake.calls().len(), 1, "one session for both hand-offs");
    let prompt = &session_prompts(&store, "tw")[0];
    assert!(prompt.contains("Supervise tw: failure -."), "{prompt}");
    assert!(prompt.contains("## Case 2 of this train"), "{prompt}");
    assert!(prompt.contains("Supervise tw: culprit new-p10-89."), "{prompt}");
    let notices = pipeline_notices(&store);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("train 050/m0-train-36, 2 cases (failure, culprit new-p10-89). Sol: Both fixed."), "{}", notices[0]);
    assert!(store.kv_get(&kads_job::agent_run::supervise_closed_key("tw")).unwrap().is_some(), "the step closed");
}

#[test]
fn a_hand_off_that_arrives_while_the_session_runs_gets_a_follow_up_not_a_restart() {
    let (env, cfg) = Env::new(Policy::default());
    env.write("prompts/boss.md", CASE_PROMPT);
    let db = env.path().join("kads.db");
    let mut store = Store::open(&db).unwrap();
    place_handoff(&mut store, &cfg, "tw", "culprit");
    let runner = AddsCaseWhileRunning {
        inner: FakeAdapter::new(vec![
            answer(Some(r#"{"outcome":"done","summary":"First culprit repaired."}"#), Usage::default()),
            answer(Some(r#"{"outcome":"done","summary":"Second culprit repaired."}"#), Usage::default()),
        ]),
        db: db.clone(),
        unit: "tw".to_string(),
        added: std::sync::atomic::AtomicBool::new(false),
    };
    let out = run_step(StepJob {
        cfg: &cfg,
        store: &mut store,
        runner: &runner,
        runs_root: env.runs(),
        unit: "tw".to_string(),
        step: "boss".to_string(),
        lane: Some("lane-1".to_string()),
        agent: "agent-a".to_string(),
        model: "m".to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap();
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(runner.inner.calls().len(), 2, "the new hand-off went to a follow-up session of the same unit");
    let calls = session_prompts(&store, "tw");
    assert!(calls[1].contains("\nFollow-up in the same supervise session of this train"), "{}", calls[1]);
    assert!(calls[1].contains("Supervise tw: culprit Q050-305."), "{}", calls[1]);
    assert!(calls[1].contains("First culprit repaired."), "the digest of the first answer: {}", calls[1]);
    assert!(!calls[1].contains("Supervise tw: culprit -."), "the answered case is not repeated: {}", calls[1]);
    assert_eq!(restarts_today(&store), 0, "a follow-up is not a restart");
    let notices = pipeline_notices(&store);
    assert_eq!(notices.len(), 2, "one notice per answer: {notices:?}");
    assert!(notices[1].contains("1 cases (culprit Q050-305). Sol: Second culprit repaired."), "{}", notices[1]);
    assert_eq!(
        store.kv_get(&kads_job::agent_run::supervise_claim_key("tw", 1)).unwrap().as_deref(),
        Some("session"),
        "the case that arrived during the session was claimed by it when it closed"
    );
}

#[test]
fn a_limit_keeps_the_digest_for_the_next_dispatch_and_is_not_a_restart() {
    let (env, cfg) = Env::new(Policy::default());
    let mut store = Store::open_in_memory().unwrap();
    place_handoff(&mut store, &cfg, "tw", "failure");
    let fake = FakeAdapter::new(vec![
        answer(Some(r#"{"outcome":"continue","summary":"Built the tree; NoteCanvasComplexityGate fails at CCN 11."}"#), Usage::default()),
        FakeStep {
            outcome: Some("limit".to_string()),
            until: Some(Utc.with_ymd_and_hms(2026, 11, 16, 15, 45, 0).unwrap()),
            report: Some("Extracted the staging write; ctest still to run.".to_string()),
            ..FakeStep::default()
        },
    ]);
    let out = run(&env, &mut store, &cfg, &fake, "tw", "boss");
    assert!(matches!(&out, StepOutcome::NotAnAttempt { reason } if reason == "limit"), "{out:?}");
    assert_eq!(restarts_today(&store), 1, "only the continue restarted; the limit did not count");
    let resume = store.kv_get(&kads_job::agent_run::supervise_resume_key("tw")).unwrap().expect("a resume digest");
    assert!(resume.contains("Supervisor digest: session 2 ended (limit)"), "{resume}");

    // The next dispatch starts from the brief and that digest, not from nothing.
    let next = FakeAdapter::new(vec![answer(Some(r#"{"outcome":"done","summary":"ok"}"#), Usage::default())]);
    let out = run(&env, &mut store, &cfg, &next, "tw", "boss");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    let first = &session_prompts(&store, "tw")[0];
    assert!(first.contains("Supervisor digest: session 2 ended (limit)"), "{first}");
    let left = store.kv_get(&kads_job::agent_run::supervise_resume_key("tw")).unwrap();
    assert!(left.is_none(), "used once: {left:?} {:?}", session_prompts(&store, "tw").len());
}

// ---- D-179: no daily restart cap at 0; the no-progress hold ---------------------------------------

/// Appends a Train event (as the MCP train hook does, from its own store connection) during the
/// sessions listed in `actions` (0-based call index → `ok`), for the session's own child run.
struct TrainActionsWhileRunning {
    inner: FakeAdapter,
    db: PathBuf,
    unit: String,
    actions: Vec<(usize, bool)>,
    calls: std::sync::atomic::AtomicUsize,
}

impl kads_job::run::SessionRunner for TrainActionsWhileRunning {
    fn run(&self, req: &kads_adapters::SessionRequest, cancel: &CancelToken) -> Result<kads_adapters::SessionResult, kads_adapters::AdapterError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some((_, ok)) = self.actions.iter().find(|(n, _)| *n == call) {
            let other = Store::open(&self.db).unwrap();
            let child = other.runs_for_unit(&self.unit).unwrap().into_iter().filter(|r| r.parent_run.is_some()).map(|r| r.id).max().expect("the session's run");
            other
                .append_event(
                    &kads_core::records::EventRecord::new(EventKind::Train, "mcp:agent-a", "train action exclude")
                        .at(t0())
                        .unit(self.unit.clone())
                        .data(serde_json::json!({"action": "exclude", "args": {}, "tool": "kads_train", "run": child, "ok": ok})),
                )
                .unwrap();
        }
        self.inner.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        "fake".to_string()
    }
}

fn run_with(env: &Env, store: &mut Store, cfg: &ConfigSet, runner: &dyn kads_job::run::SessionRunner, unit: &str) -> StepOutcome {
    run_step(StepJob {
        cfg,
        store,
        runner,
        runs_root: env.runs(),
        unit: unit.to_string(),
        step: "boss".to_string(),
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

fn continue_answer(n: usize) -> FakeStep {
    answer(Some(&format!(r#"{{"outcome":"continue","summary":"blocked on the same thing ({n})"}}"#)), Usage::default())
}

#[test]
fn a_restart_cap_of_zero_never_holds_for_restarts() {
    let (env, cfg) = Env::new(Policy { max_restarts_per_day: 0, ..Policy::default() });
    let db = env.path().join("kads.db");
    let mut store = Store::open(&db).unwrap();
    place(&mut store, &cfg, "b", "boss");
    // Six restarts; each session acts, so the no-progress hold does not apply either.
    store.kv_set("supervise.restarts.boss.2026-11-16", "40", t0()).unwrap();
    let mut steps: Vec<FakeStep> = (0..6).map(continue_answer).collect();
    steps.push(answer(Some(r#"{"outcome":"done"}"#), Usage::default()));
    let runner = TrainActionsWhileRunning {
        inner: FakeAdapter::new(steps),
        db: db.clone(),
        unit: "b".to_string(),
        actions: (0..6).map(|n| (n, true)).collect(),
        calls: Default::default(),
    };

    let out = run_with(&env, &mut store, &cfg, &runner, "b");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(runner.inner.calls().len(), 7);
    assert_eq!(restarts_today(&store), 46);
    assert_eq!(ceiling_notices(&store), 0);
    let texts: Vec<String> = store
        .events(&EventFilter { kind: Some(EventKind::Supervisor), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect();
    assert!(texts.iter().any(|t| t.ends_with("restart 46 today (no daily cap)")), "{texts:?}");
}

#[test]
fn three_restarts_in_a_row_without_a_train_action_hold_the_unit() {
    let (env, cfg) = Env::new(Policy { max_restarts_per_day: 0, ..Policy::default() });
    let db = env.path().join("kads.db");
    let mut store = Store::open(&db).unwrap();
    place(&mut store, &cfg, "b", "boss");
    let runner = TrainActionsWhileRunning {
        inner: FakeAdapter::new(vec![
            continue_answer(1),
            continue_answer(2),
            continue_answer(3),
            answer(Some(r#"{"outcome":"done"}"#), Usage::default()),
        ]),
        db: db.clone(),
        unit: "b".to_string(),
        // A refused action is not progress.
        actions: vec![(1, false)],
        calls: Default::default(),
    };

    let out = run_with(&env, &mut store, &cfg, &runner, "b");
    match &out {
        StepOutcome::Held { reason } => {
            assert!(
                reason.starts_with("supervisor made no progress: 3 sessions in a row ended without a successful train action"),
                "{reason}"
            );
            assert!(reason.contains("last answer: blocked on the same thing (3)"), "{reason}");
        }
        other => panic!("expected a hold, got {other:?}"),
    }
    assert_eq!(runner.inner.calls().len(), 3, "no fourth session starts");
    let unit = store.get_unit("b").unwrap().unwrap();
    assert_eq!((unit.step.as_deref(), unit.state), (Some("boss"), Some(StepState::Held)));
    assert_eq!(ceiling_notices(&store), 1);
}

#[test]
fn a_successful_train_action_resets_the_no_progress_count() {
    let (env, cfg) = Env::new(Policy { max_restarts_per_day: 0, ..Policy::default() });
    let db = env.path().join("kads.db");
    let mut store = Store::open(&db).unwrap();
    place(&mut store, &cfg, "b", "boss");
    let mut steps: Vec<FakeStep> = (0..4).map(continue_answer).collect();
    steps.push(answer(Some(r#"{"outcome":"done"}"#), Usage::default()));
    let runner = TrainActionsWhileRunning {
        inner: FakeAdapter::new(steps),
        db: db.clone(),
        unit: "b".to_string(),
        // Two idle sessions, one that acts, two idle again, then done: never three idle in a row.
        actions: vec![(2, true)],
        calls: Default::default(),
    };

    let out = run_with(&env, &mut store, &cfg, &runner, "b");
    assert!(matches!(&out, StepOutcome::Routed { outcome, .. } if outcome == "done"), "{out:?}");
    assert_eq!(runner.inner.calls().len(), 5);
    assert_eq!(ceiling_notices(&store), 0);
}
