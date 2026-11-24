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
//!
//! `[ci] submit_after_fixes_mode = "any"` (D-153) narrows the rule to the latest round: L is the
//! `ci_source_sha` of the newest CI failure unit (by `created_at`) from another sha than the one
//! pushed. The submit is clear when one of L's units is fixed in (`integrated`, merged by the
//! candidate, or `port-pending` with its port fixed in), or when none of L's units is open any more
//! (all settled, with or without a fix). A unit that ended without a fix or waits on a person is not
//! progress, but it is not waited for either. Older rounds' units are not read. The max wait applies
//! to L's open units as in "all".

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
    /// Open CI fixes inside the max wait hold the submit back ("all": every one must be in).
    Wait(Vec<OpenFix>),
    /// D-153, mode "any": none of the latest round's `round` CI fixes is in yet, and these are still
    /// open inside the max wait. One of them merged clears it.
    WaitAny { open: Vec<OpenFix>, round: usize },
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

/// Whether a unit's fix is in the base being pushed: `integrated`, merged by the candidate, or
/// `port-pending` with its port fixed in by the same test.
fn fixed_in(u: &Unit, merged: &BTreeSet<&str>, by_id: &HashMap<&str, &Unit>) -> bool {
    let direct = |u: &Unit| merged.contains(u.id.as_str()) || u.status == UnitStatus::Integrated;
    direct(u)
        || (u.status == UnitStatus::PortPending
            && u.data.get("port_unit").and_then(Value::as_str).is_some_and(|p| merged.contains(p) || by_id.get(p).is_some_and(|p| direct(p))))
}

/// The source sha of a CI failure unit, when it is one.
fn source_of(u: &Unit) -> Option<&str> {
    u.data.get("ci_source_sha").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// D-153 ("any"): the latest round's verdict. `None` is clear; `Some((open, round))` names L's open
/// units and how many units L filed.
pub fn latest_round(store: &Store, sha: &str, merged: &[String]) -> Result<Option<(Vec<OpenFix>, usize)>, String> {
    let units = store.list_units().map_err(|e| e.to_string())?;
    let by_id: HashMap<&str, &Unit> = units.iter().map(|u| (u.id.as_str(), u)).collect();
    let merged: BTreeSet<&str> = merged.iter().map(String::as_str).collect();
    let failures: Vec<&Unit> = units.iter().filter(|u| source_of(u).is_some_and(|s| s != sha)).collect();
    let Some(newest) = failures.iter().max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))) else {
        return Ok(None);
    };
    let latest = source_of(newest).unwrap_or_default().to_string();
    let round: Vec<&Unit> = failures.into_iter().filter(|u| source_of(u) == Some(latest.as_str())).collect();
    if round.iter().any(|u| fixed_in(u, &merged, &by_id)) {
        return Ok(None);
    }
    let open = open_fixes_in(&round, &merged, &by_id);
    if open.is_empty() {
        return Ok(None);
    }
    Ok(Some((open, round.len())))
}

/// The CI failure units filed from a CI record other than `sha` that are still open. `merged` are the
/// units the candidate being submitted merged (empty for the promoted fix base).
pub fn open_fixes(store: &Store, sha: &str, merged: &[String]) -> Result<Vec<OpenFix>, String> {
    let units = store.list_units().map_err(|e| e.to_string())?;
    let by_id: HashMap<&str, &Unit> = units.iter().map(|u| (u.id.as_str(), u)).collect();
    let merged: BTreeSet<&str> = merged.iter().map(String::as_str).collect();
    let failures: Vec<&Unit> = units.iter().filter(|u| source_of(u).is_some_and(|s| s != sha)).collect();
    Ok(open_fixes_in(&failures, &merged, &by_id))
}

/// The open units among `failures` (CI failure units), oldest first.
fn open_fixes_in(failures: &[&Unit], merged: &BTreeSet<&str>, by_id: &HashMap<&str, &Unit>) -> Vec<OpenFix> {
    let resolved = |u: &Unit| merged.contains(u.id.as_str()) || settled(u.status);
    let mut out = Vec::new();
    for u in failures.iter().copied() {
        let source = source_of(u).unwrap_or_default();
        if resolved(u) {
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
    out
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
    let (open, round) = if any_mode(policy) {
        match latest_round(store, sha, merged)? {
            Some((open, round)) => (open, Some(round)),
            None => return Ok(FixGate::Clear),
        }
    } else {
        (open_fixes(store, sha, merged)?, None)
    };
    if open.is_empty() {
        return Ok(FixGate::Clear);
    }
    let limit = now - max_wait(policy);
    let (overdue, fresh): (Vec<OpenFix>, Vec<OpenFix>) = open.into_iter().partition(|f| f.filed <= limit);
    Ok(match (fresh.is_empty(), round) {
        (true, _) => FixGate::Overdue(overdue),
        (false, Some(round)) => FixGate::WaitAny { open: fresh, round },
        (false, None) => FixGate::Wait(fresh),
    })
}

/// `[ci] submit_after_fixes_mode = "any"` (D-153). Anything else is the default "all".
pub fn any_mode(policy: &PolicyFile) -> bool {
    policy.ci.submit_after_fixes_mode.trim() == "any"
}

/// The skip reason in mode "any": `waiting for 1 of N CI fix(es) from <sha12> to merge: <open ids>`.
pub fn wait_any_line(open: &[OpenFix], round: usize, wait: &str) -> String {
    let sha = open.first().map(|f| short(&f.source_sha)).unwrap_or_default();
    format!(
        "waiting for 1 of {round} CI fix(es) from {sha} to merge: {} ([ci] submit_after_fixes, mode any; max wait {wait})",
        list(open)
    )
}

/// The skip reason for a waiting verdict, either mode.
fn held_line(gate: &FixGate, wait: &str) -> Option<String> {
    match gate {
        FixGate::Wait(open) => Some(wait_line(open, wait)),
        FixGate::WaitAny { open, round } => Some(wait_any_line(open, *round, wait)),
        _ => None,
    }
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
        Ok(gate @ (FixGate::Wait(_) | FixGate::WaitAny { .. })) => Ok(held_line(&gate, &fmt_duration(max_wait(env.policy)))),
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
        Ok(FixGate::Clear) if any_mode(policy) => {
            format!("ci fixes first (mode any): a fix of the latest CI round is in, or none is open; submit not held (max wait {wait})")
        }
        Ok(FixGate::Clear) => format!("ci fixes first: no CI fix open; submit not held (max wait {wait})"),
        Ok(gate @ (FixGate::Wait(_) | FixGate::WaitAny { .. })) => {
            format!("ci fixes first: submit held, {}", held_line(&gate, &wait).unwrap_or_default())
        }
        Ok(FixGate::Overdue(open)) => format!(
            "ci fixes first: {} open CI fix(es) are past the max wait {wait}; submit not held: {}",
            open.len(),
            list(&open)
        ),
        Err(e) => format!("ci fixes first: open CI fixes unreadable ({e})"),
    })
}
