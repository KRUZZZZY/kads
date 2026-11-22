//! Strength floors (D-106) and independent review (D-107): the two rules that decide which lane may
//! take a unit by *who* the lane is, not by its tier or band.
//!
//! * A unit promoted off a lane carries `min_strength`; only a lane whose strength
//!   ([`ConfigSet::lane_strength`]) is strictly greater may take it. A lane with no strength takes
//!   only units with no floor. `any_tier`, bands, band lending and takeover never bypass this: the
//!   engine applies it before every one of them.
//! * A review lane never shares a model family with any model that ran a fix session on the unit's
//!   current branch (`data.fix_models`, every round, both sides of a duet). There is no fallback to a
//!   same-family reviewer: the unit waits in QA.

use std::collections::BTreeSet;

use kads_core::config::lanes::Lane;
use kads_core::config::ConfigSet;
use kads_core::records::Unit;
use serde_json::Value;

use crate::position::is_work_kind_lane;

/// Whether `lane` clears the unit's strength floor: no floor, or a known lane strength above it.
pub fn floor_admits(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    match u.min_strength {
        None => true,
        Some(floor) => cfg.lane_strength(lane).is_some_and(|s| s > floor),
    }
}

/// Enabled work lanes whose kind takes this unit and whose strength is strictly above `floor`
/// (D-139). A disabled lane does not count (it would leave the unit waiting for ever); an enabled
/// lane that is quota-blocked, outside its `when` or full does count, since it will run again.
/// Empty: no enabled lane could take the promoted unit.
pub fn stronger_lanes<'a>(cfg: &'a ConfigSet, u: &Unit, floor: f64) -> Vec<&'a Lane> {
    cfg.lanes
        .lane
        .iter()
        .filter(|l| l.enabled)
        .filter(|l| is_work_kind_lane(cfg, l))
        .filter(|l| crate::queue::lane_takes_kind(cfg, l, u))
        .filter(|l| cfg.lane_strength(l).is_some_and(|s| s > floor))
        .collect()
}

/// The last promotion recorded on the unit: (lane it failed on, that lane's strength).
pub fn last_promotion(u: &Unit) -> Option<(String, f64)> {
    let last = u.data.get("promotions").and_then(Value::as_array)?.last()?;
    let lane = last.get("from_lane").and_then(Value::as_str).unwrap_or("-").to_string();
    let s = last.get("from_strength").and_then(Value::as_f64)?;
    Some((lane, s))
}

/// "waiting for a lane stronger than 61 (failed on duet-x at 61)" for a unit with a floor.
pub fn floor_wait_text(u: &Unit) -> Option<String> {
    let floor = u.min_strength?;
    let failed = match last_promotion(u) {
        Some((lane, s)) => format!(" (failed on {lane} at {})", score(s)),
        None => String::new(),
    };
    Some(format!("waiting for a lane stronger than {}{failed}", score(floor)))
}

/// A strength as written in the config: no trailing `.0`.
pub fn score(s: f64) -> String {
    if s.fract() == 0.0 {
        format!("{s:.0}")
    } else {
        format!("{s}")
    }
}

/// Every model that ran a fix session on the unit's current branch: `data.fix_models` plus the
/// older single `data.fixer_model`.
pub fn fix_models(u: &Unit) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = u
        .data
        .get("fix_models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if let Some(m) = u.data.get("fixer_model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
        out.insert(m.to_string());
    }
    out
}

/// The families of [`fix_models`]. A duet's runner label `pairing:<name>` (the older
/// `fixer_model` of a duet fix) stands for both of its sides.
pub fn fix_families(cfg: &ConfigSet, u: &Unit) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for m in fix_models(u) {
        match m.strip_prefix("pairing:") {
            Some(name) => {
                if let Some(p) = cfg.pairing(name) {
                    for profile in [&p.lead, &p.worker].into_iter().filter_map(|n| cfg.profile(n)) {
                        out.insert(cfg.model_family(&profile.model));
                    }
                }
            }
            None => {
                out.insert(cfg.model_family(&m));
            }
        }
    }
    out
}

/// Whether `lane` may give the unit its QA verdict: none of the families that answer the lane's
/// reviews fixed the unit. A unit nobody fixed yet (no fix models) is reviewable by anyone.
pub fn reviewer_independent(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    let fixed_by = fix_families(cfg, u);
    if fixed_by.is_empty() {
        return true;
    }
    cfg.lane_review_families(lane).is_disjoint(&fixed_by)
}

/// "waiting for an independent reviewer (fixed by: deepseek)".
pub fn independent_wait_text(cfg: &ConfigSet, u: &Unit) -> String {
    let fixed_by: Vec<String> = fix_families(cfg, u).into_iter().collect();
    format!("waiting for an independent reviewer (fixed by: {})", fixed_by.join(", "))
}

/// What a waiting unit waits for under D-106 / D-107, read from the config alone: a unit waiting at
/// a review step whose enabled reviewers are all of a fixer's family waits for an independent
/// reviewer; a unit waiting at a work step with a floor waits for a stronger lane. `None` otherwise.
pub fn unit_wait_text(cfg: &ConfigSet, u: &Unit) -> Option<String> {
    use kads_core::config::roles::RoleKind;
    use kads_core::model::StepState;

    use crate::position::{position, step_kind, waiting_at_served_review};

    let (step, state) = position(cfg, u);
    if state != StepState::Waiting {
        return None;
    }
    if step_kind(cfg, &step) == Some(RoleKind::Review) {
        let reviewers: Vec<&Lane> = cfg
            .lanes
            .lane
            .iter()
            .filter(|l| l.enabled && waiting_at_served_review(cfg, l, u) && crate::queue::lane_takes_kind(cfg, l, u))
            .collect();
        if !reviewers.is_empty() && !reviewers.iter().any(|l| reviewer_independent(cfg, l, u)) {
            return Some(independent_wait_text(cfg, u));
        }
        return None;
    }
    floor_wait_text(u)
}
