//! Difficulty bands (D-95): which band a unit and a lane belong to, how the global slots are shared
//! (one running session per band when every band has work, a band with nothing to start lending its
//! slot nearest-band first), and the one way a harder band's lane may take an easier band's unit.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::{SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const PROVIDERS: &str = "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m1\"\nprovider = \"fakep\"\n";

const POLICY: &str = r#"
[global]
max_concurrent = 3

[queue]
mode = "single"

[bands]
default = "medium"
takeover_after = "30m"

[[band]]
name = "bottom"
below = 0.35
tiers = ["haiku-max"]

[[band]]
name = "medium"
below = 0.65
kinds = ["port"]

[[band]]
name = "top"
tiers = ["opus-xhigh"]
kinds = ["ci"]
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 18, 12, 0, 0).unwrap()
}

fn lane(name: &str, band: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrunner = {{ model = \"m1\" }}\nband = \"{band}\"\nmax_open = 1\ncost_rank = 1\n{extra}\n")
}

/// bottom: low; medium: mid-a, mid-b; top: top-a, top-b.
fn lanes(extra: &[(&str, &str)]) -> String {
    let x = |n: &str| extra.iter().find(|(k, _)| *k == n).map_or("", |(_, v)| *v);
    [
        lane("low", "bottom", x("low")),
        lane("mid-a", "medium", x("mid-a")),
        lane("mid-b", "medium", x("mid-b")),
        lane("top-a", "top", x("top-a")),
        lane("top-b", "top", x("top-b")),
    ]
    .concat()
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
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

/// A queued bug of difficulty `pct`, older the smaller `n` is.
fn bug(id: &str, pct: f64, n: i64) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() + Duration::minutes(n));
    u.status = UnitStatus::Queued;
    u.pct = Some(pct);
    u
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

/// The lanes that start, in order, as a sorted list of lane names.
fn started(plan: &Plan) -> Vec<String> {
    let mut v: Vec<String> = plan.starts.iter().map(|s| s.lane.clone()).collect();
    v.sort();
    v
}

fn band_of_lane(plan: &Plan, lane_name: &str) -> String {
    plan.starts.iter().find(|s| s.lane == lane_name).map(|s| s.unit.clone()).unwrap_or_default()
}

/// Two units in each band.
fn full_queue() -> Vec<Unit> {
    vec![
        bug("L1", 0.1, 1),
        bug("L2", 0.2, 2),
        bug("M1", 0.5, 3),
        bug("M2", 0.6, 4),
        bug("T1", 0.9, 5),
        bug("T2", 0.95, 6),
    ]
}

fn without(units: Vec<Unit>, prefix: char) -> Vec<Unit> {
    units.into_iter().filter(|u| !u.id.starts_with(prefix)).collect()
}

fn cfg(extra: &[(&str, &str)]) -> ConfigSet {
    config(&lanes(extra), POLICY)
}

#[test]
fn units_land_in_the_band_of_their_difficulty_tier_or_kind() {
    let c = cfg(&[]);
    let mut by_tier = bug("A", 0.1, 0);
    by_tier.tier = Some("opus-xhigh".into());
    let mut ci = bug("B", 0.1, 0);
    ci.ci = true;
    let mut port = bug("C", 0.9, 0);
    port.kind = UnitKind::Port;
    let mut none = bug("D", 0.1, 0);
    none.pct = None;
    let band = |u: &Unit| c.policy.band[c.unit_band(u).unwrap().0].name.clone();
    assert_eq!(band(&bug("e", 0.0, 0)), "bottom");
    assert_eq!(band(&bug("e", 0.3499, 0)), "bottom");
    assert_eq!(band(&bug("e", 0.35, 0)), "medium");
    assert_eq!(band(&bug("e", 0.65, 0)), "top");
    assert_eq!(band(&bug("e", 1.0, 0)), "top");
    assert_eq!(band(&by_tier), "top", "a tier beats the difficulty");
    assert_eq!(band(&ci), "top", "a CI unit is top");
    assert_eq!(band(&port), "medium", "a port is medium whatever its difficulty");
    assert_eq!(band(&none), "medium", "no signal: the default band");
}

#[test]
fn every_band_with_work_starts_one_session() {
    let plan = evaluate(&cfg(&[]), &world(full_queue()));
    let s = started(&plan);
    assert_eq!(s.len(), 3, "{s:?}");
    assert!(s.contains(&"low".to_string()));
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 1);
    assert_eq!(s.iter().filter(|l| l.starts_with("top")).count(), 1);
    assert!(band_of_lane(&plan, "low").starts_with('L'));
}

#[test]
fn no_easy_work_gives_two_medium_and_one_top() {
    let plan = evaluate(&cfg(&[]), &world(without(full_queue(), 'L')));
    let s = started(&plan);
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 2, "{s:?}");
    assert_eq!(s.iter().filter(|l| l.starts_with("top")).count(), 1, "{s:?}");
    // P0-2 (D-137): the bottom lane is explained by its real cause, no work of its band; the slot it
    // lent shows on the medium lane that borrowed it.
    let low = plan.results.iter().find(|r| r.lane == "low").unwrap();
    assert_eq!(low.gate, "queue_has_work_for_tiers", "{}", low.reason);
    let ledgers: Vec<String> = plan
        .results
        .iter()
        .filter(|r| r.passed && r.lane.starts_with("mid"))
        .filter_map(|r| r.evidence["band"]["ledger"].as_str().map(str::to_string))
        .collect();
    assert!(ledgers.iter().any(|l| l.contains("borrowed 1 from bottom")), "{ledgers:?}");
}

#[test]
fn no_medium_work_gives_two_top_and_one_easy() {
    let plan = evaluate(&cfg(&[]), &world(without(full_queue(), 'M')));
    let s = started(&plan);
    assert_eq!(s.iter().filter(|l| l.starts_with("top")).count(), 2, "{s:?}");
    assert!(s.contains(&"low".to_string()));
}

#[test]
fn no_top_work_gives_two_medium_and_one_easy() {
    let plan = evaluate(&cfg(&[]), &world(without(full_queue(), 'T')));
    let s = started(&plan);
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 2, "{s:?}");
    assert!(s.contains(&"low".to_string()));
}

#[test]
fn a_band_whose_lanes_cannot_start_lends_its_slot() {
    // Both top lanes need more RAM than the box has: the band has work and cannot start it.
    let extra = [("top-a", "needs = { ram_gb = 900.0 }"), ("top-b", "needs = { ram_gb = 900.0 }")];
    let plan = evaluate(&cfg(&extra), &world(full_queue()));
    let s = started(&plan);
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 2, "{s:?}");
    assert!(s.contains(&"low".to_string()));
    assert!(!s.iter().any(|l| l.starts_with("top")));
}

#[test]
fn a_lent_slot_returns_without_stopping_anything() {
    // Two medium sessions and a top one run (the global cap, 3). Easy work has come back: easy gets
    // no slot yet, and medium may not start a third. Nothing running is touched.
    let mut w = world(full_queue());
    w.running = vec![session(1, "x1", "mid-a"), session(2, "x2", "mid-b"), session(3, "x3", "top-a")];
    let plan = evaluate(&cfg(&[]), &w);
    assert!(plan.starts.is_empty(), "{:?}", plan.starts);
    // One medium session finishes: the freed slot is easy's share, not medium's second.
    w.running = vec![session(1, "x1", "mid-a"), session(3, "x3", "top-a")];
    let plan = evaluate(&cfg(&[]), &w);
    assert_eq!(started(&plan), vec!["low".to_string()]);
    assert_eq!(plan.starts.len(), 1, "medium may not start a second session while easy is owed its share");
}

#[test]
fn a_band_that_still_runs_something_keeps_that_much() {
    // Easy runs one session and has no more work; its share is used, so nothing is lent from it.
    let mut w = world(without(full_queue(), 'L'));
    w.running = vec![session(1, "x1", "low")];
    let plan = evaluate(&cfg(&[]), &w);
    // global cap 3: one running, two free; medium and top get one each
    let s = started(&plan);
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 1, "{s:?}");
    assert_eq!(s.iter().filter(|l| l.starts_with("top")).count(), 1, "{s:?}");
}

#[test]
fn a_lane_never_takes_a_harder_bands_unit() {
    // Only top work: the easy lane has nothing it may take.
    let plan = evaluate(&cfg(&[]), &world(without(without(full_queue(), 'L'), 'M')));
    assert!(!started(&plan).contains(&"low".to_string()));
    assert_eq!(started(&plan).len(), 2, "two top lanes, the third slot has nothing it may start");
}

/// The easy lane cannot start (RAM) while easy work waits; it last started `ago_min` minutes ago.
fn stuck_easy(ago_min: i64) -> Plan {
    let c = cfg(&[("low", "needs = { ram_gb = 900.0 }")]);
    let mut w = world(vec![bug("L1", 0.1, 1), bug("T1", 0.9, 2)]);
    w.lane_runtime.insert("low".into(), (Some(now() - Duration::minutes(ago_min)), 4));
    evaluate(&c, &w)
}

#[test]
fn a_harder_lane_takes_easy_work_only_after_the_wait() {
    let early = stuck_easy(10);
    assert_eq!(started(&early).len(), 1, "{:?}", early.starts);
    assert_eq!(early.starts[0].unit, "T1");
    // The top band has two lanes; after the wait the second takes the easy unit.
    let late = stuck_easy(31);
    let units: Vec<&str> = late.starts.iter().map(|s| s.unit.as_str()).collect();
    assert!(units.contains(&"T1") && units.contains(&"L1"), "{units:?}");
}

#[test]
fn takeover_is_a_config_switch() {
    let policy = POLICY.replace("takeover_after = \"30m\"\n", "");
    let c = config(&lanes(&[("low", "needs = { ram_gb = 900.0 }")]), &policy);
    let mut w = world(vec![bug("L1", 0.1, 1), bug("T1", 0.9, 2)]);
    w.lane_runtime.insert("low".into(), (Some(now() - Duration::hours(5)), 4));
    let plan = evaluate(&c, &w);
    assert_eq!(plan.starts.len(), 1);
    assert_eq!(plan.starts[0].unit, "T1");
}

#[test]
fn no_bands_means_no_change() {
    let c = config(&lane("solo", "bottom", "").replace("band = \"bottom\"\n", ""), "[queue]\nmode = \"single\"\n");
    let plan = evaluate(&c, &world(full_queue()));
    assert_eq!(started(&plan), vec!["solo".to_string()]);
}

#[test]
fn the_start_carries_its_band() {
    let plan = evaluate(&cfg(&[]), &world(full_queue()));
    let s = plan.starts.iter().find(|s| s.lane == "low").unwrap();
    let r = plan.results.iter().find(|r| r.lane == s.lane).unwrap();
    assert_eq!(r.evidence["band"]["band"], "bottom");
    assert_eq!(r.evidence["band"]["unit_band"], "bottom");
}

/// The live band layout (policy.toml 2026-11-22): every port in the bottom band, CI work top, a
/// banded `kind = "ci"` lane outside the band slots, and the live ranking (ci first).
const LIVE_LIKE: &str = r#"
[global]
max_concurrent = 4

[queue]
mode = "single"

[ranking]
terms = [
  { term = "ci", order = "desc" },
  { term = "urgent", order = "desc" },
  { term = "priority", order = "asc" },
  { term = "age", order = "asc" },
]

[bands]
default = "bottom"

[[band]]
name = "bottom"
below = 1.01
kinds = ["port"]

[[band]]
name = "medium"
below = 1.02

[[band]]
name = "top"
tiers = ["ci-urgent"]
kinds = ["ci"]
"#;

/// A port of a CI regression as `queue_port` writes it since D-151: ci, urgent and priority 0 from
/// its parent, no tier (53 of the 54 live CI parents had none). Newer than every other unit.
fn ci_port(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Port, format!("Port: {id}"), now() + Duration::hours(1));
    u.status = UnitStatus::Queued;
    u.ci = true;
    u.urgent = true;
    u.priority = 0;
    u
}

/// D-151: a CI unit is in the band that names `ci` even when an earlier band names its unit kind, so
/// a CI fix's port is top (with the CI work) and an ordinary port stays where its kind puts it.
#[test]
fn a_ci_port_is_in_the_ci_band_and_a_plain_port_keeps_its_kind_band() {
    let c = config(&lanes(&[]), LIVE_LIKE);
    let band = |u: &Unit| {
        let (i, by) = c.unit_band(u).unwrap();
        (c.policy.band[i].name.clone(), by.as_str())
    };
    let mut plain = bug("P", 0.9, 0);
    plain.kind = UnitKind::Port;
    assert_eq!(band(&ci_port("C-port")), ("top".to_string(), "kind"));
    assert_eq!(band(&plain), ("bottom".to_string(), "kind"));
    // The test POLICY (port medium, ci top) agrees.
    let t = cfg(&[]);
    assert_eq!(t.policy.band[t.unit_band(&ci_port("C-port")).unwrap().0].name, "top");
}

/// D-151: the CI lane (`kind = "ci"`, top band, band_exempt, as solo-ci-opus) takes a CI port at
/// once, ahead of an older ordinary unit; the bottom lane keeps the ordinary work and a plain port.
#[test]
fn the_ci_lane_takes_a_ci_port_before_older_work() {
    let lanes = [
        lane("low", "bottom", ""),
        lane("ci", "top", "kind = \"ci\"\ntiers = [\"ci-urgent\"]\nflags = [\"band_exempt\"]\npriority = 10"),
        lane("top-a", "top", ""),
    ]
    .concat();
    let c = config(&lanes, LIVE_LIKE);
    let mut plain = bug("P-port", 0.1, -20);
    plain.kind = UnitKind::Port;
    let mut older_top = bug("T-old", 0.1, -30);
    older_top.tier = Some("ci-urgent".into());
    let plan = evaluate(&c, &world(vec![bug("L-old", 0.1, -60), plain, older_top, ci_port("ci-x-port")]));
    let took = |l: &str| plan.starts.iter().find(|s| s.lane == l).map(|s| s.unit.clone());
    assert_eq!(took("ci").as_deref(), Some("ci-x-port"), "{:?}", plan.starts);
    assert_ne!(took("low").as_deref(), Some("ci-x-port"));

    // A top lane that also sees an older top unit still takes the CI port first.
    let c = config(&lane("top-a", "top", ""), LIVE_LIKE);
    let mut older_top = bug("T-old", 0.1, -30);
    older_top.tier = Some("ci-urgent".into());
    let plan = evaluate(&c, &world(vec![older_top, ci_port("ci-x-port")]));
    assert_eq!(plan.starts.first().map(|s| s.unit.as_str()), Some("ci-x-port"), "{:?}", plan.starts);
}
