//! Long-lived `supervise` steps (DESIGN-ROLES §3, D-47). The step keeps one parent run; each
//! session is a child run (`children/NN-session`). A session that answers `continue`, that stops for
//! compaction (a context cap, or more tokens than `max_session_tokens` with no answer), or that goes
//! silent past the heartbeat, is followed by a new session that starts from a digest of the last one.
//! Restarts per day and spend per day are capped: reaching a cap holds the unit and notifies
//! (category `ceiling`). Any other declared outcome routes the unit as an ordinary step does. An
//! answer with an `owner_decision` is sent as one pipeline notice; the answer to a failed train's
//! hand-off (`data.job` "failure") is relayed as one pipeline notice even without one.

use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_adapters::sandbox::Wrapper;
use kads_adapters::{Outcome, StopReason, Usage};
use kads_core::config::{OnInvalid, Role, SuperviseCfg};
use kads_core::model::{EventKind, LaneRole, Severity, StepState};
use kads_core::prompt::Rendered;
use kads_core::records::EventRecord;
use kads_store::Store;
use serde_json::{json, Value};

use super::{add_usage, answer_of, apply_fallback, check_output, record_violations, run_turn, Ctx, Ran, Settled, StepOutcome, Turn};
use crate::dossier::{self, RunWriter};
use crate::ledger::LedgerKind;
use crate::pipeline::{self, Target};
use crate::run::{reload, set_data, settle_uncounted, Uncounted};

/// Progress notes of the last session carried into the digest.
const DIGEST_NOTES: usize = 5;
/// Characters of the last answer carried into the digest.
const DIGEST_ANSWER_CHARS: usize = 2000;
/// `data.job` of a failed train's hand-off unit; the same value as `JOB_FAILURE` in
/// `kads-train/src/handoff.rs` (kads-job does not depend on kads-train).
const JOB_FAILURE: &str = "failure";
/// `data.job` of a test-pinned culprit's hand-off (D-140); `JOB_CULPRIT` in `kads-train/src/handoff.rs`.
const JOB_CULPRIT: &str = "culprit";
/// Characters of the train's failure reason carried into the relayed notice.
const NOTICE_REASON_CHARS: usize = 200;
/// Characters of the queued repair's summary carried into the relayed notice.
const NOTICE_REPAIR_CHARS: usize = 200;

/// What one session led to, once its answer is known.
enum Verdict {
    /// The session must be replaced, for this reason (`missed heartbeat`, `compaction`).
    Restart(String),
    /// A validated answer (or the step's fallback) with its outcome.
    Answer { outcome: String, output: Option<Value>, fallback_route: Option<String> },
}

/// Tokens a session used against the compaction budget: its peak context when the adapter reports
/// one, else its total.
fn used_tokens(usage: &Usage) -> u64 {
    if usage.peak_ctx > 0 {
        usage.peak_ctx
    } else {
        usage.total_tokens()
    }
}

fn restarts_key(role: &str, now: DateTime<Utc>) -> String {
    format!("supervise.restarts.{role}.{}", now.format("%Y-%m-%d"))
}

fn restarts_today(store: &Store, role: &str, now: DateTime<Utc>) -> Result<u32> {
    Ok(store.kv_get(&restarts_key(role, now))?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// The role's spend today (UTC): the cost of its child sessions that started today.
fn spend_today(store: &Store, role: &str, now: DateTime<Utc>) -> Result<f64> {
    let since = now.format("%Y-%m-%dT00:00:00").to_string();
    let mut stmt = store
        .conn()
        .prepare("SELECT record FROM runs WHERE role = ?1 AND parent_run IS NOT NULL AND started >= ?2")?;
    let rows = stmt.query_map((role, since.as_str()), |row| row.get::<_, String>(0))?;
    let mut total = 0.0;
    for row in rows {
        let record: Value = serde_json::from_str(&row?)?;
        total += record.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
    }
    Ok(total)
}

/// The ceiling a new session (or, when `restarting`, a restart) would cross, as the hold reason.
fn ceiling(store: &Store, role: &Role, sup: &SuperviseCfg, now: DateTime<Utc>, restarting: bool) -> Result<Option<String>> {
    let spent = spend_today(store, &role.name, now)?;
    if spent > sup.cost_ceiling_usd_per_day {
        return Ok(Some(format!(
            "supervisor ceiling reached: spend ${spent:.2} today beyond ${:.2} per day ({})",
            sup.cost_ceiling_usd_per_day, role.name
        )));
    }
    if restarting {
        let used = restarts_today(store, &role.name, now)?;
        if used >= sup.max_restarts_per_day {
            return Ok(Some(format!(
                "supervisor ceiling reached: restarts {used} today, max {} per day ({})",
                sup.max_restarts_per_day, role.name
            )));
        }
    }
    Ok(None)
}

/// Hold the unit at its step for a reached ceiling, and notify it (category `ceiling`).
fn hold_session(store: &mut Store, ctx: &Ctx, run: &mut RunWriter, reason: String) -> Result<StepOutcome> {
    let (cfg, now, unit, step) = (ctx.cfg, ctx.now, ctx.unit.as_str(), ctx.step.as_str());
    store.append_event(
        &EventRecord::new(EventKind::Supervisor, "agent", format!("{unit} at {step}: {reason}"))
            .at(now)
            .unit(unit)
            .data(json!({"step": step, "gate": "supervisor ceiling", "detail": reason})),
    )?;
    store.append_event(
        &EventRecord::new(EventKind::Notify, "agent", format!("{unit} at {step}: {reason}"))
            .at(now)
            .unit(unit)
            .data(json!({"severity": Severity::Pipeline.as_str(), "category": "ceiling", "step": step})),
    )?;
    pipeline::route_to(store, cfg, unit, Target::Hold(reason.clone()), &reason, now)?;
    run.finish(&*store, "held", Some("held"), now)?;
    Ok(StepOutcome::Held { reason })
}

/// The first `n` characters of `text`, with an ellipsis when it was longer.
fn head_chars(text: &str, n: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= n {
        return text.to_string();
    }
    let mut head: String = text.chars().take(n).collect();
    head.push('…');
    head
}

/// The notice relaying the answer to a failed train's hand-off: the train, why it failed, Sol's
/// summary and the repair it queued, if any. Keys are those of `kads-train/src/handoff.rs`
/// (`failure_data`) and of train-sol-unblocker.md's answer.
fn failure_notice(unit_id: &str, data: &Value, output: Option<&Value>, summary: &str) -> String {
    let train = data.get("train").and_then(Value::as_str).unwrap_or("?");
    let reason = head_chars(data.get("reason").and_then(Value::as_str).unwrap_or_default(), NOTICE_REASON_CHARS);
    let summary = summary.trim();
    let summary = if summary.is_empty() { "Sol gave no summary".to_string() } else { format!("Sol: {summary}") };
    let mut text = format!("{unit_id}: train {train} failed ({reason}). {summary}");
    if let Some(repair) = output.and_then(|o| o.get("repair")).filter(|r| r.is_object()) {
        let what = head_chars(repair.get("summary").and_then(Value::as_str).unwrap_or_default(), NOTICE_REPAIR_CHARS);
        if what.is_empty() {
            text.push_str(" Repair queued.");
        } else {
            text.push_str(&format!(" Repair queued: {what}"));
        }
    }
    text
}

/// The relayed notice of a culprit hand-off's answer (D-140): the culprit, the pinned tests, the train,
/// Sol's summary and any repair queued.
fn culprit_notice(unit_id: &str, data: &Value, output: Option<&Value>, summary: &str) -> String {
    let train = data.get("train").and_then(Value::as_str).unwrap_or("?");
    let culprit = data.get("culprit_unit").and_then(Value::as_str).unwrap_or("?");
    let reason = head_chars(data.get("reason").and_then(Value::as_str).unwrap_or_default(), NOTICE_REASON_CHARS);
    let summary = summary.trim();
    let summary = if summary.is_empty() { "Sol gave no summary".to_string() } else { format!("Sol: {summary}") };
    let mut text = format!("{unit_id}: culprit {culprit} taken off train {train} ({reason}). {summary}");
    if let Some(repair) = output.and_then(|o| o.get("repair")).filter(|r| r.is_object()) {
        let what = head_chars(repair.get("summary").and_then(Value::as_str).unwrap_or_default(), NOTICE_REPAIR_CHARS);
        if what.is_empty() {
            text.push_str(" Repair queued.");
        } else {
            text.push_str(&format!(" Repair queued: {what}"));
        }
    }
    text
}

fn tail_chars(text: &str, n: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(n)).collect()
}

/// The digest a fresh session starts from: the last progress notes and the tail of the last answer.
fn digest(store: &Store, child_run: i64, session: u32, reason: &str, last: &str) -> Result<String> {
    let record = store.get_run(child_run)?.map(|run| run.record).unwrap_or(Value::Null);
    let notes: Vec<String> = record
        .get("progress")
        .and_then(Value::as_array)
        .map(|items| {
            let start = items.len().saturating_sub(DIGEST_NOTES);
            items[start..]
                .iter()
                .filter_map(|n| n.get("note").and_then(Value::as_str))
                .map(|n| format!("- {n}"))
                .collect()
        })
        .unwrap_or_default();
    let tail = tail_chars(last, DIGEST_ANSWER_CHARS);
    let mut text = format!("Supervisor digest: session {session} ended ({reason}). This is a fresh session for the same role.\n");
    text.push_str("Progress notes from that session, oldest first:\n");
    if notes.is_empty() {
        text.push_str("- (none)\n");
    } else {
        text.push_str(&notes.join("\n"));
        text.push('\n');
    }
    text.push_str("Its last answer, the end of its text:\n");
    if tail.trim().is_empty() {
        text.push_str("(none)\n");
    } else {
        text.push_str(&tail);
        text.push('\n');
    }
    text.push_str("Continue from here.");
    Ok(text)
}

/// Run a supervise step: sessions one after another under `run` until one declares an outcome other
/// than `continue`, or a ceiling holds the unit.
#[allow(clippy::too_many_arguments)] // the step's identity and its prepared worktree, sandbox and prompt
pub(super) fn run_supervised(
    store: &mut Store,
    ctx: &Ctx,
    role: &Role,
    sup: &SuperviseCfg,
    run: &mut RunWriter,
    wt: &Path,
    wrapper: Option<&Wrapper>,
    rendered: &Rendered,
) -> Result<StepOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit.as_str();
    let step = ctx.step.as_str();
    let unit_now = reload(&*store, unit_id)?;
    let attempt = dossier::step_round(&unit_now, step);
    let pipeline_name = unit_now.pipeline.clone().unwrap_or_default();
    let mut prompt = rendered.text.clone();
    let mut session_no = 0u32;

    loop {
        session_no += 1;
        let mut last_text: String;
        if let Some(reason) = ceiling(&*store, role, sup, now, false)? {
            return hold_session(store, ctx, run, reason);
        }
        let unit = reload(&*store, unit_id)?;
        let mut child = RunWriter::start(
            &*store,
            &ctx.runs_root,
            &unit,
            &pipeline_name,
            "session",
            &role.name,
            &ctx.agent,
            ctx.lane.as_deref(),
            attempt,
            Some(run.run_id),
            None,
            now,
        )?;
        run.add_child(&*store, &child, &format!("session {session_no}"), "supervise", step)?;
        let shown = if session_no == 1 {
            Rendered {
                text: rendered.text.clone(),
                sha256: rendered.sha256.clone(),
                sources: rendered.sources.clone(),
                variant: rendered.variant.clone(),
            }
        } else {
            Rendered { text: prompt.clone(), sha256: dossier::sha256_hex(prompt.as_bytes()), sources: rendered.sources.clone(), variant: None }
        };
        child.write_prompt(&shown)?;

        let mut session_prompt = prompt.clone();
        let mut resume: Option<String> = None;
        let mut retried = false;
        let verdict = loop {
            let turn = Turn {
                prompt: &session_prompt,
                cwd: wt,
                write: false,
                resume: resume.clone(),
                run_dir: &child.dir,
                run_id: child.run_id,
                kind: LedgerKind::Agent,
                session_group: format!("{step}:{}", child.run_id),
                sandbox: wrapper,
                duet: None,
            };
            let session_log = child.dir.join("session.log");
            let log_offset = fs::metadata(&session_log).map(|m| m.len()).unwrap_or(0);
            let (result, state) = match run_turn(store, ctx, LaneRole::Fix, &turn)? {
                Ran::Session { result, state } => (result, state),
                Ran::Identity { reason } => {
                    child.finish(&*store, "identity", Some("identity"), now)?;
                    run.finish(&*store, "identity", Some("identity"), now)?;
                    pipeline::place_at(store, cfg, unit_id, step, StepState::Waiting, None, &reason, now)?;
                    return Ok(StepOutcome::NotAnAttempt { reason: "identity".to_string() });
                }
                Ran::Driver { reason } => {
                    child.finish(&*store, "driver-error", Some("driver-error"), now)?;
                    run.finish(&*store, "driver-error", Some("driver-error"), now)?;
                    pipeline::route_to(store, cfg, unit_id, Target::Fail, &reason, now)?;
                    return Ok(StepOutcome::Failed { reason });
                }
            };
            add_usage(&mut child, ctx, &result.usage)?;
            if result.log_path.exists() {
                child.link_session_log(&result.log_path)?;
            }
            if wrapper.is_some() {
                record_violations(&mut child, &session_log, log_offset)?;
            }
            let raw = result.text.clone();
            last_text = raw.clone();

            // A missed heartbeat or a context cap replaces the session; they are not attempts to route.
            let stopped = match &result.outcome {
                Outcome::Stalled { reason: StopReason::Quiet { .. } | StopReason::FirstEventTimeout { .. } } => {
                    Some("missed heartbeat")
                }
                Outcome::Killed { reason: StopReason::ContextCap { .. } } => Some("compaction"),
                Outcome::Killed { reason: StopReason::LoopDetected { .. } } => Some("loop detected"),
                _ => None,
            };
            if stopped.is_none() && !result.outcome.counts_as_attempt() {
                child.finish(&*store, state, Some(state), now)?;
                run.finish(&*store, state, Some(state), now)?;
                settle_uncounted(
                    &*store,
                    cfg,
                    &Uncounted {
                        outcome: &result.outcome,
                        model: &ctx.model,
                        account: ctx.account.as_ref().map(|a| a.name.as_str()),
                        lane: ctx.lane.as_deref().unwrap_or(""),
                        unit: unit_id,
                        source: "agent",
                    },
                    now,
                )?;
                pipeline::place_at(store, cfg, unit_id, step, StepState::Waiting, None, &format!("{state}: session did not count"), now)?;
                return Ok(StepOutcome::NotAnAttempt { reason: state.to_string() });
            }

            let output = answer_of(&*store, child.run_id, &raw)?;
            let over = used_tokens(&result.usage) > sup.max_session_tokens;
            if let Some(reason) = stopped.or((output.is_none() && over).then_some("compaction")) {
                break Verdict::Restart(reason.to_string());
            }
            match check_output(cfg, role, output.as_ref(), 0, 0) {
                Ok(outcome) => break Verdict::Answer { outcome, output, fallback_route: None },
                Err(errs) => {
                    child.write_invalid_output(&raw, &errs)?;
                    if !retried && role.on_invalid == OnInvalid::RetryOnce {
                        retried = true;
                        session_prompt = format!(
                            "{prompt}\n\nYour previous answer failed validation: {}; answer again with valid JSON.",
                            errs.join("; ")
                        );
                        resume = result.session_id.clone();
                        continue;
                    }
                    match apply_fallback(store, ctx, run, role, &errs)? {
                        Settled::Apply { outcome, output, fallback_route } => {
                            break Verdict::Answer { outcome, output, fallback_route };
                        }
                        Settled::Stop(stop) => {
                            child.finish(&*store, "invalid", Some("invalid"), now)?;
                            return Ok(stop);
                        }
                    }
                }
            }
        };

        let (replace, outcome, output, fallback_route) = match verdict {
            Verdict::Restart(reason) => (Some(reason), String::new(), None, None),
            Verdict::Answer { outcome, output, fallback_route } if outcome == "continue" => {
                (Some("continue".to_string()), outcome, output, fallback_route)
            }
            Verdict::Answer { outcome, output, fallback_route } => (None, outcome, output, fallback_route),
        };

        if let Some(reason) = replace {
            child.finish(&*store, "done", Some(&format!("restart: {reason}")), now)?;
            if let Some(hold_reason) = ceiling(&*store, role, sup, now, true)? {
                return hold_session(store, ctx, run, hold_reason);
            }
            let restarts = restarts_today(&*store, &role.name, now)? + 1;
            store.kv_set(&restarts_key(&role.name, now), &restarts.to_string(), now)?;
            store.append_event(
                &EventRecord::new(
                    EventKind::Supervisor,
                    "agent",
                    format!("{unit_id} at {step}: session {session_no} ended ({reason}); restart {restarts} of {} today", sup.max_restarts_per_day),
                )
                .at(now)
                .unit(unit_id)
                .data(json!({"step": step, "session": session_no, "reason": reason, "restarts_today": restarts})),
            )?;
            prompt = format!("{}\n\n{}", rendered.text, digest(&*store, child.run_id, session_no, &reason, &last_text)?);
            continue;
        }

        // A declared outcome other than `continue`: the step is done and routes like any other.
        child.finish(&*store, "done", Some(&outcome), now)?;
        let mut unit = reload(&*store, unit_id)?;
        if role.output_to == "unit" {
            if let Some(out) = output.as_ref() {
                let mut outputs = unit.data.get("outputs").cloned().unwrap_or_else(|| json!({}));
                if !outputs.is_object() {
                    outputs = json!({});
                }
                outputs[role.name.as_str()] = out.clone();
                set_data(&mut unit, "outputs", outputs);
            }
        }
        if let Some(route) = fallback_route.as_deref() {
            set_data(&mut unit, "fallback_route", json!(route));
        }
        store.upsert_unit(&unit)?;
        if let Some(out) = output.as_ref() {
            run.write_output(out)?;
        }
        run.finish(&*store, "done", Some(&outcome), now)?;
        // A culprit hand-off's answer (D-140) is relayed the same way as a failure's (`culprit_notice`).
        // A postponed train's answer names what the owner must decide (train-sol-postponed.md). It is
        // sent as one pipeline notice, "Needs you", as the Python handle_postponed sent it. An answer
        // with no owner_decision sends nothing, except the answer to a failed train's hand-off
        // (`data.job` "failure"): that is relayed as one pipeline notice naming the train, its
        // reason, Sol's summary and any repair queued (train-sol-unblocker.md asks for no
        // owner_decision, and the answer used to be filed silently). The owner_decision notice takes
        // precedence; one answer sends at most one notice.
        let decision = output
            .as_ref()
            .and_then(|o| o.get("owner_decision"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|d| !d.is_empty());
        let summary = output.as_ref().and_then(|o| o.get("summary")).and_then(Value::as_str).unwrap_or_default();
        if let Some(decision) = decision {
            store.append_event(
                &EventRecord::new(EventKind::Notify, "supervisor", format!("{unit_id}: {summary} Needs you: {decision}"))
                    .at(now)
                    .data(json!({ "severity": Severity::Pipeline.as_str(), "category": "pipeline" })),
            )?;
        } else if let Some(text) = match unit.data.get("job").and_then(Value::as_str) {
            Some(JOB_FAILURE) => Some(failure_notice(unit_id, &unit.data, output.as_ref(), summary)),
            Some(JOB_CULPRIT) => Some(culprit_notice(unit_id, &unit.data, output.as_ref(), summary)),
            _ => None,
        } {
            store.append_event(
                &EventRecord::new(EventKind::Notify, "supervisor", text)
                    .at(now)
                    .unit(unit_id)
                    .data(json!({ "severity": Severity::Pipeline.as_str(), "category": "pipeline" })),
            )?;
        }
        let placed = pipeline::advance(store, cfg, unit_id, &outcome, now)?;
        if let Some(parent) = unit.parent.clone() {
            pipeline::check_join(store, cfg, &parent, now)?;
        }
        return Ok(StepOutcome::Routed { outcome, to: format!("{}:{}", placed.step, placed.state.as_str()) });
    }
}
