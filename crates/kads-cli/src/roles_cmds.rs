//! `kads role`, `kads agent`, `kads step`, `kads pipeline`: the roles model (agents.toml,
//! roles.toml, pipeline.toml). Every edit goes through `change::commit` or `change::commit_many`,
//! so it is validated before anything is written.
//!
//! roles.toml and pipeline.toml are a pair: validation refuses one without the other. The first
//! role, step or pipeline edit therefore creates the missing partner as well. When neither file
//! exists the embedded classic pipeline is in force (D-26); the first such edit writes the classic
//! pair to disk and applies the edit on top of it (D-37), so the flow can be built up from there.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use anyhow::{bail, Result};
use chrono::Local;
use kads_core::config::edit;
use kads_core::config::pipeline::{PipelineFile, Step};
use kads_core::config::{parse_file, ConfigSet, Runner};
use kads_core::diff::line_diff;
use kads_core::model::{Effort, EventKind};
use kads_core::records::EventRecord;
use serde_json::json;

use crate::change::{commit, commit_many, toml_string};
use crate::ctx::Ctx;
use crate::render::table;

const AGENTS: &str = "agents.toml";
const ROLES: &str = "roles.toml";
const PIPELINE: &str = "pipeline.toml";

/// Written to a new pipeline.toml that has to exist beside a new roles.toml. Empty flow, so it
/// runs nothing until steps are added.
const PIPELINE_SEED: &str = "[pipeline]\nname = \"custom\"\nentry = []\n";

// ---- shared helpers -----------------------------------------------------------------------

/// `key=value` pairs, split at the first `=`.
fn parse_assignments(items: &[String]) -> Result<Vec<(String, String)>> {
    items
        .iter()
        .map(|a| match a.split_once('=') {
            Some((k, v)) => Ok((k.trim().to_string(), v.trim().to_string())),
            None => bail!("bad assignment '{a}': expected key=value"),
        })
        .collect()
}

/// `outcome=target` pairs for `--next`.
fn parse_nexts(items: &[String]) -> Result<Vec<(String, String)>> {
    items
        .iter()
        .map(|a| match a.split_once('=') {
            Some((o, t)) if !o.trim().is_empty() && !t.trim().is_empty() => {
                Ok((o.trim().to_string(), t.trim().to_string()))
            }
            _ => bail!("bad --next '{a}': expected outcome=target"),
        })
        .collect()
}

fn summary_of(pairs: &[(String, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join(", ")
}

/// Apply each assignment with `set`. A value that is not a TOML literal is retried as a string,
/// as `kads lane set` does.
fn apply_assignments(
    text: &str,
    pairs: &[(String, String)],
    set: impl Fn(&str, &str, &str) -> std::result::Result<String, String>,
) -> std::result::Result<String, String> {
    let mut text = text.to_string();
    for (key, value) in pairs {
        text = match set(&text, key, value) {
            Ok(out) => out,
            Err(first) => set(&text, key, &toml_string(value)).map_err(|_| first)?,
        };
    }
    Ok(text)
}

/// Edit `target`, which is roles.toml or pipeline.toml. With neither file on disk the classic pair
/// is materialised first ([`commit_classic`]). Otherwise the partner is created when it does not
/// exist yet, since validation needs both.
fn commit_pair(
    ctx: &Ctx,
    target: &str,
    summary: &str,
    change: impl FnOnce(&str) -> std::result::Result<String, String>,
) -> Result<i32> {
    if !ctx.path(ROLES).exists() && !ctx.path(PIPELINE).exists() {
        return commit_classic(ctx, target, summary, change);
    }
    let (partner, seed) = if target == ROLES { (PIPELINE, PIPELINE_SEED) } else { (ROLES, "") };
    let create_partner = !ctx.path(partner).exists();
    let summary = if create_partner { format!("{summary} (created {partner})") } else { summary.to_string() };
    commit_many(ctx, target, None, &summary, |old| {
        let new = change(old)?;
        let mut out = vec![(target.to_string(), new)];
        if create_partner {
            out.push((partner.to_string(), seed.to_string()));
        }
        Ok(out)
    })
}

/// The first role, step or pipeline edit of a home that has neither roles.toml nor pipeline.toml
/// (D-37). The embedded classic pair is written as real files and `change` is applied to `target`
/// on top of it. Both files are validated together and written only when the result is valid.
/// Each file gets its own `config_change` event, whose diff is against the file's absence.
fn commit_classic(
    ctx: &Ctx,
    target: &str,
    summary: &str,
    change: impl FnOnce(&str) -> std::result::Result<String, String>,
) -> Result<i32> {
    let date = Local::now().format("%Y-%m-%d").to_string();
    let (classic_roles, classic_pipeline) = edit::classic_files(&date);
    let base = if target == ROLES { &classic_roles } else { &classic_pipeline };
    let edited = match change(base) {
        Ok(text) => text,
        Err(msg) => {
            eprintln!("{target}: {msg}");
            return Ok(1);
        }
    };
    let writes = if target == ROLES {
        vec![(ROLES.to_string(), edited), (PIPELINE.to_string(), classic_pipeline)]
    } else {
        vec![(ROLES.to_string(), classic_roles), (PIPELINE.to_string(), edited)]
    };
    let set = match edit::apply_edits(&ctx.home, &writes) {
        Ok(set) => set,
        Err(errs) => {
            for e in &errs {
                eprintln!("{e}");
            }
            eprintln!("{target} not changed");
            return Ok(1);
        }
    };
    let summary = format!("{summary} (first roles.toml and pipeline.toml: written from the classic pipeline)");
    let store = ctx.open_store(&set)?;
    let mut diffs = Vec::with_capacity(writes.len());
    for (name, text) in &writes {
        let diff = line_diff("", text);
        let rec = EventRecord::new(EventKind::ConfigChange, "operator", summary.as_str())
            .data(json!({ "file": name, "diff": diff }));
        store.append_event(&rec)?;
        diffs.push(diff);
    }
    println!("{summary}");
    for diff in &diffs {
        print!("{diff}");
    }
    Ok(0)
}

/// A warning, not an error, when a role no step runs yet: adding it is allowed, and a step that
/// names it makes it run.
fn warn_if_unused_role(ctx: &Ctx, name: &str) -> Result<()> {
    let set = ctx.load_config()?;
    if !set.pipeline.step.iter().any(|s| s.role == name) {
        eprintln!("warning: no step uses role {name} yet");
    }
    Ok(())
}

fn kind_name(kind: kads_core::config::RoleKind) -> &'static str {
    use kads_core::config::RoleKind::*;
    match kind {
        Scan => "scan",
        Decide => "decide",
        Work => "work",
        Review => "review",
        Check => "check",
        Integrate => "integrate",
        Supervise => "supervise",
        Human => "human",
    }
}

/// `pairing:<p>`, `model@effort`, or `model`.
fn runner_text(r: &Runner) -> String {
    if let Some(p) = &r.pairing {
        return format!("pairing:{p}");
    }
    match (&r.model, r.effort) {
        (Some(m), Some(e)) => format!("{m}@{}", e.as_str()),
        (Some(m), None) => m.clone(),
        _ => String::new(),
    }
}

// ---- roles --------------------------------------------------------------------------------

pub fn role_list(ctx: &Ctx) -> Result<i32> {
    let set = ctx.load_config()?;
    if set.classic_default {
        println!("(classic default roles: no roles.toml/pipeline.toml)");
    }
    let cells: Vec<Vec<String>> = set
        .roles
        .role
        .iter()
        .map(|r| {
            vec![
                r.name.clone(),
                kind_name(r.kind).to_string(),
                if r.agents.is_empty() { "-".to_string() } else { r.agents.join(",") },
                r.engine.clone(),
                set.role_outcomes(r).join(","),
            ]
        })
        .collect();
    print!("{}", table(&["name", "kind", "agents", "engine", "outcomes"], &cells));
    Ok(0)
}

pub fn role_show(ctx: &Ctx, name: &str) -> Result<i32> {
    let set = ctx.load_config()?;
    let Some(role) = set.role(name) else {
        eprintln!("no role named {name}");
        return Ok(1);
    };
    let mut value = serde_json::to_value(role)?;
    // The outcomes the engine enforces: the role's own, else its output schema's enum, else the kind's.
    value["declared_outcomes"] = json!(set.role_outcomes(role));
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(0)
}

/// The fields of `role add`. `command` is the argv for engine `command`.
pub struct RoleAdd<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub agent: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub output: Option<&'a str>,
    pub engine: Option<&'a str>,
    pub command: &'a [String],
}

pub fn role_add(ctx: &Ctx, spec: RoleAdd<'_>) -> Result<i32> {
    let RoleAdd { name, kind, agent, prompt, output, engine, command } = spec;
    // A human role has no engine and no agents: a person resolves it. Refused before any write.
    let human = kind == "human";
    if human {
        if agent.is_some() {
            bail!("kind human takes no agent: a person resolves it (drop --agent)");
        }
        if engine.is_some_and(|e| !e.is_empty()) || !command.is_empty() {
            bail!("kind human has no engine or command (drop --engine and --command)");
        }
    }
    // A command is the argv of engine `command`; given alone, it selects that engine.
    let engine = match engine {
        Some(e) => e.to_string(),
        None if !command.is_empty() => "command".to_string(),
        None => String::new(),
    };
    if !command.is_empty() && engine != "command" {
        bail!("--command needs engine command, not {engine}");
    }
    let summary = format!("role {name} added (kind {kind})");
    let code = commit_pair(ctx, ROLES, &summary, |text| {
        let mut out = edit::add_role(text, name, kind, if human { None } else { agent })?;
        if human {
            // Written explicitly: the default engine is generic, which a human role may not name.
            out = edit::set_role_field(&out, name, "engine", &toml_string(""))?;
        } else if !engine.is_empty() {
            out = edit::set_role_field(&out, name, "engine", &toml_string(&engine))?;
        }
        if !command.is_empty() {
            let argv: Vec<String> = command.iter().map(|a| toml_string(a)).collect();
            out = edit::set_role_field(&out, name, "command", &format!("[{}]", argv.join(", ")))?;
        }
        if let Some(p) = prompt {
            out = edit::set_role_field(&out, name, "prompt", &toml_string(p))?;
        }
        if let Some(o) = output {
            out = edit::set_role_field(&out, name, "output", &toml_string(o))?;
        }
        Ok(out)
    })?;
    if code == 0 {
        warn_if_unused_role(ctx, name)?;
    }
    Ok(code)
}

pub fn role_clone(ctx: &Ctx, src: &str, new: &str) -> Result<i32> {
    commit_pair(ctx, ROLES, &format!("role {new} cloned from {src}"), |text| {
        edit::clone_role(text, src, new)
    })
}

pub fn role_rm(ctx: &Ctx, name: &str) -> Result<i32> {
    commit_pair(ctx, ROLES, &format!("role {name} removed"), |text| edit::remove_role(text, name))
}

pub fn role_set(ctx: &Ctx, name: &str, assignments: &[String]) -> Result<i32> {
    let pairs = parse_assignments(assignments)?;
    let summary = format!("role {name}: {}", summary_of(&pairs));
    commit_pair(ctx, ROLES, &summary, |text| {
        apply_assignments(text, &pairs, |t, k, v| edit::set_role_field(t, name, k, v))
    })
}

// ---- agents -------------------------------------------------------------------------------

pub fn agent_list(ctx: &Ctx) -> Result<i32> {
    let set = ctx.load_config()?;
    let cells: Vec<Vec<String>> = set
        .agents
        .agent
        .iter()
        .map(|a| {
            vec![
                a.name.clone(),
                runner_text(&a.runner),
                a.account.clone().unwrap_or_else(|| "-".into()),
                a.subagent.len().to_string(),
                a.sandbox.clone().unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    print!("{}", table(&["name", "runner", "account", "subagents", "sandbox"], &cells));
    Ok(0)
}

/// The agent as the engine sees it: `pairing:<p>` and `lane:<l>` expanded, subagents included.
pub fn agent_show(ctx: &Ctx, name: &str) -> Result<i32> {
    let set = ctx.load_config()?;
    let Some(agent) = set.agent_view(name) else {
        eprintln!("no agent named {name}");
        return Ok(1);
    };
    println!("{}", serde_json::to_string_pretty(&agent)?);
    Ok(0)
}

pub struct AgentRunner {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub pairing: Option<String>,
    pub account: Option<String>,
}

pub fn agent_add(ctx: &Ctx, name: &str, spec: &AgentRunner) -> Result<i32> {
    let runner = match (&spec.model, &spec.pairing) {
        (Some(m), None) => match &spec.effort {
            Some(e) => {
                let e = Effort::from_str(e).map_err(anyhow::Error::msg)?;
                format!("{{ model = {}, effort = {} }}", toml_string(m), toml_string(e.as_str()))
            }
            None => format!("{{ model = {} }}", toml_string(m)),
        },
        (None, Some(p)) => {
            if spec.effort.is_some() {
                bail!("--effort goes with --model, not --pairing");
            }
            format!("{{ pairing = {} }}", toml_string(p))
        }
        _ => bail!("give exactly one of --model or --pairing"),
    };
    commit(ctx, AGENTS, None, &format!("agent {name} added"), |text| {
        let out = edit::add_agent(text, name, &runner)?;
        match &spec.account {
            Some(a) => edit::set_agent_field(&out, name, "account", &toml_string(a)),
            None => Ok(out),
        }
    })
}

pub fn agent_clone(ctx: &Ctx, src: &str, new: &str) -> Result<i32> {
    commit(ctx, AGENTS, None, &format!("agent {new} cloned from {src}"), |text| {
        edit::clone_agent(text, src, new)
    })
}

pub fn agent_rm(ctx: &Ctx, name: &str) -> Result<i32> {
    commit(ctx, AGENTS, None, &format!("agent {name} removed"), |text| edit::remove_agent(text, name))
}

pub fn agent_set(ctx: &Ctx, name: &str, assignments: &[String]) -> Result<i32> {
    let pairs = parse_assignments(assignments)?;
    let summary = format!("agent {name}: {}", summary_of(&pairs));
    commit(ctx, AGENTS, None, &summary, |text| {
        apply_assignments(text, &pairs, |t, k, v| edit::set_agent_field(t, name, k, v))
    })
}

// ---- steps --------------------------------------------------------------------------------

/// A step with no route into another declared step: where a unit leaves the flow.
fn is_terminal(set: &ConfigSet, step: &Step) -> bool {
    !step
        .next
        .values()
        .chain(std::iter::once(&step.r#else))
        .any(|t| set.step(t).is_some())
}

pub fn step_list(ctx: &Ctx) -> Result<i32> {
    let set = ctx.load_config()?;
    let cells: Vec<Vec<String>> = set
        .pipeline
        .step
        .iter()
        .map(|s| {
            let routes: Vec<String> = s.next.iter().map(|(o, t)| format!("{o}->{t}")).collect();
            vec![
                s.name.clone(),
                s.role.clone(),
                s.lane.clone().unwrap_or_else(|| "-".into()),
                if routes.is_empty() { "-".into() } else { routes.join(" ") },
            ]
        })
        .collect();
    print!("{}", table(&["name", "role", "lane", "next"], &cells));
    Ok(0)
}

pub fn step_add(
    ctx: &Ctx,
    name: &str,
    role: &str,
    after: Option<&str>,
    nexts: &[String],
    froms: &[String],
) -> Result<i32> {
    let routes = parse_nexts(nexts)?;
    let sources = parse_froms(froms)?;
    let summary = format!("step {name} added (role {role})");
    // Routes of the source outcomes that the edit changes, reported after a successful write.
    let mut rerouted: Vec<String> = Vec::new();
    let code = commit_pair(ctx, PIPELINE, &summary, |text| {
        let mut out = edit::add_step(text, name, role, after)?;
        for (outcome, target) in &routes {
            out = edit::set_step_field(&out, name, &format!("next.{outcome}"), &toml_string(target))?;
        }
        // Each --from routes an existing step's outcome into the new step. An unknown step is
        // refused by set_step_field; an outcome the role does not declare is refused by the
        // validation that follows the edit.
        for (step, outcome) in &sources {
            if let Some(old) = current_route(&out, step, outcome) {
                if old != name {
                    rerouted.push(format!("{step}.{outcome} routed to {old}; now routes to {name}"));
                }
            }
            out = edit::set_step_field(&out, step, &format!("next.{outcome}"), &toml_string(name))?;
        }
        Ok(out)
    })?;
    if code == 0 {
        for line in &rerouted {
            eprintln!("warning: {line}");
        }
    }
    Ok(code)
}

/// The route `step.next.<outcome>` in a pipeline text, when it has one.
fn current_route(text: &str, step: &str, outcome: &str) -> Option<String> {
    let file = parse_file::<PipelineFile>("pipeline.toml", text).ok()?;
    file.step.into_iter().find(|s| s.name == step)?.next.get(outcome).cloned()
}

/// `step.outcome` pairs for `--from`, split at the last dot so a dotted step name still parses.
fn parse_froms(items: &[String]) -> Result<Vec<(String, String)>> {
    items
        .iter()
        .map(|a| match a.rsplit_once('.') {
            Some((s, o)) if !s.trim().is_empty() && !o.trim().is_empty() => {
                Ok((s.trim().to_string(), o.trim().to_string()))
            }
            _ => bail!("bad --from '{a}': expected step.outcome"),
        })
        .collect()
}

pub fn step_rm(ctx: &Ctx, name: &str) -> Result<i32> {
    commit_pair(ctx, PIPELINE, &format!("step {name} removed"), |text| edit::remove_step(text, name))
}

pub fn step_move(ctx: &Ctx, name: &str, after: Option<&str>) -> Result<i32> {
    let place = after.map_or("first".to_string(), |a| format!("after {a}"));
    commit_pair(ctx, PIPELINE, &format!("step {name} moved {place}"), |text| {
        edit::move_step(text, name, after)
    })
}

pub fn step_set(ctx: &Ctx, name: &str, assignments: &[String]) -> Result<i32> {
    let pairs = parse_assignments(assignments)?;
    let summary = format!("step {name}: {}", summary_of(&pairs));
    commit_pair(ctx, PIPELINE, &summary, |text| {
        apply_assignments(text, &pairs, |t, k, v| edit::set_step_field(t, name, k, v))
    })
}

// ---- pipeline -----------------------------------------------------------------------------

pub fn pipeline_set(ctx: &Ctx, assignments: &[String]) -> Result<i32> {
    let pairs = parse_assignments(assignments)?;
    let summary = format!("pipeline: {}", summary_of(&pairs));
    commit_pair(ctx, PIPELINE, &summary, |text| {
        apply_assignments(text, &pairs, edit::set_pipeline_field)
    })
}

/// One route: `from --label--> to`, where the label is an outcome or `else`.
struct Edge {
    from: String,
    label: String,
    to: String,
}

fn edges(set: &ConfigSet) -> Vec<Edge> {
    let mut out = Vec::new();
    for s in &set.pipeline.step {
        for (outcome, target) in &s.next {
            out.push(Edge { from: s.name.clone(), label: outcome.clone(), to: target.clone() });
        }
        if !s.r#else.is_empty() {
            out.push(Edge { from: s.name.clone(), label: "else".to_string(), to: s.r#else.clone() });
        }
    }
    out
}

fn entries(set: &ConfigSet) -> Vec<String> {
    set.pipeline.pipeline.as_ref().map(|h| h.entry.clone()).unwrap_or_default()
}

/// The pipeline as text, as a graph, or as a Mermaid flowchart.
pub fn pipeline_show(ctx: &Ctx, graph: bool, mermaid: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    if mermaid {
        print!("{}", mermaid_text(&set));
    } else if graph {
        print!("{}", graph_text(&set));
    } else {
        print!("{}", listing_text(&set));
    }
    Ok(0)
}

fn header(set: &ConfigSet) -> String {
    if set.classic_default {
        "pipeline classic v1 (classic default pipeline: no roles.toml/pipeline.toml)".to_string()
    } else {
        let name = set.pipeline.pipeline.as_ref().map_or("(unnamed)", |h| h.name.as_str());
        let version = set.pipeline.pipeline.as_ref().map_or(1, |h| h.version);
        format!("pipeline {name} v{version}")
    }
}

fn listing_text(set: &ConfigSet) -> String {
    let entry = entries(set);
    let mut out = format!("{}\n", header(set));
    out.push_str(&format!(
        "entry: {}\n",
        if entry.is_empty() { "(none)".to_string() } else { entry.join(", ") }
    ));
    if set.pipeline.step.is_empty() {
        out.push_str("steps: (none)\n");
        return out;
    }
    out.push_str("steps:\n");
    for s in &set.pipeline.step {
        let (kind, engine) = match set.role(&s.role) {
            Some(r) => (kind_name(r.kind).to_string(), r.engine.clone()),
            None => ("?".to_string(), "(role not defined)".to_string()),
        };
        let mut tags = Vec::new();
        if entry.contains(&s.name) {
            tags.push("entry");
        }
        if is_terminal(set, s) {
            tags.push("terminal");
        }
        let tag = if tags.is_empty() { String::new() } else { format!(" [{}]", tags.join(", ")) };
        out.push_str(&format!("  {}  role={} kind={} engine={}{}\n", s.name, s.role, kind, engine, tag));
        if let Some(lane) = &s.lane {
            out.push_str(&format!("      lane: {lane}\n"));
        }
        if !s.when.is_empty() {
            out.push_str(&format!("      when: {}\n", s.when));
        }
        if !s.r#else.is_empty() {
            out.push_str(&format!("      else: {}\n", s.r#else));
        }
        for (outcome, target) in &s.next {
            out.push_str(&format!("      {outcome} -> {target}\n"));
        }
    }
    out
}

fn graph_text(set: &ConfigSet) -> String {
    let entry = entries(set);
    let mut out = format!("{}\n", header(set));
    out.push_str(&format!("entry: {}\n", if entry.is_empty() { "(none)".into() } else { entry.join(", ") }));
    for e in edges(set) {
        out.push_str(&format!("{} --{}--> {}\n", e.from, e.label, e.to));
    }
    let terminals: Vec<&str> =
        set.pipeline.step.iter().filter(|s| is_terminal(set, s)).map(|s| s.name.as_str()).collect();
    out.push_str(&format!(
        "terminal: {}\n",
        if terminals.is_empty() { "(none)".into() } else { terminals.join(", ") }
    ));
    out
}

/// Mermaid flowchart. Steps are nodes with their names; pseudo-steps (`complete`, `drop`,
/// `hold:<reason>`) are one stadium-shaped node each. Entry and terminal steps say so in the label.
fn mermaid_text(set: &ConfigSet) -> String {
    let entry = entries(set);
    let mut out = String::from("flowchart TD\n");
    let mut ids: BTreeMap<&str, String> = BTreeMap::new();
    for (i, s) in set.pipeline.step.iter().enumerate() {
        ids.insert(s.name.as_str(), format!("s{i}"));
        let mut tags = Vec::new();
        if entry.contains(&s.name) {
            tags.push("entry");
        }
        if is_terminal(set, s) {
            tags.push("terminal");
        }
        let label = if tags.is_empty() { s.name.clone() } else { format!("{} ({})", s.name, tags.join(", ")) };
        out.push_str(&format!("    s{i}[\"{}\"]\n", mermaid_escape(&label)));
    }
    // Validation guarantees every route ends at a step or a pseudo-step; any other name still
    // gets a node so the chart stays well formed.
    let all = edges(set);
    let pseudo: BTreeSet<String> = all.iter().filter(|e| !ids.contains_key(e.to.as_str())).map(|e| e.to.clone()).collect();
    for (i, name) in pseudo.iter().enumerate() {
        ids.insert(name.as_str(), format!("p{i}"));
        out.push_str(&format!("    p{i}([\"{}\"])\n", mermaid_escape(name)));
    }
    for e in &all {
        out.push_str(&format!("    {} -->|{}| {}\n", ids[e.from.as_str()], mermaid_escape(&e.label), ids[e.to.as_str()]));
    }
    out
}

/// Labels inside Mermaid quotes and edge labels: no quotes, no pipes.
fn mermaid_escape(s: &str) -> String {
    s.replace('"', "'").replace('|', "/")
}
