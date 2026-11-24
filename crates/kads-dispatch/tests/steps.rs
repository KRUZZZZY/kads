//! Dispatch over pipeline steps (D-26, D-27) with a non-classic config: custom roles, a custom
//! pipeline and lanes that name their roles. Units carry an explicit `(step, state)`.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, StepState, UnitKind, UnitStatus};
use kads_core::records::{SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::position::{held_in_review_like, position, waiting_at_served_step};
use kads_dispatch::world::{Resources, World};
use kads_dispatch::{plan_json, render_unit};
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
fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("tiers.toml".to_string(), TIERS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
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

fn session(id: i64, unit: &str, lane: &str, role: LaneRole) -> SessionRecord {
    SessionRecord {
        id,
        unit: unit.to_string(),
        lane: lane.to_string(),
        role,
        purpose: "implementation".to_string(),
        account: None,
        model: "m1".to_string(),
        adapter: "fake".to_string(),
        started: now(),
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: None,
        detail: String::new(),
    }
}

fn started(plan: &Plan) -> Vec<(String, String)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect()
}

fn gate_of<'a>(plan: &'a Plan, lane: &str) -> &'a kads_core::records::GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

#[test]
fn scan_lane_takes_scan_waiting_and_not_fix_waiting() {
    let cfg = config(&lane("scanner", "\"scan\"", ""), "");

    let fix_only = world(vec![at("F1", "fix", StepState::Waiting)], Vec::new());
    let plan = evaluate(&cfg, &fix_only);
    assert!(started(&plan).is_empty(), "a scan lane must not take fix:waiting: {:?}", started(&plan));
    assert!(!gate_of(&plan, "scanner").passed);

    let scan = world(vec![at("S1", "scan", StepState::Waiting), at("F1", "fix", StepState::Waiting)], Vec::new());
    let plan = evaluate(&cfg, &scan);
    assert_eq!(started(&plan), vec![("scanner".to_string(), "S1".to_string())]);
    let start = &plan.starts[0];
    assert_eq!(start.step, "scan");
    assert_eq!(start.role, LaneRole::Fix, "a work-free lane keeps its legacy role");
}

#[test]
fn lane_serving_two_roles_takes_units_at_both() {
    let cfg = config(&lane("both", "\"scan\", \"fix\"", ""), "");

    let at_scan = world(vec![at("S1", "scan", StepState::Waiting)], Vec::new());
    assert_eq!(started(&evaluate(&cfg, &at_scan)), vec![("both".to_string(), "S1".to_string())]);

    let at_fix = world(vec![at("F1", "fix", StepState::Waiting)], Vec::new());
    assert_eq!(started(&evaluate(&cfg, &at_fix)), vec![("both".to_string(), "F1".to_string())]);
}

#[test]
fn custom_review_kind_role_selects_review_style_and_ignores_holder() {
    let lanes = format!("{}{}", lane("rev2", "\"reviewer2\"", ""), lane("fixer", "\"fix\"", ""));
    let cfg = config(&lanes, "");
    // Held by another existing lane: a fix-style pick would refuse it, a review-style pick takes it.
    let mut r = at("R1", "review2", StepState::Waiting);
    r.lane = Some("fixer".to_string());

    let plan = evaluate(&cfg, &world(vec![r.clone()], Vec::new()));
    assert_eq!(started(&plan), vec![("rev2".to_string(), "R1".to_string())]);
    let start = &plan.starts[0];
    assert_eq!(start.role, LaneRole::Review, "a review-kind lane runs as a review");
    assert_eq!(start.step, "review2");
    let json = plan_json(&plan).to_string();
    assert!(json.contains("\"step\":\"review2\""), "{json}");

    // The fixer lane does not serve review2, so it never takes the unit.
    let fixer_only = config(&lane("fixer", "\"fix\"", ""), "");
    let plan = evaluate(&fixer_only, &world(vec![r], Vec::new()));
    assert!(started(&plan).is_empty());
}

#[test]
fn units_at_another_lanes_served_step_are_not_taken() {
    let lanes = format!("{}{}", lane("scanner", "\"scan\"", ""), lane("rev2", "\"reviewer2\"", ""));
    let cfg = config(&lanes, "");
    let units = vec![at("R1", "review2", StepState::Waiting), at("F1", "fix", StepState::Waiting)];
    let plan = evaluate(&cfg, &world(units.clone(), Vec::new()));
    // Only rev2 starts; the scanner serves neither review2 nor fix.
    assert_eq!(started(&plan), vec![("rev2".to_string(), "R1".to_string())]);
    let w = world(units, Vec::new());
    let scanner = cfg.lane("scanner").unwrap();
    assert!(!waiting_at_served_step(&cfg, scanner, &w.units[0]));
    assert!(!waiting_at_served_step(&cfg, scanner, &w.units[1]));
}

#[test]
fn held_in_review_like_does_not_count_integrate_positions() {
    let cfg = config(&lane("scanner", "\"scan\"", "holds_slot_in_review = true\nmax_open = 1\n"), "");
    let scanner = cfg.lane("scanner").unwrap();

    let mut at_merge = at("M1", "merge", StepState::Running);
    at_merge.lane = Some("scanner".to_string());
    assert!(!held_in_review_like(&cfg, scanner, &at_merge), "an integrate-kind position is not a review hold");

    // With the integrate-held unit and a scan unit, the scanner's slot is free and it starts the scan.
    let units = vec![at_merge.clone(), at("S1", "scan", StepState::Waiting)];
    let plan = evaluate(&cfg, &world(units, Vec::new()));
    assert_eq!(started(&plan), vec![("scanner".to_string(), "S1".to_string())]);

    // Control: a review-kind hold the scanner does not serve does occupy its slot.
    let mut at_review = at("R1", "review2", StepState::Waiting);
    at_review.lane = Some("scanner".to_string());
    assert!(held_in_review_like(&cfg, scanner, &at_review));
    let units = vec![at_review, at("S1", "scan", StepState::Waiting)];
    let plan = evaluate(&cfg, &world(units, Vec::new()));
    assert!(started(&plan).is_empty());
    assert!(!gate_of(&plan, "scanner").passed);
    assert_eq!(gate_of(&plan, "scanner").gate, "max_open");
}

#[test]
fn review_kind_lane_counts_against_max_reviews() {
    // max_open 2 keeps the lane's own slot from refusing first; the cap is what is under test.
    let cfg = config(&lane("rev2", "\"reviewer2\"", "max_open = 2\n"), "[global]\nmax_reviews = 1\n");
    let units = vec![at("R1", "review2", StepState::Waiting)];
    let running = vec![session(1, "R0", "rev2", LaneRole::Review)];
    let plan = evaluate(&cfg, &world(units, running));
    assert!(started(&plan).is_empty());
    let r = gate_of(&plan, "rev2");
    assert_eq!(r.gate, "global_cap");
    assert!(r.reason.contains("max_reviews"), "{}", r.reason);
}

#[test]
fn a_fan_out_parent_waiting_for_its_children_is_not_taken() {
    // A scan parent whose children were emitted keeps its scan step, waiting, with data.join set
    // (D-30). Without the join flag the same unit is taken, so the flag is the only difference.
    let cfg = config(&lane("scanner", "\"scan\"", ""), "");
    let mut parent = at("P1", "scan", StepState::Waiting);
    parent.data = serde_json::json!({"join": true});
    let w = world(vec![parent.clone()], Vec::new());
    let plan = evaluate(&cfg, &w);
    assert!(started(&plan).is_empty(), "a joining parent must not be taken: {:?}", started(&plan));
    assert!(!waiting_at_served_step(&cfg, cfg.lane("scanner").unwrap(), &parent));
    let why = render_unit(&cfg, &w, &plan, "P1");
    assert!(why.contains("data.join"), "{why}");

    parent.data = serde_json::json!({"join": false});
    let plan = evaluate(&cfg, &world(vec![parent], Vec::new()));
    assert_eq!(started(&plan), vec![("scanner".to_string(), "P1".to_string())]);
}

#[test]
fn position_uses_explicit_fields_then_the_status_map() {
    let cfg = config(&lane("scanner", "\"scan\"", ""), "");
    let mut explicit = at("E1", "scan", StepState::Running);
    explicit.status = UnitStatus::Queued;
    assert_eq!(position(&cfg, &explicit), ("scan".to_string(), StepState::Running));

    let mut derived = Unit::new("D1", UnitKind::Feature, "t", now());
    derived.status = UnitStatus::Fixing;
    assert_eq!(position(&cfg, &derived), ("fix".to_string(), StepState::Running));

    let mut unmapped = Unit::new("H1", UnitKind::Feature, "t", now());
    unmapped.status = UnitStatus::Parked;
    assert_eq!(position(&cfg, &unmapped), ("hold".to_string(), StepState::Held));
}
