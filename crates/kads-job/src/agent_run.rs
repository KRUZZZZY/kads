//! The generic step runner (DESIGN-ROLES §3, D-34): one path for every role whose engine is
//! `generic`. A unit waiting at a step is claimed, its prompt is rendered from the role's files,
//! one session runs (or two, when the answer is invalid once), the answer is validated, applied by
//! the role's kind, recorded in the run's dossier, and routed by the pipeline.
//!
//! The caller picks the agent, the model and the account; this module only uses what it is given.
//! A decision model can never wedge a unit: invalid output ends in the role's declared fallback,
//! or in a failure or hold that the unit can see.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use kads_adapters::sandbox::{
    git_config_path, git_write_paths, scan_violations, wrap as wrap_sandbox, wrap_read_only_worktree, writes_worktree, SandboxCtx,
    Wrapper,
};
use kads_adapters::{write_mcp_config_relay, AccountSpec, AdapterError, Caps, CancelToken, DuetInput, Outcome, SessionRequest, SessionResult, Usage};
use kads_core::config::sandboxes::Sandbox;
use kads_core::config::{ConfigSet, OnInvalid, Role, RoleKind};
use kads_core::jsonschema;
use kads_core::model::{BlockKind, EventKind, LaneRole, StepState};
use kads_core::prompt::{append_adapter_parts, compose_detailed, render_composition_in};
use kads_core::records::{AccountBlock, EventRecord, SessionRecord, Unit};
use kads_dispatch::position::waits_for_children;
use kads_quota::resources::free_disk_gb;
use kads_store::token;
use kads_store::Store;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};

mod supervise;
pub use supervise::{supervise_case_key, supervise_cases, supervise_claim_key, supervise_closed_key, supervise_resume_key};

use crate::brief;
use crate::check_run;
use crate::checks::{self, failures, git, Negctl, SubmitInput};
use crate::decide;
use crate::dossier::{self, track_prompt_changes, RunWriter};
use crate::ledger::{self, Gate, LedgerKind};
use crate::pipeline::{self, Target};
use crate::scope_guard;
use crate::review::{self, BlockingEntry};
use crate::run::{
    branch_for, detail_of, ensure_worktree, fix_base, git_as, head, minutes_between, notes_of, porcelain, reload,
    set_data, settle_uncounted, state_name, with_note, worktree_path, SessionRunner, Uncounted,
};

/// Appended to the prompt when a review's rejection cites no founded evidence (once per unit).
const EVIDENCE_NOTE: &str = "Your rejection or rework cites no founded evidence. Rejections need file:line or \
exit-code evidence in each blocking entry. Answer again with the same JSON shape, citing evidence for every \
blocking entry, or accept.";

/// What `run_step` did. Every variant leaves the store consistent.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum StepOutcome {
    /// The unit was not waiting at the step (someone else has it, or it moved on).
    NotAvailable,
    /// The session did not count (limit, refusal, transient, cancel, identity). The unit is back
    /// at its step, waiting, as it was.
    NotAnAttempt { reason: String },
    /// The outcome was applied and the pipeline routed the unit to `to` (`step:state`).
    Routed { outcome: String, to: String },
    /// The unit is held at its step (fallback `hold`, or the worktree could not be made).
    Held { reason: String },
    /// The unit failed (driver error, invalid output with `on_invalid = fail`, or a failing fallback).
    Failed { reason: String },
}

/// Everything one generic step needs. `agent`, `model`, `account` and `caps` come from the caller,
/// who built the runner for them.
pub struct StepJob<'a> {
    pub cfg: &'a ConfigSet,
    pub store: &'a mut Store,
    pub runner: &'a dyn SessionRunner,
    pub runs_root: PathBuf,
    pub unit: String,
    pub step: String,
    pub lane: Option<String>,
    pub agent: String,
    pub model: String,
    pub account: Option<AccountSpec>,
    pub caps: Caps,
    pub now: DateTime<Utc>,
    pub cancel: CancelToken,
}

/// The role a step runs, when that role's engine is `generic` (the default). Classic steps use
/// built-in engines and return `None`.
pub fn generic_role<'a>(cfg: &'a ConfigSet, step: &str) -> Option<&'a Role> {
    if step.is_empty() {
        return None;
    }
    let def = cfg.step(step)?;
    let role = cfg.role(&def.role)?;
    (role.engine == "generic").then_some(role)
}

/// The target a step routes `key` to, when it declares that route.
fn step_def_route(cfg: &ConfigSet, step: &str, key: &str) -> Option<Target> {
    cfg.step(step)?.next.get(key).map(|text| pipeline::parse_target(text))
}

/// The agent a role runs for a unit on a lane (DESIGN-ROLES §2.3): see `kads_dispatch::select_agent`,
/// which the dispatch engine also calls to resolve a start's account (D-56).
pub use kads_dispatch::select::select_agent;

/// Run the generic step for `job.unit`. See the module comment for the order of events.
pub fn run_step(job: StepJob<'_>) -> Result<StepOutcome> {
    let StepJob { cfg, store, runner, runs_root, unit, step, lane, agent, model, account, caps, now, cancel } = job;
    // A check step is not a session: it runs inline through its own engine (DESIGN-ROLES §3).
    if cfg.step(&step).and_then(|s| cfg.role(&s.role)).is_some_and(|r| r.kind == RoleKind::Check) {
        return check_run::run_check(store, cfg, &runs_root, &unit, &step, now);
    }
    let role = generic_role(cfg, &step).ok_or_else(|| anyhow!("step '{step}' does not run on the generic engine"))?;
    // A supervise step's watchdog is its heartbeat: a session silent for that long is stopped (D-47).
    let caps = match role.supervise.as_ref() {
        Some(sup) if role.kind == RoleKind::Supervise => {
            let beat = u64::try_from(sup.heartbeat().num_seconds()).unwrap_or(0).max(1);
            Caps { quiet_s: beat, heartbeat_s: beat, ..caps }
        }
        _ => caps,
    };
    // Supervise runs as one read-only session until R7 (its outcome is read from the answer).
    // Human steps are not sessions and still bail here.
    if !matches!(
        role.kind,
        RoleKind::Scan | RoleKind::Decide | RoleKind::Work | RoleKind::Integrate | RoleKind::Review | RoleKind::Supervise
    ) {
        bail!("role '{}' of kind {:?} is not run as a session by the generic runner", role.name, role.kind);
    }

    // A fan-out parent waiting for its children (data.join) is not available: its step ran already
    // and its children carry the work (D-30). Running it again would emit its children twice.
    let prev = reload(store, &unit)?;
    if prev.step.as_deref() != Some(step.as_str()) || prev.state != Some(StepState::Waiting) || waits_for_children(&prev) {
        return Ok(StepOutcome::NotAvailable);
    }

    // Budgets: a work or integrate session is gated before anything is claimed (ledger::gate).
    if matches!(role.kind, RoleKind::Work | RoleKind::Integrate) {
        let integration = role.kind == RoleKind::Integrate;
        let held = match ledger::gate(&*store, &unit, &cfg.policy.budgets, integration, false)? {
            Gate::Run => None,
            Gate::Exhausted { reason } => Some(("exhausted".to_string(), reason)),
            // D-44: at the implementation checkpoint a step that declares `diagnose` routes there; any
            // other generic step holds, and the hold names the fix.
            Gate::Diagnostic { reason } => match step_def_route(cfg, &step, "diagnose") {
                Some(target) => {
                    store.append_event(
                        &EventRecord::new(EventKind::Supervisor, "agent", format!("{unit} at {step}: needs diagnostic: {reason}"))
                            .at(now)
                            .unit(unit.clone())
                            .data(json!({"step": step, "gate": "needs diagnostic", "detail": reason, "route": "diagnose"})),
                    )?;
                    let placed = pipeline::route_to(store, cfg, &unit, target, "needs diagnostic", now)?;
                    return Ok(StepOutcome::Routed { outcome: "diagnose".to_string(), to: format!("{}:{}", placed.step, placed.state.as_str()) });
                }
                None => {
                    let limit = cfg.policy.budgets.implementation_attempts_per_checkpoint;
                    let max = cfg.step(&step).and_then(|s| s.max_rounds).map_or_else(|| "unset".to_string(), |m| m.to_string());
                    Some((
                        format!(
                            "needs diagnostic: add a `diagnose` route to step {step} or raise [budgets] implementation_attempts_per_checkpoint (now {limit}) to at least the step's max_rounds ({max})"
                        ),
                        reason,
                    ))
                }
            },
            Gate::Blocked { reason } => Some(("blocked".to_string(), reason)),
        };
        if let Some((why, detail)) = held {
            store.append_event(
                &EventRecord::new(EventKind::Supervisor, "agent", format!("{unit} at {step}: {why}: {detail}"))
                    .at(now)
                    .unit(unit.clone())
                    .data(json!({"step": step, "gate": why, "detail": detail})),
            )?;
            pipeline::route_to(store, cfg, &unit, Target::Hold(why.clone()), &why, now)?;
            return Ok(StepOutcome::Held { reason: why });
        }
    }

    // The claim is one compare-and-set on the stored position: a second claim of the same
    // position loses and changes nothing.
    if !store.claim_position(&unit, &step, StepState::Waiting, StepState::Running, lane.as_deref(), now)? {
        return Ok(StepOutcome::NotAvailable);
    }
    let running = pipeline::derive_status(cfg, &step, StepState::Running);
    if reload(&*store, &unit)?.status != running {
        store.set_status(&unit, running, "claimed by agent runner", "agent", now)?;
    }

    // A unit a sibling's decision already decided goes on without a session.
    if role.kind == RoleKind::Decide && decide::is_decided(&prev) {
        let outcome = cfg.role_outcomes(role).into_iter().next().unwrap_or_else(|| "done".to_string());
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                "agent",
                format!("{unit} at {step}: already decided by {}; routed without a session", role.name),
            )
            .at(now)
            .unit(unit.clone())
            .data(json!({"step": step, "outcome": outcome})),
        )?;
        let placed = pipeline::advance(store, cfg, &unit, &outcome, now)?;
        if let Some(parent) = prev.parent.clone() {
            pipeline::check_join(store, cfg, &parent, now)?;
        }
        return Ok(StepOutcome::Routed { outcome, to: format!("{}:{}", placed.step, placed.state.as_str()) });
    }

    let ctx = Ctx {
        cfg,
        runner,
        runs_root,
        unit: unit.clone(),
        step: step.clone(),
        lane,
        agent,
        model,
        account,
        caps,
        now,
        cancel,
    };
    match attempt(store, &ctx, role) {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            // Infrastructure failure: back to waiting at the step, if nothing else has moved it.
            let still_running = reload(&*store, &ctx.unit).map(|u| u.state == Some(StepState::Running)).unwrap_or(false);
            if still_running {
                let _ = pipeline::place_at(
                    store,
                    cfg,
                    &ctx.unit,
                    &ctx.step,
                    StepState::Waiting,
                    None,
                    &format!("step failed: {e:#}"),
                    now,
                );
            }
            // D-162: a machine failure also pauses new starts for a while, with one notice.
            if let Some(cause) = crate::infra::classify(&format!("{e:#}")) {
                let _ = crate::infra::hold(&*store, cause, &ctx.unit, &format!("{e:#}"), now);
            }
            Err(e)
        }
    }
}

/// Everything except the claim, which `run_step` has done.
struct Ctx<'a> {
    cfg: &'a ConfigSet,
    runner: &'a dyn SessionRunner,
    runs_root: PathBuf,
    unit: String,
    step: String,
    lane: Option<String>,
    agent: String,
    model: String,
    account: Option<AccountSpec>,
    caps: Caps,
    now: DateTime<Utc>,
    cancel: CancelToken,
}

/// One session to run: its directory, prompt, working directory and what it may write.
struct Turn<'a> {
    prompt: &'a str,
    cwd: &'a Path,
    write: bool,
    resume: Option<String>,
    run_dir: &'a Path,
    run_id: i64,
    kind: LedgerKind,
    session_group: String,
    /// The sandbox wrapper of this attempt, when the agent has a profile.
    sandbox: Option<&'a Wrapper>,
    /// What a duet runner needs for this attempt (D-61); other runners ignore it.
    duet: Option<&'a DuetInput>,
}

/// How one session ended, from the runner's point of view.
enum Ran {
    /// The runner returned a result; `state` is its name (`done`, `limit`, `cancelled`, ...).
    Session { result: Box<SessionResult>, state: &'static str },
    /// The account's identity did not match before anything was spent.
    Identity { reason: String },
    /// The session could not run.
    Driver { reason: String },
}

/// The outcome the step will apply, or the reason it cannot be determined.
enum Settled {
    /// An outcome to apply, with the output that produced it (absent for a fallback) and, for
    /// `route:<x>` fallbacks, the route the fallback named.
    Apply { outcome: String, output: Option<Value>, fallback_route: Option<String> },
    /// The step ends here with this result (held or failed).
    Stop(StepOutcome),
}

/// A worktree this run made for itself (sandbox modes `fresh` and `detached`). It is removed when the
/// attempt ends, if it is safe to (see [`release_worktree`]).
struct Lease {
    path: PathBuf,
    run_id: i64,
    unit: String,
}

fn attempt(store: &mut Store, ctx: &Ctx, role: &Role) -> Result<StepOutcome> {
    let mut lease = None;
    let outcome = attempt_in(store, ctx, role, &mut lease);
    if let Some(l) = lease {
        let repo = brief::repo_path(ctx.cfg);
        let detail = match release_worktree(&*store, &repo, &l.path, l.run_id) {
            Ok(text) => text,
            Err(e) => format!("kept {}: {e:#}", l.path.display()),
        };
        let _ = store.append_event(
            &EventRecord::new(EventKind::Supervisor, "agent", format!("{}: sandbox worktree {detail}", l.unit))
                .at(ctx.now)
                .unit(l.unit.clone())
                .data(json!({"step": ctx.step, "worktree": l.path.display().to_string(), "detail": detail})),
        );
    }
    outcome
}

fn attempt_in(store: &mut Store, ctx: &Ctx, role: &Role, lease: &mut Option<Lease>) -> Result<StepOutcome> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit.as_str();
    let step = ctx.step.as_str();
    let mut unit = reload(&*store, unit_id)?;
    let attempt_no = dossier::step_round(&unit, step);
    let pipeline_name = unit.pipeline.clone().unwrap_or_default();
    let writes = matches!(role.kind, RoleKind::Work | RoleKind::Integrate);
    let lane_role = if role.kind == RoleKind::Review { LaneRole::Review } else { LaneRole::Fix };
    let mut writer = RunWriter::start(
        &*store,
        &ctx.runs_root,
        &unit,
        &pipeline_name,
        step,
        &role.name,
        &ctx.agent,
        ctx.lane.as_deref(),
        attempt_no,
        None,
        None,
        now,
    )?;

    // The working copy. Without a sandbox profile, or with mode `reuse`, it is the unit's worktree for
    // kinds that change the repo, the repo itself otherwise. Mode `fresh` and `detached` make a
    // worktree for this run alone (removed afterwards); mode `none` runs in the run directory.
    let repo = brief::repo_path(cfg);
    let base = fix_base(cfg, &*store);
    let profile = sandbox_profile(cfg, &ctx.agent);
    let mode = profile.map_or("reuse", |p| p.worktree.mode.as_str());
    let unit_branch = unit.branch.clone().unwrap_or_else(|| branch_for(cfg, &unit));
    let mut wt = repo.clone();
    let mut head0 = String::new();
    let mut has_tree = false;
    let mut notes = notes_of(&unit);
    match mode {
        "none" => wt = writer.dir.clone(),
        "fresh" | "detached" => {
            let branch = match profile {
                Some(p) if !p.worktree.branch.trim().is_empty() => p.worktree.branch.replace("{unit.branch}", &unit_branch),
                _ => unit_branch.clone(),
            };
            let path = worktree_path(cfg, &repo, &format!("{unit_id}-r{}", writer.run_id));
            if let Some(reason) = disk_floor_reason(cfg) {
                return hold_at_worktree(store, ctx, &mut writer, reason);
            }
            if path.exists() {
                let reason = format!("worktree {} already exists; not reusing a path KADS did not make for this run", path.display());
                return hold_at_worktree(store, ctx, &mut writer, reason);
            }
            let made = if mode == "fresh" {
                ensure_worktree(&repo, &path, &branch, &base).map(|_| ())
            } else {
                add_detached(&repo, &path, &base)
            };
            if let Err(e) = made {
                return hold_at_worktree(store, ctx, &mut writer, format!("worktree failed: {e:#}"));
            }
            store.kv_set(&worktree_key(&path), &writer.run_id.to_string(), now)?;
            *lease = Some(Lease { path: path.clone(), run_id: writer.run_id, unit: unit_id.to_string() });
            if mode == "fresh" && writes {
                notes = match prepare_tree(&writer.dir, &path, &base, notes) {
                    Ok(n) => n,
                    Err(e) if format!("{e:#}").contains(checks::LEFTOVER_STUCK) => {
                        return hold_at_worktree(store, ctx, &mut writer, format!("{e:#}"));
                    }
                    Err(e) => return Err(e),
                };
            }
            head0 = head(&path)?;
            wt = path;
            has_tree = true;
        }
        _ if !writes && role.kind == RoleKind::Supervise && profile.is_some_and(writes_worktree) => {
            // stream/train: a supervise session (Sol) whose profile writes a worktree works in the
            // private repair checkout the hand-off made for its incident, never in the train worktree.
            // With no checkout (`[repair]` off) its worktree is its own run directory: it can read the
            // repository and report, and has nothing of the product to write to.
            match supervisor_tree(cfg, &unit) {
                Some(path) => {
                    head0 = head(&path)?;
                    wt = path;
                }
                None => wt = writer.dir.clone(),
            }
            has_tree = true;
        }
        _ => {
            if writes {
                let path = worktree_path(cfg, &repo, unit_id);
                let made = match ensure_worktree(&repo, &path, &unit_branch, &base) {
                    Ok(r) => Ok(r),
                    Err(_) => ensure_worktree(&repo, &path, &unit_branch, &base),
                };
                match made {
                    Ok(Some(r)) => crate::infra::record_recovered(&*store, unit_id, &r, now)?,
                    Ok(None) => {}
                    Err(e) => return hold_at_worktree(store, ctx, &mut writer, format!("worktree failed: {e:#}")),
                }
                crate::infra::clear_stale_index_lock(&*store, unit_id, &path, now)?;
                notes = match prepare_tree(&writer.dir, &path, &base, notes) {
                    Ok(n) => n,
                    Err(e) if format!("{e:#}").contains(checks::LEFTOVER_STUCK) => {
                        return hold_at_worktree(store, ctx, &mut writer, format!("{e:#}"));
                    }
                    Err(e) => return Err(e),
                };
                head0 = head(&path)?;
                wt = path;
                has_tree = true;
            }
        }
    }

    // The sandbox wraps every session of this attempt. A profile that cannot be applied holds the unit
    // before anything is spent.
    // D-42: a commit from a writable linked worktree under bwrap needs the worktree's git paths; the
    // session's MCP server needs the kads binary, which is bound read-only for the adapters that take an
    // MCP config.
    let runner_name = ctx.runner.name();
    let mut git_write = match profile {
        Some(p) if has_tree && p.backend == "bwrap" && writes_worktree(p) => git_write_paths(&wt),
        _ => Vec::new(),
    };
    // D-156: one supervise session handles every hand-off of its train, and each hand-off has its own
    // repair checkout under `[repair] trees_dir`; a session working in one of them may write them all
    // (only supervisor checkouts live there).
    if role.kind == RoleKind::Supervise && !git_write.is_empty() {
        if let Some(trees) = repair_trees_root(cfg).filter(|root| wt.starts_with(root)) {
            git_write.push(trees);
        }
    }
    // R6b: with the git paths bound, the repository's own config is visible too (read-only).
    let git_config = if git_write.is_empty() { None } else { git_config_path(&wt) };
    let mut extra_ro: Vec<PathBuf> = if MCP_ADAPTERS.contains(&runner_name.as_str()) {
        kads_bin_path().ok().into_iter().collect()
    } else {
        Vec::new()
    };
    extra_ro.extend(git_config);
    let sandbox_ctx = SandboxCtx {
        worktree: has_tree.then(|| wt.clone()),
        run_dir: writer.dir.clone(),
        tmp: writer.dir.join("tmp"),
        repo_root: repo.clone(),
        instance: cfg.dir.clone(),
        account_dirs: ctx.account.iter().map(|a| a.config_dir.clone()).collect(),
        unit_branch: unit_branch.clone(),
        adapter: runner_name,
        unsandboxed: cfg.agent(&ctx.agent).is_some_and(|a| a.unsandboxed),
        git_write,
        extra_ro,
    };
    let wrapper: Option<Wrapper> = match profile {
        Some(p) => match wrap_sandbox(p, &sandbox_ctx) {
            Ok(w) => Some(w),
            Err(e) => return hold_at_worktree(store, ctx, &mut writer, format!("sandbox: {e}")),
        },
        None => None,
    };
    // D-61: a duet's lead turns bind the worktree read-only when its worker turns bind it writable.
    let lead_prefix: Option<Vec<String>> = match profile {
        Some(p) if has_tree && p.backend == "bwrap" && writes_worktree(p) => match wrap_read_only_worktree(p, &sandbox_ctx) {
            Ok(w) => Some(w.prefix),
            Err(e) => return hold_at_worktree(store, ctx, &mut writer, format!("sandbox: {e}")),
        },
        _ => None,
    };
    if let (Some(p), Some(w)) = (profile, &wrapper) {
        writer.set(
            "sandbox",
            json!({
                "profile": p.name,
                "backend": p.backend,
                "net": p.net,
                "worktree": {"mode": mode, "path": has_tree.then(|| wt.display().to_string())},
                "notes": w.notes,
                "prefix_hash": dossier::sha256_hex(w.prefix.join("\0").as_bytes()),
                "violations": [],
            }),
        )?;
    }

    // The prompt: exactly what `kads prompt render` shows for this unit and step.
    let prompt_ctx = dossier::prompt_context(&*store, cfg, &unit, &role.name, step, &ctx.agent)?;
    let mut composition = compose_detailed(cfg, &ctx.agent, &role.name, Some(step), unit_id).map_err(|e| anyhow!(e))?;
    // D-61: the role's prompt files for this session's adapter come after its own prompt.
    append_adapter_parts(cfg, role, &ctx.runner.name(), &mut composition).map_err(|e| anyhow!(e))?;
    let rendered = render_composition_in(&composition, &prompt_ctx, Some(&cfg.dir)).map_err(|e| anyhow!(e))?;
    let duet = DuetInput { prompt_context: Box::new(prompt_ctx.clone()), lead_sandbox_prefix: lead_prefix };
    track_prompt_changes(&*store, &composition.parts, now)?;
    writer.write_prompt(&rendered)?;
    // A supervise step runs its sessions as child runs of this one (see `supervise`).
    if let (RoleKind::Supervise, Some(sup)) = (role.kind, role.supervise.as_ref()) {
        // D-156: a later hand-off of the same train is rendered with the same prompt, its brief data in
        // place of the unit's.
        let render_case = |store: &Store, data: &Value| -> Result<String> {
            let mut case_unit = unit.clone();
            case_unit.data = data.clone();
            let case_ctx = dossier::prompt_context(store, cfg, &case_unit, &role.name, step, &ctx.agent)?;
            Ok(render_composition_in(&composition, &case_ctx, Some(&cfg.dir)).map_err(|e| anyhow!(e))?.text)
        };
        return supervise::run_supervised(store, ctx, role, sup, &mut writer, &wt, wrapper.as_ref(), &rendered, &render_case);
    }

    let base_prompt = rendered.text.clone();
    let prompt_sha = rendered.sha256.clone();
    let mut prompt = base_prompt.clone();
    let mut resume: Option<String> = None;
    let mut schema_retried = false;
    let ledger_kind = match role.kind {
        RoleKind::Work | RoleKind::Integrate => LedgerKind::Implementation,
        RoleKind::Review => LedgerKind::Review,
        _ => LedgerKind::Agent,
    };
    let evidence_rule = Regex::new(&cfg.policy.review.evidence_regex).map_err(|e| anyhow!("review evidence_regex: {e}"))?;
    // A decide step decides about the children of its owner (DESIGN-ROLES §5).
    let owner = if role.kind == RoleKind::Decide { Some(decide::owner_of(&*store, &unit)?) } else { None };

    // Session loop: one session, plus at most one retry for invalid output and one for an
    // unfounded review rejection.
    let (mut outcome, output, fallback_route) = loop {
        let turn = Turn {
            prompt: &prompt,
            cwd: &wt,
            write: writes,
            resume: resume.clone(),
            run_dir: &writer.dir,
            run_id: writer.run_id,
            kind: ledger_kind,
            session_group: format!("{step}:{}", writer.run_id),
            sandbox: wrapper.as_ref(),
            duet: Some(&duet),
        };
        let session_log = writer.dir.join("session.log");
        let log_offset = fs::metadata(&session_log).map(|m| m.len()).unwrap_or(0);
        let ran = run_turn(store, ctx, lane_role, &turn)?;
        let (result, state) = match ran {
            Ran::Session { result, state } => (result, state),
            Ran::Identity { reason } => {
                writer.finish(&*store, "identity", Some("identity"), now)?;
                pipeline::place_at(store, cfg, unit_id, step, StepState::Waiting, None, &reason, now)?;
                return Ok(StepOutcome::NotAnAttempt { reason: "identity".to_string() });
            }
            Ran::Driver { reason } => {
                writer.finish(&*store, "driver-error", Some("driver-error"), now)?;
                pipeline::route_to(store, cfg, unit_id, Target::Fail, &reason, now)?;
                return Ok(StepOutcome::Failed { reason });
            }
        };
        add_usage(&mut writer, ctx, &result.usage)?;
        if result.log_path.exists() {
            writer.link_session_log(&result.log_path)?;
        }
        if wrapper.is_some() {
            record_violations(&mut writer, &session_log, log_offset)?;
        }
        if !result.outcome.counts_as_attempt() {
            writer.finish(&*store, state, Some(state), now)?;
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

        let commits = if has_tree { commits_since(&wt, &head0)? } else { 0 };
        let raw = result.text.clone();
        let output = answer_of(&*store, writer.run_id, &raw)?;
        let latency_ms = u64::try_from((result.finished - result.started).num_milliseconds()).ok();
        let cost = Some(result.usage.cost_usd);
        // Findings the scan submitted over MCP count as found, even when its answer lists none.
        let submitted = match scan_channel(role) {
            Some(channel) => pipeline::submitted_records(&*store, unit_id, channel, writer.run_id)?.len(),
            None => 0,
        };
        // A decide answer must also pass the semantic rules against its scope (DESIGN-ROLES §5.2).
        let verdict = check_output(cfg, role, output.as_ref(), commits, submitted).and_then(|outcome| match (&owner, output.as_ref()) {
            (Some(owner), Some(out)) => decide::check_decision(&*store, cfg, owner, role, out).map(|()| outcome),
            _ => Ok(outcome),
        });
        match verdict {
            Ok(outcome) => {
                if let (Some(owner), Some(out)) = (owner.as_ref(), output.as_ref()) {
                    let applied = decide::apply_decision(
                        store,
                        cfg,
                        owner,
                        role,
                        out,
                        Some(writer.run_id),
                        &ctx.model,
                        Some(prompt_sha.as_str()),
                        latency_ms,
                        cost,
                        now,
                    )
                    .map_err(|e| anyhow!("decision apply: {e}"))?;
                    record_decision(&mut writer, applied.decision_id, true, false)?;
                    break (outcome, output, None);
                }
                // An unfounded rejection: retry once with the evidence rule, then accept with notes.
                // The flag is per round, so a later round of the same review starts fresh.
                if role.kind == RoleKind::Review && role.evidence && matches!(outcome.as_str(), "reject" | "rework") {
                    if let Some(out) = output.as_ref() {
                        let entries = blocking_entries(out);
                        if review::founded(&entries, &evidence_rule).valid.is_empty() {
                            let round_key = format!("{step}:{attempt_no}");
                            if !review_flag_seen(&unit, &round_key) {
                                set_review_flag(&mut unit, &round_key);
                                store.upsert_unit(&unit)?;
                                prompt = format!("{base_prompt}\n\n{EVIDENCE_NOTE}");
                                resume = result.session_id.clone();
                                continue;
                            }
                            let reasons = entries.iter().map(|e| e.what.trim().to_string()).collect::<Vec<_>>().join("; ");
                            notes = with_note(notes, &format!("accepted without evidence: {reasons}"));
                            break ("accept".to_string(), output.clone(), None);
                        }
                    }
                }
                break (outcome, output, None);
            }
            Err(errs) => {
                writer.write_invalid_output(&raw, &errs)?;
                if !schema_retried && role.on_invalid == OnInvalid::RetryOnce {
                    schema_retried = true;
                    prompt = format!(
                        "{base_prompt}\n\nYour previous answer failed validation: {}; answer again with valid JSON.",
                        errs.join("; ")
                    );
                    resume = result.session_id.clone();
                    continue;
                }
                // A decide role's fallback is the decision model's own (DESIGN-ROLES §5.3).
                if let Some(owner) = owner.as_ref() {
                    let outcome = decide::apply_fallback(
                        store,
                        cfg,
                        owner,
                        role,
                        &raw,
                        &errs,
                        Some(writer.run_id),
                        &ctx.model,
                        Some(prompt_sha.as_str()),
                        now,
                    )?;
                    let id = decide::last_decision_id(&*store, &owner.id)?;
                    record_decision(&mut writer, id, false, true)?;
                    if let Some(reason) = outcome.strip_prefix("hold:") {
                        let reason = reason.to_string();
                        pipeline::route_to(store, cfg, unit_id, Target::Hold(reason.clone()), &reason, now)?;
                        writer.finish(&*store, "held", Some("held"), now)?;
                        return Ok(StepOutcome::Held { reason });
                    }
                    break (outcome, None, None);
                }
                match apply_fallback(store, ctx, &mut writer, role, &errs)? {
                    Settled::Apply { outcome, output, fallback_route } => {
                        break (outcome, output, fallback_route);
                    }
                    Settled::Stop(stop) => return Ok(stop),
                }
            }
        }
    };

    // A decision writes the units it changes, this one possibly among them: take the stored copy
    // before the final writes below.
    if role.kind == RoleKind::Decide {
        unit = reload(&*store, unit_id)?;
    }

    // Work and integrate: the submit and negative-control checks decide a passing session.
    if writes && outcome == "pass" && !role.checks.is_empty() {
        let mut lines = Vec::new();
        if role.checks.iter().any(|c| c == "internal:submit_check") {
            let items = checks::submit_check(&SubmitInput {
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
                run_dir: &writer.dir,
                timeout: std::time::Duration::from_secs(cfg.repo.negctl.timeout_s),
                scope: scope_guard::scope_for(&cfg.repo.scope_guard, unit.kind, &unit.data),
            });
            lines.extend(failures(&items).iter().map(|i| format!("- {}: {}", i.label, i.detail)));
        }
        if role.checks.iter().any(|c| c == "internal:negctl") && !cfg.repo.negctl.test_command.trim().is_empty() {
            let res = checks::negctl(&wt, &base, &cfg.repo.negctl, &writer.dir);
            writer.set("negctl", serde_json::to_value(&res)?)?;
            if let Negctl::NotProven { detail } = &res.verdict {
                lines.push(format!("- negctl: {detail}"));
            }
        }
        if !lines.is_empty() {
            outcome = "fail".to_string();
            notes = lines.join("\n");
        }
    }

    // Work and integrate: the diff the step made, for the dossier.
    if has_tree {
        let range = format!("{base}..HEAD");
        let patch = git(&wt, &["diff", range.as_str()]).unwrap_or_default();
        writer.write_diff(&patch)?;
    }

    // Apply the output by the role's kind and where it goes. Children are created before the
    // unit is saved, so the advance below sees both.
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
    // A scan's findings become children once. Findings the session submitted over MCP already sit in
    // the channel: they become the children, and the answer's copy of them is not emitted again.
    // Without MCP submissions the answer's findings are emitted, as before (D-30).
    if let Some(channel) = scan_channel(role) {
        let children = if pipeline::submitted_records(&*store, unit_id, channel, writer.run_id)?.is_empty() {
            let records = channel_records(role, output.as_ref());
            if records.is_empty() {
                Vec::new()
            } else {
                pipeline::emit_children(store, cfg, unit_id, channel, &records, now)?
            }
        } else {
            pipeline::adopt_channel_records(store, cfg, unit_id, channel, writer.run_id, now)?
        };
        // D-89: every finding passes intake (dedupe, rank) before it moves on. When intake keeps none
        // of them the scan found nothing new: it takes its `empty` route when the step has one.
        let queued = crate::intake::admit_children(&*store, cfg, unit_id, &children, now)?;
        if !children.is_empty() && queued == 0 && cfg.step(step).is_some_and(|s| s.next.contains_key("empty")) {
            outcome = "empty".to_string();
        }
    }
    // Decide roles applied their decision above (decide.rs); the output is kept in the dossier.
    if let Some(route) = fallback_route.as_deref() {
        set_data(&mut unit, "fallback_route", json!(route));
    }
    if !notes.is_empty() {
        set_data(&mut unit, "notes", json!(notes));
    }
    if let Some(out) = output.as_ref() {
        writer.write_output(out)?;
    }
    store.upsert_unit(&unit)?;
    writer.finish(&*store, "done", Some(&outcome), now)?;

    // A decision that merged this unit into a sibling has already dropped it: nothing to route.
    if unit.state == Some(StepState::Dropped) {
        if let Some(parent) = unit.parent.clone() {
            pipeline::check_join(store, cfg, &parent, now)?;
        }
        return Ok(StepOutcome::Routed { outcome, to: format!("{step}:dropped") });
    }

    let placed = pipeline::advance(store, cfg, unit_id, &outcome, now)?;
    if let Some(parent) = unit.parent.clone() {
        pipeline::check_join(store, cfg, &parent, now)?;
    }
    Ok(StepOutcome::Routed { outcome, to: format!("{}:{}", placed.step, placed.state.as_str()) })
}

/// Apply the role's fallback after the output stayed invalid (DESIGN-ROLES §5.3). Records an event
/// and a dossier entry; returns the outcome to route by, or the stop result.
fn apply_fallback(store: &mut Store, ctx: &Ctx, writer: &mut RunWriter, role: &Role, errs: &[String]) -> Result<Settled> {
    let cfg = ctx.cfg;
    let now = ctx.now;
    let unit_id = ctx.unit.as_str();
    let fb = role.fallback.trim().to_string();
    let reason = format!("output invalid: {}", errs.join("; "));
    if fb.is_empty() {
        return Ok(Settled::Stop(match role.on_invalid {
            OnInvalid::Hold => {
                pipeline::route_to(store, cfg, unit_id, Target::Hold(reason.clone()), &reason, now)?;
                writer.finish(&*store, "held", Some("held"), now)?;
                StepOutcome::Held { reason }
            }
            _ => {
                pipeline::route_to(store, cfg, unit_id, Target::Fail, &reason, now)?;
                writer.finish(&*store, "failed", Some("failed"), now)?;
                StepOutcome::Failed { reason }
            }
        }));
    }

    writer.set("fallback", json!({"applied": fb, "errors": errs, "summary": "fallback applied"}))?;
    store.append_event(
        &EventRecord::new(
            EventKind::Supervisor,
            "agent",
            format!("{unit_id}: fallback '{fb}' applied at {} ({})", ctx.step, errs.join("; ")),
        )
        .at(now)
        .unit(unit_id)
        .data(json!({"step": ctx.step, "fallback": fb, "errors": errs})),
    )?;

    if fb == "keep" {
        let outcome = cfg.role_outcomes(role).into_iter().next().unwrap_or_else(|| "fail".to_string());
        return Ok(Settled::Apply { outcome, output: None, fallback_route: None });
    }
    if fb.starts_with("hold") {
        let why = fb.strip_prefix("hold:").unwrap_or("fallback").to_string();
        pipeline::route_to(store, cfg, unit_id, Target::Hold(why.clone()), &why, now)?;
        writer.finish(&*store, "held", Some("held"), now)?;
        return Ok(Settled::Stop(StepOutcome::Held { reason: why }));
    }
    if let Some(route) = fb.strip_prefix("route:") {
        return Ok(Settled::Apply {
            outcome: "done".to_string(),
            output: None,
            fallback_route: Some(route.to_string()),
        });
    }
    Ok(Settled::Apply { outcome: fb, output: None, fallback_route: None })
}

/// The run state of a generic step's session. A stalled session is `stalled`, not `killed`: it is
/// not an attempt (`counts_as_attempt` is false) and the analytics count it apart from cap kills.
/// The classic engines keep `state_name`, whose `killed` their metrics read.
fn generic_state(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Stalled { .. } => "stalled",
        other => state_name(other),
    }
}

/// Run one session: the session row, the ledger row, the events, and the runner's result. A
/// session that does not count is settled here (limit, rest or block) and reported as such.
fn run_turn(store: &mut Store, ctx: &Ctx, lane_role: LaneRole, turn: &Turn) -> Result<Ran> {
    let now = ctx.now;
    let unit_id = ctx.unit.as_str();
    let lane = ctx.lane.clone().unwrap_or_default();
    let account_name = ctx.account.as_ref().map(|a| a.name.clone());
    let run_dir_text = turn.run_dir.display().to_string();
    // The session's MCP token and config come first: a config that cannot be written stops the
    // session before anything is spent.
    let mcp = issue_session(&*store, ctx, turn)?;
    let lid = ledger::start(&*store, unit_id, turn.kind, &ctx.model, &run_dir_text, &turn.session_group, now)?;
    let sid = store.start_session(&SessionRecord {
        id: 0,
        unit: unit_id.to_string(),
        lane: lane.clone(),
        role: lane_role,
        purpose: ctx.step.clone(),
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
        "agent",
        format!("{lane} started {} on {unit_id} ({})", ctx.model, ctx.step),
    )
    .at(now)
    .unit(unit_id)
    .data(json!({"session": sid, "model": ctx.model, "step": ctx.step, "agent": ctx.agent, "mcp": mcp.describe()}));
    if !lane.is_empty() {
        start_event = start_event.lane(lane.as_str());
    }
    if let Some(name) = &account_name {
        start_event = start_event.account(name.as_str());
    }
    store.append_event(&start_event)?;

    let request = |resume: Option<String>| SessionRequest {
        unit: unit_id.to_string(),
        lane: lane.clone(),
        role: lane_role,
        purpose: ctx.step.clone(),
        model: ctx.model.clone(),
        effort: None,
        prompt: turn.prompt.to_string(),
        cwd: turn.cwd.to_path_buf(),
        run_dir: turn.run_dir.to_path_buf(),
        write: turn.write,
        resume,
        account: ctx.account.clone(),
        caps: ctx.caps.clone(),
        env: mcp.env.clone(),
        command: Vec::new(),
        tools: None,
        extra_args: mcp.args.clone(),
        sandbox_prefix: turn.sandbox.map(|w| w.prefix.clone()).unwrap_or_default(),
        env_allow: turn.sandbox.and_then(|w| w.env_allow.clone()),
        duet: turn.duet.cloned(),
    };
    let called = match ctx.runner.run(&request(turn.resume.clone()), &ctx.cancel) {
        Err(AdapterError::NotResumable) if turn.resume.is_some() => ctx.runner.run(&request(None), &ctx.cancel),
        other => other,
    };
    // The session is over: its token stops working whatever the session ended with.
    token::revoke(&*store, &mcp.token)?;
    let result = match called {
        Ok(result) => result,
        Err(AdapterError::AccountMismatch(msg)) => {
            if let Some(acc) = &ctx.account {
                store.set_block(&AccountBlock {
                    account: acc.name.clone(),
                    kind: BlockKind::Identity,
                    window: None,
                    until: None,
                    reason: msg.clone(),
                    source: "agent".to_string(),
                    set_at: now,
                })?;
            }
            ledger::finish(&*store, lid, None, true, json!({"outcome": "identity"}))?;
            store.finish_session(sid, "driver-error", None, now, None, None, None, &msg)?;
            return Ok(Ran::Identity { reason: msg });
        }
        Err(e) => {
            let reason = e.to_string();
            ledger::finish(&*store, lid, None, true, json!({"outcome": "driver-error"}))?;
            store.finish_session(sid, "driver-error", None, now, None, None, None, &reason)?;
            return Ok(Ran::Driver { reason });
        }
    };

    let minutes = minutes_between(result.started, result.finished);
    let state = generic_state(&result.outcome);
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
        &EventRecord::new(EventKind::SessionEnd, "agent", format!("{lane} session {sid} ended: {state}"))
            .at(result.finished)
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

    // D-158: a solo driver's delegates (the train supervisor's Terra workers) get their own session
    // rows, with their tokens, and a limit one hit rests its model, as in a fix session (D-127).
    if let Some(report) = crate::solo::read_report(turn.run_dir) {
        crate::run::record_subagents(&*store, ctx.cfg, &report, &lane, unit_id, &run_dir_text, &result, sid, account_name.as_deref(), LaneRole::Fix)?;
    }
    if let Outcome::DriverError { reason } = &result.outcome {
        ledger::finish(&*store, lid, None, true, json!({"outcome": "driver-error"}))?;
        return Ok(Ran::Driver { reason: reason.clone() });
    }
    let counted = result.outcome.counts_as_attempt();
    ledger::finish(&*store, lid, Some(minutes), !counted, json!({"outcome": state}))?;
    Ok(Ran::Session { result: Box::new(result), state })
}

/// What a session needs to reach KADS over MCP: its single-run token, the environment that carries
/// it, and the MCP config files written into the run directory.
struct SessionMcp {
    token: String,
    env: BTreeMap<String, String>,
    config_files: Vec<String>,
    /// Arguments the CLI's MCP config asks for. They reach the CLI as `SessionRequest::extra_args`.
    args: Vec<String>,
    /// The session's socket server (D-155), alive while this value is.
    server: Option<SocketServer>,
}

impl SessionMcp {
    fn describe(&self) -> Value {
        json!({"config_files": self.config_files, "args": self.args, "relay": self.server.as_ref().map(|s| s.socket.display().to_string())})
    }
}

/// The `[[sandbox]]` profile an agent names, if any.
/// The repair checkout a supervise unit's hand-off made (`data.repair_worktree`), when it is an
/// existing directory under `[repair] trees_dir`. Anything else is refused, so a unit's data can never
/// point a session at another tree (stream/train).
fn supervisor_tree(cfg: &ConfigSet, unit: &Unit) -> Option<PathBuf> {
    let text = unit.data.get("repair_worktree").and_then(Value::as_str)?.trim();
    let trees = cfg.repo.repair.trees_dir.trim();
    if text.is_empty() || trees.is_empty() {
        return None;
    }
    let path = std::fs::canonicalize(text).ok()?;
    let root = std::fs::canonicalize(trees).ok()?;
    (path.starts_with(&root) && path != root && path.is_dir()).then_some(path)
}

/// `[repair] trees_dir`, resolved, when it is set and exists.
fn repair_trees_root(cfg: &ConfigSet) -> Option<PathBuf> {
    let trees = cfg.repo.repair.trees_dir.trim();
    (!trees.is_empty()).then(|| std::fs::canonicalize(trees).ok()).flatten()
}

fn sandbox_profile<'a>(cfg: &'a ConfigSet, agent: &str) -> Option<&'a Sandbox> {
    let name = cfg.agent(agent)?.sandbox.as_deref()?;
    cfg.sandbox(name)
}

/// The key under which KADS records a worktree it made for a run.
fn worktree_key(path: &Path) -> String {
    format!("sandbox.worktree.{}", path.display())
}

/// Why a new worktree must not be made now: the free space at `repo.resources.disk_path` (the
/// repository when unset, as the live status reads it) is below the disk floor, or cannot be read,
/// or (btrfs, D-163) its metadata headroom or unallocated space is below its floor.
/// `None` when it may be made.
fn disk_floor_reason(cfg: &ConfigSet) -> Option<String> {
    let floor = cfg.repo.resources.disk_floor_gb;
    let configured = cfg.repo.resources.disk_path.trim();
    let root = if configured.is_empty() { brief::repo_path(cfg) } else { PathBuf::from(configured) };
    // The nearest existing ancestor: the root may not exist yet.
    let dir = root.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/"));
    // D-163: on btrfs, metadata headroom or unallocated space under its floor holds the unit too.
    if let Some(reason) = kads_quota::resources::btrfs_space(dir).and_then(|s| kads_quota::resources::btrfs::floor_reason(&s, &cfg.repo.resources)) {
        return Some(reason);
    }
    match free_disk_gb(dir) {
        Some(free) if free >= floor => None,
        Some(free) => Some(format!("disk floor: {free:.1} GB free at {}, floor {floor} GB", dir.display())),
        None => Some(format!("disk floor: free space at {} is unknown", dir.display())),
    }
}

/// A detached worktree at `start`. It never touches a branch.
fn add_detached(repo: &Path, path: &Path, start: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = path.to_string_lossy().into_owned();
    git(repo, &["worktree", "add", "--detach", text.as_str(), start])?;
    Ok(())
}

/// Merge the fix base into a worktree before a writing step, and stash what the last run left.
fn prepare_tree(run_dir: &Path, path: &Path, base: &str, notes: String) -> Result<String> {
    let mut notes = notes;
    if git_as(path, &["merge", "--no-edit", base]).is_err() {
        let _ = git(path, &["merge", "--abort"]);
        notes = with_note(notes, "fix base could not be merged cleanly; resolve as part of this round");
    }
    // D-185: intent-to-add entries are staged first, and a stash that still fails rescues the files
    // (see `checks::set_aside_leftovers`); the caller holds the unit.
    checks::set_aside_leftovers(path, run_dir)?;
    Ok(notes)
}

/// Route a unit to a hold because its working copy or sandbox cannot be set up. A machine failure
/// (D-162: a full disk, a ref git could not write, ...) is not the unit's: it sets the infra hold and
/// the unit waits at its step again, not an attempt.
fn hold_at_worktree(store: &mut Store, ctx: &Ctx, writer: &mut RunWriter, reason: String) -> Result<StepOutcome> {
    if let Some(cause) = crate::infra::classify(&reason) {
        writer.finish(&*store, "infra", Some("infra"), ctx.now)?;
        crate::infra::hold(&*store, cause, &ctx.unit, &reason, ctx.now)?;
        let why = format!("infrastructure ({cause}), not an attempt: {reason}");
        pipeline::place_at(store, ctx.cfg, &ctx.unit, &ctx.step, StepState::Waiting, None, &why, ctx.now)?;
        return Ok(StepOutcome::NotAnAttempt { reason: format!("infra: {cause}") });
    }
    writer.finish(&*store, "held", Some("held"), ctx.now)?;
    pipeline::route_to(store, ctx.cfg, &ctx.unit, Target::Hold(reason.clone()), &reason, ctx.now)?;
    Ok(StepOutcome::Held { reason })
}

/// Denied operations in the part of a session log written since `offset`, added to the run record's
/// `sandbox.violations`. Best effort: bubblewrap does not report what it denied.
fn record_violations(writer: &mut RunWriter, log: &Path, offset: u64) -> Result<()> {
    let Ok(mut file) = fs::File::open(log) else { return Ok(()) };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let found = scan_violations(&String::from_utf8_lossy(&bytes));
    if found.is_empty() {
        return Ok(());
    }
    let mut all: Vec<Value> = writer
        .record()
        .get("sandbox")
        .and_then(|s| s.get("violations"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for v in found {
        if all.len() < 200 {
            all.push(json!({"path": v.path, "line": v.line}));
        }
    }
    writer.set("sandbox", json!({"violations": all}))
}

/// Remove a worktree that a run made for itself (sandbox modes `fresh` and `detached`). It is removed
/// only when KADS recorded it for this run, it is clean, no process has it as its working directory,
/// and no alternate object store names it. Commits stay on their branch. Returns what was done.
///
/// The alternates check reads the common object store's `objects/info/alternates` and each listed
/// worktree's own, since those are the only places a worktree is named. It cannot see other
/// repositories elsewhere on the machine.
pub fn release_worktree(store: &Store, repo: &Path, path: &Path, run_id: i64) -> Result<String> {
    let key = worktree_key(path);
    if store.kv_get(&key)?.as_deref() != Some(run_id.to_string().as_str()) {
        return Ok(format!("kept {}: not created by KADS for run {run_id}", path.display()));
    }
    if !path.exists() {
        store.kv_delete(&key)?;
        return Ok(format!("already gone: {}", path.display()));
    }
    let dirty = porcelain(path)?;
    if !dirty.trim().is_empty() {
        return Ok(format!("kept {}: uncommitted changes", path.display()));
    }
    if let Some(pid) = process_in(path) {
        return Ok(format!("kept {}: process {pid} runs in it", path.display()));
    }
    if let Some(by) = alternate_naming(repo, path)? {
        return Ok(format!("kept {}: an alternate names it ({})", path.display(), by.display()));
    }
    let text = path.to_string_lossy().into_owned();
    if let Err(e) = git(repo, &["worktree", "remove", text.as_str()]) {
        return Ok(format!("kept {}: git refused removal: {e:#}", path.display()));
    }
    store.kv_delete(&key)?;
    Ok(format!("removed {} (commits stay on their branch)", path.display()))
}

/// A process whose working directory is inside `path`, other than this one.
fn process_in(path: &Path) -> Option<u32> {
    let me = std::process::id();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        if let Ok(cwd) = fs::read_link(entry.path().join("cwd")) {
            if cwd.starts_with(path) {
                return Some(pid);
            }
        }
    }
    None
}

/// The first alternates file, in the common store or a worktree's, that names `path`.
fn alternate_naming(repo: &Path, path: &Path) -> Result<Option<PathBuf>> {
    let common = git(repo, &["rev-parse", "--git-common-dir"])?;
    let common = repo.join(common.trim());
    let mut files = vec![common.join("objects/info/alternates")];
    let listed = git(repo, &["worktree", "list", "--porcelain"])?;
    for line in listed.lines() {
        if let Some(other) = line.strip_prefix("worktree ") {
            let other = PathBuf::from(other);
            if other != path {
                files.push(other.join(".git").join("objects/info/alternates"));
            }
        }
    }
    let text = path.display().to_string();
    for file in files {
        if fs::read_to_string(&file).is_ok_and(|s| s.contains(&text)) {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// Lifetime of a session token beyond the role's timeout, so a session that runs to its timeout
/// can still make its last calls.
fn token_grace() -> chrono::Duration {
    chrono::Duration::minutes(10)
}

/// Issue the session token for `turn` and write the CLI's MCP config into the run directory. The
/// environment carries the token, the store's home and the kads binary; `KADS_NOW` keeps a fixed
/// clock (tests) the same in the MCP server. An adapter with no MCP writer (fake) gets the
/// environment only.
fn issue_session(store: &Store, ctx: &Ctx, turn: &Turn) -> Result<SessionMcp> {
    let role = generic_role(ctx.cfg, &ctx.step).ok_or_else(|| anyhow!("step '{}' has no generic role", ctx.step))?;
    let timeout = kads_core::timeutil::parse_duration(&role.timeout).unwrap_or_else(|_| chrono::Duration::minutes(45));
    let ttl = (timeout + token_grace()).to_std().map_err(|e| anyhow!("session token ttl: {e}"))?;
    // The token is issued at the step's clock, which a supervise step keeps for every session of its
    // chain: the wall time since then is added, so a later session's token is not already old (D-155).
    let late = (Utc::now() - ctx.now).num_seconds().clamp(0, 86_400) as u64;
    let ttl = ttl + std::time::Duration::from_secs(late);
    let token = token::issue(store, turn.run_id, &ctx.unit, &ctx.step, &role.name, &ctx.agent, ttl, ctx.now)?;
    let fail = |e: anyhow::Error| -> anyhow::Error {
        let _ = token::revoke(store, &token);
        e
    };

    let kads_bin = kads_bin_path().map_err(fail)?;
    let runner = ctx.runner.name();
    let mut env = BTreeMap::new();
    env.insert("KADS_SESSION".to_string(), token.clone());
    env.insert("KADS_HOME".to_string(), ctx.cfg.dir.display().to_string());
    env.insert("KADS_BIN".to_string(), kads_bin.display().to_string());
    env.insert("KADS_NOW".to_string(), ctx.now.to_rfc3339());
    // D-155: the server runs here, outside the session's jail, on a socket in the run directory; the
    // CLI starts `kads mcp --relay <socket>` in the jail. A jail has neither the instance's config
    // nor its store, so the `kads mcp --stdio` server the CLI used to start there could not start at
    // all ("repo.toml missing", every jailed session since the cutover). Without the socket server
    // (it cannot start, or this process is a test harness, not `kads`), the stdio server as before.
    let server = if MCP_ADAPTERS.contains(&runner.as_str()) { SocketServer::start(&kads_bin, &ctx.cfg.dir, turn.run_dir) } else { None };
    let relay = server.as_ref().map(|s| s.socket.clone());
    let (config_files, args) = match write_mcp_config_relay(&runner, turn.run_dir, &kads_bin, &token, relay.as_deref()) {
        Ok(written) => {
            for (key, value) in written.env {
                env.entry(key).or_insert(value);
            }
            (written.files.iter().map(|f| f.display().to_string()).collect(), written.args)
        }
        // An adapter without an MCP writer runs with the environment alone.
        Err(e) if e.starts_with("no MCP config writer") => (Vec::new(), Vec::new()),
        Err(e) => return Err(fail(anyhow!("MCP config for {runner}: {e}"))),
    };
    Ok(SessionMcp { token, env, config_files, args, server })
}

/// The MCP server of one session (D-155): `kads --home <home> mcp --socket <run>/kads-mcp.sock`, a child
/// of this process, stopped when the session's MCP state is dropped.
struct SocketServer {
    child: std::process::Child,
    socket: PathBuf,
}

/// How long the socket server may take to listen before the session falls back to the stdio server.
const SOCKET_SERVER_START: std::time::Duration = std::time::Duration::from_secs(10);

impl SocketServer {
    fn start(kads_bin: &Path, home: &Path, run_dir: &Path) -> Option<SocketServer> {
        use std::os::unix::fs::FileTypeExt;
        // A test harness's own executable is not `kads` and has no `mcp` command.
        if kads_bin.file_name().and_then(|n| n.to_str()) != Some("kads") {
            return None;
        }
        let socket = run_dir.join("kads-mcp.sock");
        let _ = fs::remove_file(&socket);
        let log = fs::File::create(run_dir.join("kads-mcp.log")).ok()?;
        let mut child = std::process::Command::new(kads_bin)
            .arg("--home")
            .arg(home)
            .arg("mcp")
            .arg("--socket")
            .arg(&socket)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(log)
            .spawn()
            .ok()?;
        let t0 = std::time::Instant::now();
        while t0.elapsed() < SOCKET_SERVER_START {
            if fs::symlink_metadata(&socket).is_ok_and(|m| m.file_type().is_socket()) {
                return Some(SocketServer { child, socket });
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
    }
}

/// The adapters that take an MCP config from `write_mcp_config` (kads-adapters). Keep in step with it.
const MCP_ADAPTERS: [&str; 4] = ["claude", "opencode", "codex", "command"];

/// The kads binary a session's MCP server starts: `KADS_BIN` when set, else this executable.
fn kads_bin_path() -> Result<PathBuf> {
    match std::env::var_os("KADS_BIN").filter(|p| !p.is_empty()) {
        Some(path) => Ok(PathBuf::from(path)),
        None => std::env::current_exe().map_err(|e| anyhow!("cannot find the kads binary: {e}")),
    }
}

/// Add one session's usage to the run record's totals.
fn add_usage(writer: &mut RunWriter, ctx: &Ctx, usage: &Usage) -> Result<()> {
    let prev = writer.record().get("tokens").cloned().unwrap_or(Value::Null);
    let total = |key: &str, now: u64| prev.get(key).and_then(Value::as_u64).unwrap_or(0) + now;
    writer.set(
        "tokens",
        json!({
            "input": total("input", usage.input),
            "output": total("output", usage.output),
            "cache_read": total("cache_read", usage.cache_read),
            "cache_write": total("cache_write", usage.cache_write),
        }),
    )?;
    let cost = writer.record().get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0) + usage.cost_usd;
    writer.set("cost_usd", json!(cost))?;
    writer.set("model", json!(ctx.model))?;
    writer.set("account", json!(ctx.account.as_ref().map(|a| a.name.clone())))?;
    Ok(())
}

/// The answer the step acts on: a result submitted through MCP when the run has one, else the
/// last JSON object in the session's final text. The submitted result is read from the stored
/// record, because MCP writes it there while the session runs; the writer's copy is older.
fn answer_of(store: &Store, run_id: i64, raw: &str) -> Result<Option<Value>> {
    let submitted = store
        .get_run(run_id)?
        .and_then(|run| run.record.get("submitted_result").filter(|v| !v.is_null()).cloned());
    Ok(submitted.or_else(|| last_json_object(raw)))
}

/// The last JSON object in `text`: a fenced ```json block if one parses (the last one wins),
/// else the last balanced `{...}` that parses.
pub fn last_json_object(text: &str) -> Option<Value> {
    let mut fenced = None;
    let mut rest = text;
    while let Some(start) = rest.find("```json") {
        let body = &rest[start + "```json".len()..];
        let Some(end) = body.find("```") else { break };
        if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(body[..end].trim()) {
            fenced = Some(v);
        }
        rest = &body[end + 3..];
    }
    if fenced.is_some() {
        return fenced;
    }

    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let (mut depth, mut start, mut in_str, mut esc) = (0usize, 0usize, false, false);
    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' if depth > 0 => in_str = true,
            b'{' => {
                if depth == 0 {
                    start = i;
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    spans.push((start, i + 1));
                }
            }
            _ => {}
        }
    }
    spans.iter().rev().find_map(|&(s, e)| match serde_json::from_str::<Value>(&text[s..e]) {
        Ok(v @ Value::Object(_)) => Some(v),
        _ => None,
    })
}

/// The channel a scan's findings fan out to, when the role names one (`output_to`, not `unit`).
fn scan_channel(role: &Role) -> Option<&str> {
    (role.kind == RoleKind::Scan && role.output_to != "unit" && !role.output_to.is_empty()).then_some(role.output_to.as_str())
}

/// Whether the output is valid for the role, and the outcome it reports. `Err` holds the
/// validator's messages. A review must report a declared outcome; other kinds fall back to their
/// own rule when the output names none. `submitted` counts the findings a scan submitted over MCP.
fn check_output(
    cfg: &ConfigSet,
    role: &Role,
    output: Option<&Value>,
    commits: usize,
    submitted: usize,
) -> std::result::Result<String, Vec<String>> {
    let no_json = || vec!["no JSON object in the answer".to_string()];
    let required = !role.output.trim().is_empty() || matches!(role.kind, RoleKind::Scan | RoleKind::Decide | RoleKind::Review);
    if !role.output.trim().is_empty() {
        let Some(out) = output else { return Err(no_json()) };
        let schema_text = fs::read_to_string(cfg.dir.join(&role.output))
            .map_err(|e| vec![format!("cannot read output schema {}: {e}", role.output)])?;
        let schema: Value = serde_json::from_str(&schema_text)
            .map_err(|e| vec![format!("output schema {} is not JSON: {e}", role.output)])?;
        jsonschema::validate(&schema, out)?;
    } else if output.is_none() && required {
        return Err(no_json());
    }

    let declared = cfg.role_outcomes(role);
    let claimed = output.and_then(|o| o.get("outcome")).and_then(Value::as_str);
    if role.kind == RoleKind::Review {
        return match claimed {
            Some(o) if declared.iter().any(|d| d == o) => Ok(o.to_string()),
            Some(o) => Err(vec![format!("outcome '{o}' is not one of {}", declared.join(", "))]),
            None => Err(vec![format!("review needs an 'outcome' field, one of {}", declared.join(", "))]),
        };
    }
    if let Some(o) = claimed {
        if declared.iter().any(|d| d == o) {
            return Ok(o.to_string());
        }
    }
    Ok(match role.kind {
        RoleKind::Scan => {
            if channel_records(role, output).is_empty() && submitted == 0 {
                "empty"
            } else {
                "done"
            }
        }
        RoleKind::Work | RoleKind::Integrate => {
            if commits > 0 {
                "pass"
            } else {
                "fail"
            }
        }
        _ => "done",
    }
    .to_string())
}

/// The records a scan emits: `output[output_to]` when that is a channel, else `output.findings`.
fn channel_records(role: &Role, output: Option<&Value>) -> Vec<Value> {
    let Some(out) = output else { return Vec::new() };
    let named = (role.output_to != "unit" && !role.output_to.is_empty())
        .then(|| out.get(&role.output_to))
        .flatten()
        .and_then(Value::as_array);
    named.or_else(|| out.get("findings").and_then(Value::as_array)).cloned().unwrap_or_default()
}

/// The blocking entries of a review answer. Entries that do not parse are dropped (and so are
/// not founded).
fn blocking_entries(output: &Value) -> Vec<BlockingEntry> {
    output
        .get("blocking")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<BlockingEntry>>(v).ok())
        .unwrap_or_default()
}

/// Commits on the worktree's HEAD since `from`.
fn commits_since(wt: &Path, from: &str) -> Result<usize> {
    let range = format!("{from}..HEAD");
    Ok(git(wt, &["rev-list", range.as_str()])?.lines().filter(|l| !l.trim().is_empty()).count())
}

/// Whether the review round `key` (`<step>:<round>`) has already seen an unfounded rejection.
/// Stored as `data.review_attempts[<step>:<round>].unfounded_seen`.
fn review_flag_seen(unit: &Unit, key: &str) -> bool {
    unit.data
        .get("review_attempts")
        .and_then(|a| a.get(key))
        .and_then(|e| e.get("unfounded_seen"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn set_review_flag(unit: &mut Unit, key: &str) {
    let mut map = unit.data.get("review_attempts").cloned().unwrap_or_else(|| json!({}));
    if !map.is_object() {
        map = json!({});
    }
    map[key] = json!({"unfounded_seen": true});
    set_data(unit, "review_attempts", map);
}

/// Add one entry to the run record's `decisions` list: the decision row's id, whether it is
/// valid, and whether it is a fallback.
fn record_decision(writer: &mut RunWriter, id: i64, valid: bool, fallback: bool) -> Result<()> {
    let mut list = writer.record().get("decisions").cloned().unwrap_or_else(|| json!([]));
    if !list.is_array() {
        list = json!([]);
    }
    if let Some(items) = list.as_array_mut() {
        items.push(json!({"id": id, "valid": valid, "fallback": fallback}));
    }
    writer.set("decisions", list)
}
