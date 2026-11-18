//! The step router: moves a unit through an explicit pipeline (DESIGN-ROLES §4, D-26, D-30).
//!
//! Only units with an explicit `step` come here. Classic units keep the built-in status
//! transitions of their engines. A unit's position is `(step, state)`:
//!
//! - `enter` puts a unit at a step. The step's `when` gate is evaluated first; a false gate takes
//!   `else`. A step with `max_rounds` that is entered too often takes `next["exhausted"]`, or holds.
//! - `advance` routes a unit that finished its step by the outcome its role reported.
//! - A step that creates children fans out (D-30): when the parent advances, its pending children
//!   enter the target step and the parent waits at its own step with `data.join`. `check_join`
//!   completes the parent once every child is settled.
//!
//! Every move and every gate evaluation is an audit event. A gate failure is never silent.

use std::collections::hash_map::RandomState;
use std::collections::BTreeSet;
use std::hash::{BuildHasher, Hash, Hasher};

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use kads_core::config::pipeline::{Step, PSEUDO_STEPS};
use kads_core::config::{ConfigSet, Role, RoleKind};
use kads_core::expr::Expr;
use kads_core::model::{EventKind, Severity, StepState, UnitKind, UnitStatus};
use kads_core::records::{ChannelRecord, EventRecord, Unit};
use kads_dispatch::expr_ctx::{ChannelFact, EvalCtx, PipelineFacts};
use kads_dispatch::world::{Resources, World};
use kads_store::Store;
use serde_json::{json, Map, Value};

/// Deepest chain of `else` and `exhausted` routes followed in one move before the unit is held.
pub const MAX_GATE_DEPTH: u32 = 16;

/// The actor on events the router writes for its own moves.
const ACTOR: &str = "pipeline";

/// The actor on events of an operator move (`kads unit move`).
pub const OPERATOR: &str = "operator";

/// The step a unit is recorded at when it is held before it has a step of its own.
const HOLD_STEP: &str = "hold";

/// Where a route value leads: a step, a terminal, or a hold with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Step(String),
    Complete,
    Drop,
    Fail,
    Hold(String),
}

/// Read a route value (`next` target, `else`). `hold` alone holds with the reason `held`.
pub fn parse_target(text: &str) -> Target {
    let text = text.trim();
    match text {
        "complete" => Target::Complete,
        "drop" => Target::Drop,
        "fail" => Target::Fail,
        "hold" => Target::Hold("held".to_string()),
        _ => match text.strip_prefix("hold:") {
            Some(reason) => Target::Hold(reason.trim().to_string()),
            None => Target::Step(text.to_string()),
        },
    }
}

fn target_label(target: &Target) -> String {
    match target {
        Target::Step(step) => step.clone(),
        Target::Complete => "complete".to_string(),
        Target::Drop => "drop".to_string(),
        Target::Fail => "fail".to_string(),
        Target::Hold(reason) => format!("hold:{reason}"),
    }
}

/// Where a unit landed after a move: its step and state, and, for a fan-out, the children that
/// entered the target step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub step: String,
    pub state: StepState,
    pub children: Vec<String>,
}

/// The result of [`enter`].
pub type Entered = Placed;

/// The result of [`advance`] and [`check_join`].
pub type Advanced = Placed;

/// The status a unit shows for a position. The pipeline's `[status_map]` is read backwards first;
/// a position it does not name falls back to the coarse status of its state.
pub fn derive_status(cfg: &ConfigSet, step: &str, state: StepState) -> UnitStatus {
    if let Some(status) = cfg.status_map().status_for(step, state) {
        return status;
    }
    match state {
        StepState::Pending => UnitStatus::Waiting,
        StepState::Waiting => UnitStatus::Queued,
        StepState::Running => UnitStatus::Fixing,
        StepState::Held => UnitStatus::Held,
        StepState::Done => UnitStatus::Integrated,
        StepState::Dropped => UnitStatus::Dropped,
        StepState::Failed => UnitStatus::DriverError,
    }
}

/// Place a unit at `step` with `state`, evaluating the step's gate first.
///
/// True gate (or none): the unit enters the step, waiting, and the step's round count goes up. A
/// step whose count now exceeds `max_rounds` routes through `next["exhausted"]`, or holds with
/// `max-rounds:<step>`. False gate: the `else` target is followed. Each gate evaluation and each
/// move is recorded as an event.
pub fn enter(store: &mut Store, cfg: &ConfigSet, unit_id: &str, step: &str, now: DateTime<Utc>, reason: &str) -> Result<Entered> {
    let router = Router { store: &*store, cfg, now };
    let mut unit = load(router.store, unit_id)?;
    ensure_pipeline(&unit)?;
    router.enter_step(&mut unit, step, reason, 0)?;
    Ok(placed(&unit, Vec::new()))
}

/// Route a unit that finished its current step with `outcome`.
///
/// The target is the step's `next[outcome]`, else `next["*"]`, else a hold that names the missing
/// route. The unit's previous step and outcome are kept in `data.prev`. When the unit has pending
/// children, they enter the target step instead, and the parent waits at its own step with
/// `data.join` set (the parent does not move; see [`check_join`]).
pub fn advance(store: &mut Store, cfg: &ConfigSet, unit_id: &str, outcome: &str, now: DateTime<Utc>) -> Result<Advanced> {
    let router = Router { store: &*store, cfg, now };
    let mut unit = load(router.store, unit_id)?;
    ensure_pipeline(&unit)?;
    if is_terminal(unit.state) {
        bail!("unit {} is already {}", unit.id, unit.state.map_or("-", |s| s.as_str()));
    }
    let from = unit.step.clone().ok_or_else(|| anyhow!("unit {} has no pipeline step to advance from", unit.id))?;
    let step = step_def(cfg, &from)?;
    let target = match step.next.get(outcome).or_else(|| step.next.get("*")) {
        Some(text) => parse_target(text),
        None => Target::Hold(format!("no route for outcome {outcome} at {from}")),
    };
    set_prev(&mut unit, &from, outcome);

    let pending: Vec<Unit> = router
        .store
        .children_of(unit_id)?
        .into_iter()
        .filter(|c| c.state == Some(StepState::Pending))
        .collect();
    if pending.is_empty() {
        // D-93: the flow's answer to this outcome, before the move. In `on` mode it decides when it
        // leads somewhere other than the engine's route; in `shadow` it is only compared afterwards.
        let pre = kads_dispatch::flow::route_pre(router.store, cfg, &unit, outcome);
        let mut target = target;
        if let Some(pre) = &pre {
            let reaches = engine_position(cfg, &unit, &target);
            if let Some(value) = kads_dispatch::flow::route_override(pre, &reaches) {
                target = parse_target(&value);
            }
        }
        router.route(&mut unit, target, &format!("outcome {outcome} at {from}"), 0)?;
        if let Some(pre) = &pre {
            kads_dispatch::flow::route_post(router.store, cfg, now, pre, &unit, outcome, &from);
        }
        return Ok(placed(&unit, Vec::new()));
    }
    let moved = router.fan_out(&mut unit, &from, pending, target, outcome)?;
    Ok(placed(&unit, moved))
}

/// Put a unit at `step` in `state`, with `reason`, and no gate or route. When `lane` is given it
/// becomes the unit's lane. The generic runner uses this to claim, release and hold a unit it has
/// run; each move is an audit event like any other.
#[allow(clippy::too_many_arguments)] // the position is the signature: unit, step, state, lane, reason
pub fn place_at(
    store: &mut Store,
    cfg: &ConfigSet,
    unit_id: &str,
    step: &str,
    state: StepState,
    lane: Option<&str>,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<Placed> {
    step_def(cfg, step)?;
    let router = Router { store: &*store, cfg, now };
    let mut unit = load(router.store, unit_id)?;
    ensure_pipeline(&unit)?;
    if let Some(lane) = lane {
        unit.lane = Some(lane.to_string());
    }
    router.place(&mut unit, Move { step, state, reason, gate: Value::Null, actor: ACTOR })?;
    Ok(placed(&unit, Vec::new()))
}

/// Follow `target` for a unit directly: a step (entered through its gate), a terminal state, or a
/// hold at the unit's current step. Used for fallbacks and failures the router does not reach
/// through `next`.
pub fn route_to(store: &mut Store, cfg: &ConfigSet, unit_id: &str, target: Target, reason: &str, now: DateTime<Utc>) -> Result<Placed> {
    let router = Router { store: &*store, cfg, now };
    let mut unit = load(router.store, unit_id)?;
    ensure_pipeline(&unit)?;
    router.route(&mut unit, target, reason, 0)?;
    Ok(placed(&unit, Vec::new()))
}

/// Complete a fan-out parent once every child is settled (Done, Dropped, Failed, or merged).
///
/// Does nothing unless the parent is waiting with `data.join` set and has at least one child. The
/// parent then takes its step's `next["children-done"]` when declared, else completes.
pub fn check_join(store: &mut Store, cfg: &ConfigSet, parent_id: &str, now: DateTime<Utc>) -> Result<Option<Advanced>> {
    let router = Router { store: &*store, cfg, now };
    let mut parent = load(router.store, parent_id)?;
    let joining = parent.data.get("join") == Some(&Value::Bool(true)) && parent.state == Some(StepState::Waiting);
    if !joining {
        return Ok(None);
    }
    let children = router.store.children_of(parent_id)?;
    if children.is_empty() || !children.iter().all(is_settled) {
        return Ok(None);
    }
    let step = parent.step.clone().unwrap_or_default();
    object_mut(&mut parent.data).insert("join".to_string(), Value::Bool(false));
    let target = match step_def(cfg, &step).ok().and_then(|d| d.next.get("children-done")) {
        Some(text) => parse_target(text),
        None => Target::Complete,
    };
    router.route(&mut parent, target, &format!("children done ({})", children.len()), 0)?;
    Ok(Some(placed(&parent, Vec::new())))
}

/// Create a unit from the pipeline's manual trigger for `kind` and place it at the entry step.
///
/// The trigger's `submit` table becomes the unit's `data`; every string in it has `{arg}`
/// replaced by `target`. `extra` (a JSON object, or null) is merged over it. The unit kind is the
/// `unit_kind` key of the trigger, else `bug`. The unit enters the trigger's `step`, else the
/// first `entry` step. Returns the new unit id.
pub fn submit(store: &mut Store, cfg: &ConfigSet, kind: &str, target: &str, now: DateTime<Utc>, extra: Value) -> Result<String> {
    submit_at(store, cfg, kind, target, now, extra, None)
}

/// [`submit`] with the entry step named by the caller: `step` (when given) replaces the trigger's own
/// `step`. The train hand-off uses it for `[train.handoff].step`.
pub fn submit_at(
    store: &mut Store,
    cfg: &ConfigSet,
    kind: &str,
    target: &str,
    now: DateTime<Utc>,
    extra: Value,
    step: Option<&str>,
) -> Result<String> {
    let head = cfg.pipeline.pipeline.as_ref().ok_or_else(|| anyhow!("no pipeline is configured"))?;
    let trigger = cfg
        .pipeline
        .trigger
        .iter()
        .filter(|t| t.on == "manual")
        .find(|t| t.submit.get("kind").and_then(|v| v.as_str()) == Some(kind))
        .ok_or_else(|| anyhow!("no manual trigger in pipeline.toml submits kind '{kind}'"))?;
    let submit_map: Map<String, Value> = trigger
        .submit
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or(Value::Null)))
        .collect();
    let unit_kind = match submit_map.get("unit_kind").and_then(Value::as_str) {
        Some(text) => text.parse::<UnitKind>().map_err(|e| anyhow!("trigger unit_kind: {e}"))?,
        None => UnitKind::Bug,
    };
    let mut data = Map::new();
    for (key, value) in &submit_map {
        if key != "unit_kind" {
            data.insert(key.clone(), substitute_arg(value, target));
        }
    }
    if let Value::Object(extra) = extra {
        data.extend(extra);
    }
    // A trigger's `step` names the step its units enter; unset, they enter entry[0].
    let entry = match step.or(trigger.step.as_deref()) {
        Some(step) => step.to_string(),
        None => head.entry.first().ok_or_else(|| anyhow!("pipeline has no entry step"))?.clone(),
    };

    let id = fresh_unit_id(store, kind, now)?;
    let mut unit = Unit::new(id.clone(), unit_kind, format!("{kind}: {target}"), now);
    unit.pipeline = Some(head.name.clone());
    unit.data = Value::Object(data);
    store.upsert_unit(&unit)?;
    enter(store, cfg, &id, &entry, now, "submitted")?;
    // D-89: a submitted work item passes intake (dedupe, rank) where it entered. A scan, a train
    // watch or any other non-work entry is not a defect to dedupe.
    let entered_work = cfg
        .step(&entry)
        .and_then(|s| cfg.role(&s.role))
        .is_some_and(|r| r.kind == kads_core::config::roles::RoleKind::Work);
    if entered_work {
        if let Some(placed) = store.get_unit(&id)? {
            crate::intake::Intake::new(cfg).admit(&*store, placed, crate::intake::Source::Submit, None, now)?;
        }
    }
    Ok(id)
}

/// Record channel records written by a producer unit and create one child unit per record.
///
/// Children are `<parent>.<n>`, kind `bug`, at step `@<channel>` in state `pending`. Each child's
/// `data` is its record and its title is the record's `title`. Each record is linked to its child.
pub fn emit_children(store: &mut Store, cfg: &ConfigSet, parent_id: &str, channel: &str, records: &[Value], now: DateTime<Utc>) -> Result<Vec<String>> {
    let parent = children_parent(&*store, parent_id, channel)?;
    let mut n = store.children_of(parent_id)?.len();
    let mut ids = Vec::with_capacity(records.len());
    for record in records {
        let record_id = store.add_channel_record(&ChannelRecord {
            id: 0,
            channel: channel.to_string(),
            producer_unit: parent_id.to_string(),
            producer_run: None,
            record: record.clone(),
            child_unit: None,
            at: now,
        })?;
        ids.push(attach_child(store, cfg, &parent, channel, record_id, record, &mut n, now)?);
    }
    Ok(ids)
}

/// Create one child per channel record that the run `run_id` of `parent_id` already wrote through
/// MCP (`kads_finding_submit`, D-30). The records exist; each one is linked to its new child and
/// nothing is written to the channel a second time. Returns the new child ids.
pub fn adopt_channel_records(store: &mut Store, cfg: &ConfigSet, parent_id: &str, channel: &str, run_id: i64, now: DateTime<Utc>) -> Result<Vec<String>> {
    let parent = children_parent(&*store, parent_id, channel)?;
    let submitted = submitted_records(&*store, parent_id, channel, run_id)?;
    let mut n = store.children_of(parent_id)?.len();
    let mut ids = Vec::with_capacity(submitted.len());
    for record in submitted {
        ids.push(attach_child(store, cfg, &parent, channel, record.id, &record.record, &mut n, now)?);
    }
    Ok(ids)
}

/// The channel records of `channel` that run `run_id` of `parent_id` wrote and that no child
/// carries yet: what a scan session submitted through MCP.
pub fn submitted_records(store: &Store, parent_id: &str, channel: &str, run_id: i64) -> Result<Vec<ChannelRecord>> {
    Ok(store
        .channel_records(channel, parent_id)?
        .into_iter()
        .filter(|r| r.producer_run == Some(run_id) && r.child_unit.is_none())
        .collect())
}

/// The parent a fan-out creates children for: it must be on a pipeline and the channel named.
fn children_parent(store: &Store, parent_id: &str, channel: &str) -> Result<Unit> {
    let parent = load(store, parent_id)?;
    ensure_pipeline(&parent)?;
    if channel.trim().is_empty() {
        bail!("channel name is empty");
    }
    Ok(parent)
}

/// Create the child of one channel record and link the record to it. `n` counts the parent's
/// children; it moves past the first free `<parent>.<n>` id.
#[allow(clippy::too_many_arguments)] // the child is the record, its parent, channel, counter and clock
fn attach_child(
    store: &mut Store,
    cfg: &ConfigSet,
    parent: &Unit,
    channel: &str,
    record_id: i64,
    record: &Value,
    n: &mut usize,
    now: DateTime<Utc>,
) -> Result<String> {
    let parent_id = parent.id.as_str();
    let child_step = format!("@{channel}");
    let id = loop {
        *n += 1;
        let candidate = format!("{parent_id}.{n}");
        if store.get_unit(&candidate)?.is_none() {
            break candidate;
        }
    };
    let title = record
        .get("title")
        .and_then(Value::as_str)
        .map_or_else(|| format!("finding {n}"), str::to_string);
    let mut child = Unit::new(id.clone(), UnitKind::Bug, title, now);
    child.pipeline = parent.pipeline.clone();
    child.parent = Some(parent_id.to_string());
    child.step = Some(child_step.clone());
    child.state = Some(StepState::Pending);
    child.status = derive_status(cfg, &child_step, StepState::Pending);
    child.status_reason = format!("emitted by {parent_id} on {channel}");
    child.status_since = now;
    child.data = record.clone();
    store.upsert_unit(&child)?;
    store.set_channel_child(record_id, &id)?;
    store.append_event(
        &EventRecord::new(EventKind::UnitStatus, ACTOR, format!("{id}: emitted by {parent_id} on {channel}"))
            .at(now)
            .unit(id.clone())
            .data(json!({"from_step": null, "to_step": child_step, "to_state": "pending", "reason": "emitted", "gate": null})),
    )?;
    Ok(id)
}

/// Place a unit at a step and state directly, without gates or routes (`kads unit move`). The
/// move is recorded as an operator event. Refuses classic units and unknown steps.
pub fn operator_move(
    store: &mut Store,
    cfg: &ConfigSet,
    unit_id: &str,
    step: &str,
    state: StepState,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<Placed> {
    let router = Router { store: &*store, cfg, now };
    let mut unit = load(router.store, unit_id)?;
    ensure_pipeline(&unit)?;
    if reason.trim().is_empty() {
        bail!("an operator move needs a reason");
    }
    if !PSEUDO_STEPS.contains(&step) {
        step_def(cfg, step)?;
    }
    let reason = format!("operator: {}", reason.trim());
    router.place(&mut unit, Move { step, state, reason: &reason, gate: Value::Null, actor: OPERATOR })?;
    Ok(placed(&unit, Vec::new()))
}

/// The facts a gate may read about one unit: channel counts for every channel some step's `when`
/// names, and the latest finished run outcome per role.
pub fn facts_for(store: &Store, cfg: &ConfigSet, unit: &Unit) -> Result<PipelineFacts> {
    let mut facts = PipelineFacts::default();
    let children = store.children_of(&unit.id)?;
    let all_done = !children.is_empty() && children.iter().all(|c| c.state == Some(StepState::Done));
    for channel in channel_names(cfg) {
        let mut count = store.channel_records(&channel, &unit.id)?.len();
        if let Some(parent) = &unit.parent {
            count += store.channel_records(&channel, parent)?.len();
        }
        facts.channels.insert(channel, ChannelFact { count, all_done });
    }
    for run in store.runs_for_unit(&unit.id)? {
        if run.state == "running" {
            continue;
        }
        if let Some(outcome) = run.outcome {
            facts.run_outcomes.insert(run.role, outcome);
        }
    }
    Ok(facts)
}

/// Names of the channels that some step's `when` reads (`channel.<name>.<field>`).
fn channel_names(cfg: &ConfigSet) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for step in &cfg.pipeline.step {
        let Ok(expr) = Expr::parse(&step.when) else { continue };
        for name in expr.names() {
            let parts: Vec<&str> = name.split('.').collect();
            if parts.len() >= 3 && parts[0] == "channel" {
                names.insert(parts[1..parts.len() - 1].join("."));
            }
        }
    }
    names
}

/// One position change, as the event records it.
struct Move<'a> {
    step: &'a str,
    state: StepState,
    reason: &'a str,
    gate: Value,
    actor: &'a str,
}

/// The routing state of one call: the store to read and write, the config, and the clock.
struct Router<'a> {
    store: &'a Store,
    cfg: &'a ConfigSet,
    now: DateTime<Utc>,
}

impl Router<'_> {
    /// Write a unit's position and status, then record the move as an event.
    fn place(&self, unit: &mut Unit, mv: Move<'_>) -> Result<()> {
        let from_step = unit.step.clone();
        let from_state = unit.state;
        unit.step = Some(mv.step.to_string());
        unit.state = Some(mv.state);
        unit.status = derive_status(self.cfg, mv.step, mv.state);
        unit.status_reason = mv.reason.to_string();
        unit.status_since = self.now;
        unit.updated_at = self.now;
        self.store.upsert_unit(unit)?;
        let summary = format!(
            "{}: {} -> {}/{} ({})",
            unit.id,
            from_step.as_deref().unwrap_or("-"),
            mv.step,
            mv.state,
            mv.reason
        );
        let mut ev = EventRecord::new(EventKind::UnitStatus, mv.actor, summary)
            .at(self.now)
            .unit(unit.id.clone())
            .data(json!({
                "from_step": from_step,
                "from_state": from_state.map(|s| s.as_str()),
                "to_step": mv.step,
                "to_state": mv.state.as_str(),
                "reason": mv.reason,
                "gate": mv.gate,
            }));
        if let Some(lane) = &unit.lane {
            ev = ev.lane(lane.clone());
        }
        self.store.append_event(&ev)?;
        Ok(())
    }

    /// Record one gate evaluation. `decision` is `enter` or `else -> <target>`.
    fn record_gate(&self, unit: &Unit, step: &str, expr: &str, result: bool, decision: &str) -> Result<()> {
        let summary = format!("{}: gate {step} `{expr}` = {result}, {decision}", unit.id);
        let ev = EventRecord::new(EventKind::UnitStatus, ACTOR, summary).at(self.now).unit(unit.id.clone()).data(json!({
            "from_step": unit.step,
            "to_step": step,
            "gate": {"expr": expr, "result": result, "decision": decision},
            "decision": decision,
        }));
        self.store.append_event(&ev)?;
        Ok(())
    }

    /// Evaluate a gate expression for a unit, with the store's facts and the world at `now`.
    fn gate_holds(&self, unit: &Unit, expr: &Expr) -> Result<bool> {
        let world = World::load(self.store, self.now, Resources::default())?;
        let facts = facts_for(self.store, self.cfg, unit)?;
        let ctx = EvalCtx { cfg: self.cfg, world: &world, lane: None, unit: Some(unit), depth: 0, facts: Some(&facts) };
        Ok(expr.eval_bool(&ctx))
    }

    /// Enter a step: gate, count the round, place the unit, check the round bound.
    fn enter_step(&self, unit: &mut Unit, name: &str, reason: &str, depth: u32) -> Result<()> {
        if depth > MAX_GATE_DEPTH {
            return self.hold(unit, "gate loop");
        }
        let step: &Step = step_def(self.cfg, name)?;
        let mut gate = Value::Null;
        if !step.when.trim().is_empty() {
            let expr = Expr::parse(&step.when).map_err(|e| anyhow!("step '{}': when: {e}", step.name))?;
            let result = self.gate_holds(unit, &expr)?;
            if !result {
                let decision = format!("else -> {}", step.r#else);
                self.record_gate(unit, &step.name, &step.when, false, &decision)?;
                if step.r#else.trim().is_empty() {
                    return self.hold(unit, &format!("gate false at {}: no else", step.name));
                }
                return self.route(unit, parse_target(&step.r#else), reason, depth + 1);
            }
            gate = json!({"expr": step.when, "result": true, "decision": "enter"});
        }
        let rounds = bump_rounds(unit, &step.name);
        hand_off(self.cfg, unit, &step.name);
        match self.human_role(&step.name) {
            // A human step parks the unit (DESIGN-ROLES §3): held, with what `kads resolve` accepts,
            // and one pipeline notice for this entry.
            Some(role) => {
                let outcomes = self.cfg.role_outcomes(role);
                object_mut(&mut unit.data).insert("human".to_string(), human_record(&role.name, &step.name, &outcomes, self.now));
                let why = format!("awaiting human: {} ({})", role.name, step.name);
                self.place(unit, Move { step: &step.name, state: StepState::Held, reason: &why, gate, actor: ACTOR })?;
                self.notify_human(unit, &step.name, &role.name, &outcomes)?;
            }
            None => self.place(unit, Move { step: &step.name, state: StepState::Waiting, reason, gate, actor: ACTOR })?,
        }
        if let Some(max) = step.max_rounds {
            if rounds > u64::from(max) {
                let why = format!("max-rounds:{}", step.name);
                return match step.next.get("exhausted") {
                    Some(text) => self.route(unit, parse_target(text), &why, depth + 1),
                    None => self.hold(unit, &why),
                };
            }
        }
        Ok(())
    }

    /// The role of `step` when that role is a `human` role.
    fn human_role(&self, step: &str) -> Option<&Role> {
        let def = self.cfg.step(step)?;
        let role = self.cfg.role(&def.role)?;
        (role.kind == RoleKind::Human).then_some(role)
    }

    /// The pipeline notice that a unit needs a person. Severity `pipeline`, so the supervisor's
    /// notice hook sends it once (the cursor moves past it).
    fn notify_human(&self, unit: &Unit, step: &str, role: &str, outcomes: &[String]) -> Result<()> {
        let summary = format!(
            "unit {} needs a human: {} (step {step}) \u{2014} kads resolve {} <outcome>",
            unit.id, unit.title, unit.id
        );
        let ev = EventRecord::new(EventKind::Notify, ACTOR, summary)
            .at(self.now)
            .unit(unit.id.clone())
            .data(json!({"severity": Severity::Pipeline.as_str(), "category": "human", "step": step, "role": role, "outcomes": outcomes}));
        self.store.append_event(&ev)?;
        Ok(())
    }

    /// Follow one target: enter a step, or set a terminal state, or hold.
    fn route(&self, unit: &mut Unit, target: Target, reason: &str, depth: u32) -> Result<()> {
        match target {
            Target::Step(name) => self.enter_step(unit, &name, reason, depth),
            Target::Complete => self.terminal(unit, "complete", StepState::Done, reason),
            Target::Drop => self.terminal(unit, "drop", StepState::Dropped, reason),
            Target::Fail => self.terminal(unit, "fail", StepState::Failed, reason),
            Target::Hold(why) => self.hold(unit, &why),
        }
    }

    fn terminal(&self, unit: &mut Unit, step: &str, state: StepState, reason: &str) -> Result<()> {
        self.place(unit, Move { step, state, reason, gate: Value::Null, actor: ACTOR })
    }

    /// Hold at the unit's current step (or the hold pseudo-step when it has none).
    fn hold(&self, unit: &mut Unit, reason: &str) -> Result<()> {
        let step = unit.step.clone().unwrap_or_else(|| HOLD_STEP.to_string());
        self.place(unit, Move { step: &step, state: StepState::Held, reason, gate: Value::Null, actor: ACTOR })
    }

    /// Route a parent with pending children (D-30). Merged children are dropped. The rest enter
    /// the target step. For a step target the parent waits with `data.join`; for a terminal or a
    /// hold the children are dropped and the parent takes the target.
    fn fan_out(&self, parent: &mut Unit, from: &str, children: Vec<Unit>, target: Target, outcome: &str) -> Result<Vec<String>> {
        let parent_id = parent.id.clone();
        let label = target_label(&target);
        let mut moved = Vec::new();
        for mut child in children {
            let child_step = child.step.clone().unwrap_or_else(|| HOLD_STEP.to_string());
            if let Some(into) = child.merged_into.clone() {
                let reason = format!("merged into {into}");
                self.place(&mut child, Move { step: &child_step, state: StepState::Dropped, reason: &reason, gate: Value::Null, actor: ACTOR })?;
                continue;
            }
            match &target {
                Target::Step(name) => {
                    self.enter_step(&mut child, name, &format!("fan-out from {parent_id}"), 0)?;
                    moved.push(child.id.clone());
                }
                _ => {
                    let reason = format!("parent {parent_id} routed to {label}");
                    self.place(&mut child, Move { step: &child_step, state: StepState::Dropped, reason: &reason, gate: Value::Null, actor: ACTOR })?;
                }
            }
        }
        if let Target::Step(_) = target {
            object_mut(&mut parent.data).insert("join".to_string(), Value::Bool(true));
            let reason = format!("fan-out to {label}: {} children", moved.len());
            self.place(parent, Move { step: from, state: StepState::Waiting, reason: &reason, gate: Value::Null, actor: ACTOR })?;
        } else {
            self.route(parent, target, &format!("outcome {outcome} at {from}"), 0)?;
        }
        Ok(moved)
    }
}

/// The position (`step:state`, `hold:<reason>`, a terminal) the engine's route would put `unit` at,
/// worked out before the move: a step is entered waiting, unless its round bound is already spent
/// (then its `exhausted` route, else a `max-rounds` hold) or it is a human step (held).
fn engine_position(cfg: &ConfigSet, unit: &Unit, target: &Target) -> String {
    match target {
        Target::Complete => "complete".to_string(),
        Target::Drop => "drop".to_string(),
        Target::Fail => "fail".to_string(),
        Target::Hold(why) => format!("hold:{why}"),
        Target::Step(name) => {
            let Some(step) = cfg.step(name) else { return format!("{name}:waiting") };
            let rounds = unit.data.get("step_rounds").and_then(|r| r.get(name)).and_then(Value::as_u64).unwrap_or(0) + 1;
            if step.max_rounds.is_some_and(|m| rounds > u64::from(m)) {
                return match step.next.get("exhausted") {
                    Some(text) => engine_position(cfg, unit, &parse_target(text)),
                    None => format!("hold:max-rounds:{name}"),
                };
            }
            if cfg.role(&step.role).is_some_and(|r| r.kind == RoleKind::Human) {
                return format!("hold:awaiting human: {} ({name})", step.role);
            }
            format!("{name}:waiting")
        }
    }
}

/// Load a unit or fail with its id.
fn load(store: &Store, id: &str) -> Result<Unit> {
    store.get_unit(id)?.ok_or_else(|| anyhow!("no unit named '{id}' in the store"))
}

fn ensure_pipeline(unit: &Unit) -> Result<()> {
    if unit.pipeline.is_none() {
        bail!("unit {} is not on a pipeline; classic units keep their built-in transitions", unit.id);
    }
    Ok(())
}

fn step_def<'a>(cfg: &'a ConfigSet, name: &str) -> Result<&'a Step> {
    cfg.step(name).ok_or_else(|| anyhow!("no step named '{name}' in pipeline.toml"))
}

fn placed(unit: &Unit, children: Vec<String>) -> Placed {
    Placed {
        step: unit.step.clone().unwrap_or_default(),
        state: unit.state.unwrap_or(StepState::Waiting),
        children,
    }
}

fn is_terminal(state: Option<StepState>) -> bool {
    matches!(state, Some(StepState::Done | StepState::Dropped | StepState::Failed))
}

/// A child counts as settled when it is terminal, or merged into another unit.
fn is_settled(child: &Unit) -> bool {
    child.merged_into.is_some() || is_terminal(child.state)
}

fn substitute_arg(value: &Value, target: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace("{arg}", target)),
        other => other.clone(),
    }
}

/// `data` as an object: a non-object is replaced by an empty one.
fn object_mut(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    match value {
        Value::Object(map) => map,
        _ => unreachable!("just made an object"),
    }
}

/// Count one more entry into `step` and return the new count.
fn bump_rounds(unit: &mut Unit, step: &str) -> u64 {
    let rounds = object_mut(&mut unit.data).entry("step_rounds").or_insert_with(|| Value::Object(Map::new()));
    let counts = object_mut(rounds);
    let n = counts.get(step).and_then(Value::as_u64).unwrap_or(0) + 1;
    counts.insert(step.to_string(), json!(n));
    n
}

/// Lane hand-off for a unit about to enter `to` (D-43). A unit keeps its lane only while it moves
/// between steps that lane serves. Moving to a step it does not serve releases the lane and
/// remembers it in `data.step_lanes` under the step it left. Entering a step whose remembered lane
/// still exists and serves it re-attaches that lane, so a rework that returns to `fix` resumes with
/// the same lane and session (F-095). Otherwise the unit is left unheld.
fn hand_off(cfg: &ConfigSet, unit: &mut Unit, to: &str) {
    let serves = |lane: &str, step: &str| cfg.lane(lane).is_some_and(|l| cfg.lane_steps(l).iter().any(|s| s == step));
    if let (Some(lane), Some(from)) = (unit.lane.clone(), unit.step.clone()) {
        if !serves(&lane, to) {
            remember_lane(unit, &from, &lane);
            unit.lane = None;
        }
    }
    if unit.lane.is_none() {
        if let Some(lane) = remembered_lane(unit, to) {
            if serves(&lane, to) {
                unit.lane = Some(lane);
            }
        }
    }
}

fn remember_lane(unit: &mut Unit, step: &str, lane: &str) {
    let lanes = object_mut(&mut unit.data).entry("step_lanes").or_insert_with(|| Value::Object(Map::new()));
    object_mut(lanes).insert(step.to_string(), json!(lane));
}

fn remembered_lane(unit: &Unit, step: &str) -> Option<String> {
    unit.data.get("step_lanes")?.get(step)?.as_str().map(str::to_string)
}

/// The `data.human` record of a unit held for a person: its role and step, when it was parked, and
/// the outcomes `kads resolve` accepts for it.
pub(crate) fn human_record(role: &str, step: &str, outcomes: &[String], now: DateTime<Utc>) -> Value {
    json!({"role": role, "step": step, "since": now.to_rfc3339(), "outcomes": outcomes})
}

fn set_prev(unit: &mut Unit, step: &str, outcome: &str) {
    object_mut(&mut unit.data).insert("prev".to_string(), json!({"step": step, "outcome": outcome}));
}

/// A unit id `<kind>-<yyyymmddhhmmss>-<4 hex>` that no unit has yet.
fn fresh_unit_id(store: &Store, kind: &str, now: DateTime<Utc>) -> Result<String> {
    let stamp = now.format("%Y%m%d%H%M%S");
    for _ in 0..64 {
        let mut hasher = RandomState::new().build_hasher();
        now.timestamp_nanos_opt().hash(&mut hasher);
        kind.hash(&mut hasher);
        std::process::id().hash(&mut hasher);
        let id = format!("{kind}-{stamp}-{:04x}", hasher.finish() & 0xffff);
        if store.get_unit(&id)?.is_none() {
            return Ok(id);
        }
    }
    bail!("no free unit id for kind '{kind}' at {stamp}")
}
