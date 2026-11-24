//! Autopilot (area 05 §4, F-034..F-038): the supervisor's own rules, run once per tick.
//!
//! It only moves units between statuses that the pipeline already uses, lowers the merge
//! bar's job count after an out-of-memory train, and raises pipeline alerts. It never runs a
//! model and never deletes anything. Every run leaves one `supervisor` event, and every alert
//! leaves one `notify` event.
//!
//! The off switch is the kv key `autopilot.off` = `true`. Setting it replaces the old
//! AUTOPILOT-OFF file.

use anyhow::Result;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use crate::train::last_oom_train_id;
use kads_job::ledger::build_stamp;
use kads_store::Store;
use std::path::PathBuf;
use serde::Serialize;
use serde_json::{json, Value};

const OFF_KEY: &str = "autopilot.off";
const ACTOR: &str = "autopilot";
/// kv key of the merge train's job count. Shared with `train.rs`.
const BAR_JOBS_KEY: &str = "train.bar_jobs";
const STALL_WINDOW_H: i64 = 2;
const TRAIN_WINDOW_H: i64 = 72;
const ALERT_COOLDOWN_H: i64 = 24;

/// kv key: the id of the last OOM-killed train whose halving and alert are already done.
const OOM_HANDLED_KEY: &str = "autopilot.bar_oom_train";
const ALERT_STALLED: &str = "fix loop stalled: no session started in 2 h while units are queued";
const ALERT_NO_TRAIN: &str = "no train promoted for 72 h";
const ALERT_OOM_FLOOR: &str = "merge train OOM at the bar_jobs floor; a person is needed";

/// What one autopilot run did. Lists hold unit ids, except `bar_jobs` (old, new) and `alerts`.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct AutopilotReport {
    pub revived: Vec<String>,
    pub diagnostics_requeued: Vec<String>,
    pub bar_jobs: Option<(u32, u32)>,
    pub alerts: Vec<String>,
    pub skipped: Vec<String>,
    /// Stale-base holds sent back to their fix lane (`[self_heal]`).
    pub requeued_stale: Vec<String>,
    /// Budget-exhausted units moved up one rung with extra sessions (`[self_heal]`).
    pub escalated_exhausted: Vec<String>,
    /// Budget-exhausted units parked with their evidence after their one escalation (`[self_heal]`).
    pub parked: Vec<String>,
    /// Waiting units moved on (D-118): dependencies met, a split parent whose stages all merged, or
    /// a port-pending original whose port merged.
    pub settled: Vec<String>,
    /// Waiting port units given their port-pending parent's ranking signals (D-151).
    pub port_signals: Vec<String>,
}

/// One autopilot pass. `current_base_sha` returns the fix base's head (None when unknown);
/// `last_train_oom` is true when the most recent merge train ran out of memory.
pub fn run_autopilot(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    current_base_sha: &dyn Fn() -> Option<String>,
    last_train_oom: bool,
) -> Result<AutopilotReport> {
    let mut report = AutopilotReport::default();
    if store.kv_get(OFF_KEY)?.as_deref() == Some("true") {
        report.skipped.push("autopilot is off".to_string());
        return Ok(report);
    }

    revive_blocked_builds(store, cfg, now, current_base_sha, &mut report)?;
    retry_blocked_diagnostics(store, cfg, now, &mut report)?;
    for s in settle_plan(&store.list_units()?) {
        kads_job::status::set(store, cfg, &s.unit, s.to, &s.reason, ACTOR, now)?;
        report.settled.push(s.unit);
    }
    report.port_signals = crate::port::backfill_port_signals(store, now)?;
    if last_train_oom {
        adapt_bar_jobs(store, cfg, now, &mut report)?;
    }
    if cfg.policy.self_heal.enabled {
        requeue_stale_base(store, cfg, now, &mut report)?;
        heal_exhausted(store, cfg, now, &mut report)?;
    }
    stall_alerts(store, now, &mut report)?;

    let summary = format!(
        "autopilot: revived {}, diagnostics requeued {}, settled {}, port signals {}, alerts {}, skipped {}",
        report.revived.len(),
        report.diagnostics_requeued.len(),
        report.settled.len(),
        report.port_signals.len(),
        report.alerts.len(),
        report.skipped.len()
    );
    store.append_event(
        &EventRecord::new(EventKind::Supervisor, ACTOR, summary)
            .at(now)
            .data(serde_json::to_value(&report)?),
    )?;
    for alert in &report.alerts {
        store.append_event(
            &EventRecord::new(EventKind::Notify, ACTOR, alert.as_str())
                .at(now)
                .data(json!({"severity": "pipeline", "category": "pipeline"})),
        )?;
    }
    Ok(report)
}

/// One status move of [`settle_plan`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settle {
    pub unit: String,
    pub from: UnitStatus,
    pub to: UnitStatus,
    /// `deps-met`, `split-done` or `ported`.
    pub rule: &'static str,
    pub reason: String,
}

/// The automatic exits of the waiting states (D-118), worked out from the units alone:
/// - a `waiting` unit split into stages (`data.split_into`) becomes `integrated` when every stage is;
/// - any other `waiting` unit with `depends_on` becomes `queued` when every dependency is met (the
///   dispatcher's rule: the dependency is integrated, or it was split and every stage is);
/// - a `port-pending` unit becomes `integrated` when its port unit (`data.port_unit`) is.
///
/// A waiting unit with neither dependencies nor stages has nothing to wait for and is not moved here;
/// `kads doctor` reports it and `kads doctor migrate-stuck` decides it.
pub fn settle_plan(units: &[Unit]) -> Vec<Settle> {
    let by_id: std::collections::HashMap<&str, &Unit> = units.iter().map(|u| (u.id.as_str(), u)).collect();
    let integrated = |id: &str| by_id.get(id).is_some_and(|u| u.status == UnitStatus::Integrated);
    let stages = |u: &Unit| -> Vec<String> {
        u.data
            .get("split_into")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    };
    let met = |id: &str| {
        integrated(id)
            || by_id.get(id).is_some_and(|d| {
                let parts = stages(d);
                !parts.is_empty() && parts.iter().all(|p| integrated(p))
            })
    };
    let mut out = Vec::new();
    for u in units {
        match u.status {
            UnitStatus::Waiting => {
                let parts = stages(u);
                if !parts.is_empty() {
                    if parts.iter().all(|p| integrated(p)) {
                        out.push(Settle {
                            unit: u.id.clone(),
                            from: u.status,
                            to: UnitStatus::Integrated,
                            rule: "split-done",
                            reason: format!("every stage is integrated ({})", parts.join(", ")),
                        });
                    }
                } else if !u.depends_on.is_empty() && u.depends_on.iter().all(|d| met(d)) {
                    out.push(Settle {
                        unit: u.id.clone(),
                        from: u.status,
                        to: UnitStatus::Queued,
                        rule: "deps-met",
                        reason: format!("dependencies met ({})", u.depends_on.join(", ")),
                    });
                }
            }
            UnitStatus::PortPending => {
                if let Some(port) = u.data.get("port_unit").and_then(Value::as_str).filter(|p| integrated(p)) {
                    out.push(Settle {
                        unit: u.id.clone(),
                        from: u.status,
                        to: UnitStatus::Integrated,
                        rule: "ported",
                        reason: format!("integrated through its port unit {port}"),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// F-036: a build-blocked unit with no commits of its own goes back to the queue when its build
/// inputs have changed since it was blocked, up to `max_auto_revives` times. The inputs are its
/// recorded tree's HEAD and build cache (D-66, PY issue_ledger.build_stamp), so a new fix base
/// alone does not release a unit whose tree is known. A unit with no tree is released on a base
/// move, as before.
fn revive_blocked_builds(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    current_base_sha: &dyn Fn() -> Option<String>,
    report: &mut AutopilotReport,
) -> Result<()> {
    let units = store.units_with_status(&[UnitStatus::BlockedBuild])?;
    if units.is_empty() {
        return Ok(());
    }
    let max = cfg.policy.budgets.max_auto_revives;
    let base = current_base_sha();
    for unit in units {
        let id = unit.id.clone();
        if has_own_commits(&unit) {
            report.skipped.push(format!("{id}: has its own commits"));
            continue;
        }
        let key = format!("autopilot.revives.{id}");
        let used = read_count(store, &key)?;
        if used >= max {
            report.skipped.push(format!("{id}: revive budget spent ({used}/{max})"));
            continue;
        }
        let tree = unit.data.get("blocked_tree").and_then(Value::as_str).map(PathBuf::from);
        let Some(current) = build_stamp(tree.as_deref(), base.as_deref()) else {
            report.skipped.push(format!("{id}: fix base unknown"));
            continue;
        };
        if blocked_stamp(&unit) == Some(current.as_str()) {
            let why = if current.starts_with("tree:") { "build inputs unchanged" } else { "fix base unchanged" };
            report.skipped.push(format!("{id}: {why}"));
            continue;
        }
        let n = used + 1;
        kads_job::status::set(
            store,
            cfg,
            &id,
            UnitStatus::Queued,
            &format!("autopilot: fix base moved; revived ({n}/{max})"),
            ACTOR,
            now,
        )?;
        store.kv_set(&key, &n.to_string(), now)?;
        report.revived.push(id);
    }
    Ok(())
}

/// The words the merge train writes into the reason of a unit it holds for conflicting with too many
/// trains (train.rs, `max_port_attempts`). Its only problem is a stale base.
const STALE_BASE_MARK: &str = "max_port_attempts";

/// `[self_heal]` (STRUCTURE.md item e): a unit held because its branch kept conflicting with trains is
/// sent back to its fix lane to merge the current fix base, at most `stale_base_requeues` times. The
/// fix run merges the fix base into the worktree before the session, so the session's job is to
/// resolve the conflicts. The train's conflict count is reset so the next train tries it again.
fn requeue_stale_base(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>, report: &mut AutopilotReport) -> Result<()> {
    let max = cfg.policy.self_heal.stale_base_requeues;
    for mut unit in store.units_with_status(&[UnitStatus::Held])? {
        if !unit.status_reason.contains(STALE_BASE_MARK) {
            continue;
        }
        let id = unit.id.clone();
        let key = format!("autopilot.stale_requeues.{id}");
        let used = read_count(store, &key)?;
        if used >= max {
            report.skipped.push(format!("{id}: stale-base requeues spent ({used}/{max})"));
            continue;
        }
        let note = format!(
            "Self-heal: this branch conflicted with the merge train too often ({}). Merge the current fix base into \
             this branch, resolve the conflicts at their cause, rebuild and rerun the focused tests. Change nothing else.",
            unit.status_reason
        );
        if !unit.data.is_object() {
            unit.data = json!({});
        }
        unit.data["notes"] = json!(note);
        store.upsert_unit(&unit)?;
        store.kv_set(&format!("train.conflicts.{}", kads_core::records::issue_id(&id)), "0", now)?;
        kads_job::status::set(store, cfg, &id, UnitStatus::Rework, &format!("autopilot: stale base, requeued ({}/{max})", used + 1), ACTOR, now)?;
        store.kv_set(&key, &(used + 1).to_string(), now)?;
        report.requeued_stale.push(id);
    }
    Ok(())
}

/// `[self_heal]`: a budget-exhausted unit moves one rung up its ladder once, with `extra_sessions`
/// more work sessions. When it is exhausted again, or there is no rung above it, it is parked with
/// its evidence (the last run directory and its reviews). Nobody is asked: a parked unit stays in the queue (status parked, reason = evidence) for a
/// person to pick it up; no notice is sent.
fn heal_exhausted(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>, report: &mut AutopilotReport) -> Result<()> {
    use kads_job::ledger::EXTRA_SESSIONS_KEY;
    for mut unit in store.units_with_status(&[UnitStatus::Exhausted])? {
        let id = unit.id.clone();
        let granted = unit.data.get(EXTRA_SESSIONS_KEY).is_some();
        let next = kads_job::escalate::next_rung(cfg, &unit);
        if granted || next == "human" || next == "defer" {
            let evidence = unit.data.get("fix_run_dir").and_then(Value::as_str).unwrap_or("-").to_string();
            let reviews = unit.data.get("reviews").and_then(Value::as_array).map_or(0, Vec::len);
            let why = if granted { "budget spent again after one escalation" } else { "budget spent on the top rung" };
            let reason = format!("{why} ({}); evidence: last run {evidence}, {reviews} review(s)", unit.status_reason);
            kads_job::status::set(store, cfg, &id, UnitStatus::Parked, &reason, ACTOR, now)?;
            report.parked.push(id);
            continue;
        }
        if !unit.data.is_object() {
            unit.data = json!({});
        }
        unit.data[EXTRA_SESSIONS_KEY] = json!(cfg.policy.self_heal.extra_sessions);
        store.upsert_unit(&unit)?;
        let reason = format!("budget exhausted ({}); one self-heal escalation with {} more session(s)", unit.status_reason, cfg.policy.self_heal.extra_sessions);
        kads_job::escalate::escalate(cfg, store, &id, &reason, now)?;
        report.escalated_exhausted.push(id);
    }
    Ok(())
}

/// F-037: a diagnostic block with no real verdict is retried once, after
/// `diagnostic_retry_after_h`. A block whose reason carries a "blocked" or "split" verdict is
/// kept as it is.
fn retry_blocked_diagnostics(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    report: &mut AutopilotReport,
) -> Result<()> {
    let hours = cfg.policy.budgets.diagnostic_retry_after_h;
    let window = Duration::milliseconds((hours * 3_600_000.0) as i64);
    for mut unit in store.units_with_status(&[UnitStatus::BlockedDiagnostic])? {
        let id = unit.id.clone();
        if now - unit.status_since < window {
            continue;
        }
        let key = format!("autopilot.diag_retry.{id}");
        if store.kv_get(&key)?.is_some() {
            continue;
        }
        let reason = unit.status_reason.to_lowercase();
        if reason.contains("blocked") || reason.contains("split") {
            report.skipped.push(format!("{id}: real verdict kept ({})", unit.status_reason));
            continue;
        }
        if !unit.data.is_object() {
            unit.data = json!({});
        }
        unit.data["needs_diagnostic"] = json!(true);
        store.upsert_unit(&unit)?;
        kads_job::status::set(
            store,
            cfg,
            &id,
            UnitStatus::Queued,
            &format!("autopilot: diagnostic retry after {hours}h"),
            ACTOR,
            now,
        )?;
        store.kv_set(&key, &now.to_rfc3339_opts(SecondsFormat::Millis, true), now)?;
        report.diagnostics_requeued.push(id);
    }
    Ok(())
}

/// F-038: after an out-of-memory train the bar runs with half as many jobs, never below the
/// floor. Reaching the floor raises an alert.
///
/// One kill is one failed train row. The row's id is recorded once it has been handled, so
/// repeated autopilot runs over the same kill neither halve again nor alert again (PY
/// tune_train dedupes on the unit's exit stamp the same way).
fn adapt_bar_jobs(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    report: &mut AutopilotReport,
) -> Result<()> {
    let Some(kill) = last_oom_train_id(store)? else {
        return Ok(());
    };
    let kill = kill.to_string();
    if store.kv_get(OOM_HANDLED_KEY)?.as_deref() == Some(kill.as_str()) {
        return Ok(());
    }
    let floor = cfg.repo.train.bar_jobs_floor;
    let old = match store.kv_get(BAR_JOBS_KEY)? {
        Some(v) => v.trim().parse::<u32>().unwrap_or(cfg.repo.train.bar_jobs),
        None => cfg.repo.train.bar_jobs,
    };
    let new = (old / 2).max(floor);
    store.kv_set(BAR_JOBS_KEY, &new.to_string(), now)?;
    store.kv_set(OOM_HANDLED_KEY, &kill, now)?;
    report.bar_jobs = Some((old, new));
    if new == floor {
        report.alerts.push(ALERT_OOM_FLOOR.to_string());
    }
    Ok(())
}

/// F-034: alerts when the fix loop has stopped, or no train has promoted for 72 h. Each
/// stall alert repeats at most once per 24 h.
fn stall_alerts(store: &mut Store, now: DateTime<Utc>, report: &mut AutopilotReport) -> Result<()> {
    let queued = !store.units_with_status(&[UnitStatus::Queued])?.is_empty();
    let recent_session = !store.sessions_since(now - Duration::hours(STALL_WINDOW_H))?.is_empty();
    if queued && !recent_session && alert_due(store, "fix_loop_stalled", now)? {
        report.alerts.push(ALERT_STALLED.to_string());
    }

    let stale_train = match last_promoted(store)? {
        Some(at) => now - at > Duration::hours(TRAIN_WINDOW_H),
        // No train has ever promoted: the wait is measured from the oldest unit.
        None => match oldest_unit_created(store)? {
            Some(created) => now - created > Duration::hours(TRAIN_WINDOW_H),
            None => false,
        },
    };
    if stale_train && alert_due(store, "no_train_72h", now)? {
        report.alerts.push(ALERT_NO_TRAIN.to_string());
    }
    Ok(())
}

/// True when `key` has not alerted in the last 24 h. Marks it as alerted when it returns true.
fn alert_due(store: &mut Store, key: &str, now: DateTime<Utc>) -> Result<bool> {
    let kv_key = format!("autopilot.alert.{key}");
    if let Some(last) = store.kv_get(&kv_key)? {
        if let Ok(at) = DateTime::parse_from_rfc3339(&last) {
            if now - at.with_timezone(&Utc) < Duration::hours(ALERT_COOLDOWN_H) {
                return Ok(false);
            }
        }
    }
    store.kv_set(&kv_key, &now.to_rfc3339_opts(SecondsFormat::Millis, true), now)?;
    Ok(true)
}

fn last_promoted(store: &Store) -> Result<Option<DateTime<Utc>>> {
    let raw: Option<String> = store.conn().query_row(
        "SELECT MAX(finished) FROM trains WHERE verdict = 'promoted'",
        [],
        |r| r.get(0),
    )?;
    Ok(raw
        .map(|s| DateTime::parse_from_rfc3339(&s).map(|d| d.with_timezone(&Utc)))
        .transpose()?)
}

fn oldest_unit_created(store: &Store) -> Result<Option<DateTime<Utc>>> {
    Ok(store.list_units()?.iter().map(|u| u.created_at).min())
}

/// A unit has its own commits when its data records a `head_after`.
fn has_own_commits(unit: &Unit) -> bool {
    matches!(unit.data.get("head_after"), Some(v) if !v.is_null())
}

fn blocked_stamp(unit: &Unit) -> Option<&str> {
    unit.data.get("blocked_stamp").and_then(Value::as_str)
}

fn read_count(store: &Store, key: &str) -> Result<u32> {
    Ok(store
        .kv_get(key)?
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0))
}
