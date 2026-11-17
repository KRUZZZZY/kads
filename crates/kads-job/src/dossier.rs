//! The task dossier (DESIGN-ROLES §7): one directory per step attempt, mirrored in the store.
//!
//! A [`RunWriter`] owns one run. It writes `record.json` (the structured record), `prompt.md`,
//! `output.json`, `session.log`, `evidence/`, `diff.patch` and `children/` under its directory, and
//! keeps the store's run row in step with that record. The store stays the source of truth for
//! run state; the directory is the readable projection.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::ConfigSet;
use kads_core::diff::line_diff;
use kads_core::model::EventKind;
use kads_core::prompt::{PromptContext, Rendered};
use kads_core::records::{EventRecord, RunChild, RunRecord, Unit};
use kads_store::{EventFilter, Store};
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Version of the `record.json` shape. Bump when a field changes meaning, not when one is added.
pub const RECORD_SCHEMA: u32 = 1;

/// Most of a session log kept on disk. Longer logs are cut and marked.
pub const SESSION_LOG_CAP: u64 = 2 * 1024 * 1024;


/// One run in progress. Every mutating method rewrites `record.json`, so the directory is always
/// current even if the process stops before [`RunWriter::finish`].
#[derive(Debug)]
pub struct RunWriter {
    pub run_id: i64,
    pub dir: PathBuf,
    record: Value,
    started: DateTime<Utc>,
    prompt_sha: Option<String>,
    variant: Option<String>,
}

impl RunWriter {
    /// Open a run: a new row in the store and a new directory with `record.json`.
    ///
    /// A top-level run goes to `runs_root/<slug(unit)>/<NN>-<step>/`. A child run (`parent_run`
    /// set) goes to `<parent dir>/children/<NN>-<step>/`, so `step` doubles as the child's name.
    /// `NN` is the number of run directories already there, plus one.
    #[allow(clippy::too_many_arguments)] // the run's identity is the signature; see DESIGN-ROLES §7
    pub fn start(
        store: &Store,
        runs_root: &Path,
        unit: &Unit,
        pipeline: &str,
        step: &str,
        role: &str,
        agent: &str,
        lane: Option<&str>,
        attempt: u32,
        parent_run: Option<i64>,
        config_snapshot: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RunWriter> {
        let base = match parent_run {
            None => runs_root.join(slug(&unit.id)),
            Some(parent) => {
                let parent_row = store
                    .get_run(parent)?
                    .ok_or_else(|| anyhow!("no parent run {parent}"))?;
                let dir = parent_row
                    .run_dir
                    .ok_or_else(|| anyhow!("parent run {parent} has no run directory"))?;
                PathBuf::from(dir).join("children")
            }
        };
        fs::create_dir_all(&base).with_context(|| format!("cannot create {}", base.display()))?;
        let dir = next_run_dir(&base, &slug(step))?;
        fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;

        let record = json!({
            "schema": RECORD_SCHEMA,
            "unit": unit.id,
            "pipeline": pipeline,
            "version": null,
            "step": step,
            "role": role,
            "agent": agent,
            "lane": lane,
            "attempt": attempt,
            "run_id": null,
            "parent_run": parent_run,
            "started": ts(now),
            "finished": null,
            "state": "running",
            "outcome": null,
            "gate_results": [],
            "account": null,
            "model": null,
            "tokens": {"input": null, "output": null, "cache_read": null, "cache_write": null},
            "cost_usd": null,
            "quota_at_start": null,
            "sandbox": {"profile": null, "violations": []},
            "prompt": {"sha256": null, "variant": null, "sources": []},
            "subagent_calls": {"count": 0, "models": [], "cost_usd": null},
            "decisions": [],
            "evidence": [],
            "artefacts": [],
            "children": [],
            "config_snapshot": config_snapshot,
            "legacy": false,
        });
        let row = RunRecord {
            id: 0,
            unit: unit.id.clone(),
            pipeline: pipeline.to_string(),
            step: step.to_string(),
            role: role.to_string(),
            agent: agent.to_string(),
            lane: lane.map(str::to_string),
            attempt,
            started: now,
            finished: None,
            state: "running".to_string(),
            outcome: None,
            prompt_sha: None,
            variant: None,
            config_snapshot: config_snapshot.map(str::to_string),
            parent_run,
            run_dir: Some(dir.display().to_string()),
            record: record.clone(),
        };
        let run_id = store.start_run(&row)?;
        let mut record = record;
        record["run_id"] = json!(run_id);
        let writer = RunWriter { run_id, dir, record, started: now, prompt_sha: None, variant: None };
        writer.persist()?;
        sync_columns(store, run_id, &writer.record, None, None)?;
        Ok(writer)
    }

    /// The record as it stands (what `record.json` holds).
    pub fn record(&self) -> &Value {
        &self.record
    }

    /// `prompt.md`: a sha256/variant/sources header line, then the rendered text exactly.
    pub fn write_prompt(&mut self, prompt: &Rendered) -> Result<()> {
        let variant = prompt.variant.as_deref().unwrap_or("-");
        let header = format!(
            "<!-- sha256: {} variant: {} sources: {} -->\n",
            prompt.sha256,
            variant,
            prompt.sources.join(", ")
        );
        fs::write(self.dir.join("prompt.md"), format!("{header}{}", prompt.text))
            .context("cannot write prompt.md")?;
        self.prompt_sha = Some(prompt.sha256.clone());
        self.variant = prompt.variant.clone();
        self.record["prompt"] = json!({
            "sha256": prompt.sha256,
            "variant": prompt.variant,
            "sources": prompt.sources,
        });
        self.persist()
    }

    /// `output.json`: the validated structured result.
    pub fn write_output(&mut self, output: &Value) -> Result<()> {
        write_json(&self.dir.join("output.json"), output)?;
        self.record["output_valid"] = json!(true);
        self.persist()
    }

    /// `output.json` for output that failed validation: the raw text and the validator's errors.
    pub fn write_invalid_output(&mut self, raw: &str, errors: &[String]) -> Result<()> {
        write_json(
            &self.dir.join("output.json"),
            &json!({"valid": false, "raw": raw, "errors": errors}),
        )?;
        self.record["output_valid"] = json!(false);
        self.record["output_errors"] = json!(errors);
        self.persist()
    }

    /// Save a file the agent attached under `evidence/`. The name is sanitised; the saved path is
    /// returned and listed in `record.evidence`. Attaching the same name again replaces it.
    pub fn attach_evidence(&mut self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        let safe = safe_file_name(name);
        let dir = self.dir.join("evidence");
        fs::create_dir_all(&dir).context("cannot create evidence/")?;
        let path = dir.join(&safe);
        fs::write(&path, bytes).with_context(|| format!("cannot write {}", path.display()))?;
        let entry = json!({"name": safe, "path": format!("evidence/{safe}"), "bytes": bytes.len()});
        upsert(&mut self.record["evidence"], "name", &safe, entry);
        self.persist()?;
        Ok(path)
    }

    /// `diff.patch`: the change a work or integrate step made. Listed as the `diff` artefact.
    pub fn write_diff(&mut self, patch: &str) -> Result<()> {
        fs::write(self.dir.join("diff.patch"), patch).context("cannot write diff.patch")?;
        let entry = json!({"kind": "diff", "path": "diff.patch", "bytes": patch.len()});
        upsert(&mut self.record["artefacts"], "kind", "diff", entry);
        self.persist()
    }

    /// `session.log`: a copy of the session's stream. A log over [`SESSION_LOG_CAP`] keeps its
    /// first half and its last half (the final result is at the end) with a
    /// `[... truncated N bytes ...]` marker between them.
    pub fn link_session_log(&mut self, path: &Path) -> Result<()> {
        let total = fs::metadata(path)
            .with_context(|| format!("cannot stat {}", path.display()))?
            .len();
        let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let truncated = total > SESSION_LOG_CAP;
        let mut kept = Vec::new();
        if truncated {
            let half = SESSION_LOG_CAP / 2;
            let dropped = total - 2 * half;
            (&mut file)
                .take(half)
                .read_to_end(&mut kept)
                .with_context(|| format!("cannot read {}", path.display()))?;
            kept.extend_from_slice(format!("\n[... truncated {dropped} bytes ...]\n").as_bytes());
            file.seek(SeekFrom::Start(total - half))
                .with_context(|| format!("cannot seek {}", path.display()))?;
            file.read_to_end(&mut kept)
                .with_context(|| format!("cannot read {}", path.display()))?;
        } else {
            file.read_to_end(&mut kept)
                .with_context(|| format!("cannot read {}", path.display()))?;
        }
        let kept_bytes = kept.len();
        fs::write(self.dir.join("session.log"), &kept).context("cannot write session.log")?;
        self.record["session_log"] = json!({
            "source": path.display().to_string(),
            "bytes": total,
            "kept": kept_bytes,
            "truncated": truncated,
        });
        self.persist()
    }

    /// Link a child run to this one: a `run_children` row, and an entry in `record.children`.
    /// The child's directory must already exist (start it with `parent_run` set to this run).
    pub fn add_child(
        &mut self,
        store: &Store,
        child: &RunWriter,
        name: &str,
        mode: &str,
        source: &str,
    ) -> Result<()> {
        store.add_run_child(&RunChild {
            parent_run: self.run_id,
            child_run: child.run_id,
            name: name.to_string(),
            mode: mode.to_string(),
            source: source.to_string(),
        })?;
        push(
            &mut self.record["children"],
            json!({
                "run_id": child.run_id,
                "name": name,
                "mode": mode,
                "source": source,
                "dir": child.dir.display().to_string(),
            }),
        );
        self.persist()
    }

    /// Set one top-level field of the record. Two objects are merged key by key; anything else
    /// replaces the old value.
    pub fn set(&mut self, key: &str, value: Value) -> Result<()> {
        let both_objects = matches!(
            (self.record.get(key), &value),
            (Some(Value::Object(_)), Value::Object(_))
        );
        if both_objects {
            if let (Some(Value::Object(existing)), Value::Object(new)) =
                (self.record.get_mut(key), value)
            {
                for (k, v) in new {
                    existing.insert(k, v);
                }
            }
        } else {
            self.record[key] = value;
        }
        self.persist()
    }

    /// Close the run: state, outcome, finish time and duration, in the directory and in the store.
    /// The prompt sha and variant reach the store's columns here.
    pub fn finish(
        &mut self,
        store: &Store,
        state: &str,
        outcome: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        // The keys the MCP tools own were written to the store while the session ran; this
        // writer's copy is older, so they are taken from the stored record.
        if let Some(current) = store.get_run(self.run_id)?.map(|run| run.record) {
            for key in kads_store::MCP_OWNED_KEYS {
                if let Some(value) = current.get(*key) {
                    self.record[*key] = value.clone();
                }
            }
        }
        self.record["state"] = json!(state);
        self.record["outcome"] = json!(outcome);
        self.record["finished"] = json!(ts(now));
        self.record["duration_s"] = json!((now - self.started).num_seconds());
        self.persist()?;
        store.finish_run(self.run_id, state, outcome, now, &self.record)?;
        sync_columns(
            store,
            self.run_id,
            &self.record,
            self.prompt_sha.as_deref(),
            self.variant.as_deref(),
        )
    }

    fn persist(&self) -> Result<()> {
        write_json(&self.dir.join("record.json"), &self.record)
    }
}

/// The dossier for a unit that has no runs (an imported legacy unit, or one not yet run): a
/// minimal record built from the unit, its sessions and its events, with `"legacy": true`.
pub fn legacy_dossier(store: &Store, unit_id: &str) -> Result<Value> {
    let unit = store
        .get_unit(unit_id)?
        .ok_or_else(|| anyhow!("no unit '{unit_id}'"))?;
    let sessions = store.sessions_for_unit(unit_id)?;
    let events = store.events(&EventFilter {
        unit: Some(unit_id.to_string()),
        ..EventFilter::default()
    })?;
    let legacy_state = unit.data.get("legacy_state").cloned().unwrap_or(Value::Null);
    let started = sessions.first().map_or(unit.created_at, |s| s.started);
    let finished = sessions.iter().filter_map(|s| s.finished).max();
    let last = sessions.last();
    Ok(json!({
        "schema": RECORD_SCHEMA,
        "unit": unit.id,
        "pipeline": unit.pipeline,
        "version": null,
        "step": unit.step,
        "role": null,
        "agent": null,
        "lane": unit.lane,
        "attempt": unit.round,
        "run_id": null,
        "parent_run": null,
        "started": ts(started),
        "finished": finished.map(ts),
        "state": unit.status.as_str(),
        "status_reason": unit.status_reason,
        "outcome": legacy_state.get("outcome").and_then(Value::as_str),
        "gate_results": [],
        "account": last.and_then(|s| s.account.clone()),
        "model": last.map(|s| s.model.clone()),
        "tokens": {
            "input": sum_u64(sessions.iter().map(|s| s.input_tokens)),
            "output": sum_u64(sessions.iter().map(|s| s.output_tokens)),
            "cache_read": null,
            "cache_write": null,
        },
        "cost_usd": sum_opt(sessions.iter().map(|s| s.cost_usd)),
        "quota_at_start": null,
        "sandbox": {"profile": null, "violations": []},
        "prompt": {"sha256": null, "variant": null, "sources": []},
        "subagent_calls": {"count": 0, "models": [], "cost_usd": null},
        "decisions": [],
        "evidence": [],
        "artefacts": [],
        "children": [],
        "config_snapshot": null,
        "legacy": true,
        "legacy_state": legacy_state,
        "sessions": sessions,
        "events": events,
    }))
}

/// The closed prompt context for one unit at one step (DESIGN-ROLES §6): the unit, its lane, its
/// round, the latest output of each role that ran on it, the channel records it may read (its own
/// and its parent's), and the repository's rule files. `kads prompt render` and a generic session
/// both build their prompt from this, so what is shown is what is sent.
pub fn prompt_context(store: &Store, cfg: &ConfigSet, unit: &Unit, role: &str, step: &str, agent: &str) -> Result<PromptContext> {
    let mut ctx = PromptContext::sample(cfg, role, Some(step), agent);
    ctx.unit = serde_json::to_value(unit)?;
    ctx.round = step_round(unit, step);
    ctx.lane = match unit.lane.as_deref().and_then(|l| cfg.lane(l)) {
        Some(lane) => serde_json::to_value(lane)?,
        None => Value::Null,
    };

    let mut prior = ctx.prior.as_object().cloned().unwrap_or_default();
    for run in store.runs_for_unit(&unit.id)? {
        if let Some(output) = read_output(&run) {
            prior.insert(run.role.clone(), output);
        }
    }
    ctx.prior = Value::Object(prior);

    let mut channel = serde_json::Map::new();
    if let Some(names) = ctx.channel.as_object() {
        for name in names.keys() {
            let mut records = store.channel_records(name, &unit.id)?;
            if let Some(parent) = &unit.parent {
                records.extend(store.channel_records(name, parent)?);
            }
            channel.insert(name.clone(), Value::Array(records.into_iter().map(|r| r.record).collect()));
        }
    }
    ctx.channel = Value::Object(channel);
    ctx.rules = load_rules(cfg);
    Ok(ctx)
}

/// The run's `output.json`, when it holds a valid result (not the invalid-output wrapper).
pub fn read_output(run: &RunRecord) -> Option<Value> {
    let dir = run.run_dir.as_deref()?;
    let text = fs::read_to_string(Path::new(dir).join("output.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// The step's round from `data.step_rounds`, else 1.
pub fn step_round(unit: &Unit, step: &str) -> u32 {
    unit.data
        .get("step_rounds")
        .and_then(|m| m.get(step))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1)
}

/// The repository's rule files, read from `repo.path` (relative paths against the config dir).
/// Missing files are skipped.
pub fn load_rules(cfg: &ConfigSet) -> String {
    let base = PathBuf::from(&cfg.repo.repo.path);
    let base = if base.is_absolute() { base } else { cfg.dir.join(base) };
    let mut out = String::new();
    for file in &cfg.repo.rules.files {
        if let Ok(text) = fs::read_to_string(base.join(file)) {
            out.push_str(&format!("## {file}\n\n{}\n\n", text.trim_end()));
        }
    }
    out.trim_end().to_string()
}

/// Record prompt-file changes. For each prompt file in a composition (`parts` as
/// `kads_core::prompt::Composition` gives them), compare its text with the stored sha
/// (`kv prompt.sha.<path>`). When it differs and an earlier text was stored, append a
/// `config_change` event with a line diff against the stored text (`kv prompt.text.<path>`).
/// The first sighting only stores the baseline. Returns the paths that changed.
pub fn track_prompt_changes(
    store: &Store,
    parts: &[(String, String)],
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    for (source, text) in parts {
        if source == "step:prompt_extra" {
            continue;
        }
        let sha = sha256_hex(text.as_bytes());
        let sha_key = format!("prompt.sha.{source}");
        let text_key = format!("prompt.text.{source}");
        let previous = store.kv_get(&sha_key)?;
        if previous.as_deref() == Some(sha.as_str()) {
            continue;
        }
        if previous.is_some() {
            let old = store.kv_get(&text_key)?.unwrap_or_default();
            let diff = line_diff(&old, text);
            let event = EventRecord::new(EventKind::ConfigChange, "prompt", format!("prompt {source} changed"))
                .at(now)
                .data(json!({"file": source, "diff": diff, "sha256": sha}));
            store.append_event(&event)?;
            changed.push(source.clone());
        }
        store.kv_set(&sha_key, &sha, now)?;
        store.kv_set(&text_key, text, now)?;
    }
    Ok(changed)
}

/// Sanitised path component: `[A-Za-z0-9_.-]` kept, anything else becomes `-`, and a leading dot
/// is replaced so the name is never hidden or a parent reference.
pub fn slug(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' })
        .collect();
    if out.is_empty() || out.starts_with('.') {
        out.insert(0, '_');
    }
    out
}

/// Lowercase hex sha256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn safe_file_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' })
        .collect();
    if out.is_empty() {
        return "evidence".to_string();
    }
    if out.starts_with('.') {
        out.replace_range(..1, "_");
    }
    out
}

/// `<NN>-<name>` under `base`, with NN one more than the directories already there.
fn next_run_dir(base: &Path, name: &str) -> Result<PathBuf> {
    let existing = fs::read_dir(base)
        .with_context(|| format!("cannot read {}", base.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .count();
    let mut n = existing + 1;
    loop {
        let candidate = base.join(format!("{n:02}-{name}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
        n += 1;
    }
}

fn sync_columns(
    store: &Store,
    run_id: i64,
    record: &Value,
    prompt_sha: Option<&str>,
    variant: Option<&str>,
) -> Result<()> {
    store.conn().execute(
        "UPDATE runs SET record = ?1, prompt_sha = COALESCE(?2, prompt_sha), \
         variant = COALESCE(?3, variant) WHERE id = ?4",
        params![serde_json::to_string(record)?, prompt_sha, variant, run_id],
    )?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

fn push(list: &mut Value, entry: Value) {
    if let Value::Array(items) = list {
        items.push(entry);
    } else {
        *list = json!([entry]);
    }
}

/// Replace the entry whose `field` equals `key`, or append.
fn upsert(list: &mut Value, field: &str, key: &str, entry: Value) {
    if let Value::Array(items) = list {
        items.retain(|e| e.get(field).and_then(Value::as_str) != Some(key));
        items.push(entry);
    } else {
        *list = json!([entry]);
    }
}

/// Sum of the present values; `null` when none is present.
fn sum_opt(values: impl Iterator<Item = Option<f64>>) -> Value {
    let mut total = None;
    for v in values.flatten() {
        total = Some(total.unwrap_or(0.0) + v);
    }
    total.map_or(Value::Null, |t| json!(t))
}

fn sum_u64(values: impl Iterator<Item = Option<u64>>) -> Value {
    let present: Vec<u64> = values.flatten().collect();
    if present.is_empty() {
        Value::Null
    } else {
        json!(present.iter().sum::<u64>())
    }
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Micros, true)
}
