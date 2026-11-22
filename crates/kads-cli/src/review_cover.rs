//! Doctor rule `review-coverage` (D-119, review P0-3): under the family rule (D-107: a reviewer
//! never shares a model family with a model that fixed the unit) every unit waiting for review,
//! and every enabled fix lane, needs at least one enabled review lane of another family.
//!
//! Families and independence are stream/promote's D-107 functions, the ones dispatch uses:
//! `ConfigSet::model_family` (providers.toml `family`, else `derive_family`),
//! `ConfigSet::lane_review_families` (a pairing lane reviews with its lead alone),
//! `ConfigSet::lane_families` (a fix lane runs both sides) and
//! `kads_dispatch::strength::fix_families` (a unit's `data.fix_models` + `fixer_model`). The rule
//! always binds, as D-107 does: `[review.diversity]` has no effect.

use std::collections::BTreeSet;

use kads_core::config::{ConfigSet, Lane};
use kads_core::model::{LaneRole, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::strength::fix_families;

use crate::doctor::{finding, Finding, Severity};

/// The enabled lanes that give the classic review verdict: review lanes serving the step `in-qa`
/// waits at.
fn review_lanes(cfg: &ConfigSet) -> Vec<&Lane> {
    let step = cfg.unit_position(UnitStatus::InQa).map(|(s, _)| s).unwrap_or_else(|| "review".to_string());
    cfg.lanes
        .lane
        .iter()
        .filter(|l| l.enabled && l.role == LaneRole::Review && cfg.lane_serves_step(l, &step))
        .collect()
}

/// The enabled review lanes independent of `fixed_by`.
fn independent<'a>(cfg: &ConfigSet, reviewers: &[&'a Lane], fixed_by: &BTreeSet<String>) -> Vec<&'a Lane> {
    reviewers.iter().copied().filter(|l| cfg.lane_review_families(l).is_disjoint(fixed_by)).collect()
}

fn fmt_set(s: &BTreeSet<String>) -> String {
    s.iter().cloned().collect::<Vec<_>>().join("+")
}

/// Rule `review-coverage`. Bad: units waiting for review, or enabled fix lanes, that no enabled
/// review lane may review under the family rule. Warn: a fix lane with exactly one such reviewer
/// (one capped or limited account stops its reviews). Silent when no review lane is enabled at all:
/// the `flow-proof` rule reports that.
pub fn rule(cfg: &ConfigSet, units: &[Unit]) -> Vec<Finding> {
    let reviewers = review_lanes(cfg);
    let mut out = Vec::new();
    // No enabled review lane at all is the flow proof's finding ("step review can never start").
    if reviewers.is_empty() {
        return out;
    }

    let mut orphans: Vec<String> = Vec::new();
    for u in units.iter().filter(|u| u.status.awaiting_review()) {
        let fixed_by = fix_families(cfg, u);
        if !fixed_by.is_empty() && independent(cfg, &reviewers, &fixed_by).is_empty() {
            orphans.push(format!("{} (fixed by {})", u.id, fmt_set(&fixed_by)));
        }
    }
    if !orphans.is_empty() {
        let shown: Vec<&str> = orphans.iter().take(8).map(String::as_str).collect();
        out.push(finding(
            Severity::Bad,
            "review-coverage",
            format!(
                "{} unit(s) waiting for review have no eligible enabled review lane under the family rule (D-107): {}{}",
                orphans.len(),
                shown.join(", "),
                if orphans.len() > shown.len() { ", ..." } else { "" }
            ),
            "enable a review lane of another model family (lanes.toml role = \"review\"), e.g. glm-qa for DeepSeek and Claude fixes",
        ));
    }

    let mut none: Vec<String> = Vec::new();
    let mut single: Vec<String> = Vec::new();
    for lane in cfg.lanes.lane.iter().filter(|l| l.enabled && l.role == LaneRole::Fix && l.runner.is_some()) {
        let fams = cfg.lane_families(lane);
        if fams.is_empty() {
            continue;
        }
        let ok = independent(cfg, &reviewers, &fams);
        match ok.as_slice() {
            [] => none.push(format!("{} ({})", lane.name, fmt_set(&fams))),
            [only] => single.push(format!("{} ({}: only {})", lane.name, fmt_set(&fams), only.name)),
            _ => {}
        }
    }
    if !none.is_empty() {
        out.push(finding(
            Severity::Bad,
            "review-coverage",
            format!(
                "{} enabled fix lane(s) produce units no enabled review lane may review (D-107): {}",
                none.len(),
                none.join(", ")
            ),
            "enable a review lane of a family none of these lanes runs, or disable the lanes",
        ));
    }
    if !single.is_empty() {
        out.push(finding(
            Severity::Warn,
            "review-coverage",
            format!(
                "{} enabled fix lane(s) have exactly one eligible review lane, so its cap or quota stops their reviews: {}",
                single.len(),
                single.join(", ")
            ),
            "add a second independent review lane (another family than the fixer's sides)",
        ));
    }
    out
}
