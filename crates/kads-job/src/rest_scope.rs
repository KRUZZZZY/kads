//! The scope of the rest after a session that could not start (stream/rest).
//!
//! A refusal about the provider or the model itself (a plan or usage limit, quota, a rate limit, an
//! overload or outage, an unknown model id, an expired login) rests the model, so every lane on it
//! holds at `provider_resting`, as before. A failure local to one lane (its jail or sandbox
//! profile, a missing prompt or program, a bad command line, a tool or MCP config error, a KADS
//! driver error) rests that lane only, as the rest target `lane:<name>` that the `lane_resting`
//! gate reads; other lanes on the same model keep running. The lane rest backs off: it doubles
//! with each failed start in a row, counted as `kads health` counts them
//! (`Store::lane_failed_in_a_row`), up to `[reliability.refusal].lane_rest_max_s`.
//!
//! A refusal with no recognisable cause (the CLI exited at once with no tokens and no words this
//! module knows) is ambiguous: the lane rests first, and the model rests too only once
//! `escalate_lanes` different lanes on that model have refused that way within `escalate_window`.
//! Each lane rest writes a `rest` event, which is what the escalation counts.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use kads_adapters::StopReason;
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::{EventRecord, Rest};
use kads_store::{EventFilter, Store};
use serde_json::json;

/// The prefix of a lane rest's target in the `rests` table.
pub const LANE_TARGET_PREFIX: &str = "lane:";

/// The rest target that holds one lane.
pub fn lane_target(lane: &str) -> String {
    format!("{LANE_TARGET_PREFIX}{lane}")
}

/// Who a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The provider, the model or the account: rest the model (or block the account).
    Model,
    /// Something local to the lane; the cause names it for `kads why`.
    Lane { cause: &'static str },
    /// No recognisable cause: rest the lane, escalate on the escalation rule.
    Ambiguous,
}

/// Words that put a refusal on the provider or model. Checked before the local words, so "the
/// selected model is not found" is about the model even though it says "not found".
const MODEL_WORDS: &[&str] = &[
    "selected model",
    "unknown model",
    "model not found",
    "model_not_found",
    "invalid model",
    "no such model",
    "model is not available",
    "not a valid model",
    "unsupported model",
    "rate limit",
    "rate_limit",
    "ratelimit",
    "too many requests",
    "quota",
    "usage limit",
    "plan limit",
    "limit reached",
    "hit your limit",
    "limit exceeded",
    "credit balance",
    "insufficient credit",
    "insufficient_quota",
    "billing",
    "overloaded",
    "service unavailable",
    "bad gateway",
    "gateway timeout",
    "internal server error",
    "server error",
    "api error",
    "upstream",
    "unauthorized",
    "unauthorised",
    "authentication",
    "invalid api key",
    "invalid x-api-key",
    "api key",
    "oauth",
    "token has expired",
    "token expired",
    "/login",
    "not logged in",
    "log in again",
    "login required",
];

/// HTTP status codes that put a refusal on the provider, matched as whole words.
const MODEL_CODES: &[&str] = &["401", "402", "403", "429", "500", "502", "503", "504", "529"];

/// Local words, each with the cause `kads why` names.
const LOCAL_WORDS: &[(&str, &str)] = &[
    ("bwrap", "the jail (sandbox profile) refused to start"),
    ("bubblewrap", "the jail (sandbox profile) refused to start"),
    ("landlock", "the jail (sandbox profile) refused to start"),
    ("seccomp", "the jail (sandbox profile) refused to start"),
    ("jail", "the jail (sandbox profile) refused to start"),
    ("sandbox", "the jail (sandbox profile) refused to start"),
    ("unshare", "the jail (sandbox profile) refused to start"),
    ("uid map", "the jail (sandbox profile) refused to start"),
    ("pivot_root", "the jail (sandbox profile) refused to start"),
    ("prompt", "a prompt file or template is missing or bad"),
    ("unknown option", "a bad command line for the agent"),
    ("unrecognized option", "a bad command line for the agent"),
    ("unrecognised option", "a bad command line for the agent"),
    ("unrecognized argument", "a bad command line for the agent"),
    ("unexpected argument", "a bad command line for the agent"),
    ("invalid argument", "a bad command line for the agent"),
    ("invalid value", "a bad command line for the agent"),
    ("unknown flag", "a bad command line for the agent"),
    ("unknown command", "a bad command line for the agent"),
    ("usage:", "a bad command line for the agent"),
    ("mcp", "a tool or MCP config error"),
    ("config", "a tool or MCP config error"),
    ("settings.json", "a tool or MCP config error"),
    ("toml", "a tool or MCP config error"),
    ("failed to parse", "a tool or MCP config error"),
    ("parse error", "a tool or MCP config error"),
    ("no such file", "a missing file or program"),
    ("command not found", "a missing file or program"),
    ("enoent", "a missing file or program"),
    ("cannot find", "a missing file or program"),
    ("can't find", "a missing file or program"),
    ("permission denied", "a local permission error"),
    ("read-only file system", "a local permission error"),
    ("eacces", "a local permission error"),
];

/// Cause named for a driver error (the session could not be run by KADS).
pub const DRIVER_CAUSE: &str = "a KADS driver error";

/// Classify a refusal's reason. The adapter's own prefix ("exited rc=1 with no tokens within 0s")
/// carries no cause, so only the words after it are read.
pub fn classify(reason: &str) -> Scope {
    let said = said_of(reason).to_lowercase();
    if said.trim().is_empty() {
        return Scope::Ambiguous;
    }
    let words: Vec<&str> = said.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if MODEL_WORDS.iter().any(|w| said.contains(w)) || MODEL_CODES.iter().any(|c| words.contains(c)) {
        return Scope::Model;
    }
    if let Some((_, cause)) = LOCAL_WORDS.iter().find(|(w, _)| said.contains(w)) {
        return Scope::Lane { cause };
    }
    Scope::Ambiguous
}

/// The words of a refusal after the adapter's "exited rc=N with no tokens within Ns" prefix.
fn said_of(reason: &str) -> &str {
    let Some(at) = reason.find("with no tokens within") else { return reason };
    let rest = &reason[at..];
    rest.find(": ").map_or("", |i| &rest[i + 2..])
}

/// The lane rest after `failed` failed starts in a row: `lane_rest_s` doubled per further failure,
/// capped at `lane_rest_max_s`.
pub fn lane_rest_secs(cfg: &ConfigSet, failed: usize) -> u64 {
    let rf = &cfg.policy.reliability.refusal;
    let shift = u32::try_from(failed.saturating_sub(1)).unwrap_or(u32::MAX).min(20);
    rf.lane_rest_s.saturating_mul(1u64 << shift).min(rf.lane_rest_max_s.max(rf.lane_rest_s))
}

/// What a lane rest is about, written on its `rest` event.
pub struct LaneRest<'a> {
    pub lane: &'a str,
    /// The model the session ran (empty when not known).
    pub model: &'a str,
    pub cause: &'a str,
    pub reason: &'a str,
    /// An ambiguous refusal: counted by the escalation rule.
    pub ambiguous: bool,
    pub source: &'a str,
}

/// Rest one lane with back-off, record a `rest` event, and return the rest's end.
pub fn rest_lane(store: &Store, cfg: &ConfigSet, r: &LaneRest, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let failed = store.lane_failed_in_a_row(r.lane)?.max(1);
    let secs = lane_rest_secs(cfg, failed);
    let until = now + Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX));
    let text = format!(
        "lane {} only ({}; failed start {failed} in a row, rest {}m): {}",
        r.lane,
        r.cause,
        secs / 60,
        r.reason
    );
    store.set_rest(&Rest { target: lane_target(r.lane), until, reason: text.clone() })?;
    store.append_event(
        &EventRecord::new(EventKind::Rest, r.source, format!("rested {text}"))
            .at(now)
            .lane(r.lane)
            .data(json!({
                "scope": "lane",
                "model": r.model,
                "cause": r.cause,
                "ambiguous": r.ambiguous,
                "failed_in_a_row": failed,
                "secs": secs,
                "until": until,
            })),
    )?;
    Ok(until)
}

/// Rest a lane for a fixed time (a runner that cannot be built has no session to count).
pub fn rest_lane_for(store: &Store, lane: &str, cause: &str, reason: &str, until: DateTime<Utc>, source: &str, now: DateTime<Utc>) -> Result<()> {
    let text = format!("lane {lane} only ({cause}): {reason}");
    store.set_rest(&Rest { target: lane_target(lane), until, reason: text.clone() })?;
    store.append_event(
        &EventRecord::new(EventKind::Rest, source, format!("rested {text}"))
            .at(now)
            .lane(lane)
            .data(json!({"scope": "lane", "cause": cause, "ambiguous": false, "until": until})),
    )?;
    Ok(())
}

/// The different lanes whose ambiguous refusals on `model` rested them within the window ending
/// at `now` (the `rest` events, newest last).
pub fn ambiguous_lanes(store: &Store, cfg: &ConfigSet, model: &str, now: DateTime<Utc>) -> Result<Vec<String>> {
    let since = now - cfg.policy.reliability.refusal.escalate_window();
    let events = store.events(&EventFilter { since: Some(since), kind: Some(EventKind::Rest), ..Default::default() })?;
    let mut lanes: Vec<String> = Vec::new();
    for e in events.iter().filter(|e| e.at <= now) {
        let ambiguous = e.data.get("ambiguous").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let same = e.data.get("model").and_then(serde_json::Value::as_str) == Some(model);
        if let (true, true, Some(lane)) = (ambiguous, same, e.lane.as_deref()) {
            if !lanes.iter().any(|l| l == lane) {
                lanes.push(lane.to_string());
            }
        }
    }
    Ok(lanes)
}

/// The escalation rule: after an ambiguous refusal rested `lane`, rest `model` for `secs` when
/// `escalate_lanes` different lanes on it have refused that way within the window. Returns
/// whether the model was rested.
pub fn escalate(store: &Store, cfg: &ConfigSet, model: &str, reason: &str, secs: u64, source: &str, now: DateTime<Utc>) -> Result<bool> {
    let need = cfg.policy.reliability.refusal.escalate_lanes.max(1) as usize;
    let lanes = ambiguous_lanes(store, cfg, model, now)?;
    if lanes.len() < need {
        return Ok(false);
    }
    let text = format!(
        "{} lanes on {model} refused with no recognisable cause within {} ({}): {reason}",
        lanes.len(),
        cfg.policy.reliability.refusal.escalate_window,
        lanes.join(", ")
    );
    let until = now + Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX));
    store.set_rest(&Rest { target: model.to_string(), until, reason: text.clone() })?;
    store.append_event(
        &EventRecord::new(EventKind::Rest, source, format!("rested model {model}: {text}"))
            .at(now)
            .data(json!({"scope": "model", "model": model, "lanes": lanes, "secs": secs, "until": until})),
    )?;
    Ok(true)
}

/// What a stalled session leaves behind (D-175). A session the watchdog stopped for silence (no
/// first output within `first_event_s`, or quiet for `quiet_s`) is not evidence that the provider
/// is down: one stuck session rests nothing, and the other lanes on its model keep running. The model
/// rests, for its provider's `rest_s` (provider trouble, not `limited_rest_s`, which is for usage
/// limits), once `stall_rest_after` sessions on it have stalled within `stall_window_s`, counted
/// from the `sessions` table (`Store::recent_stalls`; the caller has already finished this
/// session's row). Any other stop reason (a wall-clock timeout) is not a stall here and returns
/// false; the caller settles it. Returns whether the model rested.
pub fn stall(store: &Store, cfg: &ConfigSet, model: &str, reason: &StopReason, source: &str, now: DateTime<Utc>) -> Result<bool> {
    if !matches!(reason, StopReason::Quiet { .. } | StopReason::FirstEventTimeout { .. }) {
        return Ok(false);
    }
    let (need, window_s, rest_s) = cfg
        .model_provider(model)
        .map_or((STALL_REST_AFTER_DEFAULT, STALL_WINDOW_S_DEFAULT, REST_S_DEFAULT), |p| {
            (p.stall_rest_after, p.stall_window_s, p.rest_s)
        });
    if need == 0 {
        return Ok(false);
    }
    let stalls = store.recent_stalls(model, need as usize)?;
    let (Some(newest), Some(oldest)) = (stalls.first(), stalls.last()) else {
        return Ok(false);
    };
    let window = Duration::seconds(i64::try_from(window_s).unwrap_or(i64::MAX));
    if stalls.len() < need as usize || *newest - *oldest > window {
        return Ok(false);
    }
    // The stalls are measured from when they ended; `now` may be the job's start, before this one.
    let at = (*newest).max(now);
    let until = at + Duration::seconds(i64::try_from(rest_s).unwrap_or(i64::MAX));
    let text = format!("{} sessions on {model} stalled within {window_s} s, the last {reason:?}", stalls.len());
    store.set_rest(&Rest { target: model.to_string(), until, reason: text.clone() })?;
    store.append_event(
        &EventRecord::new(EventKind::Rest, source, format!("rested model {model}: {text}"))
            .at(at)
            .data(json!({"scope": "model", "model": model, "stalls": stalls.len(), "window_s": window_s, "secs": rest_s, "until": until})),
    )?;
    Ok(true)
}

/// The provider defaults (`Provider::default`) for a model whose provider is not in the config.
const STALL_REST_AFTER_DEFAULT: u32 = 3;
const STALL_WINDOW_S_DEFAULT: u64 = 600;
const REST_S_DEFAULT: u64 = 900;
