//! Strength floors (D-106) and independent review (D-107) in the dispatcher: a promoted unit goes
//! only to a strictly stronger lane, whatever `any_tier`, bands or takeover say, and a unit in QA is
//! never reviewed by a model family that fixed it.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::explain::render_unit;
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use serde_json::json;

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
id = "claude-opus-5-5"
provider = "fakep"
strength = 65.0
strength_by_effort = { xhigh = 70.0 }

[[model]]
id = "gpt-6-luna"
provider = "fakep"

[[model]]
id = "mystery"
provider = "fakep"
"#;

const PAIRINGS: &str = r#"
[profile.ds]
model = "opencode-go/deepseek-v4.1-flash"

[profile.sonnet]
model = "claude-sonnet-5-5"

[profile.opus]
model = "claude-opus-5-5"

[pairing.deepseek-deepseek]
lead = "ds"
worker = "ds"

[pairing.sonnet-deepseek]
lead = "sonnet"
worker = "ds"

[pairing.opus-deepseek]
lead = "opus"
worker = "ds"
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap()
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("pairings.toml".to_string(), PAIRINGS.to_string());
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
    }
}

fn starts(plan: &Plan) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect();
    v.sort();
    v
}

/// A fix lane of kind any, taking every tier (`any_tier`).
fn fix_lane(name: &str, runner: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrunner = {runner}\nany_tier = true\nmax_open = 1\ncost_rank = 1\n{extra}\n")
}

fn review_lane(name: &str, model: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrole = \"review\"\nrunner = {{ model = \"{model}\" }}\nmax_open = 1\n{extra}\n")
}

/// A queued bug promoted off `lane` at `floor` (as escalate.rs leaves it).
fn promoted(id: &str, lane: &str, floor: f64) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - Duration::hours(1));
    u.status = UnitStatus::Queued;
    u.tier = Some("bug".to_string());
    u.min_strength = Some(floor);
    u.data = json!({"promotions": [{"from_lane": lane, "from_strength": floor, "floor": floor}]});
    u
}

fn plain(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - Duration::hours(1));
    u.status = UnitStatus::Queued;
    u
}

const POLICY: &str = "[global]\nmax_concurrent = 6\n";

#[test]
fn lane_strength_is_the_stronger_side_or_the_override() {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("sd", "{ pairing = \"sonnet-deepseek\" }", ""),
        fix_lane("opus-x", "{ model = \"claude-opus-5-5\", effort = \"xhigh\" }", ""),
        fix_lane("opus-m", "{ model = \"claude-opus-5-5\", effort = \"medium\" }", ""),
        fix_lane("unknown", "{ model = \"mystery\" }", ""),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let s = |n: &str| cfg.lane_strength(cfg.lane(n).unwrap());
    assert_eq!(s("ds"), Some(50.0));
    assert_eq!(s("sd"), Some(60.0), "a pairing is as strong as its stronger side");
    assert_eq!(s("opus-x"), Some(70.0), "per-effort strength");
    assert_eq!(s("opus-m"), Some(65.0), "an effort not listed falls back to the plain strength");
    assert_eq!(s("unknown"), None);
}

#[test]
fn a_floor_blocks_equal_and_weaker_lanes_even_with_any_tier() {
    // Both weak lanes take every tier (any_tier); only the stronger lane may take the promoted unit.
    let lanes = [
        fix_lane("ds-a", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("ds-b", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("unknown", "{ model = \"mystery\" }", ""),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let plan = evaluate(&cfg, &world(vec![promoted("P1", "ds-a", 50.0), plain("Q1")]));
    let s = starts(&plan);
    assert!(s.iter().all(|(_, u)| u != "P1"), "an equal or unknown-strength lane took a promoted unit: {s:?}");
    // The un-promoted unit is still taken (by some lane, unknown strength included).
    assert!(s.iter().any(|(_, u)| u == "Q1"), "{s:?}");

    let stronger = [lanes.clone(), fix_lane("sd", "{ pairing = \"sonnet-deepseek\" }", "")].concat();
    let cfg = config(&stronger, POLICY);
    let plan = evaluate(&cfg, &world(vec![promoted("P1", "ds-a", 50.0)]));
    assert_eq!(starts(&plan), vec![("sd".to_string(), "P1".to_string())]);

    // A floor of 60 needs more than the 60 lane: strictly greater.
    let plan = evaluate(&cfg, &world(vec![promoted("P2", "sd", 60.0)]));
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
}

#[test]
fn bands_lending_and_takeover_do_not_bypass_the_floor() {
    let policy = r#"
[global]
max_concurrent = 4

[queue]
mode = "single"

[bands]
default = "bottom"
takeover_after = "1m"
lend = true

[[band]]
name = "bottom"
below = 0.5

[[band]]
name = "top"
"#;
    let lanes = [
        fix_lane("low", "{ pairing = \"deepseek-deepseek\" }", "band = \"bottom\""),
        fix_lane("high", "{ pairing = \"deepseek-deepseek\" }", "band = \"top\""),
    ]
    .concat();
    let cfg = config(&lanes, policy);
    let mut u = promoted("P1", "low", 50.0);
    u.pct = Some(0.1);
    u.status_since = now() - Duration::hours(5);
    let plan = evaluate(&cfg, &world(vec![u]));
    assert!(starts(&plan).is_empty(), "a band lane of equal strength took a promoted unit: {:?}", starts(&plan));
}

#[test]
fn a_promoted_unit_waits_when_the_stronger_lane_is_disabled_and_why_says_so() {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("od", "{ pairing = \"opus-deepseek\" }", "enabled = false"),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let w = world(vec![promoted("P1", "ds", 50.0)]);
    let plan = evaluate(&cfg, &w);
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
    let text = render_unit(&cfg, &w, &plan, "P1");
    assert!(text.contains("waiting for a lane stronger than 50 (failed on ds at 50)"), "{text}");
    assert!(text.contains("strength floor"), "{text}");
}

#[test]
fn a_promoted_unit_waits_when_the_stronger_lane_is_quota_blocked() {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("od", "{ pairing = \"opus-deepseek\" }", "when = \"false\""),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let w = world(vec![promoted("P1", "ds", 50.0)]);
    let plan = evaluate(&cfg, &w);
    assert!(starts(&plan).is_empty(), "the weaker lane must not take it while the stronger is blocked: {:?}", starts(&plan));
    let text = render_unit(&cfg, &w, &plan, "P1");
    assert!(text.contains("waiting for a lane stronger than 50"), "{text}");
}

/// D-139: promotion counts only enabled work lanes above the floor. A quota-blocked (`when` false)
/// enabled lane counts; a disabled one, an equal one and a review lane do not.
#[test]
fn stronger_lanes_are_enabled_work_lanes_above_the_floor_blocked_or_not() {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("sd-off", "{ pairing = \"sonnet-deepseek\" }", "enabled = false"),
        fix_lane("od-blocked", "{ pairing = \"opus-deepseek\" }", "when = \"false\""),
        fix_lane("opus-x", "{ model = \"claude-opus-5-5\", effort = \"xhigh\" }", ""),
        review_lane("rev", "claude-opus-5-5", ""),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let u = plain("U1");
    let names = |floor: f64| -> Vec<String> {
        kads_dispatch::strength::stronger_lanes(&cfg, &u, floor).iter().map(|l| l.name.clone()).collect()
    };
    assert_eq!(names(50.0), vec!["od-blocked", "opus-x"], "the disabled sd-off does not count");
    assert_eq!(names(65.0), vec!["opus-x"]);
    assert!(names(70.0).is_empty(), "nothing enabled is above the strongest lane");
}

fn in_qa(id: &str, fix_models: &[&str]) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - Duration::hours(1));
    u.status = UnitStatus::InQa;
    u.data = json!({"fix_models": fix_models});
    u
}

#[test]
fn a_reviewer_never_shares_a_family_with_any_fixer_including_both_duet_sides() {
    let lanes = [
        review_lane("deepseek-qa", "opencode-go/deepseek-v4.1-flash", ""),
        review_lane("claude-qa", "claude-sonnet-5-5", ""),
        review_lane("luna-qa", "gpt-6-luna", "enabled = false"),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    // Fixed by a DeepSeek duet: only the Claude reviewer may take it.
    let plan = evaluate(&cfg, &world(vec![in_qa("A", &["opencode-go/deepseek-v4.1-flash"])]));
    assert_eq!(starts(&plan), vec![("claude-qa".to_string(), "A".to_string())]);
    // Fixed by an Opus + DeepSeek duet: both sides count, so neither reviewer may.
    let w = world(vec![in_qa("B", &["claude-opus-5-5", "opencode-go/deepseek-v4.1-flash"])]);
    let plan = evaluate(&cfg, &w);
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
    let text = render_unit(&cfg, &w, &plan, "B");
    assert!(text.contains("waiting for an independent reviewer (fixed by: claude, deepseek)"), "{text}");
    // The older single `fixer_model` label of a duet stands for both sides.
    let mut legacy = in_qa("C", &[]);
    legacy.data = json!({"fixer_model": "pairing:sonnet-deepseek"});
    let plan = evaluate(&cfg, &world(vec![legacy]));
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
}

#[test]
fn a_duet_review_lane_counts_its_lead_only() {
    // A review on a duet lane is answered by the lead alone (ed98ca6): its family is the lead's.
    let lanes = "[[lane]]\nname = \"od-qa\"\nkind = \"any\"\nrole = \"review\"\nrunner = { pairing = \"opus-deepseek\" }\nmax_open = 1\n";
    let cfg = config(lanes, POLICY);
    let plan = evaluate(&cfg, &world(vec![in_qa("A", &["opencode-go/deepseek-v4.1-flash"])]));
    assert_eq!(starts(&plan), vec![("od-qa".to_string(), "A".to_string())]);
    let plan = evaluate(&cfg, &world(vec![in_qa("B", &["claude-haiku-5-5"])]));
    assert!(starts(&plan).is_empty(), "claude lead reviewing a claude fix: {:?}", starts(&plan));
}

#[test]
fn config_warns_about_lanes_without_strength_and_work_no_reviewer_can_judge() {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("unknown", "{ model = \"mystery\" }", ""),
        review_lane("deepseek-qa", "opencode-go/deepseek-v4.1-flash", ""),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let warnings = kads_core::config::validate::validate(&cfg).unwrap();
    assert!(warnings.iter().any(|w| w.contains("lane unknown has no strength")), "{warnings:?}");
    assert!(!warnings.iter().any(|w| w.contains("lane ds has no strength")), "{warnings:?}");
    assert!(
        warnings.iter().any(|w| w.contains("lane ds's work could never be reviewed")),
        "{warnings:?}"
    );
}

#[test]
fn a_promoted_bottom_band_unit_is_taken_at_once_by_a_stronger_medium_band_lane() {
    // ARCH-REVIEW P0-4: without the bypass, a medium lane takes a bottom unit only through takeover.
    let policy = r#"
[global]
max_concurrent = 4

[queue]
mode = "single"

[bands]
default = "bottom"
takeover_after = "6h"

[[band]]
name = "bottom"
below = 0.35

[[band]]
name = "medium"
below = 0.65

[[band]]
name = "top"
"#;
    let lanes = [
        fix_lane("duet-low", "{ pairing = \"deepseek-deepseek\" }", "band = \"bottom\""),
        fix_lane("duet-mid", "{ pairing = \"sonnet-deepseek\" }", "band = \"medium\""),
    ]
    .concat();
    let cfg = config(&lanes, policy);
    let mut u = promoted("P1", "duet-low", 50.0);
    u.pct = Some(0.1);
    u.status_since = now();
    let plan = evaluate(&cfg, &world(vec![u]));
    assert_eq!(starts(&plan), vec![("duet-mid".to_string(), "P1".to_string())]);
}
