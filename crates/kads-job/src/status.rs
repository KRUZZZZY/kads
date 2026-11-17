//! The status writes of the built-in engines (D-51). A unit's status and its pipeline position
//! must agree for a pipeline unit (one with an explicit `step`): the engines write the status, and
//! these wrappers move the position with it in the same transaction, through the pipeline's
//! `[status_map]`. A classic unit (no step) is written exactly as before.

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::UnitStatus;
use kads_core::records::Unit;
use kads_store::{sync_position, Store};

/// `Store::set_status` for a built-in engine: a pipeline unit's position follows its new status.
pub fn set(
    store: &mut Store,
    cfg: &ConfigSet,
    id: &str,
    status: UnitStatus,
    reason: &str,
    actor: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    store.set_status_synced(id, status, reason, actor, now, &cfg.status_map())?;
    Ok(())
}

/// Moves a pipeline unit's position to the one its current status maps to, on a unit about to be
/// written in a single call (for example `Store::commit_accept`). A classic unit is left alone.
pub fn sync_unit(cfg: &ConfigSet, unit: &mut Unit) {
    sync_position(unit, &cfg.status_map());
}

/// `Store::claim_unit` for a built-in engine: a pipeline unit's position follows the new status.
pub fn claim(
    store: &mut Store,
    cfg: &ConfigSet,
    id: &str,
    lane: &str,
    from: &[UnitStatus],
    to: UnitStatus,
    now: DateTime<Utc>,
) -> Result<bool> {
    Ok(store.claim_unit_synced(id, lane, from, to, now, &cfg.status_map())?)
}
