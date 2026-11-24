//! Explanations of a plan: the why view, the slot view, the unit view, clears text and the JSON
//! shape. The world is built by hand, as in tests/engine.rs.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, StepState, UnitKind, UnitStatus};
use kads_core::records::{GateResult, SessionRecord, Unit};
use kads_dispatch::engine::evaluate;
use kads_dispatch::world::{Resources, World};
use kads_dispatch::{clears_text_at, plan_json, render_slots, render_unit, render_why, slots_json, slots_view};
use kads_quota::QuotaView;
use serde_json::json;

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

[[tier]]
name = "t-medium"

[[tier]]
name = "t-hard"
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("tiers.toml".to_string(), TIERS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn lane_toml(name: &str, role: &str, kind: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrole = \"{role}\"\nkind = \"{kind}\"\nrunner = {{ model = \"m1\" }}\n{extra}\n")
}

fn unit(id: &str, status: UnitStatus) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = status;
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

fn session(id: i64, unit: &str, lane: &str) -> SessionRecord {
    SessionRecord {
        id,
        unit: unit.to_string(),
        lane: lane.to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        account: None,
        model: "m1".to_string(),
        adapter: "fake".to_string(),
        started: now() - Duration::minutes(5),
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

/// Two lanes in slot group "medium". A holds unit U1 in review and holds its slot there. B wants U2.
fn incident() -> (ConfigSet, World) {
    let lanes = format!(
        "{}{}",
        lane_toml(
            "A",
            "fix",
            "any",
            "slot_group = \"medium\"\ntiers = [\"t-medium\"]\npriority = 60\nholds_slot_in_review = true\n",
        ),
        lane_toml("B", "fix", "any", "slot_group = \"medium\"\ntiers = [\"t-medium\"]\n"),
    );
    let cfg = config(&lanes, "");
    let mut u1 = unit("U1", UnitStatus::InQa);
    u1.lane = Some("A".to_string());
    u1.tier = Some("t-medium".to_string());
    let mut u2 = unit("U2", UnitStatus::Queued);
    u2.tier = Some("t-medium".to_string());
    (cfg, world(vec![u1, u2], Vec::new()))
}

#[test]
fn incident_why_names_the_holder_and_the_fix() {
    let (cfg, w) = incident();
    let plan = evaluate(&cfg, &w);

    let text = render_why(&cfg, &w, &plan, Some("B"), false);
    assert!(text.contains("BLOCKED at slot_group"), "{text}");
    assert!(text.contains("held by A unit U1 in review since"), "{text}");
    let change = text.lines().find(|l| l.trim_start().starts_with("change:")).unwrap_or_else(|| panic!("{text}"));
    assert!(change.contains("holds_slot_in_review"), "{change}");
    assert!(text.contains("clears:"), "{text}");
    assert!(text.contains("when the holder's unit leaves review or finishes"), "{text}");
    // Only the named lane appears.
    assert!(!text.contains("\nA "), "{text}");
}

#[test]
fn why_lists_running_sessions_and_disabled_lanes() {
    let lanes = format!(
        "{}{}{}",
        lane_toml("L", "fix", "any", "max_open = 2\n"),
        lane_toml("X", "fix", "any", "enabled = false\n"),
        lane_toml("Y", "fix", "any", "tiers = [\"t-hard\"]\n"),
    );
    let cfg = config(&lanes, "");
    let w = world(vec![unit("Q", UnitStatus::Queued)], vec![session(1, "R1", "L")]);
    let plan = evaluate(&cfg, &w);

    let text = render_why(&cfg, &w, &plan, None, false);
    assert!(text.starts_with("kads why — "), "{text}");
    assert!(text.contains("1 running sessions"), "{text}");
    assert!(text.contains("RUNNING 1: R1 (m1,"), "{text}");
    assert!(text.lines().any(|l| l.starts_with("L ") && l.contains("WOULD START Q on -")), "{text}");
    assert!(text.contains("disabled: X"), "{text}");
    assert!(!text.lines().any(|l| l.starts_with("X ")), "{text}");
    assert!(text.lines().any(|l| l.starts_with("Y ") && l.contains("BLOCKED at queue_has_work_for_tiers")), "{text}");

    let all = render_why(&cfg, &w, &plan, None, true);
    assert!(all.lines().any(|l| l.starts_with("X ") && l.contains("BLOCKED at enabled")), "{all}");
    assert!(!all.contains("disabled: "), "{all}");

    let missing = render_why(&cfg, &w, &plan, Some("nope"), false);
    assert!(missing.contains("no lane named 'nope'"), "{missing}");
}

#[test]
fn why_names_the_running_alias_that_holds_the_claim() {
    // U1 runs on A; the -port alias U1-port waits. kads why --unit U1-port names U1 and its lane.
    let lanes = format!("{}{}", lane_toml("A", "fix", "any", ""), lane_toml("B", "fix", "any", ""));
    let cfg = config(&lanes, "");
    let mut u1 = unit("U1", UnitStatus::Fixing);
    u1.lane = Some("A".to_string());
    let w = world(vec![u1, unit("U1-port", UnitStatus::Queued)], vec![session(1, "U1", "A")]);
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "U1-port");
    assert!(text.contains("alias claim"), "{text}");
    assert!(text.contains("U1 is running on lane A (same issue, U1)"), "{text}");
    assert!(
        text.lines().any(|l| l.trim_start().starts_with("B ") && l.contains("claim_conflict") && l.contains("alias U1 (lane A)")),
        "{text}"
    );
    // A unit with no running alias has no alias line.
    let plain = render_unit(&cfg, &w, &plan, "U1");
    assert!(!plain.contains("alias claim"), "{plain}");
}

#[test]
fn render_slots_shows_the_holder_and_free_groups() {
    let (cfg, w) = incident();
    let plan = evaluate(&cfg, &w);

    let text = render_slots(&cfg, &w, &plan);
    assert!(text.starts_with("global: running 0 (fix 0/5), planned 0, "), "{text}");
    assert!(text.contains("group 'medium': members [A, B]"), "{text}");
    assert!(text.contains("held by A unit U1 in review (holds_slot_in_review=true) since"), "{text}");
    assert!(text.contains("lane"), "{text}");

    let view = slots_view(&cfg, &w, &plan);
    let holder = view.groups[0].holder.as_ref().expect("medium is held");
    assert_eq!((holder.lane.as_str(), holder.unit.as_str(), holder.state.as_str()), ("A", "U1", "in review"));
    let a = view.lanes.iter().find(|l| l.lane == "A").unwrap();
    assert_eq!((a.held_in_review, a.occupancy, a.counts_review), (1, 1, true));
}

#[test]
fn render_slots_free_group_and_reserved_line() {
    let lanes = format!("{}{}", lane_toml("C", "fix", "ci", "slot_group = \"solo\"\n"), lane_toml("F", "fix", "feature", ""));
    let cfg = config(&lanes, "[global]\nmax_concurrent = 3\n\n[global.reserved]\nci = 2\n");
    let w = world(Vec::new(), Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_slots(&cfg, &w, &plan);
    assert!(text.contains("reserved: ci 2 (running 0, planned 0)"), "{text}");
    assert!(text.contains("group 'solo': members [C]"), "{text}");
    assert!(text.contains("  free\n"), "{text}");
}

#[test]
fn render_unit_reports_a_tier_no_lane_serves() {
    let cfg = config(&lane_toml("L", "fix", "any", "tiers = [\"t-medium\"]\n"), "");
    let mut hard = unit("H", UnitStatus::Queued);
    hard.tier = Some("t-hard".to_string());
    let w = world(vec![hard], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "H");
    assert_eq!(text.lines().next(), Some(format!("{:<18}H", "unit").as_str()), "{text}");
    assert!(text.contains("no enabled lane serves tier t-hard"), "{text}");
    assert!(text.contains("add the tier to a lane in lanes.toml"), "{text}");
    assert!(text.contains("(none)"), "{text}");
}

#[test]
fn render_unit_marks_account_pin_advisory_and_names_the_starter() {
    let cfg = config(&lane_toml("L", "fix", "any", "tiers = [\"t-medium\"]\n"), "");
    let mut q = unit("Q", UnitStatus::Queued);
    q.tier = Some("t-medium".to_string());
    q.account_pin = Some("acct-x".to_string());
    let w = world(vec![q], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "Q");
    assert!(text.contains("acct-x (advisory only, not used for routing)"), "{text}");
    assert!(text.contains("would start THIS unit"), "{text}");
    assert!(text.contains("dispatchable: a fix lane may start a session on it"), "{text}");
}

#[test]
fn render_unit_says_what_a_non_dispatchable_unit_waits_for() {
    let cfg = config(&lane_toml("R", "review", "any", ""), "");
    let mut u = unit("I", UnitStatus::InQa);
    u.lane = Some("gone".to_string());
    let mut dep = unit("D", UnitStatus::Queued);
    dep.depends_on = vec!["NOPE".to_string()];
    let w = world(vec![u, dep], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "I");
    assert!(text.contains("waiting for a review lane"), "{text}");
    assert!(text.lines().any(|l| l.starts_with("  R ") && l.contains("would start THIS unit")), "{text}");

    let dep_text = render_unit(&cfg, &w, &plan, "D");
    assert!(dep_text.contains("NOPE: missing"), "{dep_text}");
    assert!(render_unit(&cfg, &w, &plan, "ZZZ").contains("no unit named 'ZZZ'"));
}

/// A pipeline unit: an explicit step and state in the classic config (steps `fix` and `review`).
fn stepped(id: &str, step: &str, state: StepState) -> Unit {
    let mut u = unit(id, UnitStatus::Queued);
    u.pipeline = Some("classic".to_string());
    u.step = Some(step.to_string());
    u.state = Some(state);
    u
}

#[test]
fn pipeline_unit_is_described_by_its_step_and_state_not_as_dispatchable() {
    let cfg = config(&lane_toml("F", "fix", "any", "tiers = [\"t-medium\"]\n"), "");
    let mut p = stepped("P", "fix", StepState::Waiting);
    p.tier = Some("t-medium".to_string());
    let w = world(vec![p], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "P");
    assert!(text.contains("pipeline classic · step fix · state waiting"), "{text}");
    assert!(text.contains("waiting: a lane serving this step may take it"), "{text}");
    assert!(!text.contains("dispatchable"), "{text}");
    assert!(!text.contains("in status"), "{text}");
    assert!(text.lines().any(|l| l.starts_with("  F ") && l.contains("would start THIS unit")), "{text}");
}

#[test]
fn pipeline_unit_not_waiting_names_its_step_and_state() {
    // A lane that serves `fix` cannot take a unit running at `review`; the lane list says so.
    let cfg = config(&lane_toml("F", "fix", "any", ""), "");
    let w = world(vec![stepped("R", "review", StepState::Running)], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "R");
    assert!(text.contains("pipeline classic · step review · state running"), "{text}");
    assert!(text.contains("running: a session for this step is on it now"), "{text}");
    assert!(text.contains("no lane takes a unit at step review in state running (see state above)"), "{text}");
    assert!(!text.lines().any(|l| l.starts_with("  F ")), "{text}");
    assert!(!text.contains("not dispatchable"), "{text}");
}

#[test]
fn pipeline_unit_waiting_at_a_step_no_lane_serves_is_not_taken() {
    let cfg = config(&lane_toml("F", "fix", "any", ""), "");
    let w = world(vec![stepped("W", "review", StepState::Waiting)], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "W");
    assert!(text.contains("(none)"), "{text}");
    assert!(text.contains("no lane takes a unit at step review in state waiting"), "{text}");
}

#[test]
fn clears_text_per_gate_and_with_a_time() {
    let at = now();
    let base = GateResult {
        lane: "L".into(),
        gate: "claim_conflict".into(),
        passed: false,
        reason: String::new(),
        until: None,
        evidence: json!({}),
        fix_hint: String::new(),
        unit: None,
        account: None,
    };
    assert_eq!(clears_text_at(&base, at), "next tick");

    let mut slot = base.clone();
    slot.gate = "slot_group".into();
    assert_eq!(clears_text_at(&slot, at), "when the holder's unit leaves review or finishes");

    let mut timed = base.clone();
    timed.gate = "schedule_block".into();
    timed.until = Some(at + Duration::minutes(90));
    let text = clears_text_at(&timed, at);
    assert!(text.starts_with("clears at "), "{text}");
    assert!(text.ends_with(" (in 1h30m)"), "{text}");

    let mut passed = base;
    passed.passed = true;
    assert_eq!(clears_text_at(&passed, at), "");
}

#[test]
fn plan_json_has_a_fixed_shape() {
    let (cfg, w) = incident();
    let plan = evaluate(&cfg, &w);
    let v = plan_json(&plan);

    let obj = v.as_object().expect("plan is an object");
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["at", "results", "starts"]);

    let first = &v["results"][0];
    let mut gate_keys: Vec<&str> = first.as_object().unwrap().keys().map(String::as_str).collect();
    gate_keys.sort_unstable();
    assert_eq!(
        gate_keys,
        vec!["account", "evidence", "fix_hint", "gate", "lane", "passed", "reason", "unit", "until"]
    );
    assert_eq!(v["results"].as_array().unwrap().len(), 2);
    assert_eq!(v["starts"], json!([]));
}

fn bug(id: &str, status: UnitStatus) -> Unit {
    let mut u = unit(id, status);
    u.kind = UnitKind::Bug;
    u
}

#[test]
fn untiered_unit_is_refused_with_the_reason_and_the_lane_lines_name_each_filter() {
    let cfg = config(&lane_toml("L", "fix", "bug", "tiers = [\"t-medium\"]\n"), "");
    let w = world(vec![bug("B", UnitStatus::Queued)], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "B");
    assert!(text.contains("(none)"), "{text}");
    assert!(text.contains("  L: no — untiered unit and lane has no any_tier, max_pct or urgent_only"), "{text}");
}

#[test]
fn unit_no_lane_takes_names_the_first_failing_filter_per_enabled_lane() {
    let lanes = format!(
        "{}{}{}{}{}{}",
        lane_toml("T", "fix", "bug", "tiers = [\"t-medium\"]\n"),
        lane_toml("P", "fix", "bug", "max_pct = 0.5\n"),
        lane_toml("U", "fix", "bug", "urgent_only = true\n"),
        lane_toml("F", "fix", "feature", ""),
        lane_toml("X", "fix", "any", "tiers = [\"t-easy\"]\n"),
        lane_toml("Z", "fix", "any", "enabled = false\n"),
    );
    let cfg = config(&lanes, "");
    let mut b = bug("B", UnitStatus::Queued);
    b.tier = Some("t-hard".to_string());
    b.pct = Some(0.7);
    let w = world(vec![b], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "B");
    assert!(text.contains("  T: no — tier t-hard not in lane tiers [t-medium]"), "{text}");
    assert!(text.contains("  P: no — pct 0.70 > max_pct 0.50"), "{text}");
    assert!(text.contains("  U: no — urgent_only lane, unit not urgent"), "{text}");
    assert!(text.contains("  F: no — kind bug not accepted (lane kind feature)"), "{text}");
    assert!(text.contains("  X: no — tier t-hard not in lane tiers [t-easy]"), "{text}");
    // Disabled lanes are not listed.
    assert!(!text.contains("  Z: "), "{text}");
    assert!(text.contains("no enabled fix lane can take it"), "{text}");
}

#[test]
fn unit_held_by_another_lane_says_so() {
    // An enabled lane holds its unit; a disabled one holds nothing (D-78).
    for (extra, held) in [("", true), ("enabled = false\n", false)] {
        let lanes = format!("{}{}", lane_toml("H", "fix", "any", ""), lane_toml("X", "fix", "any", extra));
        let cfg = config(&lanes, "");
        let mut q = unit("Q", UnitStatus::Queued);
        q.lane = Some("X".to_string());
        let w = world(vec![q], Vec::new());
        let plan = evaluate(&cfg, &w);

        let text = render_unit(&cfg, &w, &plan, "Q");
        // Held: only its holder starts it. Not held: H starts it.
        assert_eq!(text.contains("  X  would start THIS unit"), held, "{text}");
        assert_eq!(text.contains("  H  would start THIS unit"), !held, "{text}");
        assert_eq!(text.contains("X (disabled: holds nothing)"), !held, "{text}");
    }
}

#[test]
fn kind_only_refusals_get_one_summary_pointing_at_a_disabled_lane() {
    let lanes = format!(
        "{}{}",
        lane_toml("F", "fix", "feature", ""),
        lane_toml("haiku-bugs", "fix", "bug", "enabled = false\n"),
    );
    let cfg = config(&lanes, "");
    let w = world(vec![bug("B", UnitStatus::Queued)], Vec::new());
    let plan = evaluate(&cfg, &w);

    let text = render_unit(&cfg, &w, &plan, "B");
    assert!(text.contains("  F: no — kind bug not accepted (lane kind feature)"), "{text}");
    assert!(
        text.contains("no enabled lane accepts kind bug — enable a bug lane in lanes.toml (e.g. haiku-bugs)"),
        "{text}"
    );
}

#[test]
fn slots_split_live_sessions_from_this_ticks_planned_starts() {
    let lanes = format!("{}{}", lane_toml("L", "fix", "any", "max_open = 2\n"), lane_toml("M", "fix", "any", "max_open = 2\n"));
    let cfg = config(&lanes, "");
    // R1 is live on L. Q is queued and L takes it this tick (L is first in config order).
    let w = world(vec![unit("Q", UnitStatus::Queued)], vec![session(1, "R1", "L")]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(plan.starts.len(), 1);

    let view = slots_view(&cfg, &w, &plan);
    assert_eq!((view.running, view.planned), (1, 1));
    let l = view.lanes.iter().find(|l| l.lane == "L").unwrap();
    assert_eq!((l.running, l.planned, l.occupancy), (1, 1, 2));
    let m = view.lanes.iter().find(|l| l.lane == "M").unwrap();
    assert_eq!((m.running, m.planned), (0, 0));
    assert_eq!(view.lanes.iter().map(|l| l.running).sum::<usize>(), view.running);

    let text = render_slots(&cfg, &w, &plan);
    assert!(text.starts_with("global: running 1 (fix 1/5), planned 1, "), "{text}");
    let header = text.lines().find(|l| l.trim_start().starts_with("lane ")).unwrap_or_else(|| panic!("{text}"));
    assert!(header.contains("running") && header.contains("planned"), "{header}");
    let doc = slots_json(&cfg, &w, &plan);
    assert_eq!((doc["running"].as_u64(), doc["planned"].as_u64()), (Some(1), Some(1)));
}
