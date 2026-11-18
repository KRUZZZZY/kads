//! Check roles (DESIGN-ROLES §3, §5.6): a `check` step runs inline, with no session and no lane.
//! Its engine is `internal:submit_check`, `internal:negctl`, `internal:score`, or `command` (an
//! argv that reads the stage contract of `kads_stages::contract` on stdin and answers on stdout).
//!
//! Every run writes a dossier run with no prompt, whose `output.json` is the check's result, and
//! then routes the unit by the outcome it produced, through the same router a session uses. The
//! supervisor runs every unit waiting at a check step once per cycle ([`run_waiting`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use kads_core::config::{ConfigSet, Role, RoleKind};
use kads_core::model::{EventKind, StepState};
use kads_core::records::{EventRecord, Unit};
use kads_core::timeutil::parse_duration;
use kads_dispatch::position::waits_for_children;
use kads_stages::contract::StageInput;
use kads_stages::runner::run_contract_command;
use kads_store::Store;
use serde_json::{json, Value};

use crate::agent_run::StepOutcome;
use crate::brief;
use crate::checks::{self, failures, Negctl, SubmitInput};
use crate::decide;
use crate::dossier::{self, RunWriter};
use crate::pipeline;
use crate::scope_guard;
use crate::run::{fix_base, reload, set_data, worktree_path};

/// Checks one supervisor cycle runs at most.
pub const CHECKS_PER_CYCLE: usize = 20;

/// The timeout of a command check whose role gives none that parses (`timeout = "45m"` by default).
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(45 * 60);

/// What a check decided: the outcome to route by, the notes for the unit (empty when none), the
/// result kept as the run's output, and the summaries of the stage events it reported.
struct Verdict {
    outcome: String,
    notes: String,
    result: Value,
    stage_events: Vec<String>,
}

/// A check that could not give an answer: it fails, and the reason is the note.
fn failed(reason: String) -> Verdict {
    Verdict {
        outcome: "fail".to_string(),
        notes: reason.clone(),
        result: json!({"reason": reason}),
        stage_events: Vec::new(),
    }
}

/// The check role a step runs. An error when the step is unknown or its role is not a check.
fn check_role<'a>(cfg: &'a ConfigSet, step: &str) -> Result<&'a Role> {
    let def = cfg.step(step).ok_or_else(|| anyhow!("no step named '{step}' in pipeline.toml"))?;
    let role = cfg
        .role(&def.role)
        .ok_or_else(|| anyhow!("step '{step}' names role '{}', which roles.toml does not define", def.role))?;
    if role.kind != RoleKind::Check {
        bail!("step '{step}' runs role '{}' of kind {:?}, not a check", role.name, role.kind);
    }
    Ok(role)
}

/// Run the check at `step` for `unit_id`. The unit must be waiting there: a unit that is not (it is
/// claimed, or it moved on) gives `NotAvailable` and nothing changes. The check's outcome routes the
/// unit through the pipeline. An `Err` is an infrastructure failure; the unit is back at its step.
pub fn run_check(
    store: &mut Store,
    cfg: &ConfigSet,
    runs_root: &Path,
    unit_id: &str,
    step: &str,
    now: DateTime<Utc>,
) -> Result<StepOutcome> {
    let role = check_role(cfg, step)?;
    let prev = reload(&*store, unit_id)?;
    if prev.step.as_deref() != Some(step) || prev.state != Some(StepState::Waiting) || waits_for_children(&prev) {
        return Ok(StepOutcome::NotAvailable);
    }
    // The claim is one compare-and-set on the stored position, as for a session step.
    if !store.claim_position(unit_id, step, StepState::Waiting, StepState::Running, None, now)? {
        return Ok(StepOutcome::NotAvailable);
    }
    let running = pipeline::derive_status(cfg, step, StepState::Running);
    if reload(&*store, unit_id)?.status != running {
        store.set_status(unit_id, running, "claimed by check", "check", now)?;
    }
    match attempt(store, cfg, runs_root, unit_id, step, role, now) {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            let still_running = reload(&*store, unit_id).map(|u| u.state == Some(StepState::Running)).unwrap_or(false);
            if still_running {
                let _ = pipeline::place_at(
                    store,
                    cfg,
                    unit_id,
                    step,
                    StepState::Waiting,
                    None,
                    &format!("check failed to run: {e:#}"),
                    now,
                );
            }
            Err(e)
        }
    }
}

/// The claimed run: the dossier run, the check, the unit's notes, the route.
fn attempt(
    store: &mut Store,
    cfg: &ConfigSet,
    runs_root: &Path,
    unit_id: &str,
    step: &str,
    role: &Role,
    now: DateTime<Utc>,
) -> Result<StepOutcome> {
    let prev = reload(&*store, unit_id)?;
    let pipeline_name = prev.pipeline.clone().unwrap_or_default();
    let mut writer = RunWriter::start(
        &*store,
        runs_root,
        &prev,
        &pipeline_name,
        step,
        &role.name,
        &role.engine,
        None,
        dossier::step_round(&prev, step),
        None,
        None,
        now,
    )?;
    let verdict = evaluate(store, cfg, &prev, role, writer.run_id, &writer.dir, now)?;
    // The score engine may have changed this unit (it is a child of its owner): read it again.
    let mut unit = reload(&*store, unit_id)?;
    for summary in &verdict.stage_events {
        store.append_event(
            &EventRecord::new(EventKind::Stage, &format!("check:{}", role.name), summary.clone())
                .at(now)
                .unit(unit_id),
        )?;
    }
    writer.write_output(&json!({
        "step": step,
        "engine": role.engine,
        "outcome": verdict.outcome,
        "notes": verdict.notes,
        "check": verdict.result,
    }))?;
    if !verdict.notes.is_empty() {
        set_data(&mut unit, "notes", json!(verdict.notes));
    }
    store.upsert_unit(&unit)?;
    writer.finish(&*store, "done", Some(&verdict.outcome), now)?;

    let placed = pipeline::advance(store, cfg, unit_id, &verdict.outcome, now)?;
    if let Some(parent) = unit.parent.clone() {
        pipeline::check_join(store, cfg, &parent, now)?;
    }
    Ok(StepOutcome::Routed {
        outcome: verdict.outcome,
        to: format!("{}:{}", placed.step, placed.state.as_str()),
    })
}

/// Run the role's engine on the unit. `Err` only for a store failure (the score engine writes a
/// decision); every other problem is a failed verdict.
fn evaluate(
    store: &mut Store,
    cfg: &ConfigSet,
    unit: &Unit,
    role: &Role,
    run_id: i64,
    run_dir: &Path,
    now: DateTime<Utc>,
) -> Result<Verdict> {
    Ok(match role.engine.as_str() {
        "internal:submit_check" => submit(&*store, cfg, unit, run_dir),
        "internal:negctl" => negctl_check(&*store, cfg, unit, run_dir),
        "internal:score" => score(store, cfg, unit, role, run_id, now)?,
        "command" => command(cfg, unit, role, run_dir, now),
        other => failed(format!("unknown check engine '{other}'")),
    })
}

/// The unit's worktree: `data.worktree`, else the worktree the work step made for the unit.
fn unit_worktree(cfg: &ConfigSet, unit: &Unit) -> Option<PathBuf> {
    if let Some(text) = unit.data.get("worktree").and_then(Value::as_str) {
        return Some(PathBuf::from(text));
    }
    let repo = brief::repo_path(cfg);
    let path = worktree_path(cfg, &repo, &unit.id);
    path.is_dir().then_some(path)
}

/// `internal:submit_check`: the submit checks of the unit's branch. Pass when none fails.
fn submit(store: &Store, cfg: &ConfigSet, unit: &Unit, run_dir: &Path) -> Verdict {
    let Some(wt) = unit_worktree(cfg, unit) else {
        return failed("no worktree for this unit: set data.worktree, or run its work step first".to_string());
    };
    let base = fix_base(cfg, store);
    let items = checks::submit_check(&SubmitInput {
        wt: &wt,
        base: &base,
        unit_id: &unit.id,
        kind: unit.kind,
        report_dir: &cfg.repo.report.dir,
        test_globs: &cfg.repo.negctl.test_globs,
        product_globs: &cfg.repo.negctl.product_globs,
        not_product_globs: &cfg.repo.negctl.not_product_globs,
        submit_rules: &cfg.repo.negctl.submit_rules,
        external_command: &cfg.repo.commands.submit_check,
        run_dir,
        timeout: Duration::from_secs(cfg.repo.negctl.timeout_s),
        scope: scope_guard::scope_for(&cfg.repo.scope_guard, unit.kind, &unit.data),
    });
    let bad: Vec<String> = failures(&items).iter().map(|i| format!("- {}: {}", i.label, i.detail)).collect();
    Verdict {
        outcome: if bad.is_empty() { "pass" } else { "fail" }.to_string(),
        notes: bad.join("\n"),
        result: json!({"items": items}),
        stage_events: Vec::new(),
    }
}

/// `internal:negctl`: Proven passes; NotJudged passes with its reason recorded; NotProven fails.
fn negctl_check(store: &Store, cfg: &ConfigSet, unit: &Unit, run_dir: &Path) -> Verdict {
    let Some(wt) = unit_worktree(cfg, unit) else {
        return failed("no worktree for this unit: set data.worktree, or run its work step first".to_string());
    };
    let base = fix_base(cfg, store);
    let res = checks::negctl(&wt, &base, &cfg.repo.negctl, run_dir);
    let result = serde_json::to_value(&res).unwrap_or(Value::Null);
    match res.verdict {
        Negctl::Proven { .. } => Verdict { outcome: "pass".into(), notes: String::new(), result, stage_events: Vec::new() },
        Negctl::NotJudged { reason } => Verdict {
            outcome: "pass".into(),
            notes: format!("negctl not judged: {reason}"),
            result,
            stage_events: Vec::new(),
        },
        Negctl::NotProven { detail } => Verdict {
            outcome: "fail".into(),
            notes: format!("negctl: {detail}"),
            result,
            stage_events: Vec::new(),
        },
    }
}

/// `internal:score` (DESIGN-ROLES §5.6): a deterministic decision with the shape of a `decide`
/// role's. Each owner child that still awaits the decision gets the first tier in `tiers.toml`
/// whose `below` is above its `pct`. A child with no `pct` gets the role's `route:<tier>` fallback,
/// or stays as it is. The decision is written as a decision row with model `internal:score`.
fn score(store: &mut Store, cfg: &ConfigSet, unit: &Unit, role: &Role, run_id: i64, now: DateTime<Utc>) -> Result<Verdict> {
    let owner = decide::owner_of(&*store, unit)?;
    let fallback = role
        .fallback
        .trim()
        .strip_prefix("route:")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let mut items = Vec::new();
    let mut kept = Vec::new();
    for child in store.children_of(&owner.id)? {
        if !decide::awaits_decision(cfg, role, &child) {
            continue;
        }
        let (tier, why) = match child.pct {
            Some(pct) => match cfg.tiers.tier.iter().find(|t| t.below.is_some_and(|b| pct < b)) {
                Some(t) => (Some(t.name.clone()), format!("pct {pct:.2} below {:.2}", t.below.unwrap_or_default())),
                None => (fallback.clone(), format!("pct {pct:.2} is above every cut point")),
            },
            None => (fallback.clone(), "no pct: role fallback".to_string()),
        };
        match tier {
            Some(tier) => items.push(json!({"id": child.id, "tier": tier, "rationale": format!("internal:score: {why}")})),
            None => kept.push(child.id.clone()),
        }
    }
    let output = json!({"items": items.clone()});
    match decide::apply_decision(store, cfg, &owner, role, &output, Some(run_id), "internal:score", None, None, None, now) {
        Ok(applied) => Ok(Verdict {
            outcome: "pass".into(),
            notes: String::new(),
            result: json!({"decision_id": applied.decision_id, "items": items, "kept": kept}),
            stage_events: Vec::new(),
        }),
        Err(e) => Ok(failed(format!("score not applied: {e}"))),
    }
}

/// `command`: run `role.command` (argv, no shell) with the stage contract on stdin. Its outcome is
/// `outputs.outcome` when that is a declared outcome of the role; otherwise `pass` when it reports
/// `ok`, and `fail` when it does not (or when the run itself failed).
fn command(cfg: &ConfigSet, unit: &Unit, role: &Role, run_dir: &Path, now: DateTime<Utc>) -> Verdict {
    if role.command.iter().all(|a| a.trim().is_empty()) {
        return failed("engine command has no command in roles.toml".to_string());
    }
    let mut inputs = BTreeMap::new();
    inputs.insert("unit".to_string(), serde_json::to_value(unit).unwrap_or(Value::Null));
    let input = StageInput {
        stage: role.name.clone(),
        kind: "check".to_string(),
        inputs,
        now,
        params: BTreeMap::new(),
    };
    let timeout = parse_duration(&role.timeout).ok().and_then(|d| d.to_std().ok()).unwrap_or(DEFAULT_TIMEOUT);
    match run_contract_command(&role.command, &input, run_dir, timeout) {
        Err(reason) => failed(format!("command failed: {reason}")),
        Ok(out) => {
            let declared = cfg.role_outcomes(role);
            let outcome = if !out.ok {
                "fail".to_string()
            } else {
                match out.outputs.get("outcome").and_then(Value::as_str) {
                    Some(o) if declared.iter().any(|d| d == o) => o.to_string(),
                    _ => "pass".to_string(),
                }
            };
            let notes = if outcome == "fail" {
                if out.summary.is_empty() {
                    "command reported ok: false".to_string()
                } else {
                    out.summary.clone()
                }
            } else {
                String::new()
            };
            Verdict {
                outcome,
                notes,
                result: json!({
                    "ok": out.ok,
                    "summary": out.summary,
                    "outputs": serde_json::to_value(&out.outputs).unwrap_or(Value::Null),
                    "signals": serde_json::to_value(&out.signals).unwrap_or(Value::Null),
                }),
                stage_events: out.events.iter().map(|e| e.summary.clone()).collect(),
            }
        }
    }
}

/// Run every unit waiting at a check step, at most `cap` of them. Called once per supervisor cycle,
/// before dispatch. A run that fails is recorded as a supervisor event and the others still run.
/// Returns how many were tried.
pub fn run_waiting(store: &mut Store, cfg: &ConfigSet, runs_root: &Path, now: DateTime<Utc>, cap: usize) -> Result<usize> {
    let mut tried = 0;
    for def in &cfg.pipeline.step {
        if tried >= cap {
            break;
        }
        let Some(role) = cfg.role(&def.role) else { continue };
        if role.kind != RoleKind::Check {
            continue;
        }
        for unit in store.units_at(&def.name, Some(StepState::Waiting))? {
            if tried >= cap {
                break;
            }
            tried += 1;
            if let Err(e) = run_check(store, cfg, runs_root, &unit.id, &def.name, now) {
                store.append_event(
                    &EventRecord::new(
                        EventKind::Supervisor,
                        "check",
                        format!("{} at {}: check did not run: {e:#}", unit.id, def.name),
                    )
                    .at(now)
                    .unit(unit.id.clone()),
                )?;
            }
        }
    }
    Ok(tried)
}
