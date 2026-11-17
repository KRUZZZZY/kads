//! Plain-text digest of the pipeline (F-031 to F-034): what was accepted, sent back, escalated,
//! held, and trained since a time, plus an "Attention" section for pipeline stalls, usage, and a
//! weekly scorecard.
//!
//! Held issues are listed here, not sent one by one (F-033). Stalls are reported as lines under
//! "Attention": no fix session started in the last 2 hours while units are queued (F-034), and no
//! train promoted in the last 72 hours.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, Local, Utc, Weekday};
use kads_core::model::{EventKind, LaneRole, UnitKind, UnitStatus};
use kads_core::records::{AcceptedRow, EventRecord};
use kads_store::{EventFilter, Store};
use serde_json::json;

use crate::benchmark::{holds, trains, TrainRow};
use crate::contract::{StageInput, StageOutput};
use crate::runner::InternalStage;

/// Escalation targets, as UnitStatus events name them (F-031 escalations section).
const ESCALATED: &[&str] = &["escalated", "human-queue", "deferred"];
/// Statuses a fix lane can start on (see `kads-dispatch` explain: dispatchable).
const QUEUED: &[UnitStatus] = &[UnitStatus::Queued, UnitStatus::Rework, UnitStatus::Retry, UnitStatus::Precheck];
/// Lines per list before "... and N more".
const LIST_CAP: usize = 30;

/// The status a UnitStatus summary moves a unit to: `"old -> new: reason"` gives `new`.
fn to_status(summary: &str) -> Option<&str> {
    let (_, rest) = summary.split_once(" -> ")?;
    Some(rest.split(':').next().unwrap_or("").trim())
}

fn decision(data: &serde_json::Value) -> Option<&str> {
    data.get("decision").and_then(serde_json::Value::as_str)
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

fn push_items(out: &mut Vec<String>, items: Vec<String>) {
    if items.is_empty() {
        out.push("  none".to_string());
        return;
    }
    let extra = items.len().saturating_sub(LIST_CAP);
    out.extend(items.into_iter().take(LIST_CAP).map(|i| format!("  - {i}")));
    if extra > 0 {
        out.push(format!("  ... and {extra} more"));
    }
}

/// Builds the digest text for events and rows at or after `since`, judged at `now`. With
/// `weekly` the scorecard section is added (the stage passes true on Mondays).
pub fn digest(store: &Store, since: DateTime<Utc>, now: DateTime<Utc>, weekly: bool) -> Result<String> {
    let mut out: Vec<String> = Vec::new();
    out.push(format!("KADS digest, {}", stamp(now)));
    out.push(format!("Window: since {}", stamp(since)));
    out.push(String::new());

    // Attention: pipeline stalls (F-034).
    let mut attention: Vec<String> = Vec::new();
    let queued = store.list_units()?.iter().filter(|u| QUEUED.contains(&u.status)).count();
    let fix_recent = store
        .sessions_since(now - Duration::hours(2))?
        .iter()
        .any(|s| s.role == LaneRole::Fix);
    if queued > 0 && !fix_recent {
        attention.push(format!("no fix session started in the last 2 h while {queued} unit(s) are queued"));
    }
    let all_trains: Vec<TrainRow> = trains(store)?;
    let last_promotion = all_trains
        .iter()
        .filter(|t| t.verdict == "promoted")
        .filter_map(|t| t.at)
        .max();
    let promoted_recently = matches!(last_promotion, Some(t) if t >= now - Duration::hours(72));
    if !promoted_recently {
        let last = last_promotion.map_or_else(|| "none on record".to_string(), stamp);
        attention.push(format!("no train promoted in the last 72 h (last promotion: {last})"));
    }
    out.push("Attention".to_string());
    push_items(&mut out, attention);
    out.push(String::new());

    // Accepted work (ledger rows).
    let accepted: Vec<AcceptedRow> = store.accepted_rows()?.into_iter().filter(|a| a.at >= since).collect();
    let features = accepted.iter().filter(|a| a.kind == UnitKind::Feature).count();
    let claims = accepted.iter().filter(|a| a.kind == UnitKind::Claim).count();
    let fixes = accepted.len() - features - claims;
    out.push(format!("Accepted: {fixes} fix(es), {features} feature(s), {claims} claim(s)"));
    push_items(
        &mut out,
        accepted.iter().map(|a| format!("{} [{}] {}", a.unit, a.kind, a.title)).collect(),
    );
    out.push(String::new());

    // Verdicts: sent back (rework).
    let verdicts = store.events(&EventFilter {
        since: Some(since),
        kind: Some(EventKind::Verdict),
        ..Default::default()
    })?;
    let reworks: Vec<String> = verdicts
        .iter()
        .filter(|e| decision(&e.data) == Some("rework"))
        .map(|e| {
            let unit = e.unit.as_deref().unwrap_or("?");
            let model = e.data.get("model").and_then(serde_json::Value::as_str).unwrap_or("?");
            format!("{unit} ({model}): {}", e.summary)
        })
        .collect();
    out.push(format!("Sent back: {}", reworks.len()));
    push_items(&mut out, reworks);
    out.push(String::new());

    // Status changes: escalations, and integrations for the scorecard.
    let statuses = store.events(&EventFilter {
        since: Some(since),
        kind: Some(EventKind::UnitStatus),
        ..Default::default()
    })?;
    let escalations: Vec<String> = statuses
        .iter()
        .filter(|e| to_status(&e.summary).is_some_and(|s| ESCALATED.contains(&s)))
        .map(|e| format!("{}: {}", e.unit.as_deref().unwrap_or("?"), e.summary))
        .collect();
    out.push(format!("Escalations: {}", escalations.len()));
    push_items(&mut out, escalations);
    out.push(String::new());

    // Held issues (F-033): listed here, never sent per issue.
    let held: Vec<_> = holds(store)?
        .into_iter()
        .filter(|h| h.at.is_some_and(|t| t >= since))
        .collect();
    out.push(format!("Held: {}", held.len()));
    push_items(
        &mut out,
        held.iter().map(|h| format!("{} [{}]: {}", h.issue, h.status, h.reason)).collect(),
    );
    out.push(String::new());

    // Trains in the window.
    let recent_trains: Vec<&TrainRow> = all_trains
        .iter()
        .filter(|t| t.at.is_some_and(|at| at >= since))
        .collect();
    let promoted = recent_trains.iter().filter(|t| t.verdict == "promoted").count();
    let failed = recent_trains.iter().filter(|t| t.verdict == "failed").count();
    out.push(format!("Trains: {promoted} promoted, {failed} failed"));
    push_items(
        &mut out,
        recent_trains
            .iter()
            .map(|t| format!("{}: {} ({})", t.name, t.verdict, t.reason))
            .collect(),
    );
    out.push(String::new());

    // Usage: the latest quota sample per account and window.
    out.push("Usage (latest sample per account and window)".to_string());
    let samples = store.latest_samples()?;
    let usage: Vec<String> = samples
        .iter()
        .map(|q| {
            let resets = q.resets_at.map_or_else(String::new, |r| format!(", resets {}", stamp(r)));
            format!(
                "{} {}: {:.0}% used{resets} (observed {})",
                q.account,
                q.window.as_str(),
                q.used_pct,
                stamp(q.observed_at)
            )
        })
        .collect();
    push_items(&mut out, usage);

    if weekly {
        out.push(String::new());
        let integrated: HashSet<String> = statuses
            .iter()
            .filter(|e| to_status(&e.summary) == Some("integrated"))
            .filter_map(|e| e.unit.clone())
            .collect();
        let fix_sessions = store
            .sessions_since(since)?
            .iter()
            .filter(|s| s.role == LaneRole::Fix)
            .count();
        let per_unit = if integrated.is_empty() {
            "n/a (no units integrated)".to_string()
        } else {
            format!(
                "{:.1} (n={} integrated)",
                fix_sessions as f64 / integrated.len() as f64,
                integrated.len()
            )
        };
        out.push(format!("Scorecard, since {}", stamp(since)));
        out.push(format!("  units integrated: {}", integrated.len()));
        out.push(format!("  work sessions per integrated unit: {per_unit} (fix sessions n={fix_sessions})"));
        out.push(format!("  trains: {promoted} promoted, {failed} failed"));
        out.push(format!("  held: {}", held.len()));
    }

    let mut text = out.join("\n");
    text.push('\n');
    Ok(text)
}

/// Internal stage `digest`. It reads the store at `db` (`InternalStage::run` gets no store).
/// Output: `digest` (text). It also appends a Notify event with `severity: "digest"`; the
/// supervisor's notify hook sends those once a day (F-031). The scorecard is added on Mondays
/// (local time).
pub struct DigestStage {
    db: PathBuf,
}

impl DigestStage {
    pub fn new(db: impl AsRef<Path>) -> DigestStage {
        DigestStage { db: db.as_ref().to_path_buf() }
    }
}

impl InternalStage for DigestStage {
    fn name(&self) -> &str {
        "digest"
    }

    fn run(&self, input: &StageInput) -> Result<StageOutput> {
        let store = Store::open(&self.db)?;
        let since = input.now - Duration::hours(24);
        let weekly = is_monday(input.now);
        let text = digest(&store, since, input.now, weekly)?;
        let event = EventRecord::new(EventKind::Notify, "stage:digest", text.clone())
            .at(input.now)
            .data(json!({"severity": "digest", "category": "pipeline"}));
        store.append_event(&event)?;
        let mut outputs = std::collections::BTreeMap::new();
        outputs.insert("digest".to_string(), json!(text));
        Ok(StageOutput { ok: true, summary: "digest written".to_string(), outputs, ..Default::default() })
    }
}

/// True when `now` is a Monday in local time: the day the stage adds the weekly scorecard.
fn is_monday(now: DateTime<Utc>) -> bool {
    now.with_timezone(&Local).weekday() == Weekday::Mon
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_read_from_the_summary() {
        assert_eq!(to_status("in-qa -> escalated: review timeout"), Some("escalated"));
        assert_eq!(to_status("queued -> fixing: claimed by lane"), Some("fixing"));
        assert_eq!(to_status("no arrow here"), None);
    }
}
