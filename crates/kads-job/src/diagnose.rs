//! Diagnostic checkpoint (F-126). A unit whose implementation sessions keep ending without a
//! fix gets one read-only session. It must name a changed cause and concrete tests. A new plan
//! is recorded as a checkpoint, which resets the implementation counter and lets the fix lane
//! resume. A repeated plan, a blocked or split decision, or an unusable answer holds the unit.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_adapters::{AccountSpec, AdapterError, Caps, CancelToken, Outcome, SessionRequest};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, LaneRole, UnitStatus};
use kads_core::records::{issue_id, AccountBlock, EventRecord, SessionRecord, Unit};
use kads_store::Store;
use regex::Regex;
use rusqlite::params;
use serde::Serialize;
use serde_json::{json, Value};

use crate::brief;
use crate::ledger::{self, DiagnosticPlan, LedgerKind};
use crate::review_job::{unique_dir, worktree_of};
use crate::checks::git;
use crate::run::{self, SessionRunner, Uncounted};
use crate::status;

/// Statuses a diagnostic may claim a unit from (the same as a fix session).
const CLAIMABLE: [UnitStatus; 4] = [
    UnitStatus::Queued,
    UnitStatus::Rework,
    UnitStatus::Retry,
    UnitStatus::Precheck,
];

/// How many recent ledger rows of the unit's issue the diagnostic sees.
const RECENT_EVENTS: i64 = 8;

/// Everything one diagnostic needs. Mirrors `FixJob`.
pub struct DiagnoseJob<'a> {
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

/// What happened to the unit.
#[derive(Debug, Serialize, PartialEq)]
pub enum DiagnoseOutcome {
    /// The unit is not waiting for a diagnostic.
    NotNeeded,
    /// The unit could not be claimed (someone else has it, or its status moved on).
    NotAvailable,
    /// A new plan became a checkpoint. The unit is `queued` and the fix lane resumes.
    Approved { checkpoint: i64 },
    /// The unit is held: `blocked-diagnostic`, or `budget-exhausted` when the diagnostic budget
    /// is spent.
    Held { reason: String },
    /// The session did not count (limit, refusal, transient, stall, cancel). The unit is unchanged.
    NotAnAttempt { outcome: String },
    /// The session could not run. The unit is back in its previous status.
    DriverError { reason: String },
}

/// Run one diagnostic on `job.unit`.
pub fn run_diagnostic(job: DiagnoseJob) -> Result<DiagnoseOutcome> {
    let DiagnoseJob {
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
    if !run::flag(&prev, "needs_diagnostic") {
        return Ok(DiagnoseOutcome::NotNeeded);
    }
    if !store.claim_unit(&unit, &lane, &CLAIMABLE, UnitStatus::Fixing, now)? {
        return Ok(DiagnoseOutcome::NotAvailable);
    }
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
    };
    match diagnose(store, &ctx, &prev) {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            let still_fixing = run::reload(store, &ctx.unit_id)
                .map(|u| u.status == UnitStatus::Fixing)
                .unwrap_or(false);
            if still_fixing {
                let _ = run::restore(ctx.cfg, store, &prev, &format!("diagnostic step failed: {e:#}"), now);
            }
            Err(e)
        }
    }
}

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
}

fn diagnose(store: &mut Store, ctx: &Ctx, prev: &Unit) -> Result<DiagnoseOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit_id.as_str();

    // 1. The diagnostic budget (F-126: at most `max_diagnostics` per issue).
    let counts = ledger::counts(&*store, &issue_id(unit_id))?;
    if cfg.policy.budgets.enabled && counts.diagnostics >= cfg.policy.budgets.max_diagnostics {
        let reason = "diagnostic budget spent".to_string();
        ledger::hold_synced(store, cfg, unit_id, UnitStatus::Exhausted, &reason, None, now)?;
        return Ok(DiagnoseOutcome::Held { reason });
    }

    // 2. The worktree the implementation sessions left behind.
    let repo = brief::repo_path(cfg);
    // A removed worktree (worktree gc, a train's cleanup, an old pipeline's tree) is checked out again
    // from the unit's branch. Without a branch there is no earlier attempt to read, so the unit is
    // held for a person: putting it back in the queue re-picked it every tick, forever (D-143: 3,047
    // starts in 24 h on three units, two lanes doing nothing).
    let mut wt = worktree_of(cfg, &repo, prev);
    if !wt.exists() {
        let missing = wt.display().to_string();
        let branch = prev.branch.clone().unwrap_or_else(|| run::branch_for(cfg, prev));
        let ref_name = format!("refs/heads/{branch}");
        let has_branch = git(&repo, &["rev-parse", "--verify", "--quiet", ref_name.as_str()]).is_ok();
        let fresh = run::checked_out_at(&repo, &branch).unwrap_or_else(|| run::worktree_path(cfg, &repo, unit_id));
        if has_branch && run::ensure_worktree(&repo, &fresh, &branch, &run::fix_base(cfg, &*store)).is_ok() {
            let mut unit = run::reload(store, unit_id)?;
            run::set_data(&mut unit, "worktree", json!(fresh.display().to_string()));
            store.upsert_unit(&unit)?;
            wt = fresh;
        } else {
            let reason = format!(
                "diagnostic needs the earlier attempt, but worktree {missing} is gone and branch {branch} {}",
                if has_branch { "could not be checked out" } else { "does not exist" }
            );
            ledger::hold_synced(store, cfg, unit_id, UnitStatus::BlockedDiagnostic, &reason, None, now)?;
            return Ok(DiagnoseOutcome::Held { reason });
        }
    }

    // 3. The brief: recent history, earlier reviews, earlier checkpoints.
    let history = recent_ledger(store, unit_id)?;
    let checkpoints = checkpoint_plans(store, unit_id)?;
    let brief_text = diagnostic_brief(prev, &history, &checkpoints);
    let run_dir = unique_dir(&ctx.runs_root, &format!("{}.diag.r{}", run::slug(unit_id), prev.round))?;
    fs::write(run_dir.join("brief.md"), &brief_text)?;
    let run_name = run_dir
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let run_dir_text = run_dir.display().to_string();

    // 4. Ledger row (counted) and session record.
    let account_name = ctx.account.as_ref().map(|a| a.name.clone());
    let lid = ledger::start(
        &*store,
        unit_id,
        LedgerKind::Diagnostic,
        &ctx.model,
        &run_dir_text,
        &format!("diagnostic:{run_name}"),
        now,
    )?;
    let sid = store.start_session(&SessionRecord {
        id: 0,
        unit: unit_id.to_string(),
        lane: ctx.lane.clone(),
        role: LaneRole::Fix,
        purpose: "diagnostic".to_string(),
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
    let mut start_event = EventRecord::new(
        EventKind::SessionStart,
        "diagnose",
        format!("{} started diagnostic {} on {unit_id}", ctx.lane, ctx.model),
    )
    .at(now)
    .lane(ctx.lane.as_str())
    .unit(unit_id)
    .data(json!({"session": sid, "model": ctx.model, "round": prev.round}));
    if let Some(name) = &account_name {
        start_event = start_event.account(name.as_str());
    }
    store.append_event(&start_event)?;

    // 5. Run the read-only session.
    let req = SessionRequest {
        unit: unit_id.to_string(),
        lane: ctx.lane.clone(),
        role: LaneRole::Fix,
        purpose: "diagnostic".to_string(),
        model: ctx.model.clone(),
        effort: None,
        prompt: brief_text,
        cwd: wt,
        run_dir: run_dir.clone(),
        write: false,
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
                    source: "diagnose".to_string(),
                    set_at: now,
                })?;
            }
            ledger::finish(&*store, lid, None, true, json!({"outcome": "identity"}))?;
            store.finish_session(sid, "driver-error", None, now, None, None, None, &msg)?;
            run::restore(cfg, store, prev, "account identity mismatch; nothing was spent", now)?;
            return Ok(DiagnoseOutcome::NotAnAttempt {
                outcome: "identity".to_string(),
            });
        }
        Err(e) => {
            let reason = e.to_string();
            store.finish_session(sid, "driver-error", None, now, None, None, None, &reason)?;
            ledger::finish(&*store, lid, None, true, json!({"outcome": "driver-error"}))?;
            run::restore(cfg, store, prev, &format!("diagnostic driver error: {reason}"), now)?;
            return Ok(DiagnoseOutcome::DriverError { reason });
        }
    };

    // 6. How the session ended.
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
            "diagnose",
            format!("{} diagnostic session {sid} ended: {state}", ctx.lane),
        )
        .at(result.finished)
        .lane(ctx.lane.as_str())
        .unit(unit_id)
        .data(json!({"session": sid, "outcome": state, "rc": rc})),
    )?;
    if let Outcome::DriverError { reason } = &result.outcome {
        ledger::finish(&*store, lid, None, true, json!({"outcome": "driver-error"}))?;
        run::restore(cfg, store, prev, &format!("diagnostic driver error: {reason}"), now)?;
        return Ok(DiagnoseOutcome::DriverError {
            reason: reason.clone(),
        });
    }

    // 7. A session that does not count leaves the unit as it was.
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
                source: "diagnose",
            },
            now,
        )?;
        run::restore(cfg, store, prev, &format!("{state}: diagnostic did not count"), now)?;
        return Ok(DiagnoseOutcome::NotAnAttempt {
            outcome: state.to_string(),
        });
    }

    // 8. Counted: the answer decides. A retry plan is approved; anything else holds the unit.
    ledger::finish(&*store, lid, Some(minutes), false, json!({"outcome": state}))?;
    match read_decision(&result.text) {
        Decision::Retry(plan) => match ledger::approve(&*store, unit_id, &plan, now)? {
            Ok(checkpoint) => {
                let mut unit = run::reload(store, unit_id)?;
                run::set_data(&mut unit, "needs_diagnostic", json!(false));
                let notes = with_note(
                    unit.data.get("notes").and_then(Value::as_str).unwrap_or("").to_string(),
                    &format!("DIAGNOSTIC CHECKPOINT: {}", plan.changed_plan.trim()),
                );
                run::set_data(&mut unit, "notes", json!(notes));
                store.upsert_unit(&unit)?;
                status::set(
                    store,
                    cfg,
                    unit_id,
                    UnitStatus::Queued,
                    "diagnostic checkpoint approved; implementation resumes",
                    "diagnose",
                    now,
                )?;
                Ok(DiagnoseOutcome::Approved { checkpoint })
            }
            Err(reason) => hold(store, cfg, unit_id, &reason, now),
        },
        Decision::Stop(reason) => hold(store, cfg, unit_id, &reason, now),
    }
}

/// The diagnostic's answer, read from the last fenced JSON block.
enum Decision {
    Retry(DiagnosticPlan),
    /// Blocked, split, or an answer that cannot be used. The reason is the hold reason.
    Stop(String),
}

fn read_decision(text: &str) -> Decision {
    let Some(block) = last_fenced_json(text) else {
        return Decision::Stop("diagnostic answer has no fenced JSON block".to_string());
    };
    let value: Value = match serde_json::from_str(&block) {
        Ok(v) => v,
        Err(e) => return Decision::Stop(format!("diagnostic JSON does not parse: {e}")),
    };
    let text_of = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    match value.get("decision").and_then(Value::as_str) {
        Some("retry") => match serde_json::from_value::<DiagnosticPlan>(value.clone()) {
            Ok(plan) => Decision::Retry(plan),
            Err(e) => Decision::Stop(format!("diagnostic plan is incomplete: {e}")),
        },
        Some(decision @ ("blocked" | "split")) => {
            let blockers = value
                .get("blockers")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            let mut reason = format!("diagnostic {decision}: {}", text_of("root_cause"));
            if !blockers.is_empty() {
                reason.push_str(&format!(" (blockers: {blockers})"));
            }
            Decision::Stop(reason)
        }
        other => Decision::Stop(format!("diagnostic decision {other:?} is not retry, blocked or split")),
    }
}

fn hold(store: &mut Store, cfg: &ConfigSet, unit_id: &str, reason: &str, now: DateTime<Utc>) -> Result<DiagnoseOutcome> {
    ledger::hold_synced(store, cfg, unit_id, UnitStatus::BlockedDiagnostic, reason, None, now)?;
    Ok(DiagnoseOutcome::Held {
        reason: reason.to_string(),
    })
}

/// The body of the last ```json fenced block in `text`.
fn last_fenced_json(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?s)```json\s*(\{.*?\})\s*```").expect("static regex is valid"));
    re.captures_iter(text).map(|c| c[1].to_string()).last()
}

/// The last few ledger rows of this unit's issue, oldest first, as brief lines.
fn recent_ledger(store: &Store, unit_id: &str) -> Result<Vec<String>> {
    let mut stmt = store.conn().prepare(
        "SELECT at, kind, model, state, cancelled, data FROM ledger_events \
         WHERE issue=?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![issue_id(unit_id), RECENT_EVENTS], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut lines = Vec::new();
    for row in rows {
        let (at, kind, model, state, cancelled, data) = row?;
        lines.push(format!(
            "- {} [{kind}] {state} model={} cancelled={} {}",
            at.unwrap_or_else(|| "?".to_string()),
            model.unwrap_or_default(),
            cancelled != 0,
            data.unwrap_or_default(),
        ));
    }
    lines.reverse();
    Ok(lines)
}

/// The `changed_plan` of every earlier checkpoint on this unit's issue, oldest first.
fn checkpoint_plans(store: &Store, unit_id: &str) -> Result<Vec<String>> {
    let mut stmt = store
        .conn()
        .prepare("SELECT json FROM checkpoints WHERE issue=?1 ORDER BY id")?;
    let rows = stmt.query_map(params![issue_id(unit_id)], |r| r.get::<_, String>(0))?;
    let mut plans = Vec::new();
    for row in rows {
        let v: Value = serde_json::from_str(&row?)?;
        if let Some(plan) = v["plan"]["changed_plan"].as_str() {
            plans.push(plan.to_string());
        }
    }
    Ok(plans)
}

fn diagnostic_brief(unit: &Unit, history: &[String], checkpoints: &[String]) -> String {
    let text = unit
        .data
        .get("text")
        .or_else(|| unit.data.get("goal"))
        .and_then(Value::as_str)
        .unwrap_or("(none)");
    let history = if history.is_empty() {
        "(none)".to_string()
    } else {
        history.join("\n")
    };
    let reviews = unit
        .data
        .get("reviews")
        .and_then(Value::as_array)
        .map(|list| {
            let start = list.len().saturating_sub(3);
            list[start..]
                .iter()
                .map(|r| {
                    let field = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    format!("- {}: {}", field("verdict"), field("summary"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(none)".to_string());
    let earlier = if checkpoints.is_empty() {
        "(none)".to_string()
    } else {
        checkpoints.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n")
    };
    let notes = unit.data.get("notes").and_then(Value::as_str).unwrap_or("(none)");
    format!(
        r#"# Diagnostic: {id}

This is a read-only diagnostic. The implementation sessions on this unit have not produced a fix. Do not edit files and do not commit. Find out why they failed and say what must change.

Unit {id} ({kind}): {title}

## The problem

{text}

## Recent ledger history (last {RECENT_EVENTS} sessions on this issue)

{history}

## Earlier review summaries

{reviews}

## Earlier diagnostic checkpoints (a plan repeated from here is refused)

{earlier}

## Notes from the pipeline

{notes}

## Answer

Finish with one fenced JSON block. It is the last JSON block in your answer, and it is the only one read:

```json
{{"decision": "retry", "root_cause": "<the cause, in your words>", "changed_plan": "<the new approach, which must differ from the checkpoints above>", "why_different": "<why this plan is not the one that failed>", "tests": ["<a concrete test command or scenario>"], "blockers": []}}
```

Use "retry" only with a changed cause or approach and at least one concrete test. Use "blocked" when a human must decide something first, and "split" when the unit is too large for one session. List what blocks you in "blockers".
"#,
        id = unit.id,
        kind = unit.kind.as_str(),
        title = unit.title,
    )
}

fn with_note(existing: String, note: &str) -> String {
    if existing.trim().is_empty() {
        note.to_string()
    } else {
        format!("{existing}\n{note}")
    }
}
