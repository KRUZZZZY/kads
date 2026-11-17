//! The step router on an inline non-classic pipeline: scan -> triage -> fix -> review, with a
//! polish step that exhausts. No model is called; the store is in memory.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_job::pipeline::{self, Target};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

const PIPELINE: &str = r#"
[pipeline]
name = "review-flow"
version = 1
entry = ["scan"]

[[trigger]]
on = "manual"
submit = { kind = "code-review", target = "{arg}" }

[[step]]
name = "scan"
role = "scan"
next = { done = "triage" }

[[step]]
name = "triage"
role = "triage"
when = "channel.findings.count > 0"
else = "complete"
next = { done = "fix" }

[[step]]
name = "fix"
role = "fix"
next = { pass = "review", fail = "fix", escalate = "hold:escalated" }
max_rounds = 3

[[step]]
name = "review"
role = "review"
next = { accept = "complete", reject = "fix", unclear = "polish", escalate = "fail", "*" = "hold:review-unclear" }

[[step]]
name = "polish"
role = "polish"
next = { done = "complete", exhausted = "drop" }
max_rounds = 1
"#;

const ROLES: &str = r#"
[[role]]
name = "scan"
kind = "scan"
engine = "internal:scan"
outcomes = ["done"]

[[role]]
name = "triage"
kind = "decide"
engine = "internal:triage"
outcomes = ["done"]

[[role]]
name = "fix"
kind = "work"
engine = "internal:fix"
outcomes = ["pass", "fail", "escalate"]

[[role]]
name = "review"
kind = "review"
engine = "internal:review"
outcomes = ["accept", "reject", "unclear", "escalate"]

[[role]]
name = "polish"
kind = "work"
engine = "internal:polish"
outcomes = ["done", "exhausted"]
"#;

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

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn config() -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), REPO.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pipeline-config");
    from_sources(&dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

/// A pipeline unit created directly, with no step yet.
fn bare_unit(store: &Store, id: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("unit {id}"), t0());
    unit.pipeline = Some("review-flow".to_string());
    store.upsert_unit(&unit).unwrap();
}

/// A pipeline unit placed at `step` through the router.
fn unit_at(store: &mut Store, cfg: &ConfigSet, id: &str, step: &str) {
    bare_unit(store, id);
    pipeline::enter(store, cfg, id, step, t0(), "test").unwrap();
}

fn position(store: &Store, id: &str) -> (Option<String>, Option<StepState>, UnitStatus) {
    let unit = store.get_unit(id).unwrap().expect("unit exists");
    (unit.step, unit.state, unit.status)
}

fn gate_events(store: &Store, id: &str) -> Vec<Value> {
    store
        .events(&EventFilter { unit: Some(id.to_string()), kind: Some(EventKind::UnitStatus), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.data)
        .filter(|d| d.get("gate").is_some_and(|g| !g.is_null()))
        .collect()
}

#[test]
fn route_values_parse_to_steps_terminals_and_holds() {
    assert_eq!(pipeline::parse_target("triage"), Target::Step("triage".into()));
    assert_eq!(pipeline::parse_target("complete"), Target::Complete);
    assert_eq!(pipeline::parse_target("drop"), Target::Drop);
    assert_eq!(pipeline::parse_target("fail"), Target::Fail);
    assert_eq!(pipeline::parse_target("hold:escalated"), Target::Hold("escalated".into()));
    assert_eq!(pipeline::parse_target("hold"), Target::Hold("held".into()));
}

#[test]
fn submit_creates_a_unit_at_the_entry_step_with_arg_substituted() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let id = pipeline::submit(&mut store, &cfg, "code-review", "src/lib.rs", t0(), json!({"note": "check"})).unwrap();

    assert!(id.starts_with("code-review-20261116120000-"), "id {id}");
    assert_eq!(id.len(), "code-review-20261116120000-".len() + 4);
    let unit = store.get_unit(&id).unwrap().unwrap();
    assert_eq!(unit.kind, UnitKind::Bug);
    assert_eq!(unit.pipeline.as_deref(), Some("review-flow"));
    assert_eq!((unit.step.as_deref(), unit.state), (Some("scan"), Some(StepState::Waiting)));
    assert_eq!(unit.data["kind"], json!("code-review"));
    assert_eq!(unit.data["target"], json!("src/lib.rs"));
    assert_eq!(unit.data["note"], json!("check"));

    let err = pipeline::submit(&mut store, &cfg, "no-such-kind", "x", t0(), Value::Null).unwrap_err();
    assert!(err.to_string().contains("no-such-kind"), "{err}");
}

/// A config whose triggers and entry are given by `pipeline`, with the roles of [`ROLES`].
fn config_with(pipeline: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), REPO.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), pipeline.to_string());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pipeline-config");
    from_sources(&dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

const TWO_TRIGGERS: &str = r#"
[pipeline]
name = "review-flow"
version = 1
entry = ["fix", "patrol"]

[[trigger]]
on = "manual"
step = "fix"
submit = { kind = "bug", unit_kind = "bug", target = "{arg}" }

[[trigger]]
on = "manual"
step = "patrol"
submit = { kind = "patrol", target = "{arg}" }

[[step]]
name = "fix"
role = "fix"
next = { pass = "complete", fail = "fix", escalate = "hold:escalated" }
max_rounds = 3

[[step]]
name = "patrol"
role = "scan"
next = { done = "complete" }
"#;

#[test]
fn each_trigger_enters_the_unit_at_its_own_step() {
    let cfg = config_with(TWO_TRIGGERS);
    let mut store = Store::open_in_memory().unwrap();
    let bug = pipeline::submit(&mut store, &cfg, "bug", "src/a.rs", t0(), Value::Null).unwrap();
    let patrol = pipeline::submit(&mut store, &cfg, "patrol", "src/", t0(), Value::Null).unwrap();

    assert_eq!(position(&store, &bug).0.as_deref(), Some("fix"));
    assert_eq!(position(&store, &bug).1, Some(StepState::Waiting));
    assert_eq!(position(&store, &patrol).0.as_deref(), Some("patrol"));
    assert_eq!(position(&store, &patrol).1, Some(StepState::Waiting));
}

#[test]
fn a_trigger_without_step_enters_entry_zero() {
    let pipeline = TWO_TRIGGERS.replace("step = \"patrol\"\n", "");
    let cfg = config_with(&pipeline);
    let mut store = Store::open_in_memory().unwrap();
    let id = pipeline::submit(&mut store, &cfg, "patrol", "src/", t0(), Value::Null).unwrap();

    assert_eq!(position(&store, &id).0.as_deref(), Some("fix"), "entry[0] is fix");
}

#[test]
fn a_false_gate_follows_else_and_records_the_gate() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    bare_unit(&store, "u-1");
    let placed = pipeline::enter(&mut store, &cfg, "u-1", "triage", t0(), "test").unwrap();

    assert_eq!((placed.step.as_str(), placed.state), ("complete", StepState::Done));
    assert_eq!(position(&store, "u-1").2, UnitStatus::Integrated);
    let gates = gate_events(&store, "u-1");
    assert_eq!(gates.len(), 1, "{gates:?}");
    assert_eq!(gates[0]["gate"]["expr"], json!("channel.findings.count > 0"));
    assert_eq!(gates[0]["gate"]["result"], json!(false));
    assert_eq!(gates[0]["decision"], json!("else -> complete"));
}

#[test]
fn a_true_gate_enters_the_step_and_its_move_carries_the_gate() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    unit_at(&mut store, &cfg, "p", "scan");
    pipeline::emit_children(&mut store, &cfg, "p", "findings", &[json!({"title": "one"})], t0()).unwrap();

    pipeline::enter(&mut store, &cfg, "p", "triage", t0(), "test").unwrap();
    assert_eq!(position(&store, "p").0.as_deref(), Some("triage"));
    assert_eq!(position(&store, "p").1, Some(StepState::Waiting));
    let unit = store.get_unit("p").unwrap().unwrap();
    assert_eq!(unit.data["step_rounds"]["triage"], json!(1));
    let moves = store
        .events(&EventFilter { unit: Some("p".into()), kind: Some(EventKind::UnitStatus), ..Default::default() })
        .unwrap();
    assert!(moves.iter().any(|e| e.data["to_step"] == json!("triage") && e.data["gate"]["result"] == json!(true)));
}

#[test]
fn max_rounds_exceeded_holds_the_unit() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    bare_unit(&store, "f");
    for _ in 0..3 {
        pipeline::enter(&mut store, &cfg, "f", "fix", t0(), "round").unwrap();
    }
    assert_eq!(position(&store, "f").1, Some(StepState::Waiting));

    let fourth = pipeline::enter(&mut store, &cfg, "f", "fix", t0(), "round").unwrap();
    assert_eq!((fourth.step.as_str(), fourth.state), ("fix", StepState::Held));
    let unit = store.get_unit("f").unwrap().unwrap();
    assert_eq!(unit.status_reason, "max-rounds:fix");
    assert_eq!(unit.data["step_rounds"]["fix"], json!(4));
}

#[test]
fn exhausted_route_is_taken_when_declared() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    bare_unit(&store, "pol");
    pipeline::enter(&mut store, &cfg, "pol", "polish", t0(), "test").unwrap();
    let second = pipeline::enter(&mut store, &cfg, "pol", "polish", t0(), "test").unwrap();
    assert_eq!((second.step.as_str(), second.state), ("drop", StepState::Dropped));
    assert_eq!(position(&store, "pol").2, UnitStatus::Dropped);
}

#[test]
fn advance_routes_by_outcome_wildcard_and_terminals() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();

    unit_at(&mut store, &cfg, "r-reject", "review");
    let placed = pipeline::advance(&mut store, &cfg, "r-reject", "reject", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("fix", StepState::Waiting));
    let prev = store.get_unit("r-reject").unwrap().unwrap().data["prev"].clone();
    assert_eq!(prev, json!({"step": "review", "outcome": "reject"}));

    unit_at(&mut store, &cfg, "r-accept", "review");
    let placed = pipeline::advance(&mut store, &cfg, "r-accept", "accept", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("complete", StepState::Done));

    unit_at(&mut store, &cfg, "r-fail", "review");
    let placed = pipeline::advance(&mut store, &cfg, "r-fail", "escalate", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("fail", StepState::Failed));
    assert_eq!(position(&store, "r-fail").2, UnitStatus::DriverError);

    unit_at(&mut store, &cfg, "r-wild", "review");
    let placed = pipeline::advance(&mut store, &cfg, "r-wild", "weird", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("review", StepState::Held));
    assert_eq!(store.get_unit("r-wild").unwrap().unwrap().status_reason, "review-unclear");

    unit_at(&mut store, &cfg, "f-esc", "fix");
    let placed = pipeline::advance(&mut store, &cfg, "f-esc", "escalate", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("fix", StepState::Held));
    assert_eq!(store.get_unit("f-esc").unwrap().unwrap().status_reason, "escalated");

    unit_at(&mut store, &cfg, "r-polish", "review");
    pipeline::advance(&mut store, &cfg, "r-polish", "unclear", t0()).unwrap();
    assert_eq!(position(&store, "r-polish").0.as_deref(), Some("polish"));
    let placed = pipeline::advance(&mut store, &cfg, "r-polish", "done", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("complete", StepState::Done));

    // A finished unit cannot be advanced again.
    assert!(pipeline::advance(&mut store, &cfg, "r-accept", "accept", t0()).is_err());
}

#[test]
fn fan_out_moves_pending_children_and_the_parent_waits_with_join() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let parent = pipeline::submit(&mut store, &cfg, "code-review", "src/", t0(), Value::Null).unwrap();

    let records = [json!({"title": "first"}), json!({"title": "second"}), json!({"title": "duplicate"})];
    let ids = pipeline::emit_children(&mut store, &cfg, &parent, "findings", &records, t0()).unwrap();
    assert_eq!(ids, vec![format!("{parent}.1"), format!("{parent}.2"), format!("{parent}.3")]);
    let child = store.get_unit(&ids[0]).unwrap().unwrap();
    assert_eq!((child.step.as_deref(), child.state), (Some("@findings"), Some(StepState::Pending)));
    assert_eq!((child.title.as_str(), child.parent.as_deref()), ("first", Some(parent.as_str())));
    let linked = store.channel_records("findings", &parent).unwrap();
    assert_eq!(linked.len(), 3);
    assert_eq!(linked[0].child_unit.as_deref(), Some(ids[0].as_str()));

    // The third child is a duplicate: merged into the first before the parent moves on.
    let mut dup = store.get_unit(&ids[2]).unwrap().unwrap();
    dup.merged_into = Some(ids[0].clone());
    store.upsert_unit(&dup).unwrap();

    let placed = pipeline::advance(&mut store, &cfg, &parent, "done", t0()).unwrap();
    assert_eq!(placed.step, "scan");
    assert_eq!(placed.state, StepState::Waiting);
    assert_eq!(placed.children, vec![ids[0].clone(), ids[1].clone()]);

    let parent_unit = store.get_unit(&parent).unwrap().unwrap();
    assert_eq!(parent_unit.data["join"], json!(true));
    assert_eq!(parent_unit.step.as_deref(), Some("scan"));
    for id in &ids[..2] {
        let c = store.get_unit(id).unwrap().unwrap();
        assert_eq!((c.step.as_deref(), c.state), (Some("triage"), Some(StepState::Waiting)), "{id}");
    }
    let dropped = store.get_unit(&ids[2]).unwrap().unwrap();
    assert_eq!(dropped.state, Some(StepState::Dropped));
    assert!(dropped.status_reason.starts_with("merged into"), "{}", dropped.status_reason);

    // Children are not settled yet, so the join holds.
    assert_eq!(pipeline::check_join(&mut store, &cfg, &parent, t0()).unwrap(), None);
}

#[test]
fn check_join_completes_the_parent_when_every_child_is_settled() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let parent = pipeline::submit(&mut store, &cfg, "code-review", "src/", t0(), Value::Null).unwrap();
    let ids = pipeline::emit_children(&mut store, &cfg, &parent, "findings", &[json!({}), json!({})], t0()).unwrap();
    pipeline::advance(&mut store, &cfg, &parent, "done", t0()).unwrap();

    // One child is finished; the other is merged into it after it moved, and so counts as settled.
    pipeline::operator_move(&mut store, &cfg, &ids[0], "complete", StepState::Done, "fixed", t0()).unwrap();
    let mut merged = store.get_unit(&ids[1]).unwrap().unwrap();
    merged.merged_into = Some(ids[0].clone());
    store.upsert_unit(&merged).unwrap();

    let joined = pipeline::check_join(&mut store, &cfg, &parent, t0()).unwrap().expect("join completes");
    assert_eq!((joined.step.as_str(), joined.state), ("complete", StepState::Done));
    let parent_unit = store.get_unit(&parent).unwrap().unwrap();
    assert_eq!(parent_unit.status, UnitStatus::Integrated);
    assert_eq!(parent_unit.data["join"], json!(false));
    // Nothing left to join.
    assert_eq!(pipeline::check_join(&mut store, &cfg, &parent, t0()).unwrap(), None);
}

#[test]
fn a_channel_count_gate_reads_the_records_its_units_wrote() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    unit_at(&mut store, &cfg, "scanner", "scan");
    // No records yet: the gate is false and the unit completes.
    pipeline::advance(&mut store, &cfg, "scanner", "done", t0()).unwrap();
    assert_eq!(position(&store, "scanner").0.as_deref(), Some("complete"));

    unit_at(&mut store, &cfg, "scanner-2", "scan");
    pipeline::emit_children(&mut store, &cfg, "scanner-2", "findings", &[json!({"title": "x"})], t0()).unwrap();
    let placed = pipeline::advance(&mut store, &cfg, "scanner-2", "done", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("scan", StepState::Waiting));
    assert_eq!(placed.children.len(), 1);
    let child = store.get_unit("scanner-2.1").unwrap().unwrap();
    assert_eq!((child.step.as_deref(), child.state), (Some("triage"), Some(StepState::Waiting)));
}

#[test]
fn operator_move_places_a_pipeline_unit_and_refuses_a_classic_one() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    bare_unit(&store, "op");
    let placed = pipeline::operator_move(&mut store, &cfg, "op", "review", StepState::Waiting, "by hand", t0()).unwrap();
    assert_eq!((placed.step.as_str(), placed.state), ("review", StepState::Waiting));
    let unit = store.get_unit("op").unwrap().unwrap();
    assert!(unit.status_reason.contains("by hand"));

    let classic = Unit::new("classic-1", UnitKind::Bug, "classic", t0());
    store.upsert_unit(&classic).unwrap();
    let err = pipeline::operator_move(&mut store, &cfg, "classic-1", "review", StepState::Waiting, "nope", t0()).unwrap_err();
    assert!(err.to_string().contains("not on a pipeline"), "{err}");

    let err = pipeline::operator_move(&mut store, &cfg, "op", "no-such-step", StepState::Waiting, "x", t0()).unwrap_err();
    assert!(err.to_string().contains("no-such-step"), "{err}");
}

// Python: test_triage_new.py::test_new_ids_cannot_collide_with_integer_or_review_ids (the part that
// applies to KADS: a new child id skips every id already taken). Child ids are `<parent>.<n>`;
// a taken id is never reused, and the existing unit is left as it was.
#[test]
fn child_ids_skip_ids_already_taken() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let parent = pipeline::submit(&mut store, &cfg, "code-review", "src/", t0(), Value::Null).unwrap();
    for n in [1, 2] {
        store
            .upsert_unit(&kads_core::records::Unit::new(format!("{parent}.{n}"), UnitKind::Bug, "taken", t0()))
            .unwrap();
    }

    let records = [json!({"title": "first"}), json!({"title": "second"})];
    let ids = pipeline::emit_children(&mut store, &cfg, &parent, "findings", &records, t0()).unwrap();
    assert_eq!(ids, vec![format!("{parent}.3"), format!("{parent}.4")]);
    for n in [1, 2] {
        let taken = store.get_unit(&format!("{parent}.{n}")).unwrap().unwrap();
        assert_eq!(taken.title, "taken", "the existing unit is untouched");
    }
}
