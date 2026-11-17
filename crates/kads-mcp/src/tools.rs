//! The tools (DESIGN-ROLES §8). The registry has already allowed the call when one of these runs;
//! each function checks its own arguments and returns either the payload or a [`Failure`] the
//! agent can read. The subagent and train-action tools answer through their hooks, and refuse
//! when no hook is wired for the session.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use kads_core::config::Role;
use kads_core::jsonschema;
use kads_core::model::{EventKind, Severity};
use kads_core::records::{ChannelRecord, EventRecord, RunRecord, Unit};
use kads_dispatch::{evaluate, render_unit, render_why};
use kads_store::{EventFilter, Store};
use kads_train::train::LOCK_KEY;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::server::{internal, park, Failure, Server};
use crate::token::Scope;

const PROGRESS_KEPT: usize = 20;
const SUMMARY_RUNS: usize = 10;
const PRIOR_OUTPUTS: usize = 5;
/// Bytes of prompt.md returned in the brief.
const BRIEF_CAP: usize = 200_000;
/// Bytes accepted for one evidence attachment.
const EVIDENCE_CAP: usize = 4 * 1024 * 1024;
const FINDINGS_MAX: usize = 50;
const LIST_MAX: usize = 100;
const LIST_DEFAULT: usize = 50;
const UNIT_QUERY_MAX: usize = 200;
const UNIT_QUERY_DEFAULT: usize = 50;
const TRAIN_EVENTS: usize = 5;

/// The run-record keys the MCP tools own. A write through [`update_owned`] may set only these;
/// every other key of the record (written by the runner or another writer) is kept as it is.
pub const OWNED_KEYS: &[&str] = kads_store::MCP_OWNED_KEYS;

/// The train actions a supervisor may request (DESIGN-ROLES §8). Any other name is refused before
/// the train hook is consulted. Which of these are allowed at all is the hook's decision: the CLI
/// hook allows only the names listed in policy.toml `[actions] train` (default none, D-47).
pub(crate) const TRAIN_ACTIONS: &[&str] = &["rerun-gate", "drop-member", "bisect", "promote-request", "repair-queue"];

/// Run one allowed tool. `store` is the connection for this call.
pub(crate) fn call(
    srv: &Server,
    store: &mut Store,
    scope: &Scope,
    tool: &str,
    args: &Value,
) -> Result<Value, Failure> {
    let now = srv.now();
    match tool {
        "kads_task_get" => task_get(store, scope),
        "kads_progress" => progress(store, scope, args, now),
        "kads_finding_submit" => finding_submit(srv, store, scope, args, now),
        "kads_findings_list" => findings_list(srv, store, scope, args),
        "kads_result_submit" => submit_final(srv, store, scope, args, "result", now),
        "kads_decision_submit" => submit_final(srv, store, scope, args, "decision", now),
        "kads_evidence_attach" => evidence_attach(store, scope, args, now),
        "kads_hold" => hold(store, scope, args, now),
        "kads_ask_human" => ask_human(srv, store, scope, args, now),
        "kads_unit_query" => unit_query(store, args),
        "kads_why" => why(srv, store, args, now),
        "kads_train_status" => train_status(srv, store, args, now),
        "kads_train_action" => train_action(srv, scope, args),
        "kads_subagent_call" => match &srv.subagent_hook {
            Some(hook) => hook(scope, args).map_err(Failure::msg),
            None => Err(Failure::msg("subagent calls are not enabled for this session")),
        },
        other => Err(Failure::msg(format!("unknown tool `{other}`"))),
    }
}

fn actor(scope: &Scope) -> String {
    format!("mcp:{}", scope.agent)
}

fn role_of<'a>(srv: &'a Server, scope: &Scope) -> Result<&'a Role, Failure> {
    srv.cfg
        .role(&scope.role)
        .ok_or_else(|| Failure::msg(format!("role `{}` is not in the config", scope.role)))
}

fn load_unit(store: &Store, id: &str) -> Result<Unit, Failure> {
    store
        .get_unit(id)
        .map_err(internal)?
        .ok_or_else(|| Failure::msg(format!("unit `{id}` not found")))
}

fn load_run(store: &Store, id: i64) -> Result<RunRecord, Failure> {
    store
        .get_run(id)
        .map_err(internal)?
        .ok_or_else(|| Failure::msg(format!("run {id} not found")))
}

/// The run's dossier record as an object; a record that is not an object starts empty.
fn record_map(run: &RunRecord) -> Map<String, Value> {
    match &run.record {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    }
}

/// Read-modify-write of the run record, as one `BEGIN IMMEDIATE` transaction on the store's
/// connection. The record is read again inside the transaction, immediately before the write, so
/// a key another writer added since this call started is kept. `change` sees the current record
/// and returns the keys to set; a key outside [`OWNED_KEYS`] is refused, never written.
pub(crate) fn update_owned<F>(store: &Store, run: i64, change: F) -> Result<(), Failure>
where
    F: FnOnce(&Map<String, Value>) -> Result<Vec<(&'static str, Value)>, Failure>,
{
    store.conn().execute_batch("BEGIN IMMEDIATE").map_err(internal)?;
    let outcome = (|| {
        let current = load_run(store, run)?;
        let mut record = record_map(&current);
        for (key, value) in change(&record)? {
            if !OWNED_KEYS.contains(&key) {
                return Err(internal(format!("run record key `{key}` is not owned by MCP")));
            }
            record.insert(key.to_string(), value);
        }
        store
            .update_run_record(run, &Value::Object(record))
            .map_err(internal)
    })();
    match outcome {
        Ok(()) => store.conn().execute_batch("COMMIT").map_err(|e| {
            let _ = store.conn().execute_batch("ROLLBACK");
            internal(e)
        }),
        Err(e) => {
            let _ = store.conn().execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// A required string argument, trimmed, non-empty and at most `max` characters.
fn str_arg<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str, Failure> {
    let s = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| Failure::msg(format!("`{key}` must be a string")))?;
    if s.is_empty() {
        return Err(Failure::msg(format!("`{key}` must not be empty")));
    }
    if s.chars().count() > max {
        return Err(Failure::msg(format!(
            "`{key}` is longer than {max} characters"
        )));
    }
    Ok(s)
}

/// An optional string argument: absent or null is `None`; otherwise it must be a string.
fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, Failure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.trim()))
            .ok_or_else(|| Failure::msg(format!("`{key}` must be a string"))),
    }
}

/// Exact-match filter: an absent filter matches everything; otherwise the value must equal it.
fn exact(filter: Option<&str>, value: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) => value == Some(f),
    }
}

/// Where a role's channel writes go. The default `output_to = "unit"` means the findings channel.
fn channel_of(role: &Role) -> String {
    if role.output_to == "unit" {
        "findings".to_string()
    } else {
        role.output_to.clone()
    }
}

/// The role's output schema, parsed. `None` when the role declares no schema.
fn output_schema(srv: &Server, role: &Role) -> Result<Option<Value>, Failure> {
    if role.output.trim().is_empty() {
        return Ok(None);
    }
    let path = srv.cfg.dir.join(&role.output);
    let text = fs::read_to_string(&path)
        .map_err(|e| Failure::msg(format!("cannot read output schema `{}`: {e}", role.output)))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| Failure::msg(format!("output schema `{}` is not JSON: {e}", role.output)))
}

/// The schema for one element of `properties.findings`, with the root's `$defs` and
/// `definitions` copied in so local `$ref`s still resolve. `None` when the schema has no such
/// array; the items are then not checked item-wise.
fn findings_items(root: &Value) -> Option<Value> {
    let items = root
        .get("properties")?
        .get("findings")?
        .get("items")?
        .as_object()?;
    let mut item = items.clone();
    for key in ["$defs", "definitions"] {
        if let Some(defs) = root.get(key) {
            item.entry(key.to_string()).or_insert_with(|| defs.clone());
        }
    }
    Some(Value::Object(item))
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated at {max} bytes]", &text[..end])
}

fn task_get(store: &Store, scope: &Scope) -> Result<Value, Failure> {
    let unit = load_unit(store, &scope.unit)?;
    let current = load_run(store, scope.run)?;
    let runs = store.runs_for_unit(&scope.unit).map_err(internal)?;
    let recent: Vec<Value> = runs
        .iter()
        .rev()
        .take(SUMMARY_RUNS)
        .rev()
        .map(|r| {
            json!({
                "run": r.id, "step": r.step, "role": r.role, "agent": r.agent,
                "attempt": r.attempt, "state": r.state, "outcome": r.outcome,
                "started": r.started, "finished": r.finished,
            })
        })
        .collect();
    let prior: Vec<Value> = runs
        .iter()
        .filter(|r| r.id != scope.run)
        .filter_map(|r| {
            r.record
                .get("submitted_result")
                .map(|res| json!({"run": r.id, "step": r.step, "role": r.role, "result": res}))
        })
        .collect();
    let prior: Vec<Value> = prior
        .iter()
        .rev()
        .take(PRIOR_OUTPUTS)
        .rev()
        .cloned()
        .collect();
    let brief = match &current.run_dir {
        Some(dir) => {
            let path = Path::new(dir).join("prompt.md");
            if path.is_file() {
                let text = fs::read_to_string(&path)
                    .map_err(|e| Failure::msg(format!("cannot read {}: {e}", path.display())))?;
                Some(truncate(&text, BRIEF_CAP))
            } else {
                None
            }
        }
        None => None,
    };
    Ok(json!({
        "unit": unit,
        "run": {
            "id": current.id, "step": current.step, "role": current.role,
            "agent": current.agent, "attempt": current.attempt, "state": current.state,
        },
        "dossier": {"run_count": runs.len(), "runs": recent},
        "prior_outputs": prior,
        "brief": brief,
    }))
}

fn progress(
    store: &Store,
    scope: &Scope,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let note = str_arg(args, "note", 500)?;
    let mut kept = 0usize;
    update_owned(store, scope.run, |record| {
        let mut notes = record
            .get("progress")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        notes.push(json!({"at": now, "note": note}));
        let excess = notes.len().saturating_sub(PROGRESS_KEPT);
        notes.drain(..excess);
        kept = notes.len();
        Ok(vec![("progress", Value::Array(notes))])
    })?;
    store
        .append_event(
            &EventRecord::new(EventKind::Stage, &actor(scope), format!("progress: {note}"))
                .at(now)
                .unit(scope.unit.clone())
                .data(json!({"run": scope.run})),
        )
        .map_err(internal)?;
    Ok(json!({"ok": true, "kept": kept}))
}

fn finding_submit(
    srv: &Server,
    store: &Store,
    scope: &Scope,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let role = role_of(srv, scope)?;
    let findings = args
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::msg("`findings` must be an array"))?;
    if findings.is_empty() || findings.len() > FINDINGS_MAX {
        return Err(Failure::msg(format!(
            "`findings` takes 1 to {FINDINGS_MAX} items"
        )));
    }
    let item_schema = output_schema(srv, role)?.as_ref().and_then(findings_items);
    // Every item is checked before anything is written: one bad item stores none.
    let mut errors = Vec::new();
    for (i, finding) in findings.iter().enumerate() {
        if !finding.is_object() {
            errors.push(format!("/findings/{i}: must be an object"));
            continue;
        }
        if let Some(item) = &item_schema {
            if let Err(errs) = jsonschema::validate(item, finding) {
                errors.extend(errs.into_iter().map(|e| format!("/findings/{i}{e}")));
            }
        }
    }
    if !errors.is_empty() {
        return Err(Failure {
            message: "finding(s) rejected by the role's output schema; nothing was stored".into(),
            details: Some(json!(errors)),
        });
    }
    let channel = channel_of(role);
    let mut ids = Vec::with_capacity(findings.len());
    for finding in findings {
        let id = store
            .add_channel_record(&ChannelRecord {
                id: 0,
                channel: channel.clone(),
                producer_unit: scope.unit.clone(),
                producer_run: Some(scope.run),
                record: finding.clone(),
                child_unit: None,
                at: now,
            })
            .map_err(internal)?;
        ids.push(id);
    }
    Ok(json!({"channel": channel, "ids": ids, "count": ids.len()}))
}

fn findings_list(
    srv: &Server,
    store: &Store,
    scope: &Scope,
    args: &Value,
) -> Result<Value, Failure> {
    let role = role_of(srv, scope)?;
    let limit = match args.get("limit") {
        None | Some(Value::Null) => LIST_DEFAULT,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=LIST_MAX as u64).contains(n))
            .ok_or_else(|| Failure::msg(format!("`limit` must be 1 to {LIST_MAX}")))?
            as usize,
    };
    let query = match args.get("query") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| Failure::msg("`query` must be a string"))?
                .to_lowercase(),
        ),
    };
    let channel = channel_of(role);
    // A fan-out child also sees what its parent's channel holds, so de-duplication spans siblings.
    let unit = load_unit(store, &scope.unit)?;
    let mut producers = vec![scope.unit.clone()];
    if let Some(parent) = unit.parent {
        producers.push(parent);
    }
    let mut rows = Vec::new();
    for producer in &producers {
        rows.extend(
            store
                .channel_records(&channel, producer)
                .map_err(internal)?,
        );
    }
    rows.sort_by_key(|c| c.id);
    let matched: Vec<ChannelRecord> = rows
        .into_iter()
        .filter(|c| match &query {
            None => true,
            Some(q) => c
                .record
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|t| t.to_lowercase().contains(q)),
        })
        .collect();
    let total = matched.len();
    let findings: Vec<Value> = matched[total.saturating_sub(limit)..]
        .iter()
        .map(|c| json!({"id": c.id, "producer_unit": c.producer_unit, "record": c.record}))
        .collect();
    Ok(json!({"channel": channel, "total": total, "findings": findings}))
}

/// The final structured output of a run: `kads_result_submit` (`arg` = "result") and
/// `kads_decision_submit` (`arg` = "decision"). Both validate against the role's output schema
/// and store the value as the run's `submitted_result`, which the runner applies.
fn submit_final(
    srv: &Server,
    store: &Store,
    scope: &Scope,
    args: &Value,
    arg: &str,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let role = role_of(srv, scope)?;
    let value = args
        .get(arg)
        .ok_or_else(|| Failure::msg(format!("`{arg}` is required")))?;
    let schema = output_schema(srv, role)?
        .ok_or_else(|| Failure::msg(format!("role `{}` declares no output schema", role.name)))?;
    if let Err(errs) = jsonschema::validate(&schema, value) {
        return Err(Failure {
            message: format!("{arg} does not match the role's output schema; fix it and submit again"),
            details: Some(json!(errs)),
        });
    }
    update_owned(store, scope.run, |_| {
        Ok(vec![
            ("submitted_result", value.clone()),
            ("submitted_at", json!(now)),
        ])
    })?;
    Ok(json!({"accepted": true, "run": scope.run, "as": arg}))
}

/// A plain file name: letters, digits, `.`, `_`, `-`. No separators, not `.` or `..`.
fn plain_file_name(name: &str) -> bool {
    name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn evidence_attach(
    store: &Store,
    scope: &Scope,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let name = str_arg(args, "name", 120)?;
    if !plain_file_name(name) {
        return Err(Failure::msg(
            "`name` must be a plain file name: letters, digits, `.`, `_`, `-`",
        ));
    }
    let run = load_run(store, scope.run)?;
    let run_dir = run
        .run_dir
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| Failure::msg("this run has no run directory"))?;
    let (bytes, source) = match (args.get("content"), args.get("path")) {
        (Some(content), None) => {
            let text = content
                .as_str()
                .ok_or_else(|| Failure::msg("`content` must be a string"))?;
            (text.as_bytes().to_vec(), "content")
        }
        (None, Some(path)) => {
            let path = path
                .as_str()
                .ok_or_else(|| Failure::msg("`path` must be a string"))?;
            let src = fs::canonicalize(path)
                .map_err(|e| Failure::msg(format!("cannot open `{path}`: {e}")))?;
            let mut roots = vec![run_dir.clone()];
            let unit = load_unit(store, &scope.unit)?;
            if let Some(wt) = unit.data.get("worktree").and_then(Value::as_str) {
                roots.push(PathBuf::from(wt));
            }
            let inside = roots
                .iter()
                .filter_map(|r| fs::canonicalize(r).ok())
                .any(|r| src.starts_with(&r));
            if !inside {
                return Err(Failure::msg(
                    "`path` must be inside the run directory or the unit worktree",
                ));
            }
            if !src.is_file() {
                return Err(Failure::msg(format!("`{path}` is not a file")));
            }
            let size = fs::metadata(&src).map_err(internal)?.len();
            if size > EVIDENCE_CAP as u64 {
                return Err(Failure::msg(format!(
                    "`{path}` is larger than {EVIDENCE_CAP} bytes"
                )));
            }
            (fs::read(&src).map_err(internal)?, "path")
        }
        _ => return Err(Failure::msg("give exactly one of `content` or `path`")),
    };
    if bytes.len() > EVIDENCE_CAP {
        return Err(Failure::msg(format!(
            "content is larger than {EVIDENCE_CAP} bytes"
        )));
    }
    let dir = run_dir.join("evidence");
    fs::create_dir_all(&dir).map_err(internal)?;
    let dest = dir.join(name);
    fs::write(&dest, &bytes).map_err(internal)?;
    let digest = hex(&Sha256::digest(&bytes));
    let entry = json!({
        "name": name, "file": format!("evidence/{name}"), "bytes": bytes.len(),
        "sha256": digest, "source": source, "at": now,
    });
    update_owned(store, scope.run, |record| {
        let mut list = record
            .get("evidence")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        list.push(entry.clone());
        Ok(vec![("evidence", Value::Array(list))])
    })?;
    Ok(json!({"file": dest.display().to_string(), "bytes": bytes.len(), "sha256": digest}))
}

fn hold(
    store: &mut Store,
    scope: &Scope,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let reason = str_arg(args, "reason", 500)?;
    park(
        store,
        scope,
        &format!("agent-hold: {reason}"),
        &actor(scope),
        now,
    )?;
    Ok(json!({"held": true, "unit": scope.unit, "reason": reason}))
}

fn ask_human(
    srv: &Server,
    store: &mut Store,
    scope: &Scope,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let question = str_arg(args, "question", 500)?;
    let actor = actor(scope);
    park(store, scope, &format!("ask-human: {question}"), &actor, now)?;
    record_human(srv, store, scope, now)?;
    store
        .append_event(
            &EventRecord::new(EventKind::Notify, &actor, format!("question for a person: {question}"))
                .at(now)
                .unit(scope.unit.clone())
                .data(json!({"severity": Severity::Pipeline.as_str(), "category": "human", "question": question, "run": scope.run})),
        )
        .map_err(internal)?;
    Ok(json!({"held": true, "notified": true, "unit": scope.unit}))
}

/// The `data.human` record of a unit a session parked for a person, so `kads resolve` can resolve it
/// (DESIGN-ROLES §3). The outcomes are `resolved` when the unit's step declares that route, else the
/// outcomes of the step's role. A unit with no step (a classic unit) has no route to resolve by, so
/// it gets no record.
fn record_human(srv: &Server, store: &mut Store, scope: &Scope, now: DateTime<Utc>) -> Result<(), Failure> {
    let Some(mut unit) = store.get_unit(&scope.unit).map_err(internal)? else {
        return Ok(());
    };
    let Some(step) = unit.step.clone() else {
        return Ok(());
    };
    let cfg = &srv.cfg;
    let def = cfg.step(&step);
    let role_name = def.map(|d| d.role.clone()).unwrap_or_default();
    let declares_resolved = def.is_some_and(|d| d.next.contains_key("resolved"));
    let outcomes: Vec<String> = match cfg.role(&role_name) {
        _ if declares_resolved => vec!["resolved".to_string()],
        Some(role) => cfg.role_outcomes(role),
        None => vec!["resolved".to_string()],
    };
    let record = json!({"role": role_name, "step": step, "since": now.to_rfc3339(), "outcomes": outcomes});
    match unit.data.as_object_mut() {
        Some(map) => {
            map.insert("human".to_string(), record);
        }
        None => unit.data = json!({"human": record}),
    }
    unit.updated_at = now;
    store.upsert_unit(&unit).map_err(internal)?;
    Ok(())
}

/// Read-only, capped listing of units. Each filter is an exact match on the unit's field; `status`
/// and `state` compare the wire names (`queued`, `in-qa`, ...). Rows come in id order, first `limit`.
fn unit_query(store: &Store, args: &Value) -> Result<Value, Failure> {
    let status = opt_str(args, "status")?;
    let state = opt_str(args, "state")?;
    let step = opt_str(args, "step")?;
    let kind = opt_str(args, "kind")?;
    let parent = opt_str(args, "parent")?;
    let limit = match args.get("limit") {
        None | Some(Value::Null) => UNIT_QUERY_DEFAULT,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=UNIT_QUERY_MAX as u64).contains(n))
            .ok_or_else(|| Failure::msg(format!("`limit` must be 1 to {UNIT_QUERY_MAX}")))?
            as usize,
    };
    let units = store.list_units().map_err(internal)?;
    let mut matched = 0usize;
    let mut rows = Vec::new();
    for u in &units {
        let wanted = exact(status, Some(u.status.as_str()))
            && exact(state, u.state.map(|s| s.as_str()))
            && exact(step, u.step.as_deref())
            && exact(kind, Some(u.kind.as_str()))
            && exact(parent, u.parent.as_deref());
        if !wanted {
            continue;
        }
        matched += 1;
        if rows.len() < limit {
            rows.push(json!({
                "id": u.id,
                "kind": u.kind.as_str(),
                "title": u.title,
                "step": u.step,
                "state": u.state.map(|s| s.as_str()),
                "status": u.status.as_str(),
                "tier": u.tier,
                "pct": u.pct,
                "lane": u.lane,
            }));
        }
    }
    Ok(json!({"total": matched, "returned": rows.len(), "units": rows}))
}

/// The explain engine's text for one unit or lane (live resources, one tick), or the train state.
/// Give exactly one of `unit`, `lane` or `train: true`.
fn why(srv: &Server, store: &Store, args: &Value, now: DateTime<Utc>) -> Result<Value, Failure> {
    let unit = opt_str(args, "unit")?.filter(|s| !s.is_empty());
    let lane = opt_str(args, "lane")?.filter(|s| !s.is_empty());
    let train = match args.get("train") {
        None | Some(Value::Null) => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Failure::msg("`train` must be true or false"))?,
    };
    let chosen = [unit.is_some(), lane.is_some(), train]
        .iter()
        .filter(|b| **b)
        .count();
    if chosen != 1 {
        return Err(Failure::msg("give exactly one of `unit`, `lane` or `train: true`"));
    }
    let cfg = srv.cfg.as_ref();
    let text = if train {
        let world = kads_train::sweep::dispatch_world(cfg, store, now, kads_ui::live_resources(cfg)).map_err(internal)?;
        let active = kads_train::ci::policy_active(cfg, &world);
        kads_train::why_train(store, &cfg.repo, &cfg.policy, &active, now)
    } else {
        let w = kads_train::sweep::dispatch_world(cfg, store, now, kads_ui::live_resources(cfg)).map_err(internal)?;
        let plan = evaluate(cfg, &w);
        match (unit, lane) {
            (Some(u), _) => render_unit(cfg, &w, &plan, u),
            (None, Some(l)) => {
                if cfg.lane(l).is_none() {
                    return Err(Failure::msg(format!("no lane named `{l}` in lanes.toml")));
                }
                render_why(cfg, &w, &plan, Some(l), false)
            }
            (None, None) => {
                return Err(Failure::msg("give exactly one of `unit`, `lane` or `train: true`"))
            }
        }
    };
    Ok(json!({"text": text.trim_end()}))
}

/// The merge train, read-only: the last Train events (optionally only those whose summary has a
/// name), the lock, the candidate count from the train's own explain text, and that text.
fn train_status(
    srv: &Server,
    store: &Store,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let name = opt_str(args, "train")?.filter(|s| !s.is_empty());
    let events = store
        .events(&EventFilter {
            kind: Some(EventKind::Train),
            limit: Some(TRAIN_EVENTS),
            ..Default::default()
        })
        .map_err(internal)?;
    let rows: Vec<Value> = events
        .iter()
        .filter(|e| match name {
            None => true,
            Some(n) => e.summary.contains(n),
        })
        .map(|e| json!({"at": e.at, "summary": e.summary, "actor": e.actor}))
        .collect();
    let lock = store.kv_get(LOCK_KEY).map_err(internal)?;
    let cfg = srv.cfg.as_ref();
    let world = kads_train::sweep::dispatch_world(cfg, store, now, kads_ui::live_resources(cfg)).map_err(internal)?;
    let active = kads_train::ci::policy_active(cfg, &world);
    let explain = kads_train::why_train(store, &cfg.repo, &cfg.policy, &active, now);
    // The explain text reports `candidates: N (fix base ...)`, or `candidates: unknown (...)`.
    let candidates = explain
        .lines()
        .find_map(|l| l.strip_prefix("candidates: "))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok());
    Ok(json!({
        "trains": rows,
        "lock": lock,
        "candidates": candidates,
        "why": explain.trim_end(),
    }))
}

/// A train action the supervisor asked for. The name must be in [`TRAIN_ACTIONS`]; the action
/// itself runs in the train hook, which the supervisor wires (R7). Without a hook it is refused.
fn train_action(srv: &Server, scope: &Scope, args: &Value) -> Result<Value, Failure> {
    let action = str_arg(args, "action", 40)?;
    if !TRAIN_ACTIONS.contains(&action) {
        return Err(Failure::msg(format!(
            "unknown train action `{action}`; declared: {}",
            TRAIN_ACTIONS.join(", ")
        )));
    }
    match args.get("args") {
        None | Some(Value::Null) => {}
        Some(v) if v.is_object() => {}
        Some(_) => return Err(Failure::msg("`args` must be an object")),
    }
    match &srv.train_hook {
        Some(hook) => hook(scope, "kads_train_action", args).map_err(Failure::msg),
        None => Err(Failure::msg("train actions are not enabled (R7)")),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
