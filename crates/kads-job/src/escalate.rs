//! Moving a unit up when its lane cannot finish it: by strength (D-106), else up the tier ladder.
//!
//! The ladder is `tiers.ladder.feature` for feature units and `tiers.ladder.bug` otherwise. A move
//! never goes down it (D-108): a unit whose tier is not on the ladder (a port, a hand-submitted
//! unit) is placed by the tier of the unit it ports, then by the highest rung it ever reached.
//! The branch is kept (F-175). The round counter is per rung: a move sets `round_base = round`, so
//! the new rung starts at round 0 (D-106; `Unit::rung_round`).

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{DecisionRecord, EventRecord, Unit};
use kads_dispatch::strength;
use kads_store::Store;
use serde_json::{json, Value};

fn ladder<'a>(cfg: &'a ConfigSet, unit: &Unit) -> &'a [String] {
    if unit.kind == UnitKind::Feature {
        &cfg.tiers.ladder.feature
    } else {
        &cfg.tiers.ladder.bug
    }
}

/// The ladder position the unit stands on: its tier; else (a port) its original's tier; else the
/// highest rung its escalation history reached. `None`: below the first rung.
fn rung_position(ladder: &[String], unit: &Unit, original_tier: Option<&str>) -> Option<usize> {
    let pos = |t: &str| ladder.iter().position(|rung| rung.as_str() == t);
    let own = unit.tier.as_deref().and_then(pos);
    let original = original_tier.and_then(pos);
    let history = unit
        .data
        .get("escalation_history")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|h| h.get("to").and_then(Value::as_str))
        .filter_map(pos)
        .max();
    [own, original, history].into_iter().flatten().max()
}

/// The rung `unit` would move to: the next one on its ladder, or `"human"` past the end.
pub fn next_rung(cfg: &ConfigSet, unit: &Unit) -> String {
    next_rung_from(cfg, unit, None)
}

/// [`next_rung`], with the tier of the unit a port was made from (D-108).
pub fn next_rung_from(cfg: &ConfigSet, unit: &Unit, original_tier: Option<&str>) -> String {
    let ladder = ladder(cfg, unit);
    let next = rung_position(ladder, unit, original_tier).map_or(0, |p| p + 1);
    ladder.get(next).cloned().unwrap_or_else(|| "human".to_string())
}

/// The ladder's terminal rung: its last entry when that is `human` or `defer`, else `human`.
pub fn terminal_rung(cfg: &ConfigSet, unit: &Unit) -> String {
    ladder(cfg, unit)
        .last()
        .filter(|r| matches!(r.as_str(), "human" | "defer"))
        .cloned()
        .unwrap_or_else(|| "human".to_string())
}

fn is_terminal(rung: &str) -> bool {
    matches!(rung, "human" | "defer")
}

fn original_tier(store: &Store, unit: &Unit) -> Result<Option<String>> {
    let Some(id) = unit.data.get("original").and_then(Value::as_str) else {
        return Ok(None);
    };
    Ok(store.get_unit(id)?.and_then(|o| o.tier))
}

/// Move `unit_id` up and return its new rung's name.
///
/// Strength first (D-106): when the lane that holds the unit has a strength, the unit is promoted:
/// its floor becomes that strength (or stays higher), and only a strictly stronger lane may take it:
/// the lanes of the next rung (D-148, `strength::next_rung`; the decision records them as
/// `next_rung`, and the dispatcher re-judges the rung every tick).
/// If no enabled lane is stronger (D-139: a disabled one does not count; a quota-blocked enabled one
/// does), it goes to the ladder's terminal rung.
/// Its tier still steps up the ladder while a non-terminal rung is left, for placement and bands.
/// A lane with no strength falls back to the plain ladder step below.
///
/// * `"human"` (or past the end of the ladder): status `HumanQueue` plus a pipeline `Notify`.
/// * `"defer"`: status `Deferred`.
/// * anything else: the new tier, status `Queued`, `escalation_level + 1`, `round_base = round`.
///
/// Every case clears the lane, appends the reason to `data.notes` and records the step in
/// `data.escalation_history`. The status change writes its own `UnitStatus` event.
pub fn escalate(
    cfg: &ConfigSet,
    store: &mut Store,
    unit_id: &str,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<String> {
    let mut unit = store
        .get_unit(unit_id)?
        .ok_or_else(|| anyhow!("no unit '{unit_id}'"))?;
    let orig_tier = original_tier(store, &unit)?;
    let mut to = next_rung_from(cfg, &unit, orig_tier.as_deref());
    let from = unit.tier.clone().unwrap_or_default();
    let mut reason = reason.to_string();

    // D-106: promotion by strength.
    let from_lane = unit.lane.clone();
    let lane_strength = from_lane.as_deref().and_then(|l| cfg.lane(l)).and_then(|l| cfg.lane_strength(l));
    let mut promotion: Option<Value> = None;
    if let (Some(lane), Some(s)) = (from_lane.as_deref(), lane_strength) {
        let floor = unit.min_strength.map_or(s, |f| f.max(s));
        let stronger = strength::stronger_lanes(cfg, &unit, floor);
        if stronger.is_empty() {
            to = terminal_rung(cfg, &unit);
            reason = format!(
                "{reason}; no enabled lane is stronger than {} (failed on {lane} at {})",
                strength::score(floor),
                strength::score(s)
            );
        } else {
            if is_terminal(&to) {
                // Stronger lanes exist: keep the tier, the floor carries the move.
                to = unit.tier.clone().or(orig_tier.clone()).unwrap_or_else(|| "promoted".to_string());
            }
            unit.min_strength = Some(floor);
            let names: Vec<&str> = stronger.iter().map(|l| l.name.as_str()).collect();
            // D-148: the rung it waits for, as the config sees it (the dispatcher re-judges it
            // every tick and passes over a rung whose lanes are all quota-blocked or resting).
            let rung = strength::next_rung(cfg, &unit, floor, |_| None);
            let rung_names: Vec<&str> =
                rung.as_ref().map(|r| r.lanes.iter().map(|l| l.name.as_str()).collect()).unwrap_or_default();
            let rung_text = rung.as_ref().map_or_else(String::new, |r| r.lane_list(cfg));
            promotion = Some(json!({
                "at": now.to_rfc3339(),
                "from_lane": lane,
                "from_strength": s,
                "floor": floor,
                "rung_round": unit.rung_round(),
                "round": unit.round,
                "stronger_lanes": names,
                "next_rung": rung_names,
                "reason": reason,
            }));
            reason = format!(
                "{reason}; promoted: waiting for {rung_text}, the next rung above {} (failed on {lane} at {})",
                strength::score(floor),
                strength::score(s)
            );
        }
    }

    let previous_notes = unit
        .data
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let notes = if previous_notes.is_empty() {
        reason.clone()
    } else {
        format!("{previous_notes}\n{reason}")
    };
    let mut history = unit
        .data
        .get("escalation_history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    history.push(json!({
        "at": now.to_rfc3339(),
        "from": from,
        "to": to,
        "reason": reason,
        "round": unit.round,
    }));
    if let Some(p) = &promotion {
        let mut list = unit.data.get("promotions").and_then(Value::as_array).cloned().unwrap_or_default();
        list.push(p.clone());
        unit.data["promotions"] = Value::Array(list);
    }
    if !unit.data.is_object() {
        unit.data = json!({});
    }
    unit.data["notes"] = json!(notes);
    unit.data["escalation_history"] = Value::Array(history);
    unit.lane = None;

    let (status, status_reason) = match to.as_str() {
        "human" => (
            UnitStatus::HumanQueue,
            format!("escalation ladder exhausted: {reason}"),
        ),
        "defer" => (UnitStatus::Deferred, format!("escalated to defer: {reason}")),
        _ => {
            if to != "promoted" {
                unit.tier = Some(to.clone());
            }
            unit.escalation_level += 1;
            unit.round_base = unit.round;
            if promotion.is_some() {
                let tier = unit.tier.clone().unwrap_or_else(|| "-".to_string());
                (UnitStatus::Queued, format!("promoted (tier {tier}): {reason}"))
            } else {
                (UnitStatus::Queued, format!("escalated to {to}: {reason}"))
            }
        }
    };
    store.upsert_unit(&unit)?;
    crate::status::set(store, cfg, unit_id, status, &status_reason, "escalate", now)?;
    if let Some(p) = &promotion {
        // The decision row `kads task` lists: from lane, from strength, new floor.
        store.add_decision(&DecisionRecord {
            id: 0,
            unit: unit_id.to_string(),
            run: None,
            role: "promote".to_string(),
            model: "kads".to_string(),
            prompt_sha: None,
            input_ids: Vec::new(),
            raw_output: String::new(),
            applied: p.clone(),
            valid: true,
            fallback: false,
            rationale: format!(
                "promoted off {} (strength {}); floor {}: only a stronger lane may take it",
                p["from_lane"].as_str().unwrap_or("-"),
                p["from_strength"].as_f64().map_or_else(|| "-".to_string(), strength::score),
                p["floor"].as_f64().map_or_else(|| "-".to_string(), strength::score),
            ),
            latency_ms: None,
            cost_usd: None,
            at: now,
        })?;
    }
    if status == UnitStatus::HumanQueue {
        store.append_event(
            &EventRecord::new(
                EventKind::Notify,
                "escalate",
                format!("unit {unit_id} needs a human: {reason}"),
            )
            .at(now)
            .unit(unit_id)
            .data(json!({"severity": "pipeline", "category": "human"})),
        )?;
    }
    Ok(to)
}
