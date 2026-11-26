//! The status view model: one JSON object with the 29 top-level keys of the old Zene Status app
//! (`spec/areas/09-status-view-model.md` section a), in the same order, plus one extra key
//! `kads` (dispatch explanations, slot picture, schema version).
//!
//! Population, by the classes of spec section c:
//!
//! * **Fully populated from KADS data (K):** `at`, `day`, `epoch`, `lanes`, `sessions`,
//!   `accounts`, `quotas`, `progress`, `v24`, `totals`, `numbers`, `queue_line`, `ladder`,
//!   `tiers`, `events`, `attention`, `headline`.
//! * **Partially populated (K with A/Z parts):** `health` (two chips from lane counts; the merge
//!   train, hosted CI and task prep chips read their schedule jobs, stream/observe); `machine` (RAM and disk only, with
//!   `pct` null because the store holds no totals); `schedule` (active rests only, not the
//!   MODEL-SCHEDULE or OpenCode hold files).
//! * **Empty, neutral values (Z, no KADS equivalent yet):** `train` (state `""`, level `off`,
//!   empty lists), `builds` `[]`, `top` `""`, `plan_value` `[]`, `delivered` `[]`, `milestones`
//!   `[]`, `notes` `[]`, `pipeline_notes` `[]`, `background` `[]`.
//!
//! Field names inside the populated keys follow the old app. Where KADS has no value, the field
//! is `""`, `null`, `[]` or `0` as the shape allows. Extra fields that the old app did not emit
//! are noted at their construction site. Counts are JSON numbers; display strings are JSON strings.
//!
//! Store read failures never abort the build: the failed read counts as empty and an `attention`
//! item at level `bad` records it.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Duration, Local, SecondsFormat, Utc};
use kads_core::config::{ConfigSet, Lane, RoleKind};
use kads_core::model::{EventKind, LaneRole, StepState, UnitKind, UnitStatus, Verdict};
use kads_core::records::{EventRecord, RunRecord, Unit};
use kads_core::timeutil::{fmt_duration, fmt_local};
use kads_dispatch::{clears_text_at, slots_json, Plan, World};
use kads_quota::resources::ram_floor;

use crate::heartbeat::{heartbeat, Heartbeat};
use kads_quota::{admit, Admit};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

/// Events shown in `events`, newest first.
const RECENT_EVENTS: usize = 14;
/// Event text is cut to this many characters (the old app's limit).
const EVENT_TEXT_CHARS: usize = 220;

/// Runs listed in `kads.recent_runs`, newest first.
const RECENT_RUNS: usize = 30;

/// Version of the `kads` object in the view model. Version 1 gained `pipeline`, `roles`,
/// `recent_runs` and `awaiting_human` as additive keys; the shape of the others is unchanged.
/// `agents`, `health` and `machine` (stream/observe) are additive too, so the version stays.
const KADS_VERSION: u64 = 1;

/// Quota level from a usage percentage: `bad` from 90, `warn` from 75, else `ok`.
pub fn pct_level(p: f64) -> &'static str {
    if p >= 90.0 {
        "bad"
    } else if p >= 75.0 {
        "warn"
    } else {
        "ok"
    }
}

/// Build the view model. Reads only: the store is queried, nothing is written.
pub fn build(cfg: &ConfigSet, store: &Store, world: &World, plan: &Plan, now: DateTime<Utc>) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let accepted = store
        .accepted_rows()
        .unwrap_or_else(|e| {
            errors.push(format!("accepted ledger: {e}"));
            Vec::new()
        });
    let recent = store
        .events(&EventFilter { limit: Some(RECENT_EVENTS), ..Default::default() })
        .unwrap_or_else(|e| {
            errors.push(format!("event log: {e}"));
            Vec::new()
        });
    let since = now - day();
    let verdict_events = store
        .events(&EventFilter { since: Some(since), kind: Some(EventKind::Verdict), ..Default::default() })
        .unwrap_or_else(|e| {
            errors.push(format!("verdict events: {e}"));
            Vec::new()
        });

    let beats = heartbeat(store, now, &cfg.policy.reliability)
        .map_err(|e| errors.push(format!("heartbeat: {e}")))
        .ok();
    let recent_runs = recent_runs_section(store)
        .unwrap_or_else(|e| {
            errors.push(format!("recent runs: {e}"));
            json!([])
        });
    let awaiting_human = awaiting_section(store)
        .unwrap_or_else(|e| {
            errors.push(format!("awaiting human: {e}"));
            json!([])
        });
    let agents = crate::agents::agents_json(cfg, store, now, crate::agents::RECENT_FINISHED).unwrap_or_else(|e| {
        errors.push(format!("agents: {e}"));
        json!({ "working": [], "recent": [], "counts": {} })
    });
    let health = crate::health::health(cfg, store, world, now, None);
    let machine_history = crate::machine::history_json(store, now);
    let lanes = lanes_section(cfg, world, plan);
    let accounts = accounts_section(cfg, world, now);
    let quotas = quotas_section(cfg, world, now);
    let attention = attention_section(cfg, world, plan, now, &quotas, &errors, beats.as_ref(), health.drain.is_some());
    let headline = headline_section(cfg, world, &attention);
    let counts = unit_counts(cfg, &world.units, &accepted, now);

    let mut top = serde_json::Map::new();
    let entries: Vec<(&str, Value)> = vec![
        ("at", json!(local_time(now))),
        ("day", json!(now.with_timezone(&Local).format("%a %d %b").to_string())),
        ("epoch", json!(now.timestamp_millis() as f64 / 1000.0)),
        ("lanes", json!(lanes.rows)),
        ("sessions", sessions_section(cfg, world, now, &agents)),
        ("accounts", accounts),
        ("train", empty_train()),
        ("health", health_section(cfg, store, world, now)),
        ("quotas", quotas.rows),
        ("machine", machine_section(cfg, world)),
        ("builds", json!([])),
        ("top", json!("")),
        ("plan_value", json!([])),
        ("progress", progress_section(&world.units)),
        ("v24", v24_section(&verdict_events, counts.accepted_24h)),
        ("delivered", json!([])),
        ("totals", totals_section(&accepted)),
        ("numbers", numbers_section(cfg, &world.units, &accepted, now)),
        ("queue_line", json!(queue_line(&counts, world))),
        ("ladder", ladder_section(cfg, &world.units)),
        ("tiers", json!(tiers_note(cfg))),
        ("milestones", json!([])),
        ("events", events_section(&recent)),
        ("notes", json!([])),
        ("pipeline_notes", json!([])),
        ("background", json!([])),
        ("schedule", schedule_section(world, now)),
        ("attention", attention.clone()),
        ("headline", headline),
    ];
    for (key, value) in entries {
        top.insert(key.to_string(), value);
    }
    top.insert(
        "kads".to_string(),
        json!({
            "why": why_section(cfg, world, plan, now),
            "slots": slots_json(cfg, world, plan),
            "heartbeat": beats.as_ref().map_or(Value::Null, Heartbeat::to_json),
            "pipeline": pipeline_section(cfg, &world.units),
            "roles": roles_section(cfg),
            "recent_runs": recent_runs,
            "awaiting_human": awaiting_human,
            "agents": agents,
            "health": health.to_json(),
            "machine": machine_history,
            "version": KADS_VERSION,
        }),
    );
    Value::Object(top)
}

// ----- helpers ----------------------------------------------------------------------------

fn local_time(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%H:%M:%S").to_string()
}

fn hhmm(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%H:%M").to_string()
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Minutes from `then` to `now`, rounded to the nearest minute, never negative.
fn minutes_since(then: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    ((now - then).num_seconds().max(0) + 30) / 60
}

/// Truncate by characters, never by bytes.
fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The 24-hour window of `v24`, `numbers` and the held-units attention rule.
fn day() -> Duration {
    Duration::hours(24)
}

fn count<T>(items: impl IntoIterator<Item = T>) -> usize {
    items.into_iter().count()
}

fn is_done(status: UnitStatus) -> bool {
    matches!(status, UnitStatus::Accepted | UnitStatus::Integrated)
}

fn is_bug_kind(kind: UnitKind) -> bool {
    matches!(kind, UnitKind::Bug | UnitKind::Claim | UnitKind::TestFix)
}

fn is_feature_kind(kind: UnitKind) -> bool {
    kind == UnitKind::Feature
}

/// The first gate-level result for a lane, if the plan has one.
fn lane_result<'a>(plan: &'a Plan, lane: &str) -> Option<&'a kads_core::records::GateResult> {
    plan.results.iter().find(|r| r.lane == lane)
}

/// Verdict word of a review event: `data.verdict` if present, else the first word of the summary.
fn verdict_of(e: &EventRecord) -> Option<Verdict> {
    e.data
        .get("verdict")
        .and_then(Value::as_str)
        .and_then(Verdict::parse_loose)
        .or_else(|| {
            e.summary
                .split_whitespace()
                .next()
                .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_'))
                .and_then(Verdict::parse_loose)
        })
}

// ----- lanes ------------------------------------------------------------------------------

struct LanesSection {
    rows: Vec<Value>,
}

struct LaneState {
    state: String,
    level: &'static str,
    reason: String,
    gate: String,
}

/// Lane state text and level: disabled, holds a running unit, would start, or blocked by a gate.
fn lane_state(lane: &Lane, world: &World, plan: &Plan) -> LaneState {
    if !lane.enabled {
        return LaneState { state: "disabled".into(), level: "off", reason: String::new(), gate: String::new() };
    }
    if let Some(s) = world.running.iter().find(|s| s.lane == lane.name) {
        return LaneState {
            state: format!("holds {}", s.unit),
            level: "busy",
            reason: String::new(),
            gate: "running".into(),
        };
    }
    match lane_result(plan, &lane.name) {
        Some(r) if r.passed => LaneState {
            state: format!("free: would start {}", r.unit.as_deref().unwrap_or("?")),
            level: "ok",
            reason: r.reason.clone(),
            gate: r.gate.clone(),
        },
        Some(r) => LaneState {
            state: format!("blocked: {}", r.gate),
            level: "warn",
            reason: r.reason.clone(),
            gate: r.gate.clone(),
        },
        None => LaneState {
            state: "blocked: no gate result".into(),
            level: "warn",
            reason: String::new(),
            gate: String::new(),
        },
    }
}

fn lanes_section(cfg: &ConfigSet, world: &World, plan: &Plan) -> LanesSection {
    let rows = cfg
        .lanes
        .lane
        .iter()
        .map(|lane| {
            let st = lane_state(lane, world, plan);
            let running_on: Vec<&kads_core::records::SessionRecord> =
                world.running.iter().filter(|s| s.lane == lane.name).collect();
            let account = running_on
                .first()
                .and_then(|s| s.account.clone())
                .or_else(|| lane_result(plan, &lane.name).filter(|r| r.passed).and_then(|r| r.account.clone()))
                .or_else(|| lane.account.clone())
                .unwrap_or_default();
            let runner = lane.runner.clone().unwrap_or_default();
            let (model, effort, pairing) = match (&runner.model, &runner.pairing) {
                (Some(m), _) => (
                    m.clone(),
                    runner.effort.map(|e| e.as_str().to_string()).unwrap_or_default(),
                    String::new(),
                ),
                (None, Some(p)) => {
                    let lead = cfg
                        .lane_models(lane)
                        .into_iter()
                        .find(|(side, _, _)| side.as_str() == "lead")
                        .map(|(_, m, e)| (m, e.map(|e| e.as_str().to_string()).unwrap_or_default()))
                        .unwrap_or_default();
                    (lead.0, lead.1, p.clone())
                }
                (None, None) => (String::new(), String::new(), String::new()),
            };
            json!({
                "name": lane.name,
                "enabled": lane.enabled,
                "role": lane.role.as_str(),
                "model": model,
                "effort": effort,
                "pairing": pairing,
                "account": account,
                "tiers": lane.tiers.join(", "),
                "state": st.state,
                "level": st.level,
                "reason": st.reason,
                "gate": st.gate,
                "running": running_on.len(),
            })
        })
        .collect();
    LanesSection { rows }
}

// ----- sessions ---------------------------------------------------------------------------

/// `sessions`: every session the world counts as running, the supervisor's in-flight ones too.
/// Extra fields (stream/observe): `phase`, `harness`, tokens and cost so far, from the agents view.
fn sessions_section(cfg: &ConfigSet, world: &World, now: DateTime<Utc>, agents: &Value) -> Value {
    let working = agents.get("working").and_then(Value::as_array).cloned().unwrap_or_default();
    let rows: Vec<Value> = world
        .running
        .iter()
        .map(|s| {
            let who = cfg
                .model_provider(&s.model)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| s.adapter.clone());
            let started = s.started.to_rfc3339_opts(SecondsFormat::Secs, true);
            let agent = working.iter().find(|a| {
                a.get("lane").and_then(Value::as_str) == Some(s.lane.as_str())
                    && a.get("unit").and_then(Value::as_str) == Some(s.unit.as_str())
                    && a.get("started").and_then(Value::as_str) == Some(started.as_str())
            });
            let field = |k: &str| agent.and_then(|a| a.get(k)).cloned().unwrap_or(Value::Null);
            let phase = agent
                .and_then(|a| a.get("phase").and_then(Value::as_str))
                .map_or_else(|| crate::agents::row_phase(s).to_string(), str::to_string);
            json!({
                "lane": s.lane,
                "who": who,
                "role": s.role.as_str(),
                "item": s.unit,
                "detail": s.model,
                "account": s.account.clone().unwrap_or_default(),
                "min": minutes_since(s.started, now),
                "phase": phase,
                "harness": field("harness"),
                "input_tokens": field("input_tokens"),
                "output_tokens": field("output_tokens"),
                "cost_usd": field("cost_usd"),
            })
        })
        .collect();
    json!(rows)
}

// ----- accounts and quotas ----------------------------------------------------------------

/// Verdict level for an account: `ok` when admitted, `warn` for a brake or a soft hold, `bad` for
/// a hard block, `off` when the account is disabled or unknown.
fn admit_level(a: &Admit) -> &'static str {
    match a {
        Admit::Ok => "ok",
        Admit::Brake { .. }
        | Admit::Stale { .. }
        | Admit::Reserve { .. }
        | Admit::Infra { .. }
        | Admit::Protected { .. }
        | Admit::WeeklyReserve { .. } => "warn",
        Admit::Unknown | Admit::Disabled => "off",
        Admit::Identity { .. } | Admit::Limit { .. } | Admit::Manual { .. } => "bad",
    }
}

fn accounts_section(cfg: &ConfigSet, world: &World, now: DateTime<Utc>) -> Value {
    let rows: Vec<Value> = cfg
        .accounts
        .account
        .iter()
        .map(|a| {
            let verdict = admit(cfg, &world.quota, &a.name, false, now);
            let lanes: Vec<&str> = cfg
                .lanes
                .lane
                .iter()
                .filter(|l| l.enabled && l.account.as_deref() == Some(a.name.as_str()))
                .map(|l| l.name.as_str())
                .collect();
            json!({
                "name": a.name,
                "status": verdict.explain(&a.name),
                "lanes": if lanes.is_empty() { "no enabled lanes".to_string() } else { lanes.join(", ") },
                "level": admit_level(&verdict),
            })
        })
        .collect();
    json!(rows)
}

struct QuotasSection {
    rows: Value,
    /// Stale quota rows below 90 %: (name, age in seconds).
    stale: Vec<(String, i64)>,
    /// Fresh quota rows at or above 90 %: (name, pct). A bad item.
    hot: Vec<(String, f64)>,
    /// Stale quota rows at or above 90 %: (name, pct, age in seconds). Only a warning: the reading
    /// is old, so the figure may already be out of date.
    hot_stale: Vec<(String, f64, i64)>,
}

fn quotas_section(cfg: &ConfigSet, world: &World, now: DateTime<Utc>) -> QuotasSection {
    let mut stale = Vec::new();
    let mut hot = Vec::new();
    let mut hot_stale = Vec::new();
    let rows: Vec<Value> = cfg
        .quotas
        .window
        .iter()
        .map(|w| {
            let name = format!("{} {}", w.account, w.window.as_str());
            let stale_after = w.stale_after_s.unwrap_or(cfg.quotas.defaults.stale_after_s);
            let sample = world
                .quota
                .samples
                .iter()
                .filter(|s| s.account == w.account && s.window == w.window)
                .max_by_key(|s| s.observed_at);
            match sample {
                Some(s) => {
                    let age = (now - s.observed_at).num_seconds();
                    let is_stale = age > i64::try_from(stale_after).unwrap_or(i64::MAX);
                    let pct = round1(s.used_pct);
                    let resets = s.resets_at.map(fmt_local);
                    let note = if is_stale {
                        format!("stale: sample {} min old", age / 60)
                    } else {
                        match &resets {
                            Some(r) => format!("resets {r}"),
                            None => String::new(),
                        }
                    };
                    match (is_stale, pct >= 90.0) {
                        (true, true) => hot_stale.push((name.clone(), pct, age)),
                        (true, false) => stale.push((name.clone(), age)),
                        (false, true) => hot.push((name.clone(), pct)),
                        (false, false) => {}
                    }
                    json!({
                        "name": name,
                        "account": w.account,
                        "window": w.window.as_str(),
                        "pct": pct,
                        "note": note,
                        "level": pct_level(pct),
                        "stale": is_stale,
                        "resets_at": s.resets_at.map(|r| r.to_rfc3339()),
                        "observed_at": s.observed_at.to_rfc3339(),
                    })
                }
                None => json!({
                    "name": name,
                    "account": w.account,
                    "window": w.window.as_str(),
                    "pct": Value::Null,
                    "note": "no sample",
                    "level": "off",
                    "stale": true,
                    "resets_at": Value::Null,
                    "observed_at": Value::Null,
                }),
            }
        })
        .collect();
    QuotasSection { rows: json!(rows), stale, hot, hot_stale }
}

// ----- machine, health, train --------------------------------------------------------------

fn machine_section(cfg: &ConfigSet, world: &World) -> Value {
    let res = &cfg.repo.resources;
    let ram_floor_gb = ram_floor(res, world.resources.gaming);
    let ram = world.resources.ram_avail_gb;
    let disk = world.resources.disk_free_gb;
    let row = |name: &str, value: Option<f64>, floor: f64| {
        let (note, level) = match value {
            Some(v) => (
                format!("{v:.1} GB free, floor {floor:.0} GB"),
                if v < floor { "warn" } else { "ok" },
            ),
            None => ("unknown".to_string(), "off"),
        };
        json!({ "name": name, "pct": Value::Null, "note": note, "level": level })
    };
    json!([
        row("RAM available", ram, ram_floor_gb),
        row("Disk free", disk, res.disk_floor_gb),
    ])
}

fn health_section(cfg: &ConfigSet, store: &Store, world: &World, now: DateTime<Utc>) -> Value {
    let chip = |label: &str, role: LaneRole| {
        let enabled: Vec<&Lane> = cfg.lanes.lane.iter().filter(|l| l.enabled && l.role == role).collect();
        let running: usize = enabled
            .iter()
            .map(|l| world.running.iter().filter(|s| s.lane == l.name).count())
            .sum();
        let level = if enabled.is_empty() { "off" } else { "ok" };
        json!({ "label": label, "value": format!("{} enabled, {running} running", enabled.len()), "level": level })
    };
    json!([
        chip("Fix lanes", LaneRole::Fix),
        chip("Review lanes", LaneRole::Review),
        job_chip(cfg, store, now, "Merge train", "train", None),
        job_chip(cfg, store, now, "Hosted CI", "ci", Some((cfg.policy.ci.enabled, "policy.toml [ci] enabled = false"))),
        job_chip(cfg, store, now, "Task prep", "import-new", None),
    ])
}

/// A health chip for the schedule job running `task` (stream/observe; these three chips were fixed
/// at `off` before, whatever the schedule said). `gate` is an extra switch the job obeys (CI's
/// `[ci] enabled`) with the words that name it. Off: no enabled job (or the switch is off), and the
/// value says which key. Otherwise the last run's age and summary: `ok`, `warn` when its last run
/// failed or it is late, `busy` for a merge train that holds the lock now.
fn job_chip(cfg: &ConfigSet, store: &Store, now: DateTime<Utc>, label: &str, task: &str, gate: Option<(bool, &str)>) -> Value {
    let jobs = crate::health::job_states(cfg, store, now);
    let mine: Vec<&crate::health::JobState> = jobs.iter().filter(|j| j.task == task).collect();
    let Some(job) = mine.iter().find(|j| j.enabled).or(mine.first()) else {
        return json!({ "label": label, "value": format!("no schedule job runs task '{task}'"), "level": "off" });
    };
    if !job.enabled {
        return json!({ "label": label, "value": format!("schedule job '{}' enabled = false", job.name), "level": "off" });
    }
    if let Some((false, words)) = gate {
        return json!({ "label": label, "value": format!("job '{}' on, but {words}", job.name), "level": "off" });
    }
    let last = match job.last_run {
        Some(t) => format!("{}, last {} ago", job.when, fmt_duration(now - t)),
        None => format!("{}, not run yet", job.when),
    };
    let (summary, failed) = job.last_summary.clone().unwrap_or_default();
    let summary: String = summary.chars().take(80).collect();
    let train_busy = task == "train" && store.kv_get("train.lock").ok().flatten().is_some();
    // CI's own runs can fail while the job itself is fine: its summary says so ("watch: failed").
    let run_failed = task == "ci" && summary.contains("failed");
    let level = if job.overdue.is_some() || failed || run_failed {
        "warn"
    } else if train_busy {
        "busy"
    } else {
        "ok"
    };
    let late = job.overdue.map(|d| format!(" (LATE by {})", fmt_duration(d))).unwrap_or_default();
    let value = if summary.is_empty() { format!("{last}{late}") } else { format!("{last}{late}: {summary}") };
    json!({ "label": label, "value": value, "level": level })
}

fn empty_train() -> Value {
    json!({
        "state": "",
        "level": "off",
        "lines": [],
        "fix_base": "",
        "ci": "",
        "ci_level": "off",
        "ci_train": "",
        "runs": [],
    })
}

// ----- progress, totals, numbers, queue ----------------------------------------------------

/// Unit counts used by the summary lines: queued features, QA, rework and the like.
struct UnitCounts {
    queued: usize,
    in_qa: usize,
    rework: usize,
    accepted_24h: usize,
    /// The one queue (D-88): units a fix lane may start, by class (`kads_dispatch::queue::queue_class`).
    ready: std::collections::BTreeMap<&'static str, usize>,
    /// Intake (D-89): items kept as duplicates, items refused, queued units still waiting for Clef.
    duplicates: usize,
    refused: usize,
    clef_pending: usize,
    /// The re-rank sweep (stream/rest): open units ranked on Clef's current scale, of the pool.
    clef_ranked: usize,
    clef_pool: usize,
}

fn unit_counts(cfg: &ConfigSet, units: &[Unit], accepted: &[kads_core::records::AcceptedRow], now: DateTime<Utc>) -> UnitCounts {
    let since = now - day();
    let decision = |u: &Unit, d: &str| u.data.pointer("/intake/decision").and_then(Value::as_str) == Some(d);
    let mut ready = std::collections::BTreeMap::new();
    for u in units.iter().filter(|u| u.status.is_fix_dispatchable()) {
        *ready.entry(kads_dispatch::queue::queue_class(cfg, u)).or_insert(0) += 1;
    }
    UnitCounts {
        queued: count(units.iter().filter(|u| u.status == UnitStatus::Queued)),
        in_qa: count(units.iter().filter(|u| u.status.awaiting_review())),
        rework: count(units.iter().filter(|u| u.status == UnitStatus::Rework)),
        accepted_24h: count(accepted.iter().filter(|a| a.at >= since)),
        ready,
        duplicates: count(units.iter().filter(|u| decision(u, "duplicate"))),
        refused: count(units.iter().filter(|u| decision(u, "rejected"))),
        clef_pending: count(units.iter().filter(|u| u.status.is_open() && kads_job::intake::clef_pending(u))),
        clef_ranked: count(units.iter().filter(|u| kads_job::intake::in_rerank_pool(u) && kads_job::intake::rank_on_scale(u))),
        clef_pool: count(units.iter().filter(|u| kads_job::intake::in_rerank_pool(u))),
    }
}

/// `12 ready (ci 1, sweep 2, bug 9)`: the one queue and its breakdown, in queue-class order.
fn ready_text(c: &UnitCounts) -> String {
    let total: usize = c.ready.values().sum();
    let parts: Vec<String> = ["ci", "sweep", "patrol", "bug", "feature", "port"]
        .iter()
        .filter_map(|k| c.ready.get(k).filter(|n| **n > 0).map(|n| format!("{k} {n}")))
        .collect();
    if parts.is_empty() {
        format!("{total} ready")
    } else {
        format!("{total} ready ({})", parts.join(", "))
    }
}

fn queue_line(c: &UnitCounts, world: &World) -> String {
    format!(
        "{} queued; {}; {} running; {} in QA; {} rework; {} accepted in 24 h; intake: {} duplicate(s), {} refused, {} awaiting Clef; Clef ranked {} of {}",
        c.queued,
        ready_text(c),
        world.running.len(),
        c.in_qa,
        c.rework,
        c.accepted_24h,
        c.duplicates,
        c.refused,
        c.clef_pending,
        c.clef_ranked,
        c.clef_pool
    )
}

/// `progress`: done (accepted or integrated), left (open, not final) and percentage per tracker.
/// `rate` and `eta` are empty: KADS keeps no throughput history yet.
fn progress_section(units: &[Unit]) -> Value {
    let tracker = |pred: fn(UnitKind) -> bool| {
        let mine: Vec<&Unit> = units.iter().filter(|u| pred(u.kind)).collect();
        let total = mine.len();
        let done = count(mine.iter().filter(|u| is_done(u.status)));
        let left = count(mine.iter().filter(|u| !is_done(u.status) && !u.status.is_final()));
        let pct = if total == 0 { 0.0 } else { round1(done as f64 * 100.0 / total as f64) };
        json!({
            "done": done,
            "left": left,
            "pct": pct,
            "rate": "",
            "eta": "",
            "done_word": "accepted",
            "extra": "",
        })
    };
    json!({
        "bugs": tracker(is_bug_kind),
        "features": tracker(is_feature_kind),
    })
}

/// `v24`: the last 24 hours. `accepted` is the accepted ledger's count (`UnitCounts::accepted_24h`),
/// the same figure as `numbers` and `queue_line`; the other counts are verdict events.
fn v24_section(verdicts: &[EventRecord], accepted_24h: usize) -> Value {
    let mut rework = 0usize;
    let mut rejected = 0usize;
    let mut qa_error = 0usize;
    let mut other = 0usize;
    for e in verdicts {
        match verdict_of(e) {
            Some(v) if v.is_accept() => {}
            Some(Verdict::Rework) => rework += 1,
            Some(Verdict::Reject | Verdict::Dispute) => rejected += 1,
            Some(Verdict::QaError) => qa_error += 1,
            _ => other += 1,
        }
    }
    json!([
        { "label": "accepted", "value": accepted_24h },
        { "label": "rework", "value": rework },
        { "label": "rejected", "value": rejected },
        { "label": "QA error", "value": qa_error },
        { "label": "other", "value": other },
    ])
}

fn totals_section(accepted: &[kads_core::records::AcceptedRow]) -> Value {
    json!({
        "fix_verdicts": count(accepted.iter().filter(|a| is_bug_kind(a.kind))),
        "features": count(accepted.iter().filter(|a| is_feature_kind(a.kind))),
    })
}

fn numbers_section(cfg: &ConfigSet, units: &[Unit], accepted: &[kads_core::records::AcceptedRow], now: DateTime<Utc>) -> Value {
    let c = unit_counts(cfg, units, accepted, now);
    let total: usize = c.ready.values().sum();
    json!([
        { "label": "QA pending", "value": c.in_qa, "sub": "in QA or feature verify" },
        { "label": "Reworks", "value": c.rework, "sub": "sent back to a fixer" },
        { "label": "Ready", "value": total, "sub": ready_text(&c) },
        { "label": "Accepted 24 h", "value": c.accepted_24h, "sub": "accepted ledger rows" },
    ])
}

/// `ladder`: open units per configured tier, largest first (ties keep config order).
fn ladder_section(cfg: &ConfigSet, units: &[Unit]) -> Value {
    let mut rows: Vec<(String, usize)> = cfg
        .tiers
        .tier
        .iter()
        .map(|t| {
            let n = count(units.iter().filter(|u| u.tier.as_deref() == Some(t.name.as_str()) && u.status.is_open()));
            (t.name.clone(), n)
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    json!(rows
        .into_iter()
        .map(|(label, value)| json!({ "label": label, "value": value }))
        .collect::<Vec<_>>())
}

fn tiers_note(cfg: &ConfigSet) -> String {
    let names: Vec<&str> = cfg
        .tiers
        .tier
        .iter()
        .filter(|t| t.kind == UnitKind::Feature)
        .map(|t| t.name.as_str())
        .collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("Feature tiers: {}", names.join(", "))
    }
}

// ----- events and schedule -----------------------------------------------------------------

/// `events`: newest first, at most 14. `noise` marks housekeeping and autoscale lines.
fn events_section(recent: &[EventRecord]) -> Value {
    let rows: Vec<Value> = recent
        .iter()
        .rev()
        .map(|e| {
            json!({
                "t": hhmm(e.at),
                "kind": e.kind.as_str(),
                "msg": cut(&e.summary, EVENT_TEXT_CHARS),
                "noise": e.kind == EventKind::Housekeeping || e.summary.starts_with("autoscale:"),
            })
        })
        .collect();
    json!(rows)
}

/// `schedule`: active rests only (a provider pause with its reason and end).
fn schedule_section(world: &World, now: DateTime<Utc>) -> Value {
    let rows: Vec<Value> = world
        .rests
        .iter()
        .filter(|r| r.until > now)
        .map(|r| {
            json!({
                "model": r.target,
                "text": format!("paused: {} (until {})", r.reason, fmt_local(r.until)),
                "level": "warn",
            })
        })
        .collect();
    json!(rows)
}

// ----- attention and headline --------------------------------------------------------------

/// Rule-derived "needs you" items, most severe first.
#[allow(clippy::too_many_arguments)] // every section it reads, plus whether the supervisor drains
fn attention_section(
    cfg: &ConfigSet,
    world: &World,
    plan: &Plan,
    now: DateTime<Utc>,
    quotas: &QuotasSection,
    errors: &[String],
    beats: Option<&Heartbeat>,
    draining: bool,
) -> Value {
    let mut items: Vec<(&'static str, String)> = Vec::new();

    for err in errors {
        items.push(("bad", format!("store read failed: {err}")));
    }
    if let Some(beats) = beats {
        for (name, beat) in beats.named() {
            if beat.stale {
                // Only a stale tick means the supervisor is not running; the other beats are
                // amber, since a quiet lane or an idle queue is not a fault by itself (REL-a fix).
                // A supervisor draining for a restart or stop has stopped ticking on purpose; the
                // health's `draining` check says so and turns red if it lasts.
                let level = if name == "tick" && !draining { "bad" } else { "warn" };
                let why = if name == "tick" && draining { " (the supervisor is draining)" } else { "" };
                items.push((
                    level,
                    format!(
                        "heartbeat {name} is stale: last {} (limit {}){why}",
                        beat.age_text(),
                        fmt_duration(beat.limit)
                    ),
                ));
            }
        }
    }
    for a in &cfg.accounts.account {
        if let Admit::Identity { reason } = admit(cfg, &world.quota, &a.name, false, now) {
            items.push(("bad", format!("account {} identity check failed: {reason}", a.name)));
        }
    }
    for lane in cfg.lanes.lane.iter().filter(|l| l.enabled) {
        if world.running.iter().any(|s| s.lane == lane.name) {
            continue;
        }
        let Some(r) = lane_result(plan, &lane.name).filter(|r| !r.passed) else {
            continue;
        };
        match r.gate.as_str() {
            "account_available" | "account_brake" | "quota_window" => items.push((
                "warn",
                format!("lane {} waits on quota ({}): {}", lane.name, r.gate, r.reason),
            )),
            // A lane flagged `scheduled` is held by its own `when` outside its hours on purpose (e.g. a
            // stand-in lane that runs only while another model is blocked): not something to attend to.
            "policy_hold" if lane.flags.iter().any(|f| f == "scheduled") => {}
            "policy_hold" => items.push(("warn", format!("lane {} held by policy: {}", lane.name, r.reason))),
            _ => {}
        }
    }
    for (name, pct) in &quotas.hot {
        items.push(("bad", format!("quota {name} at {pct}%")));
    }
    for (name, pct, age) in &quotas.hot_stale {
        items.push((
            "warn",
            format!("quota {name} at {pct}% (stale: sample {:.1} h old)", *age as f64 / 3600.0),
        ));
    }
    for (name, age) in &quotas.stale {
        items.push(("warn", format!("quota {name} sample is {} min old", age / 60)));
    }
    let since = now - day();
    for u in world
        .units
        .iter()
        .filter(|u| u.status == UnitStatus::Held && u.status_since >= since)
    {
        let why = if u.status_reason.is_empty() { "held" } else { u.status_reason.as_str() };
        items.push(("info", format!("unit {} held: {why}", u.id)));
    }

    items.sort_by_key(|(level, _)| match *level {
        "bad" => 0,
        "warn" => 1,
        _ => 2,
    });
    json!(items
        .into_iter()
        .map(|(level, text)| json!({ "level": level, "text": text }))
        .collect::<Vec<_>>())
}

fn headline_section(cfg: &ConfigSet, world: &World, attention: &Value) -> Value {
    let levels: Vec<&str> = attention
        .as_array()
        .map(|a| a.iter().filter_map(|i| i.get("level").and_then(Value::as_str)).collect())
        .unwrap_or_default();
    let has = |l: &str| levels.contains(&l);
    let enabled = cfg.lanes.lane.iter().filter(|l| l.enabled).count();
    let open = count(world.units.iter().filter(|u| u.status.is_open()));
    let sub = format!("{enabled} enabled lanes; {open} open units; {} running", world.running.len());
    let (text, level) = if has("bad") {
        ("Needs you", "bad")
    } else if has("warn") {
        ("Attention", "warn")
    } else if !world.running.is_empty() {
        ("Working", "busy")
    } else {
        ("Idle", "ok")
    };
    json!({ "text": text, "level": level, "sub": sub })
}

// ----- unit counts for the attention and the why view --------------------------------------

fn why_section(cfg: &ConfigSet, world: &World, plan: &Plan, now: DateTime<Utc>) -> Value {
    let rows: Vec<Value> = plan
        .results
        .iter()
        .map(|r| {
            let enabled = cfg.lane(&r.lane).is_some_and(|l| l.enabled);
            let state = if !enabled {
                "disabled"
            } else if world.running.iter().any(|s| s.lane == r.lane) {
                "running"
            } else if r.passed {
                "would start"
            } else {
                "blocked"
            };
            json!({
                "lane": r.lane,
                "state": state,
                "gate": r.gate,
                "reason": r.reason,
                "clears": clears_text_at(r, now),
                "change": r.fix_hint,
            })
        })
        .collect();
    json!(rows)
}

// ----- the pipeline, the roles and the runs (the `kads` object) -----------------------------

/// The pipeline: its name and version, whether the classic default is in use, and each declared step
/// with its role, the role's kind and engine, the lanes that serve it, and the units at it by state
/// (waiting, running, held, done). A unit's position is its own step and state when it has both,
/// else its classic status through the pipeline's status map.
fn pipeline_section(cfg: &ConfigSet, units: &[Unit]) -> Value {
    let statuses = cfg.status_map();
    let mut counts: BTreeMap<String, [usize; 4]> = BTreeMap::new();
    for unit in units {
        let position = match (&unit.step, unit.state) {
            (Some(step), Some(state)) => Some((step.clone(), state)),
            _ => statuses.position(unit.status),
        };
        let Some((step, state)) = position else { continue };
        if let Some(slot) = state_slot(state) {
            counts.entry(step).or_insert([0; 4])[slot] += 1;
        }
    }
    let steps: Vec<Value> = cfg
        .pipeline
        .step
        .iter()
        .map(|step| {
            let role = cfg.role(&step.role);
            let c = counts.get(&step.name).copied().unwrap_or([0; 4]);
            let lanes: Vec<&str> = cfg
                .lanes
                .lane
                .iter()
                .filter(|l| cfg.lane_steps(l).contains(&step.name))
                .map(|l| l.name.as_str())
                .collect();
            json!({
                "name": step.name,
                "role": step.role,
                "kind": role.map_or("", |r| role_kind_name(r.kind)),
                "engine": role.map_or("", |r| r.engine.as_str()),
                "lanes": lanes,
                "waiting": c[0],
                "running": c[1],
                "held": c[2],
                "done": c[3],
            })
        })
        .collect();
    let head = cfg.pipeline.pipeline.as_ref();
    json!({
        "name": head.map_or("", |h| h.name.as_str()),
        "version": head.map_or(0, |h| h.version),
        "classic_default": cfg.classic_default,
        "steps": steps,
    })
}

/// Index of a step state in the pipeline's counts; states that are not counted have none.
fn state_slot(state: StepState) -> Option<usize> {
    match state {
        StepState::Waiting => Some(0),
        StepState::Running => Some(1),
        StepState::Held => Some(2),
        StepState::Done => Some(3),
        _ => None,
    }
}

/// The roles: name, kind, the agents a role may use, and the lanes that serve it.
fn roles_section(cfg: &ConfigSet) -> Value {
    let rows: Vec<Value> = cfg
        .roles
        .role
        .iter()
        .map(|role| {
            let served_by: Vec<&str> = cfg
                .lanes
                .lane
                .iter()
                .filter(|l| cfg.lane_roles(l).contains(&role.name))
                .map(|l| l.name.as_str())
                .collect();
            json!({
                "name": role.name,
                "kind": role_kind_name(role.kind),
                "agents": role.agents,
                "served_by": served_by,
            })
        })
        .collect();
    json!(rows)
}

fn role_kind_name(kind: RoleKind) -> &'static str {
    match kind {
        RoleKind::Scan => "scan",
        RoleKind::Decide => "decide",
        RoleKind::Work => "work",
        RoleKind::Review => "review",
        RoleKind::Check => "check",
        RoleKind::Integrate => "integrate",
        RoleKind::Supervise => "supervise",
        RoleKind::Human => "human",
    }
}

/// The newest runs, newest first: which unit, step, role and agent, how it ended, when it started,
/// how long it took (null while running) and what it cost.
fn recent_runs_section(store: &Store) -> Result<Value> {
    let runs = store.recent_runs(RECENT_RUNS)?;
    let rows: Vec<Value> = runs.iter().map(run_row).collect();
    Ok(json!(rows))
}

fn run_row(r: &RunRecord) -> Value {
    json!({
        "run_id": r.id,
        "unit": r.unit,
        "step": r.step,
        "role": r.role,
        "agent": r.agent,
        "state": r.state,
        "outcome": r.outcome,
        "started": r.started.to_rfc3339_opts(SecondsFormat::Secs, true),
        "duration_s": r.finished.map(|f| (f - r.started).num_seconds()),
        "cost_usd": r.record.get("cost_usd").and_then(Value::as_f64),
    })
}

/// The units held for a person, as `kads resolve --list` shows them.
fn awaiting_section(store: &Store) -> Result<Value> {
    let rows: Vec<Value> = kads_job::human::awaiting(store)?
        .iter()
        .map(|a| json!({ "unit": a.unit, "title": a.title, "step": a.step, "since": a.since }))
        .collect();
    Ok(json!(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_match_the_old_app() {
        assert_eq!(pct_level(74.9), "ok");
        assert_eq!(pct_level(75.0), "warn");
        assert_eq!(pct_level(89.9), "warn");
        assert_eq!(pct_level(90.0), "bad");
    }

    #[test]
    fn cut_counts_characters() {
        let s = "é".repeat(300);
        assert_eq!(cut(&s, EVENT_TEXT_CHARS).chars().count(), EVENT_TEXT_CHARS);
    }
}
