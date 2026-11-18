//! The supervisor's in-flight set, published for other processes (stream/observe).
//!
//! A dispatched session has no session row until its thread has claimed the unit and prepared
//! the tree (a configure and build that can take many minutes). Only the supervisor knows about
//! it in that time. Each cycle the supervisor writes what it has in flight to the kv key
//! [`IN_FLIGHT_KEY`], with its own pid, so `kads status`, `kads why`, `kads agents`, the GUI and
//! the MCP server (separate processes) count and show those sessions too.
//!
//! A reader trusts the entries only while the writer's pid is alive (a dead supervisor's list is
//! stale by definition) and drops each entry whose real session row now exists.

use std::path::Path;

use chrono::{DateTime, Utc};
use kads_core::records::SessionRecord;
use serde::{Deserialize, Serialize};

use crate::{Result, Store};

/// kv key of the published in-flight set (JSON [`InFlight`]).
pub const IN_FLIGHT_KEY: &str = "supervisor.in_flight";

/// What a session is doing now, as the agents view shows it.
pub const PHASES: &[&str] = &["dispatched", "preparing", "running", "reviewing"];

/// One dispatched session that has no session row yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InFlightEntry {
    /// The stand-in session record: lane, unit, role, account, model label, dispatch time.
    pub record: SessionRecord,
    /// `dispatched` (thread started, unit not claimed yet) or `preparing` (claimed; tree being
    /// prepared or the session being set up).
    pub phase: String,
    /// The harness (adapter) the runner was built for, when known.
    #[serde(default)]
    pub harness: String,
}

/// The published set: who wrote it, when, and the entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InFlight {
    pub pid: u32,
    pub at: DateTime<Utc>,
    pub entries: Vec<InFlightEntry>,
}

/// Whether a process with this pid exists. Reads /proc only; sends no signal.
pub fn pid_exists(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

impl Store {
    /// Write the in-flight set of the supervisor `pid` (replacing the previous one).
    pub fn publish_in_flight(&self, pid: u32, entries: &[InFlightEntry], now: DateTime<Utc>) -> Result<()> {
        let set = InFlight { pid, at: now, entries: entries.to_vec() };
        self.kv_set(IN_FLIGHT_KEY, &serde_json::to_string(&set)?, now)
    }

    /// The published set as written, whatever its writer's state. None when absent or unreadable.
    pub fn published_in_flight(&self) -> Result<Option<InFlight>> {
        Ok(self.kv_get(IN_FLIGHT_KEY)?.and_then(|t| serde_json::from_str(&t).ok()))
    }

    /// The entries a reader should count now: the writer is alive (by `alive`), and each entry's
    /// own session row does not exist yet (same lane and unit, started at or after the dispatch).
    pub fn live_in_flight(&self, alive: &dyn Fn(u32) -> bool) -> Result<Vec<InFlightEntry>> {
        let Some(set) = self.published_in_flight()? else {
            return Ok(Vec::new());
        };
        if !alive(set.pid) {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for e in set.entries {
            let at = e.record.started.timestamp_millis();
            let written = self
                .sessions_for_unit(&e.record.unit)?
                .iter()
                .any(|s| s.lane == e.record.lane && s.started.timestamp_millis() >= at);
            if !written {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// The newest finished sessions, newest first.
    pub fn recent_finished_sessions(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        crate::query_rows(
            &self.conn,
            &format!(
                "SELECT {} FROM sessions WHERE finished IS NOT NULL ORDER BY finished DESC, id DESC LIMIT ?1",
                crate::SESSION_COLS
            ),
            rusqlite::params![limit],
            crate::session_from_row,
        )
    }

    /// `PRAGMA quick_check`: Ok(None) when the database is sound, Ok(Some(problems)) when not.
    pub fn quick_check(&self) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare("PRAGMA quick_check")?;
        let rows: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<_, _>>()?;
        if rows.len() == 1 && rows[0] == "ok" {
            Ok(None)
        } else {
            Ok(Some(rows.into_iter().take(5).collect::<Vec<_>>().join("; ")))
        }
    }

    /// A consistent copy of the database at `dest` (`VACUUM INTO`). `dest` must not exist.
    pub fn snapshot_to(&self, dest: &Path) -> Result<()> {
        let text = dest.to_string_lossy().to_string();
        self.conn.execute("VACUUM INTO ?1", rusqlite::params![text])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kads_core::model::LaneRole;

    fn rec(unit: &str, lane: &str, started: DateTime<Utc>) -> SessionRecord {
        SessionRecord {
            id: 0,
            unit: unit.into(),
            lane: lane.into(),
            role: LaneRole::Fix,
            purpose: "dispatched".into(),
            account: None,
            model: "m".into(),
            adapter: String::new(),
            started,
            finished: None,
            state: "running".into(),
            rc: None,
            run_dir: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            pid: Some(1),
            detail: String::new(),
        }
    }

    #[test]
    fn published_entries_count_while_the_writer_lives_and_until_their_row_exists() {
        let store = Store::open_in_memory().unwrap();
        let t = DateTime::parse_from_rfc3339("2026-11-18T10:00:00Z").unwrap().with_timezone(&Utc);
        let entries = vec![
            InFlightEntry { record: rec("A", "l1", t), phase: "preparing".into(), harness: "fake".into() },
            InFlightEntry { record: rec("B", "l2", t), phase: "dispatched".into(), harness: String::new() },
        ];
        store.publish_in_flight(42, &entries, t).unwrap();
        assert_eq!(store.live_in_flight(&|_| true).unwrap().len(), 2);
        assert!(store.live_in_flight(&|_| false).unwrap().is_empty(), "a dead writer's set is stale");

        // A's real row appears: only B is left.
        store.start_session(&rec("A", "l1", t + chrono::Duration::seconds(30))).unwrap();
        let left = store.live_in_flight(&|_| true).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].record.unit, "B");
        // An older row of the same unit (a previous attempt) does not hide the entry.
        store.start_session(&rec("B", "l2", t - chrono::Duration::hours(1))).unwrap();
        assert_eq!(store.live_in_flight(&|_| true).unwrap().len(), 1);
    }

    #[test]
    fn quick_check_passes_on_a_fresh_store() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.quick_check().unwrap(), None);
    }
}
