//! Subagent calls (DESIGN-ROLES §2.2): a parent session asks for a named helper through
//! `kads_subagent_call`, and KADS runs it as a child run of the parent's run. KADS enforces what the
//! parent cannot: the subagent must be configured on the parent agent, its `when` must hold for the
//! unit, `max_calls` and `budget` bound the calls per parent run, the model's account must be
//! admitted by quota, and a `verify` subagent must come from another model family when review
//! diversity is on. Every call, refused or not, is an audited Supervisor event.
//!
//! The child is a normal run directory under `<parent>/children/NN-<name>`, linked with a
//! `run_children` row, so `kads task` shows it with its model and cost.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_adapters::{AccountSpec, Caps, CancelToken, SessionRequest, Usage};
use kads_core::config::{ConfigSet, Runner, Subagent, SubagentMode};
use kads_core::expr::Expr;
use kads_core::model::{EventKind, LaneRole};
use kads_core::prompt::Rendered;
use kads_core::records::{EventRecord, RunChild, RunRecord, Unit};
use kads_dispatch::expr_ctx::EvalCtx;
use kads_dispatch::world::{Resources, World};
use kads_quota::{admit, QuotaView};
use kads_store::Store;
use serde_json::{json, Value};

use crate::brief;
use crate::dossier::{sha256_hex, RunWriter};
use crate::run::{state_name, worktree_path, SessionRunner};

/// Run one subagent call for `parent_run` (whose agent is `parent_agent`) and return what it
/// produced: `{result, run_id, cost_usd, tokens, model}`. A refusal is `Err` with the reason the
/// caller reads. The call is audited either way, as a Supervisor event with actor `subagent:<name>`.
#[allow(clippy::too_many_arguments)] // the call's identity is its signature; see DESIGN-ROLES §8
pub fn call(
    store: &Store,
    cfg: &ConfigSet,
    parent_run: i64,
    parent_agent: &str,
    name: &str,
    task: &str,
    inputs: &Value,
    runner_for: &dyn Fn(&Runner) -> Result<Box<dyn SessionRunner>>,
    now: DateTime<Utc>,
) -> Result<Value, String> {
    let outcome = attempt(store, cfg, parent_run, parent_agent, name, task, inputs, runner_for, now);
    let (ok, summary, data) = match &outcome {
        Ok(v) => (true, format!("subagent {name} ran as run {}", v["run_id"]), v.clone()),
        Err(reason) => (false, format!("subagent {name} refused: {reason}"), json!({"error": reason})),
    };
    let mut event = EventRecord::new(EventKind::Supervisor, &format!("subagent:{name}"), summary)
        .at(now)
        .data(json!({"run": parent_run, "agent": parent_agent, "ok": ok, "detail": data}));
    if let Some(unit) = store.get_run(parent_run).map_err(err)?.map(|run| run.unit) {
        event = event.unit(unit);
    }
    store.append_event(&event).map_err(err)?;
    outcome
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    store: &Store,
    cfg: &ConfigSet,
    parent_run: i64,
    parent_agent: &str,
    name: &str,
    task: &str,
    inputs: &Value,
    runner_for: &dyn Fn(&Runner) -> Result<Box<dyn SessionRunner>>,
    now: DateTime<Utc>,
) -> Result<Value, String> {
    let parent = store
        .get_run(parent_run)
        .map_err(err)?
        .ok_or_else(|| format!("no parent run {parent_run}"))?;
    let unit = store
        .get_unit(&parent.unit)
        .map_err(err)?
        .ok_or_else(|| format!("no unit '{}'", parent.unit))?;

    let view = cfg
        .agent_view(parent_agent)
        .ok_or_else(|| format!("agent {parent_agent} is not declared"))?;
    let sub = view
        .subagent
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("agent {parent_agent} has no subagent {name}"))?;

    if !sub.when.trim().is_empty() {
        let expr = Expr::parse(&sub.when).map_err(|e| format!("subagent {name}: when: {e}"))?;
        let world = World::load(store, now, Resources::default()).map_err(err)?;
        let ctx = EvalCtx { cfg, world: &world, lane: None, unit: Some(&unit), depth: 0, facts: None };
        if !expr.eval_bool(&ctx) {
            return Err(format!("subagent {name} is not offered for this unit"));
        }
    }

    let links: Vec<RunChild> = store
        .run_children(parent_run)
        .map_err(err)?
        .into_iter()
        .filter(|link| link.name == name)
        .collect();
    if links.len() as u32 >= sub.max_calls {
        return Err(format!("max_calls {} reached for subagent {name}", sub.max_calls));
    }
    let (spent_tokens, spent_usd) = spent(store, &links)?;
    if let Some(limit) = sub.budget.tokens {
        if spent_tokens >= limit {
            return Err(format!("budget.tokens {limit} spent for subagent {name} ({spent_tokens} used)"));
        }
    }
    if let Some(limit) = sub.budget.usd {
        if spent_usd >= limit {
            return Err(format!("budget.usd {limit} spent for subagent {name} (${spent_usd:.4} used)"));
        }
    }

    let model = model_of(cfg, &sub.runner).ok_or_else(|| format!("subagent {name}: its runner names no model"))?;
    let account = cfg.model_provider(&model).and_then(|p| p.default_account.clone());
    if let Some(acc) = &account {
        let quota = QuotaView::load(store).map_err(err)?;
        let verdict = admit(cfg, &quota, acc, false, now);
        if !verdict.is_ok() {
            return Err(verdict.explain(acc));
        }
    }

    if sub.mode == SubagentMode::Verify && cfg.policy.review.diversity.enabled {
        let parent_model = model_of_agent(cfg, parent_agent)
            .ok_or_else(|| format!("verify subagent {name}: the parent agent's model is unknown"))?;
        let (parent_family, child_family) = (family_of(cfg, &parent_model), family_of(cfg, &model));
        if parent_family == child_family {
            return Err(format!(
                "verify subagent {name} must use another model family than the parent's ({parent_family})"
            ));
        }
    }

    let write = matches!(sub.mode, SubagentMode::Delegate | SubagentMode::Parallel);
    let repo = brief::repo_path(cfg);
    let cwd = match parent_worktree(cfg, &repo, &parent, &unit) {
        Some(path) => path,
        None if write => {
            return Err(format!("subagent {name} may write, but run {parent_run} of unit {} has no worktree", unit.id));
        }
        None => repo,
    };

    let rendered = render_prompt(cfg, sub, name, task, inputs)?;
    let attempt_no = links.len() as u32 + 1;
    let parent_dir = PathBuf::from(parent.run_dir.clone().unwrap_or_default());
    let agent_label = format!("{parent_agent}:{name}");
    let mut writer = RunWriter::start(
        store,
        &parent_dir,
        &unit,
        unit.pipeline.as_deref().unwrap_or(""),
        name,
        "subagent",
        &agent_label,
        None,
        attempt_no,
        Some(parent_run),
        None,
        now,
    )
    .map_err(err)?;
    store
        .add_run_child(&RunChild {
            parent_run,
            child_run: writer.run_id,
            name: name.to_string(),
            mode: mode_name(sub.mode).to_string(),
            source: "kads".to_string(),
        })
        .map_err(err)?;

    let unit_id = unit.id.clone();
    match run_child(store, cfg, &mut writer, &unit_id, sub, name, &model, account, &rendered, &cwd, write, runner_for, now) {
        Ok(value) => Ok(value),
        Err(reason) => {
            let _ = writer.finish(store, "failed", Some("failed"), now);
            Err(reason)
        }
    }
}

/// The working copy the parent run used, which the subagent shares. It comes from the parent run's
/// own dossier record (`sandbox.worktree.path`, written for a run under a sandbox profile, whose
/// fresh and detached worktrees are named `<unit>-r<run>`), else the unit's `data.worktree`, else
/// the unit's worktree at `<unit>` (a run without a profile works there). Only a directory that
/// exists counts. `None` when the parent had none.
fn parent_worktree(cfg: &ConfigSet, repo: &Path, parent: &RunRecord, unit: &Unit) -> Option<PathBuf> {
    // The run's record.json is current while the run is live; the store's copy is written at finish.
    let live = parent
        .run_dir
        .as_deref()
        .and_then(|dir| fs::read_to_string(Path::new(dir).join("record.json")).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let recorded = [live.as_ref(), Some(&parent.record)].into_iter().flatten().find_map(|record| {
        record
            .get("sandbox")
            .and_then(|s| s.get("worktree"))
            .and_then(|w| w.get("path"))
            .and_then(Value::as_str)
            .map(PathBuf::from)
    });
    let data = unit.data.get("worktree").and_then(Value::as_str).map(PathBuf::from);
    recorded
        .into_iter()
        .chain(data)
        .chain(std::iter::once(worktree_path(cfg, repo, &unit.id)))
        .find(|p| p.is_dir())
}

/// The session of one subagent call, after its run has been started and linked.
#[allow(clippy::too_many_arguments)]
fn run_child(
    store: &Store,
    cfg: &ConfigSet,
    writer: &mut RunWriter,
    unit_id: &str,
    sub: &Subagent,
    name: &str,
    model: &str,
    account: Option<String>,
    rendered: &Rendered,
    cwd: &Path,
    write: bool,
    runner_for: &dyn Fn(&Runner) -> Result<Box<dyn SessionRunner>>,
    now: DateTime<Utc>,
) -> Result<Value, String> {
    writer.write_prompt(rendered).map_err(err)?;
    let runner = runner_for(&sub.runner).map_err(|e| format!("subagent {name}: {e:#}"))?;
    let account_spec = account.as_deref().and_then(|acc| account_spec(cfg, acc));
    let request = SessionRequest {
        unit: unit_id.to_string(),
        lane: String::new(),
        role: LaneRole::Fix,
        purpose: name.to_string(),
        model: model.to_string(),
        effort: sub.runner.effort,
        prompt: rendered.text.clone(),
        cwd: cwd.to_path_buf(),
        run_dir: writer.dir.clone(),
        write,
        resume: None,
        account: account_spec,
        caps: Caps::default(),
        env: Default::default(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    };
    let result = match runner.run(&request, &CancelToken::default()) {
        Ok(result) => result,
        Err(e) => {
            let _ = writer.finish(store, "driver-error", Some("driver-error"), now);
            return Err(format!("subagent {name} could not run: {e}"));
        }
    };
    if result.log_path.exists() {
        writer.link_session_log(&result.log_path).map_err(err)?;
    }
    record_usage(writer, &result.usage, model, account.as_deref()).map_err(err)?;
    let state = state_name(&result.outcome);
    if !result.outcome.counts_as_attempt() {
        let _ = writer.finish(store, state, Some(state), now);
        return Err(format!("subagent {name} did not finish: {state}"));
    }
    let text = result.text.trim().to_string();
    writer.finish(store, "done", Some("done"), now).map_err(err)?;

    let submitted = store
        .get_run(writer.run_id)
        .map_err(err)?
        .and_then(|run| run.record.get("submitted_result").filter(|v| !v.is_null()).cloned());
    Ok(json!({
        "result": submitted.unwrap_or_else(|| Value::String(text)),
        "run_id": writer.run_id,
        "cost_usd": result.usage.cost_usd,
        "tokens": tokens_of(&result.usage),
        "model": model,
    }))
}

fn record_usage(writer: &mut RunWriter, usage: &Usage, model: &str, account: Option<&str>) -> Result<()> {
    writer.set(
        "tokens",
        json!({
            "input": usage.input,
            "output": usage.output,
            "cache_read": usage.cache_read,
            "cache_write": usage.cache_write,
        }),
    )?;
    writer.set("cost_usd", json!(usage.cost_usd))?;
    writer.set("model", json!(model))?;
    writer.set("account", json!(account))?;
    Ok(())
}

/// The subagent's prompt files, then its task and inputs.
fn render_prompt(cfg: &ConfigSet, sub: &Subagent, name: &str, task: &str, inputs: &Value) -> Result<Rendered, String> {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    for rel in &sub.prompt.0 {
        let text = fs::read_to_string(cfg.dir.join(rel))
            .map_err(|e| format!("subagent {name}: cannot read prompt {rel}: {e}"))?;
        parts.push(text.trim_end().to_string());
        sources.push(rel.clone());
    }
    let inputs_text = serde_json::to_string_pretty(inputs).map_err(err)?;
    let mut text = parts.join("\n\n");
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(&format!("## Task\n\n{task}\n\n## Inputs\n\n```json\n{inputs_text}\n```\n"));
    Ok(Rendered { sha256: sha256_hex(text.as_bytes()), text, sources, variant: None })
}

/// Tokens already spent by the linked child runs (input plus output), and their cost.
fn spent(store: &Store, links: &[RunChild]) -> Result<(u64, f64), String> {
    let mut tokens = 0u64;
    let mut usd = 0.0f64;
    for link in links {
        if let Some(run) = store.get_run(link.child_run).map_err(err)? {
            tokens += tokens_of_record(&run);
            usd += run.record.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
        }
    }
    Ok((tokens, usd))
}

fn tokens_of(usage: &Usage) -> u64 {
    usage.input + usage.output
}

fn tokens_of_record(run: &RunRecord) -> u64 {
    let tokens = run.record.get("tokens");
    let part = |key: &str| tokens.and_then(|t| t.get(key)).and_then(Value::as_u64).unwrap_or(0);
    part("input") + part("output")
}

/// The model a runner resolves to: its own, or the lead profile's model of its pairing.
fn model_of(cfg: &ConfigSet, runner: &Runner) -> Option<String> {
    runner.model.clone().or_else(|| {
        let pairing = cfg.pairing(runner.pairing.as_deref()?)?;
        Some(cfg.profile(&pairing.lead)?.model.clone())
    })
}

fn model_of_agent(cfg: &ConfigSet, agent: &str) -> Option<String> {
    model_of(cfg, &cfg.agent_view(agent)?.runner)
}

/// The model's family, or its id when no family is set.
fn family_of(cfg: &ConfigSet, model: &str) -> String {
    cfg.model(model)
        .filter(|m| !m.family.is_empty())
        .map_or_else(|| model.to_string(), |m| m.family.clone())
}

fn mode_name(mode: SubagentMode) -> &'static str {
    match mode {
        SubagentMode::Delegate => "delegate",
        SubagentMode::Verify => "verify",
        SubagentMode::Scout => "scout",
        SubagentMode::Parallel => "parallel",
    }
}

/// The accounts.toml entry as the adapters take it, as the CLI's `account_spec` builds it.
fn account_spec(cfg: &ConfigSet, name: &str) -> Option<AccountSpec> {
    let account = cfg.account(name)?;
    Some(AccountSpec {
        name: account.name.clone(),
        config_dir: expand_home(&account.config_dir),
        allow_default_dir: account.allow_default_dir,
        check_config_dir: account.check_config_dir,
        identity_command: account.identity_command.clone(),
        expect_identity: account.expect_identity.clone(),
    })
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

fn err(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}
