//! One queue (D-88, `[queue].mode = "single"`) and the `clef` rank term (D-89).
//!
//! In single mode every lane takes the best-ranked unit it can do, whatever its kind; `max_pct`,
//! `urgent_only` and `reserved` are not read; `features_on = false` and a `kinds`-scoped block policy
//! hold units, not lanes. Split mode (the default) is unchanged.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::queue::queue_class;
use kads_dispatch::ranked_candidates;
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use serde_json::json;

const PROVIDERS: &str = "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m1\"\nprovider = \"fakep\"\n";
const TIERS: &str = "[[tier]]\nname = \"t-easy\"\n\n[[tier]]\nname = \"t-hard\"\n";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 18, 12, 0, 0).unwrap()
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

fn lane(name: &str, kind: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nkind = \"{kind}\"\nrunner = {{ model = \"m1\" }}\n{extra}\n")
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

fn ready(id: &str, kind: UnitKind, minutes: i64) -> Unit {
    let mut u = Unit::new(id, kind, format!("title {id}"), now() + Duration::minutes(minutes));
    u.status = UnitStatus::Queued;
    u
}

fn starts(plan: &Plan) -> Vec<(String, String)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect()
}

const SINGLE: &str = "[queue]\nmode = \"single\"\n";

#[test]
fn split_mode_keeps_lanes_to_their_kind() {
    let cfg = config(&lane("feat", "feature", ""), "");
    let w = world(vec![ready("BUG", UnitKind::Bug, 0), ready("FEAT", UnitKind::Feature, 5)]);
    assert_eq!(starts(&evaluate(&cfg, &w)), vec![("feat".to_string(), "FEAT".to_string())]);
}

#[test]
fn single_mode_takes_the_best_ranked_unit_whatever_its_kind() {
    let cfg = config(&lane("feat", "feature", ""), SINGLE);
    let w = world(vec![ready("BUG", UnitKind::Bug, 0), ready("FEAT", UnitKind::Feature, 5)]);
    // Same rank on every term but age: the older bug goes first, on a lane configured for features.
    assert_eq!(starts(&evaluate(&cfg, &w)), vec![("feat".to_string(), "BUG".to_string())]);
}

#[test]
fn single_mode_ignores_max_pct_and_urgent_only_but_keeps_tiers() {
    let lanes = [
        lane("easy", "bug", "tiers = [\"t-easy\"]\nmax_pct = 0.2\nurgent_only = true"),
    ]
    .concat();
    let mut hard = ready("HARD", UnitKind::Bug, 0);
    hard.pct = Some(0.9);
    let mut wrong_tier = ready("TIER", UnitKind::Bug, -5);
    wrong_tier.tier = Some("t-hard".into());
    let split = config(&lanes, "");
    assert!(evaluate(&split, &world(vec![hard.clone(), wrong_tier.clone()])).starts.is_empty());
    let single = config(&lanes, SINGLE);
    // The untiered hard bug is taken; the unit whose tier the lane cannot do still is not.
    assert_eq!(
        starts(&evaluate(&single, &world(vec![hard, wrong_tier]))),
        vec![("easy".to_string(), "HARD".to_string())]
    );
}

#[test]
fn single_mode_turns_a_kind_hold_into_a_unit_hold() {
    let policy = format!(
        "{SINGLE}\n[[policy]]\nname = \"bugs-hold\"\neffect = \"block\"\nblocks = {{ kinds = [\"bug\"] }}\nnote = \"hold\"\n"
    );
    let cfg = config(&lane("any", "feature", ""), &policy);
    let w = world(vec![ready("BUG", UnitKind::Bug, 0), ready("FEAT", UnitKind::Feature, 5)]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![("any".to_string(), "FEAT".to_string())], "the bug hold still holds bugs");
    // With only held units left, the refusal names the hold.
    let plan = evaluate(&cfg, &world(vec![ready("BUG", UnitKind::Bug, 0)]));
    let r = &plan.results[0];
    assert!(!r.passed && r.reason.contains("bugs-hold"), "{}", r.reason);
}

#[test]
fn single_mode_features_off_holds_feature_units_not_lanes() {
    let policy = format!("{SINGLE}\n[global]\nfeatures_on = false\n");
    let cfg = config(&lane("feat", "feature", ""), &policy);
    let w = world(vec![ready("FEAT", UnitKind::Feature, 0), ready("BUG", UnitKind::Bug, 5)]);
    assert_eq!(starts(&evaluate(&cfg, &w)), vec![("feat".to_string(), "BUG".to_string())]);
}

#[test]
fn the_clef_term_orders_by_rank_and_reads_unranked_as_the_default() {
    let policy = format!(
        "{SINGLE}\n[ranking]\nterms = [{{ term = \"urgent\", order = \"desc\" }}, {{ term = \"clef\", order = \"desc\" }}, {{ term = \"age\", order = \"asc\" }}]\n"
    );
    let cfg = config(&lane("l", "any", ""), &policy);
    let mut low = ready("LOW", UnitKind::Bug, 0);
    low.data = json!({ "clef_rank": 0.1 });
    let unranked = ready("NONE", UnitKind::Bug, 1);
    let mut high = ready("HIGH", UnitKind::Feature, 2);
    high.data = json!({ "clef_rank": 0.9 });
    let mut urgent = ready("URG", UnitKind::Bug, 3);
    urgent.urgent = true;
    let w = world(vec![low, unranked, high, urgent]);
    let (cands, _) = ranked_candidates(&cfg, &w, &cfg.lanes.lane[0]);
    let order: Vec<&str> = cands.iter().map(|c| c.unit.as_str()).collect();
    assert_eq!(order, vec!["URG", "HIGH", "NONE", "LOW"]);
}

#[test]
fn queue_classes_break_the_one_queue_down() {
    let cfg = config(&lane("l", "any", ""), SINGLE);
    let mut ci = ready("CI", UnitKind::Bug, 0);
    ci.ci = true;
    let mut sweep = ready("SW", UnitKind::Bug, 0);
    sweep.data = json!({ "intake": { "source": "sweep" } });
    let mut patrol = ready("PA", UnitKind::Bug, 0);
    patrol.data = json!({ "intake": { "source": "patrol" } });
    let classes: Vec<&str> = [ci, sweep, patrol, ready("F", UnitKind::Feature, 0), ready("B", UnitKind::Bug, 0), ready("P", UnitKind::Port, 0)]
        .iter()
        .map(|u| queue_class(&cfg, u))
        .collect();
    assert_eq!(classes, vec!["ci", "sweep", "patrol", "feature", "bug", "port"]);
}
