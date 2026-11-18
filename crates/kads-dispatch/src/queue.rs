//! One queue (D-88, `[queue].mode = "single"`): every lane takes the best-ranked unit it is able to
//! do, whatever its kind. The lane-kind split stays the default (`"split"`) so other instances keep
//! their behaviour; these helpers are the only places the two modes differ.

use kads_core::config::lanes::Lane;
use kads_core::config::policy::Scope;
use kads_core::config::ConfigSet;
use kads_core::model::{LaneKind, UnitKind};
use kads_core::records::Unit;

use crate::expr_ctx::{lane_view, policy_active};
use crate::world::World;

/// True in single-queue mode.
pub fn single(cfg: &ConfigSet) -> bool {
    cfg.policy.queue.single()
}

/// The kind a lane is matched as: its configured kind, or `any` in single-queue mode.
pub fn effective_kind(cfg: &ConfigSet, lane: &Lane) -> LaneKind {
    // A banded lane (D-95) still filters by its kind, so a CI or port lane keeps to its own units.
    if single(cfg) && !(cfg.bands_on() && lane.band.is_some()) {
        LaneKind::Any
    } else {
        lane.kind
    }
}

/// Whether the lane's kind lets it take this unit (always, in single-queue mode).
pub fn lane_takes_kind(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    effective_kind(cfg, lane).accepts(u.kind, u.ci)
}

/// In single-queue mode, the hold that keeps this unit from this lane, by name: `features_on`
/// (`[global].features_on = false` holds feature units), or a block policy in force whose `kinds`
/// scope names the unit's kind and whose other dimensions take the lane. None in split mode, where
/// those holds refuse lanes instead (gate `policy_hold`).
pub fn unit_hold(cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> Option<String> {
    if !single(cfg) {
        return None;
    }
    if u.kind == UnitKind::Feature && !cfg.policy.global.features_on {
        return Some("features_on".to_string());
    }
    let view = lane_view(cfg, lane);
    cfg.policy
        .policy
        .iter()
        .filter(|p| p.effect == "block" && !p.blocks.kinds.is_empty())
        .filter(|p| policy_active(cfg, w, &p.name, 0))
        .find(|p| {
            let rest = Scope { kinds: Vec::new(), ..p.blocks.clone() };
            rest.matches_all(&view)
                && !p.exempt.matches_any(&view)
                && p.blocks.kinds.iter().any(|k| *k != LaneKind::Any && k.accepts(u.kind, u.ci))
        })
        .map(|p| p.name.clone())
}

/// The class of a unit in the one queue's breakdown: `ci`, `sweep` (a Terra or sweep finding),
/// `patrol` (a patrol finding), `port`, `feature` or `bug`.
pub fn queue_class(cfg: &ConfigSet, u: &Unit) -> &'static str {
    let source = u.data.pointer("/intake/source").and_then(serde_json::Value::as_str).unwrap_or("");
    if u.ci || source == "ci" {
        "ci"
    } else if source == "sweep" || crate::rank::term_key(cfg, crate::rank::Term::Terra, u).1 == "yes" {
        "sweep"
    } else if source == "patrol" {
        "patrol"
    } else if u.kind == UnitKind::Port {
        "port"
    } else if u.kind == UnitKind::Feature {
        "feature"
    } else {
        "bug"
    }
}
