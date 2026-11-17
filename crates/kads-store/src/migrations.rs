//! Schema migrations. Each entry is one batch, applied in order; `PRAGMA user_version`
//! records how many have run. Append new migrations at the end, never edit an applied one.

pub(crate) const MIGRATIONS: &[&str] = &[MIGRATION_1, MIGRATION_2, MIGRATION_3];

const MIGRATION_1: &str = r#"
CREATE TABLE units (
    id          TEXT PRIMARY KEY,
    kind        TEXT NOT NULL,
    status      TEXT NOT NULL,
    tier        TEXT,
    lane        TEXT,
    priority    INTEGER NOT NULL,
    urgent      INTEGER NOT NULL,
    updated_at  TEXT NOT NULL,
    json        TEXT NOT NULL
);
CREATE INDEX idx_units_status ON units(status);

CREATE TABLE events (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    at       TEXT NOT NULL,
    kind     TEXT NOT NULL,
    lane     TEXT,
    unit     TEXT,
    account  TEXT,
    actor    TEXT NOT NULL,
    summary  TEXT NOT NULL,
    data     TEXT NOT NULL
);
CREATE INDEX idx_events_at ON events(at);
CREATE INDEX idx_events_unit ON events(unit);
CREATE INDEX idx_events_lane ON events(lane);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

CREATE TABLE sessions (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    unit           TEXT NOT NULL,
    lane           TEXT NOT NULL,
    role           TEXT NOT NULL,
    purpose        TEXT NOT NULL,
    account        TEXT,
    model          TEXT NOT NULL,
    adapter        TEXT NOT NULL,
    started        TEXT NOT NULL,
    finished       TEXT,
    state          TEXT NOT NULL,
    rc             INTEGER,
    run_dir        TEXT,
    cost_usd       REAL,
    input_tokens   INTEGER,
    output_tokens  INTEGER,
    pid            INTEGER,
    detail         TEXT NOT NULL DEFAULT ''
);

CREATE TABLE quota_samples (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    account      TEXT NOT NULL,
    window       TEXT NOT NULL,
    used_pct     REAL NOT NULL,
    resets_at    TEXT,
    observed_at  TEXT NOT NULL,
    source       TEXT NOT NULL
);

CREATE TABLE account_blocks (
    account  TEXT NOT NULL,
    kind     TEXT NOT NULL,
    window   TEXT NOT NULL DEFAULT '',
    until    TEXT,
    reason   TEXT NOT NULL,
    source   TEXT NOT NULL,
    set_at   TEXT NOT NULL,
    PRIMARY KEY (account, kind, window)
);

CREATE TABLE rests (
    target  TEXT PRIMARY KEY,
    until   TEXT NOT NULL,
    reason  TEXT NOT NULL
);

CREATE TABLE gate_results (
    tick  INTEGER NOT NULL,
    at    TEXT NOT NULL,
    lane  TEXT NOT NULL,
    json  TEXT NOT NULL,
    PRIMARY KEY (tick, lane)
);

CREATE TABLE kv (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE accepted (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    unit      TEXT NOT NULL,
    branch    TEXT NOT NULL,
    head      TEXT NOT NULL,
    verdict   TEXT NOT NULL,
    title     TEXT NOT NULL,
    reviewer  TEXT NOT NULL,
    kind      TEXT NOT NULL,
    ci        INTEGER NOT NULL,
    at        TEXT NOT NULL,
    batch_of  TEXT
);

CREATE TABLE reviews (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    unit      TEXT NOT NULL,
    round     INTEGER NOT NULL,
    stage     TEXT NOT NULL,
    reviewer  TEXT NOT NULL,
    model     TEXT NOT NULL,
    verdict   TEXT,
    at        TEXT NOT NULL,
    json      TEXT NOT NULL
);

CREATE TABLE ledger_events (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    issue          TEXT NOT NULL,
    kind           TEXT NOT NULL,
    alias          TEXT NOT NULL,
    at             TEXT NOT NULL,
    model          TEXT,
    run_dir        TEXT,
    state          TEXT NOT NULL,
    historical     INTEGER NOT NULL DEFAULT 0,
    cancelled      INTEGER NOT NULL DEFAULT 0,
    minutes        REAL,
    session_group  TEXT,
    data           TEXT NOT NULL DEFAULT 'null'
);
CREATE INDEX idx_ledger_events_issue ON ledger_events(issue);

CREATE TABLE checkpoints (
    id     INTEGER PRIMARY KEY AUTOINCREMENT,
    issue  TEXT NOT NULL,
    at     TEXT NOT NULL,
    json   TEXT NOT NULL
);

CREATE TABLE holds (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    issue   TEXT NOT NULL,
    at      TEXT NOT NULL,
    status  TEXT NOT NULL,
    reason  TEXT NOT NULL
);

CREATE TABLE trains (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    name      TEXT NOT NULL,
    base      TEXT NOT NULL,
    branch    TEXT NOT NULL,
    started   TEXT NOT NULL,
    finished  TEXT,
    verdict   TEXT,
    reason    TEXT NOT NULL DEFAULT '',
    sha       TEXT,
    json      TEXT NOT NULL DEFAULT 'null'
);

CREATE TABLE train_members (
    train_id  INTEGER NOT NULL,
    unit      TEXT NOT NULL,
    branch    TEXT NOT NULL,
    sha       TEXT NOT NULL,
    outcome   TEXT NOT NULL
);

CREATE TABLE control (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    at       TEXT NOT NULL,
    request  TEXT NOT NULL,
    done_at  TEXT
);

CREATE TABLE lanes_runtime (
    lane           TEXT PRIMARY KEY,
    last_dispatch  TEXT,
    units_started  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE config_snapshots (
    id    INTEGER PRIMARY KEY AUTOINCREMENT,
    at    TEXT NOT NULL,
    hash  TEXT NOT NULL,
    json  TEXT NOT NULL
);
"#;

/// D-29: pipeline position columns on units, and the run, decision, channel and session-token
/// tables. `sessions` is unchanged: one row per adapter call; a run groups them.
const MIGRATION_2: &str = r#"
ALTER TABLE units ADD COLUMN pipeline TEXT;
ALTER TABLE units ADD COLUMN step TEXT;
ALTER TABLE units ADD COLUMN state TEXT;
ALTER TABLE units ADD COLUMN parent TEXT;
CREATE INDEX idx_units_step_state ON units(step, state);
CREATE INDEX idx_units_parent ON units(parent);

CREATE TABLE runs (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    unit             TEXT NOT NULL,
    pipeline         TEXT NOT NULL,
    step             TEXT NOT NULL,
    role             TEXT NOT NULL,
    agent            TEXT NOT NULL,
    lane             TEXT,
    attempt          INTEGER NOT NULL,
    started          TEXT NOT NULL,
    finished         TEXT,
    state            TEXT NOT NULL,
    outcome          TEXT,
    prompt_sha       TEXT,
    variant          TEXT,
    config_snapshot  TEXT,
    parent_run       INTEGER,
    run_dir          TEXT,
    record           TEXT NOT NULL
);
CREATE INDEX idx_runs_unit ON runs(unit);

CREATE TABLE run_children (
    parent_run  INTEGER NOT NULL REFERENCES runs(id),
    child_run   INTEGER NOT NULL REFERENCES runs(id),
    name        TEXT NOT NULL,
    mode        TEXT NOT NULL,
    source      TEXT NOT NULL,
    PRIMARY KEY (parent_run, child_run)
);

CREATE TABLE decisions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    unit         TEXT NOT NULL,
    run          INTEGER,
    role         TEXT NOT NULL,
    model        TEXT NOT NULL,
    prompt_sha   TEXT,
    input_ids    TEXT NOT NULL,
    raw_output   TEXT NOT NULL,
    applied      TEXT NOT NULL,
    valid        INTEGER NOT NULL,
    fallback     INTEGER NOT NULL,
    rationale    TEXT NOT NULL,
    latency_ms   INTEGER,
    cost_usd     REAL,
    at           TEXT NOT NULL
);
CREATE INDEX idx_decisions_unit ON decisions(unit);
CREATE INDEX idx_decisions_at ON decisions(at);

CREATE TABLE channel_records (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    channel        TEXT NOT NULL,
    producer_unit  TEXT NOT NULL,
    producer_run   INTEGER,
    record         TEXT NOT NULL,
    child_unit     TEXT,
    at             TEXT NOT NULL
);
CREATE INDEX idx_channel_records_producer ON channel_records(channel, producer_unit);

CREATE TABLE session_tokens (
    token_hash  TEXT PRIMARY KEY,
    run         INTEGER NOT NULL,
    unit        TEXT NOT NULL,
    step        TEXT NOT NULL,
    role        TEXT NOT NULL,
    agent       TEXT NOT NULL,
    expires     TEXT NOT NULL,
    revoked     INTEGER NOT NULL DEFAULT 0
);
"#;

/// D-58: verified train repairs. One row per repair; rows are never deleted. `status` moves from
/// pending to promoted (applied by a train that promoted) or superseded (replaced by a newer repair).
/// `base` is the fix base commit the repair applies to; a repair never applies to another base.
const MIGRATION_3: &str = r#"
CREATE TABLE repairs (
    id             TEXT PRIMARY KEY,
    base           TEXT NOT NULL,
    base_name      TEXT NOT NULL,
    train          TEXT NOT NULL,
    source_head    TEXT NOT NULL,
    commit_sha     TEXT NOT NULL,
    branch         TEXT NOT NULL,
    worktree       TEXT NOT NULL,
    summary        TEXT NOT NULL,
    paths          TEXT NOT NULL,
    checks         TEXT NOT NULL,
    status         TEXT NOT NULL,
    supersedes     TEXT NOT NULL,
    superseded_by  TEXT,
    promoted_train TEXT,
    created        TEXT NOT NULL,
    updated        TEXT NOT NULL
);
CREATE INDEX idx_repairs_base_status ON repairs(base, status);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// A schema-1 file written by the real migration 1 must upgrade in place to schema 2,
    /// keeping its unit rows (the JSON stays the source of truth; the new columns start NULL).
    #[test]
    fn schema_one_file_upgrades_and_keeps_units() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kads.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute_batch(MIGRATION_1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            let unit = kads_core::records::Unit::new(
                "608-port3",
                kads_core::model::UnitKind::Port,
                "Port 608",
                chrono::Utc::now(),
            );
            conn.execute(
                "INSERT INTO units (id, kind, status, tier, lane, priority, urgent, updated_at, json) \
                 VALUES (?1,'port','queued',NULL,NULL,50,0,'2026-11-16T12:00:00.000Z',?2)",
                rusqlite::params![unit.id, serde_json::to_string(&unit).unwrap()],
            )
            .unwrap();
        }
        let store = crate::Store::open(&path).unwrap();
        assert_eq!(store.schema_version(), MIGRATIONS.len() as i64);
        let unit = store.get_unit("608-port3").unwrap().expect("unit survives migration");
        assert_eq!(unit.title, "Port 608");
        assert_eq!(unit.step, None);
        assert_eq!(unit.state, None);
        let (step, parent): (Option<String>, Option<String>) = store
            .conn()
            .query_row("SELECT step, parent FROM units WHERE id = '608-port3'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((step, parent), (None, None));
    }
}
