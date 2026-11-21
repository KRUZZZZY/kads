//! The task card: one unit's dossier as people read it. `kads task` prints it (text, Markdown or
//! JSON), and the terminal and GUI Tasks views show the text form. Read-only.
//!
//! [`task_card`] is the shared entry point. [`task_json`] is the JSON dossier. The Markdown card
//! shows run directories relative to the home, which is `cfg.dir`: the directory the config set
//! was loaded from.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::{DecisionRecord, EventRecord, RunChild, RunRecord, Unit};
use kads_core::timeutil::fmt_duration;
use kads_store::{DecisionFilter, EventFilter, Store};
use serde_json::{json, Value};

use crate::dossier::legacy_dossier;

/// The two text forms of a task card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// The plain dossier, as `kads task` prints by default.
    Text,
    /// The Markdown task card, as `kads task --md` prints.
    Md,
}

/// One unit's card in the given format. Errors when the unit does not exist.
pub fn task_card(store: &Store, cfg: &ConfigSet, unit_id: &str, format: Format) -> Result<String> {
    let data = load(store, unit_id)?;
    let card = match format {
        Format::Text => text_view(&data),
        Format::Md => md_view(&data, &cfg.dir),
    };
    // D-106 / D-107: what the unit waits for, when a strength floor or the reviewer rule holds it.
    Ok(match kads_dispatch::strength::unit_wait_text(cfg, &data.unit) {
        Some(text) if format == Format::Text => format!("{card}\nwaiting: {text}\n"),
        Some(text) => format!("{card}\n**Waiting:** {text}\n"),
        None => card,
    })
}

/// One unit's JSON dossier (`kads task --json`). Errors when the unit does not exist.
pub fn task_json(store: &Store, unit_id: &str) -> Result<Value> {
    Ok(json_view(&load(store, unit_id)?))
}

/// Everything one unit's dossier shows.
struct TaskData {
    unit: Unit,
    /// All runs of the unit, in id order (children included).
    runs: Vec<RunRecord>,
    /// Child links of this unit's runs, with the child run when it exists.
    children: Vec<(RunChild, Option<RunRecord>)>,
    /// Child units of this unit: a fan-out's children, such as the findings of a scan.
    unit_children: Vec<Unit>,
    decisions: Vec<DecisionRecord>,
    events: Vec<EventRecord>,
    /// The legacy dossier, when the unit has no runs.
    legacy: Option<Value>,
}

impl TaskData {
    /// Runs that are not children of another run of this unit, in id order.
    fn top_runs(&self) -> Vec<&RunRecord> {
        let ids: Vec<i64> = self.runs.iter().map(|r| r.id).collect();
        self.runs
            .iter()
            .filter(|r| match r.parent_run {
                None => true,
                Some(p) => !ids.contains(&p),
            })
            .collect()
    }

    fn children_of(&self, run_id: i64) -> Vec<&(RunChild, Option<RunRecord>)> {
        self.children.iter().filter(|(link, _)| link.parent_run == run_id).collect()
    }
}


fn load(store: &Store, id: &str) -> Result<TaskData> {
    let unit = store.get_unit(id)?.ok_or_else(|| anyhow!("no unit '{id}'"))?;
    let runs = store.runs_for_unit(id)?;
    let mut children = Vec::new();
    for run in &runs {
        for link in store.run_children(run.id)? {
            let child = store.get_run(link.child_run)?;
            children.push((link, child));
        }
    }
    let unit_children = store.children_of(id)?;
    let decisions = store.decisions(&DecisionFilter {
        unit: Some(id.to_string()),
        ..DecisionFilter::default()
    })?;
    let events = store.events(&EventFilter {
        unit: Some(id.to_string()),
        ..EventFilter::default()
    })?;
    let legacy = if runs.is_empty() { Some(legacy_dossier(store, id)?) } else { None };
    Ok(TaskData { unit, runs, children, unit_children, decisions, events, legacy })
}

fn json_view(d: &TaskData) -> Value {
    json!({
        "unit": d.unit,
        "runs": d.top_runs(),
        "children": d.children.iter().map(|(link, run)| json!({"link": link, "run": run})).collect::<Vec<_>>(),
        "unit_children": d.unit_children,
        "decisions": d.decisions,
        "events": d.events,
        "legacy": d.legacy,
    })
}

fn text_view(d: &TaskData) -> String {
    let u = &d.unit;
    let mut o = String::new();
    o.push_str(&format!("{}  {}  {}\n", u.id, u.kind, one_line(&u.title)));
    match &u.pipeline {
        Some(p) => o.push_str(&format!(
            "pipeline  {p}  step {}  state {}\n",
            u.step.as_deref().unwrap_or("-"),
            state_of(u)
        )),
        None => o.push_str(&format!("status    {}{}\n", u.status.as_str(), reason_suffix(u))),
    }
    o.push_str(&format!(
        "lane {}  tier {}  pct {}  created {}\n",
        or_dash(u.lane.as_deref()),
        or_dash(u.tier.as_deref()),
        u.pct.map_or("-".to_string(), |p| format!("{p:.2}")),
        at(u.created_at)
    ));

    o.push('\n');
    if let Some(legacy) = &d.legacy {
        o.push_str("no runs recorded; legacy dossier\n");
        let sessions = legacy["sessions"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        if sessions.is_empty() {
            o.push_str("  (no sessions)\n");
        }
        for s in sessions {
            o.push_str(&format!(
                "  session {}  model={}  state={}  cost={}  started {}\n",
                str_of(&s["purpose"]),
                str_of(&s["model"]),
                str_of(&s["state"]),
                money(s["cost_usd"].as_f64()),
                str_of(&s["started"])
            ));
        }
    } else {
        o.push_str("timeline:\n");
        for (i, run) in d.top_runs().into_iter().enumerate() {
            o.push_str(&format!("  {:02} {}\n", i + 1, run_line(run)));
            for (link, child) in d.children_of(run.id) {
                let detail = match child {
                    Some(c) => format!("model={} state={} cost={}", model_of(c), c.state, money(cost_of(c))),
                    None => "(run missing)".to_string(),
                };
                o.push_str(&format!(
                    "       child {}  mode={} source={}  {detail}\n",
                    link.name, link.mode, link.source
                ));
            }
        }
    }

    if !d.unit_children.is_empty() {
        o.push_str("\nchildren:\n");
        for c in &d.unit_children {
            o.push_str(&format!("  {}  {}  step {}  state {}\n", c.id, one_line(&c.title), c.step.as_deref().unwrap_or("-"), state_of(c)));
        }
    }

    if !d.decisions.is_empty() {
        o.push_str("\ndecisions:\n");
        for dec in &d.decisions {
            o.push_str(&format!(
                "  run {}  {}  {}  {}{}  {}\n",
                dec.run.map_or("-".to_string(), |r| r.to_string()),
                dec.role,
                dec.model,
                if dec.valid { "valid" } else { "invalid" },
                if dec.fallback { " fallback" } else { "" },
                clip(&decision_summary(dec), 100)
            ));
        }
    }

    let key: Vec<&EventRecord> = d.events.iter().filter(|e| is_key(e)).collect();
    if !key.is_empty() {
        o.push_str("\nevents:\n");
        for e in key {
            o.push_str(&format!("  {}  {}  {}\n", at(e.at), e.kind, one_line(&e.summary)));
        }
    }
    o
}

fn md_view(d: &TaskData, home: &Path) -> String {
    let u = &d.unit;
    let mut o = String::new();
    o.push_str(&format!("# {} ({})\n\n", one_line(&u.title), u.id));
    o.push_str("| Field | Value |\n|---|---|\n");
    let mut row = |k: &str, v: String| o.push_str(&format!("| {k} | {} |\n", v.replace('|', "\\|")));
    row("Unit", format!("`{}`", u.id));
    row("Kind", u.kind.as_str().to_string());
    row("Pipeline", or_dash(u.pipeline.as_deref()));
    row("Status", unit_status(u));
    row("Lane", or_dash(u.lane.as_deref()));
    row("Tier", or_dash(u.tier.as_deref()));
    row("Created", at(u.created_at));
    row("Updated", at(u.updated_at));

    o.push_str("\n## Timeline\n\n");
    if let Some(legacy) = &d.legacy {
        let sessions = legacy["sessions"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        if sessions.is_empty() {
            o.push_str("_No runs or sessions recorded._\n");
        }
        for (i, s) in sessions.iter().enumerate() {
            let mut parts = vec![str_of(&s["purpose"]), str_of(&s["model"]), str_of(&s["state"])];
            if let Some(c) = s["cost_usd"].as_f64() {
                parts.push(format!("${c:.2}"));
            }
            o.push_str(&format!("{}. {}\n", i + 1, parts.join(" — ")));
        }
    } else if d.top_runs().is_empty() {
        o.push_str("_No runs recorded._\n");
    } else {
        for (i, run) in d.top_runs().into_iter().enumerate() {
            o.push_str(&format!("{}. {}\n", i + 1, md_step(run)));
            for (link, child) in d.children_of(run.id) {
                let model = child.as_ref().map_or("-".to_string(), model_of);
                let cost = child.as_ref().and_then(cost_of).map_or(String::new(), |c| format!(" — ${c:.2}"));
                o.push_str(&format!("   - {} ({}, {model}){cost}\n", link.name, link.mode));
            }
        }
    }

    if !d.unit_children.is_empty() {
        o.push_str("\n## Children\n\n");
        for c in &d.unit_children {
            o.push_str(&format!(
                "- `{}` — {} — {} / {}\n",
                c.id,
                one_line(&c.title),
                c.step.as_deref().unwrap_or("-"),
                state_of(c)
            ));
        }
    }

    o.push_str("\n## Outcome\n\n");
    o.push_str(&format!("- Unit status: {}\n", unit_status(u)));
    match &d.legacy {
        Some(legacy) => o.push_str(&format!(
            "- Outcome: {}\n",
            legacy["outcome"].as_str().unwrap_or("-")
        )),
        None => match d.top_runs().last() {
            Some(r) => o.push_str(&format!(
                "- Last step: {} {} ({})\n",
                r.step,
                r.state,
                r.outcome.as_deref().unwrap_or("-")
            )),
            None => o.push_str("- Last step: none\n"),
        },
    }

    o.push_str("\n## Runs\n\n");
    if d.runs.is_empty() {
        o.push_str("- none\n");
    }
    for r in &d.runs {
        o.push_str(&format!(
            "- {} `{}`\n",
            r.step,
            r.run_dir.as_deref().map_or("-".to_string(), |dir| home_relative(dir, home))
        ));
    }
    o
}

/// A run directory as shown in a card: relative to the instance home when it lies under it, so the
/// card does not carry the machine's absolute paths. A path outside the home is printed unchanged.
fn home_relative(dir: &str, home: &Path) -> String {
    let path = Path::new(dir);
    let canonical = fs::canonicalize(home).ok();
    let rel = path
        .strip_prefix(home)
        .ok()
        .or_else(|| canonical.as_deref().and_then(|c| path.strip_prefix(c).ok()));
    rel.map_or_else(|| dir.to_string(), |r| r.display().to_string())
}

/// One numbered Markdown timeline entry: `scan — luna-scanner — done — 3 findings — $0.42`.
fn md_step(r: &RunRecord) -> String {
    let mut parts = vec![
        r.step.clone(),
        r.agent.clone(),
        r.outcome.clone().unwrap_or_else(|| r.state.clone()),
    ];
    if let Some(s) = r.record.get("summary").and_then(Value::as_str) {
        parts.push(s.to_string());
    }
    if let Some(c) = cost_of(r) {
        parts.push(format!("${c:.2}"));
    }
    parts.join(" — ")
}


fn is_key(e: &EventRecord) -> bool {
    matches!(e.kind, EventKind::UnitStatus | EventKind::Verdict | EventKind::Gate)
}

fn run_line(r: &RunRecord) -> String {
    format!(
        "{}  run {}  role={} agent={} lane={} state={} outcome={} dur={} cost={} tokens={} model={} prompt={} variant={}",
        r.step,
        r.id,
        r.role,
        r.agent,
        or_dash(r.lane.as_deref()),
        r.state,
        or_dash(r.outcome.as_deref()),
        run_duration(r),
        money(cost_of(r)),
        tokens_of(r),
        model_of(r),
        short_sha(r),
        or_dash(r.variant.as_deref()),
    )
}

fn run_duration(r: &RunRecord) -> String {
    match r.finished {
        Some(f) => fmt_duration(f - r.started),
        None => "running".to_string(),
    }
}

pub fn cost_of(r: &RunRecord) -> Option<f64> {
    r.record.get("cost_usd").and_then(Value::as_f64)
}

pub fn model_of(r: &RunRecord) -> String {
    r.record.get("model").and_then(Value::as_str).unwrap_or("-").to_string()
}

fn tokens_of(r: &RunRecord) -> String {
    let input = r.record.pointer("/tokens/input").and_then(Value::as_u64);
    let output = r.record.pointer("/tokens/output").and_then(Value::as_u64);
    match (input, output) {
        (None, None) => "-".to_string(),
        _ => format!("{}/{}", num(input), num(output)),
    }
}

fn num(n: Option<u64>) -> String {
    n.map_or("-".to_string(), |n| n.to_string())
}

fn short_sha(r: &RunRecord) -> String {
    r.prompt_sha
        .clone()
        .or_else(|| r.record.pointer("/prompt/sha256").and_then(Value::as_str).map(str::to_string))
        .map_or("-".to_string(), |s| s.chars().take(8).collect())
}

pub fn money(c: Option<f64>) -> String {
    c.map_or("-".to_string(), |c| format!("${c:.2}"))
}

pub fn decision_summary(d: &DecisionRecord) -> String {
    if d.rationale.trim().is_empty() {
        d.raw_output.lines().next().unwrap_or("").to_string()
    } else {
        one_line(&d.rationale)
    }
}

pub fn state_of(u: &Unit) -> &'static str {
    u.state.map_or("-", |s| s.as_str())
}

fn unit_status(u: &Unit) -> String {
    match &u.pipeline {
        Some(_) => format!("{} / {}", u.step.as_deref().unwrap_or("-"), state_of(u)),
        None => format!("{}{}", u.status.as_str(), reason_suffix(u)),
    }
}

fn reason_suffix(u: &Unit) -> String {
    if u.status_reason.trim().is_empty() {
        String::new()
    } else {
        format!(" ({})", one_line(&u.status_reason))
    }
}

pub fn or_dash(v: Option<&str>) -> String {
    match v {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "-".to_string(),
    }
}

pub fn str_of(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}...")
    }
}

pub fn at(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M:%SZ").to_string()
}

