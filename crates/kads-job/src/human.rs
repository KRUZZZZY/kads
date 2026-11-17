//! Human roles (DESIGN-ROLES §3). A unit that enters a `human` step is held for a person (the
//! router does that, see `pipeline`). A unit a session parked with `kads_ask_human` carries the same
//! `data.human` record, so it is resolved the same way. [`resolve`] takes the outcome a person chose,
//! records it as a run of the step, and routes the unit by it.

use std::path::Path;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState};
use kads_core::records::{EventRecord, Unit};
use kads_store::Store;
use serde_json::{json, Value};

use crate::dossier::{self, RunWriter};
use crate::pipeline::{self, Placed, OPERATOR};

/// A unit held for a person, as `kads resolve --list` shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Awaiting {
    pub unit: String,
    pub title: String,
    pub step: String,
    pub role: String,
    pub since: String,
    pub outcomes: Vec<String>,
}

/// What [`resolve`] did: the dossier run it recorded, and where the unit landed.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub run_id: i64,
    pub placed: Placed,
}

/// The units held for a person (state `held` with a `data.human` record), in id order.
pub fn awaiting(store: &Store) -> Result<Vec<Awaiting>> {
    let mut rows = Vec::new();
    for unit in store.list_units()? {
        if unit.state != Some(StepState::Held) {
            continue;
        }
        let Some(human) = unit.data.get("human") else {
            continue;
        };
        rows.push(Awaiting {
            step: text_of(human, "step").unwrap_or_else(|| unit.step.clone().unwrap_or_default()),
            role: text_of(human, "role").unwrap_or_default(),
            since: text_of(human, "since").unwrap_or_default(),
            outcomes: list_of(human, "outcomes"),
            title: unit.title.clone(),
            unit: unit.id.clone(),
        });
    }
    Ok(rows)
}

/// Resolve a unit held for a person. `outcome` must be one of the outcomes the unit was parked with;
/// otherwise nothing is written and the error lists the accepted ones. Then the unit leaves the hold
/// (its record moves to `data.human_resolved`), it waits at its step, a dossier run is written for
/// the person (agent `human:<who>`, output `{outcome, note}`), an operator event is recorded, and the
/// pipeline routes the unit by `outcome`.
#[allow(clippy::too_many_arguments)] // the resolution is its identity: unit, outcome, note, person, clock
pub fn resolve(
    store: &mut Store,
    cfg: &ConfigSet,
    runs_root: &Path,
    unit_id: &str,
    outcome: &str,
    note: &str,
    who: &str,
    now: DateTime<Utc>,
) -> Result<Resolved> {
    let mut unit = store
        .get_unit(unit_id)?
        .ok_or_else(|| anyhow!("no unit named '{unit_id}' in the store"))?;
    let human = unit
        .data
        .get("human")
        .cloned()
        .ok_or_else(|| anyhow!("unit {unit_id} is not awaiting a person"))?;
    if unit.state != Some(StepState::Held) {
        bail!(
            "unit {unit_id} is {}, not held for a person",
            unit.state.map_or("-", |s| s.as_str())
        );
    }
    let step = text_of(&human, "step")
        .or_else(|| unit.step.clone())
        .ok_or_else(|| anyhow!("unit {unit_id} has no step to resolve at"))?;
    let role = text_of(&human, "role").unwrap_or_default();
    let outcomes = list_of(&human, "outcomes");
    if !outcomes.iter().any(|o| o == outcome) {
        bail!(
            "outcome '{outcome}' is not one of the outcomes for unit {unit_id} at {step}: {}",
            outcomes.join(", ")
        );
    }

    // The hold ends: the record moves out of `human`, and the unit waits at its step.
    if let Some(map) = unit.data.as_object_mut() {
        map.remove("human");
        map.insert(
            "human_resolved".to_string(),
            json!({"outcome": outcome, "note": note, "by": who, "at": now.to_rfc3339(), "step": step}),
        );
    }
    unit.updated_at = now;
    store.upsert_unit(&unit)?;
    pipeline::place_at(store, cfg, unit_id, &step, StepState::Waiting, None, &format!("resolved by {who}: {outcome}"), now)?;

    let at_step = store
        .get_unit(unit_id)?
        .ok_or_else(|| anyhow!("unit {unit_id} vanished while it was resolved"))?;
    let pipeline_name = at_step.pipeline.clone().unwrap_or_default();
    let mut writer = RunWriter::start(
        &*store,
        runs_root,
        &at_step,
        &pipeline_name,
        &step,
        &role,
        &format!("human:{who}"),
        None,
        dossier::step_round(&at_step, &step),
        None,
        None,
        now,
    )?;
    writer.write_output(&json!({"outcome": outcome, "note": note}))?;
    writer.finish(&*store, "done", Some(outcome), now)?;
    let run_id = writer.run_id;

    store.append_event(
        &EventRecord::new(
            EventKind::Operator,
            OPERATOR,
            format!("{unit_id}: resolved at {step} by {who}: {outcome}"),
        )
        .at(now)
        .unit(unit_id)
        .data(json!({"step": step, "outcome": outcome, "note": note, "by": who, "run": run_id})),
    )?;
    let placed = pipeline::advance(store, cfg, unit_id, outcome, now)?;
    if let Some(parent) = at_step.parent.clone() {
        pipeline::check_join(store, cfg, &parent, now)?;
    }
    Ok(Resolved { run_id, placed })
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn list_of(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Whether a unit is held for a person (it carries the record, and is held).
pub fn is_awaiting(unit: &Unit) -> bool {
    unit.state == Some(StepState::Held) && unit.data.get("human").is_some()
}
