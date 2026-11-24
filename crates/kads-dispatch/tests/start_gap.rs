//! D-154: the `start_gap` gate. Two sessions on the same provider never start within the provider's
//! gap (`[[provider]].start_gap_s`, else `[global].provider_start_gap_s`; 0 is off), counting starts
//! planned earlier in the same tick, running and in-flight sessions, recent session rows and each
//! lane's `last_dispatch`.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::{GateResult, SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{RecentStart, Resources, World};
use kads_dispatch::{clears_text_at, render_why};
use kads_quota::QuotaView;

/// `op` serves glm-m and ds-m (one provider, two models, as opencode-go serves GLM and DeepSeek);
/// `op2` serves third-m. `op2_extra` is appended to op2's provider table.
fn providers(op_extra: &str) -> String {
    format!(
        r#"
[[provider]]
name = "op"
adapter = "opencode"
{op_extra}

[[provider]]
name = "op2"
adapter = "opencode"

[[model]]
id = "glm-m"
provider = "op"
family = "glm"

[[model]]
id = "ds-m"
provider = "op"
family = "deepseek"

[[model]]
id = "third-m"
provider = "op2"
family = "third"
"#
    )
}

fn lane(name: &str, model: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrole = \"fix\"\nkind = \"any\"\nrunner = {{ model = \"{model}\" }}\n\n")
}

fn config(lanes: &str, policy: &str, op_extra: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), providers(op_extra));
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn gap(seconds: u64) -> String {
    format!("[global]\nprovider_start_gap_s = {seconds}\n")
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 24, 9, 7, 10).unwrap()
}

fn units(n: usize) -> Vec<Unit> {
    (1..=n)
        .map(|i| {
            let mut u = Unit::new(format!("U{i}"), UnitKind::Bug, format!("bug {i}"), now() - Duration::hours(1));
            u.status = UnitStatus::Queued;
            u
        })
        .collect()
}

fn world(units: Vec<Unit>) -> World {
    World {
        now: now(),
        units: units.into(),
        running: Vec::new(),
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

fn started(plan: &Plan) -> Vec<String> {
    plan.starts.iter().map(|s| s.lane.clone()).collect()
}

fn result_of<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

fn refused_by_gap(plan: &Plan, lane: &str) -> GateResult {
    let r = result_of(plan, lane).clone();
    assert!(!r.passed, "lane {lane} should be refused, got: {}", r.reason);
    assert_eq!(r.gate, "start_gap", "lane {lane} refused at the wrong gate: {}", r.reason);
    r
}

#[test]
fn two_lanes_on_one_provider_in_one_tick_start_only_one() {
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), &gap(30), "");
    let plan = evaluate(&cfg, &world(units(2)));
    assert_eq!(plan.starts.len(), 1, "one start per provider per gap: {:?}", started(&plan));
    let first = plan.starts[0].clone();
    let other = if first.lane == "glm-qa" { "ds-fix" } else { "glm-qa" };
    let r = refused_by_gap(&plan, other);
    assert_eq!(r.until, Some(now() + Duration::seconds(30)));
    assert_eq!(
        r.reason,
        format!(
            "provider op started {} (lane {}) 0s ago; next start allowed in 30s (policy.toml [global].provider_start_gap_s = 30)",
            first.unit, first.lane
        )
    );
    assert_eq!(r.evidence["provider"], "op");
    assert_eq!(r.fix_hint, "policy.toml [global].provider_start_gap_s = 30");
}

#[test]
fn the_second_lane_starts_once_the_gap_has_passed() {
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), &gap(30), "");
    let mut w = world(units(2));
    // The previous tick started U1 on glm-qa 12 s ago; its session row is already written.
    w.units[0].status = UnitStatus::Fixing;
    w.units[0].lane = Some("glm-qa".into());
    w.recent_starts = vec![RecentStart { lane: "glm-qa".into(), unit: "U1".into(), model: "glm-m".into(), started: now() - Duration::seconds(12) }];
    let plan = evaluate(&cfg, &w);
    assert!(plan.starts.is_empty(), "{:?}", started(&plan));
    let r = refused_by_gap(&plan, "ds-fix");
    assert!(r.reason.starts_with("provider op started U1 (lane glm-qa) 12s ago; next start allowed in 18s"), "{}", r.reason);
    assert_eq!(clears_text_at(&r, now()), format!("clears at {} (in 18s)", kads_core::timeutil::fmt_local(now() + Duration::seconds(18))));

    // 30 s after that start, the gap has passed: the next start on op goes ahead (one, the gap
    // then holds the other lane again).
    w.now = now() + Duration::seconds(18);
    let plan = evaluate(&cfg, &w);
    assert_eq!(plan.starts.len(), 1, "{:?}", started(&plan));
    assert_eq!(plan.starts[0].unit, "U2");
}

#[test]
fn a_restart_keeps_the_gap_through_last_dispatch_and_in_flight_starts() {
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), &gap(30), "");
    // A fresh supervisor: no session row yet, only the lane's last dispatch from the old one.
    let mut w = world(units(1));
    w.lane_runtime.insert("glm-qa".into(), (Some(now() - Duration::seconds(5)), 7));
    let plan = evaluate(&cfg, &w);
    assert!(plan.starts.is_empty(), "{:?}", started(&plan));
    let r = refused_by_gap(&plan, "ds-fix");
    assert!(r.reason.starts_with("provider op started a session on lane glm-qa 5s ago; next start allowed in 25s"), "{}", r.reason);

    // An in-flight start the old supervisor published (a running record, no session row yet).
    let mut w = world(units(1));
    w.running = vec![SessionRecord {
        id: 0,
        unit: "U7".into(),
        lane: "glm-qa".into(),
        role: LaneRole::Fix,
        purpose: "implementation".into(),
        account: None,
        model: "glm-m".into(),
        adapter: "opencode".into(),
        started: now() - Duration::seconds(3),
        finished: None,
        state: "running".into(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: None,
        detail: String::new(),
    }];
    let plan = evaluate(&cfg, &w);
    assert!(plan.starts.is_empty(), "{:?}", started(&plan));
    let r = refused_by_gap(&plan, "ds-fix");
    assert!(r.reason.starts_with("provider op started U7 (lane glm-qa) 3s ago; next start allowed in 27s"), "{}", r.reason);

    // A last dispatch older than the gap holds nothing.
    let mut w = world(units(1));
    w.lane_runtime.insert("glm-qa".into(), (Some(now() - Duration::seconds(31)), 7));
    assert_eq!(evaluate(&cfg, &w).starts.len(), 1);
}

#[test]
fn lanes_on_different_providers_both_start() {
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("third", "third-m")), &gap(30), "");
    let plan = evaluate(&cfg, &world(units(2)));
    let mut lanes = started(&plan);
    lanes.sort();
    assert_eq!(lanes, vec!["glm-qa".to_string(), "third".to_string()]);
}

#[test]
fn gap_zero_keeps_the_old_behaviour() {
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), "", "");
    assert_eq!(cfg.policy.global.provider_start_gap_s, 0, "off by default");
    let plan = evaluate(&cfg, &world(units(2)));
    assert_eq!(plan.starts.len(), 2, "both start in one tick, as before: {:?}", started(&plan));
}

#[test]
fn a_provider_override_wins_over_the_global_gap() {
    // op turns the gap off for itself although the global gap is 30 s.
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), &gap(30), "start_gap_s = 0\n");
    assert_eq!(evaluate(&cfg, &world(units(2))).starts.len(), 2);

    // op sets 60 s with no global gap: a start 40 s ago still holds the next one.
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), "", "start_gap_s = 60\n");
    let mut w = world(units(1));
    w.recent_starts = vec![RecentStart { lane: "old".into(), unit: "U9".into(), model: "glm-m".into(), started: now() - Duration::seconds(40) }];
    let plan = evaluate(&cfg, &w);
    assert!(plan.starts.is_empty(), "{:?}", started(&plan));
    let r = refused_by_gap(&plan, "glm-qa");
    assert!(r.reason.ends_with("next start allowed in 20s (providers.toml [[provider]] 'op' start_gap_s = 60)"), "{}", r.reason);
}

#[test]
fn why_names_the_provider_the_last_start_and_when_the_next_is_allowed() {
    let cfg = config(&(lane("glm-qa", "glm-m") + &lane("ds-fix", "ds-m")), &gap(30), "");
    let w = world(units(2));
    let plan = evaluate(&cfg, &w);
    let first = plan.starts[0].clone();
    let other = if first.lane == "glm-qa" { "ds-fix" } else { "glm-qa" };
    let text = render_why(&cfg, &w, &plan, Some(other), false);
    assert!(text.contains("start_gap"), "{text}");
    assert!(
        text.contains(&format!("provider op started {} (lane {}) 0s ago; next start allowed in 30s", first.unit, first.lane)),
        "{text}"
    );
}
