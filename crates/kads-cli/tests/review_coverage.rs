//! D-119: doctor rule `review-coverage` names units and fix lanes with no enabled review lane of
//! another model family.

use std::path::Path;

use chrono::{TimeZone, Utc};
use kads_cli::doctor::Severity;
use kads_cli::review_cover::rule;
use kads_core::config::{ConfigSet, Lane, Runner};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::strength::fix_families;
use serde_json::json;

fn lane(name: &str, role: LaneRole, model: &str) -> Lane {
    Lane {
        name: name.into(),
        role,
        runner: Some(Runner { model: Some(model.into()), ..Runner::default() }),
        max_open: 0,
        ..Lane::default()
    }
}

/// The sample instance with only the given lanes and `[review.diversity]` set as given (D-107:
/// the switch no longer has an effect; the family rule always binds).
fn cfg(lanes: Vec<Lane>, enforced: bool) -> ConfigSet {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let mut set = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("{e:?}"));
    set.lanes.lane = lanes;
    set.policy.review.diversity.enabled = enforced;
    set.policy.review.diversity.mode = "require".into();
    set
}

fn in_qa(id: &str, fixer: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, id, Utc.with_ymd_and_hms(2026, 11, 21, 0, 0, 0).unwrap());
    u.status = UnitStatus::InQa;
    u.data = json!({ "fixer_model": fixer });
    u
}

#[test]
fn families_follow_providers_and_the_pairing_lead_answers_reviews() {
    let set = cfg(vec![], true);
    let ds = lane("ds", LaneRole::Fix, "opencode-go/deepseek-v4.1-flash");
    assert_eq!(set.lane_families(&ds).into_iter().collect::<Vec<_>>(), ["deepseek"]);
    let pairing = set.pairings.pairing.keys().next().cloned().expect("a pairing");
    let duet = Lane {
        name: "duet".into(),
        runner: Some(Runner { pairing: Some(pairing.clone()), ..Runner::default() }),
        ..Lane::default()
    };
    assert!(set.lane_review_families(&duet).len() <= set.lane_families(&duet).len());
    let mut u = in_qa("u", &format!("pairing:{pairing}"));
    assert_eq!(fix_families(&set, &u), set.lane_families(&duet));
    u.data = json!({ "fix_models": ["claude-opus-5-5"], "fixer_model": "gpt-6-luna" });
    assert_eq!(fix_families(&set, &u).into_iter().collect::<Vec<_>>(), ["anthropic", "openai"]);
}

#[test]
fn a_deepseek_fix_with_only_a_deepseek_reviewer_is_bad_and_a_second_family_clears_it() {
    let fix = lane("ds-fix", LaneRole::Fix, "opencode-go/deepseek-v4.1-flash");
    let ds_qa = lane("ds-qa", LaneRole::Review, "opencode-go/deepseek-v4.1-flash");
    let units = vec![in_qa("Q1", "opencode-go/deepseek-v4.1-flash"), in_qa("Q2", "claude-opus-5-5")];

    let found = rule(&cfg(vec![fix.clone(), ds_qa.clone()], true), &units);
    let bad: Vec<&str> = found.iter().filter(|f| f.severity == Severity::Bad).map(|f| f.message.as_str()).collect();
    assert_eq!(bad.len(), 2, "{found:#?}");
    assert!(bad[0].contains("1 unit(s) waiting for review") && bad[0].contains("Q1 (fixed by deepseek)"), "{bad:?}");
    assert!(bad[1].contains("ds-fix (deepseek)"), "{bad:?}");

    // `[review.diversity]` off changes nothing (D-107 always binds): the same findings, still bad.
    let off = rule(&cfg(vec![fix.clone(), ds_qa.clone()], false), &units);
    assert_eq!(off, found, "{off:#?}");

    // One other family: covered, with a warning that it is the only one.
    let luna = lane("luna-qa", LaneRole::Review, "gpt-6-luna");
    let found = rule(&cfg(vec![fix.clone(), ds_qa.clone(), luna.clone()], true), &units);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].severity, Severity::Warn);
    assert!(found[0].message.contains("ds-fix (deepseek: only luna-qa)"), "{}", found[0].message);

    // Two other families: nothing to report.
    let haiku = lane("haiku-qa", LaneRole::Review, "claude-haiku-5-5");
    assert!(rule(&cfg(vec![fix, ds_qa, luna, haiku], true), &units).is_empty());
}

#[test]
fn no_review_lane_at_all_is_left_to_the_flow_proof() {
    let fix = lane("ds-fix", LaneRole::Fix, "opencode-go/deepseek-v4.1-flash");
    assert!(rule(&cfg(vec![fix], true), &[in_qa("Q1", "opencode-go/deepseek-v4.1-flash")]).is_empty());
}
