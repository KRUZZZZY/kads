//! Moving a unit up the tier ladder when its session cannot produce a commit.
//!
//! The ladder is `tiers.ladder.feature` for feature units and `tiers.ladder.bug` otherwise.
//! Budgets carry over an escalation: the round counter is never reset (F-175 keeps the branch).

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::EventRecord;
use kads_store::Store;
use serde_json::{json, Value};

/// The rung `unit` would move to: the next one on its ladder, or `"human"` past the end.
pub fn next_rung(cfg: &ConfigSet, unit: &kads_core::records::Unit) -> String {
    let ladder = if unit.kind == UnitKind::Feature {
        &cfg.tiers.ladder.feature
    } else {
        &cfg.tiers.ladder.bug
    };
    let pos: i64 = unit
        .tier
        .as_deref()
        .and_then(|t| ladder.iter().position(|rung| rung.as_str() == t))
        .map_or(-1, |p| p as i64);
    usize::try_from(pos + 1)
        .ok()
        .and_then(|i| ladder.get(i))
        .cloned()
        .unwrap_or_else(|| "human".to_string())
}

/// Move `unit_id` to the next rung and return that rung's name.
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
    let to = next_rung(cfg, &unit);
    let from = unit.tier.clone().unwrap_or_default();

    let previous_notes = unit
        .data
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let notes = if previous_notes.is_empty() {
        reason.to_string()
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
            unit.tier = Some(to.clone());
            unit.escalation_level += 1;
            unit.round_base = unit.round;
            (UnitStatus::Queued, format!("escalated to {to}: {reason}"))
        }
    };
    store.upsert_unit(&unit)?;
    crate::status::set(store, cfg, unit_id, status, &status_reason, "escalate", now)?;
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
