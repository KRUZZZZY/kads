//! Dispatch engine behaviour: slot groups, rework-first, tier explanations, unit ownership,
//! dependencies, packet verdicts, global caps, review backlog, claims and review lanes.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, PacketVerdict, UnitKind, UnitStatus};
use kads_core::records::{GateResult, SessionRecord, Unit};
use kads_dispatch::engine::{canonical_unit, evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use serde_json::json;

const PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"

[[model]]
id = "m1"
provider = "fakep"

[[model]]
id = "m2"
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

/// One lane table. `extra` holds further keys of the same `[[lane]]` table.
fn lane_toml(name: &str, role: &str, kind: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrole = \"{role}\"\nkind = \"{kind}\"\nrunner = {{ model = \"m1\" }}\n{extra}\n")
}

fn unit(id: &str, status: UnitStatus) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = status;
    u
}

fn world(units: Vec<Unit>) -> World {
    world_with(units, Vec::new(), BTreeMap::new())
}

fn world_with(
    units: Vec<Unit>,
    running: Vec<SessionRecord>,
    lane_runtime: BTreeMap<String, (Option<DateTime<Utc>>, u32)>,
) -> World {
    World {
        now: now(),
        units: units.into(),
        running,
        quota: QuotaView::default(),
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime,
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

fn result_of<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

fn started_units(plan: &Plan) -> Vec<(String, String)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect()
}

#[test]
fn incident_group_slot_not_held_through_review() {
    let lanes = format!(
        "{}{}",
        lane_toml("A", "fix", "any", "slot_group = \"medium\"\ntiers = [\"t-medium\"]\npriority = 60\n"),
        lane_toml("B", "fix", "any", "slot_group = \"medium\"\ntiers = [\"t-medium\"]\n"),
    );
    let cfg = config(&lanes, "");
    let mut u1 = unit("U1", UnitStatus::InQa);
    u1.lane = Some("A".to_string());
    u1.tier = Some("t-medium".to_string());
    let mut u2 = unit("U2", UnitStatus::Queued);
    u2.tier = Some("t-medium".to_string());

    let plan = evaluate(&cfg, &world(vec![u1, u2]));

    // B has the lower priority number, so it is evaluated first and takes U2.
    assert_eq!(started_units(&plan), vec![("B".to_string(), "U2".to_string())]);
    let a = result_of(&plan, "A");
    assert!(!a.passed);
    assert_eq!(a.gate, "slot_group");
    assert!(a.reason.contains("held by B"), "{}", a.reason);
    for r in &plan.results {
        assert!(!r.reason.contains("in review"), "lane {} blocked by review: {}", r.lane, r.reason);
    }
}

#[test]
fn incident_group_slot_held_when_configured() {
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

    let plan = evaluate(&cfg, &world(vec![u1, u2]));

    let b = result_of(&plan, "B");
    assert!(!b.passed);
    assert_eq!(b.gate, "slot_group");
    assert!(b.reason.contains("held by A unit U1 in review since"), "{}", b.reason);
    assert!(b.fix_hint.contains("holds_slot_in_review"), "{}", b.fix_hint);
    assert!(plan.starts.is_empty());
}

#[test]
fn rework_first() {
    let cfg = config(&lane_toml("L", "fix", "any", ""), "");
    let mut rework = unit("R", UnitStatus::Rework);
    rework.lane = Some("L".to_string());
    let queued = unit("Q", UnitStatus::Queued);

    let plan = evaluate(&cfg, &world(vec![queued, rework]));

    assert_eq!(started_units(&plan), vec![("L".to_string(), "R".to_string())]);
    assert_eq!(result_of(&plan, "L").evidence["class"], json!("own-rework"));
}

#[test]
fn tier_mismatch_is_explained() {
    let cfg = config(&lane_toml("L", "fix", "any", "tiers = [\"t-medium\"]\n"), "");
    let mut hard = unit("H", UnitStatus::Queued);
    hard.tier = Some("t-hard".to_string());

    let plan = evaluate(&cfg, &world(vec![hard]));

    let l = result_of(&plan, "L");
    assert!(!l.passed);
    assert_eq!(l.gate, "queue_has_work_for_tiers");
    assert!(l.reason.contains("0 match tiers"), "{}", l.reason);
    assert!(plan.starts.is_empty());
}

#[test]
fn unit_held_by_other_lane_is_not_taken_but_orphan_rework_is() {
    let lanes = format!(
        "{}{}",
        lane_toml("L", "fix", "any", ""),
        lane_toml("B", "fix", "any", "enabled = false\n"),
    );
    let cfg = config(&lanes, "");
    // D-78: lane B exists but is disabled, so it holds nothing: its rework is free for L, exactly as
    // the rework of a lane that is not in the config. L takes the first of the two.
    let mut held = unit("H", UnitStatus::Rework);
    held.lane = Some("B".to_string());
    let mut orphan = unit("O", UnitStatus::Rework);
    orphan.lane = Some("gone".to_string());

    let plan = evaluate(&cfg, &world(vec![held, orphan]));

    assert_eq!(started_units(&plan), vec![("L".to_string(), "H".to_string())]);
    assert!(!result_of(&plan, "B").passed);
}

#[test]
fn split_parent_satisfies_dependency_only_when_all_children_integrated() {
    let cfg = config(&lane_toml("L", "fix", "feature", ""), "");

    let mut parent = unit("P", UnitStatus::Parked);
    parent.data = json!({ "split_into": ["P.1", "P.2"] });
    let child1 = unit("P.1", UnitStatus::Integrated);
    let mut child2 = unit("P.2", UnitStatus::Integrated);
    let mut dependent = unit("D", UnitStatus::Queued);
    dependent.depends_on = vec!["P".to_string()];

    let plan = evaluate(&cfg, &world(vec![parent.clone(), child1.clone(), child2.clone(), dependent.clone()]));
    assert_eq!(started_units(&plan), vec![("L".to_string(), "D".to_string())]);

    // P.2 not yet integrated and not a dispatchable feature for this lane (kind bug): D waits.
    child2.status = UnitStatus::Queued;
    child2.kind = UnitKind::Bug;
    let plan = evaluate(&cfg, &world(vec![parent, child1, child2, dependent]));
    let l = result_of(&plan, "L");
    assert!(!l.passed);
    assert_eq!(l.gate, "queue_has_work_for_tiers");
    assert_eq!(l.evidence["deps_blocked"], json!(1));
    assert!(plan.starts.is_empty());
}

#[test]
fn non_ready_packet_verdict_is_excluded() {
    let cfg = config(&lane_toml("L", "fix", "any", ""), "");
    let mut needs = unit("N", UnitStatus::Queued);
    needs.packet_verdict = Some(PacketVerdict::NeedsClarification);

    let plan = evaluate(&cfg, &world(vec![needs]));
    let l = result_of(&plan, "L");
    assert!(!l.passed);
    assert_eq!(l.gate, "queue_has_work_for_tiers");
    assert_eq!(l.evidence["packet_not_ready"], json!(1));

    let mut ready = unit("Y", UnitStatus::Queued);
    ready.packet_verdict = Some(PacketVerdict::Ready);
    let plan = evaluate(&cfg, &world(vec![ready]));
    assert_eq!(started_units(&plan), vec![("L".to_string(), "Y".to_string())]);
}

#[test]
fn global_max_concurrent_blocks_fix_starts() {
    let lanes = format!("{}{}", lane_toml("X", "fix", "any", ""), lane_toml("L", "fix", "any", ""));
    let cfg = config(&lanes, "[global]\nmax_concurrent = 2\n");
    let running = vec![session(1, "R1", "X", LaneRole::Fix), session(2, "R2", "X", LaneRole::Fix)];
    let queued = unit("Q", UnitStatus::Queued);

    let plan = evaluate(&cfg, &world_with(vec![queued], running, BTreeMap::new()));

    let l = result_of(&plan, "L");
    assert!(!l.passed);
    assert_eq!(l.gate, "global_cap");
    assert!(l.reason.contains("max_concurrent"), "{}", l.reason);
    assert!(l.fix_hint.contains("max_concurrent"), "{}", l.fix_hint);
}

#[test]
fn reserved_slots_held_back_from_other_kinds() {
    let lanes = format!(
        "{}{}{}",
        lane_toml("X", "fix", "any", ""),
        lane_toml("F", "fix", "feature", ""),
        lane_toml("C", "fix", "ci", ""),
    );
    let cfg = config(&lanes, "[global]\nmax_concurrent = 3\n\n[global.reserved]\nci = 2\n");
    // One fix session running on lane X (kind any): total 1 of 3, leaving 2 for the ci reserve.
    let running = vec![session(1, "R1", "X", LaneRole::Fix)];
    let feature = unit("F1", UnitStatus::Queued);
    let mut ci_unit = unit("C1", UnitStatus::Queued);
    ci_unit.kind = UnitKind::Bug;
    ci_unit.ci = true;

    let plan = evaluate(&cfg, &world_with(vec![feature, ci_unit], running, BTreeMap::new()));

    let f = result_of(&plan, "F");
    assert!(!f.passed);
    assert_eq!(f.gate, "global_cap");
    assert!(f.reason.contains("slots reserved for ci"), "{}", f.reason);
    // The ci lane may use the reserved slots.
    assert_eq!(started_units(&plan), vec![("C".to_string(), "C1".to_string())]);
}

#[test]
fn review_backlog_caps_fix_starts() {
    let lanes = format!("{}{}", lane_toml("X", "fix", "any", ""), lane_toml("L", "fix", "any", ""));
    let cfg = config(&lanes, "[global]\nmax_concurrent = 4\n");
    let running = || vec![session(1, "R1", "X", LaneRole::Fix), session(2, "R2", "X", LaneRole::Fix)];
    let backlog = |n: usize| -> Vec<Unit> {
        (0..n).map(|i| unit(&format!("I{i}"), UnitStatus::InQa)).collect()
    };
    let with_queued = |n: usize| {
        let mut v = backlog(n);
        v.push(unit("Q", UnitStatus::Queued));
        v
    };

    // 12 pending: factor 0.5, cap 2, and 2 fix sessions already running.
    let plan = evaluate(&cfg, &world_with(with_queued(12), running(), BTreeMap::new()));
    let l = result_of(&plan, "L");
    assert_eq!(l.gate, "review_backlog");
    assert!(l.reason.contains("12 reviews pending: fix starts capped at 2"), "{}", l.reason);

    // 24 pending: factor 0, cap 0, nothing starts.
    let plan = evaluate(&cfg, &world_with(with_queued(24), running(), BTreeMap::new()));
    let l = result_of(&plan, "L");
    assert_eq!(l.gate, "review_backlog");
    assert!(l.reason.contains("24 reviews pending: fix starts capped at 0"), "{}", l.reason);

    // 11 pending: below backlog_slow, full cap of 4, so L starts.
    let plan = evaluate(&cfg, &world_with(with_queued(11), running(), BTreeMap::new()));
    assert_eq!(started_units(&plan), vec![("L".to_string(), "Q".to_string())]);
}

#[test]
fn claim_conflict_when_candidate_taken_this_tick() {
    let lanes = format!("{}{}", lane_toml("L1", "fix", "any", ""), lane_toml("L2", "fix", "any", ""));
    let cfg = config(&lanes, "");
    let plan = evaluate(&cfg, &world(vec![unit("Q", UnitStatus::Queued)]));

    assert_eq!(started_units(&plan), vec![("L1".to_string(), "Q".to_string())]);
    let l2 = result_of(&plan, "L2");
    assert!(!l2.passed);
    assert_eq!(l2.gate, "claim_conflict");
    assert!(l2.reason.contains("already claimed this tick by L1"), "{}", l2.reason);
}

#[test]
fn test_canonical_claim_prevents_two_aliases_running() {
    // PY qwen/test_workflow.py: a claim on U1 stops its -port alias from running on another lane.
    let lanes = format!("{}{}", lane_toml("A", "fix", "any", ""), lane_toml("B", "fix", "any", ""));
    let cfg = config(&lanes, "");
    let mut u1 = unit("U1", UnitStatus::Fixing);
    u1.lane = Some("A".to_string());
    let running = vec![session(1, "U1", "A", LaneRole::Fix)];

    // U1 running on A, U1-port queued, B free: nothing starts, and B names the running alias.
    let plan = evaluate(&cfg, &world_with(vec![u1.clone(), unit("U1-port", UnitStatus::Queued)], running, BTreeMap::new()));
    assert!(plan.starts.is_empty(), "{:?}", started_units(&plan));
    let b = result_of(&plan, "B");
    assert!(!b.passed);
    assert_eq!(b.gate, "claim_conflict");
    assert!(b.reason.contains("through its alias U1 (lane A), running"), "{}", b.reason);

    // U1 no longer running: U1-port can start.
    let mut done = u1;
    done.status = UnitStatus::Integrated;
    let plan = evaluate(&cfg, &world_with(vec![done, unit("U1-port", UnitStatus::Queued)], Vec::new(), BTreeMap::new()));
    assert!(plan.starts.iter().any(|s| s.unit == "U1-port"), "{:?}", started_units(&plan));
}

#[test]
fn a_running_alias_unit_with_no_session_still_holds_the_claim() {
    // D-105: the tick looks running units up through its alias index; a unit whose status is running
    // holds its canonical identity even before its session row exists.
    let lanes = format!("{}{}", lane_toml("A", "fix", "any", ""), lane_toml("B", "fix", "any", ""));
    let cfg = config(&lanes, "");
    let mut u1 = unit("U1", UnitStatus::Fixing);
    u1.lane = Some("A".to_string());
    let plan = evaluate(&cfg, &world(vec![u1, unit("U1-port", UnitStatus::Queued), unit("U1-port2", UnitStatus::Queued)]));
    assert!(plan.starts.is_empty(), "{:?}", started_units(&plan));
    for lane in ["A", "B"] {
        let r = result_of(&plan, lane);
        assert!(!r.passed, "{lane}: {r:?}");
        assert!(r.reason.contains("U1 (lane A)"), "{lane}: {}", r.reason);
    }
}

#[test]
fn lane_serves_step_agrees_with_lane_steps() {
    // D-105: the allocation-free check answers exactly what `lane_steps(..).contains` did.
    let lanes = format!(
        "{}{}{}",
        lane_toml("F", "fix", "any", ""),
        lane_toml("R", "review", "any", ""),
        lane_toml("X", "fix", "any", "roles = [\"review\"]")
    );
    let cfg = config(&lanes, "");
    let mut steps: Vec<String> = cfg.pipeline.step.iter().map(|s| s.name.clone()).collect();
    steps.push("no-such-step".to_string());
    for lane in &cfg.lanes.lane {
        for step in &steps {
            assert_eq!(
                cfg.lane_serves_step(lane, step),
                cfg.lane_steps(lane).iter().any(|s| s == step),
                "lane {} step {step}",
                lane.name
            );
        }
    }
}

#[test]
fn position_of_every_status_matches_the_status_map() {
    // D-105: the borrowing position reads the status map exactly as `StatusMap::parse_entry` does.
    let cfg = config(&lane_toml("F", "fix", "any", ""), "");
    let map = cfg.status_map();
    for status in UnitStatus::ALL {
        let u = unit("U", *status);
        let expected = map.position(*status).unwrap_or_else(|| ("hold".to_string(), kads_core::model::StepState::Held));
        assert_eq!(kads_dispatch::position::position(&cfg, &u), expected, "{status:?}");
    }
}

#[test]
fn canonical_unit_strips_every_port_alias_like_py() {
    assert_eq!(canonical_unit("U1-port"), "U1");
    assert_eq!(canonical_unit("Q050-114-port10"), "Q050-114");
    assert_eq!(canonical_unit("new-p12-34-port-port"), "new-p12-34");
    assert_eq!(canonical_unit("Q050-498.1"), "Q050-498.1");
    assert_eq!(canonical_unit("a-port-1"), "a-port-1");
    assert_eq!(canonical_unit("a b/c-port"), "a-b-c");
}

#[test]
fn review_lane_takes_in_qa_and_max_reviews_is_respected() {
    let lanes = format!("{}{}", lane_toml("R1", "review", "any", ""), lane_toml("R2", "review", "any", ""));
    let mut older = unit("U1", UnitStatus::InQa);
    older.status_since = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
    let mut newer = unit("U2", UnitStatus::InQa);
    newer.status_since = Utc.with_ymd_and_hms(2026, 11, 16, 11, 0, 0).unwrap();

    // One review slot: R1 takes the longest-waiting unit, R2 is held by the global cap.
    let cfg = config(&lanes, "[global]\nmax_reviews = 1\n");
    let plan = evaluate(&cfg, &world(vec![older.clone(), newer.clone()]));
    assert_eq!(started_units(&plan), vec![("R1".to_string(), "U1".to_string())]);
    let r2 = result_of(&plan, "R2");
    assert_eq!(r2.gate, "global_cap");
    assert!(r2.reason.contains("max_reviews"), "{}", r2.reason);

    // Three review slots: R2 takes the other unit.
    let cfg = config(&lanes, "[global]\nmax_reviews = 3\n");
    let plan = evaluate(&cfg, &world(vec![older, newer]));
    assert_eq!(
        started_units(&plan),
        vec![("R1".to_string(), "U1".to_string()), ("R2".to_string(), "U2".to_string())]
    );
}

#[test]
fn own_held_unit_passes_max_new_units_cap() {
    // The lane has started its one new unit already, so the cap is reached.
    let lanes = lane_toml("L", "fix", "any", "max_new_units = 1\n");
    let cfg = config(&lanes, "");
    let runtime = || BTreeMap::from([("L".to_string(), (Some(now()), 1u32))]);

    // Nothing held: the cap refuses new work.
    let plan = evaluate(&cfg, &world_with(vec![unit("Q", UnitStatus::Queued)], Vec::new(), runtime()));
    let l = result_of(&plan, "L");
    assert_eq!(l.gate, "max_open");
    assert!(l.reason.contains("max_new_units 1 reached"), "{}", l.reason);

    // Each class-A status the lane holds is work coming back, so it starts despite the cap.
    for status in [UnitStatus::Queued, UnitStatus::Rework, UnitStatus::Retry, UnitStatus::Precheck] {
        let mut held = unit("H", status);
        held.lane = Some("L".to_string());
        let plan = evaluate(&cfg, &world_with(vec![held], Vec::new(), runtime()));
        assert_eq!(started_units(&plan), vec![("L".to_string(), "H".to_string())], "status {status}");
    }
}

fn bug(id: &str, pct: Option<f64>) -> Unit {
    let mut u = unit(id, UnitStatus::Queued);
    u.kind = UnitKind::Bug;
    u.pct = pct;
    u
}

#[test]
fn untiered_bug_is_taken_only_by_a_max_pct_lane_within_its_percentile() {
    // The Python bug lanes: no tier list of their own would be needed, max_pct does the ranking.
    let cfg = config(&lane_toml("L", "fix", "bug", "tiers = [\"t-easy\"]\nmax_pct = 0.5\n"), "");
    let plan = evaluate(&cfg, &world(vec![bug("LOW", Some(0.3)), bug("HIGH", Some(0.7))]));

    assert_eq!(started_units(&plan), vec![("L".to_string(), "LOW".to_string())]);
    assert_eq!(result_of(&plan, "L").evidence["candidates"], json!(1));
}

#[test]
fn untiered_bug_is_not_taken_by_a_lane_with_tiers_and_no_max_pct() {
    let cfg = config(&lane_toml("L", "fix", "bug", "tiers = [\"t-medium\", \"t-hard\"]\n"), "");
    let plan = evaluate(&cfg, &world(vec![bug("B", Some(0.1))]));

    assert!(plan.starts.is_empty());
    let l = result_of(&plan, "L");
    assert_eq!(l.gate, "queue_has_work_for_tiers");
    assert!(l.reason.contains("0 match tiers"), "{}", l.reason);
}

#[test]
fn untiered_bug_is_taken_by_an_urgent_only_lane_and_tiered_bugs_still_need_their_tier() {
    let cfg = config(&lane_toml("U", "fix", "bug", "tiers = [\"t-easy\"]\nurgent_only = true\n"), "");
    let mut urgent = bug("URG", None);
    urgent.urgent = true;
    let mut tiered = bug("TIER", Some(0.2));
    tiered.urgent = true;
    tiered.tier = Some("t-hard".to_string());

    let plan = evaluate(&cfg, &world(vec![urgent, tiered]));

    assert_eq!(started_units(&plan), vec![("U".to_string(), "URG".to_string())]);
}

/// The five lanes of the Python lane-group test: one slot group per difficulty.
fn difficulty_lanes() -> String {
    [
        ("easy", "easy", "t-easy", ""),
        ("medium-haiku", "medium", "t-medium", ""),
        ("medium-deepseek", "medium", "t-medium", ""),
        ("hard-haiku", "hard", "t-hard", ""),
        ("hard-deepseek", "hard", "t-hard", ""),
    ]
    .iter()
    .map(|(name, group, tier, extra)| {
        lane_toml(name, "fix", "any", &format!("slot_group = \"{group}\"\ntiers = [\"{tier}\"]\n{extra}"))
    })
    .collect()
}

/// One queued unit per tier: E (easy), M1 and M2 (medium), H1 and H2 (hard).
fn one_per_tier() -> Vec<Unit> {
    [("E", "t-easy"), ("M1", "t-medium"), ("M2", "t-medium"), ("H1", "t-hard"), ("H2", "t-hard")]
        .iter()
        .map(|(id, tier)| {
            let mut u = unit(id, UnitStatus::Queued);
            u.tier = Some(tier.to_string());
            u
        })
        .collect()
}

fn group_of(plan: &Plan, lane: &str) -> String {
    match lane {
        "easy" => "easy",
        "medium-haiku" | "medium-deepseek" => "medium",
        "hard-haiku" | "hard-deepseek" => "hard",
        other => panic!("unknown lane {other} in {:?}", plan.starts),
    }
    .to_string()
}

#[test]
fn py_test_peers_exclude_each_other_but_other_groups_can_run() {
    let cfg = config(&difficulty_lanes(), "");
    // hard-haiku is running: its peer hard-deepseek waits, the other groups are free.
    let running = vec![session(1, "H0", "hard-haiku", LaneRole::Fix)];
    let plan = evaluate(&cfg, &world_with(one_per_tier(), running, BTreeMap::new()));

    let peer = refused(&plan, "hard-deepseek", "slot_group");
    assert!(peer.reason.contains("held by hard-haiku"), "{}", peer.reason);
    let started: Vec<String> = plan.starts.iter().map(|s| s.lane.clone()).collect();
    assert!(started.contains(&"easy".to_string()), "{started:?}");
    assert!(started.iter().any(|l| group_of(&plan, l) == "medium"), "{started:?}");
    assert!(!started.iter().any(|l| group_of(&plan, l) == "hard"), "{started:?}");
}

#[test]
fn py_test_idle_pairings_alternate() {
    let lanes = [
        lane_toml("medium-haiku", "fix", "any", "slot_group = \"medium\"\ntiers = [\"t-medium\"]\n"),
        lane_toml("medium-deepseek", "fix", "any", "slot_group = \"medium\"\ntiers = [\"t-medium\"]\n"),
    ]
    .concat();
    let cfg = config(&lanes, "");
    let mut m1 = unit("M1", UnitStatus::Queued);
    m1.tier = Some("t-medium".to_string());

    // medium-haiku was dispatched an hour ago, medium-deepseek never: deepseek is ordered first.
    let mut runtime = BTreeMap::new();
    runtime.insert("medium-haiku".to_string(), (Some(now() - chrono::Duration::hours(1)), 1));
    let plan = evaluate(&cfg, &world_with(vec![m1.clone()], Vec::new(), runtime));
    assert_eq!(started_units(&plan), vec![("medium-deepseek".to_string(), "M1".to_string())]);

    // Now deepseek was dispatched more recently: haiku goes first.
    let mut runtime = BTreeMap::new();
    runtime.insert("medium-deepseek".to_string(), (Some(now() - chrono::Duration::hours(1)), 1));
    let plan = evaluate(&cfg, &world_with(vec![m1], Vec::new(), runtime));
    assert_eq!(started_units(&plan), vec![("medium-haiku".to_string(), "M1".to_string())]);
}

#[test]
fn py_test_ungrouped_lanes_do_not_exclude_each_other() {
    let lanes = [
        lane_toml("a", "fix", "any", "tiers = [\"t-easy\"]\n"),
        lane_toml("b", "fix", "any", "tiers = [\"t-easy\"]\n"),
    ]
    .concat();
    let cfg = config(&lanes, "");
    let mut e1 = unit("E1", UnitStatus::Queued);
    e1.tier = Some("t-easy".to_string());
    let mut e2 = unit("E2", UnitStatus::Queued);
    e2.tier = Some("t-easy".to_string());

    let plan = evaluate(&cfg, &world(vec![e1, e2]));
    assert_eq!(plan.starts.len(), 2, "{:?}", started_units(&plan));
}

#[test]
fn py_test_real_dispatch_starts_only_one_of_each_group() {
    let cfg = config(&difficulty_lanes(), "");
    let plan = evaluate(&cfg, &world(one_per_tier()));

    assert_eq!(plan.starts.len(), 3, "{:?}", started_units(&plan));
    let mut groups: Vec<String> = plan.starts.iter().map(|s| group_of(&plan, &s.lane)).collect();
    groups.sort();
    assert_eq!(groups, vec!["easy", "hard", "medium"]);
}

/// Python test_lane_groups.py::test_review_retains_group_and_legacy_multiple_holders_drain. Two
/// legacy review holders in one group: the first in lane order drains and may take new work, the
/// second waits. With only the second holding, it may take work.
#[test]
fn py_test_review_retains_group_and_legacy_multiple_holders_drain() {
    let holder = "holds_slot_in_review = true\nmax_open = 0\n";
    let lanes = [
        lane_toml("hard-haiku", "fix", "any", &format!("slot_group = \"hard\"\ntiers = [\"t-hard\"]\n{holder}")),
        lane_toml("hard-deepseek", "fix", "any", &format!("slot_group = \"hard\"\ntiers = [\"t-hard\"]\n{holder}")),
    ]
    .concat();
    let cfg = config(&lanes, "");
    let in_review = |id: &str, lane: &str| {
        let mut u = unit(id, UnitStatus::InQa);
        u.lane = Some(lane.to_string());
        u.tier = Some("t-hard".to_string());
        u
    };
    let queued = |id: &str, lane: &str| {
        let mut u = unit(id, UnitStatus::Queued);
        u.lane = Some(lane.to_string());
        u.tier = Some("t-hard".to_string());
        u
    };

    let both = vec![
        in_review("R1", "hard-haiku"),
        in_review("R2", "hard-deepseek"),
        queued("Q1", "hard-haiku"),
        queued("Q2", "hard-deepseek"),
    ];
    let plan = evaluate(&cfg, &world(both));
    assert_eq!(started_units(&plan), vec![("hard-haiku".to_string(), "Q1".to_string())]);
    let second = refused(&plan, "hard-deepseek", "slot_group");
    assert!(second.reason.contains("held by hard-haiku"), "{}", second.reason);

    let only_second = vec![in_review("R2", "hard-deepseek"), queued("Q2", "hard-deepseek")];
    let plan = evaluate(&cfg, &world(only_second));
    assert_eq!(started_units(&plan), vec![("hard-deepseek".to_string(), "Q2".to_string())]);
}

/// Python test_luna_urgent.py::test_ignores_ordinary_bugs_and_features: an urgent-only lane takes
/// only urgent units.
#[test]
fn py_test_ignores_ordinary_bugs_and_features() {
    let cfg = config(&lane_toml("U", "fix", "any", "tiers = [\"t-easy\"]\nurgent_only = true\n"), "");
    let mut bug = unit("BUG", UnitStatus::Queued);
    bug.kind = UnitKind::Bug;
    bug.tier = Some("t-easy".to_string());
    let mut feature = unit("FEAT", UnitStatus::Queued);
    feature.tier = Some("t-easy".to_string());

    let plan = evaluate(&cfg, &world(vec![bug, feature]));
    assert!(plan.starts.is_empty(), "{:?}", started_units(&plan));
    assert_eq!(result_of(&plan, "U").gate, "queue_has_work_for_tiers");
}

/// The lane's result, which must be a refusal at `gate`.
fn refused<'a>(plan: &'a Plan, lane: &str, gate: &str) -> &'a GateResult {
    let r = result_of(plan, lane);
    assert!(!r.passed, "{lane} should be refused: {}", r.reason);
    assert_eq!(r.gate, gate, "{}", r.reason);
    r
}

// Python: test_workflow.py::test_selector_skips_blocked_job_and_does_other_work. A blocked unit is
// skipped and the next queued unit starts.
#[test]
fn a_blocked_build_unit_is_skipped_and_the_next_queued_unit_starts() {
    let cfg = config(&lane_toml("A", "fix", "any", ""), "");
    let blocked = unit("U1", UnitStatus::BlockedBuild);
    let next = unit("U2", UnitStatus::Queued);

    let plan = evaluate(&cfg, &world(vec![blocked, next]));
    assert_eq!(started_units(&plan), vec![("A".to_string(), "U2".to_string())]);
}

// Python: a review holding its lane slot (test_terra_qa_keeps_its_claude_lane_open). A lane whose
// unit is in QA and that holds its slot in review takes no new work; without the flag it does.
#[test]
fn a_lane_with_holds_slot_in_review_takes_no_new_work_while_its_unit_is_in_qa() {
    let mut in_qa = unit("U1", UnitStatus::InQa);
    in_qa.lane = Some("A".to_string());

    let held = config(&lane_toml("A", "fix", "any", "max_open = 1\nholds_slot_in_review = true\n"), "");
    let plan = evaluate(&held, &world(vec![in_qa.clone(), unit("U2", UnitStatus::Queued)]));
    assert!(started_units(&plan).is_empty(), "{:?}", started_units(&plan));
    let a = result_of(&plan, "A");
    assert!(!a.passed);
    assert_eq!(a.gate, "max_open");
    assert!(a.reason.contains("lane holds 1 of max_open 1: U1"), "{}", a.reason);

    let free = config(&lane_toml("A", "fix", "any", "max_open = 1\n"), "");
    let plan = evaluate(&free, &world(vec![in_qa, unit("U2", UnitStatus::Queued)]));
    assert_eq!(started_units(&plan), vec![("A".to_string(), "U2".to_string())]);
}
