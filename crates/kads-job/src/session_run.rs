//! A `runs` row for each built-in fix and review session, so `kads stats`, `kads task` and the
//! dashboard see them as they see generic role runs.
//!
//! `builtin:fix` and `builtin:review` keep their own session records, run directories and ledger
//! rows; this module only mirrors each session into `runs` (role, step, agent, lane, round,
//! prompt sha, outcome, tokens, cost, duration). It writes no dossier directory: the row's
//! `run_dir` is the session's own run directory.

use std::cell::Cell;

use anyhow::Result;
use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::ConfigSet;
use kads_core::records::{RunRecord, Unit};
use kads_store::Store;
use serde_json::json;
use sha2::{Digest, Sha256};

/// The run row of a session in progress: `(run id, session id)`. Set when the session record is
/// written, read once the job has decided the outcome.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    ids: Cell<Option<(i64, i64)>>,
    label: Cell<Option<&'static str>>,
}

impl Tracker {
    /// The outcome the job decided (`accept`, `rework`, `pass`, ...). Without one, the run's
    /// outcome is the session's state (`limit`, `refused`, ...).
    pub(crate) fn set_outcome(&self, label: &'static str) {
        self.label.set(Some(label));
    }
}

/// What one session's run row is made of.
pub(crate) struct Start<'a> {
    pub engine: &'a str,
    pub unit: &'a Unit,
    pub lane: &'a str,
    pub agent: &'a str,
    pub account: Option<&'a str>,
    pub attempt: u32,
    pub run_dir: &'a str,
    pub prompt: &'a str,
    pub session: i64,
    pub now: DateTime<Utc>,
}

/// The role a built-in engine runs under: the configured role with that engine, else its classic
/// name (`fix` / `review`).
fn role_for(cfg: &ConfigSet, engine: &str) -> String {
    cfg.roles
        .role
        .iter()
        .find(|r| r.engine == engine)
        .map(|r| r.name.clone())
        .unwrap_or_else(|| engine.trim_start_matches("builtin:").to_string())
}

/// sha256 of the prompt text, as `kads_core::prompt::Rendered::sha256` computes it.
pub(crate) fn prompt_sha(text: &str) -> String {
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    format!("{:x}", h.finalize())
}

/// Open the run row and remember it in `tracker`.
pub(crate) fn start(store: &Store, cfg: &ConfigSet, tracker: &Tracker, s: &Start<'_>) -> Result<()> {
    let role = role_for(cfg, s.engine);
    let step = s
        .unit
        .step
        .clone()
        .or_else(|| cfg.pipeline.step.iter().find(|st| st.role == role).map(|st| st.name.clone()))
        .unwrap_or_else(|| role.clone());
    let pipeline = s
        .unit
        .pipeline
        .clone()
        .or_else(|| cfg.pipeline.pipeline.as_ref().map(|h| h.name.clone()))
        .unwrap_or_default();
    let sha = prompt_sha(s.prompt);
    let record = json!({
        "schema": crate::dossier::RECORD_SCHEMA,
        "unit": s.unit.id,
        "pipeline": pipeline,
        "step": step,
        "role": role,
        "engine": s.engine,
        "agent": s.agent,
        "lane": s.lane,
        "attempt": s.attempt,
        "started": s.now.to_rfc3339_opts(SecondsFormat::Millis, true),
        "state": "running",
        "outcome": null,
        "account": s.account,
        "model": s.agent,
        "session": s.session,
        "prompt": {"sha256": sha, "variant": null, "sources": []},
        "tokens": {"input": null, "output": null},
        "cost_usd": null,
        "legacy": false,
    });
    let id = store.start_run(&RunRecord {
        id: 0,
        unit: s.unit.id.clone(),
        pipeline,
        step,
        role,
        agent: s.agent.to_string(),
        lane: Some(s.lane.to_string()),
        attempt: s.attempt,
        started: s.now,
        finished: None,
        state: "running".to_string(),
        outcome: None,
        prompt_sha: Some(sha),
        variant: None,
        config_snapshot: None,
        parent_run: None,
        run_dir: Some(s.run_dir.to_string()),
        record,
    })?;
    tracker.ids.set(Some((id, s.session)));
    Ok(())
}

/// Close the run row of `tracker`, if one was opened: the session's state, tokens, cost and
/// duration, and the outcome the job set (else `fallback`, else the session's state). A run whose
/// session was never started has no row; nothing is written then.
pub(crate) fn finish(store: &Store, tracker: &Tracker, fallback: Option<&str>, now: DateTime<Utc>) -> Result<()> {
    let Some((run_id, session_id)) = tracker.ids.take() else {
        return Ok(());
    };
    let Some(mut run) = store.get_run(run_id)? else {
        return Ok(());
    };
    let session = store.sessions_for_unit(&run.unit)?.into_iter().find(|s| s.id == session_id);
    let state = session.as_ref().map_or("driver-error", |s| s.state.as_str()).to_string();
    let state = if state == "running" { "driver-error".to_string() } else { state };
    let outcome = tracker
        .label
        .take()
        .map(str::to_string)
        .or_else(|| fallback.map(str::to_string))
        .unwrap_or_else(|| state.clone());
    let finished = session.as_ref().and_then(|s| s.finished).unwrap_or(now);
    let record = &mut run.record;
    record["state"] = json!(state);
    record["outcome"] = json!(outcome);
    record["finished"] = json!(finished.to_rfc3339_opts(SecondsFormat::Millis, true));
    record["duration_s"] = json!((finished - run.started).num_seconds());
    if let Some(s) = &session {
        record["tokens"] = json!({"input": s.input_tokens, "output": s.output_tokens});
        record["cost_usd"] = json!(s.cost_usd);
        record["rc"] = json!(s.rc);
    }
    store.finish_run(run_id, &state, Some(&outcome), finished, &run.record)?;
    Ok(())
}
