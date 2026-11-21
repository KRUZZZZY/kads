//! `kads lane ...`: list, show and edit lanes in lanes.toml and the lane include files under
//! lanes.d/ (D-120). An edit goes to the file that holds the lane; a new lane goes to lanes.toml.

use std::str::FromStr;

use anyhow::{bail, Result};
use kads_core::config::edit;
use kads_core::config::{ConfigSet, Lane};
use kads_core::model::{Effort, LaneKind, LaneRole};
use serde::Serialize;
use serde_json::{json, Value};

use crate::change::{commit, toml_string};
use crate::ctx::Ctx;
use crate::render::table;

const FILE: &str = "lanes.toml";

/// The file that holds lane `name`: lanes.toml, else the first lane include that has it, else
/// lanes.toml (where the edit then reports the lane as missing).
fn lane_file(ctx: &Ctx, name: &str) -> String {
    let holds = |file: &str| {
        std::fs::read_to_string(ctx.path(file)).ok().is_some_and(|text| {
            text.parse::<toml_edit::DocumentMut>().ok().is_some_and(|doc| {
                doc.get("lane")
                    .and_then(toml_edit::Item::as_array_of_tables)
                    .is_some_and(|lanes| lanes.iter().any(|t| t.get("name").and_then(|v| v.as_str()) == Some(name)))
            })
        })
    };
    std::iter::once(FILE.to_string())
        .chain(kads_core::config::lane_includes(&ctx.home))
        .find(|f| holds(f))
        .unwrap_or_else(|| FILE.to_string())
}

#[derive(Debug, Serialize)]
struct LaneRow {
    name: String,
    enabled: bool,
    role: LaneRole,
    kind: LaneKind,
    runner: String,
    account: Option<String>,
    tiers: Vec<String>,
    slot_group: String,
    max_open: u32,
    holds_slot_in_review: bool,
}

impl LaneRow {
    fn of(lane: &Lane) -> LaneRow {
        LaneRow {
            name: lane.name.clone(),
            enabled: lane.enabled,
            role: lane.role,
            kind: lane.kind,
            runner: runner_label(lane),
            account: lane.account.clone(),
            tiers: lane.tiers.clone(),
            slot_group: lane.slot_group.clone(),
            max_open: lane.max_open,
            holds_slot_in_review: lane.holds_slot_in_review,
        }
    }
}

/// The pairing name, or `model@effort` (or just `model`).
///
/// A lane without a runner (D-39) has an empty label: its agents come from the roles it serves.
pub fn runner_label(lane: &Lane) -> String {
    let Some(runner) = &lane.runner else {
        return String::new();
    };
    if let Some(p) = &runner.pairing {
        return p.clone();
    }
    match (&runner.model, runner.effort) {
        (Some(m), Some(e)) => format!("{m}@{e}"),
        (Some(m), None) => m.clone(),
        _ => String::new(),
    }
}

pub fn list(ctx: &Ctx, json: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    let rows: Vec<LaneRow> = set.lanes.lane.iter().map(LaneRow::of).collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            vec![
                r.name.clone(),
                yes_no(r.enabled),
                r.role.to_string(),
                r.kind.to_string(),
                r.runner.clone(),
                r.account.clone().unwrap_or_else(|| "-".into()),
                r.tiers.join(","),
                r.slot_group.clone(),
                r.max_open.to_string(),
                yes_no(r.holds_slot_in_review),
            ]
        })
        .collect();
    let headers = [
        "name",
        "enabled",
        "role",
        "kind",
        "runner",
        "account",
        "tiers",
        "slot_group",
        "max_open",
        "holds_slot_in_review",
    ];
    print!("{}", table(&headers, &cells));
    Ok(0)
}

fn yes_no(b: bool) -> String {
    if b { "yes" } else { "no" }.to_string()
}

/// The lane's fields, plus `models`: what each side of the lane resolves to.
pub fn show(ctx: &Ctx, name: &str) -> Result<i32> {
    let set = ctx.load_config()?;
    let Some(lane) = set.lane(name) else {
        eprintln!("no lane named {name}");
        return Ok(1);
    };
    let mut value = serde_json::to_value(lane)?;
    value["models"] = Value::Array(resolved_models(&set, lane));
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(0)
}

fn resolved_models(set: &ConfigSet, lane: &Lane) -> Vec<Value> {
    set.lane_models(lane)
        .into_iter()
        .map(|(side, model, effort)| {
            let provider = set.model_provider(&model).map(|p| p.name.clone());
            json!({ "side": side, "model": model, "effort": effort, "provider": provider })
        })
        .collect()
}

pub fn set_enabled(ctx: &Ctx, name: &str, enabled: bool) -> Result<i32> {
    let summary = format!("lane {name}: enabled = {enabled}");
    let value = if enabled { "true" } else { "false" };
    commit(ctx, &lane_file(ctx, name), Some(name), &summary, |text| {
        edit::set_lane_field(text, name, "enabled", value)
    })
}

/// `key=value` pairs, applied in order. A value that is not a TOML literal is written as a string.
pub fn set(ctx: &Ctx, name: &str, assignments: &[String]) -> Result<i32> {
    let mut pairs: Vec<(String, String)> = Vec::with_capacity(assignments.len());
    for a in assignments {
        let Some((key, value)) = a.split_once('=') else {
            bail!("bad assignment '{a}': expected key=value");
        };
        pairs.push((key.trim().to_string(), value.trim().to_string()));
    }
    let summary = format!(
        "lane {name}: {}",
        pairs
            .iter()
            .map(|(k, v)| format!("{k} = {v}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    commit(ctx, &lane_file(ctx, name), Some(name), &summary, |text| {
        let mut text = text.to_string();
        for (key, value) in &pairs {
            text = set_value(&text, name, key, value)?;
        }
        Ok(text)
    })
}

/// Set one key. If `raw` is not a TOML value, retry it as a string; the first error is reported
/// when that fails too (for example, the lane does not exist).
fn set_value(text: &str, lane: &str, key: &str, raw: &str) -> std::result::Result<String, String> {
    match edit::set_lane_field(text, lane, key, raw) {
        Ok(out) => Ok(out),
        Err(first) => edit::set_lane_field(text, lane, key, &toml_string(raw)).map_err(|_| first),
    }
}

/// What `lane add` puts in the new lane: exactly one of a pairing or a model.
pub struct Runner {
    pub pairing: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub account: Option<String>,
}

pub fn add(ctx: &Ctx, name: &str, runner: &Runner) -> Result<i32> {
    let value = match (&runner.pairing, &runner.model) {
        (Some(p), None) => {
            if runner.effort.is_some() {
                bail!("--effort goes with --model, not --pairing");
            }
            format!("{{ pairing = {} }}", toml_string(p))
        }
        (None, Some(m)) => match &runner.effort {
            Some(e) => {
                let e = Effort::from_str(e).map_err(anyhow::Error::msg)?;
                format!(
                    "{{ model = {}, effort = {} }}",
                    toml_string(m),
                    toml_string(e.as_str())
                )
            }
            None => format!("{{ model = {} }}", toml_string(m)),
        },
        _ => bail!("give exactly one of --pairing or --model"),
    };
    // The account is a lane key, not part of the runner; it is written after the lane exists.
    let summary = format!("lane {name} added (disabled)");
    let account = runner.account.clone();
    commit(ctx, FILE, Some(name), &summary, |text| {
        let text = edit::add_lane(text, name, &value)?;
        match &account {
            Some(a) => edit::set_lane_field(&text, name, "account", &toml_string(a)),
            None => Ok(text),
        }
    })
}

pub fn remove(ctx: &Ctx, name: &str) -> Result<i32> {
    commit(
        ctx,
        &lane_file(ctx, name),
        Some(name),
        &format!("lane {name} removed"),
        |text| edit::remove_lane(text, name),
    )
}

pub fn clone(ctx: &Ctx, src: &str, new: &str) -> Result<i32> {
    let summary = format!("lane {new} cloned from {src} (disabled)");
    commit(ctx, &lane_file(ctx, src), Some(new), &summary, |text| {
        edit::clone_lane(text, src, new)
    })
}
