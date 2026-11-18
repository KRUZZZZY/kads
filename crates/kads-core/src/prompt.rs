//! Prompt templates (DESIGN-ROLES §6, D-31).
//!
//! A session's prompt is composed from files under the config directory: the agent's prompt
//! files, then one of the role's prompt files (chosen by the role's `variant`), then the step's
//! `prompt_extra`. Each part is a minijinja template rendered with [`UndefinedBehavior::Strict`],
//! so an unknown variable is an error at render time and, through `kads config check`, at load.
//! Files are read from disk on every call, so an edit takes effect on the next render.
//!
//! Two more inputs (D-55): `vars` is the `[prompt_vars]` table of repo.toml (see [`prompt_vars`]),
//! and `brief` carries the values a built-in engine's brief is built from (`builtin:fix` and
//! `builtin:review` roles that declare a prompt). A template may `{% include "prompts/x.md" %}`;
//! the path is relative to the config directory and may not be absolute or contain `..`.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use minijinja::{Environment, Error as JinjaError, ErrorKind, Template, UndefinedBehavior};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::{ConfigSet, Role};
use crate::model::UnitKind;
use crate::records::Unit;

/// The closed template context (DESIGN-ROLES §6). Every field is always present, so a template
/// that names any documented key renders. Free-form values (`unit.data`, channel records) are
/// JSON, so a field a template reads must exist in the data or be guarded with `is defined`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PromptContext {
    /// The unit, as serialised [`Unit`].
    pub unit: Value,
    /// The repository section of repo.toml (`[repo]`).
    pub repo: Value,
    /// The role, as serialised [`crate::config::Role`].
    pub role: Value,
    /// The agent that runs the session, as serialised [`crate::config::Agent`].
    pub agent: Value,
    /// The pipeline step, as serialised [`crate::config::Step`].
    pub step: Value,
    /// The lane the unit runs on, as serialised [`crate::config::Lane`].
    pub lane: Value,
    /// The unit's round (rework count).
    pub round: u32,
    /// Role name -> that role's latest output.
    pub prior: Value,
    /// Channel name -> list of records written to it.
    pub channel: Value,
    /// Text of the repository's rule files.
    pub rules: String,
    /// The role's output schema, pretty-printed JSON, or "" when the role has none.
    pub schema: String,
    /// Tool documentation: one line per tool the agent may call.
    pub tools: String,
    /// The `[prompt_vars]` table of repo.toml as strings, with `report_dir` filled from `[report]`.
    pub vars: Value,
    /// The values a `builtin:fix` or `builtin:review` brief is built from ([`FIX_BRIEF_KEYS`],
    /// [`REVIEW_BRIEF_KEYS`]). `{}` for any other role.
    pub brief: Value,
    /// The values of one duet turn (D-61): the brief, packet, review text and flags a duet prompt
    /// reads. Set by the duet runner for its own prompts only; `{}` everywhere else.
    pub duet: Value,
}

/// The string values a duet turn can set (see `kads-job::duet`), for `kads config check`.
pub const DUET_STRING_KEYS: &[&str] = &[
    "brief", "worktree", "max", "packet", "packet_id", "handoff", "worker_status", "worker_stopped", "commits", "diff_stat",
    "dirty", "diff", "queue", "reason", "plan", "notes", "git_log", "git_status",
];

/// The `duet` object a duet prompt is checked against: every string key of [`DUET_STRING_KEYS`] and
/// every flag set, so a template that names any of them renders.
pub fn duet_sample() -> Value {
    let mut map = serde_json::Map::new();
    for key in DUET_STRING_KEYS {
        map.insert((*key).to_string(), json!(format!("sample {key}")));
    }
    map.insert("history".to_string(), json!(["sample history"]));
    for flag in ["lead_resumed", "lead_stopped", "lead_readonly"] {
        map.insert(flag.to_string(), json!(true));
    }
    Value::Object(map)
}

/// The `brief` values a `builtin:fix` prompt receives, in the order the built-in placeholder
/// template takes them (`kads-job::brief::fix_brief`).
pub const FIX_BRIEF_KEYS: &[&str] = &[
    "unit_id", "title", "kind", "text", "acceptance", "notes", "rules", "report_path", "verdict_words", "branch", "base",
    "product",
];

/// The `brief` values a `builtin:review` prompt receives (`kads-job::brief::review_brief`).
pub const REVIEW_BRIEF_KEYS: &[&str] = &[
    "unit_id", "title", "kind", "focus", "branch", "range", "diffstat", "verdicts", "categories", "evidence_rule",
    "small_fix", "negctl", "previous_reviews", "unfounded", "output_format", "product",
];

/// The `vars` object: every `[prompt_vars]` entry of repo.toml. `report_dir` is the repo report
/// directory (`[report] dir`) unless the table sets it.
pub fn prompt_vars(cfg: &ConfigSet) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("report_dir".to_string(), json!(cfg.repo.report.dir));
    // `[proof]`: the manifest file name and schema, so a prompt names what the submit check reads.
    // Absent when the proof manifest is off, so a prompt can guard on `vars.proof_file is defined`.
    if cfg.repo.proof.enabled {
        map.insert("proof_file".to_string(), json!(cfg.repo.proof.file));
        map.insert("proof_schema".to_string(), json!(cfg.repo.proof.schema));
    }
    for (key, value) in &cfg.repo.prompt_vars {
        map.insert(key.clone(), json!(value));
    }
    Value::Object(map)
}

impl PromptContext {
    /// A synthetic context with every documented key present, for `kads config check` and
    /// `kads prompt render` without a live unit. `step` falls back to the first step of the role
    /// when `None`; `agent` may name no agent (`""`), which gives a placeholder object.
    pub fn sample(cfg: &ConfigSet, role: &str, step: Option<&str>, agent: &str) -> PromptContext {
        let epoch = DateTime::from_timestamp(0, 0).expect("the Unix epoch is a valid timestamp");
        let mut unit = Unit::new("sample-unit", UnitKind::Feature, "Sample unit", epoch);
        unit.data = json!({});
        let role_def = cfg.role(role);
        let agent_def = cfg.agent_view(agent);
        let step_def = step.and_then(|s| cfg.step(s)).or_else(|| cfg.pipeline.step.iter().find(|s| s.role == role));
        let lane_def = cfg.lanes.lane.iter().find(|l| cfg.lane_roles(l).iter().any(|r| r == role));

        let mut prior = serde_json::Map::new();
        for r in &cfg.roles.role {
            let first = cfg.role_outcomes(r).into_iter().next().unwrap_or_default();
            prior.insert(r.name.clone(), json!({ "outcome": first }));
        }

        // A channel is any non-`unit` output target; its records carry the producer's schema keys.
        let mut channel = serde_json::Map::new();
        for r in &cfg.roles.role {
            if r.output_to != "unit" && !r.output_to.is_empty() && !channel.contains_key(&r.output_to) {
                let record = sample_record(read_schema(cfg, &r.name).as_ref());
                channel.insert(r.output_to.clone(), json!([record]));
            }
        }

        let schema = read_schema(cfg, role)
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_default();
        let brief_keys: &[&str] = match role_def.map(|r| r.engine.as_str()) {
            Some("builtin:fix") => FIX_BRIEF_KEYS,
            Some("builtin:review") => REVIEW_BRIEF_KEYS,
            _ => &[],
        };
        let brief = Value::Object(brief_keys.iter().map(|k| (k.to_string(), json!(format!("sample {k}")))).collect());
        let tools = agent_def
            .as_ref()
            .map(|a| a.tools.iter().map(|t| format!("- {t}")).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();

        PromptContext {
            unit: to_json(&unit),
            repo: to_json(&cfg.repo.repo),
            role: role_def.map_or_else(|| json!({ "name": role }), to_json),
            agent: agent_def.as_ref().map_or_else(|| json!({ "name": agent }), to_json),
            step: step_def.map_or(Value::Null, to_json),
            lane: lane_def.map_or_else(|| json!({ "name": "sample-lane" }), to_json),
            round: 1,
            prior: Value::Object(prior),
            channel: Value::Object(channel),
            rules: String::new(),
            schema,
            tools,
            vars: prompt_vars(cfg),
            brief,
            duet: json!({}),
        }
    }
}

fn to_json<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// The role's output schema as JSON, when it names one that parses.
fn read_schema(cfg: &ConfigSet, role: &str) -> Option<Value> {
    let def = cfg.role(role)?;
    if def.output.trim().is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(cfg.dir.join(&def.output)).ok()?;
    serde_json::from_str(&text).ok()
}

/// A sample record whose keys are the top-level `properties` of the schema (or of its `items`).
fn sample_record(schema: Option<&Value>) -> Value {
    let props = schema.and_then(|s| s.get("properties").or_else(|| s.get("items").and_then(|i| i.get("properties"))));
    let mut map = serde_json::Map::new();
    if let Some(Value::Object(p)) = props {
        for key in p.keys() {
            map.insert(key.clone(), Value::String(format!("sample {key}")));
        }
    }
    Value::Object(map)
}

/// Which prompt was chosen when a role lists several, with the file it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composition {
    /// `(source, template text)` in composition order. `source` is the prompt path relative to the
    /// config directory, or `step:prompt_extra` for the step suffix.
    pub parts: Vec<(String, String)>,
    /// The role prompt picked from several, when the role lists more than one.
    pub variant: Option<String>,
}

/// The parts of a session prompt, see [`compose_detailed`].
pub fn compose(
    cfg: &ConfigSet,
    agent: &str,
    role: &str,
    step: Option<&str>,
    variant_key: &str,
) -> Result<Vec<(String, String)>, String> {
    compose_detailed(cfg, agent, role, step, variant_key).map(|c| c.parts)
}

/// Compose the session prompt: agent prompt files, then the role's prompt (one of several when
/// the role lists several, chosen by `variant`), then the step's `prompt_extra`. Every file is read
/// fresh from `cfg.dir`. `variant_key` is what `variant = "hash(unit.id)"` hashes.
pub fn compose_detailed(
    cfg: &ConfigSet,
    agent: &str,
    role: &str,
    step: Option<&str>,
    variant_key: &str,
) -> Result<Composition, String> {
    let agent_def = cfg.agent_view(agent).ok_or_else(|| format!("unknown agent `{agent}`"))?;
    cfg.role(role).ok_or_else(|| format!("unknown role `{role}`"))?;

    let mut parts = Vec::new();
    for path in &agent_def.prompt.0 {
        parts.push((path.clone(), read_part(cfg, path)?));
    }

    let role_part = compose_role(cfg, role, variant_key)?;
    parts.extend(role_part.parts);
    let variant = role_part.variant;

    if let Some(name) = step {
        let step_def = cfg.step(name).ok_or_else(|| format!("unknown step `{name}`"))?;
        if !step_def.prompt_extra.trim().is_empty() {
            parts.push(("step:prompt_extra".to_string(), step_def.prompt_extra.clone()));
        }
    }

    Ok(Composition { parts, variant })
}

/// The role's own prompt part, with no agent and no step: the one file the role lists, or the one
/// of several that `variant` picks (the same rule as [`compose_detailed`]). Built-in engines use
/// it, since their sessions have no agent of their own.
pub fn compose_role(cfg: &ConfigSet, role: &str, variant_key: &str) -> Result<Composition, String> {
    let role_def = cfg.role(role).ok_or_else(|| format!("unknown role `{role}`"))?;
    let mut parts = Vec::new();
    let mut variant = None;
    let prompts = &role_def.prompt.0;
    let chosen = match prompts.len() {
        0 => None,
        1 => Some(prompts[0].clone()),
        n => {
            let index = match role_def.variant.as_str() {
                "" => 0,
                "hash(unit.id)" => (fnv1a(variant_key.as_bytes()) % n as u64) as usize,
                other => return Err(format!("role `{role}`: unknown variant `{other}`")),
            };
            variant = Some(prompts[index].clone());
            Some(prompts[index].clone())
        }
    };
    if let Some(path) = chosen {
        parts.push((path.clone(), read_part(cfg, &path)?));
    }
    Ok(Composition { parts, variant })
}

fn read_part(cfg: &ConfigSet, path: &str) -> Result<String, String> {
    std::fs::read_to_string(cfg.dir.join(path)).map_err(|e| format!("cannot read prompt {path}: {e}"))
}

/// A rendered session prompt. `sha256` is over `text`; it is what a run record stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    pub sha256: String,
    pub sources: Vec<String>,
    pub variant: Option<String>,
}

/// Adds the prompt files `role` lists for `adapter` (its `prompt_by_adapter` entry, D-61) after the
/// parts already composed. An empty `adapter`, or one the role does not list, adds nothing.
pub fn append_adapter_parts(cfg: &ConfigSet, role: &Role, adapter: &str, comp: &mut Composition) -> Result<(), String> {
    if adapter.is_empty() {
        return Ok(());
    }
    let Some(paths) = role.prompt_by_adapter.get(adapter) else {
        return Ok(());
    };
    for path in &paths.0 {
        comp.parts.push((path.clone(), read_part(cfg, path)?));
    }
    Ok(())
}

/// Render composed parts against `ctx`, joined with a blank line. A failure names the source
/// file and line, and the unknown variable where one is named. Includes are not resolved: use
/// [`render_in`] for a prompt that includes files.
pub fn render(parts: &[(String, String)], ctx: &PromptContext) -> Result<Rendered, String> {
    render_in(parts, ctx, None)
}

/// [`render`] with `{% include %}` resolved against `dir`, the config directory.
pub fn render_in(parts: &[(String, String)], ctx: &PromptContext, dir: Option<&Path>) -> Result<Rendered, String> {
    let mut texts = Vec::with_capacity(parts.len());
    for (source, text) in parts {
        let rendered = render_one(source, text, ctx, dir).map_err(|e| format!("{source}: {e}"))?;
        texts.push(rendered);
    }
    let text = texts.join("\n\n");
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    let sha256 = format!("{:x}", h.finalize());
    Ok(Rendered { text, sha256, sources: parts.iter().map(|(s, _)| s.clone()).collect(), variant: None })
}

/// [`render`] for a [`Composition`], keeping its chosen variant.
pub fn render_composition(c: &Composition, ctx: &PromptContext) -> Result<Rendered, String> {
    render_composition_in(c, ctx, None)
}

/// [`render_composition`] with includes resolved against `dir`, the config directory.
pub fn render_composition_in(c: &Composition, ctx: &PromptContext, dir: Option<&Path>) -> Result<Rendered, String> {
    render_in(&c.parts, ctx, dir).map(|mut r| {
        r.variant = c.variant.clone();
        r
    })
}

/// The include path rule (D-55): a path relative to the config directory, with no `..` and not
/// absolute. The error names the path.
pub fn check_include_path(name: &str) -> Result<(), String> {
    if name.contains("..") {
        return Err(format!("include `{name}` refused: a path with `..` is not allowed"));
    }
    if name.starts_with('/') || name.starts_with('\\') || Path::new(name).is_absolute() {
        return Err(format!(
            "include `{name}` refused: an absolute path is not allowed; name a file relative to the config directory"
        ));
    }
    Ok(())
}

/// The loader behind `{% include %}`: reads `dir/<name>` after [`check_include_path`].
fn include_loader(dir: PathBuf) -> impl Fn(&str) -> Result<Option<String>, JinjaError> + Send + Sync + 'static {
    move |name: &str| {
        check_include_path(name).map_err(|why| JinjaError::new(ErrorKind::InvalidOperation, why))?;
        match fs::read_to_string(dir.join(name)) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(JinjaError::new(ErrorKind::InvalidOperation, format!("include `{name}`: {e}"))),
        }
    }
}

/// Render one template. `dir`, when given, is the config directory `{% include %}` reads from.
/// The error is `line N: <detail>` or `<detail>` with no source prefix, so a caller can add the
/// file name it wants.
pub(crate) fn render_one(source: &str, text: &str, ctx: &PromptContext, dir: Option<&Path>) -> Result<String, String> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    if let Some(dir) = dir {
        env.set_loader(include_loader(dir.to_path_buf()));
    }
    env.add_template_owned(source.to_string(), text.to_string())
        .map_err(|e| describe(&e, None, &Value::Null, text))?;
    let tmpl = env.get_template(source).map_err(|e| describe(&e, None, &Value::Null, text))?;
    let ctx_json = to_json(ctx);
    tmpl.render(ctx).map_err(|e| describe(&e, Some(&tmpl), &ctx_json, text))
}

/// The message for a template error: `line N: <detail>`. For an undefined value the detail names
/// the unresolved variables; when none is named (a loop-local such as `f.nope`), it quotes the
/// failing line instead.
fn describe(e: &JinjaError, tmpl: Option<&Template<'_, '_>>, ctx_json: &Value, text: &str) -> String {
    let line = e.line();
    let prefix = line.map(|n| format!("line {n}: ")).unwrap_or_default();
    let detail = if e.kind() == ErrorKind::UndefinedError {
        let missing = tmpl.map(|t| unresolved(t, ctx_json)).unwrap_or_default();
        if !missing.is_empty() {
            format!("undefined variable `{}`", missing.join("`, `"))
        } else {
            match line.and_then(|n| text.lines().nth(n - 1)) {
                Some(src) => format!("undefined value in `{}`", src.trim()),
                None => "undefined value".to_string(),
            }
        }
    } else {
        e.to_string()
    };
    format!("{prefix}{detail}")
}

/// The variables a template reads (dotted paths, nested) that the context does not provide.
/// Strict undefined is raised for exactly these, so naming them names the failure.
fn unresolved(tmpl: &Template<'_, '_>, ctx: &Value) -> Vec<String> {
    let names: BTreeSet<String> = tmpl.undeclared_variables(true).into_iter().collect();
    names.into_iter().filter(|name| !resolves(ctx, name)).collect()
}

/// True when every segment of a dotted path is present. A final `null` counts as present.
fn resolves(root: &Value, path: &str) -> bool {
    let mut cur = root;
    for seg in path.split('.') {
        cur = match cur {
            Value::Object(m) => match m.get(seg) {
                Some(v) => v,
                None => return false,
            },
            Value::Array(a) => match seg.parse::<usize>().ok().and_then(|i| a.get(i)) {
                Some(v) => v,
                None => return false,
            },
            _ => return false,
        };
    }
    true
}

/// 64-bit FNV-1a. Stable across runs and platforms, unlike `std`'s hasher.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_matches_the_published_vectors() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn resolves_walks_objects_arrays_and_null_leaves() {
        let v = json!({"unit": {"id": "u1", "data": {}}, "list": [{"x": 1}], "step": null});
        assert!(resolves(&v, "unit.id"));
        assert!(resolves(&v, "unit.data"));
        assert!(resolves(&v, "list.0.x"));
        assert!(resolves(&v, "step"), "a null leaf is present");
        assert!(!resolves(&v, "unit.nope"));
        assert!(!resolves(&v, "list.3.x"));
        assert!(!resolves(&v, "step.name"), "a null has no attributes");
        assert!(!resolves(&v, "nonexistent"));
    }

    #[test]
    fn literal_text_renders_unchanged_and_hashes_its_output() {
        let ctx = minimal_context();
        let parts = vec![("a.md".to_string(), "plain text".to_string()), ("b.md".to_string(), "two".to_string())];
        let r = render(&parts, &ctx).unwrap();
        assert_eq!(r.text, "plain text\n\ntwo");
        assert_eq!(r.sha256.len(), 64);
        assert_eq!(r.sources, vec!["a.md".to_string(), "b.md".to_string()]);
        assert_eq!(r.variant, None);
    }

    #[test]
    fn strict_mode_rejects_a_missing_top_level_name_and_names_it() {
        let err = render_one("p.md", "hello {{ nonexistent }}", &minimal_context(), None).unwrap_err();
        assert!(err.contains("undefined variable `nonexistent`"), "{err}");
        assert!(err.contains("line 1"), "{err}");
    }

    #[test]
    fn strict_mode_rejects_a_missing_key_of_an_existing_map() {
        let err = render_one("p.md", "t={{ unit.nope }}", &minimal_context(), None).unwrap_err();
        assert!(err.contains("undefined variable `unit.nope`"), "{err}");
    }

    #[test]
    fn strict_mode_rejects_truthiness_of_a_missing_key() {
        let err = render_one("p.md", "{% if unit.nope %}x{% endif %}", &minimal_context(), None).unwrap_err();
        assert!(err.contains("unit.nope"), "{err}");
    }

    #[test]
    fn is_defined_guards_a_missing_key() {
        let out = render_one("p.md", "{% if unit.nope is defined %}x{% else %}none{% endif %}", &minimal_context(), None);
        assert_eq!(out.unwrap(), "none");
    }

    #[test]
    fn syntax_errors_carry_the_line() {
        let err = render_one("p.md", "ok\n\n{% for x in %}", &minimal_context(), None).unwrap_err();
        assert!(err.starts_with("line 3"), "{err}");
    }

    #[test]
    fn the_context_serialises_every_documented_key() {
        let v = serde_json::to_value(minimal_context()).unwrap();
        for key in ["unit", "repo", "role", "agent", "step", "lane", "round", "prior", "channel", "rules", "schema", "tools", "vars", "brief", "duet"] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
    }

    /// A context with every key present; values are trivial.
    fn minimal_context() -> PromptContext {
        PromptContext {
            unit: json!({"id": "u1", "title": "t", "data": {}}),
            repo: json!({"name": "r"}),
            role: json!({"name": "fix"}),
            agent: json!({"name": "a"}),
            step: json!({"name": "s", "prompt_extra": ""}),
            lane: json!({"name": "l"}),
            round: 2,
            prior: json!({}),
            channel: json!({}),
            rules: String::new(),
            schema: String::new(),
            tools: String::new(),
            vars: json!({"report_dir": "docs/kads-reports"}),
            brief: json!({}),
            duet: json!({}),
        }
    }
}
