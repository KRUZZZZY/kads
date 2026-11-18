// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure conversion from the kads status view model (`kads_ui::snapshot(..).vm`, a JSON object)
//! into the small structs the views draw. No Rune types live here, so these tests need no window.

use std::time::Duration;

use kads_ui::pct_level;
use serde_json::Value;

/// The old app's stale rule: the last good build is older than 60 s.
pub const STALE_AFTER: Duration = Duration::from_secs(60);

/// Colour level of a row, a chip or a bar. `Off` is neutral (unknown, disabled, no data).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    Ok,
    Busy,
    Warn,
    Bad,
    Info,
    #[default]
    Off,
}

impl Level {
    /// Parse the view model's level strings. Anything unknown is `Off`.
    pub fn parse(s: &str) -> Level {
        match s {
            "ok" => Level::Ok,
            "busy" => Level::Busy,
            "warn" => Level::Warn,
            "bad" => Level::Bad,
            "info" => Level::Info,
            _ => Level::Off,
        }
    }

    /// Quota level from a usage percentage, using `kads_ui::pct_level` (bad from 90, warn from 75).
    pub fn of_pct(pct: f64) -> Level {
        match pct_level(pct) {
            "bad" => Level::Bad,
            "warn" => Level::Warn,
            _ => Level::Ok,
        }
    }
}

/// Colour level of a dispatch state from `kads.why`: running is busy, would start is ok,
/// blocked is warn, disabled (and anything unknown) is off.
pub fn why_level(state: &str) -> Level {
    match state {
        "running" => Level::Busy,
        "would start" => Level::Ok,
        "blocked" => Level::Warn,
        _ => Level::Off,
    }
}

/// True when the last good build is older than `STALE_AFTER`.
pub fn is_stale(age: Duration) -> bool {
    age > STALE_AFTER
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Headline {
    pub text: String,
    pub level: Level,
    pub sub: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    pub label: String,
    pub value: String,
    pub level: Level,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Number {
    pub label: String,
    pub value: String,
    pub sub: String,
}

/// One progress tracker (bugs or features).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracker {
    pub done: u64,
    pub left: u64,
    pub pct: f64,
    pub done_word: String,
    pub extra: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LaneCard {
    pub name: String,
    pub enabled: bool,
    pub role: String,
    pub model: String,
    pub effort: String,
    pub pairing: String,
    pub account: String,
    pub tiers: String,
    pub state: String,
    pub level: Level,
    pub reason: String,
    pub gate: String,
    pub running: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    /// `dispatched`, `preparing`, `running` or `reviewing` (stream/observe); empty from an older view model.
    pub phase: String,
    pub lane: String,
    pub who: String,
    pub item: String,
    pub detail: String,
    pub account: String,
    pub min: u64,
}

/// A quota bar (`pct` present) or a machine row (`pct` absent, the note carries the text).
#[derive(Clone, Debug, PartialEq)]
pub struct QuotaBar {
    pub label: String,
    pub pct: Option<f64>,
    pub level: Level,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WhyRow {
    pub lane: String,
    pub state: String,
    pub gate: String,
    pub reason: String,
    pub clears: String,
    pub change: String,
}

/// One event line, from the view model's recent events or the store's log query.
#[derive(Clone, Debug, PartialEq)]
pub struct EventRow {
    pub t: String,
    pub kind: String,
    pub msg: String,
    pub noise: bool,
}

/// One declared step of the pipeline, with the units at it by state (`kads.pipeline.steps`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PipelineStep {
    pub name: String,
    pub role: String,
    pub kind: String,
    pub engine: String,
    pub lanes: Vec<String>,
    pub waiting: u64,
    pub running: u64,
    pub held: u64,
    pub done: u64,
}

/// The pipeline (`kads.pipeline`): its name and version, whether the classic default is in use, and
/// its steps in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PipelineView {
    pub name: String,
    pub version: u64,
    pub classic_default: bool,
    pub steps: Vec<PipelineStep>,
}

/// One role (`kads.roles`): its kind, the agents it may use, and the lanes that serve it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoleRow {
    pub name: String,
    pub kind: String,
    pub agents: Vec<String>,
    pub served_by: Vec<String>,
}

/// One run (`kads.recent_runs`), newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunRow {
    pub run_id: u64,
    pub unit: String,
    pub step: String,
    pub role: String,
    pub agent: String,
    pub state: String,
    pub outcome: String,
    pub started: String,
    /// Seconds from start to finish; `None` while the run is running.
    pub duration_s: Option<i64>,
    pub cost_usd: Option<f64>,
}

/// A unit held for a person (`kads.awaiting_human`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AwaitRow {
    pub unit: String,
    pub title: String,
    pub step: String,
    pub since: String,
}

/// The task card the Tasks tab shows: the unit it is for, and its text (or why it could not be built).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardPane {
    pub unit: String,
    pub text: String,
}

/// Everything the views draw, from one view model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub updated: String,
    pub headline: Headline,
    pub attention: Vec<Item>,
    pub health: Vec<Chip>,
    pub numbers: Vec<Number>,
    pub bugs: Tracker,
    pub features: Tracker,
    pub lanes: Vec<LaneCard>,
    pub sessions: Vec<SessionRow>,
    pub queue_line: String,
    pub quotas: Vec<QuotaBar>,
    pub machine: Vec<QuotaBar>,
    pub why: Vec<WhyRow>,
    pub events: Vec<EventRow>,
    pub pipeline: PipelineView,
    pub roles: Vec<RoleRow>,
    pub runs: Vec<RunRow>,
    pub awaiting: Vec<AwaitRow>,
}

/// A JSON value as display text: strings as they are, numbers and booleans printed, else "".
fn display(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn text(v: &Value, key: &str) -> String {
    display(v.get(key))
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn count(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f.max(0.0) as u64))).unwrap_or(0)
}

fn float(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn rows<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

fn level_of(v: &Value, key: &str) -> Level {
    Level::parse(v.get(key).and_then(Value::as_str).unwrap_or(""))
}

/// A JSON array of strings, empty when absent; non-string items are skipped.
fn strings(v: &Value, key: &str) -> Vec<String> {
    rows(v, key).iter().filter_map(Value::as_str).map(str::to_string).collect()
}

fn pipeline_of(kads: &Value) -> PipelineView {
    let p = kads.get("pipeline").unwrap_or(&Value::Null);
    PipelineView {
        name: text(p, "name"),
        version: count(p, "version"),
        classic_default: flag(p, "classic_default"),
        steps: rows(p, "steps")
            .iter()
            .map(|s| PipelineStep {
                name: text(s, "name"),
                role: text(s, "role"),
                kind: text(s, "kind"),
                engine: text(s, "engine"),
                lanes: strings(s, "lanes"),
                waiting: count(s, "waiting"),
                running: count(s, "running"),
                held: count(s, "held"),
                done: count(s, "done"),
            })
            .collect(),
    }
}

fn roles_of(kads: &Value) -> Vec<RoleRow> {
    rows(kads, "roles")
        .iter()
        .map(|r| RoleRow {
            name: text(r, "name"),
            kind: text(r, "kind"),
            agents: strings(r, "agents"),
            served_by: strings(r, "served_by"),
        })
        .collect()
}

fn runs_of(kads: &Value) -> Vec<RunRow> {
    rows(kads, "recent_runs")
        .iter()
        .map(|r| RunRow {
            run_id: count(r, "run_id"),
            unit: text(r, "unit"),
            step: text(r, "step"),
            role: text(r, "role"),
            agent: text(r, "agent"),
            state: text(r, "state"),
            outcome: text(r, "outcome"),
            started: text(r, "started"),
            duration_s: r.get("duration_s").and_then(Value::as_i64),
            cost_usd: r.get("cost_usd").and_then(Value::as_f64),
        })
        .collect()
}

fn awaiting_of(kads: &Value) -> Vec<AwaitRow> {
    rows(kads, "awaiting_human")
        .iter()
        .map(|a| AwaitRow {
            unit: text(a, "unit"),
            title: text(a, "title"),
            step: text(a, "step"),
            since: text(a, "since"),
        })
        .collect()
}

fn tracker(v: &Value) -> Tracker {
    Tracker {
        done: count(v, "done"),
        left: count(v, "left"),
        pct: float(v, "pct"),
        done_word: text(v, "done_word"),
        extra: text(v, "extra"),
    }
}

/// Convert a view model into a `View`. Missing or mistyped fields become empty values, never panics.
pub fn parse_view(vm: &Value) -> View {
    let quotas = rows(vm, "quotas")
        .iter()
        .map(|q| {
            let pct = q.get("pct").and_then(Value::as_f64);
            QuotaBar {
                label: text(q, "name"),
                pct,
                level: pct.map_or_else(|| level_of(q, "level"), Level::of_pct),
                note: text(q, "note"),
            }
        })
        .collect();
    let machine = rows(vm, "machine")
        .iter()
        .map(|m| QuotaBar {
            label: text(m, "name"),
            pct: None,
            level: level_of(m, "level"),
            note: text(m, "note"),
        })
        .collect();
    let lanes = rows(vm, "lanes")
        .iter()
        .map(|l| LaneCard {
            name: text(l, "name"),
            enabled: flag(l, "enabled"),
            role: text(l, "role"),
            model: text(l, "model"),
            effort: text(l, "effort"),
            pairing: text(l, "pairing"),
            account: text(l, "account"),
            tiers: text(l, "tiers"),
            state: text(l, "state"),
            level: level_of(l, "level"),
            reason: text(l, "reason"),
            gate: text(l, "gate"),
            running: count(l, "running"),
        })
        .collect();
    let sessions = rows(vm, "sessions")
        .iter()
        .map(|s| SessionRow {
            phase: text(s, "phase"),
            lane: text(s, "lane"),
            who: text(s, "who"),
            item: text(s, "item"),
            detail: text(s, "detail"),
            account: text(s, "account"),
            min: count(s, "min"),
        })
        .collect();
    let kads = &vm["kads"];
    let why = rows(kads, "why")
        .iter()
        .map(|w| WhyRow {
            lane: text(w, "lane"),
            state: text(w, "state"),
            gate: text(w, "gate"),
            reason: text(w, "reason"),
            clears: text(w, "clears"),
            change: text(w, "change"),
        })
        .collect();
    let events = rows(vm, "events")
        .iter()
        .map(|e| EventRow {
            t: text(e, "t"),
            kind: text(e, "kind"),
            msg: text(e, "msg"),
            noise: flag(e, "noise"),
        })
        .collect();
    View {
        updated: text(vm, "at"),
        headline: Headline {
            text: vm["headline"].get("text").and_then(Value::as_str).unwrap_or("").to_string(),
            level: level_of(&vm["headline"], "level"),
            sub: text(&vm["headline"], "sub"),
        },
        attention: rows(vm, "attention")
            .iter()
            .map(|a| Item { level: level_of(a, "level"), text: text(a, "text") })
            .collect(),
        health: rows(vm, "health")
            .iter()
            .map(|c| Chip { label: text(c, "label"), value: text(c, "value"), level: level_of(c, "level") })
            .collect(),
        numbers: rows(vm, "numbers")
            .iter()
            .map(|n| Number { label: text(n, "label"), value: text(n, "value"), sub: text(n, "sub") })
            .collect(),
        bugs: tracker(&vm["progress"]["bugs"]),
        features: tracker(&vm["progress"]["features"]),
        lanes,
        sessions,
        queue_line: text(vm, "queue_line"),
        quotas,
        machine,
        why,
        events,
        pipeline: pipeline_of(kads),
        roles: roles_of(kads),
        runs: runs_of(kads),
        awaiting: awaiting_of(kads),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "at": "14:05:09",
            "headline": { "text": "Attention", "level": "warn", "sub": "2 enabled lanes; 4 open units; 1 running" },
            "attention": [
                { "level": "bad", "text": "store read failed: x" },
                { "level": "info", "text": "unit U-7 held: waiting" }
            ],
            "health": [ { "label": "Lanes", "value": "2 enabled, 1 running", "level": "ok" } ],
            "numbers": [ { "label": "QA pending", "value": 3, "sub": "in QA" } ],
            "progress": {
                "bugs": { "done": 10, "left": 4, "pct": 71.4, "done_word": "accepted", "extra": "" },
                "features": { "done": 2, "left": 1, "pct": 66.7, "done_word": "accepted", "extra": "x" }
            },
            "lanes": [{
                "name": "fix-1", "enabled": true, "role": "fix", "model": "deepseek-x", "effort": "high",
                "pairing": "", "account": "work", "tiers": "bugs, features", "state": "running",
                "level": "busy", "reason": "", "gate": "", "running": 1
            }],
            "sessions": [{ "lane": "fix-1", "who": "DeepSeek", "role": "fix", "item": "U-3",
                "detail": "deepseek-x", "account": "work", "min": 12 }],
            "queue_line": "4 queued",
            "quotas": [
                { "name": "work 5h", "account": "work", "window": "5h", "pct": 92.0, "note": "resets 15:00",
                  "level": "bad", "stale": false },
                { "name": "work 7d", "pct": 60.0, "note": "", "level": "ok", "stale": false },
                { "name": "personal 5h", "pct": null, "note": "no sample", "level": "off" }
            ],
            "machine": [
                { "name": "RAM available", "pct": null, "note": "3.0 GB free, floor 6 GB", "level": "warn" },
                { "name": "Disk free", "pct": null, "note": "unknown", "level": "off" }
            ],
            "events": [
                { "t": "14:04", "kind": "verdict", "msg": "accepted U-2", "noise": false },
                { "t": "14:04", "kind": "housekeeping", "msg": "autoscale: 1", "noise": true }
            ],
            "kads": {
                "why": [{ "lane": "fix-1", "state": "blocked", "gate": "quota", "reason": "5h at 92%",
                          "clears": "at 15:00", "change": "wait" }],
                "version": 1
            }
        })
    }

    #[test]
    fn lanes_are_extracted() {
        let v = parse_view(&sample());
        assert_eq!(v.lanes.len(), 1);
        let l = &v.lanes[0];
        assert_eq!(l.name, "fix-1");
        assert!(l.enabled);
        assert_eq!(l.level, Level::Busy);
        assert_eq!(l.state, "running");
        assert_eq!(l.model, "deepseek-x");
        assert_eq!(l.account, "work");
        assert_eq!(l.tiers, "bugs, features");
        assert_eq!(l.running, 1);
        assert_eq!(v.sessions[0].min, 12);
    }

    #[test]
    fn quotas_take_their_level_from_the_percentage() {
        let v = parse_view(&sample());
        assert_eq!(v.quotas.len(), 3);
        assert_eq!(v.quotas[0].label, "work 5h");
        assert_eq!(v.quotas[0].pct, Some(92.0));
        assert_eq!(v.quotas[0].level, Level::Bad);
        assert_eq!(v.quotas[1].level, Level::Ok);
        assert_eq!(v.quotas[2].pct, None);
        assert_eq!(v.quotas[2].level, Level::Off);
        assert_eq!(v.quotas[2].note, "no sample");
    }

    #[test]
    fn machine_rows_have_no_bar_and_keep_their_level() {
        let v = parse_view(&sample());
        assert_eq!(v.machine.len(), 2);
        assert_eq!(v.machine[0].pct, None);
        assert_eq!(v.machine[0].level, Level::Warn);
        assert_eq!(v.machine[1].level, Level::Off);
    }

    #[test]
    fn why_rows_are_read_from_the_kads_object() {
        let v = parse_view(&sample());
        assert_eq!(v.why.len(), 1);
        assert_eq!(v.why[0].state, "blocked");
        assert_eq!(v.why[0].gate, "quota");
        assert_eq!(v.why[0].clears, "at 15:00");
        assert_eq!(v.why[0].change, "wait");
    }

    #[test]
    fn headline_attention_health_numbers_and_progress() {
        let v = parse_view(&sample());
        assert_eq!(v.updated, "14:05:09");
        assert_eq!(v.headline.text, "Attention");
        assert_eq!(v.headline.level, Level::Warn);
        assert_eq!(v.attention[0].level, Level::Bad);
        assert_eq!(v.attention[1].level, Level::Info);
        assert_eq!(v.health[0].value, "2 enabled, 1 running");
        assert_eq!(v.numbers[0].value, "3");
        assert_eq!(v.bugs.done, 10);
        assert_eq!(v.bugs.left, 4);
        assert!((v.features.pct - 66.7).abs() < 1e-9);
        assert_eq!(v.features.extra, "x");
        assert_eq!(v.queue_line, "4 queued");
    }

    #[test]
    fn events_keep_the_noise_flag() {
        let v = parse_view(&sample());
        assert_eq!(v.events.len(), 2);
        assert!(!v.events[0].noise);
        assert!(v.events[1].noise);
    }

    #[test]
    fn missing_fields_become_empty_values() {
        let v = parse_view(&json!({}));
        assert_eq!(v, View::default());
        let v = parse_view(&json!({ "lanes": "not a list", "quotas": [{ "pct": "high" }] }));
        assert!(v.lanes.is_empty());
        assert_eq!(v.quotas[0].pct, None);
        assert_eq!(v.quotas[0].level, Level::Off);
    }

    #[test]
    fn level_strings_map_to_levels() {
        assert_eq!(Level::parse("ok"), Level::Ok);
        assert_eq!(Level::parse("busy"), Level::Busy);
        assert_eq!(Level::parse("warn"), Level::Warn);
        assert_eq!(Level::parse("bad"), Level::Bad);
        assert_eq!(Level::parse("info"), Level::Info);
        assert_eq!(Level::parse("off"), Level::Off);
        assert_eq!(Level::parse("nonsense"), Level::Off);
    }

    #[test]
    fn percentage_levels_match_the_old_thresholds() {
        assert_eq!(Level::of_pct(0.0), Level::Ok);
        assert_eq!(Level::of_pct(74.9), Level::Ok);
        assert_eq!(Level::of_pct(75.0), Level::Warn);
        assert_eq!(Level::of_pct(89.9), Level::Warn);
        assert_eq!(Level::of_pct(90.0), Level::Bad);
    }

    #[test]
    fn dispatch_states_map_to_levels() {
        assert_eq!(why_level("running"), Level::Busy);
        assert_eq!(why_level("would start"), Level::Ok);
        assert_eq!(why_level("blocked"), Level::Warn);
        assert_eq!(why_level("disabled"), Level::Off);
        assert_eq!(why_level(""), Level::Off);
    }

    #[test]
    fn stale_rule_is_older_than_sixty_seconds() {
        assert!(!is_stale(Duration::from_secs(0)));
        assert!(!is_stale(Duration::from_secs(60)));
        assert!(is_stale(Duration::from_secs(61)));
    }

    fn kads_sample() -> Value {
        json!({
            "kads": {
                "pipeline": {
                    "name": "classic",
                    "version": 1,
                    "classic_default": true,
                    "steps": [
                        {"name": "fix", "role": "fix", "kind": "work", "engine": "builtin:fix",
                         "lanes": ["sonnet-1", "opus-1"], "waiting": 2, "running": 1, "held": 0, "done": 4},
                        {"name": "review", "role": "review", "kind": "review", "engine": "builtin:review",
                         "lanes": [], "waiting": 1, "running": 0, "held": 1, "done": 0}
                    ]
                },
                "roles": [
                    {"name": "fix", "kind": "work", "agents": ["sonnet", "opus"], "served_by": ["sonnet-1"]},
                    {"name": "review", "kind": "review", "agents": [], "served_by": []}
                ],
                "recent_runs": [
                    {"run_id": 9, "unit": "U-9", "step": "review", "role": "review", "agent": "luna",
                     "state": "done", "outcome": "accept", "started": "2026-11-16T11:00:00Z",
                     "duration_s": 75, "cost_usd": 0.42},
                    {"run_id": 8, "unit": "U-8", "step": "fix", "role": "fix", "agent": "sonnet",
                     "state": "running", "outcome": null, "started": "2026-11-16T10:50:00Z",
                     "duration_s": null, "cost_usd": null}
                ],
                "awaiting_human": [
                    {"unit": "U-7", "title": "held for a person", "step": "review", "since": "2026-11-16T09:00:00Z"}
                ]
            }
        })
    }

    #[test]
    fn pipeline_steps_carry_their_counts_and_lanes() {
        let v = parse_view(&kads_sample());
        assert_eq!(v.pipeline.name, "classic");
        assert_eq!(v.pipeline.version, 1);
        assert!(v.pipeline.classic_default);
        assert_eq!(v.pipeline.steps.len(), 2);
        let fix = &v.pipeline.steps[0];
        assert_eq!((fix.name.as_str(), fix.kind.as_str(), fix.engine.as_str()), ("fix", "work", "builtin:fix"));
        assert_eq!(fix.lanes, vec!["sonnet-1".to_string(), "opus-1".to_string()]);
        assert_eq!((fix.waiting, fix.running, fix.held, fix.done), (2, 1, 0, 4));
        assert!(v.pipeline.steps[1].lanes.is_empty());
    }

    #[test]
    fn roles_runs_and_awaiting_humans_are_read() {
        let v = parse_view(&kads_sample());
        assert_eq!(v.roles.len(), 2);
        assert_eq!(v.roles[0].agents, vec!["sonnet".to_string(), "opus".to_string()]);
        assert_eq!(v.roles[0].served_by, vec!["sonnet-1".to_string()]);

        assert_eq!(v.runs.len(), 2);
        assert_eq!(v.runs[0].unit, "U-9");
        assert_eq!(v.runs[0].run_id, 9);
        assert_eq!(v.runs[0].duration_s, Some(75));
        assert_eq!(v.runs[0].cost_usd, Some(0.42));
        assert_eq!(v.runs[1].outcome, "", "a running run has no outcome");
        assert_eq!(v.runs[1].duration_s, None);
        assert_eq!(v.runs[1].cost_usd, None);

        assert_eq!(v.awaiting.len(), 1);
        assert_eq!(v.awaiting[0].unit, "U-7");
        assert_eq!(v.awaiting[0].since, "2026-11-16T09:00:00Z");
    }

    #[test]
    fn missing_pipeline_keys_become_empty_values() {
        let v = parse_view(&json!({ "kads": { "pipeline": 3, "recent_runs": "x", "roles": [null] } }));
        assert_eq!(v.pipeline, PipelineView::default());
        assert!(v.roles.is_empty() || v.roles[0] == RoleRow::default());
        assert!(v.runs.is_empty());
        assert!(v.awaiting.is_empty());
        let empty = parse_view(&json!({}));
        assert_eq!(empty.pipeline, PipelineView::default());
        assert!(empty.runs.is_empty());
    }
}
