//! One review of a unit that is in QA. The reviewer is a fresh session on the unit's worktree.
//! Its answer goes through [`review::decide`], and this module applies the decision: accept (one
//! transaction, then the TSV export), rework (back to the fix lane with the findings as notes),
//! advance a feature to its second stage, escalate, or leave the unit as it was when the review
//! does not count.
//!
//! A reviewer may make one small fix (ACCEPT-FIXED). The fix is kept only when it passes the
//! small-fix limits. Otherwise its commits are saved as a patch and dropped, and the dropped
//! commit is the evidence for the rework.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use kads_adapters::{AccountSpec, AdapterError, Caps, CancelToken, Outcome, SessionRequest};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockCategory, BlockKind, EventKind, LaneRole, UnitKind, UnitStatus, Verdict};
use kads_core::records::{AccountBlock, AcceptedRow, EventRecord, SessionRecord, Unit};
use kads_store::Store;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::brief::{self, ReviewBrief};
use crate::checks::git;
use crate::escalate;
use crate::glob::any_match;
use crate::ledger::{self, LedgerKind};
use crate::review::{
    allowed, decide, parse_answer, verify_small_fix, weakening, BlockingEntry, FileChange,
    RejectionRecord, ReviewAnswer, ReviewAttempts, ReviewDecision, ReviewInput, ReviewKind,
};
use crate::run::{self, SessionRunner, Uncounted};
use crate::session_run;
use crate::status;

/// Everything one review needs. Mirrors `FixJob`; `lane` is the review lane.
pub struct ReviewJob<'a> {
    pub cfg: &'a ConfigSet,
    pub store: &'a mut Store,
    pub runner: &'a dyn SessionRunner,
    pub runs_root: PathBuf,
    pub lane: String,
    pub unit: String,
    pub model: String,
    pub account: Option<AccountSpec>,
    pub caps: Caps,
    pub now: DateTime<Utc>,
    pub cancel: CancelToken,
}

/// What happened. Every variant leaves the store consistent.
#[derive(Debug, Serialize, PartialEq)]
pub enum ReviewOutcome {
    /// The unit is not in QA (`in-qa` or `feature-verify`).
    NotAvailable,
    /// The review did not count (limit, refusal, transient, stall, cancel). The unit is unchanged.
    Cancelled,
    /// The answer was unusable or unfounded; the unit stays in QA for another review.
    Retry { reason: String },
    /// Accepted. The unit is `accepted` and the accepted ledger has its row.
    Accepted { verdict: Verdict },
    /// D-170: the accept was sampled for a spot check. The unit is back in QA, and only lane `by`
    /// may give it its second, final review; nothing is in the accepted ledger yet.
    SpotCheck { by: String },
    /// A feature passed its code review and moves to feature verification.
    FeatureStage,
    /// Sent back to the fix lane. `round` is the round the fix lane runs next; the unit's own
    /// `round` is counted by that fix session, not here.
    Rework { round: u32 },
    /// Moved up the ladder (or to the human queue). `to` is the new rung.
    Escalated { to: String },
    /// The session could not run. The unit is back in its previous status.
    DriverError { reason: String },
}

/// Run one review of `job.unit`.
pub fn run_review(job: ReviewJob) -> Result<ReviewOutcome> {
    let ReviewJob {
        cfg,
        store,
        runner,
        runs_root,
        lane,
        unit,
        model,
        account,
        caps,
        now,
        cancel,
    } = job;

    let prev = run::reload(store, &unit)?;
    if !matches!(prev.status, UnitStatus::InQa | UnitStatus::FeatureVerify) {
        return Ok(ReviewOutcome::NotAvailable);
    }
    // D-170: a unit awaiting its spot check is the `by` lane's alone, whoever asks.
    if kads_dispatch::strength::spot_check_by(&prev).is_some_and(|by| by != lane) {
        return Ok(ReviewOutcome::NotAvailable);
    }
    // The fix lane keeps holding the unit; only the status and the reviewer lane change.
    let mut marked = prev.clone();
    run::set_data(&mut marked, "reviewer_lane", json!(lane));
    store.upsert_unit(&marked)?;
    status::set(store, cfg, &unit, UnitStatus::Reviewing, &format!("review started by {lane}"), "review", now)?;

    let ctx = Ctx {
        cfg,
        runner,
        runs_root,
        lane,
        unit_id: unit,
        model,
        account,
        caps,
        now,
        cancel,
        tracker: session_run::Tracker::default(),
    };
    let result = review(store, &ctx, &prev);
    // The session's `runs` row (kads stats). `apply` set the decided outcome; a review that did not
    // count keeps the session's state. A failure to write it never changes the outcome.
    let fallback = match &result {
        Ok(ReviewOutcome::DriverError { .. }) | Err(_) => Some("driver-error"),
        _ => None,
    };
    let _ = session_run::finish(store, &ctx.tracker, fallback, now);
    match result {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            let still_reviewing = run::reload(store, &ctx.unit_id)
                .map(|u| u.status == UnitStatus::Reviewing)
                .unwrap_or(false);
            if still_reviewing {
                let _ = run::restore(ctx.cfg, store, &prev, &format!("review step failed: {e:#}"), now);
            }
            Err(e)
        }
    }
}

/// Everything except the status change that `run_review` has already made.
struct Ctx<'a> {
    cfg: &'a ConfigSet,
    runner: &'a dyn SessionRunner,
    runs_root: PathBuf,
    lane: String,
    unit_id: String,
    model: String,
    account: Option<AccountSpec>,
    caps: Caps,
    now: DateTime<Utc>,
    cancel: CancelToken,
    tracker: session_run::Tracker,
}

/// What the decision step needs to know about the session that produced the answer.
struct Facts<'a> {
    kind: ReviewKind,
    answer: Option<&'a ReviewAnswer>,
    session: i64,
    text: &'a str,
}

fn review(store: &mut Store, ctx: &Ctx, prev: &Unit) -> Result<ReviewOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit_id.as_str();
    let kind = review_kind(prev);

    // 1. Where the work is. A unit without a recorded head cannot be reviewed.
    let repo = brief::repo_path(cfg);
    let base = run::fix_base(cfg, &*store);
    let wt = worktree_of(cfg, &repo, prev);
    let branch = prev.branch.clone().unwrap_or_else(|| run::branch_for(cfg, prev));
    let Some(head_after) = prev.data.get("head_after").and_then(Value::as_str).map(str::to_string) else {
        return driver_gone(cfg, store, prev, "no head_after is recorded for this unit".to_string(), now);
    };
    if !wt.exists() {
        return driver_gone(cfg, store, prev, format!("worktree {} is missing", wt.display()), now);
    }
    let range = format!("{base}..{head_after}");
    let diffstat = git(&wt, &["diff", "--stat", range.as_str()])?;

    // 2. The brief.
    let mut reviews = prev
        .data
        .get("reviews")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // D-170: the spot checker reviews blind; the sampled accept it checks is not in its brief.
    if pending_spot(prev).is_some() {
        reviews.retain(|r| r.get("spot_check").and_then(Value::as_str) != Some("sampled"));
    }
    let attempts: ReviewAttempts = prev
        .data
        .get("review_attempts")
        .map(|v| serde_json::from_value::<ReviewAttempts>(v.clone()))
        .transpose()?
        .unwrap_or_default();
    let unfounded = if attempts.unfounded_seen {
        prev.data.get("last_review_text").and_then(Value::as_str)
    } else {
        None
    };
    let verdicts = allowed(kind, cfg.policy.review.small_fix.enabled);
    let brief_text = brief::review_brief_for(
        cfg,
        &*store,
        prev,
        &ReviewBrief {
            kind,
            branch: &branch,
            base: &base,
            head: &head_after,
            worktree: &wt,
            diffstat: &diffstat,
            verdicts: &verdicts,
            small_fix: &cfg.policy.review.small_fix,
            evidence_regex: &cfg.policy.review.evidence_regex,
            negctl: prev.data.get("negctl"),
            reviews: &reviews,
            unfounded,
        },
        prev.round,
    )?;
    let run_dir = unique_dir(&ctx.runs_root, &format!("{}.review.r{}", run::slug(unit_id), prev.round))?;
    fs::write(run_dir.join("brief.md"), &brief_text)?;
    let run_name = run_dir
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let run_dir_text = run_dir.display().to_string();

    // 3. Ledger row (a review never counts against the budget) and the session record.
    let account_name = ctx.account.as_ref().map(|a| a.name.clone());
    let lid = ledger::start(
        &*store,
        unit_id,
        LedgerKind::Review,
        &ctx.model,
        &run_dir_text,
        &format!("review:{run_name}"),
        now,
    )?;
    let sid = store.start_session(&SessionRecord {
        id: 0,
        unit: unit_id.to_string(),
        lane: ctx.lane.clone(),
        role: LaneRole::Review,
        purpose: "review".to_string(),
        account: account_name.clone(),
        model: ctx.model.clone(),
        adapter: ctx.runner.name(),
        started: now,
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: Some(run_dir_text.clone()),
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: Some(crate::owner_pid()),
        detail: String::new(),
    })?;
    session_run::start(
        &*store,
        cfg,
        &ctx.tracker,
        &session_run::Start {
            engine: "builtin:review",
            unit: prev,
            lane: &ctx.lane,
            agent: &ctx.model,
            account: account_name.as_deref(),
            attempt: prev.round,
            run_dir: &run_dir_text,
            prompt: &brief_text,
            session: sid,
            now,
        },
    )?;
    let mut start_event = EventRecord::new(
        EventKind::SessionStart,
        "review",
        format!("{} started review {} on {unit_id}", ctx.lane, ctx.model),
    )
    .at(now)
    .lane(ctx.lane.as_str())
    .unit(unit_id)
    .data(json!({
        "session": sid,
        "model": ctx.model,
        "review": kind_name(kind),
        "range": range,
        "round": prev.round,
    }));
    if let Some(name) = &account_name {
        start_event = start_event.account(name.as_str());
    }
    store.append_event(&start_event)?;

    // 4. Run the reviewer. Only the small-fix path may write, and only when it is enabled.
    let req = SessionRequest {
        unit: unit_id.to_string(),
        lane: ctx.lane.clone(),
        role: LaneRole::Review,
        purpose: "review".to_string(),
        model: ctx.model.clone(),
        effort: None,
        prompt: brief_text,
        cwd: wt.clone(),
        run_dir: run_dir.clone(),
        write: cfg.policy.review.small_fix.enabled,
        resume: None,
        account: ctx.account.clone(),
        caps: ctx.caps.clone(),
        env: BTreeMap::new(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    };
    let result = match ctx.runner.run(&req, &ctx.cancel) {
        Ok(r) => r,
        Err(AdapterError::AccountMismatch(msg)) => {
            if let Some(acc) = &ctx.account {
                store.set_block(&AccountBlock {
                    account: acc.name.clone(),
                    kind: BlockKind::Identity,
                    window: None,
                    until: None,
                    reason: msg.clone(),
                    source: "review".to_string(),
                    set_at: now,
                })?;
            }
            ledger::finish(&*store, lid, None, true, json!({"outcome": "identity"}))?;
            store.finish_session(sid, "driver-error", None, now, None, None, None, &msg)?;
            store.append_event(
                &EventRecord::new(EventKind::SessionEnd, "review", format!("identity mismatch: {msg}"))
                    .at(now)
                    .unit(unit_id)
                    .lane(ctx.lane.as_str()),
            )?;
            run::restore(cfg, store, prev, "account identity mismatch; nothing was spent", now)?;
            return Ok(ReviewOutcome::Cancelled);
        }
        Err(e) => {
            let reason = e.to_string();
            store.finish_session(sid, "driver-error", None, now, None, None, None, &reason)?;
            return driver_failure(store, ctx, prev, lid, &reason);
        }
    };

    // 5. How the session ended.
    let minutes = run::minutes_between(result.started, result.finished);
    let state = run::state_name(&result.outcome);
    let rc = match &result.outcome {
        Outcome::Completed { rc } => Some(*rc),
        _ => None,
    };
    store.finish_session(
        sid,
        state,
        rc,
        result.finished,
        Some(result.usage.cost_usd),
        Some(result.usage.input),
        Some(result.usage.output),
        &run::detail_of(&result.outcome),
    )?;
    store.append_event(
        &EventRecord::new(
            EventKind::SessionEnd,
            "review",
            format!("{} review session {sid} ended: {state}", ctx.lane),
        )
        .at(result.finished)
        .lane(ctx.lane.as_str())
        .unit(unit_id)
        .data(json!({
            "session": sid,
            "outcome": state,
            "rc": rc,
            "cost_usd": result.usage.cost_usd,
            "input_tokens": result.usage.input,
            "output_tokens": result.usage.output,
        })),
    )?;
    // 5b. D-174: a review lane's subagents (Claude models gathering evidence for the reviewer): their
    // own session rows (role review, purpose `subagent:<name>`), a limit one hit settled on its model and
    // account, and the event naming what ran, as for a fix session's subagents (D-127). Recorded whatever
    // the outcome: they ran and spent either way. Nothing here touches `data.fix_models`: a reviewer's
    // helpers did not fix the branch (D-107), and the verdict is read from the driver's answer alone.
    if let Some(report) = crate::solo::read_report(&run_dir) {
        run::record_subagents(&*store, cfg, &report, &ctx.lane, unit_id, &run_dir_text, &result, sid, account_name.as_deref(), LaneRole::Review)?;
    }
    if let Outcome::DriverError { reason } = &result.outcome {
        return driver_failure(store, ctx, prev, lid, reason);
    }

    // 6. A review that does not count leaves the unit in QA (F-024).
    if !result.outcome.counts_as_attempt() {
        ledger::finish(&*store, lid, Some(minutes), true, json!({"outcome": state}))?;
        run::settle_uncounted(
            &*store,
            cfg,
            &Uncounted {
                outcome: &result.outcome,
                model: &ctx.model,
                account: account_name.as_deref(),
                lane: &ctx.lane,
                unit: unit_id,
                source: "review",
            },
            now,
        )?;
        run::restore(cfg, store, prev, &format!("review {state}: review did not count"), now)?;
        return Ok(ReviewOutcome::Cancelled);
    }

    // 7. Counted. Look at what the reviewer left in the worktree.
    let answer = parse_answer(&result.text);
    let verdict_reported = answer.as_ref().map(|a| a.verdict);
    // Untracked ctest output (`Testing/`) is not a leftover that voids the verdict (D-138), but it
    // is still saved and cleaned with everything else.
    let status = run::porcelain(&wt)?;
    let dirty = run::dirty_beyond_ignorable(&status);
    if !status.trim().is_empty() {
        save_leftover(&wt, &run_dir)?;
    }
    let mut small_fix_verified: Option<Result<(), String>> = None;
    let moved_head = run::head(&wt)? != head_after;
    if moved_head {
        if verdict_reported == Some(Verdict::AcceptFixed) {
            let check = verify_fix(cfg, &wt, &head_after)?;
            if check.is_err() {
                drop_commits(&wt, &head_after, &run_dir)?;
            }
            small_fix_verified = Some(check);
        } else {
            // A commit without ACCEPT-FIXED is unusable: save it and drop it.
            drop_commits(&wt, &head_after, &run_dir)?;
        }
    } else if verdict_reported == Some(Verdict::AcceptFixed) {
        small_fix_verified = Some(Err("no fix commit on the branch".to_string()));
    }
    let head_now = run::head(&wt)?;

    ledger::finish(
        &*store,
        lid,
        Some(minutes),
        false,
        json!({
            "outcome": state,
            "verdict": verdict_reported.map(|v| v.as_str()),
            "moved_head": moved_head,
            "dirty": dirty,
        }),
    )?;

    // 8. Decide, then apply.
    let evidence = Regex::new(&cfg.policy.review.evidence_regex).context("review evidence_regex")?;
    let max_rounds = if prev.kind == UnitKind::Feature {
        cfg.policy.global.feature_max_rounds
    } else {
        cfg.policy.global.max_rounds_bug
    };
    let (decision, record) = decide(&ReviewInput {
        kind,
        answer: answer.as_ref(),
        rc: rc.unwrap_or(-1),
        limited: false,
        moved_head,
        dirty,
        attempts,
        // Per rung (D-106): an escalation or promotion starts the count again at 0.
        round: prev.rung_round(),
        max_rounds,
        accept_fixed_enabled: cfg.policy.review.small_fix.enabled,
        two_stage_features: cfg.policy.review.two_stage_features,
        small_fix_verified,
        evidence: &evidence,
    });
    let facts = Facts {
        kind,
        answer: answer.as_ref(),
        session: sid,
        text: &result.text,
    };
    let outcome = apply(store, ctx, prev, &facts, decision, record.as_ref(), &head_now)?;
    if let Some(rec) = &record {
        append_rejection(ctx, prev, kind, rec)?;
    }
    Ok(outcome)
}

/// Writes the decision: unit rows, status, verdict event and (for an accept) the accepted row.
fn apply(
    store: &mut Store,
    ctx: &Ctx,
    prev: &Unit,
    facts: &Facts,
    decision: ReviewDecision,
    record: Option<&RejectionRecord>,
    head_now: &str,
) -> Result<ReviewOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit_id.as_str();
    let summary_of_answer = facts.answer.map(|a| a.summary.clone()).unwrap_or_default();

    match decision {
        ReviewDecision::Cancelled => {
            run::restore(cfg, store, prev, "review cancelled", now)?;
            Ok(ReviewOutcome::Cancelled)
        }
        ReviewDecision::Retry { attempts, reason, reask_with_own_answer } => {
            ctx.tracker.set_outcome("unclear");
            let mut unit = run::reload(store, unit_id)?;
            run::set_data(&mut unit, "review_attempts", serde_json::to_value(&attempts)?);
            run::set_data(&mut unit, "last_review_text", json!(facts.text));
            // D-182: the unfounded rejection the retry is told about. An unusable retry after it
            // leaves the note in place: the attempt is still the same one.
            if reask_with_own_answer {
                if let Some(a) = facts.answer {
                    run::set_data(&mut unit, QA_UNFOUNDED, json!({"verdict": a.verdict.as_str(), "summary": a.summary}));
                }
            }
            store.upsert_unit(&unit)?;
            store.append_event(&verdict_event(ctx, prev, facts, "retry", &format!("review retry: {reason}"), record)?)?;
            status::set(store, cfg, unit_id, prev.status, &reason, "review", now)?;
            Ok(ReviewOutcome::Retry { reason })
        }
        ReviewDecision::AdvanceToFeatureStage { verdict } => {
            ctx.tracker.set_outcome("accept");
            let mut unit = run::reload(store, unit_id)?;
            run::set_data(&mut unit, "qa_stage", json!("feature"));
            run::set_data(&mut unit, "review_attempts", json!(ReviewAttempts::default()));
            clear_unfounded(&mut unit);
            push_review(&mut unit, review_entry(ctx, prev.round, facts.kind, verdict.as_str(), &summary_of_answer));
            let spot_json = pending_spot(prev).map(|s| close_spot(&mut unit, &s, ctx, verdict.as_str(), false));
            store.upsert_unit(&unit)?;
            record_review(store, ctx, prev, facts, verdict.as_str(), "advance-feature-stage", &summary_of_answer, &[], spot_json)?;
            store.append_event(&verdict_event(
                ctx,
                prev,
                facts,
                "advance-feature-stage",
                &format!("code review {verdict}: feature verification next"),
                record,
            )?)?;
            status::set(
                store,
                cfg,
                unit_id,
                UnitStatus::FeatureVerify,
                "code review accepted; feature verification next",
                "review",
                now,
            )?;
            Ok(ReviewOutcome::FeatureStage)
        }
        ReviewDecision::Accept {
            verdict,
            mut notes,
            small_fix,
            unfounded_rejection,
        } => {
            ctx.tracker.set_outcome("accept");
            // D-182: an ACCEPT-NOTE after two unfounded rejections says so first in its notes.
            if unfounded_rejection {
                if let Some(first) = prev.data.get(QA_UNFOUNDED).and_then(|q| q.get("verdict")).and_then(Value::as_str) {
                    let second = facts.answer.map_or_else(String::new, |a| a.verdict.as_str().to_string());
                    notes.insert(
                        0,
                        format!("(a {first} and then a {second} named no evidenced failure; accepted under the owner's rule)"),
                    );
                }
            }
            let spot = pending_spot(prev);
            if spot.is_none() {
                if let Some(by) = spot_check_due(cfg, &ctx.lane, prev) {
                    return hold_for_spot_check(store, ctx, prev, facts, verdict, &by, &summary_of_answer, &notes, head_now, record);
                }
            }
            let mut unit = run::reload(store, unit_id)?;
            let stage = if spot.is_some() { SPOT_STAGE } else { stage_name(facts.kind) };
            run::set_data(&mut unit, "head_after", json!(head_now));
            run::set_data(&mut unit, "review_attempts", json!(ReviewAttempts::default()));
            clear_unfounded(&mut unit);
            push_review(&mut unit, review_entry(ctx, prev.round, facts.kind, verdict.as_str(), &summary_of_answer));
            let spot_json = spot.as_ref().map(|s| close_spot(&mut unit, s, ctx, verdict.as_str(), false));
            unit.status = UnitStatus::Accepted;
            unit.status_reason = verdict.as_str().to_string();
            unit.status_since = now;
            unit.updated_at = now;
            unit.lane = None;
            status::sync_unit(cfg, &mut unit);

            let branch = unit
                .branch
                .clone()
                .unwrap_or_else(|| run::branch_for(cfg, &unit));
            let row = AcceptedRow {
                unit: unit_id.to_string(),
                branch,
                head: head_now.to_string(),
                verdict,
                title: unit.title.clone(),
                reviewer: ctx.model.clone(),
                kind: unit.kind,
                ci: unit.ci,
                at: now,
                batch_of: None,
            };
            let mut review_json = json!({
                "stage": stage,
                "verdict": verdict.as_str(),
                "summary": summary_of_answer,
                "notes": notes,
                "reviewer": ctx.lane,
                "model": ctx.model,
                "small_fix": small_fix,
            });
            if let Some(sj) = spot_json {
                review_json["spot_check"] = sj;
                review_json["of_stage"] = json!(stage_name(facts.kind));
            }
            let events = [
                verdict_event(ctx, prev, facts, "accept", &format!("accepted {verdict} by {}", ctx.model), record)?,
                EventRecord::new(
                    EventKind::UnitStatus,
                    "review",
                    format!("reviewing -> accepted: {verdict}"),
                )
                .at(now)
                .unit(unit_id)
                .lane(ctx.lane.as_str())
                .data(json!({"from": "reviewing", "to": "accepted", "reason": verdict.as_str()})),
            ];
            // The commit point: the unit, the accepted row, the reviews row and the events.
            store.commit_accept(&unit, &row, &review_json, &events)?;
            // The TSV is an export of the accepted ledger; the database is the truth.
            append_line(&exports_dir(cfg).join(export_file(&unit)), &row.tsv())?;
            Ok(ReviewOutcome::Accepted { verdict })
        }
        ReviewDecision::Rework {
            verdict,
            blocking,
            notes,
            instructions,
        } => {
            ctx.tracker.set_outcome("rework");
            // The round is not counted here: the fix session that answers this rework counts it
            // when it commits. Counting it here as well spent two rounds of the cap per rework.
            let mut unit = run::reload(store, unit_id)?;
            let next_round = unit.round + 1;
            let text = rework_notes(&blocking, &notes, &instructions);
            run::set_data(&mut unit, "notes", json!(text));
            run::set_data(&mut unit, "review_attempts", json!(ReviewAttempts::default()));
            clear_unfounded(&mut unit);
            push_review(&mut unit, review_entry(ctx, prev.round, facts.kind, verdict.as_str(), &summary_of_answer));
            let spot_json = pending_spot(prev).map(|s| close_spot(&mut unit, &s, ctx, verdict.as_str(), true));
            store.upsert_unit(&unit)?;
            record_review(store, ctx, prev, facts, verdict.as_str(), "rework", &summary_of_answer, &notes, spot_json)?;
            store.append_event(&verdict_event(
                ctx,
                prev,
                facts,
                "rework",
                &format!("{verdict}: round {next_round} back to the fix lane"),
                record,
            )?)?;
            // The lane is unchanged: the fix lane resumes the same session (F-114).
            status::set(
                store,
                cfg,
                unit_id,
                UnitStatus::Rework,
                &format!("review {verdict}: {} blocking finding(s)", blocking.len()),
                "review",
                now,
            )?;
            Ok(ReviewOutcome::Rework { round: next_round })
        }
        ReviewDecision::Escalate {
            verdict,
            reason,
            blocking: _,
        } => {
            ctx.tracker.set_outcome(if verdict == Verdict::QaError { "unclear" } else { "reject" });
            let mut unit = run::reload(store, unit_id)?;
            clear_unfounded(&mut unit);
            push_review(&mut unit, review_entry(ctx, prev.round, facts.kind, verdict.as_str(), &summary_of_answer));
            // QA-ERROR (two unusable answers) is no verdict on the work: not an overturn.
            let overturned = verdict != Verdict::QaError;
            let spot_json = pending_spot(prev).map(|s| close_spot(&mut unit, &s, ctx, verdict.as_str(), overturned));
            store.upsert_unit(&unit)?;
            record_review(
                store,
                ctx,
                prev,
                facts,
                verdict.as_str(),
                "escalate",
                &summary_of_answer,
                std::slice::from_ref(&reason),
                spot_json,
            )?;
            store.append_event(&verdict_event(
                ctx,
                prev,
                facts,
                "escalate",
                &format!("review {verdict} escalated: {reason}"),
                record,
            )?)?;
            let to = escalate::escalate(cfg, store, unit_id, &format!("review {verdict}: {reason}"), now)?;
            Ok(ReviewOutcome::Escalated { to })
        }
    }
}

/// D-182: `data.qa_unfounded` = `{verdict, summary}` of a rejection that named no founded blocking
/// entry, set when the engine asks the reviewer once more and read by the QA prompts' warning
/// ("YOUR PREVIOUS REVIEW OF THIS SAME ATTEMPT ..."). Cleared when that review attempt resolves.
pub const QA_UNFOUNDED: &str = "qa_unfounded";

fn clear_unfounded(unit: &mut Unit) {
    if let Some(map) = unit.data.as_object_mut() {
        map.remove(QA_UNFOUNDED);
    }
}

/// `reviews.stage` of a spot-check review, the second one (D-170).
pub const SPOT_STAGE: &str = "spot-check";

/// The unit's pending spot check (D-170), `data.spot_check`, when a lane is named in it.
fn pending_spot(u: &Unit) -> Option<Value> {
    kads_dispatch::strength::spot_check_by(u)?;
    u.data.get("spot_check").cloned()
}

/// The lane that gives this accept its spot check, when lane `lane` has `spot_check` and the accept
/// of this unit at this round is sampled (D-170). A `by` lane that the family rule bars from the unit
/// (D-107) could never review it, so no spot check is due then (the accept row says so).
fn spot_check_due(cfg: &ConfigSet, lane: &str, prev: &Unit) -> Option<String> {
    let spot = cfg.lane(lane)?.spot_check.as_ref()?;
    if spot.pct == 0 || !spot.samples(&prev.id, prev.round) {
        return None;
    }
    let by = cfg.lane(&spot.by)?;
    kads_dispatch::strength::reviewer_independent(cfg, by, prev).then(|| by.name.clone())
}

/// D-170: the first review accepted and was sampled. Its review is recorded (decision `spot-check`,
/// `spot_check = "sampled"` in the unit's review list), the head it accepted is kept, and the unit
/// goes back to QA with `data.spot_check` naming the lane that alone reviews it next. Nothing is
/// written to the accepted ledger.
#[allow(clippy::too_many_arguments)]
fn hold_for_spot_check(
    store: &mut Store,
    ctx: &Ctx,
    prev: &Unit,
    facts: &Facts,
    verdict: Verdict,
    by: &str,
    summary: &str,
    notes: &[String],
    head_now: &str,
    record: Option<&RejectionRecord>,
) -> Result<ReviewOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit_id.as_str();
    let pct = cfg.lane(&ctx.lane).and_then(|l| l.spot_check.as_ref()).map_or(0, |s| s.pct);
    let mut unit = run::reload(store, unit_id)?;
    run::set_data(&mut unit, "head_after", json!(head_now));
    run::set_data(&mut unit, "review_attempts", json!(ReviewAttempts::default()));
    clear_unfounded(&mut unit);
    let mut entry = review_entry(ctx, prev.round, facts.kind, verdict.as_str(), summary);
    entry["spot_check"] = json!("sampled");
    push_review(&mut unit, entry);
    run::set_data(
        &mut unit,
        "spot_check",
        json!({
            "by": by,
            "pct": pct,
            "round": prev.round,
            "first_lane": ctx.lane,
            "first_model": ctx.model,
            "first_verdict": verdict.as_str(),
            "first_at": now.to_rfc3339(),
            "head": head_now,
        }),
    );
    store.upsert_unit(&unit)?;
    record_review(
        store,
        ctx,
        prev,
        facts,
        verdict.as_str(),
        "spot-check",
        summary,
        notes,
        Some(json!({ "sampled_for": by, "pct": pct })),
    )?;
    store.append_event(&verdict_event(
        ctx,
        prev,
        facts,
        "spot-check",
        &format!("{verdict} by {} sampled for a spot check by {by} (D-170)", ctx.model),
        record,
    )?)?;
    status::set(store, cfg, unit_id, prev.status, &format!("awaiting spot check by {by}"), "review", now)?;
    Ok(ReviewOutcome::SpotCheck { by: by.to_string() })
}

/// D-170: the second review of a sampled accept has decided. `data.spot_check` moves to
/// `data.spot_check_done` with the second verdict, and the returned value goes into the second
/// review's `reviews` row (stage `spot-check`): the first lane, model and verdict, and whether this
/// review overturned it.
fn close_spot(unit: &mut Unit, spot: &Value, ctx: &Ctx, verdict: &str, overturned: bool) -> Value {
    let mut done = spot.clone();
    done["second_lane"] = json!(ctx.lane);
    done["second_model"] = json!(ctx.model);
    done["second_verdict"] = json!(verdict);
    done["overturned"] = json!(overturned);
    done["second_at"] = json!(ctx.now.to_rfc3339());
    if let Some(map) = unit.data.as_object_mut() {
        map.remove("spot_check");
    }
    run::set_data(unit, "spot_check_done", done.clone());
    done
}

/// A `reviews` row for a verdict that did not accept the unit (an accept is written by
/// `commit_accept`). `decision` says what the pipeline did with it: rework, escalate or
/// advance-feature-stage.
#[allow(clippy::too_many_arguments)]
fn record_review(
    store: &Store,
    ctx: &Ctx,
    prev: &Unit,
    facts: &Facts,
    verdict: &str,
    decision: &str,
    summary: &str,
    notes: &[String],
    spot: Option<Value>,
) -> Result<()> {
    let mut review_json = json!({
        "stage": stage_name(facts.kind),
        "verdict": verdict,
        "decision": decision,
        "summary": summary,
        "notes": notes,
        "reviewer": ctx.lane,
        "model": ctx.model,
        "session": facts.session,
    });
    // D-170: a spot-check review (the second one) is stage `spot-check`; a sampled first review
    // keeps its stage and carries `spot_check.sampled_for`.
    if let Some(sj) = spot {
        if sj.get("first_lane").is_some() {
            review_json["of_stage"] = review_json["stage"].clone();
            review_json["stage"] = json!(SPOT_STAGE);
        }
        review_json["spot_check"] = sj;
    }
    store.record_review(&ctx.unit_id, prev.round, &ctx.model, &ctx.model, verdict, ctx.now, &review_json)?;
    Ok(())
}

/// The verdict event for one review. Every decision writes exactly one of these.
fn verdict_event(
    ctx: &Ctx,
    prev: &Unit,
    facts: &Facts,
    decision: &str,
    summary: &str,
    record: Option<&RejectionRecord>,
) -> Result<EventRecord> {
    Ok(EventRecord::new(EventKind::Verdict, "review", summary)
        .at(ctx.now)
        .unit(ctx.unit_id.as_str())
        .lane(ctx.lane.as_str())
        .data(json!({
            "decision": decision,
            "stage": stage_name(facts.kind),
            "kind": kind_name(facts.kind),
            "reported": facts.answer.map(|a| a.verdict.as_str()),
            "reviewer": ctx.lane,
            "model": ctx.model,
            "session": facts.session,
            "round": prev.round,
            "rejection": record.map(serde_json::to_value).transpose()?,
            "unfounded": record.is_some_and(|r| r.unfounded),
        })))
}

/// One line per evidenced rejection, with the `unfounded` flag (F-160).
fn append_rejection(ctx: &Ctx, prev: &Unit, kind: ReviewKind, record: &RejectionRecord) -> Result<()> {
    let line = json!({
        "at": ctx.now.to_rfc3339(),
        "unit": ctx.unit_id,
        "kind": kind_name(kind),
        "reviewer": ctx.lane,
        "model": ctx.model,
        "round": prev.round,
        "unfounded": record.unfounded,
        "rejection": record,
    });
    append_line(&exports_dir(ctx.cfg).join("REJECTIONS.jsonl"), &line.to_string())
}

/// The review was not possible after the claim: put the unit back and report the error.
fn driver_gone(cfg: &ConfigSet, store: &mut Store, prev: &Unit, reason: String, now: DateTime<Utc>) -> Result<ReviewOutcome> {
    run::restore(cfg, store, prev, &reason, now)?;
    Ok(ReviewOutcome::DriverError { reason })
}

/// The session failed to run: its ledger row is cancelled (nothing was spent) and the unit goes
/// back to its previous status.
fn driver_failure(store: &mut Store, ctx: &Ctx, prev: &Unit, lid: i64, reason: &str) -> Result<ReviewOutcome> {
    ledger::finish(&*store, lid, None, true, json!({"outcome": "driver-error"}))?;
    run::rest_lane(&*store, ctx.cfg, &ctx.lane, &format!("review driver error: {reason}"), ctx.now)?;
    run::restore(ctx.cfg, store, prev, &format!("review driver error: {reason}"), ctx.now)?;
    Ok(ReviewOutcome::DriverError {
        reason: reason.to_string(),
    })
}

/// Checks the reviewer's commits against the small-fix limits. The outer error is an
/// infrastructure failure; the inner one is the reason the fix does not count.
fn verify_fix(cfg: &ConfigSet, wt: &Path, head_after: &str) -> Result<Result<(), String>> {
    let range = format!("{head_after}..HEAD");
    let numstat = git(wt, &["diff", "--numstat", "--no-renames", range.as_str()])?;
    let mut changes = Vec::new();
    for line in numstat.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.splitn(3, '\t');
        let added = parts.next().unwrap_or("");
        let removed = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("").to_string();
        // Binary files report "-" for both counts; they count as zero lines.
        changes.push(FileChange {
            added: added.parse().unwrap_or(0),
            removed: removed.parse().unwrap_or(0),
            is_test: any_match(&cfg.repo.negctl.test_globs, &path),
            protected: is_protected(cfg, &path),
            path,
        });
    }
    let commits = git(wt, &["rev-list", "--count", range.as_str()])?
        .trim()
        .parse::<u32>()
        .unwrap_or(u32::MAX);
    let diff = git(wt, &["diff", range.as_str()])?;
    let found = weakening(&diff, &cfg.repo.negctl.test_globs);
    Ok(verify_small_fix(&changes, commits, &found, &cfg.policy.review.small_fix))
}

/// The train baseline, the gate command files and lock files may not be touched by a small fix.
fn is_protected(cfg: &ConfigSet, path: &str) -> bool {
    let baseline = cfg.repo.train.baseline_file.trim();
    if !baseline.is_empty() && path == baseline {
        return true;
    }
    if any_match(&["**/*.lock".to_string()], path) {
        return true;
    }
    cfg.repo.gate.iter().any(|g| {
        g.command.split_whitespace().any(|token| {
            let token = token.trim_matches(|c| c == '"' || c == '\'');
            token.strip_prefix("./").unwrap_or(token) == path
        })
    })
}

/// Saves the commits above `head_after` as `dropped-fix.patch` and resets the branch to
/// `head_after`.
fn drop_commits(wt: &Path, head_after: &str, run_dir: &Path) -> Result<()> {
    let patch = git(wt, &["diff", head_after, "HEAD"])?;
    fs::write(run_dir.join("dropped-fix.patch"), patch)?;
    git(wt, &["reset", "-q", "--hard", head_after])?;
    Ok(())
}

/// Saves uncommitted edits of the reviewer and cleans the worktree.
fn save_leftover(wt: &Path, run_dir: &Path) -> Result<()> {
    let dir = run_dir.join("leftover");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("diff.patch"), git(wt, &["diff", "HEAD"])?)?;
    fs::write(dir.join("status.txt"), run::porcelain(wt)?)?;
    git(wt, &["reset", "-q", "--hard", "HEAD"])?;
    git(wt, &["clean", "-fd"])?;
    Ok(())
}

pub(crate) fn review_kind(unit: &Unit) -> ReviewKind {
    match unit.kind {
        UnitKind::Feature => {
            if unit.data.get("qa_stage").and_then(Value::as_str) == Some("feature") {
                ReviewKind::FeatureVerify
            } else {
                ReviewKind::FeatureCode
            }
        }
        UnitKind::Claim => ReviewKind::Claim,
        _ => ReviewKind::Fix,
    }
}

fn kind_name(kind: ReviewKind) -> &'static str {
    match kind {
        ReviewKind::Fix => "fix",
        ReviewKind::Claim => "claim",
        ReviewKind::FeatureCode => "feature-code",
        ReviewKind::FeatureVerify => "feature-verify",
    }
}

/// `code` for everything except the feature verification stage.
fn stage_name(kind: ReviewKind) -> &'static str {
    if kind == ReviewKind::FeatureVerify {
        "feature"
    } else {
        "code"
    }
}

/// The export file an accepted unit goes to. Features and CI units have their own files.
fn export_file(unit: &Unit) -> &'static str {
    if unit.kind == UnitKind::Feature {
        "FEATURES-ACCEPTED.tsv"
    } else if unit.ci {
        "CI-ACCEPTED.tsv"
    } else {
        "ACCEPTED.tsv"
    }
}

fn exports_dir(cfg: &ConfigSet) -> PathBuf {
    cfg.dir.join(&cfg.repo.paths.state_dir).join("exports")
}

pub(crate) fn worktree_of(cfg: &ConfigSet, repo: &Path, unit: &Unit) -> PathBuf {
    unit.data
        .get("worktree")
        .and_then(Value::as_str)
        .map_or_else(|| run::worktree_path(cfg, repo, &unit.id), PathBuf::from)
}

/// The notes the fix lane reads on its next session: the findings, the notes, the instructions.
fn rework_notes(blocking: &[(BlockCategory, BlockingEntry)], notes: &[String], instructions: &str) -> String {
    let mut parts: Vec<String> = blocking
        .iter()
        .map(|(cat, e)| format!("[{}] {} — {}", cat.as_str(), e.what.trim(), e.evidence.trim()))
        .collect();
    parts.extend(notes.iter().cloned());
    if !instructions.trim().is_empty() {
        parts.push(instructions.trim().to_string());
    }
    parts.join("\n")
}

fn review_entry(ctx: &Ctx, round: u32, kind: ReviewKind, verdict: &str, summary: &str) -> Value {
    json!({
        "round": round,
        "stage": stage_name(kind),
        "verdict": verdict,
        "summary": summary,
        "reviewer": ctx.lane,
        "model": ctx.model,
        "at": ctx.now.to_rfc3339(),
    })
}

fn push_review(unit: &mut Unit, entry: Value) {
    let mut list = unit
        .data
        .get("reviews")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    list.push(entry);
    run::set_data(unit, "reviews", Value::Array(list));
}

/// A directory under `root` named `name`, or `name.2`, `name.3`, ... when that one exists.
pub(crate) fn unique_dir(root: &Path, name: &str) -> Result<PathBuf> {
    let mut candidate = root.join(name);
    let mut n = 1;
    while candidate.exists() {
        n += 1;
        candidate = root.join(format!("{name}.{n}"));
    }
    fs::create_dir_all(&candidate)?;
    Ok(candidate)
}

fn append_line(path: &Path, line: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    writeln!(file, "{line}").with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}
