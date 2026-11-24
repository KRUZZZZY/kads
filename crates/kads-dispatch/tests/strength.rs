//! Strength floors (D-106) and independent review (D-107) in the dispatcher: a promoted unit goes
//! only to a strictly stronger lane, whatever `any_tier`, bands or takeover say, and a unit in QA is
//! never reviewed by a model family that fixed it.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, LaneRole, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, SessionRecord, Unit};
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
        recent_starts: Vec::new(),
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
    assert!(text.contains("waiting for a lane stronger than 50 (failed on ds at 50): every rung above it is unavailable"), "{text}");
    assert!(text.contains("passed over: od (65): outside its when (false)"), "{text}");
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

// ---------------------------------------------------------------------------------------------
// D-148: promotion goes to the next rung only
// ---------------------------------------------------------------------------------------------

const ACCOUNTS: &str = r#"
[[account]]
name = "acct-sonnet"
provider = "fakep"
check_config_dir = false

[[account]]
name = "acct-opus"
provider = "fakep"
check_config_dir = false
"#;

/// The live ladder in miniature: ds (50) -> sd (60) -> opus-x (70), each on its own account.
fn ladder(sd_extra: &str) -> ConfigSet {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("sd", "{ pairing = \"sonnet-deepseek\" }", &format!("account = \"acct-sonnet\"\n{sd_extra}")),
        fix_lane("opus-x", "{ model = \"claude-opus-5-5\", effort = \"xhigh\" }", "account = \"acct-opus\""),
    ]
    .concat();
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("pairings.toml".to_string(), PAIRINGS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("lanes.toml".to_string(), lanes);
    sources.insert("policy.toml".to_string(), POLICY.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn session_on(lane: &str, unit: &str) -> SessionRecord {
    SessionRecord {
        id: 1,
        unit: unit.to_string(),
        lane: lane.to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        account: None,
        model: "claude-sonnet-5-5".to_string(),
        adapter: "fake".to_string(),
        started: now() - Duration::minutes(10),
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

/// Live 2026-11-24: new-p15-193 failed on solo-low-vibe (29) and went straight to solo-top-opus
/// (48) because solo-mid-sonnet (42) was busy. A busy next rung makes the unit wait.
#[test]
fn a_busy_next_rung_makes_the_promoted_unit_wait_instead_of_skipping_to_a_stronger_lane() {
    let cfg = ladder("");
    let mut w = world(vec![promoted("P1", "ds", 50.0), plain("OTHER")]);
    w.running.push(session_on("sd", "OTHER"));
    let plan = evaluate(&cfg, &w);
    let s = starts(&plan);
    assert!(s.iter().all(|(_, u)| u != "P1"), "the promoted unit skipped its busy next rung: {s:?}");
    let text = render_unit(&cfg, &w, &plan, "P1");
    assert!(text.contains("waiting for sd (60), the next rung above 50 (failed on ds at 50)"), "{text}");
    assert!(text.contains("the next rung: sd (60)"), "{text}");
    assert!(!text.contains("  opus-x "), "a lane above the next rung is listed as a taker: {text}");
    // Alone in the queue, the stronger lane's refusal names the rung rule in its funnel.
    let mut alone = world(vec![promoted("P1", "ds", 50.0)]);
    alone.running.push(session_on("sd", "OTHER"));
    let plan = evaluate(&cfg, &alone);
    let r = plan.results.iter().find(|r| r.lane == "opus-x").unwrap();
    assert_eq!(r.evidence["not_next_rung"], json!(1), "{r:?}");
    assert!(r.reason.contains("waiting for a lower rung (D-148): 1"), "{r:?}");

    // Free, the next rung takes it.
    let plan = evaluate(&cfg, &world(vec![promoted("P1", "ds", 50.0)]));
    assert_eq!(starts(&plan), vec![("sd".to_string(), "P1".to_string())]);
}

#[test]
fn a_rung_outside_its_when_is_passed_over() {
    let cfg = ladder("when = \"false\"");
    let w = world(vec![promoted("P1", "ds", 50.0)]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![("opus-x".to_string(), "P1".to_string())]);
}

#[test]
fn a_rung_whose_account_is_quota_limited_is_passed_over_and_why_names_it() {
    let cfg = ladder("");
    let mut w = world(vec![promoted("P1", "ds", 50.0)]);
    w.quota = QuotaView {
        blocks: vec![AccountBlock {
            account: "acct-sonnet".to_string(),
            kind: BlockKind::Limit,
            window: Some(WindowKind::SevenDay),
            until: None,
            reason: "test limit".to_string(),
            source: "test".to_string(),
            set_at: now(),
        }],
        ..Default::default()
    };
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![("opus-x".to_string(), "P1".to_string())]);

    // With the stronger lane busy too, why says which rung it waits for and which it passed over.
    w.units = vec![promoted("P1", "ds", 50.0), plain("OTHER")].into();
    w.running.push(session_on("opus-x", "OTHER"));
    let plan = evaluate(&cfg, &w);
    assert!(starts(&plan).iter().all(|(_, u)| u != "P1"), "{:?}", starts(&plan));
    let text = render_unit(&cfg, &w, &plan, "P1");
    assert!(text.contains("waiting for opus-x (70), the next rung above 50"), "{text}");
    assert!(text.contains("passed over: sd (60): "), "{text}");
    assert!(text.contains("acct-sonnet"), "{text}");
}

#[test]
fn a_lane_that_already_holds_the_promoted_unit_keeps_its_rework() {
    // opus-x took the promotion (sd was quota-blocked then) and holds the rework; sd coming back
    // does not take it away.
    let cfg = ladder("");
    let mut u = promoted("P1", "ds", 50.0);
    u.lane = Some("opus-x".to_string());
    u.status = UnitStatus::Rework;
    let plan = evaluate(&cfg, &world(vec![u]));
    assert_eq!(starts(&plan), vec![("opus-x".to_string(), "P1".to_string())]);
}

#[test]
fn next_rung_is_the_lowest_strength_above_the_floor_and_skips_only_unavailable_rungs() {
    let lanes = [
        fix_lane("ds", "{ pairing = \"deepseek-deepseek\" }", ""),
        fix_lane("sd-a", "{ pairing = \"sonnet-deepseek\" }", ""),
        fix_lane("sd-b", "{ pairing = \"sonnet-deepseek\" }", ""),
        fix_lane("opus-x", "{ model = \"claude-opus-5-5\", effort = \"xhigh\" }", ""),
    ]
    .concat();
    let cfg = config(&lanes, POLICY);
    let u = promoted("P1", "ds", 50.0);
    let names = |r: &kads_dispatch::strength::Rung<'_>| r.lanes.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
    use kads_dispatch::strength::next_rung;

    let r = next_rung(&cfg, &u, 50.0, |_| None).unwrap();
    assert_eq!((r.strength, names(&r)), (60.0, vec!["sd-a".to_string(), "sd-b".to_string()]));
    assert!(r.skipped.is_empty() && !r.all_unavailable);

    // One lane of the rung unavailable: the rung stands (the other lane serves it).
    let r = next_rung(&cfg, &u, 50.0, |l| (l.name == "sd-a").then(|| "quota".to_string())).unwrap();
    assert_eq!(r.strength, 60.0);

    // Both unavailable: the next rung up.
    let r = next_rung(&cfg, &u, 50.0, |l| l.name.starts_with("sd").then(|| "quota".to_string())).unwrap();
    assert_eq!((r.strength, names(&r)), (70.0, vec!["opus-x".to_string()]));
    assert_eq!(r.skipped.len(), 2);

    // Everything unavailable: any stronger lane, the first back takes it.
    let r = next_rung(&cfg, &u, 50.0, |_| Some("quota".to_string())).unwrap();
    assert!(r.all_unavailable);
    assert_eq!(names(&r).len(), 3);

    // Nothing stronger.
    assert!(next_rung(&cfg, &u, 70.0, |_| None).is_none());
}
