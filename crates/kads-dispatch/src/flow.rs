//! D-97: the flow as the supervisor reads it. Turns the world into a [`Snapshot`] of the flow's
//! bound processes, and answers whether a dispatch is allowed. The pure parts are in
//! `kads_core::prove::drive`.

use crate::engine::Start;
use crate::position::position;
use crate::world::World;
use kads_core::config::ConfigSet;
use kads_core::expr::{Expr, Value};
use kads_core::model::StepState;
use kads_core::prove::drive::{Abs, Drive, Kind, Mode, RealItem, Snapshot, Verdict};
use kads_core::prove::Model;
use kads_core::records::Unit;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// One comparison of the engine's decision with the flow's, recorded in the plan.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FlowCheck {
    pub unit: String,
    pub action: String,
    pub engine: String,
    pub flow: String,
    pub rule: Option<String>,
    /// The engine and the flow decided differently.
    pub disagree: bool,
    /// The flow could not be evaluated; the engine's decision stands.
    pub fault: bool,
}

type Cache = Mutex<Option<(String, Option<Arc<Drive>>)>>;
static CACHE: Cache = Mutex::new(None);

/// The compiled driver of this configuration, when its flow drives (`shadow` or `on`). Compiled once
/// per distinct flows file.
pub fn drive_of(cfg: &ConfigSet) -> Option<Arc<Drive>> {
    if cfg.flows.is_empty() || cfg.flows.flow.drive.trim().is_empty() || cfg.flows.flow.drive.trim() == "off" {
        return None;
    }
    let key = format!("{:?}", cfg.flows);
    let mut guard = CACHE.lock().ok()?;
    if let Some((k, d)) = guard.as_ref() {
        if *k == key {
            return d.clone();
        }
    }
    let d = Model::compile(&cfg.flows).ok().and_then(|m| Drive::compile(&cfg.flows, m).ok()).map(Arc::new);
    *guard = Some((key, d.clone()));
    d
}

/// The position string of a unit as the bindings name it: `<step>:<state>`, `hold:<reason>`,
/// `complete`, `drop` or `fail`.
pub fn unit_position(cfg: &ConfigSet, u: &Unit) -> String {
    let (step, state) = position(cfg, u);
    match state {
        StepState::Held => format!("hold:{}", u.status_reason),
        StepState::Done => "complete".to_string(),
        StepState::Dropped => "drop".to_string(),
        StepState::Failed => "fail".to_string(),
        other => format!("{step}:{}", other.as_str()),
    }
}

/// The real counters of a unit a flow counter may be bound to.
pub fn unit_counters(u: &Unit) -> BTreeMap<String, i64> {
    let mut m = BTreeMap::new();
    m.insert("round".to_string(), i64::from(u.round));
    m.insert("escalation".to_string(), i64::from(u.escalation_level));
    if let Some(rounds) = u.data.get("step_rounds").and_then(|v| v.as_object()) {
        for (step, n) in rounds {
            m.insert(format!("rounds:{step}"), n.as_i64().unwrap_or(0));
        }
    }
    if let Some(obj) = u.data.as_object() {
        for (k, v) in obj {
            if let Some(n) = v.as_i64() {
                m.insert(format!("data:{k}"), n);
            }
        }
    }
    m
}

/// Whether a unit is an instance of a unit process (its `filter`, an expression over `unit.*`).
pub fn is_member(cfg: &ConfigSet, filter: &str, u: &Unit) -> bool {
    if filter.trim().is_empty() {
        return true;
    }
    let Ok(expr) = Expr::parse(filter) else { return false };
    let ctx = |path: &str| -> Option<Value> { crate::expr_ctx::unit_fact(cfg, u, path.strip_prefix("unit.")?) };
    expr.eval_bool(&ctx)
}

/// What the supervisor knows beyond the world.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// A merge train is building now (the world's `build_trains` when unset).
    pub train_building: Option<bool>,
    /// `none`, `running`, `complete` or `failed` for the sweep of the current fix base.
    pub sweep_phase: String,
    /// The run of failed trains (kv `doctor.streak`).
    pub train_failures: i64,
    /// Sessions planned earlier in the same tick; they count as running.
    pub planned: Vec<Start>,
}

/// The world as the flow's bound processes see it.
pub fn snapshot(cfg: &ConfigSet, d: &Drive, w: &World, ex: &Extras) -> Snapshot {
    snapshot_parts(cfg, d, &w.units, &w.running, w.build_trains, ex)
}

/// [`snapshot`] from its parts, for callers with no world (the router reads the store directly).
pub fn snapshot_parts(
    cfg: &ConfigSet,
    d: &Drive,
    units: &[Unit],
    running_sessions: &[kads_core::records::SessionRecord],
    build_trains: usize,
    ex: &Extras,
) -> Snapshot {
    let mut snap = Snapshot::default();
    for pb in &d.procs {
        let items = match pb.kind {
            Kind::Unit => units
                .iter()
                .filter(|u| is_member(cfg, &pb.filter, u))
                .map(|u| {
                    let mut position = unit_position(cfg, u);
                    if let Some(st) = ex.planned.iter().find(|st| st.unit == u.id) {
                        position = format!("{}:running", st.step);
                    }
                    RealItem { id: u.id.clone(), position, counters: unit_counters(u) }
                })
                .collect(),
            Kind::Train => {
                let building = ex.train_building.unwrap_or(build_trains > 0);
                vec![RealItem {
                    id: "train".into(),
                    position: if building { "building" } else { "idle" }.into(),
                    counters: BTreeMap::from([("failures".to_string(), ex.train_failures)]),
                }]
            }
            Kind::Sweep => {
                let phase = if ex.sweep_phase.is_empty() { "none" } else { ex.sweep_phase.as_str() };
                vec![RealItem { id: "sweep".into(), position: phase.into(), counters: BTreeMap::new() }]
            }
        };
        snap.items.insert(pb.process.clone(), items);
    }
    use crate::position::{counts_as_review, counts_as_work};
    let mut running: BTreeMap<String, i64> = BTreeMap::new();
    let (mut work, mut reviews) = (0i64, 0i64);
    for s in running_sessions {
        *running.entry(format!("running.{}", s.role.as_str())).or_default() += 1;
        work += i64::from(counts_as_work(cfg, &s.lane, s.role));
        reviews += i64::from(counts_as_review(cfg, &s.lane, s.role));
    }
    for st in &ex.planned {
        *running.entry(format!("running.{}", st.role.as_str())).or_default() += 1;
        work += i64::from(counts_as_work(cfg, &st.lane, st.role));
        reviews += i64::from(counts_as_review(cfg, &st.lane, st.role));
    }
    snap.vars.insert("running.all".into(), (running_sessions.len() + ex.planned.len()) as i64);
    snap.vars.insert("running.work".into(), work);
    snap.vars.insert("running.reviews".into(), reviews);
    snap.vars.insert("cap.work".into(), i64::from(cfg.policy.global.max_concurrent));
    snap.vars.insert("cap.reviews".into(), i64::from(cfg.policy.global.max_reviews));
    snap.vars.extend(running);
    snap.vars.insert("trains.building".into(), i64::from(ex.train_building.unwrap_or(build_trains > 0)));
    snap.vars.insert("sweeps.running".into(), i64::from(ex.sweep_phase == "running"));
    snap
}

/// The actions a start may be gated by, most specific first: `dispatch:<step>`, then `review-start`
/// for a review session, then `dispatch`.
pub fn action_candidates(start: &Start) -> Vec<String> {
    use kads_core::model::LaneRole;
    let mut v = Vec::new();
    if !start.step.is_empty() {
        v.push(format!("dispatch:{}", start.step));
    }
    if start.role == LaneRole::Review {
        v.push("review-start".to_string());
    }
    v.push("dispatch".to_string());
    v
}

/// The action that gates a start in this flow: the first candidate some rule is bound to (else `dispatch`).
pub fn action_for(d: &Drive, start: &Start) -> String {
    let c = action_candidates(start);
    c.iter().find(|a| d.has_action(a)).cloned().unwrap_or_else(|| "dispatch".to_string())
}

/// The flow's answer for one planned start. `planned` are the starts already planned this tick.
pub fn check_start(cfg: &ConfigSet, d: &Drive, w: &World, planned: &[Start], start: &Start) -> Result<(Verdict, Abs), String> {
    let ex = Extras { planned: planned.to_vec(), ..Extras::default() };
    let snap = snapshot(cfg, d, w, &ex);
    let abs = d.abstract_snapshot(&snap);
    let verdict = d.action(&abs, &action_for(d, start), Some(&start.unit))?;
    Ok((verdict, abs))
}

/// The mode of this configuration's flow.
pub fn mode(cfg: &ConfigSet) -> Mode {
    Mode::parse(&cfg.flows.flow.drive).unwrap_or(Mode::Off)
}

/// kv keys of the comparison counters (`kads flow status` reads them).
pub const KV_COMPARED: &str = "flow.compared";
pub const KV_DISAGREE: &str = "flow.disagreements";
pub const KV_FAULTS: &str = "flow.faults";
pub const KV_SINCE: &str = "flow.since";

fn kv_add(store: &kads_store::Store, key: &str, by: i64, now: chrono::DateTime<chrono::Utc>) {
    let cur = store.kv_get(key).ok().flatten().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let _ = store.kv_set(key, &(cur + by).to_string(), now);
}

/// Record one comparison: count it, and when the flow disagreed (or could not answer) write an event
/// once per distinct (unit, action, flow answer), so a refusal repeated every tick does not flood.
pub fn record(store: &kads_store::Store, now: chrono::DateTime<chrono::Utc>, c: &FlowCheck) {
    use kads_core::model::EventKind;
    use kads_core::records::EventRecord;
    if store.kv_get(KV_SINCE).ok().flatten().is_none() {
        let _ = store.kv_set(KV_SINCE, &now.to_rfc3339(), now);
    }
    kv_add(store, KV_COMPARED, 1, now);
    if !c.disagree && !c.fault {
        return;
    }
    let last_key = format!("flow.last.{}.{}", c.unit, c.action);
    if store.kv_get(&last_key).ok().flatten().as_deref() == Some(c.flow.as_str()) {
        return;
    }
    let _ = store.kv_set(&last_key, &c.flow, now);
    kv_add(store, if c.fault { KV_FAULTS } else { KV_DISAGREE }, 1, now);
    if c.fault {
        let _ = store.kv_set(KV_FAULT_AT, &now.to_rfc3339(), now);
    }
    let kind = if c.fault { EventKind::FlowFault } else { EventKind::FlowDisagreement };
    let summary = format!("{}: {} - engine: {}; flow: {}", c.unit, c.action, c.engine, c.flow);
    let ev = EventRecord::new(kind, "flow", summary).at(now).unit(c.unit.clone()).data(serde_json::json!({
        "unit": c.unit, "action": c.action, "engine": c.engine, "flow": c.flow, "rule": c.rule,
    }));
    let _ = store.append_event(&ev);
}

pub const KV_FAULT_AT: &str = "flow.fault_at";

/// What `kads flow status` and `kads health` show.
#[derive(Debug, Clone, Serialize)]
pub struct FlowStatus {
    pub mode: String,
    /// One line per binding: `process <- kind (filter)`, its state mapping and counters.
    pub bindings: Vec<String>,
    /// Real instances per process and flow state.
    pub counts: Vec<String>,
    pub compared: i64,
    pub disagreements: i64,
    pub faults: i64,
    pub since: Option<String>,
    /// The latest disagreement and fault summaries, newest first.
    pub last: Vec<String>,
    /// Real state the flow does not describe.
    pub unmapped: Vec<String>,
    /// The flow could not be compiled or bound (the reason), when it could not.
    pub broken: Option<String>,
}

/// The flow's status over the world. `drive = off` reports mode off and nothing else.
pub fn status(cfg: &ConfigSet, store: &kads_store::Store, w: &World) -> FlowStatus {
    let mode = mode(cfg);
    let mut st = FlowStatus {
        mode: mode.as_str().to_string(),
        bindings: vec![],
        counts: vec![],
        compared: 0,
        disagreements: 0,
        faults: 0,
        since: None,
        last: vec![],
        unmapped: vec![],
        broken: None,
    };
    let geti = |k: &str| store.kv_get(k).ok().flatten().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    st.compared = geti(KV_COMPARED);
    st.disagreements = geti(KV_DISAGREE);
    st.faults = geti(KV_FAULTS);
    st.since = store.kv_get(KV_SINCE).ok().flatten();
    if cfg.flows.is_empty() {
        return st;
    }
    let drive = match Model::compile(&cfg.flows).map_err(|e| e.join("; ")).and_then(|m| Drive::compile(&cfg.flows, m).map_err(|e| e.join("; "))) {
        Ok(d) => d,
        Err(e) => {
            st.broken = Some(e);
            return st;
        }
    };
    for pb in &drive.procs {
        let filter = if pb.filter.is_empty() { String::new() } else { format!(" where {}", pb.filter) };
        st.bindings.push(format!("process {} <- {}{filter}", pb.process, pb.kind.as_str()));
        for (s, pats) in &pb.states {
            st.bindings.push(format!("    {s} = {}", pats.join(" | ")));
        }
        for (c, real) in &pb.counters {
            st.bindings.push(format!("    counter {c} = {real}"));
        }
    }
    for (v, real) in &drive.vars {
        st.bindings.push(format!("var {v} = {real}"));
    }
    for r in drive.rules.iter().filter(|r| r.action.is_some()) {
        st.bindings.push(format!("rule {} gates {}", r.name, r.action.as_deref().unwrap_or("")));
    }
    let snap = snapshot(cfg, &drive, w, &store_extras(store));
    let abs = drive.abstract_snapshot(&snap);
    for (p, items) in &abs.procs {
        let mut per: BTreeMap<&str, usize> = BTreeMap::new();
        for i in items {
            *per.entry(i.state.as_str()).or_default() += 1;
        }
        let line: Vec<String> = per.iter().map(|(s, n)| format!("{s}={n}")).collect();
        st.counts.push(format!("{p}: {}", line.join(" ")));
    }
    st.unmapped = abs.unmapped;
    let evs = |kind| {
        store
            .events(&kads_store::EventFilter { kind: Some(kind), limit: Some(5), ..Default::default() })
            .unwrap_or_default()
    };
    let mut recent = evs(kads_core::model::EventKind::FlowDisagreement);
    recent.extend(evs(kads_core::model::EventKind::FlowFault));
    recent.sort_by_key(|a| std::cmp::Reverse(a.at));
    st.last = recent.iter().take(5).map(|e| format!("{} {}", e.at.format("%m-%d %H:%M"), e.summary)).collect();
    st
}

impl FlowStatus {
    pub fn render(&self, caveat: bool) -> String {
        let mut o = format!("flow drive: {}\n", self.mode);
        if let Some(b) = &self.broken {
            o.push_str(&format!("  BROKEN: {b}\n"));
        }
        if caveat && self.mode == "on" {
            o.push_str("  note: the proof is small-scope: it holds for the model's instance counts and counter ranges; the supervisor counts the real units.\n");
        }
        for b in &self.bindings {
            o.push_str(&format!("  {b}\n"));
        }
        for c in &self.counts {
            o.push_str(&format!("  real {c}\n"));
        }
        o.push_str(&format!(
            "  decisions compared since {}: {}; disagreements: {}; faults: {}\n",
            self.since.as_deref().unwrap_or("start"),
            self.compared,
            self.disagreements,
            self.faults
        ));
        for l in &self.last {
            o.push_str(&format!("    last: {l}\n"));
        }
        if self.unmapped.is_empty() {
            o.push_str("  every real unit maps to a flow state\n");
        } else {
            o.push_str(&format!("  real state the flow does not describe: {}\n", self.unmapped.len()));
            for u in self.unmapped.iter().take(20) {
                o.push_str(&format!("    {u}\n"));
            }
        }
        o
    }
}

/// kv keys the supervisor keeps current for readers that have no access to the train crate.
pub const KV_SWEEP_PHASE: &str = "flow.sweep_phase";
const STREAK_KEY: &str = "doctor.streak";

/// The extras the store knows: the sweep phase the supervisor published and the failed-train run.
pub fn store_extras(store: &kads_store::Store) -> Extras {
    let streak = store
        .kv_get(STREAK_KEY)
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("count").and_then(serde_json::Value::as_i64))
        .unwrap_or(0);
    Extras { sweep_phase: store.kv_get(KV_SWEEP_PHASE).ok().flatten().unwrap_or_default(), train_failures: streak, ..Extras::default() }
}

/// Ask the flow before a train or sweep action (`train-start`, `train-promote`, `sweep-start`).
/// `engine` says what the supervisor is about to do. Records the comparison; returns the refusal
/// text only when the flow drives (`on`) and says no. A fault never refuses: the engine's decision
/// stands and the fault is recorded.
pub fn gate_action(
    store: &kads_store::Store,
    cfg: &ConfigSet,
    now: chrono::DateTime<chrono::Utc>,
    action: &str,
    subject: &str,
    engine: &str,
    train_building: bool,
) -> Option<String> {
    let d = drive_of(cfg)?;
    let w = World::load(store, now, crate::world::Resources::default()).ok();
    let mut ex = store_extras(store);
    ex.train_building = Some(train_building);
    let check = |flow: String, rule: Option<String>, disagree: bool, fault: bool| FlowCheck {
        unit: subject.to_string(),
        action: action.to_string(),
        engine: engine.to_string(),
        flow,
        rule,
        disagree,
        fault,
    };
    let result = match &w {
        Some(w) => {
            let abs = d.abstract_snapshot(&snapshot(cfg, &d, w, &ex));
            d.action(&abs, action, Some(subject))
        }
        None => Err("the world could not be loaded from the store".to_string()),
    };
    match result {
        Ok(v) => {
            record(store, now, &check(if v.allowed { v.why.clone() } else { format!("refuse: {}", v.why) }, v.rule.clone(), !v.allowed, false));
            (!v.allowed && d.mode == Mode::On).then_some(v.why)
        }
        Err(fault) => {
            record(store, now, &check(format!("cannot be evaluated: {fault}"), None, false, true));
            None
        }
    }
}

/// What the flow answered to an outcome, taken before the router moves the unit.
pub struct RoutePre {
    pub drive: Arc<Drive>,
    pub process: String,
    pub answer: Result<kads_core::prove::drive::RouteAnswer, String>,
}

/// The flow's answer for `outcome` reported by `unit`, over the live store. `None` when the flow
/// does not drive or the unit is not an instance of a bound process (then there is nothing to
/// compare). A fault is carried in the answer.
pub fn route_pre(store: &kads_store::Store, cfg: &ConfigSet, unit: &Unit, outcome: &str) -> Option<RoutePre> {
    let d = drive_of(cfg)?;
    let units = store.list_units().ok()?;
    let running = store.running_sessions().ok()?;
    let ex = store_extras(store);
    let abs = d.abstract_snapshot(&snapshot_parts(cfg, &d, &units, &running, 0, &ex));
    let (process, _) = d.process_of(&abs, &unit.id)?;
    let process = process.to_string();
    let answer = d.route(&abs, &process, &unit.id, outcome);
    Some(RoutePre { drive: d, process, answer })
}

/// In `on` mode: the route value to follow instead of the engine's, when the flow's answer leads to
/// a different flow state than the position the engine's route would reach (`engine_position`).
/// `None` keeps the engine's route.
pub fn route_override(pre: &RoutePre, engine_position: &str) -> Option<String> {
    use kads_core::prove::drive::RouteAnswer;
    if pre.drive.mode != Mode::On {
        return None;
    }
    let Ok(RouteAnswer::One { rule, to }) = &pre.answer else { return None };
    let guess = pre.drive.classify(&pre.process, engine_position);
    if guess.as_deref() == Some(to.as_str()) {
        return None;
    }
    Some(pre.drive.target_of(&pre.process, to).unwrap_or_else(|| format!("hold:flow:{rule}")))
}

/// Compare the flow's answer with where the router actually put the unit; record the result.
pub fn route_post(
    store: &kads_store::Store,
    cfg: &ConfigSet,
    now: chrono::DateTime<chrono::Utc>,
    pre: &RoutePre,
    unit: &Unit,
    outcome: &str,
    from: &str,
) {
    use kads_core::prove::drive::RouteAnswer;
    let position = unit_position(cfg, unit);
    let engine_state = pre.drive.classify(&pre.process, &position);
    let engine = format!("{outcome} at {from} -> {position} ({})", engine_state.as_deref().unwrap_or("no flow state"));
    let (flow, rule, disagree, fault) = match &pre.answer {
        Ok(RouteAnswer::One { rule, to }) => (format!("rule `{rule}` -> {to}"), Some(rule.clone()), engine_state.as_deref() != Some(to.as_str()), false),
        Ok(RouteAnswer::None(why)) => (why.clone(), None, true, false),
        Ok(RouteAnswer::Many(rules)) => (format!("several rules answer: {}", rules.join(", ")), None, true, false),
        Err(e) => (format!("cannot be evaluated: {e}"), None, false, true),
    };
    record(store, now, &FlowCheck { unit: unit.id.clone(), action: format!("outcome:{outcome}"), engine, flow, rule, disagree, fault });
}
