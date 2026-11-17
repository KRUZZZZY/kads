//! Runs, run children, decisions, channel records, session tokens and unit-position queries
//! (D-29, D-30). A run groups the sessions, checks and decisions of one step attempt; `sessions`
//! itself is unchanged.

use chrono::{DateTime, Utc};
use kads_core::model::StepState;
use kads_core::records::{
    ChannelRecord, DecisionRecord, EventRecord, RunChild, RunRecord, SessionToken, Unit,
};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row, TransactionBehavior};

use super::{
    bad, col_opt_ts, col_ts, col_u64, insert_event, opt_i64, query_rows, query_units, ts,
    write_unit, Result, Store, StoreError,
};

/// Filter for `Store::decisions`. `since` is inclusive. With `limit`, the newest `limit`
/// matching rows are returned, in ascending id order (as `EventFilter` does).
#[derive(Default, Clone, Debug)]
pub struct DecisionFilter {
    pub unit: Option<String>,
    pub role: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
}

const RUN_COLS: &str = "id, unit, pipeline, step, role, agent, lane, attempt, started, finished, \
     state, outcome, prompt_sha, variant, config_snapshot, parent_run, run_dir, record";

const DECISION_COLS: &str = "id, unit, run, role, model, prompt_sha, input_ids, raw_output, \
     applied, valid, fallback, rationale, latency_ms, cost_usd, at";

const CHANNEL_COLS: &str = "id, channel, producer_unit, producer_run, record, child_unit, at";

const TOKEN_COLS: &str = "token_hash, run, unit, step, role, agent, expires, revoked";

fn u32_col(idx: usize, n: i64) -> rusqlite::Result<u32> {
    u32::try_from(n).map_err(|e| bad(idx, e))
}

fn json_col(idx: usize, s: &str) -> rusqlite::Result<serde_json::Value> {
    serde_json::from_str(s).map_err(|e| bad(idx, e))
}

fn run_from_row(r: &Row<'_>) -> rusqlite::Result<RunRecord> {
    let started: String = r.get(8)?;
    let record: String = r.get(17)?;
    Ok(RunRecord {
        id: r.get(0)?,
        unit: r.get(1)?,
        pipeline: r.get(2)?,
        step: r.get(3)?,
        role: r.get(4)?,
        agent: r.get(5)?,
        lane: r.get(6)?,
        attempt: u32_col(7, r.get(7)?)?,
        started: col_ts(8, &started)?,
        finished: col_opt_ts(9, r.get(9)?)?,
        state: r.get(10)?,
        outcome: r.get(11)?,
        prompt_sha: r.get(12)?,
        variant: r.get(13)?,
        config_snapshot: r.get(14)?,
        parent_run: r.get(15)?,
        run_dir: r.get(16)?,
        record: json_col(17, &record)?,
    })
}

fn run_child_from_row(r: &Row<'_>) -> rusqlite::Result<RunChild> {
    Ok(RunChild {
        parent_run: r.get(0)?,
        child_run: r.get(1)?,
        name: r.get(2)?,
        mode: r.get(3)?,
        source: r.get(4)?,
    })
}

fn decision_from_row(r: &Row<'_>) -> rusqlite::Result<DecisionRecord> {
    let input_ids: String = r.get(6)?;
    let applied: String = r.get(8)?;
    let valid: i64 = r.get(9)?;
    let fallback: i64 = r.get(10)?;
    let at: String = r.get(14)?;
    Ok(DecisionRecord {
        id: r.get(0)?,
        unit: r.get(1)?,
        run: r.get(2)?,
        role: r.get(3)?,
        model: r.get(4)?,
        prompt_sha: r.get(5)?,
        input_ids: serde_json::from_str(&input_ids).map_err(|e| bad(6, e))?,
        raw_output: r.get(7)?,
        applied: json_col(8, &applied)?,
        valid: valid != 0,
        fallback: fallback != 0,
        rationale: r.get(11)?,
        latency_ms: col_u64(12, r.get(12)?)?,
        cost_usd: r.get(13)?,
        at: col_ts(14, &at)?,
    })
}

fn channel_from_row(r: &Row<'_>) -> rusqlite::Result<ChannelRecord> {
    let record: String = r.get(4)?;
    let at: String = r.get(6)?;
    Ok(ChannelRecord {
        id: r.get(0)?,
        channel: r.get(1)?,
        producer_unit: r.get(2)?,
        producer_run: r.get(3)?,
        record: json_col(4, &record)?,
        child_unit: r.get(5)?,
        at: col_ts(6, &at)?,
    })
}

fn token_from_row(r: &Row<'_>) -> rusqlite::Result<SessionToken> {
    let expires: String = r.get(6)?;
    let revoked: i64 = r.get(7)?;
    Ok(SessionToken {
        token_hash: r.get(0)?,
        run: r.get(1)?,
        unit: r.get(2)?,
        step: r.get(3)?,
        role: r.get(4)?,
        agent: r.get(5)?,
        expires: col_ts(6, &expires)?,
        revoked: revoked != 0,
    })
}

/// Insert one decision row on `conn` (a connection or a transaction). Returns its id.
fn insert_decision(conn: &Connection, d: &DecisionRecord) -> Result<i64> {
    conn.execute(
        "INSERT INTO decisions (unit, run, role, model, prompt_sha, input_ids, raw_output, \
         applied, valid, fallback, rationale, latency_ms, cost_usd, at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            d.unit,
            d.run,
            d.role,
            d.model,
            d.prompt_sha,
            serde_json::to_string(&d.input_ids)?,
            d.raw_output,
            serde_json::to_string(&d.applied)?,
            i64::from(d.valid),
            i64::from(d.fallback),
            d.rationale,
            opt_i64(d.latency_ms)?,
            d.cost_usd,
            ts(&d.at),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

impl Store {
    // ----- runs -----------------------------------------------------------------------

    /// Record the start of a step attempt. `rec.id` is ignored; the new id is returned.
    pub fn start_run(&self, rec: &RunRecord) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO runs (unit, pipeline, step, role, agent, lane, attempt, started, \
             finished, state, outcome, prompt_sha, variant, config_snapshot, parent_run, \
             run_dir, record) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                rec.unit,
                rec.pipeline,
                rec.step,
                rec.role,
                rec.agent,
                rec.lane,
                i64::from(rec.attempt),
                ts(&rec.started),
                rec.finished.as_ref().map(ts),
                rec.state,
                rec.outcome,
                rec.prompt_sha,
                rec.variant,
                rec.config_snapshot,
                rec.parent_run,
                rec.run_dir,
                serde_json::to_string(&rec.record)?,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Record how a run ended, replacing its dossier record. Errors if no run has this id.
    pub fn finish_run(
        &self,
        id: i64,
        state: &str,
        outcome: Option<&str>,
        finished: DateTime<Utc>,
        record: &serde_json::Value,
    ) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE runs SET state = ?1, outcome = ?2, finished = ?3, record = ?4 WHERE id = ?5",
            params![state, outcome, ts(&finished), serde_json::to_string(record)?, id],
        )?;
        if n == 0 {
            return Err(StoreError::Other(format!("no run {id}")));
        }
        Ok(())
    }

    /// Replace a run's dossier record while it is still running; state and outcome are kept.
    /// Errors if no run has this id.
    pub fn update_run_record(&self, id: i64, record: &serde_json::Value) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE runs SET record = ?1 WHERE id = ?2",
            params![serde_json::to_string(record)?, id],
        )?;
        if n == 0 {
            return Err(StoreError::Other(format!("no run {id}")));
        }
        Ok(())
    }

    pub fn get_run(&self, id: i64) -> Result<Option<RunRecord>> {
        let run = self
            .conn
            .query_row(&format!("SELECT {RUN_COLS} FROM runs WHERE id = ?1"), params![id], run_from_row)
            .optional()?;
        Ok(run)
    }

    pub fn runs_for_unit(&self, unit: &str) -> Result<Vec<RunRecord>> {
        query_rows(
            &self.conn,
            &format!("SELECT {RUN_COLS} FROM runs WHERE unit = ?1 ORDER BY id"),
            params![unit],
            run_from_row,
        )
    }

    /// The newest runs of all units, newest first (by id), at most `limit`. Children are included.
    pub fn recent_runs(&self, limit: usize) -> Result<Vec<RunRecord>> {
        query_rows(
            &self.conn,
            &format!("SELECT {RUN_COLS} FROM runs ORDER BY id DESC LIMIT ?1"),
            params![i64::try_from(limit).unwrap_or(i64::MAX)],
            run_from_row,
        )
    }

    pub fn add_run_child(&self, c: &RunChild) -> Result<()> {
        self.conn.execute(
            "INSERT INTO run_children (parent_run, child_run, name, mode, source) \
             VALUES (?1,?2,?3,?4,?5)",
            params![c.parent_run, c.child_run, c.name, c.mode, c.source],
        )?;
        Ok(())
    }

    pub fn run_children(&self, parent: i64) -> Result<Vec<RunChild>> {
        query_rows(
            &self.conn,
            "SELECT parent_run, child_run, name, mode, source FROM run_children \
             WHERE parent_run = ?1 ORDER BY child_run",
            params![parent],
            run_child_from_row,
        )
    }

    // ----- decisions ------------------------------------------------------------------

    /// Record one decision. `rec.id` is ignored; the new id is returned.
    pub fn add_decision(&self, d: &DecisionRecord) -> Result<i64> {
        insert_decision(&self.conn, d)
    }

    /// Apply one decision in ONE transaction: the unit rows it changes, the events it writes and
    /// its decision row. If any write fails, none of them is kept. Returns the decision's id.
    /// `decision.id` is ignored.
    pub fn apply_unit_updates(
        &mut self,
        units: &[Unit],
        events: &[EventRecord],
        decision: &DecisionRecord,
    ) -> Result<i64> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for unit in units {
            write_unit(&tx, unit)?;
        }
        for event in events {
            insert_event(&tx, event)?;
        }
        let id = insert_decision(&tx, decision)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn decisions(&self, f: &DecisionFilter) -> Result<Vec<DecisionRecord>> {
        let mut sql = format!("SELECT {DECISION_COLS} FROM decisions WHERE 1=1");
        let mut args: Vec<Value> = Vec::new();
        if let Some(unit) = &f.unit {
            args.push(Value::Text(unit.clone()));
            sql.push_str(&format!(" AND unit = ?{}", args.len()));
        }
        if let Some(role) = &f.role {
            args.push(Value::Text(role.clone()));
            sql.push_str(&format!(" AND role = ?{}", args.len()));
        }
        if let Some(since) = f.since {
            args.push(Value::Text(ts(&since)));
            sql.push_str(&format!(" AND at >= ?{}", args.len()));
        }
        // With a limit we need the newest rows, so read descending and flip afterwards.
        let newest_first = f.limit.is_some();
        sql.push_str(if newest_first { " ORDER BY id DESC" } else { " ORDER BY id ASC" });
        if let Some(limit) = f.limit {
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            sql.push_str(&format!(" LIMIT ?{}", args.len()));
        }
        let mut rows = query_rows(&self.conn, &sql, params_from_iter(args), decision_from_row)?;
        if newest_first {
            rows.reverse();
        }
        Ok(rows)
    }

    // ----- channel records ------------------------------------------------------------

    /// Record one channel write. `rec.id` is ignored; the new id is returned.
    pub fn add_channel_record(&self, c: &ChannelRecord) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO channel_records (channel, producer_unit, producer_run, record, child_unit, at) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                c.channel,
                c.producer_unit,
                c.producer_run,
                serde_json::to_string(&c.record)?,
                c.child_unit,
                ts(&c.at),
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn channel_records(&self, channel: &str, producer_unit: &str) -> Result<Vec<ChannelRecord>> {
        query_rows(
            &self.conn,
            &format!(
                "SELECT {CHANNEL_COLS} FROM channel_records WHERE channel = ?1 AND producer_unit = ?2 \
                 ORDER BY id"
            ),
            params![channel, producer_unit],
            channel_from_row,
        )
    }

    /// Link a channel record to the child unit it created. Errors if no record has this id.
    pub fn set_channel_child(&self, record_id: i64, child_unit: &str) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE channel_records SET child_unit = ?1 WHERE id = ?2",
            params![child_unit, record_id],
        )?;
        if n == 0 {
            return Err(StoreError::Other(format!("no channel record {record_id}")));
        }
        Ok(())
    }

    // ----- session tokens -------------------------------------------------------------

    /// Store a token by its hash only. Errors if the hash is already present.
    pub fn add_session_token(&self, t: &SessionToken) -> Result<()> {
        self.conn.execute(
            "INSERT INTO session_tokens (token_hash, run, unit, step, role, agent, expires, revoked) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                t.token_hash,
                t.run,
                t.unit,
                t.step,
                t.role,
                t.agent,
                ts(&t.expires),
                i64::from(t.revoked),
            ],
        )?;
        Ok(())
    }

    pub fn session_token(&self, hash: &str) -> Result<Option<SessionToken>> {
        let token = self
            .conn
            .query_row(
                &format!("SELECT {TOKEN_COLS} FROM session_tokens WHERE token_hash = ?1"),
                params![hash],
                token_from_row,
            )
            .optional()?;
        Ok(token)
    }

    /// Mark a token revoked. Returns `false` when no token has this hash.
    pub fn revoke_session_token(&self, hash: &str) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE session_tokens SET revoked = 1 WHERE token_hash = ?1",
            params![hash],
        )?;
        Ok(n > 0)
    }

    // ----- unit position --------------------------------------------------------------

    /// Units whose fan-out parent is `parent_unit`, in id order.
    pub fn children_of(&self, parent_unit: &str) -> Result<Vec<Unit>> {
        query_units(&self.conn, "SELECT json FROM units WHERE parent = ?1 ORDER BY id", params![parent_unit])
    }

    /// Units at `step`, optionally restricted to one `state`, in id order.
    pub fn units_at(&self, step: &str, state: Option<StepState>) -> Result<Vec<Unit>> {
        match state {
            Some(s) => query_units(
                &self.conn,
                "SELECT json FROM units WHERE step = ?1 AND state = ?2 ORDER BY id",
                params![step, s.as_str()],
            ),
            None => query_units(&self.conn, "SELECT json FROM units WHERE step = ?1 ORDER BY id", params![step]),
        }
    }
}
