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

/// Id of the single Port unit for an issue: `<issue_id>-port`.
pub fn port_id(unit_id: &str) -> String {
    let base = kads_core::records::issue_id(unit_id);
    format!("{base}-port")
}

/// Queues the port job for `unit_id` and marks the original port-pending.
///
/// Idempotent per issue. If the port unit exists and is open, only its `target_base` and
/// `reason` change, so the issue keeps one integration request. If it is final, the same
/// unit is reopened to Queued. A Port unit cannot itself be ported, so that is an error.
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
        bail!("unit {unit_id} is a port unit; it cannot be ported again");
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
            port.data = json!({
                "original": unit_id,
                "target_base": target_base,
                "reason": reason,
                "source_branch": original.branch,
                "source_head": original.data.get("head_after").cloned().unwrap_or(Value::Null),
            });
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
