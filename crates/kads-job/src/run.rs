//! One fix session on one unit: claim it, gate it, prepare its worktree, run the session and
//! route the result (retry, bounce, escalate, or on to QA).
//!
//! The caller chooses the model, the account and the runner. `run_fix` only uses what it is
//! given. A failure after the claim puts the unit back to the status it had before the claim,
//! unless the unit has already moved on.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use kads_adapters::{
    Adapter, AccountSpec, AdapterError, Caps, CancelToken, FakeAdapter, Outcome, SessionRequest,
    SessionResult, StopReason,
};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, LaneRole, UnitKind, UnitStatus};
use kads_core::records::{AccountBlock, EventRecord, ResumeRef, Rest, SessionRecord, Unit};
use kads_store::Store;
use serde::Serialize;
use serde_json::{json, Value};

use crate::brief;
use crate::checks::{self, failures, git, Negctl, SubmitInput};
use crate::escalate;
use crate::proof;
use crate::rest_scope::{self, LaneRest, Scope};
use crate::scope_guard;
use crate::session_run;
use crate::ledger::{self, Gate, LedgerKind};
use crate::status;

/// Rest after a transient failure, when the provider is not in the config (its default).
const DEFAULT_REST_S: u64 = 900;
/// Rest after a usage limit with no reset time, when the provider is not in the config (its default).
const DEFAULT_LIMITED_REST_S: u64 = 1800;

/// Statuses a fix session may claim a unit from.
const CLAIMABLE: [UnitStatus; 4] = [
    UnitStatus::Queued,
    UnitStatus::Rework,
    UnitStatus::Retry,
    UnitStatus::Precheck,
];

/// Anything that can run one session. The supervisor picks the implementation.
pub trait SessionRunner: Send + Sync {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError>;
    fn name(&self) -> String;
}

impl SessionRunner for FakeAdapter {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        self.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        "fake".to_string()
    }
}

/// A resume that found no session to resume (D-100).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostResume {
    /// The session id the request asked to resume.
    pub session: String,
    /// The refusal the CLI gave for it.
    pub reason: String,
}

/// True when a refusal says the session to resume does not exist: the Claude CLI's "No
/// conversation found with session ID: <id>" (live 2026-11-19, port-deepseek), or a plain
/// "session not found".
pub fn resume_target_missing(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Refused { reason, .. } if names_missing_session(reason))
}

fn names_missing_session(reason: &str) -> bool {
    let r = reason.to_lowercase();
    r.contains("no conversation found") || r.contains("session not found")
}

/// Runs `req`. When it asked to resume a session that does not exist (or the runner cannot
/// resume at all) the same request runs again as a fresh session, with the same full prompt,
/// and the lost id is returned so the caller can record it (D-100). A fresh session never
/// retries.
pub fn run_resuming(
    runner: &dyn SessionRunner,
    req: &SessionRequest,
    cancel: &CancelToken,
) -> (Result<SessionResult, AdapterError>, Option<LostResume>) {
    let Some(session) = req.resume.clone() else {
        return (runner.run(req, cancel), None);
    };
    let reason = match runner.run(req, cancel) {
        Ok(SessionResult { outcome: Outcome::Refused { reason, .. }, .. }) if names_missing_session(&reason) => reason,
        Err(AdapterError::NotResumable) => "the runner cannot resume".to_string(),
        other => return (other, None),
    };
    let mut fresh = req.clone();
    fresh.resume = None;
    (runner.run(&fresh, cancel), Some(LostResume { session, reason }))
}

/// A real adapter (claude, opencode, codex, command) behind the runner trait.
pub struct AdapterRunner(pub Box<dyn Adapter>);

impl SessionRunner for AdapterRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        kads_adapters::run(self.0.as_ref(), req, cancel)
    }

    fn name(&self) -> String {
        self.0.id().to_string()
    }
}

/// Everything one fix attempt needs.
pub struct FixJob<'a> {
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

/// What happened to the unit. Every variant leaves the store in a consistent state.
#[derive(Debug, Serialize, PartialEq)]
pub enum FixOutcome {
    /// The unit was no longer in a claimable status (someone else has it).
    ClaimLost,
    /// The unit cannot be worked now; `status` is where it was put or left.
    Held { status: UnitStatus, reason: String },
    /// The ledger wants a diagnostic session first. Nothing was spent.
    DiagnosticNeeded,
    /// The session did not count (limit, transient, refusal, cancel). The unit is unchanged.
    NotAnAttempt { outcome: String },
    /// No commit and retries left: the unit goes back to the queue.
    Retry { round: u32 },
    /// No commit and no retries left: moved up the ladder. `to` is the new rung, `"human"` or
    /// `"defer"`.
    Escalated { to: String },
    /// A submit or negative-control check failed; the unit is back in `Precheck`.
    Bounced { check: String },
    /// Committed and passed the checks; waiting for review.
    InQa,
    /// The session could not run or returned a driver error. The unit is `driver-error`.
    DriverError { reason: String },
}

/// Run one fix session on `job.unit`.
pub fn run_fix(job: FixJob) -> Result<FixOutcome> {
    let FixJob {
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

    let prev = reload(store, &unit)?;
    if !status::claim(store, cfg, &unit, &lane, &CLAIMABLE, UnitStatus::Fixing, now)? {
        return Ok(FixOutcome::ClaimLost);
    }
    pin_failover_account(store, cfg, &unit, &lane, account.as_ref())?;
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
    let result = attempt(store, &ctx, &prev);
    // The session's `runs` row (kads stats). A failure to write it never changes the outcome.
    let label = match &result {
        Ok(FixOutcome::InQa) => Some("pass"),
        Ok(FixOutcome::Retry { .. } | FixOutcome::Bounced { .. }) => Some("fail"),
        Ok(FixOutcome::Escalated { .. }) => Some("escalate"),
        Ok(FixOutcome::Held { .. }) => Some("hold"),
        Ok(FixOutcome::DriverError { .. }) | Err(_) => Some("driver-error"),
        Ok(FixOutcome::NotAnAttempt { .. } | FixOutcome::ClaimLost | FixOutcome::DiagnosticNeeded) => None,
    };
    let _ = session_run::finish(store, &ctx.tracker, label, now);
    match result {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            // Infrastructure failure: put the unit back if nothing else has moved it on.
            let still_fixing = reload(store, &ctx.unit_id)
                .map(|u| u.status == UnitStatus::Fixing)
                .unwrap_or(false);
            let text = format!("{e:#}");
            let machine = crate::infra::classify(&text);
            if still_fixing {
                if machine.is_none() && text.contains(checks::LEFTOVER_STUCK) {
                    // D-185: the tree itself is stuck, not the machine. A re-queue would meet the same
                    // tree on the next start (2026-11-28: 20+ failed starts of one unit in 80 minutes,
                    // each one using the provider start gap). Hold it; the owner or the maintainer
                    // releases it once the worktree is repaired.
                    let reason = format!("fix step failed: {text}");
                    if ledger::hold_synced(store, cfg, &ctx.unit_id, UnitStatus::Held, &reason, None, now).is_err() {
                        let _ = restore(cfg, store, &prev, &reason, now);
                    }
                } else {
                    let _ = restore(cfg, store, &prev, &format!("fix step failed: {text}"), now);
                }
            }
            // D-162: a machine failure also pauses new starts for a while, with one notice.
            if let Some(cause) = machine {
                let _ = crate::infra::hold(store, cause, &ctx.unit_id, &format!("{e:#}"), now);
            }
            Err(e)
        }
    }
}

/// Everything except the claim, which `run_fix` has done.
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

fn attempt(store: &mut Store, ctx: &Ctx, prev: &Unit) -> Result<FixOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit_id.as_str();

    // 2. Gate.
    match ledger::gate(&*store, unit_id, &cfg.policy.budgets, false, false)? {
        Gate::Run => {}
        Gate::Exhausted { reason } => {
            ledger::hold_synced(store, cfg, unit_id, UnitStatus::Exhausted, &reason, None, now)?;
            return Ok(FixOutcome::Held {
                status: UnitStatus::Exhausted,
                reason,
            });
        }
        Gate::Blocked { reason } => {
            restore(cfg, store, prev, &reason, now)?;
            return Ok(FixOutcome::Held {
                status: prev.status,
                reason,
            });
        }
        Gate::Diagnostic { reason } => {
            let mut unit = reload(store, unit_id)?;
            set_data(&mut unit, "needs_diagnostic", json!(true));
            store.upsert_unit(&unit)?;
            restore(cfg, store, prev, &reason, now)?;
            return Ok(FixOutcome::DiagnosticNeeded);
        }
    }

    // 3. Worktree, then the fix base merged in.
    let repo = brief::repo_path(cfg);
    let base = fix_base(cfg, &*store);
    let branch = prev.branch.clone().unwrap_or_else(|| branch_for(cfg, prev));
    let wt = checked_out_at(&repo, &branch).unwrap_or_else(|| worktree_path(cfg, &repo, unit_id));
    let made = match ensure_worktree(&repo, &wt, &branch, &base) {
        Ok(r) => Ok(r),
        Err(_) => ensure_worktree(&repo, &wt, &branch, &base),
    };
    if let Ok(Some(r)) = &made {
        crate::infra::record_recovered(&*store, unit_id, r, now)?;
    }
    if let Err(e) = made {
        // D-162: a machine failure (full disk, a ref git could not write, ...) is not the unit's.
        if let Some(cause) = crate::infra::classify(&format!("{e:#}")) {
            return infra_requeue(store, ctx, prev, cause, &format!("worktree failed: {e:#}"));
        }
        let base_sha = git(&repo, &["rev-parse", base.as_str()])
            .ok()
            .map(|s| s.trim().to_string());
        let stamp = ledger::build_stamp(Some(wt.as_path()), base_sha.as_deref());
        let reason = format!("worktree failed: {e:#}");
        ledger::hold_synced(store, cfg, unit_id, UnitStatus::BlockedBuild, &reason, stamp.as_deref(), now)?;
        // The tree the stamp reads, so the autopilot can tell when its inputs change (D-66).
        let mut blocked = reload(store, unit_id)?;
        set_data(&mut blocked, "blocked_tree", json!(wt.display().to_string()));
        store.upsert_unit(&blocked)?;
        return Ok(FixOutcome::Held {
            status: UnitStatus::BlockedBuild,
            reason,
        });
    }
    // A stale index.lock left by a crash would fail every git command below (D-162).
    crate::infra::clear_stale_index_lock(&*store, unit_id, &wt, now)?;
    let mut notes = notes_of(prev);
    // An integration unit is built on the target it names, so the fix base is not merged into it.
    // With `[train] freshen_skip_merged` on, a branch a train already merged is not freshened again: the
    // base may hold a revert of its fix (PY freshen(), which skips always; the knob is independent of
    // `[train.freshness]`, D-70).
    let freshen = prev.kind != UnitKind::Integration
        && !(cfg.repo.train.freshen_skip_merged && merged_by_train(store, &wt, &branch, &base)?);
    if freshen && git_as(&wt, &["merge", "--no-edit", base.as_str()]).is_err() {
        let _ = git(&wt, &["merge", "--abort"]);
        notes = with_note(
            notes,
            "fix base could not be merged cleanly; resolve as part of this round",
        );
    }

    // The brief is built before the leftover edits are set aside (step 4): it reads only the unit,
    // the branch, the base, the notes and this run's paths, so a failed render leaves the worktree
    // as it was.
    let round = prev.round + 1;
    let run_name = format!("{}.r{}", slug(unit_id), round);
    let run_dir = ctx.runs_root.join(&run_name);
    let logs = run_dir.join("logs");
    let adapter = ctx.runner.name();
    let brief_text = brief::fix_brief_for(
        cfg,
        &*store,
        prev,
        &brief::FixBrief {
            branch: &branch,
            base: &base,
            notes: &notes,
            worktree: &wt,
            logs: &logs,
            adapter: &adapter,
            model: &ctx.model,
        },
        round,
    )?;

    // 4. Record the starting head and set aside any leftover edits of an earlier session.
    let head0 = head(&wt)?;
    fs::create_dir_all(&run_dir)?;
    if brief::has_prompt(cfg, "builtin:fix") {
        fs::create_dir_all(&logs)?;
    }
    // D-185: intent-to-add entries are staged first, and a stash that still fails rescues the files
    // and holds the unit (see `checks::set_aside_leftovers`).
    let stashed = checks::set_aside_leftovers(&wt, &run_dir)?;

    // 4b. Prepare the tree (D-74): the repository's own configure-and-build, so the session starts on
    // a built tree. A failure is the machine's, not the fixer's: the unit is held as blocked-build.
    if let Some(reason) = prepare_tree(cfg, &wt, &base, unit_id, &run_dir) {
        // D-162: a prepare that failed for the machine (its log names a full disk, no memory, ...)
        // re-queues the unit instead of holding it as blocked-build.
        if let Some(cause) = crate::infra::classify_with_log(&reason, Some(&run_dir.join("prepare.log"))) {
            return infra_requeue(store, ctx, prev, cause, &reason);
        }
        let base_sha = git(&repo, &["rev-parse", base.as_str()]).ok().map(|s| s.trim().to_string());
        let stamp = ledger::build_stamp(Some(wt.as_path()), base_sha.as_deref());
        ledger::hold_synced(store, cfg, unit_id, UnitStatus::BlockedBuild, &reason, stamp.as_deref(), now)?;
        let mut blocked = reload(store, unit_id)?;
        set_data(&mut blocked, "blocked_tree", json!(wt.display().to_string()));
        store.upsert_unit(&blocked)?;
        return Ok(FixOutcome::Held {
            status: UnitStatus::BlockedBuild,
            reason,
        });
    }

    // 5. The brief, and the template it came from (or, with a role prompt, the prompt files).
    fs::write(run_dir.join("brief.md"), &brief_text)?;
    fs::write(run_dir.join("fix-template.md"), brief::fix_template_record(cfg, unit_id, &adapter))?;

    // 6. Ledger row and session record.
    let account_name = ctx.account.as_ref().map(|a| a.name.clone());
    let run_dir_text = run_dir.display().to_string();
    let lid = ledger::start(
        &*store,
        unit_id,
        LedgerKind::Implementation,
        &ctx.model,
        &run_dir_text,
        &format!("fix:{run_name}"),
        now,
    )?;
    let sid = store.start_session(&SessionRecord {
        id: 0,
        unit: unit_id.to_string(),
        lane: ctx.lane.clone(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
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
            engine: "builtin:fix",
            unit: prev,
            lane: &ctx.lane,
            agent: &ctx.model,
            account: account_name.as_deref(),
            attempt: round,
            run_dir: &run_dir_text,
            prompt: &brief_text,
            session: sid,
            now,
        },
    )?;
    let mut start_event = EventRecord::new(
        EventKind::SessionStart,
        "fix",
        format!("{} started {} on {unit_id}", ctx.lane, ctx.model),
    )
    .at(now)
    .lane(ctx.lane.as_str())
    .unit(unit_id)
    .data(json!({
        "session": sid,
        "model": ctx.model,
        "branch": branch,
        "stashed": stashed,
        "round": prev.round,
    }));
    if let Some(name) = &account_name {
        start_event = start_event.account(name.as_str());
    }
    store.append_event(&start_event)?;

    // 7. Run the session. The identity check happens before anything is spawned.
    // D-130: the account is chosen per start, so a rework may run on another account than the
    // session it would resume; a session is resumed only on the account it ran on.
    let resume = prev
        .resume
        .as_ref()
        .filter(|r| r.model == ctx.model)
        .filter(|r| r.account.is_none() || r.account == account_name)
        .map(|r| r.session.clone());
    let req = SessionRequest {
        unit: unit_id.to_string(),
        lane: ctx.lane.clone(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        model: ctx.model.clone(),
        effort: None,
        prompt: brief_text,
        cwd: wt.clone(),
        run_dir: run_dir.clone(),
        write: true,
        resume,
        account: ctx.account.clone(),
        caps: ctx.caps.clone(),
        env: BTreeMap::new(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        // A pairing lane renders its duet prompts against the unit's context (D-61, D-65).
        duet: brief::duet_input(cfg, &*store, prev, &wt, &logs, &branch, &base, round),
    };
    // A solo session's report is about this session only (D-127).
    let _ = fs::remove_file(run_dir.join(crate::solo::REPORT_FILE));
    let (called, lost) = run_resuming(ctx.runner, &req, &ctx.cancel);
    if let Some(lost) = &lost {
        // D-100: the session to resume is gone; the fresh session got the full brief instead.
        let mut ev = EventRecord::new(
            EventKind::Recovered,
            "fix",
            format!("resume target {} not found ({}); started a fresh session with the full brief", lost.session, lost.reason),
        )
        .at(now)
        .unit(unit_id)
        .lane(ctx.lane.as_str())
        .data(json!({"session": sid, "resume_missing": lost.session, "refusal": lost.reason}));
        if let Some(name) = &account_name {
            ev = ev.account(name.as_str());
        }
        store.append_event(&ev)?;
    }
    let result = match called {
        Ok(r) => r,
        Err(AdapterError::AccountMismatch(msg)) => {
            if let Some(acc) = &ctx.account {
                store.set_block(&AccountBlock {
                    account: acc.name.clone(),
                    kind: BlockKind::Identity,
                    window: None,
                    until: None,
                    reason: msg.clone(),
                    source: "fix".to_string(),
                    set_at: now,
                })?;
            }
            ledger::finish(&*store, lid, None, true, json!({"outcome": "identity"}))?;
            store.finish_session(sid, "driver-error", None, now, None, None, None, &msg)?;
            store.append_event(
                &EventRecord::new(EventKind::SessionEnd, "fix", format!("identity mismatch: {msg}"))
                    .at(now)
                    .unit(unit_id)
                    .lane(ctx.lane.as_str()),
            )?;
            restore(cfg, store, prev, "account identity mismatch; nothing was spent", now)?;
            return Ok(FixOutcome::NotAnAttempt {
                outcome: "identity".to_string(),
            });
        }
        Err(e) => {
            let reason = e.to_string();
            return driver_error(store, ctx, prev, lid, sid, &reason);
        }
    };

    // 8. Record how the session ended.
    let minutes = minutes_between(result.started, result.finished);
    let state = state_name(&result.outcome);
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
        &detail_of(&result.outcome),
    )?;
    store.append_event(
        &EventRecord::new(
            EventKind::SessionEnd,
            "fix",
            format!("{} session {sid} ended: {state}", ctx.lane),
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

    // 8b. A solo driver's subagents (D-127): their own session rows, and a rest of the model of one
    // that hit a limit. Recorded whatever the driver's outcome: they ran and spent either way.
    let solo_report = crate::solo::read_report(&run_dir);
    if let Some(report) = &solo_report {
        record_subagents(store, cfg, report, &ctx.lane, unit_id, &run_dir_text, &result, sid, account_name.as_deref(), LaneRole::Fix)?;
    }

    if let Outcome::DriverError { reason } = &result.outcome {
        return driver_error(store, ctx, prev, lid, sid, reason);
    }

    // 9. A session that does not count leaves the unit as it was.
    if !result.outcome.counts_as_attempt() {
        ledger::finish(&*store, lid, Some(minutes), true, json!({"outcome": state}))?;
        settle_uncounted(
            &*store,
            cfg,
            &Uncounted {
                outcome: &result.outcome,
                model: &ctx.model,
                account: account_name.as_deref(),
                lane: &ctx.lane,
                unit: unit_id,
                source: "fix",
            },
            now,
        )?;
        restore(cfg, store, prev, &format!("{state}: session did not count"), now)?;
        return Ok(FixOutcome::NotAnAttempt {
            outcome: state.to_string(),
        });
    }

    // 10. A counted session. Record what it left behind. Everything from here on happens after the
    // session ended, so its status changes and check events carry that time, not the start (the
    // live gate events read 03:01 for a session that ended at 03:46).
    let now = result.finished.max(now);
    let head1 = head(&wt)?;
    let commits = git(&wt, &["rev-list", &format!("{head0}..{head1}")])?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    let leftover_dir = run_dir.join("leftover");
    let left = porcelain(&wt)?;
    let had_leftover = !left.trim().is_empty();
    if had_leftover {
        fs::create_dir_all(&leftover_dir)?;
        fs::write(leftover_dir.join("diff.patch"), git(&wt, &["diff", "HEAD"])?)?;
        fs::write(leftover_dir.join("status.txt"), &left)?;
        git(&wt, &["reset", "-q", "--hard", "HEAD"])?;
        git(&wt, &["clean", "-fd"])?;
    }
    ledger::finish(
        &*store,
        lid,
        Some(minutes),
        false,
        json!({"outcome": state, "commits": commits, "leftover": had_leftover}),
    )?;

    let mut unit = reload(store, unit_id)?;
    if let Some(session) = &result.session_id {
        unit.resume = Some(ResumeRef {
            adapter: ctx.runner.name(),
            session: session.clone(),
            model: ctx.model.clone(),
            account: account_name.clone(),
            context_tokens: Some(result.usage.peak_ctx),
        });
    }
    set_data(&mut unit, "fixer_model", json!(ctx.model));
    // D-107: every model that fixed this branch, every round, both duet sides; a reviewer of any of
    // their families is not independent. A new branch starts the list again.
    let same_branch = unit.branch.as_deref().is_none_or(|b| b == branch.as_str());
    let mut fixers: Vec<String> = if same_branch {
        unit.data.get("fix_models").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
    } else {
        Vec::new()
    };
    let lane_models = cfg.lane(&ctx.lane).map(|l| cfg.lane_models(l)).unwrap_or_default();
    // D-127: every model a solo session ran counts, subagents included; a lane with subagents whose
    // session left no report counts all of them.
    let sub_models: Vec<String> = match &solo_report {
        Some(report) => report.used_models(),
        None => cfg.lane(&ctx.lane).map(|l| cfg.lane_subagent_models(l).into_iter().map(|(_, m, _)| m).collect()).unwrap_or_default(),
    };
    for m in std::iter::once(ctx.model.clone()).chain(lane_models.into_iter().map(|(_, m, _)| m)).chain(sub_models) {
        if !m.is_empty() && !m.starts_with("pairing:") && !fixers.contains(&m) {
            fixers.push(m);
        }
    }
    set_data(&mut unit, "fix_models", json!(fixers));
    set_data(&mut unit, "head_before", json!(head0));
    set_data(&mut unit, "head_after", json!(head1));
    set_data(&mut unit, "fix_run_dir", json!(run_dir.display().to_string()));
    // The fixer's own verdict: the first word of its report, when it wrote one (the review brief names it).
    let report = wt.join(&cfg.repo.report.dir).join(format!("cluster-{unit_id}.md"));
    let fixer_verdict = fs::read_to_string(&report).ok().and_then(|text| report_verdict(&text));
    set_data(&mut unit, "fixer_verdict", json!(fixer_verdict));
    set_data(&mut unit, "worktree", json!(wt.display().to_string()));
    unit.branch = Some(branch.clone());

    if commits == 0 {
        let rc_text = rc.map_or_else(|| "n/a".to_string(), |r| r.to_string());
        let note = format!("previous session (rc {rc_text}) ended without committing anything");
        let max = if unit.kind == UnitKind::Feature {
            cfg.policy.global.feature_max_rounds
        } else {
            cfg.policy.global.max_rounds_bug
        };
        // Per rung (D-106), as the review compares it.
        if unit.rung_round() + 1 < max {
            unit.round += 1;
            set_data(&mut unit, "notes", json!(note));
            store.upsert_unit(&unit)?;
            status::set(store, cfg, unit_id, UnitStatus::Retry, &note, "fix", now)?;
            return Ok(FixOutcome::Retry { round: unit.round });
        }
        store.upsert_unit(&unit)?;
        let to = escalate::escalate(cfg, store, unit_id, &format!("{note}; no retry left"), now)?;
        return Ok(FixOutcome::Escalated { to });
    }

    // 10b. Submit checks, then the negative control. Both are cheap next to a review and decide
    // without a model, so they run before any reviewer sees the unit. With `[checks]
    // on_repeat_failure = "escalate"` they run on every round, and a unit that keeps failing them is
    // moved up the ladder instead of reaching review (STRUCTURE.md item c).
    let strict = cfg.policy.checks.on_repeat_failure == "escalate";
    if strict || !flag(&unit, "precheck_bounced") {
        let mut items = checks::submit_check(&SubmitInput {
            wt: &wt,
            base: &base,
            unit_id,
            kind: unit.kind,
            report_dir: &cfg.repo.report.dir,
            test_globs: &cfg.repo.negctl.test_globs,
            product_globs: &cfg.repo.negctl.product_globs,
            not_product_globs: &cfg.repo.negctl.not_product_globs,
            submit_rules: &cfg.repo.negctl.submit_rules,
            external_command: &cfg.repo.commands.submit_check,
            run_dir: &run_dir,
            timeout: Duration::from_secs(cfg.repo.negctl.timeout_s),
            scope: scope_guard::scope_for(&cfg.repo.scope_guard, unit.kind, &unit.data),
        });
        if cfg.repo.proof.enabled {
            let res = proof::check(&proof::ProofInput {
                cfg: &cfg.repo.proof,
                cfg_dir: &cfg.dir,
                wt: &wt,
                base: &base,
                unit_id,
                verdict: fixer_verdict.as_deref(),
                run_dir: &run_dir,
                test_globs: &cfg.repo.negctl.test_globs,
                product_globs: &cfg.repo.negctl.product_globs,
                not_product_globs: &cfg.repo.negctl.not_product_globs,
                port: port_proof(store, prev)?,
            });
            set_data(
                &mut unit,
                "proof",
                json!({
                    "path": res.path.as_ref().map(|p| p.display().to_string()),
                    "needed": res.needed,
                    "ok": res.item.level != checks::Level::Fail,
                    "detail": res.item.detail,
                }),
            );
            items.push(res.item);
        }
        let fails = failures(&items);
        if !fails.is_empty() {
            let text = fails
                .iter()
                .map(|i| format!("- {}: {}", i.label, i.detail))
                .collect::<Vec<_>>()
                .join("\n");
            return check_failed(store, cfg, &mut unit, "submit", text, now);
        }
    }

    if (strict || !flag(&unit, "negctl_bounced")) && !cfg.repo.negctl.test_command.trim().is_empty() {
        let res = checks::negctl(&wt, &base, &cfg.repo.negctl, &run_dir);
        set_data(&mut unit, "negctl", serde_json::to_value(&res)?);
        if let Negctl::NotProven { detail } = &res.verdict {
            set_data(&mut unit, "negctl_bounced", json!(true));
            return check_failed(store, cfg, &mut unit, "negctl", detail.clone(), now);
        }
    }

    unit.round += 1;
    store.upsert_unit(&unit)?;
    status::set(store, cfg, unit_id, UnitStatus::InQa, "implementation committed; awaiting review", "fix", now)?;
    Ok(FixOutcome::InQa)
}

/// D-108: what a port or rebase unit has already proven. A port (kind `port`, or a unit naming its
/// `original`) rebases an accepted head: its own previously accepted head when it was accepted
/// before (a rebase in place, `port.rs` records it), else the original's head; both are
/// `data.source_head`, with the original's `head_after` as the fallback. Its accepted proof
/// manifests (its own last passing one, and the original's) carry forward. `None` for any other unit.
fn port_proof(store: &Store, prev: &Unit) -> Result<Option<proof::PortProof>> {
    let original_id = prev.data.get("original").and_then(Value::as_str);
    if prev.kind != UnitKind::Port && original_id.is_none() {
        return Ok(None);
    }
    let original = match original_id {
        Some(id) => store.get_unit(id)?,
        None => None,
    };
    let str_of = |u: &Unit, k: &str| u.data.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let accepted_head = str_of(prev, "source_head")
        .or_else(|| original.as_ref().and_then(|o| str_of(o, "head_after")))
        .unwrap_or_default();
    let mut carried = Vec::new();
    for u in std::iter::once(prev).chain(original.as_ref()) {
        let proof = u.data.get("proof");
        let ok = proof.and_then(|p| p.get("ok")).and_then(Value::as_bool) == Some(true);
        let path = proof.and_then(|p| p.get("path")).and_then(Value::as_str).map(PathBuf::from);
        if let (true, Some(path)) = (ok, path) {
            let run_dir = str_of(u, "fix_run_dir").map(PathBuf::from).unwrap_or_else(|| path.parent().map(Path::to_path_buf).unwrap_or_default());
            carried.push((path, run_dir));
        }
    }
    Ok(Some(proof::PortProof { accepted_head, carried }))
}

/// Run `[commands] prepare` in the worktree (D-74). `None` when there is no prepare command or it
/// exited 0; otherwise the reason the unit is held for, naming the exit code and the log.
pub(crate) fn prepare_tree(cfg: &ConfigSet, wt: &Path, base: &str, unit_id: &str, run_dir: &Path) -> Option<String> {
    let template = cfg.repo.commands.prepare.trim();
    if template.is_empty() {
        return None;
    }
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let command = template
        .replace("{worktree}", &quote(&wt.display().to_string()))
        .replace("{base}", &quote(base))
        .replace("{instance}", &quote(&cfg.dir.display().to_string()))
        .replace("{run_dir}", &quote(&run_dir.display().to_string()))
        .replace("{unit}", &quote(unit_id));
    let secs = match cfg.repo.commands.prepare_timeout_s {
        0 => 7200,
        n => n,
    };
    let log = run_dir.join("prepare.log");
    let done = checks::sh_env(&command, wt, Duration::from_secs(secs), &log, &cfg.repo.session_env_resolved());
    if done.rc == 0 {
        return None;
    }
    let how = if done.timed_out { format!("timed out after {secs}s") } else { format!("EXIT={}", done.rc) };
    Some(format!("prepare failed ({how}, {})", log.display()))
}

/// The verdict word a fix report opens with: the first line that holds one of the report verdicts,
/// read from the first few lines only (a report whose verdict is `cluster: VERDICT` counts too).
pub(crate) fn report_verdict(text: &str) -> Option<String> {
    const WORDS: [&str; 6] = ["ALREADY-FIXED", "FALSE-POSITIVE", "NEEDS-CONTEXT", "IMPLEMENTED", "BLOCKED", "FIXED"];
    text.lines().filter(|l| !l.trim().is_empty()).take(5).find_map(|line| {
        let upper = line.to_uppercase();
        WORDS.iter().find(|w| upper.contains(*w)).map(|w| (*w).to_string())
    })
}

/// The session could not run: its ledger row is cancelled (nothing was spent), the unit goes back
/// to the status it had and the lane's models rest (D-76). A session that cannot start is the
/// machine's or the config's failure, never the unit's, so the unit is not spent on it; the rest
/// keeps the lane from starting the same failure again on the next tick.
fn driver_error(
    store: &mut Store,
    ctx: &Ctx,
    prev: &Unit,
    lid: i64,
    sid: i64,
    reason: &str,
) -> Result<FixOutcome> {
    ledger::finish(&*store, lid, None, true, json!({"outcome": "driver-error"}))?;
    store.finish_session(sid, "driver-error", None, ctx.now, None, None, None, reason)?;
    rest_lane(&*store, ctx.cfg, &ctx.lane, &format!("driver error: {reason}"), ctx.now)?;
    restore(ctx.cfg, store, prev, &format!("driver error, not an attempt: {reason}"), ctx.now)?;
    Ok(FixOutcome::DriverError {
        reason: reason.to_string(),
    })
}

/// A driver error rests `lane` only (stream/rest; D-76 rested every model of the lane, which held
/// every other lane on those models too). The `lane_resting` gate holds the lane until the rest,
/// which backs off with each failed start in a row, clears.
pub(crate) fn rest_lane(store: &Store, cfg: &ConfigSet, lane: &str, reason: &str, now: DateTime<Utc>) -> Result<()> {
    let Some(spec) = cfg.lane(lane) else { return Ok(()) };
    let model = cfg.lane_models(spec).into_iter().next().map(|(_, m, _)| m).unwrap_or_default();
    let r = rest_scope::LaneRest { lane, model: &model, cause: rest_scope::DRIVER_CAUSE, reason, ambiguous: false, source: "fix" };
    rest_scope::rest_lane(store, cfg, &r, now)?;
    Ok(())
}

/// A failed submit check or negative control. The unit is bounced back to its fixer; with `[checks]
/// on_repeat_failure = "escalate"` a unit past `max_bounces` is moved up the ladder instead, so a
/// result that fails a deterministic check never reaches a reviewer (STRUCTURE.md item c).
fn check_failed(
    store: &mut Store,
    cfg: &ConfigSet,
    unit: &mut Unit,
    check: &str,
    notes: String,
    now: DateTime<Utc>,
) -> Result<FixOutcome> {
    // One event per failed check, with the labels of the failed rows: the prevention job groups
    // recurring ones (STRUCTURE.md item b).
    let failed: Vec<String> = notes
        .lines()
        .filter_map(|l| l.strip_prefix("- ").and_then(|r| r.split_once(':')).map(|(label, _)| label.trim().to_string()))
        .collect();
    store.append_event(
        &EventRecord::new(EventKind::Gate, "check", format!("{check} check failed on {}", unit.id))
            .at(now)
            .unit(unit.id.as_str())
            .data(json!({"check": check, "failed": if failed.is_empty() { vec![check.to_string()] } else { failed }, "notes": notes})),
    )?;
    if cfg.policy.checks.on_repeat_failure == "escalate" {
        let n = unit.data.get("check_bounces").and_then(Value::as_u64).unwrap_or(0) + 1;
        set_data(unit, "check_bounces", json!(n));
        let max = u64::from(cfg.policy.checks.max_bounces.max(1));
        if n > max {
            unit.round += 1;
            store.upsert_unit(unit)?;
            let reason = format!("the {check} check failed again after {max} bounce(s); not sent to review:\n{notes}");
            let to = escalate::escalate(cfg, store, &unit.id, &reason, now)?;
            return Ok(FixOutcome::Escalated { to });
        }
    }
    set_data(unit, "precheck_bounced", json!(true));
    bounce(store, cfg, unit, check, notes, now)?;
    Ok(FixOutcome::Bounced { check: check.to_string() })
}

/// A bounce from a check: the unit goes back to `Precheck` with the failures as its notes.
fn bounce(
    store: &mut Store,
    cfg: &ConfigSet,
    unit: &mut Unit,
    check: &str,
    notes: String,
    now: DateTime<Utc>,
) -> Result<()> {
    unit.round += 1;
    unit.round_base += 1;
    set_data(unit, "notes", json!(notes));
    store.upsert_unit(unit)?;
    status::set(store, cfg, &unit.id, UnitStatus::Precheck, &format!("bounced at {check} check"), "fix", now)?;
    Ok(())
}

/// D-02: a claimed unit whose session runs on a failover edge's target records that target in
/// `failover_account`. Since D-130 this is history only: the account is chosen afresh at every
/// start, so a rework goes back to the lane's account once that account is admitted again.
fn pin_failover_account(
    store: &mut Store,
    cfg: &ConfigSet,
    unit_id: &str,
    lane: &str,
    account: Option<&AccountSpec>,
) -> Result<()> {
    let Some(target) = account.map(|a| a.name.as_str()) else {
        return Ok(());
    };
    // The fix path runs the lane's own runner, so its session account is the lane's account, else the
    // account of that runner's provider (D-56).
    let Some(from) = cfg.lane(lane).and_then(|l| cfg.session_account(l, None)) else {
        return Ok(());
    };
    let via_edge = target != from && cfg.accounts.failover.iter().any(|e| e.from == from && e.to == target);
    if !via_edge {
        return Ok(());
    }
    let mut unit = reload(store, unit_id)?;
    unit.failover_account = Some(target.to_string());
    store.upsert_unit(&unit)?;
    Ok(())
}

/// Put the unit back to the status and lane it had before this attempt. Round and budgets are
/// left alone.
pub(crate) fn restore(cfg: &ConfigSet, store: &mut Store, prev: &Unit, reason: &str, now: DateTime<Utc>) -> Result<()> {
    let mut current = reload(store, &prev.id)?;
    current.lane = prev.lane.clone();
    store.upsert_unit(&current)?;
    status::set(store, cfg, &prev.id, prev.status, reason, "fix", now)?;
    Ok(())
}

/// A session that did not count, with what it tells the pipeline. Shared by the fix, review
/// and diagnostic sessions so that one rule decides what a limit, refusal or stall leaves behind.
pub(crate) struct Uncounted<'a> {
    pub outcome: &'a Outcome,
    pub model: &'a str,
    pub account: Option<&'a str>,
    pub lane: &'a str,
    pub unit: &'a str,
    /// Actor name written on the events and blocks this call creates.
    pub source: &'a str,
}

/// Records what a session that did not count leaves behind: for a limit an account block or a model
/// rest (`kads_quota::rate_limit`, D-109..D-111), a rest for provider trouble, a model rest after
/// repeated stalls (D-175, `rest_scope::stall`), or nothing.
/// Caps and cancellation never rest a model: a capped session is a counted attempt, and a
/// cancelled one is not an attempt at all.
pub(crate) fn settle_uncounted(store: &Store, cfg: &ConfigSet, u: &Uncounted, now: DateTime<Utc>) -> Result<()> {
    // D-110: a duet names the side that stopped; that side's model rests, not the lane's.
    let tagged = |r: &str| kads_adapters::model_tag(r).map_or(u.model, |(m, _)| m).to_string();
    let model = match u.outcome {
        Outcome::Limit { reason, .. } | Outcome::Transient { reason } | Outcome::Refused { reason, .. } => tagged(reason),
        _ => u.model.to_string(),
    };
    let model = model.as_str();
    let (provider_rest, provider_limited) = rest_seconds(cfg, model);
    match u.outcome {
        Outcome::Limit { reason, until, window } => {
            // D-109..D-111: a plan limit blocks the account (or rests the model when the account's
            // fresh samples rule the account out); a rate limit rests the model with jitter.
            let limit = kads_quota::rate_limit::SessionLimit {
                account: u.account,
                model,
                reason,
                until: *until,
                window: *window,
                source: u.source,
                fallback_rest_s: provider_limited,
            };
            let draw = kads_quota::rate_limit::random_frac();
            kads_quota::rate_limit::record_session_limit(store, cfg, &limit, draw, now)?;
            let mut ev = EventRecord::new(EventKind::Limit, u.source, reason.clone())
                .at(now)
                .unit(u.unit)
                .lane(u.lane);
            if let Some(name) = u.account {
                ev = ev.account(name);
            }
            store.append_event(&ev)?;
        }
        Outcome::Transient { reason } => {
            rest_model(store, model, provider_rest, reason, now)?;
        }
        // stream/rest: a refusal rests at the scope it is about (see `rest_scope`). One with a reset
        // time, or about the provider or model, rests the model; one local to the lane rests the
        // lane; an ambiguous one rests the lane and escalates on the rule. With no lane to rest
        // (a session run outside a lane) the model rests, as before.
        Outcome::Refused { reason, until } => {
            let said = kads_adapters::model_tag(reason).map_or(reason.as_str(), |(_, r)| r);
            let scope = if until.is_some() || u.lane.is_empty() { Scope::Model } else { rest_scope::classify(said) };
            match scope {
                Scope::Model => {
                    let target = until.unwrap_or_else(|| now + chrono::Duration::seconds(provider_rest as i64));
                    store.set_rest(&Rest {
                        target: model.to_string(),
                        until: target,
                        reason: reason.clone(),
                    })?;
                }
                Scope::Lane { cause } => {
                    let r = LaneRest { lane: u.lane, model, cause, reason, ambiguous: false, source: u.source };
                    rest_scope::rest_lane(store, cfg, &r, now)?;
                }
                Scope::Ambiguous => {
                    let cause = "refused with no recognisable cause";
                    let r = LaneRest { lane: u.lane, model, cause, reason, ambiguous: true, source: u.source };
                    rest_scope::rest_lane(store, cfg, &r, now)?;
                    rest_scope::escalate(store, cfg, model, reason, provider_rest, u.source, now)?;
                }
            }
        }
        // D-175: a session stopped for silence rests nothing on its own (it was killed and is not an
        // attempt); the model rests for `rest_s` only once `stall_rest_after` sessions on it stalled
        // within `stall_window_s`. One past its wall-clock limit rests the model as before.
        Outcome::Stalled { reason: reason @ (StopReason::Quiet { .. } | StopReason::FirstEventTimeout { .. }) } => {
            rest_scope::stall(store, cfg, u.model, reason, u.source, now)?;
        }
        Outcome::Stalled { reason } => {
            store.set_rest(&Rest {
                target: u.model.to_string(),
                until: now + chrono::Duration::seconds(provider_limited as i64),
                reason: format!("{reason:?}"),
            })?;
        }
        // A free route (cost cap 0) that reported a nonzero cost is stopped and rests (PY opencode_free: paused 1 h).
        Outcome::Killed { reason: StopReason::CostCap { cap, .. } } if *cap == 0.0 => {
            rest_model(store, u.model, kads_adapters::opencode_free::NONZERO_COST_REST_S, "nonzero cost on a free route", now)?;
        }
        Outcome::Killed { reason }
            if !matches!(
                reason,
                StopReason::Cancelled
                    | StopReason::ContextCap { .. }
                    | StopReason::RequestCap { .. }
                    | StopReason::CostCap { .. }
                    | StopReason::LoopDetected { .. }
            ) =>
        {
            rest_model(store, u.model, provider_rest, &format!("{reason:?}"), now)?;
        }
        _ => {}
    }
    Ok(())
}

/// The subagents of a solo session (D-127): one finished `sessions` row per model besides the driver
/// (purpose `subagent:<name>`, its own account, tokens and cost, so budgets and per-model costs see
/// it), each limit one hit settled as a session limit of its account and model, and an event naming
/// what ran. `role` is the driver session's: `review` for a review lane's subagents (D-174), whose rows
/// then count as verification; the caller never adds them to `data.fix_models` (D-107).
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_subagents(
    store: &Store,
    cfg: &ConfigSet,
    report: &crate::solo::SoloReport,
    lane: &str,
    unit: &str,
    run_dir: &str,
    result: &kads_adapters::SessionResult,
    driver_session: i64,
    account: Option<&str>,
    role: LaneRole,
) -> Result<()> {
    let source = if role == LaneRole::Review { "review" } else { "fix" };
    for sub in &report.subagents {
        if sub.calls > 0 || sub.usage.total_tokens() > 0 {
            let state = if sub.limit.is_some() { "limit" } else { "completed" };
            let sid = store.start_session(&SessionRecord {
                id: 0,
                unit: unit.to_string(),
                lane: lane.to_string(),
                role,
                purpose: format!("{}{}", crate::solo::SUBAGENT_PURPOSE, sub.name),
                account: sub.account.clone(),
                model: sub.model.clone(),
                // The subagent's own harness (a delegate runs on its provider's adapter: codex, vibe, ...).
                adapter: cfg.model_provider(&sub.model).map_or_else(|| "claude".to_string(), |p| p.adapter.clone()),
                started: result.started,
                finished: None,
                state: "running".to_string(),
                rc: None,
                run_dir: Some(run_dir.to_string()),
                cost_usd: None,
                input_tokens: None,
                output_tokens: None,
                pid: None,
                detail: String::new(),
            })?;
            let detail = format!("subagent of session {driver_session}: {} call(s)", sub.calls);
            store.finish_session(
                sid,
                state,
                None,
                result.finished,
                // A cost read from a final result; none from stream tokens alone (a stalled session), so
                // budgets price the tokens (budget.rs) rather than read a zero.
                (sub.usage.cost_usd > 0.0 || sub.usage.total_tokens() == 0).then_some(sub.usage.cost_usd),
                Some(sub.usage.input),
                Some(sub.usage.output),
                &detail,
            )?;
        }
        if let Some(limit) = &sub.limit {
            let (_, limited_rest) = rest_seconds(cfg, &sub.model);
            let l = kads_quota::rate_limit::SessionLimit {
                account: sub.account.as_deref(),
                model: &sub.model,
                reason: &limit.reason,
                until: limit.until,
                window: limit.window,
                source,
                fallback_rest_s: limited_rest,
            };
            // Settled as any session limit of that account and model (D-109..D-111): a plan or window
            // limit blocks the account unless its fresh samples show it is the model's (then only the
            // model rests); a rate limit or overload rests the model with backoff. A Claude subagent's
            // limit is usually the account's own (five-hour or weekly window), which the driver's next
            // request would hit too.
            let draw = kads_quota::rate_limit::random_frac();
            let reason = if limit.transient && kads_core::limit_text::classify(&limit.reason).is_none() {
                format!("rate limited (429): {}", limit.reason)
            } else {
                limit.reason.clone()
            };
            let l = kads_quota::rate_limit::SessionLimit { reason: &reason, ..l };
            kads_quota::rate_limit::record_session_limit(store, cfg, &l, draw, result.finished)?;
        }
    }
    // A limit that came while subagents ran but names none of them, in a session that still counted:
    // settled on the driver's model and the session's account, as the driver's own limit would be.
    if let Some(driver) = cfg.lane(lane).and_then(|l| l.runner.as_ref()).and_then(|r| r.model.clone()) {
        for limit in &report.session_limits {
            let (_, limited_rest) = rest_seconds(cfg, &driver);
            let l = kads_quota::rate_limit::SessionLimit {
                account,
                model: &driver,
                reason: &limit.reason,
                until: limit.until,
                window: limit.window,
                source,
                fallback_rest_s: limited_rest,
            };
            kads_quota::rate_limit::record_session_limit(store, cfg, &l, kads_quota::rate_limit::random_frac(), result.finished)?;
        }
    }
    // The Agent budget hook runs in the driver's jail; a start count past a budget means it did not hold.
    for (name, starts, max) in &report.budget_breaches {
        let summary = format!("{lane} session {driver_session}: subagent {name} started {starts} times, budget {max}: the Agent budget hook did not hold");
        store.append_event(
            &EventRecord::new(EventKind::Notify, source, summary)
                .at(result.finished)
                .unit(unit)
                .lane(lane)
                .data(json!({"severity": kads_core::model::Severity::Pipeline.as_str(), "category": "pipeline", "session": driver_session, "subagent": name, "starts": starts, "max_calls": max})),
        )?;
    }
    if !report.subagents.is_empty() || !report.unexpected_agents.is_empty() || !report.unavailable.is_empty() {
        let used: Vec<String> = report
            .subagents
            .iter()
            .map(|s| format!("{} ({}, {} call(s), ${:.4}{})", s.name, s.model, s.calls, s.usage.cost_usd, if s.limit.is_some() { ", limited" } else { "" }))
            .collect();
        let mut summary = format!("{lane} session {driver_session} subagents: {}", if used.is_empty() { "none ran".to_string() } else { used.join(", ") });
        if !report.unexpected_agents.is_empty() {
            summary.push_str(&format!("; unexpected agent types started: {}", report.unexpected_agents.join(", ")));
        }
        store.append_event(
            &EventRecord::new(EventKind::Supervisor, source, summary)
                .at(result.finished)
                .unit(unit)
                .lane(lane)
                .data(json!({"session": driver_session, "subagents": report.subagents, "unexpected_agents": report.unexpected_agents, "unavailable": report.unavailable, "notes": report.notes})),
        )?;
    }
    Ok(())
}

fn rest_model(store: &Store, model: &str, secs: u64, reason: &str, now: DateTime<Utc>) -> Result<()> {
    store.set_rest(&Rest {
        target: model.to_string(),
        until: now + chrono::Duration::seconds(secs as i64),
        reason: reason.to_string(),
    })?;
    Ok(())
}

fn rest_seconds(cfg: &ConfigSet, model: &str) -> (u64, u64) {
    cfg.model_provider(model)
        .map_or((DEFAULT_REST_S, DEFAULT_LIMITED_REST_S), |p| (p.rest_s, p.limited_rest_s))
}

pub(crate) fn reload(store: &Store, id: &str) -> Result<Unit> {
    store
        .get_unit(id)?
        .ok_or_else(|| anyhow!("no unit '{id}'"))
}

pub(crate) fn set_data(unit: &mut Unit, key: &str, value: Value) {
    if !unit.data.is_object() {
        unit.data = json!({});
    }
    unit.data[key] = value;
}

pub(crate) fn flag(unit: &Unit, key: &str) -> bool {
    unit.data.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn notes_of(unit: &Unit) -> String {
    unit.data
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(crate) fn with_note(existing: String, note: &str) -> String {
    if existing.is_empty() {
        note.to_string()
    } else {
        format!("{existing}\n{note}")
    }
}

/// The line fixes branch from and are reviewed against (D-83): the fix base the last promoted train
/// recorded (kv `fix_base`), else the configured one. Without this a fix made after the first
/// promotion would still branch from the base named in repo.toml.
pub(crate) fn fix_base(cfg: &ConfigSet, store: &Store) -> String {
    if let Ok(Some(base)) = store.kv_get("fix_base") {
        if !base.trim().is_empty() {
            return base.trim().to_string();
        }
    }
    if cfg.repo.repo.fix_base.trim().is_empty() {
        cfg.repo.repo.base_branch.clone()
    } else {
        cfg.repo.repo.fix_base.clone()
    }
}

/// Branch for a unit: its own branch if it has one, else the configured pattern for its kind.
pub(crate) fn branch_for(cfg: &ConfigSet, unit: &Unit) -> String {
    let pattern = match unit.kind {
        UnitKind::Feature => &cfg.repo.branches.feature,
        UnitKind::Port => &cfg.repo.branches.port,
        _ => &cfg.repo.branches.bug,
    };
    pattern.replace("{id}", &unit.id)
}

/// Characters outside `[A-Za-z0-9_.-]` become `-`.
pub(crate) fn slug(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' })
        .collect()
}

/// The directory per-unit worktrees are made in: `[repo] worktree_root` (relative to the config
/// directory when relative), else the repository's parent. The worktree garbage collector (D-104)
/// works under the same root.
pub fn worktree_root(cfg: &ConfigSet, repo: &Path) -> PathBuf {
    let configured = cfg.repo.repo.worktree_root.trim();
    if configured.is_empty() {
        repo.parent().map_or_else(|| repo.to_path_buf(), Path::to_path_buf)
    } else {
        let p = PathBuf::from(configured);
        if p.is_absolute() {
            p
        } else {
            cfg.dir.join(p)
        }
    }
}

/// The directory-name prefix of every per-unit worktree KADS makes.
pub const WORKTREE_PREFIX: &str = "kads-";

/// The worktree directory name of a unit: [`WORKTREE_PREFIX`] plus the slugged id.
pub fn worktree_dir_name(unit_id: &str) -> String {
    format!("{WORKTREE_PREFIX}{}", slug(unit_id))
}

pub(crate) fn worktree_path(cfg: &ConfigSet, repo: &Path, unit_id: &str) -> PathBuf {
    worktree_root(cfg, repo).join(worktree_dir_name(unit_id))
}

/// The worktree that already has `branch` checked out, if any (D-77). Git allows a branch in one
/// worktree only, so a unit whose branch an earlier pipeline (or an earlier KADS home) checked out
/// somewhere else keeps working there: its commits and its built tree are in that directory. The main
/// checkout is never returned: a unit does not work in the repository's own tree.
pub(crate) fn checked_out_at(repo: &Path, branch: &str) -> Option<PathBuf> {
    let listing = git(repo, &["worktree", "list", "--porcelain"]).ok()?;
    let wanted = format!("branch refs/heads/{branch}");
    let main = fs::canonicalize(repo).ok();
    let mut current: Option<PathBuf> = None;
    for line in listing.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(path));
        } else if line == wanted {
            let path = current.take()?;
            let is_main = fs::canonicalize(&path).ok() == main;
            return (!is_main && path.is_dir()).then_some(path);
        }
    }
    None
}

/// Reuse the worktree if its path exists; else check out the existing branch; else create the
/// branch from `base`. Never deletes anything.
///
/// D-161: a directory at `wt` that is not a real worktree root (no `.git`, or git names another top
/// level) is moved aside to `<worktree_root>/.kads-broken/` and made again; the returned
/// [`crate::infra::Recovered`] says so, for the caller's event.
pub(crate) fn ensure_worktree(repo: &Path, wt: &Path, branch: &str, base: &str) -> Result<Option<crate::infra::Recovered>> {
    let recovered = crate::infra::recover_worktree(repo, wt, Utc::now())?;
    if wt.exists() {
        return Ok(recovered);
    }
    if let Some(parent) = wt.parent() {
        fs::create_dir_all(parent)?;
    }
    let wt_arg = wt.to_string_lossy().into_owned();
    let ref_name = format!("refs/heads/{branch}");
    if git(repo, &["rev-parse", "--verify", "--quiet", ref_name.as_str()]).is_ok() {
        git(repo, &["worktree", "add", wt_arg.as_str(), branch])?;
    } else {
        git(repo, &["worktree", "add", "-b", branch, wt_arg.as_str(), base])?;
    }
    Ok(recovered)
}

/// D-162: an infrastructure failure before the session started. The dispatch-wide infra hold is set
/// (or kept), and the unit goes back to the status it was claimed from: not held, not an attempt.
fn infra_requeue(store: &mut Store, ctx: &Ctx, prev: &Unit, cause: &str, detail: &str) -> Result<FixOutcome> {
    crate::infra::hold(&*store, cause, &ctx.unit_id, detail, ctx.now)?;
    restore(ctx.cfg, store, prev, &format!("infrastructure ({cause}), not an attempt: {detail}"), ctx.now)?;
    Ok(FixOutcome::NotAnAttempt { outcome: format!("infra: {cause}") })
}

/// Whether a train already merged this branch: one of its accepted heads is an ancestor of the fix
/// base. A git failure counts as not merged, so the branch is freshened as before.
fn merged_by_train(store: &Store, wt: &Path, branch: &str, base: &str) -> Result<bool> {
    let heads: Vec<String> = store
        .accepted_rows()?
        .into_iter()
        .filter(|r| r.branch == branch)
        .map(|r| r.head)
        .collect();
    for head in heads {
        let ok = std::process::Command::new("git")
            .args(["merge-base", "--is-ancestor", head.as_str(), base])
            .current_dir(wt)
            .envs(kads_adapters::gitsafe::ceiling_env(wt))
            .stdin(std::process::Stdio::null())
            .status()
            .map(|st| st.success())
            .unwrap_or(false);
        if ok {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `git` with a fixed identity, for commands that may create a commit (a merge).
pub(crate) fn git_as(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut full = vec![
        "-c",
        "user.name=kads-fix",
        "-c",
        "user.email=kads-fix@localhost",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git(cwd, &full)
}

pub(crate) fn head(wt: &Path) -> Result<String> {
    Ok(git(wt, &["rev-parse", "HEAD"])?.trim().to_string())
}

pub(crate) fn porcelain(wt: &Path) -> Result<String> {
    git(wt, &["status", "--porcelain"])
}

/// Untracked top-level directories that a session may leave behind without its tree counting as
/// dirty (D-138): `Testing/` is what `ctest` writes when it is run from the worktree root.
pub(crate) const IGNORABLE_UNTRACKED: &[&str] = &["Testing/"];

/// Whether `git status --porcelain` output shows real leftovers: any tracked change, or an untracked
/// path that is not under one of [`IGNORABLE_UNTRACKED`]. Blank output is clean.
pub(crate) fn dirty_beyond_ignorable(porcelain: &str) -> bool {
    porcelain.lines().filter(|l| !l.trim().is_empty()).any(|line| {
        let Some(path) = line.strip_prefix("?? ") else { return true };
        let path = path.trim_matches('"');
        !IGNORABLE_UNTRACKED.iter().any(|dir| path.starts_with(dir))
    })
}

pub(crate) fn minutes_between(from: DateTime<Utc>, to: DateTime<Utc>) -> f64 {
    (to - from).num_milliseconds() as f64 / 60_000.0
}

pub(crate) fn state_name(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Completed { .. } => "done",
        Outcome::Refused { .. } => "refused",
        Outcome::Limit { .. } => "limit",
        Outcome::Transient { .. } => "transient",
        Outcome::Killed { reason: StopReason::Cancelled } => "cancelled",
        Outcome::Killed { .. } | Outcome::Stalled { .. } => "killed",
        Outcome::DriverError { .. } => "driver-error",
    }
}

pub(crate) fn detail_of(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Completed { rc } => format!("rc {rc}"),
        Outcome::Refused { reason, .. }
        | Outcome::Limit { reason, .. }
        | Outcome::Transient { reason }
        | Outcome::DriverError { reason } => reason.clone(),
        Outcome::Killed { reason } | Outcome::Stalled { reason } => format!("{reason:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::dirty_beyond_ignorable;

    #[test]
    fn blank_status_is_clean() {
        assert!(!dirty_beyond_ignorable(""));
        assert!(!dirty_beyond_ignorable("\n"));
    }

    #[test]
    fn untracked_ctest_output_is_not_dirty() {
        assert!(!dirty_beyond_ignorable("?? Testing/\n"));
        assert!(!dirty_beyond_ignorable("?? Testing/Temporary/LastTest.log\n?? Testing/CTestCostData.txt\n"));
    }

    #[test]
    fn tracked_changes_and_other_untracked_paths_stay_dirty() {
        assert!(dirty_beyond_ignorable(" M src/lib.rs\n"));
        assert!(dirty_beyond_ignorable("?? Testing/\n M src/lib.rs\n"));
        assert!(dirty_beyond_ignorable("?? notes.txt\n"));
        assert!(dirty_beyond_ignorable("?? Testing/\n?? notes.txt\n"));
        // Only the top-level directory is ignorable, and only when untracked.
        assert!(dirty_beyond_ignorable("?? Testingfoo.txt\n"));
        assert!(dirty_beyond_ignorable("?? sub/Testing/\n"));
        assert!(dirty_beyond_ignorable("A  Testing/kept.txt\n"));
        assert!(dirty_beyond_ignorable(" M Testing/tracked.txt\n"));
    }
}

/// D-175: what a stalled session leaves behind, through the one rule every engine settles with.
#[cfg(test)]
mod stall_tests {
    use super::*;
    use chrono::Duration as Span;

    const MODEL: &str = "claude-sonnet-5-5";

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-26T17:00:00Z").unwrap().with_timezone(&Utc)
    }

    /// The example config, with the `anthropic` provider's rests made distinct so the test can tell
    /// which one was used.
    fn cfg() -> ConfigSet {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
        let mut c = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("example config rejected: {e:?}"));
        let p = c.providers.provider.iter_mut().find(|p| p.name == "anthropic").expect("anthropic provider");
        p.rest_s = 900;
        p.limited_rest_s = 1800;
        assert_eq!((p.stall_rest_after, p.stall_window_s), (3, 600), "serde defaults");
        c
    }

    /// One finished session on MODEL that ended at `at` as `outcome`, as the engines record it.
    fn session(store: &Store, lane: &str, outcome: &Outcome, at: DateTime<Utc>) {
        let sid = store
            .start_session(&SessionRecord {
                id: 0,
                unit: "608".into(),
                lane: lane.into(),
                role: LaneRole::Fix,
                purpose: "implementation".into(),
                account: Some("work".into()),
                model: MODEL.into(),
                adapter: "claude".into(),
                started: at - Span::minutes(5),
                finished: None,
                state: "running".into(),
                rc: None,
                run_dir: None,
                cost_usd: None,
                input_tokens: None,
                output_tokens: None,
                pid: None,
                detail: String::new(),
            })
            .unwrap();
        store.finish_session(sid, state_name(outcome), None, at, None, None, None, &detail_of(outcome)).unwrap();
    }

    /// A session stalled at `at`: its row first, then the settlement (as `run_fix` orders them).
    /// `now` is the job's start, five minutes before the stall.
    fn stall(store: &Store, cfg: &ConfigSet, lane: &str, reason: StopReason, at: DateTime<Utc>) {
        let outcome = Outcome::Stalled { reason };
        session(store, lane, &outcome, at);
        let u = Uncounted { outcome: &outcome, model: MODEL, account: Some("work"), lane, unit: "608", source: "fix" };
        settle_uncounted(store, cfg, &u, at - Span::minutes(5)).unwrap();
    }

    fn model_rest(store: &Store) -> Option<Rest> {
        store.rests().unwrap().into_iter().find(|r| r.target == MODEL)
    }

    #[test]
    fn one_stall_rests_nothing() {
        let (store, cfg) = (Store::open_in_memory().unwrap(), cfg());
        stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0());
        assert_eq!(store.rests().unwrap(), Vec::new(), "neither the model nor the lane rests");
        stall(&store, &cfg, "fix-2", StopReason::FirstEventTimeout { secs: 240 }, t0() + Span::minutes(2));
        assert_eq!(store.rests().unwrap(), Vec::new(), "two stalls are below stall_rest_after (3)");
    }

    #[test]
    fn the_third_stall_within_the_window_rests_the_model_for_rest_s() {
        let (store, cfg) = (Store::open_in_memory().unwrap(), cfg());
        stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0());
        stall(&store, &cfg, "fix-2", StopReason::FirstEventTimeout { secs: 240 }, t0() + Span::minutes(4));
        assert!(model_rest(&store).is_none());
        let third = t0() + Span::minutes(9);
        stall(&store, &cfg, "fix-3", StopReason::FirstEventTimeout { secs: 240 }, third);
        let rest = model_rest(&store).expect("the model rests");
        assert_eq!(rest.until, third + Span::seconds(900), "rest_s from the last stall, not limited_rest_s: {rest:?}");
        assert!(rest.reason.contains("3 sessions on claude-sonnet-5-5 stalled within 600 s"), "{rest:?}");
        let events = store
            .events(&kads_store::EventFilter { kind: Some(EventKind::Rest), ..Default::default() })
            .unwrap();
        assert_eq!(events.len(), 1, "one rest event: {events:?}");
        assert!(!store.rests().unwrap().iter().any(|r| r.target.starts_with("lane:")), "no lane rests");
    }

    #[test]
    fn stalls_outside_the_window_do_not_count() {
        let (store, cfg) = (Store::open_in_memory().unwrap(), cfg());
        // The 2026-11-26 pattern: 17:29, 18:06 and 18:36, each its own isolated stall.
        stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0() + Span::minutes(29));
        stall(&store, &cfg, "fix-2", StopReason::FirstEventTimeout { secs: 240 }, t0() + Span::minutes(66));
        stall(&store, &cfg, "fix-3", StopReason::FirstEventTimeout { secs: 240 }, t0() + Span::minutes(96));
        assert!(model_rest(&store).is_none(), "{:?}", store.rests().unwrap());
        // Two of three inside the window are not enough either.
        stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0() + Span::minutes(105));
        assert!(model_rest(&store).is_none(), "{:?}", store.rests().unwrap());
    }

    #[test]
    fn other_sessions_and_other_models_do_not_count_as_stalls() {
        let (store, cfg) = (Store::open_in_memory().unwrap(), cfg());
        // A cap kill and a wall-clock timeout of the same model are not silence.
        session(&store, "fix-1", &Outcome::Killed { reason: StopReason::RequestCap { cap: 10 } }, t0());
        session(&store, "fix-1", &Outcome::Stalled { reason: StopReason::WallTimeout { secs: 10800 } }, t0());
        stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0() + Span::minutes(1));
        stall(&store, &cfg, "fix-2", StopReason::Quiet { secs: 1500 }, t0() + Span::minutes(2));
        assert!(model_rest(&store).is_none(), "{:?}", store.rests().unwrap());
    }

    #[test]
    fn stall_rest_after_comes_from_the_provider() {
        let mut cfg = cfg();
        let p = cfg.providers.provider.iter_mut().find(|p| p.name == "anthropic").unwrap();
        p.stall_rest_after = 0;
        let store = Store::open_in_memory().unwrap();
        for i in 0..4 {
            stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0() + Span::minutes(i));
        }
        assert!(model_rest(&store).is_none(), "0: stalls never rest the model");

        let p = cfg.providers.provider.iter_mut().find(|p| p.name == "anthropic").unwrap();
        p.stall_rest_after = 1;
        let store = Store::open_in_memory().unwrap();
        stall(&store, &cfg, "fix-1", StopReason::Quiet { secs: 1500 }, t0());
        assert_eq!(model_rest(&store).map(|r| r.until), Some(t0() + Span::seconds(900)), "1: every stall rests for rest_s");
    }

    #[test]
    fn a_usage_limit_still_rests_for_limited_rest_s_and_a_wall_timeout_as_before() {
        let (store, cfg) = (Store::open_in_memory().unwrap(), cfg());
        let limit = Outcome::Limit { reason: "You've hit your usage limit".into(), until: None, window: None };
        let u = Uncounted { outcome: &limit, model: MODEL, account: None, lane: "fix-1", unit: "608", source: "fix" };
        settle_uncounted(&store, &cfg, &u, t0()).unwrap();
        assert_eq!(model_rest(&store).map(|r| r.until), Some(t0() + Span::seconds(1800)), "limited_rest_s");

        let store = Store::open_in_memory().unwrap();
        let wall = Outcome::Stalled { reason: StopReason::WallTimeout { secs: 10800 } };
        let u = Uncounted { outcome: &wall, model: MODEL, account: Some("work"), lane: "fix-1", unit: "608", source: "fix" };
        settle_uncounted(&store, &cfg, &u, t0()).unwrap();
        assert_eq!(model_rest(&store).map(|r| r.until), Some(t0() + Span::seconds(1800)), "unchanged by D-175");
    }
}
