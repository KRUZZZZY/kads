//! The "fixes first" gate of the hosted CI submit (D-152, `[ci] submit_after_fixes`).
//!
//! With the key on, a submit (the promoted fix base and the train candidate alike) is skipped while a
//! CI failure unit filed from an earlier CI record is still open, so a new hosted run (and the CI
//! failure units and Sol handoffs it may file) only happens once the previous round's fixes are in.
//! Only the push is skipped: the train never waits for or reads this gate's answer as a failure.
//!
//! A CI failure unit is a unit with `data.ci_source_sha` (the sha whose hosted run failed,
//! `ci_watch::queue_bug`). It is resolved, and holds nothing back, when:
//! - its fix is in the base being submitted: status `integrated` (a train merged it and promoted:
//!   the fix base only moves forward), or, for a candidate, the train merged it into this candidate;
//! - it reached a final state without a fix (`dropped`, `driver-error`, `no-result`);
//! - it waits for a person and nothing automatic will move it (`blocked-diagnostic`, `parked`,
//!   `held`, `human-queue`, `frontier-exhausted`, and the import-only `escalated`,
//!   `integration-request`, `build-failed`);
//! - it is `port-pending` and its port unit (`data.port_unit`) is resolved by the rules above.
//!
//! Everything else (queued, fixing, in review, accepted but not merged, blocked-build,
//! budget-exhausted, deferred, ...) is open. An open unit filed longer ago than
//! `[ci] submit_after_fixes_max_wait` no longer holds a submit back; the submit that proceeds past
//! one records a train event naming it.

use crate::ci::{short, CiEnv};
use chrono::{DateTime, Duration, Utc};
use kads_core::config::policy::PolicyFile;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_core::timeutil::{fmt_duration, parse_duration};
use kads_store::Store;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

/// Ids listed in a skip line before the rest is counted.
const LIST_MAX: usize = 8;

/// One CI failure unit whose fix is not in yet.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenFix {
    pub unit: String,
    pub status: UnitStatus,
    /// The sha whose hosted run filed it.
    pub source_sha: String,
    pub filed: DateTime<Utc>,
}

/// What the gate says about one submit.
#[derive(Debug, Clone, PartialEq)]
pub enum FixGate {
    /// The key is off, or no CI failure unit is open.
    Clear,
    /// Open CI fixes inside the max wait hold the submit back.
    Wait(Vec<OpenFix>),
    /// Every open CI fix is past the max wait: the submit proceeds, and these are named in an event.
    Overdue(Vec<OpenFix>),
}

/// A state that holds no submit back: the fix is in, the unit ended without one, or only a person can
/// move it. `integrated` counts as in because the fix base only moves forward.
pub fn settled(status: UnitStatus) -> bool {
    use UnitStatus::*;
    status.is_final()
        || matches!(
            status,
            BlockedDiagnostic | Parked | Held | HumanQueue | FrontierExhausted | Escalated | IntegrationRequest | BuildFailed
        )
}

/// The CI failure units filed from a CI record other than `sha` that are still open. `merged` are the
/// units the candidate being submitted merged (empty for the promoted fix base).
pub fn open_fixes(store: &Store, sha: &str, merged: &[String]) -> Result<Vec<OpenFix>, String> {
    let units = store.list_units().map_err(|e| e.to_string())?;
    let by_id: HashMap<&str, &Unit> = units.iter().map(|u| (u.id.as_str(), u)).collect();
    let merged: BTreeSet<&str> = merged.iter().map(String::as_str).collect();
    let resolved = |u: &Unit| merged.contains(u.id.as_str()) || settled(u.status);
    let mut out = Vec::new();
    for u in &units {
        let Some(source) = u.data.get("ci_source_sha").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        if source == sha || resolved(u) {
            continue;
        }
        if u.status == UnitStatus::PortPending {
            let port = u.data.get("port_unit").and_then(Value::as_str);
            if port.is_some_and(|p| merged.contains(p) || by_id.get(p).is_some_and(|p| resolved(p))) {
                continue;
            }
        }
        out.push(OpenFix { unit: u.id.clone(), status: u.status, source_sha: source.to_string(), filed: u.created_at });
    }
    out.sort_by(|a, b| a.filed.cmp(&b.filed).then_with(|| a.unit.cmp(&b.unit)));
    Ok(out)
}

/// The max wait, `[ci] submit_after_fixes_max_wait`. Config check refuses a bad one; here it falls
/// back to the default 24h rather than holding CI forever.
pub fn max_wait(policy: &PolicyFile) -> Duration {
    parse_duration(&policy.ci.submit_after_fixes_max_wait)
        .ok()
        .filter(|d| *d > Duration::zero())
        .unwrap_or_else(|| Duration::hours(24))
}

/// The gate for a submit of `sha`. Off (`[ci] submit_after_fixes = false`) is always clear.
pub fn judge(store: &Store, policy: &PolicyFile, now: DateTime<Utc>, sha: &str, merged: &[String]) -> Result<FixGate, String> {
    if !policy.ci.submit_after_fixes {
        return Ok(FixGate::Clear);
    }
    let open = open_fixes(store, sha, merged)?;
    if open.is_empty() {
        return Ok(FixGate::Clear);
    }
    let limit = now - max_wait(policy);
    let (overdue, fresh): (Vec<OpenFix>, Vec<OpenFix>) = open.into_iter().partition(|f| f.filed <= limit);
    Ok(if fresh.is_empty() { FixGate::Overdue(overdue) } else { FixGate::Wait(fresh) })
}

/// The skip reason: `waiting for N CI fix(es) from <sha12> to merge: <ids>`. `wait` is the max wait
/// in words.
pub fn wait_line(open: &[OpenFix], wait: &str) -> String {
    let mut shas: Vec<String> = Vec::new();
    for f in open {
        let s = short(&f.source_sha);
        if !shas.contains(&s) {
            shas.push(s);
        }
    }
    format!(
        "waiting for {} CI fix(es) from {} to merge: {} ([ci] submit_after_fixes; max wait {})",
        open.len(),
        shas.join(", "),
        list(open),
        wait
    )
}

fn list(open: &[OpenFix]) -> String {
    let mut ids: Vec<String> = open.iter().take(LIST_MAX).map(|f| format!("{} ({})", f.unit, f.status)).collect();
    if open.len() > LIST_MAX {
        ids.push(format!("+{} more", open.len() - LIST_MAX));
    }
    ids.join(", ")
}

/// Checks the gate before a push. `Some(reason)` skips the submit; `None` lets it go on (after an
/// event when it goes past overdue fixes). An unreadable store skips too, so a read error never
/// turns into a push the gate would have stopped.
pub fn hold(store: &Store, env: &CiEnv, sha: &str, merged: &[String], what: &str) -> Result<Option<String>, String> {
    match judge(store, env.policy, env.now, sha, merged) {
        Ok(FixGate::Clear) => Ok(None),
        Ok(FixGate::Wait(open)) => Ok(Some(wait_line(&open, &fmt_duration(max_wait(env.policy))))),
        Ok(FixGate::Overdue(open)) => {
            let text = format!(
                "hosted CI {what} submit of {} proceeds past [ci] submit_after_fixes_max_wait ({}): {} CI fix(es) still open: {}",
                short(sha),
                fmt_duration(max_wait(env.policy)),
                open.len(),
                list(&open)
            );
            store
                .append_event(&EventRecord::new(EventKind::Train, "ci", text).at(env.now))
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
        Err(e) => Ok(Some(format!("open CI fixes unreadable ({e}); not submitted ([ci] submit_after_fixes)"))),
    }
}

/// One line for `kads why --train`, when the key is on: what the gate would say now for the fix base.
pub fn why_line(store: &Store, policy: &PolicyFile, now: DateTime<Utc>) -> Option<String> {
    if !policy.ci.submit_after_fixes {
        return None;
    }
    let wait = fmt_duration(max_wait(policy));
    Some(match judge(store, policy, now, "", &[]) {
        Ok(FixGate::Clear) => format!("ci fixes first: no CI fix open; submit not held (max wait {wait})"),
        Ok(FixGate::Wait(open)) => format!("ci fixes first: submit held, {}", wait_line(&open, &wait)),
        Ok(FixGate::Overdue(open)) => format!(
            "ci fixes first: {} open CI fix(es) are past the max wait {wait}; submit not held: {}",
            open.len(),
            list(&open)
        ),
        Err(e) => format!("ci fixes first: open CI fixes unreadable ({e})"),
    })
}
