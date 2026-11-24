//! Port jobs (F-180, F-181). An accepted fix that conflicts with the fix base is not merged
//! by the train. It is put back on the newest line by a Port unit: one per issue, so a
//! second conflict on the same issue updates the request instead of adding another one.

use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use kads_core::config::pipeline::StatusMap;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_store::Store;
use serde_json::{json, Value};

/// Id of the single Port unit for an issue: `<issue>-port`, where `<issue>` is the unit id with
/// every trailing `-port` / `-portN` alias stripped (`canonical_unit`, D-71). A unit that is
/// already a port of an issue (`X-port`, `X-port-port`, `X-port3`) therefore maps to the issue's
/// one port id `X-port` instead of growing another `-port` suffix. Only when that id is the unit's
/// own (a non-port unit whose id ends in `-port`) does a counter follow: `X-port2`, `X-port3`, ...
pub fn port_id(unit_id: &str) -> String {
    let base = kads_dispatch::engine::canonical_unit(unit_id);
    let mut pid = format!("{base}-port");
    let mut n = 2u32;
    while pid == unit_id {
        pid = format!("{base}-port{n}");
        n += 1;
    }
    pid
}

/// Queues the port job for `unit_id` and marks the original port-pending.
///
/// Idempotent per issue. If the port unit exists and is open, only its `target_base` and
/// `reason` change, so the issue keeps one integration request. If it is final, the same
/// unit is reopened to Queued. A Port unit is not ported again: it is sent back as a rework onto
/// the new base under its own id.
pub fn queue_port(
    store: &mut Store,
    unit_id: &str,
    reason: &str,
    target_base: &str,
    now: DateTime<Utc>,
) -> Result<String> {
    queue_port_with_map(store, None, unit_id, reason, target_base, now)
}

/// `queue_port`, and for a pipeline unit the position moves to the port-pending status's position
/// (D-51). `map` is None for the classic pipeline.
pub fn queue_port_with_map(
    store: &mut Store,
    map: Option<&StatusMap>,
    unit_id: &str,
    reason: &str,
    target_base: &str,
    now: DateTime<Utc>,
) -> Result<String> {
    let Some(mut original) = store.get_unit(unit_id)? else {
        bail!("no unit {unit_id}");
    };
    if original.kind == UnitKind::Port {
        // A port that conflicts again is rebased in place: it keeps its id and its round count,
        // and goes back to its lane as a rework onto the new base (as `route_conflict` does for a
        // train). A second port of a port (`X-port-port`) is never created.
        set_field(&mut original.data, "target_base", json!(target_base));
        set_field(&mut original.data, "reason", json!(reason));
        // D-108: the head this rebase starts from was accepted; the proof check compares the
        // rebase's change against it and carries its proof forward.
        if let Some(head) = original.data.get("head_after").cloned().filter(|h| h.as_str().is_some_and(|s| !s.is_empty())) {
            set_field(&mut original.data, "source_head", head);
        }
        original.updated_at = now;
        store.upsert_unit(&original)?;
        let why = format!("{reason}; rebase onto {target_base}");
        match map {
            Some(map) => store.set_status_synced(unit_id, UnitStatus::Rework, &why, "train", now, map)?,
            None => store.set_status(unit_id, UnitStatus::Rework, &why, "train", now)?,
        }
        record_port_event(store, now, unit_id, &format!("port {unit_id} rebased in place: {reason}"))?;
        return Ok(unit_id.to_string());
    }
    let pid = port_id(unit_id);
    if pid == original.id {
        bail!("unit {unit_id} collides with its own port id");
    }

    match store.get_unit(&pid)? {
        Some(mut port) => {
            set_field(&mut port.data, "target_base", json!(target_base));
            set_field(&mut port.data, "reason", json!(reason));
            port.updated_at = now;
            // D-151: a parent that became CI, urgent or pinned since its port was made passes that on.
            inherit_signals(&mut port, &original);
            let reopened = port.status.is_final();
            if reopened {
                port.status = UnitStatus::Queued;
                port.status_reason = format!("reopened: {reason}");
                port.status_since = now;
            }
            store.upsert_unit(&port)?;
            let what = if reopened { "reopened" } else { "updated" };
            record_port_event(store, now, &pid, &format!("port {pid} {what}: {reason}"))?;
        }
        None => {
            let mut port = Unit::new(
                pid.clone(),
                UnitKind::Port,
                format!("Port: {}", original.title),
                now,
            );
            port.priority = original.priority;
            // Rounds are shared per issue across ports (DESIGN §1): the port starts from the
            // original's round count, so the round cap of the review counts the issue's sessions,
            // and `round_base` marks where the port's own rounds begin.
            port.round = original.round;
            port.round_base = original.round;
            // D-108: the port stands on the original's rung (an escalation never drops it to the
            // bottom of the ladder) and keeps its strength floor.
            port.tier = original.tier.clone();
            port.min_strength = original.min_strength;
            // D-107: the port's branch carries the original's fix, so its fixers' families stay
            // excluded from reviewing it.
            let mut fix_models: Vec<Value> =
                original.data.get("fix_models").and_then(Value::as_array).cloned().unwrap_or_default();
            if let Some(m) = original.data.get("fixer_model").filter(|m| m.as_str().is_some_and(|s| !s.is_empty())) {
                if !fix_models.contains(m) {
                    fix_models.push(m.clone());
                }
            }
            port.data = json!({
                "fix_models": fix_models,
                "original": unit_id,
                "target_base": target_base,
                "reason": reason,
                "source_branch": original.branch,
                "source_head": original.data.get("head_after").cloned().unwrap_or(Value::Null),
            });
            // D-151: the port ranks as its parent does (a CI fix's port is still a CI fix).
            inherit_signals(&mut port, &original);
            store.upsert_unit(&port)?;
            record_port_event(store, now, &pid, &format!("port {pid} queued: {reason}"))?;
        }
    }

    // The original keeps its data but points at the port unit. The status write comes last
    // because set_status reloads the unit from the store.
    set_field(&mut original.data, "port_unit", json!(pid));
    original.updated_at = now;
    store.upsert_unit(&original)?;
    match map {
        Some(map) => store.set_status_synced(unit_id, UnitStatus::PortPending, reason, "train", now, map)?,
        None => store.set_status(unit_id, UnitStatus::PortPending, reason, "train", now)?,
    }
    Ok(pid)
}

/// The `data` flags the ranking terms read as booleans (`terra`, `pinned`).
const INHERITED_FLAGS: &[&str] = &["terra", "pinned"];

/// D-151: give a port every ranking signal of the unit it ports, never weakening one it has. A port
/// carries its parent's fix onto the new base, so it is as urgent as that fix: `ci` and `urgent`
/// (unit fields, the `ci` and `urgent` ranking terms and the `ci` band kind), `data.terra` and
/// `data.pinned` (the `terra` and `pinned` terms), `data.clef_rank` (the `clef` term, the higher of
/// the two), `priority` (the lower, i.e. more urgent, of the two) and the tier when the port has none
/// (a port's tier is otherwise its own: escalation may have moved it). `min_strength`, rounds and
/// the fixer families are set once at creation and not touched here. Returns the names of the
/// signals that changed; empty when the port already ranks at least as its parent.
pub fn inherit_signals(port: &mut Unit, parent: &Unit) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if parent.ci && !port.ci {
        port.ci = true;
        changed.push("ci");
    }
    if parent.urgent && !port.urgent {
        port.urgent = true;
        changed.push("urgent");
    }
    if parent.priority < port.priority {
        port.priority = parent.priority;
        changed.push("priority");
    }
    if port.tier.is_none() && parent.tier.is_some() {
        port.tier = parent.tier.clone();
        changed.push("tier");
    }
    let flag = |u: &Unit, k: &str| u.data.get(k).and_then(Value::as_bool).unwrap_or(false);
    for &k in INHERITED_FLAGS {
        if flag(parent, k) && !flag(port, k) {
            set_field(&mut port.data, k, json!(true));
            changed.push(k);
        }
    }
    let rank = |u: &Unit| u.data.get("clef_rank").and_then(Value::as_f64).filter(|r| (0.0..=1.0).contains(r));
    if let Some(r) = rank(parent) {
        if rank(port).is_none_or(|mine| r > mine) {
            set_field(&mut port.data, "clef_rank", json!(r));
            changed.push("clef_rank");
        }
    }
    changed
}

/// D-151 backfill: every port unit waiting to be picked up (queued, rework or retry) whose parent
/// (`data.original`) is port-pending and points back at it (`data.port_unit`) gets the parent's
/// ranking signals ([`inherit_signals`]). Ports made before D-151 were queued with urgent and ci off
/// and ranked like ordinary work. Idempotent: a port that already ranks as its parent is not written.
/// One `train` event per changed port (actor `train`, `data.backfill = "port-signals"`). Returns the
/// ids of the changed ports. Running ports are left alone (their session owns the row).
pub fn backfill_port_signals(store: &mut Store, now: DateTime<Utc>) -> Result<Vec<String>> {
    let units = store.list_units()?;
    let by_id: std::collections::HashMap<&str, &Unit> = units.iter().map(|u| (u.id.as_str(), u)).collect();
    let mut fixed = Vec::new();
    for u in &units {
        if u.kind != UnitKind::Port || !matches!(u.status, UnitStatus::Queued | UnitStatus::Rework | UnitStatus::Retry) {
            continue;
        }
        let Some(parent) = u.data.get("original").and_then(Value::as_str).and_then(|id| by_id.get(id)) else {
            continue;
        };
        let points_back = parent.data.get("port_unit").and_then(Value::as_str) == Some(u.id.as_str());
        if parent.status != UnitStatus::PortPending || !points_back {
            continue;
        }
        let mut port = (*u).clone();
        let changed = inherit_signals(&mut port, parent);
        if changed.is_empty() {
            continue;
        }
        port.updated_at = now;
        store.upsert_unit(&port)?;
        store.append_event(
            &EventRecord::new(
                EventKind::Train,
                "train",
                format!("port {} takes its parent {}'s ranking signals: {} (D-151)", port.id, parent.id, changed.join(", ")),
            )
            .at(now)
            .unit(&port.id)
            .data(json!({ "port_unit": port.id, "original": parent.id, "inherited": changed, "backfill": "port-signals" })),
        )?;
        fixed.push(port.id);
    }
    Ok(fixed)
}

fn set_field(data: &mut Value, key: &str, value: Value) {
    if !data.is_object() {
        *data = json!({});
    }
    if let Some(map) = data.as_object_mut() {
        map.insert(key.to_string(), value);
    }
}

fn record_port_event(store: &Store, now: DateTime<Utc>, pid: &str, summary: &str) -> Result<()> {
    store.append_event(
        &EventRecord::new(EventKind::Train, "train", summary)
            .at(now)
            .unit(pid)
            .data(json!({ "port_unit": pid })),
    )?;
    Ok(())
}
