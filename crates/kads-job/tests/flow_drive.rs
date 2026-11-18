//! D-97: the flow drives the router. The same outcomes are reported with the flow off, in shadow
//! and on, and the unit goes through the same positions; a disagreement is recorded in shadow and
//! corrected in `on`; a flow that cannot be evaluated never stops the router.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind};
use kads_core::records::Unit;
use kads_job::pipeline;
use kads_store::{EventFilter, Store};

const PIPELINE: &str = r#"
[pipeline]
name = "mini"
version = 1
entry = ["fix"]

[[trigger]]
on = "manual"
submit = { kind = "bug", unit_kind = "bug", target = "{arg}" }

[[step]]
name = "fix"
role = "fix"
next = { pass = "review", fail = "fix", escalate = "hold:escalated" }
max_rounds = 2

[[step]]
name = "review"
role = "review"
next = { accept = "complete", rework = "fix", reject = "hold:escalated" }
"#;

const ROLES: &str = r#"
[[role]]
name = "fix"
kind = "work"
engine = "internal:fix"
outcomes = ["pass", "fail", "escalate"]

[[role]]
name = "review"
kind = "review"
engine = "internal:review"
outcomes = ["accept", "rework", "reject"]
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

/// The same pipeline as a flow. `fail_guard` is the `when` of "fail, another round".
fn flow(mode: &str, fail_guard: &str, pass_when: &str, extra: &str) -> String {
    format!(
        r#"
[flow]
name = "mini"
drive = "{mode}"

[[process]]
name = "unit"
bind = "unit"
states = ["none", "waiting", "fixing", "to-review", "reviewing", "merged", "held"]
rest = ["none", "merged", "held"]
vars = {{ rounds = [0, 3] }}
[process.map]
none = []
waiting = ["fix:waiting", "fix:pending"]
fixing = "fix:running"
to-review = ["review:waiting", "review:pending"]
reviewing = "review:running"
merged = "complete"
held = "hold:*"
[process.counters]
rounds = "rounds:fix"

[[rule]]
name = "work arrives"
process = "unit"
from = "none"
to = "waiting"
set = {{ "self.rounds" = 0 }}
fair = false

[[rule]]
name = "start fix"
action = "dispatch:fix"
process = "unit"
from = "waiting"
to = "fixing"

[[rule]]
name = "start review"
action = "review-start"
process = "unit"
from = "to-review"
to = "reviewing"

[[rule]]
name = "fix passes"
process = "unit"
on = "pass"
from = "fixing"
to = "to-review"
when = "{pass_when}"

[[rule]]
name = "fix fails, another round"
process = "unit"
on = "fail"
from = "fixing"
to = "waiting"
when = "{fail_guard}"
set = {{ "self.rounds" = "+1" }}

[[rule]]
name = "fix fails, out of rounds"
process = "unit"
on = "fail"
from = "fixing"
to = "held"
when = "not ({fail_guard})"

[[rule]]
name = "fix escalates"
process = "unit"
on = "escalate"
from = "fixing"
to = "held"

[[rule]]
name = "review accepts"
process = "unit"
on = "accept"
from = "reviewing"
to = "merged"

[[rule]]
name = "review asks for rework"
process = "unit"
on = "rework"
from = "reviewing"
to = "waiting"
when = "self.rounds < 2"
set = {{ "self.rounds" = "+1" }}

[[rule]]
name = "review asks for rework, out of rounds"
process = "unit"
on = "rework"
from = "reviewing"
to = "held"
when = "self.rounds >= 2"

[[rule]]
name = "review rejects"
process = "unit"
on = "reject"
from = "reviewing"
to = "held"
{extra}
"#
    )
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 18, 12, 0, 0).unwrap()
}

fn config(flows: &str, tag: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), REPO.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    if !flows.is_empty() {
        sources.insert("flows.toml".to_string(), flows.to_string());
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("flow-drive-{tag}"));
    from_sources(&dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:#?}"))
}

/// Run a unit through `steps` (each: the outcome the session reports); return the position after
/// each move as `step/state(reason)`.
fn run(cfg: &ConfigSet, store: &mut Store, outcomes: &[&str]) -> Vec<String> {
    let mut u = Unit::new("U1", UnitKind::Bug, "unit U1", t0());
    u.pipeline = Some("mini".to_string());
    store.upsert_unit(&u).unwrap();
    let mut seen = Vec::new();
    let show = |store: &Store| {
        let u = store.get_unit("U1").unwrap().unwrap();
        format!("{}/{}({})", u.step.unwrap_or_default(), u.state.map_or("-", |s| s.as_str()).to_string(), u.status_reason)
    };
    pipeline::enter(store, cfg, "U1", "fix", t0(), "test").unwrap();
    seen.push(show(store));
    for o in outcomes {
        let step = store.get_unit("U1").unwrap().unwrap().step.unwrap();
        // the session claims the unit, then reports
        pipeline::place_at(store, cfg, "U1", &step, StepState::Running, None, "session", t0()).unwrap();
        seen.push(show(store));
        pipeline::advance(store, cfg, "U1", o, t0()).unwrap();
        seen.push(show(store));
    }
    seen
}

fn count(store: &Store, kind: EventKind) -> usize {
    store.events(&EventFilter { kind: Some(kind), ..Default::default() }).unwrap().len()
}

const CYCLE: &[&str] = &["pass", "rework", "fail"];

#[test]
fn the_same_outcomes_give_the_same_positions_with_the_flow_off_shadow_and_on() {
    let mut off = Store::open_in_memory().unwrap();
    let base = run(&config("", "off"), &mut off, CYCLE);
    // fix -> review -> fix (round 2) -> held (round 3 would exceed max_rounds)
    assert!(base.last().unwrap().contains("held"), "{base:?}");

    for mode in ["shadow", "on"] {
        let cfg = config(&flow(mode, "self.rounds < 2", "", ""), mode);
        let mut store = Store::open_in_memory().unwrap();
        let got = run(&cfg, &mut store, CYCLE);
        assert_eq!(got, base, "drive = {mode}");
        assert_eq!(count(&store, EventKind::FlowDisagreement), 0, "drive = {mode}");
        assert_eq!(count(&store, EventKind::FlowFault), 0, "drive = {mode}");
        let compared: i64 = store.kv_get("flow.compared").unwrap().unwrap().parse().unwrap();
        assert_eq!(compared, 3, "every outcome was compared (drive = {mode})");
    }
}

#[test]
fn shadow_records_a_disagreement_and_leaves_the_engines_route() {
    // The flow wants a third round; the engine holds at max_rounds = 2.
    let cfg = config(&flow("shadow", "self.rounds < 3", "", ""), "shadow-disagree");
    let mut store = Store::open_in_memory().unwrap();
    let mut off = Store::open_in_memory().unwrap();
    let base = run(&config("", "off2"), &mut off, CYCLE);
    let got = run(&cfg, &mut store, CYCLE);
    assert_eq!(got, base, "shadow never changes what the engine does");
    assert_eq!(count(&store, EventKind::FlowDisagreement), 1);
    let ev = store.events(&EventFilter { kind: Some(EventKind::FlowDisagreement), ..Default::default() }).unwrap();
    assert_eq!(ev[0].unit.as_deref(), Some("U1"));
    assert!(ev[0].data["engine"].as_str().unwrap().contains("hold:max-rounds:fix"), "{}", ev[0].data);
    assert_eq!(ev[0].data["rule"], "fix fails, another round");
    assert_eq!(store.kv_get("flow.disagreements").unwrap().as_deref(), Some("1"));
}

#[test]
fn on_lets_the_flow_decide_where_it_leads_somewhere_else() {
    // The flow holds a failing fix at once (rounds < 1 is never true once entered).
    let cfg = config(&flow("on", "self.rounds < 1", "", ""), "on-decides");
    let mut store = Store::open_in_memory().unwrap();
    let got = run(&cfg, &mut store, &["fail"]);
    assert!(got.last().unwrap().starts_with("fix/held"), "{got:?}");
    assert_eq!(count(&store, EventKind::FlowDisagreement), 0, "the flow decided, so nothing disagrees afterwards");
}

#[test]
fn a_flow_that_cannot_be_evaluated_falls_back_to_the_engine_and_records_the_fault() {
    // A binding the store cannot supply is a runtime fault: the var `ghost` is bound to the sessions
    // of a role nobody runs, which the snapshot does not list.
    let extra = r#"
[[var]]
name = "ghost"
range = [0, 1]
bind = "running.nobody"
"#;
    let cfg = config(&flow("on", "self.rounds < 2", "ghost == 0", extra), "fault");
    let mut store = Store::open_in_memory().unwrap();
    let got = run(&cfg, &mut store, &["pass"]);
    // The flow could not answer `pass` (nothing reports sessions of the role `nobody`), so the engine routed it.
    assert!(got.last().unwrap().starts_with("review/waiting"), "{got:?}");
    assert_eq!(count(&store, EventKind::FlowFault), 1);
    let health = store.kv_get("flow.fault_at").unwrap();
    assert!(health.is_some(), "the fault time is kept for health");
}
