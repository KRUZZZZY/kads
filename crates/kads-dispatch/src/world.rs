//! The state one dispatch tick reads. `World::load` assembles it from the store; tests build it
//! by hand, so the gates never touch SQLite directly.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kads_core::records::{Rest, SessionRecord, Unit};
use kads_quota::QuotaView;
use kads_store::{Result, Store, StoreError};

/// Host resources sampled for the tick. Gaming mode lowers the RAM floor.
/// lane -> (last dispatch, units started), as stored in `lanes_runtime`.
pub type LaneRuntime = BTreeMap<String, (Option<DateTime<Utc>>, u32)>;

#[derive(Debug, Clone, Default)]
pub struct Resources {
    pub ram_avail_gb: Option<f64>,
    pub disk_free_gb: Option<f64>,
    pub gaming: bool,
}

/// The units of a [`World`] (D-105): shared with the store's parsed copy, so loading a world does not
/// copy every unit. It reads like a `Vec<Unit>`; a change through it copies the units first
/// (`Arc::make_mut`), so the store's copy is never changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Units(Arc<Vec<Unit>>);

impl Units {
    pub fn shared(units: Arc<Vec<Unit>>) -> Units {
        Units(units)
    }
}

impl std::ops::Deref for Units {
    type Target = Vec<Unit>;
    fn deref(&self) -> &Vec<Unit> {
        &self.0
    }
}

impl std::ops::DerefMut for Units {
    fn deref_mut(&mut self) -> &mut Vec<Unit> {
        Arc::make_mut(&mut self.0)
    }
}

impl From<Vec<Unit>> for Units {
    fn from(units: Vec<Unit>) -> Units {
        Units(Arc::new(units))
    }
}

impl FromIterator<Unit> for Units {
    fn from_iter<I: IntoIterator<Item = Unit>>(iter: I) -> Units {
        Units(Arc::new(iter.into_iter().collect()))
    }
}

impl<'a> IntoIterator for &'a Units {
    type Item = &'a Unit;
    type IntoIter = std::slice::Iter<'a, Unit>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl IntoIterator for Units {
    type Item = Unit;
    type IntoIter = std::vec::IntoIter<Unit>;
    fn into_iter(self) -> Self::IntoIter {
        Arc::unwrap_or_clone(self.0).into_iter()
    }
}

#[derive(Debug, Clone)]
pub struct World {
    pub now: DateTime<Utc>,
    pub units: Units,
    pub running: Vec<SessionRecord>,
    pub quota: QuotaView,
    pub rests: Vec<Rest>,
    /// `signal.<name>` kv keys; the value "true" or "1" means on.
    pub signals: BTreeMap<String, bool>,
    pub resources: Resources,
    pub lane_runtime: LaneRuntime,
    /// Merge trains running in the supervisor's process now (D-66). The store records a train only
    /// when it finishes, so the supervisor passes this in; `World::load` leaves it at zero.
    pub build_trains: usize,
}

impl World {
    pub fn load(store: &Store, now: DateTime<Utc>, resources: Resources) -> Result<World> {
        let units = Units::shared(store.units_shared()?);
        let mut running = store.running_sessions()?;
        // Sessions the live supervisor has dispatched that have no session row yet (claim or
        // prepare). The supervisor publishes them each cycle; any process counts them here, so
        // every reader's caps and displays agree with the supervisor's own (stream/observe).
        for e in store.live_in_flight(&kads_store::pid_exists)? {
            if !running.iter().any(|r| same_session(r, &e.record)) {
                running.push(e.record);
            }
        }
        let quota = QuotaView::load(store).map_err(|e| StoreError::Other(e.to_string()))?;
        let rests = store.rests()?;
        let signals = load_signals(store)?;
        let lane_runtime = load_lane_runtime(store)?;
        Ok(World { now, units, running, quota, rests, signals, resources, lane_runtime, build_trains: 0 })
    }
}

/// Whether two records stand for the same session: same lane and unit, and the same start (an
/// in-flight stand-in is stamped with the dispatch time, millisecond precision as stored).
pub fn same_session(a: &SessionRecord, b: &SessionRecord) -> bool {
    a.lane == b.lane && a.unit == b.unit && a.started.timestamp_millis() == b.started.timestamp_millis()
}

fn load_signals(store: &Store) -> Result<BTreeMap<String, bool>> {
    let mut stmt = store.conn().prepare("SELECT key, value FROM kv WHERE key LIKE 'signal.%'")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (key, value) = row?;
        let name = key.strip_prefix("signal.").unwrap_or(&key).to_string();
        out.insert(name, matches!(value.trim(), "true" | "1"));
    }
    Ok(out)
}

fn load_lane_runtime(store: &Store) -> Result<LaneRuntime> {
    let mut stmt = store.conn().prepare("SELECT lane, last_dispatch, units_started FROM lanes_runtime")?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (lane, last, started) = row?;
        let last = last.map(|s| parse_ts(&s)).transpose()?;
        let started = u32::try_from(started).map_err(|e| StoreError::Other(e.to_string()))?;
        out.insert(lane, (last, started));
    }
    Ok(out)
}

fn parse_ts(s: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| StoreError::Other(format!("bad timestamp '{s}': {e}")))
}
