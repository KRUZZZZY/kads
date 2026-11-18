//! `kads submit`, `kads unit move`, and the pipeline part of `kads why --unit`: the command-line
//! face of the step router in `kads_job::pipeline` (DESIGN-ROLES §4).

use std::io::Read;

use anyhow::Result;
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState};
use kads_core::config::RoleKind;
use kads_core::records::Unit;
use kads_core::timeutil::fmt_local_full;
use kads_job::{human, pipeline};
use kads_store::{EventFilter, Store};
use serde_json::Value;

use crate::ctx::Ctx;
use crate::dispatch_cmds::parse_now;

/// Submit a unit to the manual trigger for `kind`. Prints the new unit id.
pub fn submit(ctx: &Ctx, now_arg: Option<&str>, kind: &str, target: &str, json_stdin: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    let mut store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let extra = if json_stdin {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        match serde_json::from_str::<Value>(&text) {
            Ok(value @ (Value::Object(_) | Value::Null)) => value,
            Ok(_) => {
                eprintln!("--json-stdin: the input must be a JSON object");
                return Ok(1);
            }
            Err(e) => {
                eprintln!("--json-stdin: {e}");
                return Ok(1);
            }
        }
    } else {
        Value::Null
    };
    match pipeline::submit(&mut store, &set, kind, target, now, extra) {
        Ok(id) => {
            println!("{id}");
            // D-89: say when intake did not queue it, so a duplicate is never a silent no-op.
            if let Some(u) = store.get_unit(&id)? {
                if let Some(rec) = u.data.get("intake").filter(|r| r.get("decision").and_then(Value::as_str) != Some("queued")) {
                    eprintln!(
                        "intake: {} ({})",
                        rec.get("decision").and_then(Value::as_str).unwrap_or("?"),
                        rec.get("reason").and_then(Value::as_str).unwrap_or("")
                    );
                }
            }
            Ok(0)
        }
        Err(e) => {
            eprintln!("{e:#}");
            Ok(1)
        }
    }
}

/// `kads resolve <unit> <outcome> [--note TEXT]`: resolve a unit held for a person. `--list` shows the
/// units awaiting one. Exit 1 when the outcome is not one the unit was parked with (nothing is
/// written then), or when the unit is not awaiting a person.
pub fn resolve(
    ctx: &Ctx,
    now_arg: Option<&str>,
    unit: Option<&str>,
    outcome: Option<&str>,
    note: Option<&str>,
    list: bool,
) -> Result<i32> {
    let set = ctx.load_config()?;
    let mut store = ctx.open_store(&set)?;
    if list {
        let rows = human::awaiting(&store)?;
        if rows.is_empty() {
            println!("no unit is awaiting a person");
            return Ok(0);
        }
        for row in rows {
            println!(
                "{}  step {}  role {}  since {}  outcomes: {}  {}",
                row.unit,
                row.step,
                row.role,
                row.since,
                row.outcomes.join(", "),
                row.title
            );
        }
        return Ok(0);
    }
    let (Some(unit), Some(outcome)) = (unit, outcome) else {
        eprintln!("usage: kads resolve <unit> <outcome> [--note TEXT], or kads resolve --list");
        return Ok(1);
    };
    let now = parse_now(now_arg)?;
    let runs_root = ctx.home.join(&set.repo.paths.state_dir).join(&set.repo.paths.runs_dir);
    let who = std::env::var("USER")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| "operator".to_string());
    match human::resolve(&mut store, &set, &runs_root, unit, outcome, note.unwrap_or(""), &who, now) {
        Ok(done) => {
            println!("unit {unit}: {outcome} -> {}/{} (run {})", done.placed.step, done.placed.state, done.run_id);
            Ok(0)
        }
        Err(e) => {
            eprintln!("{e:#}");
            Ok(1)
        }
    }
}

/// Operator move of a pipeline unit to a step (or a terminal). Gates are not evaluated.
pub fn unit_move(ctx: &Ctx, now_arg: Option<&str>, id: &str, step: &str, state: &str, reason: &str) -> Result<i32> {
    let set = ctx.load_config()?;
    let mut store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let state: StepState = match state.parse() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };
    match pipeline::operator_move(&mut store, &set, id, step, state, reason, now) {
        Ok(placed) => {
            println!("unit {id}: now at {}/{}", placed.step, placed.state);
            Ok(0)
        }
        Err(e) => {
            eprintln!("{e:#}");
            Ok(1)
        }
    }
}

/// The pipeline part of `kads why --unit`: pipeline, step, state, the step's role and kind, the
/// round counts, and the last gate evaluated for the unit. `None` for a unit with no explicit step.
pub fn step_section(store: &Store, cfg: &ConfigSet, unit: &Unit) -> Result<Option<String>> {
    let Some(step) = unit.step.as_deref() else {
        return Ok(None);
    };
    let mut out = String::from("\npipeline:\n");
    let mut row = |key: &str, value: &str| out.push_str(&format!("  {key:<12} {value}\n"));
    row("pipeline", unit.pipeline.as_deref().unwrap_or("-"));
    row("step", step);
    row("state", unit.state.map_or("-", |s| s.as_str()));
    let role = match cfg.step(step) {
        Some(def) => match cfg.role(&def.role) {
            Some(role) => format!("{} (kind {})", def.role, format!("{:?}", role.kind).to_lowercase()),
            None => format!("{} (not in roles.toml)", def.role),
        },
        None => "- (not a declared step)".to_string(),
    };
    row("role", &role);
    if cfg.step(step).and_then(|def| cfg.role(&def.role)).is_some_and(|r| r.kind == RoleKind::Check) {
        row("note", "check steps run inline each supervisor cycle");
    }
    if human::is_awaiting(unit) {
        row("note", &format!("awaiting a person: kads resolve {} <outcome>", unit.id));
    }
    let mut rounds: Vec<String> = unit
        .data
        .get("step_rounds")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| format!("{k}={v}")).collect())
        .unwrap_or_default();
    rounds.sort();
    row("rounds", &if rounds.is_empty() { "-".to_string() } else { rounds.join(", ") });

    let events = store.events(&EventFilter {
        unit: Some(unit.id.clone()),
        kind: Some(EventKind::UnitStatus),
        ..Default::default()
    })?;
    match events.iter().rev().find(|e| e.data.get("gate").is_some_and(Value::is_object)) {
        Some(event) => {
            let gate = &event.data["gate"];
            let decision = gate["decision"].as_str().unwrap_or("-");
            let to = event.data.get("to_step").and_then(Value::as_str).unwrap_or("-");
            row(
                "last gate",
                &format!(
                    "{to}: `{}` = {} ({decision}), {}",
                    gate["expr"].as_str().unwrap_or("-"),
                    gate["result"],
                    fmt_local_full(event.at)
                ),
            );
        }
        None => row("last gate", "none recorded"),
    }
    Ok(Some(out))
}
