//! The generic step runner on an inline non-classic pipeline: scan -> fixer -> rev. Every session
//! is a FakeAdapter step; no model is called. Prompts and schemas are real files in a temp config
//! directory, so validation and rendering run as they do in production.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{CancelToken, Caps, FakeAdapter, FakeStep};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind, UnitStatus};
use kads_core::records::{AccountBlock, Unit};
use kads_core::model::BlockKind;
use kads_dispatch::world::{Resources, World};
use kads_job::agent_run::{last_json_object, run_step, select_agent, StepJob, StepOutcome};
use kads_job::ledger;
use kads_job::pipeline;
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

const PIPELINE: &str = r#"
[pipeline]
name = "agent-flow"
version = 1
entry = ["scan"]

[[step]]
name = "scan"
role = "scan"
next = { done = "fixer", empty = "complete" }

[[step]]
name = "fixer"
role = "fixer"
next = { pass = "rev", fail = "fixer", "*" = "hold:fixer-stuck" }
max_rounds = 3

[[step]]
name = "rev"
role = "rev"
next = { accept = "complete", reject = "fixer", rework = "fixer", "*" = "hold:review-unclear" }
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

const REVIEW_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["outcome"],
  "properties": {
    "outcome": {"type": "string", "enum": ["accept", "reject", "rework"]},
    "summary": {"type": "string"},
    "blocking": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "category": {"type": "string"},
          "what": {"type": "string"},
          "evidence": {"type": "string"}
        }
      }
    }
  }
}"#;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

/// Temp config directory (prompts, schemas), a runs root, a repo and a worktree root.
struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        let env = Env { dir: tempfile::tempdir().unwrap() };
        env.write("prompts/scan.md", "Scan for {{ unit.id }} in round {{ round }}.\n");
        env.write("prompts/fixer.md", "Fix {{ unit.title }}.\n");
        env.write("prompts/rev.md", "Review {{ unit.id }}.\n");
        env.write("schemas/findings.json", FINDINGS_SCHEMA);
        env.write("schemas/review.json", REVIEW_SCHEMA);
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

    fn repo(&self) -> PathBuf {
        self.path().join("repo")
    }

    fn worktrees(&self) -> PathBuf {
        self.path().join("worktrees")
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
            self.repo().display(),
            self.worktrees().display()
        )
    }

    fn roles_toml(&self, scan_fallback: &str) -> String {
        format!(
            r#"
[[role]]
name = "scan"
kind = "scan"
agents = ["agent-a"]
prompt = "prompts/scan.md"
output = "schemas/findings.json"
output_to = "findings"
fallback = "{scan_fallback}"

[[role]]
name = "fixer"
kind = "work"
agents = ["agent-a"]
prompt = "prompts/fixer.md"
checks = []

[[role]]
name = "rev"
kind = "review"
agents = ["agent-a"]
prompt = "prompts/rev.md"
output = "schemas/review.json"
"#
        )
    }

    fn config(&self, scan_fallback: &str) -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), self.repo_toml());
        sources.insert("roles.toml".to_string(), self.roles_toml(scan_fallback));
        sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
        sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
        sources.insert("agents.toml".to_string(), AGENTS.to_string());
        from_sources(self.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    /// A git repo with one commit on `main`, for work steps.
    fn init_repo(&self) {
        let repo = self.repo();
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "test"]);
        git(&repo, &["config", "user.email", "test@localhost"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git").current_dir(cwd).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A scripted session that answers `report`.
fn answer(report: &str) -> FakeStep {
    FakeStep { report: Some(report.to_string()), ..FakeStep::default() }
}

/// A unit created at `step` through the router.
fn place(store: &mut Store, cfg: &ConfigSet, id: &str, step: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("unit {id}"), t0());
    unit.pipeline = Some("agent-flow".to_string());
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

fn unit_at(store: &Store, id: &str) -> Unit {
    store.get_unit(id).unwrap().expect("unit exists")
}

fn run_json(env: &Env, unit: &str, dir: &str, file: &str) -> Value {
    let text = fs::read_to_string(env.runs().join(unit).join(dir).join(file)).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn scan_emits_children_and_routes_the_parent_to_the_fixer() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![answer(r#"{"findings":[{"title":"one"},{"title":"two"}]}"#)]);

    let out = run(&env, &mut store, &cfg, &fake, "p", "scan");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "scan:waiting".into() });

    let children = store.children_of("p").unwrap();
    assert_eq!(children.len(), 2, "{children:?}");
    for child in &children {
        assert_eq!((child.step.as_deref(), child.state), (Some("fixer"), Some(StepState::Waiting)), "{}", child.id);
    }
    let parent = unit_at(&store, "p");
    assert_eq!(parent.data["join"], json!(true));
    assert_eq!(store.channel_records("findings", "p").unwrap().len(), 2);
    assert_eq!(fake.calls().len(), 1);
}

#[test]
fn invalid_json_then_valid_on_retry_routes_the_unit() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![
        answer("I looked, but I will not give JSON."),
        answer(r#"Here it is: {"findings":[{"title":"fixed on retry"}]}"#),
    ]);

    let out = run(&env, &mut store, &cfg, &fake, "p", "scan");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "scan:waiting".into() });
    assert_eq!(fake.calls().len(), 2, "one retry");
    let saved = run_json(&env, "p", "01-scan", "output.json");
    assert_eq!(saved["findings"][0]["title"], json!("fixed on retry"));
    assert_eq!(store.children_of("p").unwrap().len(), 1);
}

#[test]
fn invalid_twice_with_a_hold_fallback_holds_the_unit_and_keeps_the_invalid_output() {
    let env = Env::new();
    let cfg = env.config("hold:bad-output");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![answer("no json here"), answer("still no json")]);

    let out = run(&env, &mut store, &cfg, &fake, "p", "scan");
    assert_eq!(out, StepOutcome::Held { reason: "bad-output".into() });
    assert_eq!(fake.calls().len(), 2);

    let unit = unit_at(&store, "p");
    assert_eq!((unit.step.as_deref(), unit.state), (Some("scan"), Some(StepState::Held)));
    assert_eq!(unit.status, UnitStatus::Held);

    let invalid = run_json(&env, "p", "01-scan", "output.json");
    assert_eq!(invalid["valid"], json!(false));
    assert_eq!(invalid["raw"], json!("still no json"));
    assert!(invalid["errors"].as_array().is_some_and(|e| !e.is_empty()));

    let fallback_events = store
        .events(&EventFilter { unit: Some("p".into()), kind: Some(EventKind::Supervisor), ..Default::default() })
        .unwrap();
    assert!(
        fallback_events.iter().any(|e| e.summary.contains("fallback 'hold:bad-output' applied")),
        "{fallback_events:?}"
    );
}

#[test]
fn invalid_twice_without_a_fallback_fails_the_unit() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![answer("no json"), answer("no json")]);

    let out = run(&env, &mut store, &cfg, &fake, "p", "scan");
    assert!(matches!(out, StepOutcome::Failed { .. }), "{out:?}");
    assert_eq!(unit_at(&store, "p").state, Some(StepState::Failed));
}

#[test]
fn a_work_step_that_commits_passes_and_routes_to_review() {
    let env = Env::new();
    env.init_repo();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u", "fixer");
    let fake = FakeAdapter::new(vec![FakeStep {
        files: vec![("src/lib.rs".to_string(), "pub fn fixed() {}\n".to_string())],
        commit_message: Some("fix the thing".to_string()),
        report: Some("fixed".to_string()),
        ..FakeStep::default()
    }]);

    let out = run(&env, &mut store, &cfg, &fake, "u", "fixer");
    assert_eq!(out, StepOutcome::Routed { outcome: "pass".into(), to: "rev:waiting".into() });
    let patch = fs::read_to_string(env.runs().join("u").join("01-fixer").join("diff.patch")).unwrap();
    assert!(patch.contains("src/lib.rs"), "{patch}");
    assert_eq!(unit_at(&store, "u").step.as_deref(), Some("rev"));
}

#[test]
fn a_rejection_without_evidence_is_retried_once_then_accepted_with_notes() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "r", "rev");
    let unfounded = r#"{"outcome":"reject","summary":"no","blocking":[{"category":"not-fixed","what":"still broken","evidence":"looks wrong"}]}"#;
    let fake = FakeAdapter::new(vec![answer(unfounded), answer(unfounded)]);

    let out = run(&env, &mut store, &cfg, &fake, "r", "rev");
    assert_eq!(out, StepOutcome::Routed { outcome: "accept".into(), to: "complete:done".into() });
    assert_eq!(fake.calls().len(), 2, "one evidence retry, then accept");

    let unit = unit_at(&store, "r");
    assert_eq!(unit.data["review_attempts"]["rev:1"]["unfounded_seen"], json!(true));
    assert!(unit.data["notes"].as_str().unwrap().contains("accepted without evidence: still broken"));
}

#[test]
fn the_unfounded_flag_is_per_round_so_a_later_round_of_the_review_retries_again() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "r", "rev");
    let unfounded = r#"{"outcome":"reject","summary":"no","blocking":[{"category":"not-fixed","what":"still broken","evidence":"looks wrong"}]}"#;

    let first = FakeAdapter::new(vec![answer(unfounded), answer(unfounded)]);
    let out = run(&env, &mut store, &cfg, &first, "r", "rev");
    assert_eq!(out, StepOutcome::Routed { outcome: "accept".into(), to: "complete:done".into() });
    assert_eq!(first.calls().len(), 2, "round 1: one evidence retry, then accept");

    // Round 2 of the same review: the flag belongs to round 1, so the retry happens again.
    pipeline::enter(&mut store, &cfg, "r", "rev", t0(), "test: second round").unwrap();
    let second = FakeAdapter::new(vec![answer(unfounded), answer(unfounded)]);
    let out = run(&env, &mut store, &cfg, &second, "r", "rev");
    assert_eq!(out, StepOutcome::Routed { outcome: "accept".into(), to: "complete:done".into() });
    assert_eq!(second.calls().len(), 2, "round 2 starts fresh: one evidence retry again");

    let unit = unit_at(&store, "r");
    assert_eq!(unit.data["step_rounds"]["rev"], json!(2));
    assert_eq!(unit.data["review_attempts"]["rev:1"]["unfounded_seen"], json!(true));
    assert_eq!(unit.data["review_attempts"]["rev:2"]["unfounded_seen"], json!(true));
}

#[test]
fn a_work_step_past_its_implementation_budget_is_held_before_any_session() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u", "fixer");
    // Two implementation sessions since the last checkpoint: a diagnostic would be required.
    for n in 0..2 {
        ledger::start(&store, "u", ledger::LedgerKind::Implementation, "m", "run", &format!("g{n}"), t0()).unwrap();
    }
    let fake = FakeAdapter::new(vec![answer("never used")]);

    let out = run(&env, &mut store, &cfg, &fake, "u", "fixer");
    // D-44: the hold names the fix, since the step declares no `diagnose` route.
    assert_eq!(
        out,
        StepOutcome::Held {
            reason: "needs diagnostic: add a `diagnose` route to step fixer or raise [budgets] implementation_attempts_per_checkpoint (now 2) to at least the step's max_rounds (3)".into()
        }
    );
    assert!(fake.calls().is_empty(), "no session ran");
    let unit = unit_at(&store, "u");
    assert_eq!((unit.step.as_deref(), unit.state), (Some("fixer"), Some(StepState::Held)));
    assert_eq!(unit.status, UnitStatus::Held);
}

#[test]
fn a_work_step_with_its_work_sessions_spent_is_held_as_exhausted() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u", "fixer");
    for n in 0..8 {
        ledger::start(&store, "u", ledger::LedgerKind::Implementation, "m", "run", &format!("g{n}"), t0()).unwrap();
    }
    let fake = FakeAdapter::new(vec![answer("never used")]);

    let out = run(&env, &mut store, &cfg, &fake, "u", "fixer");
    assert!(matches!(&out, StepOutcome::Held { reason } if reason.starts_with("exhausted")), "{out:?}");
    assert!(fake.calls().is_empty(), "no session ran");
    assert_eq!(unit_at(&store, "u").state, Some(StepState::Held));
}

#[test]
fn a_rejection_with_founded_evidence_routes_back_to_the_fixer() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "r", "rev");
    let founded = r#"{"outcome":"reject","summary":"no","blocking":[{"category":"not-fixed","what":"crash","evidence":"src/lib.rs:12"}]}"#;
    let fake = FakeAdapter::new(vec![answer(founded)]);

    let out = run(&env, &mut store, &cfg, &fake, "r", "rev");
    assert_eq!(out, StepOutcome::Routed { outcome: "reject".into(), to: "fixer:waiting".into() });
    assert_eq!(fake.calls().len(), 1);
}

#[test]
fn a_limit_is_not_an_attempt_and_the_unit_goes_back_to_waiting() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![FakeStep { outcome: Some("limit".into()), ..FakeStep::default() }]);

    let out = run(&env, &mut store, &cfg, &fake, "p", "scan");
    assert_eq!(out, StepOutcome::NotAnAttempt { reason: "limit".into() });

    let unit = unit_at(&store, "p");
    assert_eq!((unit.step.as_deref(), unit.state), (Some("scan"), Some(StepState::Waiting)));
    let counted: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM ledger_events WHERE cancelled = 0", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counted, 0, "a limit spends no counted session");
    assert_eq!(ledger::counts(&store, "p").unwrap().new_sessions, 0);
}

#[test]
fn a_prompt_edit_between_runs_changes_the_prompt_sha_in_the_run_record() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let first = FakeAdapter::new(vec![FakeStep { outcome: Some("limit".into()), ..FakeStep::default() }]);
    assert!(matches!(run(&env, &mut store, &cfg, &first, "p", "scan"), StepOutcome::NotAnAttempt { .. }));

    env.write("prompts/scan.md", "Scan for {{ unit.id }} in round {{ round }}. Be stricter.\n");
    let cfg = env.config("");
    let second = FakeAdapter::new(vec![answer(r#"{"findings":[]}"#)]);
    assert_eq!(
        run(&env, &mut store, &cfg, &second, "p", "scan"),
        StepOutcome::Routed { outcome: "empty".into(), to: "complete:done".into() }
    );

    let before = run_json(&env, "p", "01-scan", "record.json")["prompt"]["sha256"].clone();
    let after = run_json(&env, "p", "02-scan", "record.json")["prompt"]["sha256"].clone();
    assert!(before.is_string() && after.is_string(), "{before} {after}");
    assert_ne!(before, after);

    let changed = store
        .events(&EventFilter { kind: Some(EventKind::ConfigChange), ..Default::default() })
        .unwrap();
    assert!(changed.iter().any(|e| e.data["file"] == json!("prompts/scan.md")), "{changed:?}");
}

#[test]
fn check_join_completes_the_parent_once_both_children_complete() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![answer(r#"{"findings":[{"title":"a"},{"title":"b"}]}"#)]);
    run(&env, &mut store, &cfg, &fake, "p", "scan");
    let children: Vec<String> = store.children_of("p").unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(children.len(), 2);

    pipeline::advance(&mut store, &cfg, &children[0], "pass", t0()).unwrap();
    pipeline::advance(&mut store, &cfg, &children[0], "accept", t0()).unwrap();
    assert!(pipeline::check_join(&mut store, &cfg, "p", t0()).unwrap().is_none());
    assert_eq!(unit_at(&store, "p").state, Some(StepState::Waiting));

    pipeline::advance(&mut store, &cfg, &children[1], "pass", t0()).unwrap();
    pipeline::advance(&mut store, &cfg, &children[1], "accept", t0()).unwrap();
    let joined = pipeline::check_join(&mut store, &cfg, "p", t0()).unwrap().expect("parent joins");
    assert_eq!(joined.state, StepState::Done);
    assert_eq!(unit_at(&store, "p").state, Some(StepState::Done));
}

#[test]
fn a_unit_not_waiting_at_the_step_is_not_available() {
    let env = Env::new();
    let cfg = env.config("");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "p", "scan");
    let fake = FakeAdapter::new(vec![]);
    assert_eq!(run(&env, &mut store, &cfg, &fake, "p", "fixer"), StepOutcome::NotAvailable);
    assert!(fake.calls().is_empty());
}

#[test]
fn the_last_json_object_is_taken_from_fenced_or_bare_text() {
    let fenced = "draft: {\"a\":1}\n```json\n{\"outcome\":\"done\"}\n```\nthanks {\"x\": 2}";
    assert_eq!(last_json_object(fenced), Some(json!({"outcome": "done"})));

    let bare = "I think { this is prose } and then {\"findings\":[{\"title\":\"t {x}\"}]} end";
    assert_eq!(last_json_object(bare), Some(json!({"findings": [{"title": "t {x}"}]})));

    assert_eq!(last_json_object("no object at all"), None);
}

#[test]
fn select_agent_follows_the_ladder_and_the_hash_of_the_unit() {
    let env = Env::new();
    let roles = format!(
        "{}\n[[role]]\nname = \"pick\"\nkind = \"work\"\nagents = [\"agent-a\", \"agent-b\"]\nprompt = \"prompts/fixer.md\"\nselect = \"round-robin\"\nchecks = []\n\n\
         [[role]]\nname = \"ladder\"\nkind = \"work\"\nagents = [\"agent-a\", \"agent-b\"]\nprompt = \"prompts/fixer.md\"\nchecks = []\n\n\
",
        env.roles_toml("")
    );
    let agents = "[[agent]]\nname = \"agent-a\"\nrunner = { model = \"m\" }\nunsandboxed = true\n\n\
                  [[agent]]\nname = \"agent-b\"\nrunner = { model = \"m\" }\nunsandboxed = true\n";
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), env.repo_toml());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("agents.toml".to_string(), agents.to_string());
    sources.insert("roles.toml".to_string(), roles);
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    let cfg = from_sources(env.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    let store = Store::open_in_memory().unwrap();
    let world = World::load(&store, t0(), Resources::default()).unwrap();

    // The ladder: round 1 takes the first agent, later rounds the next, and the last rung holds.
    let ladder = cfg.role("ladder").unwrap();
    let mut unit = Unit::new("u-1", UnitKind::Bug, "t", t0());
    assert_eq!(select_agent(&cfg, ladder, &unit, None, &world).as_deref(), Some("agent-a"));
    unit.round = 2;
    assert_eq!(select_agent(&cfg, ladder, &unit, None, &world).as_deref(), Some("agent-b"));
    unit.round = 9;
    assert_eq!(select_agent(&cfg, ladder, &unit, None, &world).as_deref(), Some("agent-b"), "last rung holds");

    // Round-robin: one agent per unit id, the same every time.
    let rr = cfg.role("pick").unwrap();
    let picked = select_agent(&cfg, rr, &unit, None, &world).unwrap();
    assert!(picked == "agent-a" || picked == "agent-b", "{picked}");
    assert_eq!(select_agent(&cfg, rr, &unit, None, &world).unwrap(), picked);
}

#[test]
fn cheapest_available_skips_an_agent_whose_account_is_limited() {
    // D-177: `cheapest-available` is a failover list. The first agent whose account admits a start
    // takes the unit; when its account is blocked the next one does; when every account is blocked
    // the first agent is named, so the lane's own admission holds the start.
    let env = Env::new();
    let roles = format!(
        "{}\n[[role]]\nname = \"watch\"\nkind = \"supervise\"\nagents = [\"agent-a\", \"agent-b\"]\nprompt = \"prompts/fixer.md\"\nselect = \"cheapest-available\"\nchecks = []\n",
        env.roles_toml("")
    );
    let agents = "[[agent]]\nname = \"agent-a\"\nrunner = { model = \"m\" }\naccount = \"acct-a\"\nunsandboxed = true\n\n\
                  [[agent]]\nname = \"agent-b\"\nrunner = { model = \"m\" }\naccount = \"acct-b\"\nunsandboxed = true\n";
    let accounts = "[[account]]\nname = \"acct-a\"\nprovider = \"fake\"\n\n[[account]]\nname = \"acct-b\"\nprovider = \"fake\"\n";
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), env.repo_toml());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), accounts.to_string());
    sources.insert("agents.toml".to_string(), agents.to_string());
    sources.insert("roles.toml".to_string(), roles);
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    let cfg = from_sources(env.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    let role = cfg.role("watch").unwrap();
    let unit = Unit::new("u-1", UnitKind::Bug, "t", t0());
    let store = Store::open_in_memory().unwrap();
    let block = |account: &str| AccountBlock {
        account: account.to_string(),
        kind: BlockKind::Manual,
        window: None,
        until: None,
        reason: "test".to_string(),
        source: "test".to_string(),
        set_at: t0(),
    };

    let world = World::load(&store, t0(), Resources::default()).unwrap();
    assert_eq!(select_agent(&cfg, role, &unit, None, &world).as_deref(), Some("agent-a"), "both admitted: the first");

    store.set_block(&block("acct-a")).unwrap();
    let world = World::load(&store, t0(), Resources::default()).unwrap();
    assert_eq!(select_agent(&cfg, role, &unit, None, &world).as_deref(), Some("agent-b"), "first blocked: the next");

    store.set_block(&block("acct-b")).unwrap();
    let world = World::load(&store, t0(), Resources::default()).unwrap();
    assert_eq!(select_agent(&cfg, role, &unit, None, &world).as_deref(), Some("agent-a"), "all blocked: the first");
}

/// A one-step pipeline: `watch` (kind supervise) completes on `done`. The output schema is the
/// one the test writes, so each test decides what the answer must contain.
fn supervise_config(env: &Env, schema: &str) -> ConfigSet {
    env.write("schemas/supervise.json", schema);
    let roles = "[[role]]\nname = \"watch\"\nkind = \"supervise\"\nagents = [\"agent-a\"]\nprompt = \"prompts/scan.md\"\noutput = \"schemas/supervise.json\"\n";
    let pipeline = "[pipeline]\nname = \"agent-flow\"\nversion = 1\nentry = [\"watch\"]\n\n\
                    [[step]]\nname = \"watch\"\nrole = \"watch\"\nnext = { done = \"complete\" }\n";
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), env.repo_toml());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("agents.toml".to_string(), AGENTS.to_string());
    sources.insert("roles.toml".to_string(), roles.to_string());
    sources.insert("pipeline.toml".to_string(), pipeline.to_string());
    from_sources(env.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

#[test]
fn a_supervise_step_runs_one_session_with_no_worktree_and_completes_on_done() {
    let env = Env::new();
    let schema = r#"{"type":"object","required":["outcome","summary"],"properties":{"outcome":{"enum":["done"]},"summary":{"type":"string"}}}"#;
    let cfg = supervise_config(&env, schema);
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "s", "watch");
    let fake = FakeAdapter::new(vec![answer(r#"{"outcome":"done","summary":"train is green"}"#)]);

    let out = run(&env, &mut store, &cfg, &fake, "s", "watch");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "complete:done".into() });
    assert_eq!(fake.calls().len(), 1, "one session");
    // Only work and integrate steps make a worktree; a supervise session is read-only.
    assert!(!env.worktrees().join("kads-s").exists(), "a supervise step must not write a worktree");
    assert_eq!(run_json(&env, "s", "01-watch", "output.json")["summary"], json!("train is green"));
    assert_eq!(unit_at(&store, "s").state, Some(StepState::Done));
}

#[test]
fn a_supervise_answer_without_an_outcome_defaults_to_done() {
    let env = Env::new();
    let schema = r#"{"type":"object","required":["summary"],"properties":{"summary":{"type":"string"}}}"#;
    let cfg = supervise_config(&env, schema);
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "s", "watch");
    let fake = FakeAdapter::new(vec![answer(r#"{"summary":"nothing to do"}"#)]);

    let out = run(&env, &mut store, &cfg, &fake, "s", "watch");
    assert_eq!(out, StepOutcome::Routed { outcome: "done".into(), to: "complete:done".into() });
    assert_eq!(fake.calls().len(), 1);
}
