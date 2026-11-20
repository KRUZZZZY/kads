//! Where a unit sits in the pipeline, and the predicates the engine and the explanations share
//! (D-26, D-27). A unit's position is `(step, state)`. Units of the classic pipeline have no stored
//! position: it is derived from `UnitStatus` through the pipeline's `[status_map]`. Every rule that
//! decides "which lane may take this unit" or "does this count against a cap" is stated here once,
//! and `engine` and `explain` both call it.

use std::borrow::Cow;

use kads_core::config::lanes::Lane;
use kads_core::config::roles::RoleKind;
use kads_core::config::ConfigSet;
use kads_core::model::{LaneRole, StepState};
use kads_core::records::Unit;
use serde_json::Value;

/// The step a unit with no status-map entry sits at: the classic `hold:held`.
pub const HOLD_STEP: &str = "hold";

/// The step and state a unit is at. Explicit `unit.step` and `unit.state` win when both are set.
/// Otherwise the position is derived from the status through the status map; a status the map
/// does not name is held.
pub fn position(cfg: &ConfigSet, unit: &Unit) -> (String, StepState) {
    let (step, state) = position_ref(cfg, unit);
    (step.into_owned(), state)
}

/// [`position`] without copying the step name when it can be borrowed from the unit or the config
/// (D-105: the engine asks it for every unit and every lane, each tick).
fn position_ref<'a>(cfg: &'a ConfigSet, unit: &'a Unit) -> (Cow<'a, str>, StepState) {
    if let (Some(step), Some(state)) = (&unit.step, unit.state) {
        return (Cow::Borrowed(step.as_str()), state);
    }
    let status = unit.status.as_str();
    let derived = match cfg.pipeline.status_map.get(status) {
        // `StatusMap::parse_entry` without the copy: the same split, trim and checks.
        Some(value) => value.split_once(':').and_then(|(step, state)| {
            let step = step.trim();
            let state = state.parse::<StepState>().ok()?;
            (!step.is_empty() && status.parse::<kads_core::model::UnitStatus>().is_ok()).then_some((Cow::Borrowed(step), state))
        }),
        None => cfg.unit_position(unit.status).map(|(step, state)| (Cow::Owned(step), state)),
    };
    derived.unwrap_or((Cow::Borrowed(HOLD_STEP), StepState::Held))
}

/// The role kind of the role a step runs. `None` for a pseudo-step (`complete`, `hold`, ...) or a
/// step that names no declared role.
pub fn step_kind(cfg: &ConfigSet, step: &str) -> Option<RoleKind> {
    let declared = cfg.step(step)?;
    cfg.role(&declared.role).map(|r| r.kind)
}

/// Whether the lane serves the step (its roles include the step's role, and the step's `lane` pin
/// is this lane or absent).
pub fn serves_step(cfg: &ConfigSet, lane: &Lane, step: &str) -> bool {
    cfg.lane_serves_step(lane, step)
}

/// Whether the unit is a fan-out parent waiting for its children (`data.join`, D-30). The parent
/// keeps its own step while its children run, and `check_join` completes it. It is not
/// dispatchable: taking it again would run its step again and create its children a second time.
/// Classic units never set `data.join`.
pub fn waits_for_children(unit: &Unit) -> bool {
    unit.data.get("join") == Some(&Value::Bool(true))
}

/// Whether the unit is waiting (state `waiting`, and not a fan-out parent) at a step of the given
/// role kind.
pub fn waiting_at_kind(cfg: &ConfigSet, unit: &Unit, kind: RoleKind) -> bool {
    let (step, state) = position_ref(cfg, unit);
    state == StepState::Waiting && !waits_for_children(unit) && step_kind(cfg, &step) == Some(kind)
}

/// Whether the unit is waiting at a step the lane serves, and is not a fan-out parent waiting for
/// its children. This is the take-set of the lane before the per-unit filters (kind, tier, holds,
/// policies) apply.
pub fn waiting_at_served_step(cfg: &ConfigSet, lane: &Lane, unit: &Unit) -> bool {
    let (step, state) = position_ref(cfg, unit);
    state == StepState::Waiting && !waits_for_children(unit) && serves_step(cfg, lane, &step)
}

/// Whether the unit is waiting at a served step that a review-kind role runs. Such a unit is
/// selected review-style (no holder check); every other waiting, served unit is fix-style.
pub fn waiting_at_served_review(cfg: &ConfigSet, lane: &Lane, unit: &Unit) -> bool {
    waiting_at_served_step(cfg, lane, unit) && waiting_at_kind(cfg, unit, RoleKind::Review)
}

/// Whether a lane that is not the unit's served step still holds the unit in review: the unit is
/// held by this lane, sits at a review-kind step the lane does not serve, and is waiting or running
/// there. Units held by a lane in review occupy its slot when it holds the slot in review.
pub fn held_in_review_like(cfg: &ConfigSet, lane: &Lane, unit: &Unit) -> bool {
    if unit.lane.as_deref() != Some(lane.name.as_str()) {
        return false;
    }
    let (step, state) = position(cfg, unit);
    matches!(state, StepState::Waiting | StepState::Running)
        && step_kind(cfg, &step) == Some(RoleKind::Review)
        && !serves_step(cfg, lane, &step)
}

/// The kinds of the roles a lane serves, in the order of `ConfigSet::lane_roles`.
fn served_kinds(cfg: &ConfigSet, lane: &Lane) -> Vec<RoleKind> {
    cfg.lane_roles(lane).iter().filter_map(|r| cfg.role(r).map(|role| role.kind)).collect()
}

/// A lane serving any work-kind role. Such a lane counts against `max_concurrent`, and a lane that
/// serves both work and review roles counts as work.
pub fn is_work_kind_lane(cfg: &ConfigSet, lane: &Lane) -> bool {
    served_kinds(cfg, lane).contains(&RoleKind::Work)
}

/// A lane serving review-kind roles and no work-kind role. Such a lane counts against `max_reviews`.
pub fn is_review_kind_lane(cfg: &ConfigSet, lane: &Lane) -> bool {
    let kinds = served_kinds(cfg, lane);
    !kinds.contains(&RoleKind::Work) && kinds.contains(&RoleKind::Review)
}

/// The legacy `LaneRole` a lane runs as: `Fix` for a work-kind lane, `Review` for a review-kind
/// lane, and the lane's own `role` key for any other lane (scan, decide, integrate, ...).
/// Whether a session on this lane builds (D-66): a fix-role session, or a review on a lane whose
/// `flags` include `build`. A lane no longer in the config falls back to the role it recorded.
pub fn session_builds(cfg: &ConfigSet, lane_name: &str, recorded: LaneRole) -> bool {
    match cfg.lane(lane_name) {
        Some(lane) => {
            is_work_kind_lane(cfg, lane)
                || (is_review_kind_lane(cfg, lane) && lane.flags.iter().any(|f| f == "build"))
        }
        None => recorded == LaneRole::Fix,
    }
}

pub fn lane_role(cfg: &ConfigSet, lane: &Lane) -> LaneRole {
    if is_work_kind_lane(cfg, lane) {
        LaneRole::Fix
    } else if is_review_kind_lane(cfg, lane) {
        LaneRole::Review
    } else {
        lane.role
    }
}

/// Whether a session on this lane counts against the work cap. A lane no longer in the config falls
/// back to the role the session recorded.
pub fn counts_as_work(cfg: &ConfigSet, lane_name: &str, recorded: LaneRole) -> bool {
    match cfg.lane(lane_name) {
        Some(lane) => is_work_kind_lane(cfg, lane),
        None => recorded == LaneRole::Fix,
    }
}

/// Whether a session on this lane counts against the review cap. A lane no longer in the config
/// falls back to the role the session recorded.
pub fn counts_as_review(cfg: &ConfigSet, lane_name: &str, recorded: LaneRole) -> bool {
    match cfg.lane(lane_name) {
        Some(lane) => is_review_kind_lane(cfg, lane),
        None => recorded == LaneRole::Review,
    }
}
