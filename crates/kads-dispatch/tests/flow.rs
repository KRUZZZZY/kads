//! D-97: the flow gates dispatch. With `drive = "on"` a rule bound to `dispatch:fix` that carries a
//! `when` the engine does not have holds the start, and the refusal names the rule and the false
//! condition (what `kads why` prints); in shadow the engine starts and the disagreement is in the plan.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{StepState, UnitKind, UnitStatus};
use kads_core::records::{SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"

[[model]]
id = "m1"
provider = "fakep"
"#;

const TIERS: &str = r#"
[[tier]]
name = "t-easy"
"#;

/// Roles: a scan, the built-in work kind, a custom review kind and an integrate kind.
const ROLES: &str = r#"
[[role]]
name = "scan"
kind = "scan"
engine = "command"
command = ["true"]

[[role]]
name = "fix"
kind = "work"
engine = "command"
command = ["true"]

[[role]]
name = "reviewer2"
kind = "review"
engine = "command"
command = ["true"]

[[role]]
name = "merge"
kind = "integrate"
engine = "command"
command = ["true"]
"#;

const PIPELINE: &str = r#"
[pipeline]
name = "custom"
version = 1
entry = ["scan"]

[[step]]
name = "scan"
role = "scan"
next = { done = "fix", empty = "drop" }

[[step]]
name = "fix"
role = "fix"
next = { pass = "review2", fail = "fix", escalate = "hold:escalated", hold = "hold:held" }
max_rounds = 2

[[step]]
name = "review2"
role = "reviewer2"
next = { accept = "merge", rework = "fix", reject = "hold:escalated", escalate = "hold:escalated" }

[[step]]
name = "merge"
role = "merge"
next = { pass = "complete", fail = "hold:train-failed", escalate = "hold:escalated", hold = "hold:held" }

[status_map]
queued = "fix:waiting"
fixing = "fix:running"
in-qa = "review2:waiting"
reviewing = "review2:running"
accepted = "merge:waiting"
integrated = "complete:done"
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

/// A config with the custom roles and pipeline, and the given lanes and policy text.
fn config(lanes: &str, policy: &str, flows: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("tiers.toml".to_string(), TIERS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    if !flows.is_empty() {
        sources.insert("flows.toml".to_string(), flows.to_string());
    }
    let cfg = from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    assert!(!cfg.classic_default);
    cfg
}

/// One lane table that names its roles. `extra` holds further keys of the same table.
fn lane(name: &str, roles: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nroles = [{roles}]\nrunner = {{ model = \"m1\" }}\n{extra}\n")
}

/// A unit at an explicit position. Its status is the classic `queued`, which the custom status
/// map does not use for positions, so the tests exercise the explicit `(step, state)` path.
fn at(id: &str, step: &str, state: StepState) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = UnitStatus::Queued;
    u.step = Some(step.to_string());
    u.state = Some(state);
    u
}

fn world(units: Vec<Unit>, running: Vec<SessionRecord>) -> World {
    World {
        now: now(),
        units: units.into(),
        running,
        quota: QuotaView::default(),
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}


fn flow(mode: &str) -> String {
    format!(
        r#"
[flow]
name = "gate"
drive = "{mode}"

[[process]]
name = "unit"
count = 2
bind = "unit"
states = ["none", "work", "review", "other"]
rest = ["none", "other"]
[process.map]
none = []
work = "fix:*"
review = "review2:*"
other = ["scan:*", "merge:*", "complete", "drop", "fail", "hold:*"]

[[rule]]
name = "work arrives"
process = "unit"
from = "none"
to = "work"
fair = false

[[rule]]
name = "start fix"
action = "dispatch:fix"
process = "unit"
from = "work"
to = "work"
when = "count.unit.review == 0"
note = "No fix starts while a review is open: a rule the engine does not have."

[[rule]]
name = "work goes to review"
process = "unit"
from = "work"
to = "review"

[[rule]]
name = "review ends"
process = "unit"
from = "review"
to = "other"
"#
    )
}

fn lanes() -> String {
    lane("fixer", "\"fix\"", "")
}

fn units() -> Vec<Unit> {
    vec![at("F1", "fix", StepState::Waiting), at("R1", "review2", StepState::Running)]
}

fn started(plan: &Plan) -> Vec<String> {
    plan.starts.iter().map(|s| s.unit.clone()).collect()
}

#[test]
fn with_the_flow_off_the_engine_starts_the_fix() {
    let cfg = config(&lanes(), "", "");
    assert_eq!(started(&evaluate(&cfg, &world(units(), Vec::new()))), vec!["F1"]);
}

#[test]
fn with_drive_on_the_flows_extra_when_holds_the_start_and_says_why() {
    let cfg = config(&lanes(), "", &flow("on"));
    let plan = evaluate(&cfg, &world(units(), Vec::new()));
    assert!(started(&plan).is_empty(), "{:?}", plan.starts);
    let r = plan.results.iter().find(|r| r.lane == "fixer").unwrap();
    assert!(!r.passed);
    assert_eq!(r.gate, "flow");
    assert!(r.reason.contains("flow rule `start fix`"), "{}", r.reason);
    assert!(r.reason.contains("count.unit.review == 0"), "{}", r.reason);
    // once the review is over the flow allows it
    let cleared = vec![at("F1", "fix", StepState::Waiting)];
    assert_eq!(started(&evaluate(&cfg, &world(cleared, Vec::new()))), vec!["F1"]);
}

#[test]
fn with_drive_shadow_the_engine_starts_and_the_disagreement_is_in_the_plan() {
    let cfg = config(&lanes(), "", &flow("shadow"));
    let plan = evaluate(&cfg, &world(units(), Vec::new()));
    assert_eq!(started(&plan), vec!["F1"]);
    assert_eq!(plan.flow.len(), 1);
    assert!(plan.flow[0].disagree);
    assert_eq!(plan.flow[0].rule.as_deref(), Some("start fix"));
    assert_eq!(plan.flow[0].action, "dispatch:fix");
}
