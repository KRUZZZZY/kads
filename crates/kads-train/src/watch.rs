//! The train watch (the Python `train_watch.py` alerts that the train's own failure path cannot send).
//! It runs as the `train-watch` schedule task and does three things, each once per occurrence:
//!
//! - a train running for more than `[train.watch].running_alert_h` hours may be stuck: a notice;
//! - the same refusal (`[train.watch].repeat_blocks` times in a row, train numbers and hashes
//!   ignored) is a loop: a notice;
//! - a train postponed for `postponed_alert_h` hours or more: a notice, and (with `[train.handoff]` on)
//!   the next train is handed to the supervise step as a `postponed` unit.
//!
//! Every alert is off when `[train.watch]` is absent. The notices are pipeline-severity Notify events,
//! which the supervisor's notice hook sends.

use crate::doctor;
use crate::handoff;
use crate::sweep::{self, GitContainment};
use crate::train::{current_fix_base, next_train_name};
use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::config::repo::WatchCfg;
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};
use std::path::PathBuf;

/// kv key of the train lock (set while a train runs, see `train::LOCK_KEY`).
const LOCK_KEY: &str = "train.lock";
/// kv keys of the once-per-occurrence alerts.
const RUNNING_TOLD: &str = "train.watch.running_told";
const POSTPONED_TOLD: &str = "train.watch.postponed_told";
const REPEAT_TOLD: &str = "train.watch.repeat_told";

/// A train postponed without a real run since: the first postponement of the streak, the newest
/// reason, and the hours since the first.
#[derive(Debug, Clone, PartialEq)]
pub struct Streak {
    pub since: DateTime<Utc>,
    pub reason: String,
    pub hours: f64,
}

/// The postponement streak: postponements since the last real run (a promoted, failed or aborted
/// train row), ended by a "no train due" verdict. None when the latest attempt was not postponed.
pub fn postponement_streak(store: &Store, now: DateTime<Utc>) -> Result<Option<Streak>> {
    let last_real = last_real_run(store)?;
    let events = store.events(&EventFilter { kind: Some(EventKind::Train), ..EventFilter::default() })?;
    let mut since: Option<DateTime<Utc>> = None;
    let mut reason = String::new();
    for e in events.iter().rev() {
        let Some(verdict) = e.data.get("train_verdict").and_then(Value::as_str) else {
            continue;
        };
        if last_real.is_some_and(|t| e.at <= t) {
            break;
        }
        if verdict != "postponed" {
            break;
        }
        if reason.is_empty() {
            reason = e.data.get("reason").and_then(Value::as_str).unwrap_or_default().to_string();
        }
        since = Some(e.at);
    }
    Ok(since.map(|since| Streak {
        since,
        reason,
        hours: (now - since).num_seconds() as f64 / 3600.0,
    }))
}

/// The finish time of the newest `trains` row, if any train has finished.
fn last_real_run(store: &Store) -> Result<Option<DateTime<Utc>>> {
    let mut stmt = store.conn().prepare("SELECT COALESCE(finished, '') FROM trains ORDER BY id DESC LIMIT 1")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
        .map(|t| t.with_timezone(&Utc)))
}

/// One watch pass. Returns the one-line summary of the schedule event. Disabled (and a no-op) when
/// `[train.watch]` is absent.
pub fn tick(store: &mut Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    let Some(watch) = set.repo.train.watch.clone() else {
        // The repair reviews do not depend on the alerts (stream/train).
        let done = crate::review::reconcile(store, set, now)?;
        return Ok(if done.is_empty() { "disabled (no [train.watch])".to_string() } else { done.join("; ") });
    };
    let base = current_fix_base(store, &set.repo)?;
    let mut notes: Vec<String> = Vec::new();

    if let Some(text) = running_alert(store, &watch, now)? {
        notes.push(text);
    }

    match postponement_streak(store, now)? {
        Some(streak) if streak.hours >= watch.postponed_alert_h => {
            let since = streak.since.to_rfc3339();
            if store.kv_get(POSTPONED_TOLD)?.as_deref() != Some(since.as_str()) {
                let text = format!(
                    "Merge train postponed for {:.0} h (fix base {base}): {}. Sol is looking at it.",
                    streak.hours,
                    truncate(&streak.reason, 300)
                );
                notice(store, &text, now)?;
                store.kv_set(POSTPONED_TOLD, &since, now)?;
                notes.push(format!("postponed {:.0} h", streak.hours));
                if set.repo.train.handoff.enabled {
                    let next = next_train_name(store, &set.repo, &base)?;
                    let terra = terra_state(store, set, &base)?;
                    let tail = handoff::log_tail(store)?;
                    handoff::postponed(store, set, &set.repo, &next, &base, streak.hours, &streak.reason, terra, &tail, now)?;
                }
            }
        }
        Some(_) => {}
        None => store.kv_delete(POSTPONED_TOLD)?,
    }

    let repeat = repeat_streak(store)?;
    if repeat.count >= watch.repeat_blocks as usize && repeat.count > 0 {
        let first = repeat.first.clone().unwrap_or_default();
        if store.kv_get(REPEAT_TOLD)?.as_deref() != Some(first.as_str()) {
            let text = format!(
                "Merge train refused {} times in a row for the same reason (fix base {base}): {}. \
                 Retrying will not change it; something upstream needs fixing.",
                repeat.count,
                truncate(&repeat.reason, 300)
            );
            notice(store, &text, now)?;
            store.kv_set(REPEAT_TOLD, &first, now)?;
            notes.push(format!("refused {} times", repeat.count));
        }
    } else {
        store.kv_delete(REPEAT_TOLD)?;
    }

    // Supervisor repairs waiting for their review (stream/train).
    notes.extend(crate::review::reconcile(store, set, now)?);

    Ok(if notes.is_empty() { "no alert".to_string() } else { notes.join("; ") })
}

/// The running alert: a train whose lock is older than `running_alert_h`, once per lock.
fn running_alert(store: &Store, watch: &WatchCfg, now: DateTime<Utc>) -> Result<Option<String>> {
    let Some(lock) = store.kv_get(LOCK_KEY)? else {
        store.kv_delete(RUNNING_TOLD)?;
        return Ok(None);
    };
    // A lock whose process is gone is not a stuck train: the next train recovers it (stream/train).
    if crate::train::lock_owner(&lock) == crate::train::LockOwner::Gone {
        return Ok(Some("lock of a train whose process is gone; the next train recovers it".to_string()));
    }
    // The lock reads `<pid> <started RFC 3339>[ <process start>]`.
    let Some(started_text) = lock.split_whitespace().nth(1) else {
        return Ok(None);
    };
    let Ok(started) = DateTime::parse_from_rfc3339(started_text) else {
        return Ok(None);
    };
    let started = started.with_timezone(&Utc);
    let hours = (now - started).num_seconds() as f64 / 3600.0;
    if hours <= watch.running_alert_h || store.kv_get(RUNNING_TOLD)?.as_deref() == Some(started_text) {
        return Ok(None);
    }
    let text = format!(
        "Merge train has been running for {hours:.1} h (started {}); it may be stuck.",
        started.format("%Y-%m-%d %H:%M:%S UTC")
    );
    notice(store, &text, now)?;
    store.kv_set(RUNNING_TOLD, started_text, now)?;
    Ok(Some(format!("running {hours:.1} h")))
}

/// A run of refusals with the same signature, newest first, since the last promotion.
#[derive(Debug, Default)]
struct Repeat {
    count: usize,
    /// Start stamp of the oldest refusal of the run (the once-per-run key).
    first: Option<String>,
    reason: String,
}

/// The consecutive failed or aborted rows with the same [`doctor::signature`], since the last
/// promotion. Postponements are not rows, so they neither count nor break the run (as in the Python).
fn repeat_streak(store: &Store) -> Result<Repeat> {
    let mut stmt = store
        .conn()
        .prepare("SELECT COALESCE(verdict, ''), COALESCE(reason, ''), COALESCE(started, '') FROM trains ORDER BY id DESC")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Repeat::default();
    let mut key: Option<String> = None;
    for (verdict, reason, started) in rows {
        if verdict == "promoted" {
            break;
        }
        if verdict != "failed" && verdict != "aborted" {
            continue;
        }
        let sig = doctor::signature(&reason);
        match &key {
            None => {
                key = Some(sig);
                out.reason = reason;
            }
            Some(k) if *k != sig => break,
            Some(_) => {}
        }
        out.count += 1;
        out.first = Some(started);
    }
    Ok(out)
}

/// The Terra gate state as JSON, for the postponed brief (open, waiting, swept_failed, exclusive,
/// required). Empty when the sweep gate is off.
fn terra_state(store: &Store, set: &ConfigSet, base: &str) -> Result<Value> {
    let cfg = &set.policy.sweep_gate;
    if !cfg.enabled {
        return Ok(json!({}));
    }
    let excludes = sweep::excluded_branches(&set.repo)?;
    let git = GitContainment { repo: PathBuf::from(&set.repo.repo.path) };
    let snap = sweep::snapshot(store, cfg, base, &excludes, &git)?;
    Ok(json!({
        "open": snap.open,
        "waiting": snap.waiting,
        "swept_failed": snap.swept_failed,
        "exclusive": snap.exclusive,
        "required": snap.required.iter().map(|r| r.unit.clone()).collect::<Vec<_>>(),
    }))
}

/// A pipeline-severity Notify event: the supervisor's notice hook sends it.
fn notice(store: &Store, text: &str, now: DateTime<Utc>) -> Result<()> {
    store.append_event(
        &EventRecord::new(EventKind::Notify, "train-watch", text)
            .at(now)
            .data(json!({ "severity": "pipeline", "category": "pipeline" })),
    )?;
    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
