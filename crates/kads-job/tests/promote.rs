//! Promotion by strength (D-106) and the never-down ladder (D-108), on `escalate::escalate`: the
//! function every "this lane could not finish it" path calls (review rounds exhausted, a check that
//! keeps failing, no commit with no retry left, the self-heal budget step).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::engine::evaluate;
use kads_dispatch::world::{Resources, World};
use kads_job::escalate::escalate;
use kads_quota::QuotaView;
use kads_store::{DecisionFilter, Store};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap()
}

const PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"

[[model]]
id = "opencode-go/deepseek-v4.1-flash"
provider = "fakep"
strength = 50.0

[[model]]
id = "claude-sonnet-5-5"
provider = "fakep"
strength = 60.0

[[model]]
id = "mystery"
provider = "fakep"
"#;

const PAIRINGS: &str = r#"
[profile.ds]
model = "opencode-go/deepseek-v4.1-flash"

[profile.sonnet]
model = "claude-sonnet-5-5"

[pairing.deepseek-deepseek]
lead = "ds"
worker = "ds"

[pairing.sonnet-deepseek]
lead = "sonnet"
worker = "ds"
"#;

const TIERS: &str = r#"
[[tier]]
name = "bug-easy"
kind = "bug"

[[tier]]
name = "bug"
kind = "bug"

[[tier]]
name = "bug-hard"
kind = "bug"

[ladder]
feature = ["bug-easy", "bug", "bug-hard", "human"]
bug = ["bug-easy", "bug", "bug-hard", "defer"]
"#;

fn lane(name: &str, runner: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrunner = {runner}\nany_tier = true\nmax_open = 1\n{extra}\n")
}

fn config(lanes: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("pairings.toml".to_string(), PAIRINGS.to_string());
    sources.insert("tiers.toml".to_string(), TIERS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn two_lanes(strong_extra: &str) -> ConfigSet {
    config(
        &[
            lane("duet-ds", "{ pairing = \"deepseek-deepseek\" }", ""),
            lane("duet-sd", "{ pairing = \"sonnet-deepseek\" }", strong_extra),
        ]
        .concat(),
    )
}

/// A bug held by `lane`, two rounds spent on tier `tier`.
fn held(id: &str, lane: &str, tier: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("Unit {id}"), t0());
    u.status = UnitStatus::Reviewing;
    u.tier = Some(tier.to_string());
    u.lane = Some(lane.to_string());
    u.round = 2;
    u
}

fn world(units: Vec<Unit>) -> World {
    World {
        now: t0(),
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

#[test]
fn promotion_sets_the_floor_resets_the_rung_and_records_a_decision() {
    let cfg = two_lanes("");
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&held("U1", "duet-ds", "bug-easy")).unwrap();
    escalate(&cfg, &mut store, "U1", "review REWORK: rounds exhausted (2/2)", t0()).unwrap();

    let u = store.get_unit("U1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.min_strength, Some(50.0));
    assert_eq!(u.rung_round(), 0, "the new rung starts at round 0");
    assert_eq!(u.lane, None);
    assert_eq!(u.tier.as_deref(), Some("bug"), "the tier still steps up for placement");
    assert!(
        u.status_reason.contains("waiting for duet-sd (60), the next rung above 50 (failed on duet-ds at 50)"),
        "{}",
        u.status_reason
    );
    let d = store.decisions(&DecisionFilter { unit: Some("U1".into()), ..Default::default() }).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].role, "promote");
    assert_eq!(d[0].applied["from_lane"], "duet-ds");
    assert_eq!(d[0].applied["from_strength"], json!(50.0));
    assert_eq!(d[0].applied["floor"], json!(50.0));
    assert_eq!(d[0].applied["next_rung"], json!(["duet-sd"]));

    // The same-strength lane no longer takes it; the stronger one does.
    let plan = evaluate(&cfg, &world(vec![u]));
    let starts: Vec<(&str, &str)> = plan.starts.iter().map(|s| (s.lane.as_str(), s.unit.as_str())).collect();
    assert_eq!(starts, vec![("duet-sd", "U1")]);
}

#[test]
fn the_floor_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    let cfg = two_lanes("when = \"false\"");
    {
        let mut store = Store::open(&path).unwrap();
        store.upsert_unit(&held("U1", "duet-ds", "bug-easy")).unwrap();
        escalate(&cfg, &mut store, "U1", "rounds exhausted (2/2)", t0()).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let u = store.get_unit("U1").unwrap().unwrap();
    assert_eq!(u.min_strength, Some(50.0), "the floor is part of the stored unit");
    // The stronger lane is enabled but blocked: the unit waits rather than dropping to duet-ds.
    let plan = evaluate(&cfg, &world(store.list_units().unwrap()));
    assert!(plan.starts.is_empty(), "{:?}", plan.starts);
    let ro = Store::open_read_only(&path).unwrap();
    assert_eq!(ro.get_unit("U1").unwrap().unwrap().min_strength, Some(50.0));
}

#[test]
fn nothing_stronger_in_the_config_goes_to_the_terminal_rung() {
    let cfg = two_lanes("");
    let mut store = Store::open_in_memory().unwrap();
    // Failed on the strongest lane: no enabled lane is above 60.
    store.upsert_unit(&held("U1", "duet-sd", "bug-easy")).unwrap();
    let to = escalate(&cfg, &mut store, "U1", "rounds exhausted (2/2)", t0()).unwrap();
    assert_eq!(to, "defer");
    let u = store.get_unit("U1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Deferred);
    assert!(u.status_reason.contains("no enabled lane is stronger than 60"), "{}", u.status_reason);

    // A feature goes to the human queue.
    let mut f = held("F1", "duet-sd", "bug-easy");
    f.kind = UnitKind::Feature;
    store.upsert_unit(&f).unwrap();
    assert_eq!(escalate(&cfg, &mut store, "F1", "rounds exhausted (2/2)", t0()).unwrap(), "human");
    assert_eq!(store.get_unit("F1").unwrap().unwrap().status, UnitStatus::HumanQueue);
}

/// D-139 (live 2026-11-22: two units failed on the strongest enabled lane and were promoted to wait
/// for three `enabled = false` lanes, for ever). A disabled stronger lane does not count: the unit
/// takes the terminal rung, with no floor.
#[test]
fn a_disabled_stronger_lane_does_not_count_so_the_unit_takes_the_terminal_rung() {
    let cfg = two_lanes("enabled = false");
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&held("U1", "duet-ds", "bug-easy")).unwrap();
    let to = escalate(&cfg, &mut store, "U1", "rounds exhausted (2/2)", t0()).unwrap();
    assert_eq!(to, "defer");
    let u = store.get_unit("U1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Deferred);
    assert_eq!(u.min_strength, None, "no floor that only a disabled lane could clear");
    assert!(u.status_reason.contains("no enabled lane is stronger than 50 (failed on duet-ds at 50)"), "{}", u.status_reason);
    let d = store.decisions(&DecisionFilter { unit: Some("U1".into()), ..Default::default() }).unwrap();
    assert!(d.iter().all(|d| d.role != "promote"), "no promotion recorded: {d:?}");
}

/// A quota-blocked (here: `when` false) but enabled stronger lane still counts: promote, keep the
/// tier even when the next rung is terminal, and name only enabled lanes in the decision.
#[test]
fn a_blocked_but_enabled_stronger_lane_still_counts_so_the_unit_waits_instead_of_ending() {
    let cfg = config(
        &[
            lane("duet-ds", "{ pairing = \"deepseek-deepseek\" }", ""),
            lane("duet-sd", "{ pairing = \"sonnet-deepseek\" }", "when = \"false\""),
            lane("duet-sd-off", "{ pairing = \"sonnet-deepseek\" }", "enabled = false"),
        ]
        .concat(),
    );
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&held("U1", "duet-ds", "bug-hard")).unwrap();
    // bug-hard's next rung is the terminal `defer`, but an enabled stronger lane exists: promote, keep the tier.
    escalate(&cfg, &mut store, "U1", "rounds exhausted (2/2)", t0()).unwrap();
    let u = store.get_unit("U1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.tier.as_deref(), Some("bug-hard"));
    assert_eq!(u.min_strength, Some(50.0));
    let d = store.decisions(&DecisionFilter { unit: Some("U1".into()), ..Default::default() }).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].applied["stronger_lanes"], json!(["duet-sd"]));
}

#[test]
fn a_lane_without_strength_steps_the_ladder_as_before() {
    let cfg = config(&[lane("solo", "{ model = \"mystery\" }", ""), lane("duet-sd", "{ pairing = \"sonnet-deepseek\" }", "")].concat());
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&held("U1", "solo", "bug-easy")).unwrap();
    assert_eq!(escalate(&cfg, &mut store, "U1", "rounds exhausted (2/2)", t0()).unwrap(), "bug");
    assert_eq!(store.get_unit("U1").unwrap().unwrap().min_strength, None);
}

/// D-108 (live: new-p9-390-port and others): a port has no tier of its own, so two failed submit
/// checks "escalated to bug-easy", the bottom of the ladder. A move never goes down the ladder: the
/// port stands on its original's rung.
#[test]
fn a_port_failing_its_checks_twice_never_lands_on_bug_easy() {
    let cfg = config(&lane("port-lane", "{ model = \"mystery\" }", "kind = \"integration\"").replace("kind = \"any\"\n", ""));
    let mut store = Store::open_in_memory().unwrap();
    let mut original = Unit::new("390", UnitKind::Bug, "Original", t0());
    original.status = UnitStatus::PortPending;
    original.tier = Some("bug".to_string());
    store.upsert_unit(&original).unwrap();
    let mut port = Unit::new("390-port", UnitKind::Port, "Port: Original", t0());
    port.status = UnitStatus::Fixing;
    port.lane = Some("port-lane".to_string());
    port.data = json!({"original": "390"});
    store.upsert_unit(&port).unwrap();

    let reason = "the submit check failed again after 1 bounce(s); not sent to review";
    let first = escalate(&cfg, &mut store, "390-port", reason, t0()).unwrap();
    assert_eq!(first, "bug-hard", "one rung above the original's, never bug-easy");
    let mut u = store.get_unit("390-port").unwrap().unwrap();
    u.lane = Some("port-lane".to_string());
    store.upsert_unit(&u).unwrap();
    let second = escalate(&cfg, &mut store, "390-port", reason, t0()).unwrap();
    assert_eq!(second, "defer");
    let u = store.get_unit("390-port").unwrap().unwrap();
    let rungs: Vec<&str> = u.data["escalation_history"].as_array().unwrap().iter().map(|h| h["to"].as_str().unwrap()).collect();
    assert!(!rungs.contains(&"bug-easy"), "{rungs:?}");

    // A port with no original tier and an earlier move: the history keeps it from dropping.
    let mut lost = Unit::new("77-port", UnitKind::Port, "Port", t0());
    lost.lane = Some("port-lane".to_string());
    lost.data = json!({"escalation_history": [{"to": "bug"}]});
    store.upsert_unit(&lost).unwrap();
    assert_eq!(escalate(&cfg, &mut store, "77-port", reason, t0()).unwrap(), "bug-hard");
}
