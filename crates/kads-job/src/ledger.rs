//! Issue ledger (area 04 §4, Python `issue_ledger.py`).
//!
//! One ledger identity per issue: `kads_core::records::issue_id` strips `-portN` aliases, so
//! every model, port and lane working on an issue shares one set of counters. Budgets never
//! reset on handoff; they are counted from `ledger_events`, `checkpoints` and `holds`.

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::policy::Budgets;
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::{issue_id, EventRecord};
use kads_store::Store;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const ACTOR: &str = "ledger";

/// SQL list of the kinds that consume a work session (`LedgerKind::counted`).
const COUNTED_SQL: &str = "('implementation','mechanical','integration','diagnostic')";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerKind {
    Implementation,
    Mechanical,
    Integration,
    Diagnostic,
    Review,
    IntegrationRequest,
    Infrastructure,
    Blocked,
    /// A generic-runner session that is not an implementation or review (scan, decide, ...). Not counted.
    Agent,
}

impl LedgerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LedgerKind::Implementation => "implementation",
            LedgerKind::Mechanical => "mechanical",
            LedgerKind::Integration => "integration",
            LedgerKind::Diagnostic => "diagnostic",
            LedgerKind::Review => "review",
            LedgerKind::IntegrationRequest => "integration-request",
            LedgerKind::Infrastructure => "infrastructure",
            LedgerKind::Blocked => "blocked",
            LedgerKind::Agent => "agent",
        }
    }

    /// Only these four kinds spend the work-session budget.
    pub fn counted(self) -> bool {
        matches!(
            self,
            LedgerKind::Implementation
                | LedgerKind::Mechanical
                | LedgerKind::Integration
                | LedgerKind::Diagnostic
        )
    }
}

fn ts(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Open a ledger row for one session. Returns the row id used by `finish`.
pub fn start(
    store: &Store,
    unit_id: &str,
    kind: LedgerKind,
    model: &str,
    run_dir: &str,
    session_group: &str,
    now: DateTime<Utc>,
) -> Result<i64> {
    store.conn().execute(
        "INSERT INTO ledger_events (issue, kind, alias, at, model, run_dir, state, historical, \
         cancelled, minutes, session_group, data) \
         VALUES (?1,?2,?3,?4,?5,?6,'started',0,0,NULL,?7,'null')",
        params![
            issue_id(unit_id),
            kind.as_str(),
            unit_id,
            ts(&now),
            model,
            run_dir,
            session_group
        ],
    )?;
    Ok(store.conn().last_insert_rowid())
}

/// Close a session row. An unknown id is an error (Python P20 crashed here).
pub fn finish(
    store: &Store,
    id: i64,
    minutes: Option<f64>,
    cancelled: bool,
    data: Value,
) -> Result<()> {
    let n = store.conn().execute(
        "UPDATE ledger_events SET state='finished', minutes=?1, cancelled=?2, data=?3 WHERE id=?4",
        params![minutes, i64::from(cancelled), serde_json::to_string(&data)?, id],
    )?;
    if n == 0 {
        bail!("no ledger event with id {id}");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Gate {
    Run,
    Diagnostic { reason: String },
    Exhausted { reason: String },
    Blocked { reason: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct LedgerCounts {
    pub new_sessions: u32,
    pub impl_since_checkpoint: u32,
    pub diagnostics: u32,
    pub integrations: u32,
}

fn count_for_issue(store: &Store, sql: &str, issue: &str) -> Result<u32> {
    let n: i64 = store.conn().query_row(sql, params![issue], |r| r.get(0))?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// Counts for one issue. `issue` is the ledger identity (`issue_id`), not a unit id.
pub fn counts(store: &Store, issue: &str) -> Result<LedgerCounts> {
    let new_sessions = count_for_issue(
        store,
        &format!(
            "SELECT COUNT(*) FROM ledger_events WHERE issue=?1 AND historical=0 AND cancelled=0 \
             AND kind IN {COUNTED_SQL}"
        ),
        issue,
    )?;
    let diagnostics = count_for_issue(
        store,
        "SELECT COUNT(*) FROM ledger_events WHERE issue=?1 AND historical=0 AND cancelled=0 \
         AND kind='diagnostic'",
        issue,
    )?;
    let integrations = count_for_issue(
        store,
        "SELECT COUNT(*) FROM ledger_events WHERE issue=?1 AND historical=0 AND cancelled=0 \
         AND kind='integration'",
        issue,
    )?;

    // Historical rows count toward the checkpoint trigger, but not toward the total cap.
    let covered = latest_covered(store, issue)?;
    let impl_since: i64 = store.conn().query_row(
        "SELECT COUNT(*) FROM ledger_events WHERE issue=?1 AND kind='implementation' \
         AND cancelled=0 AND id > ?2",
        params![issue, covered],
        |r| r.get(0),
    )?;

    Ok(LedgerCounts {
        new_sessions,
        impl_since_checkpoint: u32::try_from(impl_since).unwrap_or(u32::MAX),
        diagnostics,
        integrations,
    })
}

/// `covered` of the latest checkpoint for this issue; 0 when there is none.
fn latest_covered(store: &Store, issue: &str) -> Result<i64> {
    let json: Option<String> = store
        .conn()
        .query_row(
            "SELECT json FROM checkpoints WHERE issue=?1 ORDER BY id DESC LIMIT 1",
            params![issue],
            |r| r.get(0),
        )
        .optional()?;
    match json {
        Some(j) => Ok(serde_json::from_str::<Value>(&j)?["covered"].as_i64().unwrap_or(0)),
        None => Ok(0),
    }
}

/// `unit.data` key: work sessions a unit was granted past `max_new_sessions` (`[self_heal]`).
pub const EXTRA_SESSIONS_KEY: &str = "budget_extra_sessions";

/// Decide whether the next session may run, must be a diagnostic, or is refused.
pub fn gate(
    store: &Store,
    unit_id: &str,
    budgets: &Budgets,
    integration_request: bool,
    extra_integration: bool,
) -> Result<Gate> {
    if !budgets.enabled {
        return Ok(Gate::Run);
    }
    // Work sessions granted on top of the budget by one self-heal escalation (`[self_heal]`).
    let mut extra = 0u32;
    if let Some(unit) = store.get_unit(unit_id)? {
        if matches!(unit.status, UnitStatus::BlockedBuild | UnitStatus::BlockedDiagnostic) {
            return Ok(Gate::Blocked { reason: unit.status_reason });
        }
        extra = unit
            .data
            .get(EXTRA_SESSIONS_KEY)
            .and_then(serde_json::Value::as_u64)
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX));
    }
    let c = counts(store, &issue_id(unit_id))?;
    let max_new = budgets.max_new_sessions.saturating_add(extra);
    if c.new_sessions >= max_new {
        return Ok(Gate::Exhausted {
            reason: format!("{} of {} work sessions used", c.new_sessions, max_new),
        });
    }
    if integration_request {
        let cap = budgets.max_integration_sessions + u32::from(extra_integration);
        return Ok(if c.integrations >= cap {
            Gate::Exhausted {
                reason: format!("{} of {} integration sessions used", c.integrations, cap),
            }
        } else {
            Gate::Run
        });
    }
    if c.impl_since_checkpoint >= budgets.implementation_attempts_per_checkpoint {
        return Ok(if c.diagnostics < budgets.max_diagnostics {
            Gate::Diagnostic {
                reason: format!(
                    "{} implementation attempts since the last checkpoint; a diagnostic plan is required",
                    c.impl_since_checkpoint
                ),
            }
        } else {
            Gate::Exhausted { reason: "diagnostic budget spent".into() }
        });
    }
    Ok(Gate::Run)
}

/// A diagnostic plan written by the diagnostic session before implementation resumes.
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct DiagnosticPlan {
    pub decision: String,
    pub root_cause: String,
    pub changed_plan: String,
    pub why_different: String,
    pub tests: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
}

fn normalise_plan(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn validate_plan(p: &DiagnosticPlan) -> std::result::Result<(), String> {
    if p.decision != "retry" {
        return Err(format!("decision must be 'retry', got '{}'", p.decision));
    }
    if p.root_cause.trim().chars().count() < 8 {
        return Err("root_cause must be at least 8 characters".into());
    }
    if p.changed_plan.trim().chars().count() < 20 {
        return Err("changed_plan must be at least 20 characters".into());
    }
    if p.why_different.trim().chars().count() < 12 {
        return Err("why_different must be at least 12 characters".into());
    }
    if p.tests.is_empty() {
        return Err("tests must name at least one test".into());
    }
    if let Some(t) = p.tests.iter().find(|t| t.trim().chars().count() < 8) {
        return Err(format!("test '{t}' is shorter than 8 characters"));
    }
    Ok(())
}

/// Record a diagnostic checkpoint. The inner `Err` is a rejected plan, not a store failure.
pub fn approve(
    store: &Store,
    unit_id: &str,
    plan: &DiagnosticPlan,
    now: DateTime<Utc>,
) -> Result<std::result::Result<i64, String>> {
    if let Err(reason) = validate_plan(plan) {
        return Ok(Err(reason));
    }
    let issue = issue_id(unit_id);
    let wanted = normalise_plan(&plan.changed_plan);

    let rows: Vec<(i64, String)> = {
        let mut stmt =
            store.conn().prepare("SELECT id, json FROM checkpoints WHERE issue=?1 ORDER BY id")?;
        let mapped = stmt.query_map(params![issue], |r| Ok((r.get(0)?, r.get(1)?)))?;
        mapped.collect::<rusqlite::Result<_>>()?
    };
    for (cid, j) in rows {
        let v: Value = serde_json::from_str(&j)?;
        if let Some(prev) = v["plan"]["changed_plan"].as_str() {
            if normalise_plan(prev) == wanted {
                return Ok(Err(format!(
                    "same plan as checkpoint {cid}; a repeated plan cannot reset the counter"
                )));
            }
        }
    }

    let covered: i64 = store.conn().query_row(
        "SELECT COALESCE(MAX(id), 0) FROM ledger_events WHERE issue=?1",
        params![issue],
        |r| r.get(0),
    )?;
    store.conn().execute(
        "INSERT INTO checkpoints (issue, at, json) VALUES (?1,?2,?3)",
        params![issue, ts(&now), serde_json::to_string(&json!({"plan": plan, "covered": covered}))?],
    )?;
    let checkpoint = store.conn().last_insert_rowid();
    store.append_event(
        &EventRecord::new(EventKind::Ledger, ACTOR, "diagnostic checkpoint approved")
            .at(now)
            .unit(unit_id)
            .data(json!({"checkpoint": checkpoint, "covered": covered})),
    )?;
    Ok(Ok(checkpoint))
}

/// Put a unit on hold. Returns `false` (and writes nothing) when it already has `status`. A
/// pipeline unit's position is not moved; see [`hold_synced`].
pub fn hold(
    store: &mut Store,
    unit_id: &str,
    status: UnitStatus,
    reason: &str,
    stamp: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    hold_in(store, None, unit_id, status, reason, stamp, now)
}

/// [`hold`] for a built-in engine: a pipeline unit's position follows the held status (D-51).
pub fn hold_synced(
    store: &mut Store,
    cfg: &ConfigSet,
    unit_id: &str,
    status: UnitStatus,
    reason: &str,
    stamp: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    hold_in(store, Some(cfg), unit_id, status, reason, stamp, now)
}

fn hold_in(
    store: &mut Store,
    cfg: Option<&ConfigSet>,
    unit_id: &str,
    status: UnitStatus,
    reason: &str,
    stamp: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    if !matches!(
        status,
        UnitStatus::BlockedBuild | UnitStatus::BlockedDiagnostic | UnitStatus::Exhausted | UnitStatus::Held
    ) {
        bail!("hold cannot set status '{status}'");
    }
    let mut unit = store
        .get_unit(unit_id)?
        .ok_or_else(|| anyhow!("no unit '{unit_id}'"))?;
    if unit.status == status {
        return Ok(false);
    }
    store.conn().execute(
        "INSERT INTO holds (issue, at, status, reason) VALUES (?1,?2,?3,?4)",
        params![issue_id(unit_id), ts(&now), status.as_str(), reason],
    )?;
    if !unit.data.is_object() {
        unit.data = json!({});
    }
    unit.data["blocked_stamp"] = json!(stamp);
    store.upsert_unit(&unit)?;

    let full = match stamp {
        Some(s) => format!("{reason} [stamp {s}]"),
        None => reason.to_string(),
    };
    match cfg {
        Some(cfg) => crate::status::set(store, cfg, unit_id, status, &full, ACTOR, now)?,
        None => store.set_status(unit_id, status, &full, ACTOR, now)?,
    }
    store.append_event(
        &EventRecord::new(EventKind::Ledger, ACTOR, format!("held: {status}: {reason}"))
            .at(now)
            .unit(unit_id),
    )?;
    Ok(true)
}

/// The stamp a build-blocked unit is released on (D-66; PY issue_ledger.build_stamp). With a tree
/// whose HEAD resolves, the stamp is that HEAD plus `build/CMakeCache.txt`: a new commit or a
/// changed cache changes it, and a new fix base does not. Without one it is the fix-base SHA, as
/// before, so a unit blocked with no tree keeps the base-move revive.
pub fn build_stamp(tree: Option<&std::path::Path>, base: Option<&str>) -> Option<String> {
    let Some(tree) = tree else {
        return base.map(str::to_string);
    };
    let Some(head) = git_head(tree) else {
        return base.map(str::to_string);
    };
    let cache = std::fs::read_to_string(tree.join("build/CMakeCache.txt")).unwrap_or_else(|_| "missing".to_string());
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    sha2::Digest::update(&mut hasher, format!("{head}\n{cache}").as_bytes());
    let digest = sha2::Digest::finalize(hasher);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("tree:{hex}"))
}

fn git_head(tree: &std::path::Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(tree)
        .args(["rev-parse", "HEAD"])
        .envs(kads_adapters::gitsafe::ceiling_env(tree))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!head.is_empty()).then_some(head)
}

/// Release a build-blocked unit once the build stamp it was blocked on has changed.
pub fn release_if_stamp_changed(
    store: &mut Store,
    unit_id: &str,
    current_stamp: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let unit = store
        .get_unit(unit_id)?
        .ok_or_else(|| anyhow!("no unit '{unit_id}'"))?;
    if !matches!(unit.status, UnitStatus::BlockedBuild | UnitStatus::BlockedDiagnostic) {
        return Ok(false);
    }
    let stored = unit.data.get("blocked_stamp").and_then(Value::as_str);
    if stored == Some(current_stamp) {
        return Ok(false);
    }
    store.set_status(unit_id, UnitStatus::Queued, "build stamp changed; released once", ACTOR, now)?;
    Ok(true)
}

/// Return the rounds lost to an outage (F-178): finished counted sessions since `since` are
/// marked cancelled. Returns how many were given back.
pub fn give_back(
    store: &mut Store,
    unit_id: &str,
    since: DateTime<Utc>,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<u32> {
    let sql = format!(
        "UPDATE ledger_events SET cancelled=1 WHERE issue=?1 AND historical=0 AND cancelled=0 \
         AND state='finished' AND kind IN {COUNTED_SQL} AND at >= ?2"
    );
    let n = store.conn().execute(&sql, params![issue_id(unit_id), ts(&since)])?;
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    store.append_event(
        &EventRecord::new(
            EventKind::Ledger,
            ACTOR,
            format!("gave back {n} round(s) lost to an outage: {reason}"),
        )
        .at(now)
        .unit(unit_id)
        .data(json!({"count": n, "since": ts(&since), "reason": reason})),
    )?;
    Ok(n)
}

/// Log an infrastructure failure. Never counted against any budget.
pub fn record_infrastructure(
    store: &Store,
    unit_id: &str,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<i64> {
    store.conn().execute(
        "INSERT INTO ledger_events (issue, kind, alias, at, state, historical, cancelled, data) \
         VALUES (?1,'infrastructure',?2,?3,'finished',0,0,?4)",
        params![
            issue_id(unit_id),
            unit_id,
            ts(&now),
            serde_json::to_string(&json!({"reason": reason}))?
        ],
    )?;
    Ok(store.conn().last_insert_rowid())
}

/// Cancel the ledger rows of a session that was lost (REL-b, D-46): no owner process is left to
/// finish it, so it did not count as an attempt. Matched by run directory, which every session
/// row and its ledger row share. Returns how many rows were cancelled.
pub fn cancel_run(store: &Store, run_dir: &str) -> Result<usize> {
    let n = store.conn().execute(
        "UPDATE ledger_events SET cancelled=1 WHERE run_dir=?1 AND cancelled=0",
        params![run_dir],
    )?;
    Ok(n)
}
