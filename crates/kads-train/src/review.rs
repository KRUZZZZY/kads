//! Review of supervisor repairs (stream/train; owner 2026-11-18: "it should be able to review the Sol
//! changes to the train and to the CI").
//!
//! A verified repair (D-58) made by the supervise session is queued with status `review` when
//! `[repair] review_step` is set. [`request`] puts one review unit at that step; its role is served by
//! a different model than the supervisor's. [`reconcile`] (run by the `train-watch` job) reads the
//! verdict back:
//!
//! - accept: the repair becomes `pending`, so the next train applies it and runs its full bar and
//!   gates on it (nothing here relaxes them), and the train's candidate push carries it to `ci/*`;
//! - reject (or the review unit is dropped or failed): the repair becomes `rejected` and goes back to
//!   the supervisor with the review as the error to correct (a `repair-rejected` hand-off), up to
//!   `[repair] max_review_rounds` rejections per failed train; the next one is held and a person is told.
//!
//! Every step is idempotent and keyed in kv, so a restart between two passes repeats nothing.

use crate::handoff;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState};
use kads_core::records::EventRecord;
use kads_job::checks::git;
use kads_job::pipeline;
use kads_store::{RepairRecord, Store, REPAIR_PENDING, REPAIR_REJECTED, REPAIR_REVIEW};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

/// Trigger kind the review units are submitted under (pipeline.toml `[[trigger]]`).
pub const TRIGGER_KIND: &str = "repair-review";
/// Most bytes of the repair's diff the review unit carries.
const DIFF_MAX: usize = 60_000;

fn unit_key(repair: &str) -> String {
    format!("repair.review.unit.{repair}")
}

fn rounds_key(train: &str) -> String {
    format!("repair.review.rejections.{train}")
}

/// Puts the review unit for a repair waiting in `review`. Returns its id, or None when no review step
/// is configured, the repair is not waiting for review, or its unit exists already.
pub fn request(store: &mut Store, cfg: &ConfigSet, rec: &RepairRecord, now: DateTime<Utc>) -> Result<Option<String>> {
    let step = cfg.repo.repair.review_step.trim();
    if step.is_empty() || rec.status != REPAIR_REVIEW || store.kv_get(&unit_key(&rec.id))?.is_some() {
        return Ok(None);
    }
    let repo = Path::new(&cfg.repo.repo.path);
    let diff = git(repo, &["show", "--stat", "--patch", "--format=%H %s", rec.commit.as_str()]).unwrap_or_default();
    let diff: String = if diff.len() > DIFF_MAX {
        let mut cut = DIFF_MAX;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}\n... (diff cut at {DIFF_MAX} bytes; read the commit itself)", &diff[..cut])
    } else {
        diff
    };
    let round = rejections(store, &rec.train)? + 1;
    let data = json!({
        "job": "repair-review",
        "repair_id": rec.id,
        "train": rec.train,
        "base": rec.base_name,
        "summary": rec.summary,
        "commit": rec.commit,
        "branch": rec.branch,
        "source_head": rec.source_head,
        "paths": rec.paths,
        "checks": rec.checks,
        "diff": diff,
        "round": round,
        "max_rounds": cfg.repo.repair.max_review_rounds,
    });
    let id = pipeline::submit_at(store, cfg, TRIGGER_KIND, &rec.id, now, data, Some(step))
        .with_context(|| format!("queueing the review of repair {}", rec.id))?;
    store.kv_set(&unit_key(&rec.id), &id, now)?;
    event(store, now, &id, &format!("repair {} waits for review {id} (round {round})", rec.id))?;
    Ok(Some(id))
}

/// Rejections so far for repairs of one failed train.
fn rejections(store: &Store, train: &str) -> Result<u32> {
    Ok(store.kv_get(&rounds_key(train))?.and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// The verdict of a finished review unit: Some(true) accepted, Some(false) rejected (or the unit was
/// dropped or failed), None while it is still open.
fn verdict(store: &Store, unit_id: &str) -> Result<Option<bool>> {
    let Some(unit) = store.get_unit(unit_id)? else {
        return Ok(Some(false));
    };
    match unit.state {
        Some(StepState::Done) => {
            let outcome = unit.data.pointer("/prev/outcome").and_then(Value::as_str).unwrap_or("");
            Ok(Some(outcome == "accept"))
        }
        Some(StepState::Dropped) | Some(StepState::Failed) => Ok(Some(false)),
        Some(StepState::Held) => Ok(Some(false)),
        _ => Ok(None),
    }
}

/// The reviewer's words: the summary and blocking entries of the review unit's last run output.
fn review_text(store: &Store, unit_id: &str) -> String {
    let runs = store.runs_for_unit(unit_id).unwrap_or_default();
    for run in runs.iter().rev() {
        let Some(dir) = run.run_dir.as_deref() else { continue };
        let Ok(text) = fs::read_to_string(Path::new(dir).join("output.json")) else { continue };
        let Ok(out) = serde_json::from_str::<Value>(&text) else { continue };
        let summary = out.get("summary").and_then(Value::as_str).unwrap_or("").to_string();
        let blocking: Vec<String> = out
            .get("blocking")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|b| {
                        format!(
                            "{}: {} ({})",
                            b.get("category").and_then(Value::as_str).unwrap_or("-"),
                            b.get("what").and_then(Value::as_str).unwrap_or(""),
                            b.get("evidence").and_then(Value::as_str).unwrap_or("")
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        return if blocking.is_empty() { summary } else { format!("{summary} Blocking: {}", blocking.join("; ")) };
    }
    store
        .get_unit(unit_id)
        .ok()
        .flatten()
        .map(|u| u.status_reason)
        .unwrap_or_else(|| "the review unit is gone".to_string())
}

/// One pass over the repairs waiting for review: requests a missing review unit, and applies each
/// finished verdict. Returns one line per change.
pub fn reconcile(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>) -> Result<Vec<String>> {
    if cfg.repo.repair.review_step.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let waiting: Vec<RepairRecord> = store.repairs(None)?.into_iter().filter(|r| r.status == REPAIR_REVIEW).collect();
    for rec in waiting {
        let Some(unit_id) = store.kv_get(&unit_key(&rec.id))? else {
            if let Some(id) = request(store, cfg, &rec, now)? {
                out.push(format!("review {id} queued for repair {}", rec.id));
            }
            continue;
        };
        match verdict(store, &unit_id)? {
            None => {}
            Some(true) => {
                if store.set_repair_status(&rec.id, REPAIR_REVIEW, REPAIR_PENDING, now)? {
                    event(store, now, &unit_id, &format!("repair {} accepted by review {unit_id}: the next train applies it", rec.id))?;
                    out.push(format!("repair {} accepted", rec.id));
                }
            }
            Some(false) => {
                if !store.set_repair_status(&rec.id, REPAIR_REVIEW, REPAIR_REJECTED, now)? {
                    continue;
                }
                let review = review_text(store, &unit_id);
                let round = rejections(store, &rec.train)? + 1;
                store.kv_set(&rounds_key(&rec.train), &round.to_string(), now)?;
                let max = cfg.repo.repair.max_review_rounds;
                if round >= max.max(1) {
                    let text = format!(
                        "Train repair {} for {} was rejected by review {round} time(s) (max_review_rounds {max}); it is held and a person is needed. Last review: {}",
                        rec.id,
                        rec.train,
                        truncate(&review, 400)
                    );
                    notify(store, now, &text)?;
                    event(store, now, &unit_id, &format!("repair {} rejected (round {round}); held for a person", rec.id))?;
                    out.push(format!("repair {} rejected, held (round {round})", rec.id));
                } else {
                    let back = handoff::repair_rejected(store, cfg, &cfg.repo, &rec, &review, round, now)?;
                    event(
                        store,
                        now,
                        &unit_id,
                        &format!("repair {} rejected (round {round}); back to the supervisor as {}", rec.id, back.as_deref().unwrap_or("-")),
                    )?;
                    out.push(format!("repair {} rejected, back to the supervisor (round {round})", rec.id));
                }
            }
        }
    }
    Ok(out)
}

fn event(store: &Store, now: DateTime<Utc>, unit: &str, summary: &str) -> Result<()> {
    store.append_event(&EventRecord::new(EventKind::Train, "repair-review", summary).at(now).unit(unit))?;
    Ok(())
}

fn notify(store: &Store, now: DateTime<Utc>, text: &str) -> Result<()> {
    store.append_event(
        &EventRecord::new(EventKind::Notify, "repair-review", text)
            .at(now)
            .data(json!({ "severity": "pipeline", "category": "pipeline" })),
    )?;
    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
