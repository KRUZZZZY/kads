//! Decision models (DESIGN-ROLES §5): validate what a `decide` role answered, apply it in one
//! store transaction, and, when the answer stays invalid, apply the role's declared fallback.
//! Every decision is recorded, applied or not.
//!
//! A decide step runs on one unit at its step. Its scope is the children of its owner: the unit's
//! parent when it has one (the router fans the children of a scan into the step, one by one), else
//! the unit itself. Ids in the answer must name a child of the owner, or a channel record of the
//! owner that is linked to a child.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use kads_core::config::{ConfigSet, Role};
use kads_core::model::{EventKind, StepState};
use kads_core::records::{DecisionRecord, EventRecord, Unit};
use kads_store::{DecisionFilter, Store};
use rusqlite::params;
use serde_json::{json, Value};

use crate::pipeline;

/// What an applied decision changed: its decision row id, the number of items and of merges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub decision_id: i64,
    pub items: usize,
    pub merged: usize,
}

/// The unit that owns a decide step's scope: the unit's parent when it has one, else the unit.
pub fn owner_of(store: &Store, unit: &Unit) -> Result<Unit> {
    match &unit.parent {
        Some(parent) => store
            .get_unit(parent)?
            .ok_or_else(|| anyhow!("decision owner '{parent}' of unit {} is not in the store", unit.id)),
        None => Ok(unit.clone()),
    }
}

/// Whether a unit was already decided by a decide role (its own or a sibling's batch).
pub fn is_decided(unit: &Unit) -> bool {
    unit.data.get("decided_by").is_some()
}

/// The id of the newest decision row for `unit`, or 0 when there is none.
pub fn last_decision_id(store: &Store, unit: &str) -> Result<i64> {
    let rows = store.decisions(&DecisionFilter { unit: Some(unit.to_string()), limit: Some(1), ..Default::default() })?;
    Ok(rows.last().map_or(0, |d| d.id))
}

/// The scope of a decision: the owner's children, and its channel records with the child each
/// one is linked to (None when not linked yet).
pub struct Scope {
    children: BTreeMap<String, Unit>,
    records: BTreeMap<String, Option<String>>,
}

fn scope(store: &Store, owner: &Unit) -> Result<Scope> {
    let children = store.children_of(&owner.id)?.into_iter().map(|u| (u.id.clone(), u)).collect();
    let mut stmt = store.conn().prepare("SELECT record, child_unit FROM channel_records WHERE producer_unit = ?1 ORDER BY id")?;
    let rows = stmt.query_map(params![owner.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    let mut records = BTreeMap::new();
    for row in rows {
        let (text, child) = row?;
        let record: Value = serde_json::from_str(&text)?;
        if let Some(id) = record.get("id").and_then(Value::as_str) {
            records.insert(id.to_string(), child);
        }
    }
    Ok(Scope { children, records })
}

impl Scope {
    /// The child unit an id in the answer refers to.
    fn resolve(&self, id: &str) -> std::result::Result<String, String> {
        if self.children.contains_key(id) {
            return Ok(id.to_string());
        }
        match self.records.get(id) {
            Some(Some(child)) if self.children.contains_key(child) => Ok(child.clone()),
            Some(_) => Err(format!("'{id}' is a channel record with no child unit to decide")),
            None => Err(format!("'{id}' is not a child unit or channel record of the decision's owner")),
        }
    }
}

/// Whether a child may still be decided by `role`: it is pending (not yet routed), or it is at one
/// of the role's steps and not finished. A child that has moved on is left alone, so a decision
/// never drops or re-tiers a unit that is already being worked on.
pub(crate) fn awaits_decision(cfg: &ConfigSet, role: &Role, child: &Unit) -> bool {
    if child.state == Some(StepState::Pending) {
        return true;
    }
    let at_role_step = cfg
        .pipeline
        .step
        .iter()
        .any(|s| s.role == role.name && child.step.as_deref() == Some(s.name.as_str()));
    at_role_step && matches!(child.state, Some(StepState::Waiting | StepState::Held | StepState::Running))
}

/// One child's change as the decision applies it.
#[derive(Debug, Default)]
struct Change {
    id: String,
    tier: Option<String>,
    pct: Option<f64>,
    priority: Option<i64>,
    rationale: Option<String>,
}

/// A validated decision: the per-item changes and the merge pairs as `(earlier, later)`.
struct Plan {
    changes: Vec<Change>,
    merges: Vec<(String, String)>,
}

/// Semantic validation (DESIGN-ROLES §5.2), beyond the output schema the caller has checked.
fn plan(cfg: &ConfigSet, role: &Role, scope: &Scope, output: &Value) -> std::result::Result<Plan, Vec<String>> {
    let mut errs = Vec::new();
    let mut changes: Vec<Change> = Vec::new();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut decided = BTreeSet::new();

    let items = output.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    for (n, item) in items.iter().enumerate() {
        let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
            errs.push(format!("item {n}: no id"));
            continue;
        };
        let id = match scope.resolve(raw_id) {
            Ok(id) => id,
            Err(e) => {
                errs.push(format!("item '{raw_id}': {e}"));
                continue;
            }
        };
        if let Some(why) = not_awaiting(cfg, role, scope, &id) {
            errs.push(format!("item '{raw_id}': {why}"));
            continue;
        }
        if !decided.insert(id.clone()) {
            errs.push(format!("item '{raw_id}': decided twice"));
            continue;
        }
        let mut change = Change { id: id.clone(), ..Change::default() };
        if let Some(tier) = item.get("tier").filter(|v| !v.is_null()) {
            match tier.as_str() {
                Some(name) if cfg.tier(name).is_some() => change.tier = Some(name.to_string()),
                _ => errs.push(format!("item '{raw_id}': tier {tier} is not defined in tiers.toml")),
            }
        }
        if let Some(difficulty) = item.get("difficulty").filter(|v| !v.is_null()) {
            match difficulty.as_f64() {
                Some(x) if (0.0..=1.0).contains(&x) => change.pct = Some(x),
                _ => errs.push(format!("item '{raw_id}': difficulty {difficulty} is not a number in [0,1]")),
            }
        }
        if let Some(priority) = item.get("priority").filter(|v| !v.is_null()) {
            match priority.as_i64() {
                Some(p) => change.priority = Some(p),
                None => errs.push(format!("item '{raw_id}': priority {priority} is not an integer")),
            }
        }
        if let Some(rationale) = item.get("rationale").filter(|v| !v.is_null()) {
            change.rationale = rationale.as_str().map(str::to_string);
        }
        if let Some(dup) = item.get("duplicate_of").filter(|v| !v.is_null()) {
            match dup.as_str().map(|s| scope.resolve(s)) {
                Some(Ok(target)) if target == id => {
                    errs.push(format!("item '{raw_id}': duplicate_of names the item itself"));
                }
                Some(Ok(target)) => pairs.push((target, id.clone())),
                Some(Err(e)) => errs.push(format!("item '{raw_id}': duplicate_of: {e}")),
                None => errs.push(format!("item '{raw_id}': duplicate_of must be an id string")),
            }
        }
        changes.push(change);
    }

    let merge = output.get("merge").and_then(Value::as_array).cloned().unwrap_or_default();
    for (n, pair) in merge.iter().enumerate() {
        let Some(ids) = pair.as_array().filter(|a| a.len() == 2) else {
            errs.push(format!("merge {n}: needs exactly two ids"));
            continue;
        };
        let mut resolved = Vec::with_capacity(2);
        for value in ids {
            match value.as_str().map(|s| scope.resolve(s)) {
                Some(Ok(id)) => match not_awaiting(cfg, role, scope, &id) {
                    None => resolved.push(id),
                    Some(why) => errs.push(format!("merge {n}: {why}")),
                },
                Some(Err(e)) => errs.push(format!("merge {n}: {e}")),
                None => errs.push(format!("merge {n}: ids must be strings")),
            }
        }
        if let [a, b] = resolved.as_slice() {
            if a == b {
                errs.push(format!("merge {n}: '{a}' cannot merge with itself"));
            } else {
                pairs.push((a.clone(), b.clone()));
            }
        }
    }

    // Order each pair: the later child (by creation, then id) is merged into the earlier one.
    let key = |id: &str| scope.children.get(id).map(|u| (u.created_at, u.id.clone()));
    let mut merges: Vec<(String, String)> = Vec::new();
    for (a, b) in pairs {
        let (Some(ka), Some(kb)) = (key(&a), key(&b)) else { continue };
        merges.push(if ka <= kb { (a, b) } else { (b, a) });
    }
    let mut later_seen = BTreeSet::new();
    for (earlier, later) in &merges {
        if !later_seen.insert(later.clone()) {
            errs.push(format!("'{later}' is merged more than once"));
        }
        if let Some(prior) = scope.children.get(later).and_then(|u| u.merged_into.clone()) {
            errs.push(format!("'{later}' is already merged into {prior}"));
        }
        if let Some(prior) = scope.children.get(earlier).and_then(|u| u.merged_into.clone()) {
            errs.push(format!("'{earlier}' is already merged into {prior}"));
        }
    }
    for (earlier, _) in &merges {
        if merges.iter().any(|(_, later)| later == earlier) {
            errs.push(format!("'{earlier}' is merged into another unit and is also a merge target"));
        }
    }

    if errs.is_empty() {
        Ok(Plan { changes, merges })
    } else {
        Err(errs)
    }
}

/// Why a child cannot be decided by `role` now, or `None` when it can.
fn not_awaiting(cfg: &ConfigSet, role: &Role, scope: &Scope, id: &str) -> Option<String> {
    let child = scope.children.get(id)?;
    if awaits_decision(cfg, role, child) {
        return None;
    }
    let step = child.step.as_deref().unwrap_or("-");
    let state = child.state.map_or("-", |s| s.as_str());
    Some(format!("'{id}' is at {step}/{state} and no longer awaits this decision"))
}

/// Check a decide answer against the owner's scope, without writing anything. `Err` holds the
/// messages, one per violation. A store read failure is also an `Err`.
pub fn check_decision(store: &Store, cfg: &ConfigSet, owner: &Unit, role: &Role, output: &Value) -> std::result::Result<(), Vec<String>> {
    let scope = scope(store, owner).map_err(|e| vec![format!("{e:#}")])?;
    plan(cfg, role, &scope, output).map(|_| ())
}

/// Set one key of a unit's `data`, making `data` an object first if it is not one.
fn set_key(data: &mut Value, key: &str, value: Value) {
    if !data.is_object() {
        *data = json!({});
    }
    if let Some(map) = data.as_object_mut() {
        map.insert(key.to_string(), value);
    }
}

fn item_json(change: &Change) -> Value {
    let mut item = json!({"id": change.id});
    if let Some(tier) = &change.tier {
        item["tier"] = json!(tier);
    }
    if let Some(pct) = change.pct {
        item["pct"] = json!(pct);
    }
    if let Some(priority) = change.priority {
        item["priority"] = json!(priority);
    }
    if let Some(rationale) = &change.rationale {
        item["rationale"] = json!(rationale);
    }
    item
}

/// Validate a valid decide answer and apply it in ONE transaction: the children it changes, one
/// `Ledger` event and one decision row (valid, not a fallback). Each item sets the child's tier,
/// `pct` (difficulty), priority and rationale. A merge pair marks the later child `merged_into`
/// the earlier one and `Dropped` (D-30). Errors when the answer fails validation (nothing is
/// written then) or the store fails.
#[allow(clippy::too_many_arguments)] // the decision's identity is the signature; see DESIGN-ROLES §5
pub fn apply_decision(
    store: &mut Store,
    cfg: &ConfigSet,
    parent: &Unit,
    role: &Role,
    output: &Value,
    run: Option<i64>,
    model: &str,
    prompt_sha: Option<&str>,
    latency_ms: Option<u64>,
    cost: Option<f64>,
    now: DateTime<Utc>,
) -> std::result::Result<Applied, String> {
    let scope = scope(store, parent).map_err(|e| format!("{e:#}"))?;
    let plan = plan(cfg, role, &scope, output).map_err(|errs| errs.join("; "))?;

    let mut touched: BTreeMap<String, Unit> = BTreeMap::new();
    for change in &plan.changes {
        let unit = touched
            .entry(change.id.clone())
            .or_insert_with(|| scope.children[&change.id].clone());
        if let Some(tier) = &change.tier {
            unit.tier = Some(tier.clone());
        }
        if let Some(pct) = change.pct {
            unit.pct = Some(pct);
        }
        if let Some(priority) = change.priority {
            unit.priority = priority;
        }
        if let Some(rationale) = &change.rationale {
            set_key(&mut unit.data, "decision_rationale", json!(rationale));
        }
        set_key(&mut unit.data, "decided_by", json!(role.name));
        unit.updated_at = now;
    }
    for (earlier, later) in &plan.merges {
        let unit = touched.entry(later.clone()).or_insert_with(|| scope.children[later].clone());
        let step = unit.step.clone().unwrap_or_default();
        unit.merged_into = Some(earlier.clone());
        unit.state = Some(StepState::Dropped);
        unit.status = pipeline::derive_status(cfg, &step, StepState::Dropped);
        unit.status_reason = format!("merged into {earlier}");
        unit.status_since = now;
        unit.updated_at = now;
    }

    let applied_items: Vec<Value> = plan.changes.iter().map(item_json).collect();
    let merged: Vec<Value> = plan.merges.iter().map(|(earlier, later)| json!({"id": later, "into": earlier})).collect();
    let rationale = plan
        .changes
        .iter()
        .filter_map(|c| c.rationale.as_deref())
        .collect::<Vec<_>>()
        .join("; ");
    let decision = DecisionRecord {
        id: 0,
        unit: parent.id.clone(),
        run,
        role: role.name.clone(),
        model: model.to_string(),
        prompt_sha: prompt_sha.map(str::to_string),
        input_ids: scope.children.keys().cloned().collect(),
        raw_output: output.to_string(),
        applied: json!({"items": applied_items, "merged": merged}),
        valid: true,
        fallback: false,
        rationale,
        latency_ms,
        cost_usd: cost,
        at: now,
    };
    let event = EventRecord::new(
        EventKind::Ledger,
        "agent",
        format!("decision applied: {} items, {} merged", plan.changes.len(), plan.merges.len()),
    )
    .at(now)
    .unit(parent.id.clone())
    .data(json!({"role": role.name, "model": model, "items": applied_items, "merged": merged}));

    let units: Vec<Unit> = touched.into_values().collect();
    let decision_id = store
        .apply_unit_updates(&units, &[event], &decision)
        .map_err(|e| format!("{e:#}"))?;
    Ok(Applied { decision_id, items: plan.changes.len(), merged: plan.merges.len() })
}

/// Apply the role's fallback after the answer stayed invalid (DESIGN-ROLES §5.3). A fallback is
/// one of:
///
/// - `route:<tier>`: every child without a tier gets that tier (its outcome is the role's first
///   declared outcome, so the children proceed);
/// - `keep` (or an empty fallback): nothing changes;
/// - `hold:<reason>` (or `hold`): nothing changes, and the returned outcome is `hold:<reason>`, so
///   the caller holds the unit.
///
/// Writes one decision row (valid = false, fallback = true, the raw output and the validator's
/// errors) and one `Supervisor` event, in one transaction. Returns the outcome to route by.
#[allow(clippy::too_many_arguments)] // see apply_decision
pub fn apply_fallback(
    store: &mut Store,
    cfg: &ConfigSet,
    parent: &Unit,
    role: &Role,
    raw: &str,
    errors: &[String],
    run: Option<i64>,
    model: &str,
    prompt_sha: Option<&str>,
    now: DateTime<Utc>,
) -> Result<String> {
    let scope = scope(store, parent)?;
    let configured = role.fallback.trim();
    let fallback = if configured.is_empty() { "keep" } else { configured };
    let first_declared = cfg.role_outcomes(role).into_iter().next().unwrap_or_else(|| "done".to_string());

    let mut touched: BTreeMap<String, Unit> = BTreeMap::new();
    let mut note = String::new();
    let outcome = if let Some(tier) = fallback.strip_prefix("route:").map(str::trim) {
        if cfg.tier(tier).is_some() {
            for (id, child) in &scope.children {
                if child.tier.is_none() && awaits_decision(cfg, role, child) {
                    let mut unit = child.clone();
                    unit.tier = Some(tier.to_string());
                    set_key(&mut unit.data, "decided_by", json!(role.name));
                    set_key(&mut unit.data, "decision_rationale", json!(format!("fallback route:{tier}")));
                    unit.updated_at = now;
                    touched.insert(id.clone(), unit);
                }
            }
        } else {
            note = format!("route target '{tier}' is not defined in tiers.toml; nothing changed");
        }
        first_declared
    } else if fallback == "hold" || fallback.starts_with("hold:") {
        let reason = fallback.strip_prefix("hold:").map(str::trim).filter(|r| !r.is_empty()).unwrap_or("held");
        format!("hold:{reason}")
    } else {
        if fallback != "keep" {
            note = format!("unknown fallback '{fallback}'; treated as keep");
        }
        first_declared
    };

    let first = errors.first().cloned().unwrap_or_default();
    let applied_items: Vec<Value> = touched.values().map(|u| json!({"id": u.id, "tier": u.tier})).collect();
    let decision = DecisionRecord {
        id: 0,
        unit: parent.id.clone(),
        run,
        role: role.name.clone(),
        model: model.to_string(),
        prompt_sha: prompt_sha.map(str::to_string),
        input_ids: scope.children.keys().cloned().collect(),
        raw_output: raw.to_string(),
        applied: json!({"fallback": fallback, "items": applied_items, "note": note}),
        valid: false,
        fallback: true,
        rationale: errors.join("; "),
        latency_ms: None,
        cost_usd: None,
        at: now,
    };
    let event = EventRecord::new(
        EventKind::Supervisor,
        "agent",
        format!("decision fallback: {fallback}: {first}"),
    )
    .at(now)
    .unit(parent.id.clone())
    .data(json!({"role": role.name, "fallback": fallback, "errors": errors, "outcome": outcome}));

    let units: Vec<Unit> = touched.into_values().collect();
    store.apply_unit_updates(&units, &[event], &decision)?;
    Ok(outcome)
}
