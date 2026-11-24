//! Ranking (D-48), cheapest-capable lanes and any_tier (D-49), and unlimited caps (D-50).
//!
//! The default ranking must be exactly the D-15 order; a configured `[ranking]` reorders; the
//! deciding terms show only when configured or asked for. Lanes with a `cost_rank` are evaluated
//! cheapest first, and an `any_tier` lane takes the easiest unit past its tier list only inside the
//! `[any_tier]` set. `max_open = 0` means no per-lane cap.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::{GateResult, SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::explain::{rank_text, start_lines};
use kads_dispatch::world::{Resources, World};
use kads_dispatch::ranked_candidates;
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

/// One `[[lane]]` table. `extra` holds further keys of the same table.
fn lane_toml(name: &str, role: &str, kind: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrole = \"{role}\"\nkind = \"{kind}\"\nrunner = {{ model = \"m1\" }}\n{extra}\n")
}

fn unit(id: &str, status: UnitStatus) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = status;
    u
}

fn world(units: Vec<Unit>) -> World {
    world_with(units, Vec::new())
}

fn world_with(units: Vec<Unit>, running: Vec<SessionRecord>) -> World {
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

fn ids(cands: &[kads_dispatch::Candidate]) -> Vec<String> {
    cands.iter().map(|c| c.unit.clone()).collect()
}

/// A ready feature unit with a distinct creation time, so no two units tie on every D-15 term.
fn ready(id: &str, minutes: i64, urgent: bool, priority: i64, pct: Option<f64>) -> Unit {
    let mut u = unit(id, UnitStatus::Queued);
    u.created_at = now() + Duration::minutes(minutes);
    u.urgent = urgent;
    u.priority = priority;
    u.pct = pct;
    u.tier = Some("t-easy".to_string());
    u
}

/// The D-15 order, written out independently of the engine: urgent first, then priority, pct
/// (None is 0.5), then the earlier creation.
fn d15_expected(units: &[Unit]) -> Vec<String> {
    let mut v: Vec<&Unit> = units.iter().collect();
    v.sort_by(|a, b| {
        b.urgent
            .cmp(&a.urgent)
            .then(a.priority.cmp(&b.priority))
            .then(a.pct.unwrap_or(0.5).total_cmp(&b.pct.unwrap_or(0.5)))
            .then(a.created_at.cmp(&b.created_at))
    });
    v.iter().map(|u| u.id.clone()).collect()
}

fn shuffled_fixture() -> Vec<Unit> {
    vec![
        ready("U1", 0, false, 50, Some(0.70)),
        ready("U2", 1, true, 50, Some(0.90)),
        ready("U3", 2, false, 10, None),
        ready("U4", 3, false, 50, Some(0.20)),
        ready("U5", 4, true, 50, Some(0.40)),
        ready("U6", 5, false, 0, Some(0.95)),
        ready("U7", 6, false, 50, None),
        ready("U8", 7, false, 50, Some(0.50)),
        ready("U9", 8, true, 0, Some(0.10)),
        ready("U10", 9, false, 50, Some(0.20)),
        ready("U11", 10, false, 10, Some(0.05)),
        ready("U12", 11, false, 50, Some(0.50)),
    ]
}

#[test]
fn default_ranking_is_the_d15_order_on_a_shuffled_fixture() {
    let units = shuffled_fixture();
    let expected = d15_expected(&units);
    // The input order is not the ranked order: the test would prove nothing otherwise.
    let input: Vec<String> = units.iter().map(|u| u.id.clone()).collect();
    assert_ne!(input, expected);

    let mut reversed = units.clone();
    reversed.reverse();
    let cfg = config(&lane_toml("L", "fix", "feature", ""), "");
    let lane = cfg.lane("L").unwrap();
    let (cands, _) = ranked_candidates(&cfg, &world(reversed.clone()), lane);
    assert_eq!(ids(&cands), expected, "default ranking is the D-15 order");

    let plan = evaluate(&cfg, &world(reversed));
    assert_eq!(started_units(&plan), vec![("L".to_string(), expected[0].clone())]);
}

#[test]
fn an_explicit_ranking_of_the_d15_terms_gives_the_same_order() {
    let units = shuffled_fixture();
    let expected = d15_expected(&units);
    let policy = r#"
[ranking]
terms = [
  { term = "urgent", order = "desc" },
  { term = "priority", order = "asc" },
  { term = "pct", order = "asc" },
  { term = "age", order = "asc" },
]
"#;
    let cfg = config(&lane_toml("L", "fix", "feature", ""), policy);
    let (cands, _) = ranked_candidates(&cfg, &world(units), cfg.lane("L").unwrap());
    assert_eq!(ids(&cands), expected);
}

#[test]
fn a_configured_ranking_reorders_and_the_first_unit_is_taken() {
    let units = shuffled_fixture();
    let policy = r#"
[ranking]
terms = [ { term = "age", order = "desc" } ]
"#;
    let cfg = config(&lane_toml("L", "fix", "feature", ""), policy);
    let (cands, specs) = ranked_candidates(&cfg, &world(units.clone()), cfg.lane("L").unwrap());
    let newest_first: Vec<String> = {
        let mut v = units.clone();
        v.sort_by_key(|u| std::cmp::Reverse(u.created_at));
        v.into_iter().map(|u| u.id).collect()
    };
    assert_eq!(ids(&cands), newest_first);
    assert_eq!(specs.len(), 1);

    let plan = evaluate(&cfg, &world(units));
    assert_eq!(started_units(&plan), vec![("L".to_string(), "U12".to_string())]);
}

#[test]
fn classes_stay_first_under_any_ranking() {
    // U-own is held by the lane (class own-rework); the queued unit is urgent. The own unit still
    // comes first, whatever the ranking says (D-27 classes A, B, C).
    let mut own = unit("OWN", UnitStatus::Rework);
    own.lane = Some("L".to_string());
    own.pct = Some(0.9);
    let mut queued = ready("Q", 0, true, 0, Some(0.01));
    queued.status = UnitStatus::Queued;
    let policy = r#"
[ranking]
terms = [ { term = "urgent", order = "desc" }, { term = "pct", order = "asc" } ]
"#;
    let cfg = config(&lane_toml("L", "fix", "feature", ""), policy);
    let plan = evaluate(&cfg, &world(vec![queued, own]));
    assert_eq!(started_units(&plan), vec![("L".to_string(), "OWN".to_string())]);
}

#[test]
fn deciding_terms_show_only_when_configured_or_asked() {
    let units = vec![ready("A", 0, false, 50, Some(0.2)), ready("B", 1, false, 50, Some(0.6))];
    let plain = config(&lane_toml("L", "fix", "feature", ""), "");
    let w = world(units.clone());
    let plan = evaluate(&plain, &w);
    let start = &plan.starts[0];
    assert!(start_lines(&plain, &w, start, false).is_empty(), "default output has no rank line");

    let asked = start_lines(&plain, &w, start, true);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("rank 1 of 2 in queued"), "{}", asked[0]);
    assert!(asked[0].contains("pct=0.20 (vs 0.60)"), "{}", asked[0]);
    // Only the terms on which B differs from A are named (urgent and priority are equal here).
    let b = rank_text(&plain, &w, "L", "B").expect("B is ranked");
    assert!(b.starts_with("rank 2 of 2 in queued · decided by: pct=0.60 (vs 0.20)"), "{b}");
    assert!(!b.contains("urgent="), "{b}");

    let configured = config(
        &lane_toml("L", "fix", "feature", ""),
        "[ranking]\nterms = [ { term = \"pct\", order = \"asc\" } ]\n",
    );
    let shown = start_lines(&configured, &w, start, false);
    assert_eq!(shown.len(), 1, "configured ranking shows the rank without the flag");
}

// ---- cost_rank (D-49) ----

#[test]
fn lanes_are_evaluated_cheapest_first_and_unranked_lanes_last() {
    let lanes = format!(
        "{}{}{}",
        lane_toml("expensive", "fix", "feature", "cost_rank = 3\n"),
        lane_toml("free", "fix", "feature", "priority = 1\n"),
        lane_toml("cheap", "fix", "feature", "cost_rank = 1\n"),
    );
    let cfg = config(&lanes, "");
    let mut u = ready("U", 0, false, 50, None);
    u.tier = None;
    let plan = evaluate(&cfg, &world(vec![u]));
    let order: Vec<&str> = plan.results.iter().map(|r| r.lane.as_str()).collect();
    assert_eq!(order, vec!["cheap", "expensive", "free"]);
    assert_eq!(started_units(&plan), vec![("cheap".to_string(), "U".to_string())]);
}

// ---- any_tier (D-49) ----

fn two_cheap_lanes(policy: &str) -> ConfigSet {
    let lanes = format!(
        "{}{}",
        lane_toml("cheap", "fix", "feature", "cost_rank = 1\nany_tier = true\ntiers = [\"t-medium\"]\n"),
        lane_toml("pricey", "fix", "feature", "cost_rank = 3\nany_tier = true\ntiers = [\"t-medium\"]\n"),
    );
    config(&lanes, policy)
}

#[test]
fn the_cheapest_capable_lane_takes_the_easiest_unit() {
    let cfg = two_cheap_lanes("");
    let mut easy = ready("EASY", 0, false, 50, Some(0.2));
    easy.tier = Some("t-easy".to_string());
    let mut hard = ready("HARD", 1, false, 50, Some(0.6));
    hard.tier = Some("t-hard".to_string());

    let w = world(vec![hard, easy]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(
        started_units(&plan),
        vec![("cheap".to_string(), "EASY".to_string()), ("pricey".to_string(), "HARD".to_string())]
    );
    let note = start_lines(&cfg, &w, &plan.starts[0], false);
    assert_eq!(
        note,
        vec!["  lane cheap (cost_rank 1, any_tier) took EASY (tier t-easy, not in lane tiers: any_tier)".to_string()]
    );
    assert_eq!(
        start_lines(&cfg, &w, &plan.starts[1], false),
        vec!["  lane pricey (cost_rank 3, any_tier) took HARD (tier t-hard, not in lane tiers: any_tier)".to_string()]
    );
}

#[test]
fn a_unit_outside_the_any_tier_set_is_still_tier_filtered() {
    // Only t-easy is in the set, so the t-hard unit keeps the lane's own tier filter.
    let cfg = two_cheap_lanes("[any_tier]\ntiers = [\"t-easy\"]\n");
    let mut hard = ready("HARD", 0, false, 50, Some(0.6));
    hard.tier = Some("t-hard".to_string());
    let plan = evaluate(&cfg, &world(vec![hard]));
    assert!(plan.starts.is_empty());
    let r = result_of(&plan, "cheap");
    assert_eq!(r.gate, "queue_has_work_for_tiers");
    assert!(r.reason.contains("0 match tiers [t-medium]"), "{}", r.reason);
}

#[test]
fn any_tier_does_not_admit_a_kind_the_lane_refuses() {
    let lanes = lane_toml("bugs", "fix", "bug", "any_tier = true\ntiers = [\"t-medium\"]\n");
    let cfg = config(&lanes, "");
    let mut feature = ready("F", 0, false, 50, Some(0.2));
    feature.tier = Some("t-easy".to_string());
    let plan = evaluate(&cfg, &world(vec![feature]));
    assert!(plan.starts.is_empty());
}

// ---- max_open = 0 (D-50) ----

#[test]
fn max_open_zero_is_unlimited_and_one_is_a_cap() {
    let running = vec![session(1, "X", "L")];
    let queued = vec![ready("Q", 0, false, 50, None)];

    let capped = config(&lane_toml("L", "fix", "feature", "max_open = 1\n"), "");
    let plan = evaluate(&capped, &world_with(queued.clone(), running.clone()));
    assert!(plan.starts.is_empty());
    assert_eq!(result_of(&plan, "L").gate, "max_open");

    let unlimited = config(&lane_toml("L", "fix", "feature", "max_open = 0\n"), "");
    let plan = evaluate(&unlimited, &world_with(queued, running));
    assert_eq!(started_units(&plan), vec![("L".to_string(), "Q".to_string())]);
}

// ---- tier_rank reads the ladder of the unit's kind (tiers.toml [ladder]) ----

#[test]
fn tier_rank_follows_the_feature_ladder_and_unknown_tiers_rank_last() {
    let tiers = format!("{TIERS}\n[ladder]\nfeature = [\"t-hard\", \"t-easy\"]\nbug = []\ndoctor = []\n");
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("tiers.toml".to_string(), tiers);
    sources.insert("lanes.toml".to_string(), lane_toml("L", "fix", "feature", ""));
    sources.insert("policy.toml".to_string(), "[ranking]\nterms = [ { term = \"tier_rank\", order = \"asc\" } ]\n".to_string());
    let cfg = from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));

    // Input order is the reverse of the ladder, and one unit has no rung at all.
    let mut easy = ready("EASY", 0, false, 50, None);
    easy.tier = Some("t-easy".to_string());
    let mut hard = ready("HARD", 1, false, 50, None);
    hard.tier = Some("t-hard".to_string());
    let mut none = ready("NONE", 2, false, 50, None);
    none.tier = Some("t-medium".to_string());
    let (cands, _) = ranked_candidates(&cfg, &world(vec![easy, none, hard]), cfg.lane("L").unwrap());
    assert_eq!(ids(&cands), vec!["HARD", "EASY", "NONE"]);
    assert_eq!(cands[2].keyed.shown[0], "unranked");
}
