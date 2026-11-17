//! The task dossier as people read it (`kads task`, `kads tasks`), its export, prompt rendering and
//! diffs, and the config journal (DESIGN-ROLES §6, §7). Read-only, except that `prompt render`
//! records prompt-file changes in the journal.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::diff::line_diff;
use kads_core::model::EventKind;
use kads_core::prompt::{compose_detailed, compose_role, render_composition_in};
use kads_core::records::{DecisionRecord, RunRecord, Unit};
use kads_job::dossier::{prompt_context, track_prompt_changes};
use kads_job::task_card::{at, clip, decision_summary, one_line, or_dash, task_card, task_json, Format};
use kads_stages::analytics::TierAccuracy;
use kads_store::{DecisionFilter, EventFilter, Store};
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::log::parse_when;
use crate::render::table;

/// Filters for `kads tasks`. Units match when any of their runs (or the unit itself) fits `step`
/// and `role`; `outcome` is read from the latest run; `state` is the unit's step state (or the
/// latest run's state when the unit has none); `since` matches any run started, or the unit
/// updated, at or after it.
#[derive(Debug, Default)]
pub struct TasksOpts {
    pub step: Option<String>,
    pub state: Option<String>,
    pub outcome: Option<String>,
    pub role: Option<String>,
    pub since: Option<String>,
    pub json: bool,
}


fn open(ctx: &Ctx) -> Result<(ConfigSet, Store)> {
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    Ok((set, store))
}

fn clock(now: Option<&str>) -> Result<DateTime<Utc>> {
    match now {
        None => Ok(Utc::now()),
        Some(s) => Ok(DateTime::parse_from_rfc3339(s)
            .with_context(|| format!("--now '{s}' is not an RFC 3339 time"))?
            .with_timezone(&Utc)),
    }
}

/// `kads task <id>`: the dossier as text (default), JSON, or a Markdown task card.
pub fn task(ctx: &Ctx, id: &str, json: bool, md: bool) -> Result<i32> {
    let (set, store) = open(ctx)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&task_json(&store, id)?)?);
    } else {
        let format = if md { Format::Md } else { Format::Text };
        print!("{}", task_card(&store, &set, id, format)?);
    }
    Ok(0)
}
/// `kads tasks`: one row per matching unit, its latest run alongside.
pub fn tasks(ctx: &Ctx, now: Option<&str>, opts: &TasksOpts) -> Result<i32> {
    let now = clock(now)?;
    let since = opts.since.as_deref().map(|s| parse_when(s, now)).transpose()?;
    let (_set, store) = open(ctx)?;

    let mut found: Vec<(DateTime<Utc>, Unit, Vec<RunRecord>)> = Vec::new();
    for unit in store.list_units()? {
        let runs = store.runs_for_unit(&unit.id)?;
        let latest = top_latest(&runs);
        if let Some(step) = &opts.step {
            if unit.step.as_deref() != Some(step.as_str()) && !runs.iter().any(|r| &r.step == step) {
                continue;
            }
        }
        if let Some(role) = &opts.role {
            if !runs.iter().any(|r| &r.role == role) {
                continue;
            }
        }
        if let Some(state) = &opts.state {
            let current = unit.state.map(|s| s.as_str()).or_else(|| latest.map(|r| r.state.as_str()));
            if current != Some(state.as_str()) {
                continue;
            }
        }
        if let Some(outcome) = &opts.outcome {
            if latest.and_then(|r| r.outcome.as_deref()) != Some(outcome.as_str()) {
                continue;
            }
        }
        if let Some(since) = since {
            if unit.updated_at < since && !runs.iter().any(|r| r.started >= since) {
                continue;
            }
        }
        let activity = latest.map_or(unit.updated_at, |r| r.finished.unwrap_or(r.started));
        found.push((activity, unit, runs));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));

    if opts.json {
        let rows: Vec<Value> = found
            .iter()
            .map(|(activity, unit, runs)| {
                let latest = top_latest(runs);
                json!({
                    "unit": unit.id,
                    "kind": unit.kind,
                    "title": unit.title,
                    "status": unit.status,
                    "pipeline": unit.pipeline,
                    "step": unit.step.clone().or_else(|| latest.map(|r| r.step.clone())),
                    "state": unit.state.map(|s| s.as_str()),
                    "runs": runs.len(),
                    "latest": latest,
                    "activity": activity,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    if found.is_empty() {
        println!("no tasks match");
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = found
        .iter()
        .map(|(activity, unit, runs)| {
            let latest = top_latest(runs);
            vec![
                unit.id.clone(),
                unit.kind.as_str().to_string(),
                unit.step.clone().or_else(|| latest.map(|r| r.step.clone())).unwrap_or_else(|| "-".into()),
                unit.state.map_or_else(|| latest.map_or("-", |r| r.state.as_str()).to_string(), |s| s.as_str().to_string()),
                latest.map_or("-".to_string(), |r| r.role.clone()),
                latest.map_or("-".to_string(), |r| r.agent.clone()),
                latest.map_or("-".to_string(), |r| or_dash(r.outcome.as_deref())),
                runs.len().to_string(),
                at(*activity),
            ]
        })
        .collect();
    print!(
        "{}",
        table(&["UNIT", "KIND", "STEP", "STATE", "ROLE", "AGENT", "OUTCOME", "RUNS", "LAST"], &rows)
    );
    Ok(0)
}

/// `kads export --format jsonl`: one JSON object per line. Units updated since `since`, then every
/// run started since it (children included), then decisions made since it.
pub fn export(ctx: &Ctx, now: Option<&str>, since: Option<&str>, format: &str) -> Result<i32> {
    if format != "jsonl" {
        bail!("unsupported export format '{format}' (only jsonl)");
    }
    let now = clock(now)?;
    let since = since.map(|s| parse_when(s, now)).transpose()?;
    let (_set, store) = open(ctx)?;
    let units = store.list_units()?;
    for unit in &units {
        if after(unit.updated_at, since) {
            println!("{}", serde_json::to_string(&json!({"type": "unit", "unit": unit}))?);
        }
    }
    for unit in &units {
        for run in store.runs_for_unit(&unit.id)? {
            if after(run.started, since) {
                println!("{}", serde_json::to_string(&json!({"type": "run", "run": run}))?);
            }
        }
    }
    let decisions = store.decisions(&DecisionFilter {
        since,
        ..DecisionFilter::default()
    })?;
    for dec in &decisions {
        println!("{}", serde_json::to_string(&json!({"type": "decision", "decision": dec}))?);
    }
    Ok(0)
}

/// `kads prompt render --unit X --step Y [--agent A]`: the prompt a session for this unit and step
/// would receive, with its sha256. Prompt-file changes since the last render are journaled.
pub fn prompt_render(ctx: &Ctx, now: Option<&str>, unit_id: &str, step_name: &str, agent_arg: Option<&str>) -> Result<i32> {
    let now = clock(now)?;
    let (cfg, store) = open(ctx)?;
    let unit = store.get_unit(unit_id)?.ok_or_else(|| anyhow!("no unit '{unit_id}'"))?;
    let step = cfg.step(step_name).ok_or_else(|| anyhow!("no step '{step_name}'"))?;
    let role = step.role.clone();
    let role_def = cfg
        .role(&role)
        .ok_or_else(|| anyhow!("step '{step_name}' names no role '{role}'"))?;
    // A built-in engine has no agent: its brief is the role's prompt, built from the unit (D-55).
    if matches!(role_def.engine.as_str(), "builtin:fix" | "builtin:review") && kads_job::brief::has_prompt(&cfg, &role_def.engine) {
        let text = kads_job::brief::preview_builtin(&cfg, &store, &unit, &role_def.engine)?;
        let sources: Vec<String> = compose_role(&cfg, &role, &unit.id).map_err(|e| anyhow!(e))?.parts.into_iter().map(|(s, _)| s).collect();
        print!("{text}");
        if !text.ends_with('\n') {
            println!();
        }
        println!("-- sha256: {}", kads_job::dossier::sha256_hex(text.as_bytes()));
        println!("-- sources: {}", sources.join(", "));
        return Ok(0);
    }
    let agent = match agent_arg {
        Some(a) => a.to_string(),
        None => role_def
            .agents
            .first()
            .cloned()
            .or_else(|| unit.lane.as_ref().map(|l| format!("lane:{l}")))
            .ok_or_else(|| anyhow!("role '{role}' names no agent; pass --agent"))?,
    };

    let composition = compose_detailed(&cfg, &agent, &role, Some(step_name), &unit.id).map_err(|e| anyhow!(e))?;
    let prompt_ctx = prompt_context(&store, &cfg, &unit, &role, step_name, &agent)?;

    let rendered = render_composition_in(&composition, &prompt_ctx, Some(&cfg.dir)).map_err(|e| anyhow!(e))?;
    track_prompt_changes(&store, &composition.parts, now)?;

    print!("{}", rendered.text);
    if !rendered.text.ends_with('\n') {
        println!();
    }
    println!("-- sha256: {}", rendered.sha256);
    println!("-- sources: {}", rendered.sources.join(", "));
    if let Some(variant) = &rendered.variant {
        println!("-- variant: {variant}");
    }
    Ok(0)
}

/// `kads prompt diff <run_a> <run_b>`: line diff of the two runs' prompt.md.
pub fn prompt_diff(ctx: &Ctx, run_a: i64, run_b: i64) -> Result<i32> {
    let (_set, store) = open(ctx)?;
    let a = prompt_text(&store, run_a)?;
    let b = prompt_text(&store, run_b)?;
    let diff = line_diff(&a, &b);
    if diff.is_empty() {
        println!("no difference between run {run_a} and run {run_b}");
    } else {
        println!("--- run {run_a}");
        println!("+++ run {run_b}");
        print!("{diff}");
    }
    Ok(0)
}

/// `kads config history [--since DUR]`: config and prompt changes, oldest first.
pub fn config_history(ctx: &Ctx, now: Option<&str>, since: Option<&str>) -> Result<i32> {
    let now = clock(now)?;
    let since = since.map(|s| parse_when(s, now)).transpose()?;
    let (_set, store) = open(ctx)?;
    let events = store.events(&EventFilter {
        since,
        kind: Some(EventKind::ConfigChange),
        ..EventFilter::default()
    })?;
    if events.is_empty() {
        println!("no config changes");
        return Ok(0);
    }
    for e in &events {
        let file = e.data.get("file").and_then(Value::as_str).unwrap_or("-");
        println!("{}  {}  {}", at(e.at), file, one_line(&e.summary));
        if let Some(diff) = e.data.get("diff").and_then(Value::as_str) {
            for line in diff.lines() {
                println!("    {line}");
            }
        }
    }
    Ok(0)
}

fn prompt_text(store: &Store, run_id: i64) -> Result<String> {
    let run = store.get_run(run_id)?.ok_or_else(|| anyhow!("no run {run_id}"))?;
    let dir = run.run_dir.as_deref().ok_or_else(|| anyhow!("run {run_id} has no run directory"))?;
    let path = Path::new(dir).join("prompt.md");
    fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
}

// ----- small helpers -----------------------------------------------------------------------

/// True when `t` is at or after `since`, or no `since` is given.
fn after(t: DateTime<Utc>, since: Option<DateTime<Utc>>) -> bool {
    match since {
        None => true,
        Some(s) => t >= s,
    }
}

/// The latest run that is not a child, the one a unit's list row describes.
fn top_latest(runs: &[RunRecord]) -> Option<&RunRecord> {
    runs.iter().rev().find(|r| r.parent_run.is_none())
}

/// Filters for `kads decisions`.
#[derive(Debug, Default)]
pub struct DecisionsOpts {
    pub unit: Option<String>,
    pub role: Option<String>,
    pub since: Option<String>,
    pub json: bool,
    pub report: bool,
}

/// `kads decisions`: what the decide roles decided (DESIGN-ROLES §5.4). One row per decision, or
/// with `report`, the decided children grouped by tier against what became of them.
pub fn decisions(ctx: &Ctx, now: Option<&str>, opts: &DecisionsOpts) -> Result<i32> {
    let now = clock(now)?;
    let since = opts.since.as_deref().map(|s| parse_when(s, now)).transpose()?;
    let (set, store) = open(ctx)?;
    let rows = store.decisions(&DecisionFilter {
        unit: opts.unit.clone(),
        role: opts.role.clone(),
        since,
        limit: None,
    })?;
    if opts.report {
        return decision_report(&set, &store, &rows, opts.json);
    }
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    if rows.is_empty() {
        println!("no decisions");
        return Ok(0);
    }
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|d| {
            let items = d.applied.get("items").and_then(Value::as_array).map_or(0, Vec::len);
            let merged = d.applied.get("merged").and_then(Value::as_array).map_or(0, Vec::len);
            vec![
                at(d.at),
                d.role.clone(),
                d.model.clone(),
                decision_result(d),
                items.to_string(),
                merged.to_string(),
                clip(&decision_summary(d), 70),
            ]
        })
        .collect();
    print!(
        "{}",
        table(&["AT", "ROLE", "MODEL", "RESULT", "ITEMS", "MERGED", "RATIONALE"], &body)
    );
    Ok(0)
}

/// How one decision ended: applied, a fallback (and which), or invalid.
fn decision_result(d: &DecisionRecord) -> String {
    match (d.valid, d.fallback) {
        (true, _) => "applied".to_string(),
        (false, true) => match d.applied.get("fallback").and_then(Value::as_str) {
            Some(fb) => format!("fallback {fb}"),
            None => "fallback".to_string(),
        },
        (false, false) => "invalid".to_string(),
    }
}

/// The accuracy report: every child a shown decision named, with a tier, grouped by that tier.
/// Rounds are the attempts its own steps made at work or integrate steps (runs that ended with no
/// answer are not attempts); the mean is over the
/// children that reached `complete` (the only ones with a number of rounds to accept).
fn decision_report(set: &ConfigSet, store: &Store, rows: &[DecisionRecord], json_out: bool) -> Result<i32> {
    // The figures come from kads_stages::analytics, which `kads stats` also prints.
    let groups = kads_stages::analytics::decision_accuracy(store, set, rows)?;

    let pct = |part: usize, whole: usize| if whole == 0 { "-".to_string() } else { format!("{:.0}%", 100.0 * part as f64 / whole as f64) };
    let mean = |g: &TierAccuracy| g.mean_rounds().map_or_else(|| "-".to_string(), |m| format!("{m:.2}"));
    if json_out {
        let out: Vec<Value> = groups
            .iter()
            .map(|g| {
                json!({
                    "tier": g.tier,
                    "n": g.n,
                    "completed": g.completed,
                    "complete_pct": if g.n == 0 { Value::Null } else { json!(100.0 * g.completed as f64 / g.n as f64) },
                    "mean_rounds": g.mean_rounds(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }
    if groups.is_empty() {
        println!("no decided children with a tier to report on ({} decisions shown)", rows.len());
        return Ok(0);
    }
    let body: Vec<Vec<String>> = groups
        .iter()
        .map(|g| vec![g.tier.clone(), g.n.to_string(), g.completed.to_string(), pct(g.completed, g.n), mean(g)])
        .collect();
    print!("{}", table(&["TIER", "N", "COMPLETED", "COMPLETE", "MEAN ROUNDS"], &body));
    println!(
        "n: decided children with a tier; completed: reached complete; mean rounds: work or integrate \
         attempts per completed child ({} decisions shown)",
        rows.len()
    );
    Ok(0)
}
