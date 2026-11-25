//! Strength floors (D-106) and independent review (D-107): the two rules that decide which lane may
//! take a unit by *who* the lane is, not by its tier or band.
//!
//! * A unit promoted off a lane carries `min_strength`; only a lane whose strength
//!   ([`ConfigSet::lane_strength`]) is strictly greater may take it. A lane with no strength takes
//!   only units with no floor. `any_tier`, bands, band lending and takeover never bypass this: the
//!   engine applies it before every one of them.
//! * D-148: among those, only the lowest rung may take it: the lanes at the lowest strength above
//!   the floor ([`next_rung`]). A rung is passed over only when every lane in it is unavailable for
//!   a reason that does not clear soon (account quota-blocked, outside its `when`); full or busy
//!   lanes make the unit wait. A lane that already holds the unit (its own rework) keeps it.
//! * A review lane never shares a model family with any model that ran a fix session on the unit's
//!   current branch (`data.fix_models`, every round, both sides of a duet). There is no fallback to a
//!   same-family reviewer: the unit waits in QA.
//! * D-169: a review lane with `review_fixers` takes only units whose fixer it names
//!   ([`fixer_admits`]); the other review lanes leave such a unit to it while it can start (the
//!   engine's `routed_away`).
//! * D-170: a unit awaiting its spot check ([`spot_check_by`]) is the `by` lane's alone.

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

/// One rung of the promotion ladder (D-148): the lanes a promoted unit may go to now.
#[derive(Debug, Clone)]
pub struct Rung<'a> {
    /// The rung's strength: the lowest strength among `lanes`.
    pub strength: f64,
    /// The lanes of the rung (every one at `strength`), or, when `all_unavailable`, every stronger
    /// lane.
    pub lanes: Vec<&'a Lane>,
    /// Lower rungs passed over because every lane in them is unavailable for a reason that does
    /// not clear soon: (lane, its strength, why).
    pub skipped: Vec<(String, f64, String)>,
    /// Every rung above the floor is unavailable: any stronger lane may take the unit, and the
    /// lowest one that comes back is the next rung again at the next tick.
    pub all_unavailable: bool,
}

impl Rung<'_> {
    pub fn admits(&self, lane: &Lane) -> bool {
        self.lanes.iter().any(|l| l.name == lane.name)
    }

    /// "solo-mid-sonnet (42)" or "a (42), b (42)".
    pub fn lane_list(&self, cfg: &ConfigSet) -> String {
        self.lanes
            .iter()
            .map(|l| match cfg.lane_strength(l) {
                Some(s) => format!("{} ({})", l.name, score(s)),
                None => l.name.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The next rung above `floor` for this unit (D-148). The rungs are the distinct strengths of
/// [`stronger_lanes`], lowest first; a promoted unit may go only to the lanes of the lowest rung.
/// A rung is passed over only when `unavailable` says so for every lane in it (the engine's
/// predicate: the lane's account is quota-blocked or the lane is outside its `when`; a full or
/// busy lane is available, so the unit waits for it). None: no enabled lane is stronger.
pub fn next_rung<'a>(
    cfg: &'a ConfigSet,
    u: &Unit,
    floor: f64,
    unavailable: impl Fn(&Lane) -> Option<String>,
) -> Option<Rung<'a>> {
    let mut stronger: Vec<(&Lane, f64)> =
        stronger_lanes(cfg, u, floor).into_iter().filter_map(|l| cfg.lane_strength(l).map(|s| (l, s))).collect();
    if stronger.is_empty() {
        return None;
    }
    stronger.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut skipped = Vec::new();
    let mut i = 0;
    while i < stronger.len() {
        let s = stronger[i].1;
        let rung: Vec<&Lane> = stronger[i..].iter().take_while(|(_, t)| *t == s).map(|(l, _)| *l).collect();
        i += rung.len();
        let why: Vec<Option<String>> = rung.iter().map(|l| unavailable(l)).collect();
        if why.iter().all(Option::is_some) {
            for (l, w) in rung.iter().zip(why) {
                skipped.push((l.name.clone(), s, w.unwrap_or_default()));
            }
            continue;
        }
        return Some(Rung { strength: s, lanes: rung, skipped, all_unavailable: false });
    }
    Some(Rung {
        strength: stronger[0].1,
        lanes: stronger.iter().map(|(l, _)| *l).collect(),
        skipped,
        all_unavailable: true,
    })
}

/// The next rung read from the config alone: every lane counts as available.
pub fn config_rung<'a>(cfg: &'a ConfigSet, u: &Unit) -> Option<Rung<'a>> {
    next_rung(cfg, u, u.min_strength?, |_| None)
}

/// "waiting for solo-mid-sonnet (42), the next rung above 29 (failed on solo-low-vibe at 29)"
/// for a promoted unit (D-148), with the rungs passed over and why. Without a stronger enabled
/// lane, [`floor_wait_text`].
pub fn rung_wait_text(cfg: &ConfigSet, u: &Unit, rung: Option<&Rung<'_>>) -> Option<String> {
    let floor = u.min_strength?;
    let Some(rung) = rung else {
        return floor_wait_text(u);
    };
    let failed = match last_promotion(u) {
        Some((lane, s)) => format!(" (failed on {lane} at {})", score(s)),
        None => String::new(),
    };
    let skipped = if rung.skipped.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> =
            rung.skipped.iter().map(|(l, s, why)| format!("{l} ({}): {why}", score(*s))).collect();
        format!("; passed over: {}", parts.join("; "))
    };
    if rung.all_unavailable {
        return Some(format!(
            "waiting for a lane stronger than {}{failed}: every rung above it is unavailable, the first to come back takes it{skipped}",
            score(floor)
        ));
    }
    Some(format!(
        "waiting for {}, the next rung above {}{failed}{skipped}",
        rung.lane_list(cfg),
        score(floor)
    ))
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

/// The fixer families the family rule (D-107) compares for `lane`: every fix model (default), or
/// with `review_independence = "lead"` (D-172) only the family of the latest fix session's driver.
pub fn independence_families(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> BTreeSet<String> {
    if lane.review_independence.as_deref() == Some("lead") {
        return review_fixer(cfg, u).map(|m| cfg.model_family(&m)).into_iter().collect();
    }
    fix_families(cfg, u)
}

/// Whether `lane` may give the unit its QA verdict: none of the families that answer the lane's
/// reviews fixed the unit. A unit nobody fixed yet (no fix models) is reviewable by anyone.
pub fn reviewer_independent(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    let fixed_by = independence_families(cfg, lane, u);
    if fixed_by.is_empty() {
        return true;
    }
    cfg.lane_review_families(lane).is_disjoint(&fixed_by)
}

/// The model that drove the unit's latest fix session (D-169): `data.fixer_model`, which the fix
/// job writes from the session's agent (the `runs` row of the latest `fix` run has the same agent).
/// A duet label `pairing:<name>` (or the older `duet:<name>`) stands for its pairing's lead model when
/// the pairing is configured. `None` when no fix session was recorded.
pub fn review_fixer(cfg: &ConfigSet, u: &Unit) -> Option<String> {
    let m = u.data.get("fixer_model").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty())?;
    let pairing = m.strip_prefix("pairing:").or_else(|| m.strip_prefix("duet:"));
    if let Some(lead) = pairing.and_then(|p| cfg.pairing(p)).and_then(|p| cfg.profile(&p.lead)) {
        return Some(lead.model.clone());
    }
    Some(m.to_string())
}

/// Whether a review lane's `review_fixers` (D-169) admits the unit: no list, or a list that names
/// its fixer. A unit with no recorded fixer is taken only by lanes without a list.
pub fn fixer_admits(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    if lane.review_fixers.is_none() {
        return true;
    }
    review_fixer(cfg, u).is_some_and(|m| cfg.lane_admits_fixer(lane, &m))
}

/// The lane that alone may give a unit its pending spot check (D-170): `data.spot_check.by`, set
/// when a lane with `spot_check` sampled its accept and cleared by the second review.
pub fn spot_check_by(u: &Unit) -> Option<&str> {
    u.data.get("spot_check").and_then(|s| s.get("by")).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// "awaiting spot check by sol-qa (first review ACCEPT by vibe-qa)".
pub fn spot_check_wait_text(u: &Unit) -> Option<String> {
    let by = spot_check_by(u)?;
    let spot = &u.data["spot_check"];
    let first = match (spot.get("first_verdict").and_then(Value::as_str), spot.get("first_lane").and_then(Value::as_str)) {
        (Some(v), Some(l)) => format!(" (first review {v} by {l})"),
        _ => String::new(),
    };
    Some(format!("awaiting spot check by {by}{first} (D-170)"))
}

/// Why a review lane may not give this unit its verdict, past the kind filter, or `None` when it may
/// (D-107, D-169, D-170). A unit awaiting its spot check is the `by` lane's alone, whatever that
/// lane's `review_fixers`; the family rule always binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewBar {
    /// Awaiting a spot check by another lane (D-170).
    SpotCheck { by: String },
    /// A model of the lane's family fixed the unit (D-107).
    SameFamily,
    /// The lane's `review_fixers` does not name the fixer (D-169); `fixer` is "unknown" when none was recorded.
    FixerNotListed { fixer: String },
}

pub fn review_bar(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> Option<ReviewBar> {
    let spot = spot_check_by(u);
    if let Some(by) = spot.filter(|by| *by != lane.name) {
        return Some(ReviewBar::SpotCheck { by: by.to_string() });
    }
    if !reviewer_independent(cfg, lane, u) {
        return Some(ReviewBar::SameFamily);
    }
    if spot.is_none() && !fixer_admits(cfg, lane, u) {
        return Some(ReviewBar::FixerNotListed { fixer: review_fixer(cfg, u).unwrap_or_else(|| "unknown".to_string()) });
    }
    None
}

/// Enabled review lanes with a `review_fixers` list that names this unit's fixer and that may review
/// it (D-169): the lanes the other review lanes leave it to while one of them can start. Empty for a
/// unit awaiting a spot check (its `by` lane alone takes it).
pub fn routed_reviewers<'a>(cfg: &'a ConfigSet, u: &Unit) -> Vec<&'a Lane> {
    use crate::position::waiting_at_served_review;
    if spot_check_by(u).is_some() {
        return Vec::new();
    }
    cfg.lanes
        .lane
        .iter()
        .filter(|l| {
            l.enabled
                && l.review_fixers.is_some()
                && waiting_at_served_review(cfg, l, u)
                && crate::queue::lane_takes_kind(cfg, l, u)
                && review_bar(cfg, l, u).is_none()
        })
        .collect()
}

/// "waiting for an independent reviewer (fixed by: deepseek)".
pub fn independent_wait_text(cfg: &ConfigSet, u: &Unit) -> String {
    let fixed_by: Vec<String> = fix_families(cfg, u).into_iter().collect();
    format!("waiting for an independent reviewer (fixed by: {})", fixed_by.join(", "))
}

/// What a waiting unit waits for under D-106 / D-107 / D-148, read from the config alone: a unit
/// waiting at a review step whose enabled reviewers are all of a fixer's family waits for an
/// independent reviewer; a unit waiting at a work step with a floor waits for the next rung (every
/// lane counted available; `kads why` passes the engine's availability through
/// [`unit_wait_text_with`]). `None` otherwise.
pub fn unit_wait_text(cfg: &ConfigSet, u: &Unit) -> Option<String> {
    unit_wait_text_with(cfg, u, |_| None)
}

/// [`unit_wait_text`] with the engine's availability predicate for the rung (D-148).
pub fn unit_wait_text_with(cfg: &ConfigSet, u: &Unit, unavailable: impl Fn(&Lane) -> Option<String>) -> Option<String> {
    use kads_core::config::roles::RoleKind;
    use kads_core::model::StepState;

    use crate::position::{position, step_kind, waiting_at_served_review};

    let (step, state) = position(cfg, u);
    if state != StepState::Waiting {
        return None;
    }
    if step_kind(cfg, &step) == Some(RoleKind::Review) {
        if let Some(text) = spot_check_wait_text(u) {
            return Some(text);
        }
        let reviewers: Vec<&Lane> = cfg
            .lanes
            .lane
            .iter()
            .filter(|l| l.enabled && waiting_at_served_review(cfg, l, u) && crate::queue::lane_takes_kind(cfg, l, u))
            .collect();
        if !reviewers.is_empty() && !reviewers.iter().any(|l| reviewer_independent(cfg, l, u)) {
            return Some(independent_wait_text(cfg, u));
        }
        if !reviewers.is_empty() && !reviewers.iter().any(|l| review_bar(cfg, l, u).is_none()) {
            let fixer = review_fixer(cfg, u).unwrap_or_else(|| "unknown".to_string());
            return Some(format!("waiting for a review lane whose review_fixers names its fixer {fixer} (D-169)"));
        }
        return None;
    }
    let rung = u.min_strength.and_then(|floor| next_rung(cfg, u, floor, unavailable));
    rung_wait_text(cfg, u, rung.as_ref())
}
