//! SQLite store for KADS: schema migrations, the append-only event log, units, model
//! sessions, quota samples, account blocks, rests, gate results, kv, the accepted ledger
//! and control requests.
//!
//! Timestamps are stored as UTC RFC 3339 text with millisecond precision, so lexical
//! comparison in SQL is time comparison. A unit is stored as its whole JSON; the routing
//! columns are copied from it on every write.

mod inflight;
mod migrations;
mod repairs;
mod runs;
pub mod token;

pub use repairs::{
    RepairRecord, PENDING as REPAIR_PENDING, PROMOTED as REPAIR_PROMOTED, REJECTED as REPAIR_REJECTED, REVIEW as REPAIR_REVIEW, SET_ASIDE as REPAIR_SET_ASIDE,
    SUPERSEDED as REPAIR_SUPERSEDED,
};
pub use runs::DecisionFilter;
pub use inflight::{pid_exists, InFlight, InFlightEntry, IN_FLIGHT_KEY, PHASES};

/// The run-record keys the MCP tools own (DESIGN-ROLES §8). A write through MCP may set only these;
/// the run's writer keeps them from the stored record when it finishes the run.
pub const MCP_OWNED_KEYS: &[&str] = &["submitted_result", "submitted_at", "progress", "evidence"];

/// The end given to a limit block stored with neither a window nor an end (D-98).
pub const ENDLESS_LIMIT_DEFAULT_S: i64 = 600;

/// Session end states that mean the start failed (not the work: a review verdict is not here).
/// Shared by `kads health` (a lane failing) and the lane rest's back-off (`kads-job` `rest_scope`).
pub const FAILED_SESSION_STATES: &[&str] = &["driver-error", "killed", "transient", "lost", "refused"];

use std::cell::RefCell;
use std::sync::Arc;
use std::fmt::Display;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::pipeline::StatusMap;
use kads_core::model::{BlockKind, EventKind, StepState, UnitStatus, Verdict, WindowKind};
use kads_core::records::{
    AcceptedRow, AccountBlock, EventRecord, GateResult, QuotaSample, Rest, SessionRecord, Unit,
};
use rusqlite::types::{Type, Value};
use rusqlite::{
    params, params_from_iter, Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior,
};
use serde_json::json;

/// Gate ticks kept by `record_tick`.
const TICKS_KEPT: i64 = 500;

#[derive(thiserror::Error, Debug)]
pub enum StoreError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Return shape of `Store::last_tick`: (tick number, tick time, gate results).
pub type LastTick = (i64, DateTime<Utc>, Vec<GateResult>);

/// Filter for `Store::events`. `since` is inclusive and `until` exclusive. With `limit`, the
/// newest `limit` matching rows are returned; the result is always in ascending id order.
#[derive(Default, Clone, Debug)]
pub struct EventFilter {
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub lane: Option<String>,
    pub unit: Option<String>,
    pub kind: Option<EventKind>,
    pub limit: Option<usize>,
    /// Only events whose id is greater (D-105: a reader with a cursor reads what is new, through
    /// the primary key, instead of the whole log).
    pub after_id: Option<i64>,
}

pub struct Store {
    conn: Connection,
    /// The parsed `units` table at a `units_version` value (D-105). `list_units` answers from it
    /// while the version is unchanged, instead of reading and parsing every unit row again.
    units_cache: RefCell<Option<(i64, Arc<Vec<Unit>>)>>,
}

/// The read aids of D-105, created when missing, outside the numbered migrations, so an older binary
/// still opens the store (it keeps the counter running and the index current, and ignores both):
/// - the `units_version` table and its triggers: one row whose counter every insert, update and
///   delete on `units` raises, from any connection or process, so a reader can tell in one tiny query
///   whether the units it parsed are still current;
/// - an index for `latest_samples`, whose per-(account, window) newest-row subquery otherwise scans
///   the whole sample table once per row (0.2 s of CPU per call at 2,400 samples);
/// - indexes on events by kind and id, and by kind and time: "the newest N of a kind" (the flow
///   status in every health check) otherwise walks the whole log backwards when that kind is rare,
///   and "a kind since a time" (each job's last summary) otherwise reads every event of the kind.
const READ_AIDS_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_quota_samples_latest ON quota_samples(account, window, observed_at, id);
CREATE INDEX IF NOT EXISTS idx_events_kind_id ON events(kind, id);
CREATE INDEX IF NOT EXISTS idx_events_kind_at ON events(kind, at);
CREATE TABLE IF NOT EXISTS units_version (id INTEGER PRIMARY KEY CHECK (id = 1), n INTEGER NOT NULL);
INSERT OR IGNORE INTO units_version (id, n) VALUES (1, 0);
CREATE TRIGGER IF NOT EXISTS units_version_ins AFTER INSERT ON units
    BEGIN UPDATE units_version SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS units_version_upd AFTER UPDATE ON units
    BEGIN UPDATE units_version SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER IF NOT EXISTS units_version_del AFTER DELETE ON units
    BEGIN UPDATE units_version SET n = n + 1 WHERE id = 1; END;
";

/// The triggers and the index [`READ_AIDS_SQL`] creates.
const READ_AIDS_OBJECTS: i64 = 6;

impl Store {
    /// Open (creating it and its parent directory if needed) a file database in WAL mode,
    /// then apply pending migrations.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .map_err(|e| StoreError::Other(format!("cannot create {}: {e}", dir.display())))?;
        }
        let conn = Connection::open(path)?;
        let mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::Other(format!("journal_mode is '{mode}', expected 'wal'")));
        }
        configure(&conn)?;
        let mut store = Store::wrap(conn);
        store.migrate()?;
        store.ensure_read_aids()?;
        store.ensure_session_columns()?;
        Ok(store)
    }

    /// Open an in-memory database and apply migrations (no WAL: there is no file).
    pub fn open_in_memory() -> Result<Store> {
        let conn = Connection::open_in_memory()?;
        configure(&conn)?;
        let mut store = Store::wrap(conn);
        store.migrate()?;
        store.ensure_read_aids()?;
        store.ensure_session_columns()?;
        Ok(store)
    }

    /// Open an existing, already migrated file read-only: no create, no WAL change, no
    /// migrations. Errors when the file is missing or its schema is older than this build, so
    /// the caller never reads a half-migrated database. Any write through the handle fails.
    pub fn open_read_only(path: &Path) -> Result<Store> {
        if !path.is_file() {
            return Err(StoreError::Other(format!("no store at {}", path.display())));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(Duration::from_millis(2000))?;
        let store = Store::wrap(conn);
        let latest = migrations::MIGRATIONS.len() as i64;
        // Fallible here: a reader that opens while a writer holds the lock (WAL recovery after a
        // restart, an exclusive transaction) gets SQLITE_BUSY past the timeout. The infallible
        // `schema_version` panicked there and killed the status window's worker thread, which
        // then showed "loading…" for good (2026-11-26).
        let current = store.try_schema_version()?;
        if current < latest {
            return Err(StoreError::Other(format!(
                "store schema {current} is older than this build ({latest}); run any kads command once to migrate"
            )));
        }
        Ok(store)
    }

    fn wrap(conn: Connection) -> Store {
        Store { conn, units_cache: RefCell::new(None) }
    }

    /// Create the D-105 read aids ([`READ_AIDS_SQL`]) when any is missing. A store that has them all
    /// is not written to.
    fn ensure_read_aids(&self) -> Result<()> {
        let present: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN \
             ('units_version_ins', 'units_version_upd', 'units_version_del', 'idx_quota_samples_latest', \
              'idx_events_kind_id', 'idx_events_kind_at')",
            [],
            |r| r.get(0),
        )?;
        if present == READ_AIDS_OBJECTS && self.units_version().is_some() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(READ_AIDS_SQL)?;
        tx.commit()?;
        Ok(())
    }

    /// The committed `units_version` counter, or None when the store has none (a read-only handle
    /// on a store no current binary has opened for writing) or the connection is inside a
    /// transaction, whose uncommitted unit writes must never be cached.
    fn units_version(&self) -> Option<i64> {
        if !self.conn.is_autocommit() {
            return None;
        }
        self.conn
            .query_row("SELECT n FROM units_version WHERE id = 1", [], |r| r.get(0))
            .ok()
    }

    fn migrate(&mut self) -> Result<()> {
        let latest = migrations::MIGRATIONS.len() as i64;
        let current = self.schema_version();
        if current > latest {
            return Err(StoreError::Other(format!(
                "database schema version {current} is newer than this build supports ({latest})"
            )));
        }
        for (i, sql) in migrations::MIGRATIONS.iter().enumerate() {
            let target = i as i64 + 1;
            // Immediate: a second opener waits here and then sees the version already bumped.
            let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let applied: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
            if applied < target {
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", target)?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// Number of migrations applied (`PRAGMA user_version`), or the error (e.g. SQLITE_BUSY).
    pub fn try_schema_version(&self) -> Result<i64> {
        Ok(self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    /// Number of migrations applied (`PRAGMA user_version`).
    pub fn schema_version(&self) -> i64 {
        self.conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .expect("PRAGMA user_version cannot fail on an open connection")
    }

    /// Escape hatch for later crates; prefer the typed methods.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    // ----- events (append-only) -------------------------------------------------------

    /// Append an event. `rec.id` is ignored; the new row id is returned.
    pub fn append_event(&self, rec: &EventRecord) -> Result<i64> {
        insert_event(&self.conn, rec)
    }

    /// Largest event id, 0 when the log is empty. Ids only grow (AUTOINCREMENT), so a change
    /// since the last read shows as a larger value: the GUI's cheap change probe.
    pub fn max_event_id(&self) -> Result<i64> {
        let id: i64 =
            self.conn.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0))?;
        Ok(id)
    }

    pub fn events(&self, f: &EventFilter) -> Result<Vec<EventRecord>> {
        let mut sql = format!("SELECT {EVENT_COLS} FROM events WHERE 1=1");
        let mut args: Vec<Value> = Vec::new();
        if let Some(since) = f.since {
            args.push(Value::Text(ts(&since)));
            sql.push_str(&format!(" AND at >= ?{}", args.len()));
        }
        if let Some(until) = f.until {
            args.push(Value::Text(ts(&until)));
            sql.push_str(&format!(" AND at < ?{}", args.len()));
        }
        if let Some(lane) = &f.lane {
            args.push(Value::Text(lane.clone()));
            sql.push_str(&format!(" AND lane = ?{}", args.len()));
        }
        if let Some(unit) = &f.unit {
            args.push(Value::Text(unit.clone()));
            sql.push_str(&format!(" AND unit = ?{}", args.len()));
        }
        if let Some(kind) = f.kind {
            args.push(Value::Text(kind.as_str().to_string()));
            sql.push_str(&format!(" AND kind = ?{}", args.len()));
        }
        if let Some(after) = f.after_id {
            args.push(Value::Integer(after));
            sql.push_str(&format!(" AND id > ?{}", args.len()));
        }
        // With a limit we need the newest rows, so read descending and flip afterwards.
        let newest_first = f.limit.is_some();
        sql.push_str(if newest_first { " ORDER BY id DESC" } else { " ORDER BY id ASC" });
        if let Some(limit) = f.limit {
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            sql.push_str(&format!(" LIMIT ?{}", args.len()));
        }
        let mut rows = query_rows(&self.conn, &sql, params_from_iter(args), event_from_row)?;
        if newest_first {
            rows.reverse();
        }
        Ok(rows)
    }

    // ----- units ----------------------------------------------------------------------

    /// Insert or replace a unit (whole JSON plus routing columns).
    pub fn upsert_unit(&self, unit: &Unit) -> Result<()> {
        write_unit(&self.conn, unit)
    }

    pub fn get_unit(&self, id: &str) -> Result<Option<Unit>> {
        let json: Option<String> = self
            .conn
            .query_row("SELECT json FROM units WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        json.map(|j| serde_json::from_str(&j).map_err(StoreError::from)).transpose()
    }

    /// Every unit, in id order. Answered from the parsed copy while `units_version` shows no unit
    /// write since it was read (D-105): the supervisor lists all units several times per cycle.
    pub fn list_units(&self) -> Result<Vec<Unit>> {
        Ok(Arc::unwrap_or_clone(self.units_shared()?))
    }

    /// [`Store::list_units`] without the copy: the parsed units shared with the cache (D-105). A
    /// unit is several kilobytes of JSON, so a reader that only filters or looks takes this.
    pub fn units_shared(&self) -> Result<Arc<Vec<Unit>>> {
        // The version is read before the rows: a write between the two leaves the copy tagged
        // older than its rows, which only costs one more read, never a stale answer.
        let Some(version) = self.units_version() else {
            return Ok(Arc::new(query_units(&self.conn, "SELECT json FROM units ORDER BY id", [])?));
        };
        if let Some((at, units)) = self.units_cache.borrow().as_ref() {
            if *at == version {
                return Ok(Arc::clone(units));
            }
        }
        let units = Arc::new(query_units(&self.conn, "SELECT json FROM units ORDER BY id", [])?);
        *self.units_cache.borrow_mut() = Some((version, Arc::clone(&units)));
        Ok(units)
    }

    pub fn units_with_status(&self, statuses: &[UnitStatus]) -> Result<Vec<Unit>> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; statuses.len()].join(",");
        let sql = format!("SELECT json FROM units WHERE status IN ({marks}) ORDER BY id");
        query_units(&self.conn, &sql, params_from_iter(statuses.iter().map(|s| s.as_str())))
    }

    pub fn count_by_status(&self) -> Result<Vec<(UnitStatus, usize)>> {
        let rows: Vec<(String, i64)> = query_rows(
            &self.conn,
            "SELECT status, COUNT(*) FROM units GROUP BY status",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for (status, n) in rows {
            let status: UnitStatus = status.parse().map_err(StoreError::Other)?;
            let n = usize::try_from(n).map_err(|e| StoreError::Other(e.to_string()))?;
            out.push((status, n));
        }
        out.sort_by_key(|(s, _)| *s);
        Ok(out)
    }

    /// Set a unit's status in one transaction and log a `unit_status` event. A pipeline unit keeps
    /// its position: use [`Store::set_status_synced`] when the write may move one.
    pub fn set_status(
        &mut self,
        id: &str,
        status: UnitStatus,
        reason: &str,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.write_status(id, status, reason, actor, now, None)
    }

    /// `set_status`, and for a pipeline unit (one with an explicit `step`) the position moves with
    /// the status in the same write (D-51): the step and state the status maps to. A status the map
    /// does not name keeps the step and holds the unit. A classic unit (no step) is written as
    /// `set_status` writes it.
    pub fn set_status_synced(
        &mut self,
        id: &str,
        status: UnitStatus,
        reason: &str,
        actor: &str,
        now: DateTime<Utc>,
        map: &StatusMap,
    ) -> Result<()> {
        self.write_status(id, status, reason, actor, now, Some(map))
    }

    fn write_status(
        &mut self,
        id: &str,
        status: UnitStatus,
        reason: &str,
        actor: &str,
        now: DateTime<Utc>,
        map: Option<&StatusMap>,
    ) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut unit = load_unit(&tx, id)?;
        let old = unit.status;
        unit.status = status;
        unit.status_reason = reason.to_string();
        unit.status_since = now;
        unit.updated_at = now;
        let moved = map.and_then(|m| sync_position(&mut unit, m));
        write_unit(&tx, &unit)?;
        let mut data = json!({"from": old.as_str(), "to": status.as_str(), "reason": reason});
        if let (Some((step, state)), Some(obj)) = (moved, data.as_object_mut()) {
            obj.insert("step".into(), json!(step));
            obj.insert("state".into(), json!(state.as_str()));
        }
        let mut ev = EventRecord::new(
            EventKind::UnitStatus,
            actor,
            format!("{old} -> {status}: {reason}"),
        )
        .at(now)
        .unit(id)
        .data(data);
        if let Some(lane) = &unit.lane {
            ev = ev.lane(lane.as_str());
        }
        insert_event(&tx, &ev)?;
        tx.commit()?;
        Ok(())
    }

    /// Move a unit from one of `from` to `to` and take it for `lane`, in one transaction.
    /// Returns `false` (and changes nothing) when the unit is not in `from`. A missing unit
    /// is an error.
    pub fn claim_unit(
        &mut self,
        id: &str,
        lane: &str,
        from: &[UnitStatus],
        to: UnitStatus,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.claim_inner(id, lane, from, to, now, None)
    }

    /// `claim_unit`, with a pipeline unit's position moved to the one `to` maps to (D-51). See
    /// [`Store::set_status_synced`].
    pub fn claim_unit_synced(
        &mut self,
        id: &str,
        lane: &str,
        from: &[UnitStatus],
        to: UnitStatus,
        now: DateTime<Utc>,
        map: &StatusMap,
    ) -> Result<bool> {
        self.claim_inner(id, lane, from, to, now, Some(map))
    }

    fn claim_inner(
        &mut self,
        id: &str,
        lane: &str,
        from: &[UnitStatus],
        to: UnitStatus,
        now: DateTime<Utc>,
        map: Option<&StatusMap>,
    ) -> Result<bool> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut unit = load_unit(&tx, id)?;
        if !from.contains(&unit.status) {
            return Ok(false);
        }
        let old = unit.status;
        unit.status = to;
        unit.lane = Some(lane.to_string());
        unit.status_since = now;
        unit.updated_at = now;
        let moved = map.and_then(|m| sync_position(&mut unit, m));
        write_unit(&tx, &unit)?;
        let mut data = json!({"from": old.as_str(), "to": to.as_str(), "lane": lane});
        if let (Some((step, state)), Some(obj)) = (moved, data.as_object_mut()) {
            obj.insert("step".into(), json!(step));
            obj.insert("state".into(), json!(state.as_str()));
        }
        let ev = EventRecord::new(
            EventKind::UnitStatus,
            lane,
            format!("{old} -> {to}: claimed by {lane}"),
        )
        .at(now)
        .unit(id)
        .lane(lane)
        .data(data);
        insert_event(&tx, &ev)?;
        tx.commit()?;
        Ok(true)
    }

    /// Move a unit from `(step, from)` to `(step, to)` and, when given, take it for `lane`, in one
    /// transaction. Returns `false` (and changes nothing) when the unit is not at `step` in state
    /// `from`, so a second claim of the same position loses. A missing unit is an error. The
    /// unit's `status` is not touched here: the caller derives it from the pipeline.
    pub fn claim_position(
        &mut self,
        unit_id: &str,
        step: &str,
        from: StepState,
        to: StepState,
        lane: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut unit = load_unit(&tx, unit_id)?;
        if unit.step.as_deref() != Some(step) || unit.state != Some(from) {
            return Ok(false);
        }
        let (old_step, old_state) = (unit.step.clone(), unit.state);
        unit.step = Some(step.to_string());
        unit.state = Some(to);
        if let Some(lane) = lane {
            unit.lane = Some(lane.to_string());
        }
        unit.updated_at = now;
        write_unit(&tx, &unit)?;
        let actor = lane.unwrap_or("agent");
        let mut ev = EventRecord::new(
            EventKind::UnitStatus,
            actor,
            format!(
                "{unit_id}: {}/{} -> {step}/{} (claimed by {actor})",
                old_step.as_deref().unwrap_or("-"),
                old_state.map_or("-", |s| s.as_str()),
                to.as_str()
            ),
        )
        .at(now)
        .unit(unit_id)
        .data(json!({
            "from_step": old_step,
            "from_state": old_state.map(|s| s.as_str()),
            "to_step": step,
            "to_state": to.as_str(),
            "lane": lane,
        }));
        if let Some(lane) = lane {
            ev = ev.lane(lane);
        }
        insert_event(&tx, &ev)?;
        tx.commit()?;
        Ok(true)
    }

    // ----- sessions -------------------------------------------------------------------

    /// Record a session start. `rec.id` is ignored; the new id is returned.
    pub fn start_session(&self, s: &SessionRecord) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO sessions (unit, lane, role, purpose, account, model, adapter, started, \
             finished, state, rc, run_dir, cost_usd, input_tokens, output_tokens, pid, detail) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                s.unit,
                s.lane,
                s.role.as_str(),
                s.purpose,
                s.account,
                s.model,
                s.adapter,
                ts(&s.started),
                s.finished.as_ref().map(ts),
                s.state,
                s.rc,
                s.run_dir,
                s.cost_usd,
                opt_i64(s.input_tokens)?,
                opt_i64(s.output_tokens)?,
                s.pid.map(i64::from),
                s.detail,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Record how a session ended. Errors if no session has this id.
    #[allow(clippy::too_many_arguments)] // signature fixed by the store contract
    pub fn finish_session(
        &self,
        id: i64,
        state: &str,
        rc: Option<i32>,
        finished: DateTime<Utc>,
        cost_usd: Option<f64>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        detail: &str,
    ) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE sessions SET state = ?1, rc = ?2, finished = ?3, cost_usd = ?4, \
             input_tokens = ?5, output_tokens = ?6, detail = ?7 WHERE id = ?8",
            params![
                state,
                rc,
                ts(&finished),
                cost_usd,
                opt_i64(input_tokens)?,
                opt_i64(output_tokens)?,
                detail,
                id,
            ],
        )?;
        if n == 0 {
            return Err(StoreError::Other(format!("no session {id}")));
        }
        Ok(())
    }

    /// Add `sessions.memory_peak` (bytes; D-115) when the store lacks it. Like the read aids, an
    /// idempotent change at open rather than a numbered migration, so an older binary still opens
    /// the store (it never names the column).
    fn ensure_session_columns(&self) -> Result<()> {
        let has: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'memory_peak'",
            [],
            |r| r.get(0),
        )?;
        if has == 0 {
            // Two processes opening a store at once may both try; the second finds the column there.
            if let Err(e) = self.conn.execute_batch("ALTER TABLE sessions ADD COLUMN memory_peak INTEGER") {
                if !e.to_string().contains("duplicate column") {
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }

    /// Record the peak memory (bytes) of the cgroup a session ran in (D-115: its systemd unit).
    pub fn set_session_memory_peak(&self, id: i64, bytes: u64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE sessions SET memory_peak = ?1 WHERE id = ?2",
            params![i64::try_from(bytes).unwrap_or(i64::MAX), id],
        )?;
        if n == 0 {
            return Err(StoreError::Other(format!("no session {id}")));
        }
        Ok(())
    }

    /// The recorded peak memory of a session, when one was recorded.
    pub fn session_memory_peak(&self, id: i64) -> Result<Option<u64>> {
        let v: Option<i64> = self.conn.query_row("SELECT memory_peak FROM sessions WHERE id = ?1", [id], |r| r.get(0))?;
        Ok(v.and_then(|v| u64::try_from(v).ok()))
    }

    pub fn running_sessions(&self) -> Result<Vec<SessionRecord>> {
        query_rows(
            &self.conn,
            &format!("SELECT {SESSION_COLS} FROM sessions WHERE state = 'running' ORDER BY id"),
            [],
            session_from_row,
        )
    }

    pub fn sessions_for_unit(&self, unit: &str) -> Result<Vec<SessionRecord>> {
        query_rows(
            &self.conn,
            &format!("SELECT {SESSION_COLS} FROM sessions WHERE unit = ?1 ORDER BY id"),
            params![unit],
            session_from_row,
        )
    }

    pub fn sessions_since(&self, since: DateTime<Utc>) -> Result<Vec<SessionRecord>> {
        query_rows(
            &self.conn,
            &format!("SELECT {SESSION_COLS} FROM sessions WHERE started >= ?1 ORDER BY id"),
            params![ts(&since)],
            session_from_row,
        )
    }

    // ----- quota ----------------------------------------------------------------------

    pub fn insert_sample(&self, q: &QuotaSample) -> Result<()> {
        self.conn.execute(
            "INSERT INTO quota_samples (account, window, used_pct, resets_at, observed_at, source) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                q.account,
                q.window.as_str(),
                q.used_pct,
                q.resets_at.as_ref().map(ts),
                ts(&q.observed_at),
                q.source,
            ],
        )?;
        Ok(())
    }

    /// Whether a sample of (account, window) observed at exactly `observed_at` is already stored
    /// (D-112: a file probe re-reads the same observation every pass).
    pub fn has_sample(&self, account: &str, window: WindowKind, observed_at: DateTime<Utc>) -> Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM quota_samples WHERE account = ?1 AND window = ?2 AND observed_at = ?3",
            params![account, window.as_str(), ts(&observed_at)],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// The newest sample (by `observed_at`, then insertion order) for each (account, window).
    pub fn latest_samples(&self) -> Result<Vec<QuotaSample>> {
        query_rows(
            &self.conn,
            "SELECT account, window, used_pct, resets_at, observed_at, source FROM quota_samples q \
             WHERE id = (SELECT q2.id FROM quota_samples q2 \
                         WHERE q2.account = q.account AND q2.window = q.window \
                         ORDER BY q2.observed_at DESC, q2.id DESC LIMIT 1) \
             ORDER BY account, window",
            [],
            quota_from_row,
        )
    }

    /// The newest sample of (account, window) observed strictly before `before`, if any.
    pub fn sample_before(
        &self,
        account: &str,
        window: WindowKind,
        before: DateTime<Utc>,
    ) -> Result<Option<QuotaSample>> {
        let rows = query_rows(
            &self.conn,
            "SELECT account, window, used_pct, resets_at, observed_at, source FROM quota_samples \
             WHERE account = ?1 AND window = ?2 AND observed_at < ?3 \
             ORDER BY observed_at DESC, id DESC LIMIT 1",
            params![account, window.as_str(), ts(&before)],
            quota_from_row,
        )?;
        Ok(rows.into_iter().next())
    }

    /// Every sample of (account, window) observed at or after `since`, oldest first. Feeds the
    /// pacing burn rate (kads-quota `pace.rs`).
    pub fn samples_since(&self, account: &str, window: WindowKind, since: DateTime<Utc>) -> Result<Vec<QuotaSample>> {
        query_rows(
            &self.conn,
            "SELECT account, window, used_pct, resets_at, observed_at, source FROM quota_samples \
             WHERE account = ?1 AND window = ?2 AND observed_at >= ?3 ORDER BY observed_at, id",
            params![account, window.as_str(), ts(&since)],
            quota_from_row,
        )
    }

    // ----- account blocks -------------------------------------------------------------

    /// Insert or update the block keyed by (account, kind, window); no window is stored as ''.
    ///
    /// A limit block with neither a window nor an end would never clear (no sample supersedes it,
    /// no time expires it), so it is stored with an end [`ENDLESS_LIMIT_DEFAULT_S`] after `set_at`
    /// and a warning event is logged (D-98).
    pub fn set_block(&self, b: &AccountBlock) -> Result<()> {
        let fixed;
        let mut b = b;
        if b.kind == BlockKind::Limit && b.window.is_none() && b.until.is_none() {
            fixed = AccountBlock { until: Some(b.set_at + chrono::Duration::seconds(ENDLESS_LIMIT_DEFAULT_S)), ..b.clone() };
            b = &fixed;
            self.append_event(
                &EventRecord::new(
                    EventKind::Limit,
                    "store",
                    format!(
                        "warning: limit on {} had no window and no end; it ends in {}m instead ({})",
                        b.account,
                        ENDLESS_LIMIT_DEFAULT_S / 60,
                        b.reason
                    ),
                )
                .at(b.set_at)
                .account(b.account.as_str())
                .data(json!({ "warning": "endless_limit", "until": b.until, "source": b.source })),
            )?;
        }
        self.conn.execute(
            "INSERT INTO account_blocks (account, kind, window, until, reason, source, set_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7) \
             ON CONFLICT(account, kind, window) DO UPDATE SET \
               until = excluded.until, reason = excluded.reason, \
               source = excluded.source, set_at = excluded.set_at",
            params![
                b.account,
                b.kind.as_str(),
                window_key(b.window),
                b.until.as_ref().map(ts),
                b.reason,
                b.source,
                ts(&b.set_at),
            ],
        )?;
        Ok(())
    }

    /// Remove one block. Returns `true` if a row was removed.
    pub fn clear_block(
        &self,
        account: &str,
        kind: BlockKind,
        window: Option<WindowKind>,
    ) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM account_blocks WHERE account = ?1 AND kind = ?2 AND window = ?3",
            params![account, kind.as_str(), window_key(window)],
        )?;
        Ok(n > 0)
    }

    pub fn blocks(&self) -> Result<Vec<AccountBlock>> {
        query_rows(
            &self.conn,
            "SELECT account, kind, window, until, reason, source, set_at FROM account_blocks \
             ORDER BY account, kind, window",
            [],
            block_from_row,
        )
    }

    // ----- rests ----------------------------------------------------------------------

    /// Insert or update a rest. An existing rest keeps the later of the two `until` values,
    /// and its reason goes with that `until`.
    pub fn set_rest(&self, r: &Rest) -> Result<()> {
        self.conn.execute(
            "INSERT INTO rests (target, until, reason) VALUES (?1,?2,?3) \
             ON CONFLICT(target) DO UPDATE SET \
               reason = CASE WHEN excluded.until > rests.until THEN excluded.reason ELSE rests.reason END, \
               until  = CASE WHEN excluded.until > rests.until THEN excluded.until  ELSE rests.until  END",
            params![r.target, ts(&r.until), r.reason],
        )?;
        Ok(())
    }

    /// Remove a rest. Returns `true` if a row was removed.
    pub fn clear_rest(&self, target: &str) -> Result<bool> {
        let n = self.conn.execute("DELETE FROM rests WHERE target = ?1", params![target])?;
        Ok(n > 0)
    }

    pub fn rests(&self) -> Result<Vec<Rest>> {
        query_rows(
            &self.conn,
            "SELECT target, until, reason FROM rests ORDER BY target",
            [],
            |r| {
                let until: String = r.get(1)?;
                Ok(Rest { target: r.get(0)?, until: col_ts(1, &until)?, reason: r.get(2)? })
            },
        )
    }

    /// How many of `lane`'s newest finished sessions failed to start in a row (states in
    /// [`FAILED_SESSION_STATES`]), looking at the newest ten. `kads health` and the lane rest's
    /// back-off both count with this, so the lane health calls failing is the one resting longest.
    /// A solo driver's subagent rows (purpose `subagent:<name>`, D-127) are not the lane's starts.
    pub fn lane_failed_in_a_row(&self, lane: &str) -> Result<usize> {
        let states: Vec<String> = query_rows(
            &self.conn,
            "SELECT state FROM sessions WHERE lane = ?1 AND finished IS NOT NULL AND purpose NOT LIKE 'subagent:%' \
             ORDER BY finished DESC, id DESC LIMIT 10",
            params![lane],
            |r| r.get::<_, String>(0),
        )?;
        Ok(states.iter().take_while(|s| FAILED_SESSION_STATES.contains(&s.as_str())).count())
    }

    /// When `model`'s newest stalled sessions ended, newest first, at most `limit` of them (D-175). A
    /// stall is a session the watchdog stopped for silence: state `killed` (the fix and review
    /// engines) or `stalled` (generic steps), detail `Quiet {..}` or `FirstEventTimeout {..}`. A
    /// wall-clock timeout is not counted: the session was producing output.
    pub fn recent_stalls(&self, model: &str, limit: usize) -> Result<Vec<DateTime<Utc>>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        query_rows(
            &self.conn,
            "SELECT finished FROM sessions WHERE model = ?1 AND finished IS NOT NULL \
             AND state IN ('killed', 'stalled') \
             AND (detail LIKE 'Quiet %' OR detail LIKE 'FirstEventTimeout %') \
             ORDER BY finished DESC, id DESC LIMIT ?2",
            params![model, limit],
            |r| {
                let at: String = r.get(0)?;
                col_ts(0, &at)
            },
        )
    }

    // ----- gate results ---------------------------------------------------------------

    /// Store one dispatch tick. The tick number is max(tick)+1; ticks older than the last
    /// `TICKS_KEPT` are deleted. A tick with no results stores no rows, so `last_tick`
    /// cannot see it.
    pub fn record_tick(&mut self, at: DateTime<Utc>, gates: &[GateResult]) -> Result<i64> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let tick: i64 =
            tx.query_row("SELECT COALESCE(MAX(tick), 0) + 1 FROM gate_results", [], |r| r.get(0))?;
        {
            let mut stmt =
                tx.prepare("INSERT INTO gate_results (tick, at, lane, json) VALUES (?1,?2,?3,?4)")?;
            for g in gates {
                stmt.execute(params![tick, ts(&at), g.lane, serde_json::to_string(g)?])?;
            }
        }
        tx.execute("DELETE FROM gate_results WHERE tick <= ?1", params![tick - TICKS_KEPT])?;
        tx.commit()?;
        Ok(tick)
    }

    /// The newest tick: (tick number, its time, its gate results in insertion order).
    pub fn last_tick(&self) -> Result<Option<LastTick>> {
        let latest: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT tick, at FROM gate_results ORDER BY tick DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((tick, at)) = latest else {
            return Ok(None);
        };
        let jsons: Vec<String> = query_rows(
            &self.conn,
            "SELECT json FROM gate_results WHERE tick = ?1 ORDER BY rowid",
            params![tick],
            |r| r.get(0),
        )?;
        let gates = jsons
            .iter()
            .map(|j| serde_json::from_str::<GateResult>(j).map_err(StoreError::from))
            .collect::<Result<Vec<_>>>()?;
        Ok(Some((tick, parse_ts(&at)?, gates)))
    }

    // ----- kv -------------------------------------------------------------------------

    pub fn kv_get(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .map_err(StoreError::from)
    }

    pub fn kv_set(&self, key: &str, value: &str, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO kv (key, value, updated_at) VALUES (?1,?2,?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, ts(&now)],
        )?;
        Ok(())
    }

    /// Set `key` only when it is not set yet: true when this call set it (D-156: one writer wins a
    /// claim between two processes, in one statement).
    pub fn kv_insert_new(&self, key: &str, value: &str, now: DateTime<Utc>) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT INTO kv (key, value, updated_at) VALUES (?1,?2,?3) ON CONFLICT(key) DO NOTHING",
            params![key, value, ts(&now)],
        )?;
        Ok(n == 1)
    }

    /// Every kv entry whose key starts with `prefix`, in key order, as (key, value).
    pub fn kv_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        query_rows(
            &self.conn,
            "SELECT key, value FROM kv WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
            params![prefix],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    pub fn kv_delete(&self, key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM kv WHERE key = ?1", params![key])?;
        Ok(())
    }

    // ----- accepted ledger ------------------------------------------------------------

    /// Append a row to the accepted ledger; returns its id.
    pub fn add_accepted(&self, a: &AcceptedRow) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO accepted (unit, branch, head, verdict, title, reviewer, kind, ci, at, batch_of) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                a.unit,
                a.branch,
                a.head,
                a.verdict.as_str(),
                a.title,
                a.reviewer,
                a.kind.as_str(),
                i64::from(a.ci),
                ts(&a.at),
                a.batch_of,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn accepted_rows(&self) -> Result<Vec<AcceptedRow>> {
        query_rows(
            &self.conn,
            "SELECT unit, branch, head, verdict, title, reviewer, kind, ci, at, batch_of \
             FROM accepted ORDER BY id",
            [],
            accepted_from_row,
        )
    }

    /// Commit one accepted unit in ONE transaction: the unit row, its accepted-ledger row, a
    /// `reviews` row (stage from `review_json["stage"]`, default "code") and the events. If any
    /// write fails, none of them is kept.
    pub fn commit_accept(
        &mut self,
        unit: &Unit,
        row: &AcceptedRow,
        review_json: &serde_json::Value,
        events: &[EventRecord],
    ) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_unit(&tx, unit)?;
        tx.execute(
            "INSERT INTO accepted (unit, branch, head, verdict, title, reviewer, kind, ci, at, batch_of) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                row.unit,
                row.branch,
                row.head,
                row.verdict.as_str(),
                row.title,
                row.reviewer,
                row.kind.as_str(),
                i64::from(row.ci),
                ts(&row.at),
                row.batch_of,
            ],
        )?;
        let stage = review_json
            .get("stage")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("code");
        let model = review_json
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        tx.execute(
            "INSERT INTO reviews (unit, round, stage, reviewer, model, verdict, at, json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                unit.id,
                i64::from(unit.round),
                stage,
                row.reviewer,
                model,
                row.verdict.as_str(),
                ts(&row.at),
                serde_json::to_string(review_json)?,
            ],
        )?;
        for event in events {
            insert_event(&tx, event)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Record one review verdict that did not accept the unit (REWORK, REJECT, an escalation, or a
    /// feature's code-stage accept) in `reviews`. An accept is written by [`Store::commit_accept`]
    /// in its own transaction. With both, `reviews` holds every verdict, so acceptance rates
    /// computed from it count the rejections too. `stage` is taken from `review_json["stage"]`
    /// (default "code").
    #[allow(clippy::too_many_arguments)]
    pub fn record_review(
        &self,
        unit: &str,
        round: u32,
        reviewer: &str,
        model: &str,
        verdict: &str,
        at: DateTime<Utc>,
        review_json: &serde_json::Value,
    ) -> Result<()> {
        let stage = review_json
            .get("stage")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("code");
        self.conn.execute(
            "INSERT INTO reviews (unit, round, stage, reviewer, model, verdict, at, json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                unit,
                i64::from(round),
                stage,
                reviewer,
                model,
                verdict,
                ts(&at),
                serde_json::to_string(review_json)?,
            ],
        )?;
        Ok(())
    }

    // ----- control requests -----------------------------------------------------------

    /// Queue a control request; returns its id.
    pub fn request_control(&self, request: &str, now: DateTime<Utc>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO control (at, request, done_at) VALUES (?1, ?2, NULL)",
            params![ts(&now), request],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Requests not yet marked done, oldest first, as (id, request).
    pub fn pending_control(&self) -> Result<Vec<(i64, String)>> {
        query_rows(
            &self.conn,
            "SELECT id, request FROM control WHERE done_at IS NULL ORDER BY id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Mark a request done. Errors if no request has this id.
    pub fn mark_control_done(&self, id: i64, now: DateTime<Utc>) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE control SET done_at = ?1 WHERE id = ?2",
            params![ts(&now), id],
        )?;
        if n == 0 {
            return Err(StoreError::Other(format!("no control request {id}")));
        }
        Ok(())
    }

    // ----- heartbeats (newest times) ----------------------------------------------------

    /// The newest session start, over all lanes or one lane. A dispatch counts too: its
    /// `lanes_runtime.last_dispatch` is written in the same tick, before the session row exists.
    pub fn last_session_start(&self, lane: Option<&str>) -> Result<Option<DateTime<Utc>>> {
        let from_sessions = match lane {
            None => self.max_text("SELECT MAX(started) FROM sessions", [])?,
            Some(lane) => {
                self.max_text("SELECT MAX(started) FROM sessions WHERE lane = ?1", params![lane])?
            }
        };
        let from_dispatch = match lane {
            None => self.max_text("SELECT MAX(last_dispatch) FROM lanes_runtime", [])?,
            Some(lane) => self.max_text(
                "SELECT MAX(last_dispatch) FROM lanes_runtime WHERE lane = ?1",
                params![lane],
            )?,
        };
        Ok([from_sessions, from_dispatch].into_iter().flatten().max())
    }

    /// The newest accepted-ledger row time.
    pub fn last_accept_at(&self) -> Result<Option<DateTime<Utc>>> {
        self.max_text("SELECT MAX(at) FROM accepted", [])
    }

    /// The newest finished merge train.
    pub fn last_train_finished(&self) -> Result<Option<DateTime<Utc>>> {
        self.max_text("SELECT MAX(finished) FROM trains", [])
    }

    /// The newest quota sample's observation time.
    pub fn last_quota_sample_at(&self) -> Result<Option<DateTime<Utc>>> {
        self.max_text("SELECT MAX(observed_at) FROM quota_samples", [])
    }

    /// `MAX` over one text timestamp column; NULL (no rows) is `None`.
    fn max_text(&self, sql: &str, args: impl rusqlite::Params) -> Result<Option<DateTime<Utc>>> {
        let text: Option<String> = self.conn.query_row(sql, args, |r| r.get(0))?;
        text.map(|t| parse_ts(&t)).transpose()
    }

    // ----- lane runtime ---------------------------------------------------------------

    /// Record a dispatch: sets `last_dispatch` and increments `units_started`.
    pub fn note_dispatch(&self, lane: &str, at: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO lanes_runtime (lane, last_dispatch, units_started) VALUES (?1, ?2, 1) \
             ON CONFLICT(lane) DO UPDATE SET last_dispatch = excluded.last_dispatch, \
               units_started = lanes_runtime.units_started + 1",
            params![lane, ts(&at)],
        )?;
        Ok(())
    }

    /// (last dispatch, units started) for a lane, or `None` if it never dispatched.
    pub fn lane_runtime(&self, lane: &str) -> Result<Option<(Option<DateTime<Utc>>, u32)>> {
        let row: Option<(Option<String>, i64)> = self
            .conn
            .query_row(
                "SELECT last_dispatch, units_started FROM lanes_runtime WHERE lane = ?1",
                params![lane],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(last, n)| -> Result<(Option<DateTime<Utc>>, u32)> {
            let last = last.map(|s| parse_ts(&s)).transpose()?;
            let n = u32::try_from(n).map_err(|e| StoreError::Other(e.to_string()))?;
            Ok((last, n))
        })
        .transpose()
    }
}

// ----- helpers ------------------------------------------------------------------------

/// Connection settings for every handle. Every write transaction starts immediate (it takes the
/// write lock when it begins): a deferred transaction that reads and then writes fails at once with
/// SQLITE_BUSY_SNAPSHOT (517) when another connection committed in between, and the busy timeout
/// does not wait in that case. Each session thread opens its own handle, so this path is live.
fn configure(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    Ok(())
}

/// Timestamp text: fixed-width UTC with milliseconds, so string order is time order.
fn ts(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| StoreError::Other(format!("bad timestamp '{s}': {e}")))
}

/// Window column value: '' when the block has no window.
fn window_key(w: Option<WindowKind>) -> &'static str {
    w.map_or("", |w| w.as_str())
}

fn opt_i64(v: Option<u64>) -> Result<Option<i64>> {
    v.map(|n| i64::try_from(n).map_err(|e| StoreError::Other(format!("{n} out of range: {e}"))))
        .transpose()
}

fn bad(idx: usize, msg: impl Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, msg.to_string().into())
}

fn col_ts(idx: usize, s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| bad(idx, e))
}

fn col_opt_ts(idx: usize, s: Option<String>) -> rusqlite::Result<Option<DateTime<Utc>>> {
    s.map(|s| col_ts(idx, &s)).transpose()
}

fn col_enum<T>(idx: usize, s: &str) -> rusqlite::Result<T>
where
    T: FromStr,
    T::Err: Display,
{
    s.parse::<T>().map_err(|e| bad(idx, e))
}

/// `Verdict::from_str` cannot parse the uppercase wire form, so verdicts go through
/// `parse_loose`.
fn col_verdict(idx: usize, s: &str) -> rusqlite::Result<Verdict> {
    Verdict::parse_loose(s).ok_or_else(|| bad(idx, format!("unknown verdict '{s}'")))
}

fn col_u64(idx: usize, v: Option<i64>) -> rusqlite::Result<Option<u64>> {
    v.map(|n| u64::try_from(n).map_err(|e| bad(idx, e))).transpose()
}

fn col_u32(idx: usize, v: Option<i64>) -> rusqlite::Result<Option<u32>> {
    v.map(|n| u32::try_from(n).map_err(|e| bad(idx, e))).transpose()
}

/// Run a query and map every row. Used for all multi-row reads.
fn query_rows<T, P, F>(conn: &Connection, sql: &str, params: P, map: F) -> Result<Vec<T>>
where
    P: rusqlite::Params,
    F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
{
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, map)?.collect::<rusqlite::Result<Vec<T>>>()?;
    Ok(rows)
}

fn query_units<P: rusqlite::Params>(conn: &Connection, sql: &str, params: P) -> Result<Vec<Unit>> {
    let jsons: Vec<String> = query_rows(conn, sql, params, |r| r.get(0))?;
    jsons
        .iter()
        .map(|j| serde_json::from_str::<Unit>(j).map_err(StoreError::from))
        .collect()
}

/// Moves a pipeline unit's position with its status (D-51). Returns the new `(step, state)`, or
/// None for a classic unit (no step), which is left alone. A status the map does not name keeps the
/// step and sets the state to held.
pub fn sync_position(unit: &mut Unit, map: &StatusMap) -> Option<(String, StepState)> {
    unit.step.as_ref()?;
    let (step, state) = match map.position(unit.status) {
        Some((step, state)) => (step, state),
        None => (unit.step.clone()?, StepState::Held),
    };
    unit.step = Some(step.clone());
    unit.state = Some(state);
    Some((step, state))
}

fn write_unit(conn: &Connection, u: &Unit) -> Result<()> {
    conn.execute(
        "INSERT INTO units (id, kind, status, tier, lane, priority, urgent, updated_at, json, \
           pipeline, step, state, parent) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) \
         ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, status = excluded.status, \
           tier = excluded.tier, lane = excluded.lane, priority = excluded.priority, \
           urgent = excluded.urgent, updated_at = excluded.updated_at, json = excluded.json, \
           pipeline = excluded.pipeline, step = excluded.step, state = excluded.state, \
           parent = excluded.parent",
        params![
            u.id,
            u.kind.as_str(),
            u.status.as_str(),
            u.tier,
            u.lane,
            u.priority,
            i64::from(u.urgent),
            ts(&u.updated_at),
            serde_json::to_string(u)?,
            u.pipeline,
            u.step,
            u.state.map(|s| s.as_str()),
            u.parent,
        ],
    )?;
    Ok(())
}

fn load_unit(conn: &Connection, id: &str) -> Result<Unit> {
    let json: Option<String> = conn
        .query_row("SELECT json FROM units WHERE id = ?1", params![id], |r| r.get(0))
        .optional()?;
    match json {
        Some(j) => Ok(serde_json::from_str(&j)?),
        None => Err(StoreError::Other(format!("no unit '{id}'"))),
    }
}

const EVENT_COLS: &str = "id, at, kind, lane, unit, account, actor, summary, data";

fn insert_event(conn: &Connection, rec: &EventRecord) -> Result<i64> {
    conn.execute(
        "INSERT INTO events (at, kind, lane, unit, account, actor, summary, data) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            ts(&rec.at),
            rec.kind.as_str(),
            rec.lane,
            rec.unit,
            rec.account,
            rec.actor,
            rec.summary,
            serde_json::to_string(&rec.data)?,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn event_from_row(r: &Row<'_>) -> rusqlite::Result<EventRecord> {
    let at: String = r.get(1)?;
    let kind: String = r.get(2)?;
    let data: String = r.get(8)?;
    Ok(EventRecord {
        id: r.get(0)?,
        at: col_ts(1, &at)?,
        kind: col_enum(2, &kind)?,
        lane: r.get(3)?,
        unit: r.get(4)?,
        account: r.get(5)?,
        actor: r.get(6)?,
        summary: r.get(7)?,
        data: serde_json::from_str(&data).map_err(|e| bad(8, e))?,
    })
}

const SESSION_COLS: &str = "id, unit, lane, role, purpose, account, model, adapter, started, \
     finished, state, rc, run_dir, cost_usd, input_tokens, output_tokens, pid, detail";

fn session_from_row(r: &Row<'_>) -> rusqlite::Result<SessionRecord> {
    let role: String = r.get(3)?;
    let started: String = r.get(8)?;
    Ok(SessionRecord {
        id: r.get(0)?,
        unit: r.get(1)?,
        lane: r.get(2)?,
        role: col_enum(3, &role)?,
        purpose: r.get(4)?,
        account: r.get(5)?,
        model: r.get(6)?,
        adapter: r.get(7)?,
        started: col_ts(8, &started)?,
        finished: col_opt_ts(9, r.get(9)?)?,
        state: r.get(10)?,
        rc: r.get(11)?,
        run_dir: r.get(12)?,
        cost_usd: r.get(13)?,
        input_tokens: col_u64(14, r.get(14)?)?,
        output_tokens: col_u64(15, r.get(15)?)?,
        pid: col_u32(16, r.get(16)?)?,
        detail: r.get(17)?,
    })
}

fn quota_from_row(r: &Row<'_>) -> rusqlite::Result<QuotaSample> {
    let window: String = r.get(1)?;
    let observed: String = r.get(4)?;
    Ok(QuotaSample {
        account: r.get(0)?,
        window: col_enum(1, &window)?,
        used_pct: r.get(2)?,
        resets_at: col_opt_ts(3, r.get(3)?)?,
        observed_at: col_ts(4, &observed)?,
        source: r.get(5)?,
    })
}

fn block_from_row(r: &Row<'_>) -> rusqlite::Result<AccountBlock> {
    let kind: String = r.get(1)?;
    let window: String = r.get(2)?;
    let set_at: String = r.get(6)?;
    Ok(AccountBlock {
        account: r.get(0)?,
        kind: col_enum(1, &kind)?,
        window: if window.is_empty() { None } else { Some(col_enum(2, &window)?) },
        until: col_opt_ts(3, r.get(3)?)?,
        reason: r.get(4)?,
        source: r.get(5)?,
        set_at: col_ts(6, &set_at)?,
    })
}

fn accepted_from_row(r: &Row<'_>) -> rusqlite::Result<AcceptedRow> {
    let verdict: String = r.get(3)?;
    let kind: String = r.get(6)?;
    let ci: i64 = r.get(7)?;
    let at: String = r.get(8)?;
    Ok(AcceptedRow {
        unit: r.get(0)?,
        branch: r.get(1)?,
        head: r.get(2)?,
        verdict: col_verdict(3, &verdict)?,
        title: r.get(4)?,
        reviewer: r.get(5)?,
        kind: col_enum(6, &kind)?,
        ci: ci != 0,
        at: col_ts(8, &at)?,
        batch_of: r.get(9)?,
    })
}
