//! The dispatch engine. Lanes are walked in order; each runs the gates and may plan at most one
//! start per tick. A refusal is a `GateResult` naming the first gate that failed, the numbers
//! behind it, and the config key that would change the outcome.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use kads_core::config::lanes::Lane;
use kads_core::config::policy::{Policy, SweepGateCfg, SWEEP_EXCLUSIVE_SIGNAL};
use kads_core::config::roles::RoleKind;
use kads_core::config::{active_pause, PauseTarget};
use kads_core::config::{AccountSource, ConfigSet, SessionAccount};
use kads_core::expr::Expr;
use kads_core::model::{LaneKind, LaneRole, PacketVerdict, UnitStatus};
use kads_core::records::{GateResult, Unit};
use kads_core::timeutil::{fmt_local, TimeWindow};
use kads_quota::autoscale::{fixer_factor, scale};
use kads_quota::pace::{self, PaceParams};
use kads_quota::admit::stale_used_note;
use kads_quota::{admit_session, choose_account_session, AccountChoice, Admit};
use crate::select::select_agent;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::admission;
use crate::bands::{self, BandProbe};
use crate::expr_ctx::{lane_view, policy_active, EvalCtx};
use crate::rank::{self, Keyed, Spec};
use crate::position::{
    counts_as_review, counts_as_work, held_in_review_like, is_review_kind_lane, is_work_kind_lane, lane_role,
    position, session_builds, waiting_at_kind, waiting_at_served_review, waiting_at_served_step,
};
use crate::world::World;

/// Gate order. The first gate that fails is the one recorded for the lane. The lane's own
/// conditions come first and the shared capacity gates ([`CAPACITY_GATES`]) last (P0-2, D-137), so a
/// lane that is quota-blocked, resting or without work is explained by that, not by a full cap.
pub const GATES: &[&str] = &[
    "enabled",
    "pause_window",
    "infra_hold",
    "network",
    "policy_hold",
    "sweep_gate",
    "slot_group",
    "max_open",
    "account_available",
    "account_protect",
    "weekly_reserve",
    "account_brake",
    "quota_window",
    "pace",
    "lane_resting",
    "provider_resting",
    "model_slots",
    "schedule_block",
    "queue_has_work_for_tiers",
    "claim_conflict",
    "global_cap",
    "account_cap",
    "outside_ceiling",
    "band_capacity",
    "band_floor",
    "review_backlog",
    "build_pool",
    "memory_pressure",
    "memory_budget",
    "ram_floor",
    "disk_budget",
    "disk_floor",
    "btrfs_floor",
    "start_gap",
];

/// The gates about room shared by every lane (slots, memory, disk, builds). A band or review probe
/// asks whether a lane could start were there room, so with admission on it skips all of these
/// (with it off, only `global_cap` and `band_capacity`, as before).
pub const CAPACITY_GATES: &[&str] = &[
    "global_cap",
    "account_cap",
    "outside_ceiling",
    "band_capacity",
    "band_floor",
    "review_backlog",
    "build_pool",
    "memory_pressure",
    "memory_budget",
    "ram_floor",
    "disk_budget",
    "disk_floor",
    "btrfs_floor",
    "start_gap",
];

/// A session the tick plans to start.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Start {
    pub lane: String,
    pub unit: String,
    pub role: LaneRole,
    /// The pipeline step the unit is at (D-26). Empty for the classic pipeline, where the step is
    /// implied by the role, and then left out of the plan JSON so classic output is unchanged.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step: String,
    pub account: Option<String>,
    pub via_failover: bool,
    pub models: Vec<String>,
}

/// The result of one tick: one `GateResult` per lane, in evaluation order, plus the starts.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Plan {
    pub at: Option<DateTime<Utc>>,
    pub results: Vec<GateResult>,
    pub starts: Vec<Start>,
    /// D-97: the flow's answer beside the engine's for every start considered (drive shadow or on).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flow: Vec<crate::flow::FlowCheck>,
}

type Index<'a> = BTreeMap<&'a str, &'a Unit>;
/// A refused gate, boxed so `GateOutcome` stays small (`clippy::result_large_err`).
type GateFail = Box<Block>;
type GateOutcome = Result<(), GateFail>;

/// Why a gate refused a lane.
#[derive(Debug)]
struct Block {
    reason: String,
    until: Option<DateTime<Utc>>,
    evidence: Value,
    fix_hint: String,
}

fn block(reason: impl Into<String>, evidence: Value, fix_hint: impl Into<String>) -> GateFail {
    Box::new(Block { reason: reason.into(), until: None, evidence, fix_hint: fix_hint.into() })
}

fn block_until(
    reason: impl Into<String>,
    until: DateTime<Utc>,
    evidence: Value,
    fix_hint: impl Into<String>,
) -> GateFail {
    Box::new(Block { reason: reason.into(), until: Some(until), evidence, fix_hint: fix_hint.into() })
}

/// Which pool a fix candidate came from. Earlier classes win.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// The lane's own rework, retry or precheck unit (F-095: resume first).
    Own,
    /// Rework or retry with no lane, or with a lane that no longer exists.
    Unowned,
    /// A queued unit with no lane.
    Queued,
}

impl Class {
    pub(crate) const ORDER: [Class; 3] = [Class::Own, Class::Unowned, Class::Queued];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Class::Own => "own-rework",
            Class::Unowned => "unowned-rework",
            Class::Queued => "queued",
        }
    }
}

#[derive(Debug)]
enum Outcome {
    Pick { unit: String, class: &'static str, candidates: usize },
    NoWork,
    /// Every candidate is claimed: `by` names the lanes that took them this tick, `aliases` the
    /// units (with their lane) that hold their canonical identity (D-71).
    Claimed { candidates: usize, by: Vec<String>, aliases: Vec<String> },
}

/// Counts from the selection pipeline. Stage counts are cumulative survivors; the drop counts
/// are units removed at that stage.
#[derive(Debug, Default)]
struct Funnel {
    ready: usize,
    kind_ok: usize,
    tier_ok: usize,
    urgent_ok: usize,
    pct_ok: usize,
    deps_blocked: usize,
    packet_not_ready: usize,
    /// Units held by another existing lane.
    held_by_other_lanes: usize,
    /// Candidates a `prefer` policy removed because their unit_filter was false.
    filtered_by_policy: usize,
    /// Names of the prefer policies that removed candidates.
    filtered_policies: BTreeSet<String>,
    /// Review candidates excluded because a model of the reviewer's family fixed them (D-107).
    same_family: usize,
    /// Review candidates whose fixer this lane's `review_fixers` does not name (D-169), and those fixers.
    fixer_not_listed: usize,
    unlisted_fixers: BTreeSet<String>,
    /// Review candidates left to a routed reviewer (D-169) that can start, and those lanes.
    routed_away: usize,
    routed_to: BTreeSet<String>,
    /// Review candidates awaiting a spot check by another lane (D-170), and those lanes.
    spot_check_other: usize,
    spot_check_by: BTreeSet<String>,
    /// Review candidates whose agent runs on another provider's account that is refused now
    /// (D-173), and those accounts.
    agent_account_refused: usize,
    refused_accounts: BTreeSet<String>,
    /// Fix candidates whose strength floor this lane does not clear (D-106).
    below_floor: usize,
    /// Promoted fix candidates above whose floor this lane is, but not on their next rung (D-148).
    not_next_rung: usize,
    /// Units of another band that this banded lane may not take (D-95).
    other_band: usize,
    claimed: usize,
    tiers: String,
}

impl Funnel {
    /// Add the counts of another pass over the same lane. The tier list stays this pass's.
    fn absorb(&mut self, other: Funnel) {
        self.ready += other.ready;
        self.kind_ok += other.kind_ok;
        self.tier_ok += other.tier_ok;
        self.urgent_ok += other.urgent_ok;
        self.pct_ok += other.pct_ok;
        self.deps_blocked += other.deps_blocked;
        self.packet_not_ready += other.packet_not_ready;
        self.held_by_other_lanes += other.held_by_other_lanes;
        self.filtered_by_policy += other.filtered_by_policy;
        self.filtered_policies.extend(other.filtered_policies);
        self.same_family += other.same_family;
        self.fixer_not_listed += other.fixer_not_listed;
        self.unlisted_fixers.extend(other.unlisted_fixers);
        self.routed_away += other.routed_away;
        self.routed_to.extend(other.routed_to);
        self.spot_check_other += other.spot_check_other;
        self.spot_check_by.extend(other.spot_check_by);
        self.agent_account_refused += other.agent_account_refused;
        self.refused_accounts.extend(other.refused_accounts);
        self.below_floor += other.below_floor;
        self.not_next_rung += other.not_next_rung;
        self.other_band += other.other_band;
        self.claimed += other.claimed;
    }
}

#[derive(Debug)]
struct Selection {
    outcome: Outcome,
    funnel: Funnel,
}

/// State shared across the lanes of one tick.
#[derive(Default)]
struct Tick {
    /// unit id -> lane that claimed it this tick
    claimed: BTreeMap<String, String>,
    starts: Vec<Start>,
    planned_ram_gb: f64,
    /// Memory and disk reserves of the starts planned so far this tick (D-135), in start order.
    planned_reserves: Vec<f64>,
    planned_disk_gb: f64,
    /// The memory budget with nothing planned, computed on first use (D-135).
    base_budget: std::cell::OnceCell<admission::Budget>,
    /// Band state measured once at the start of the tick (D-95); None without `[[band]]`.
    bands: Option<BandState>,
    /// The world's running units by canonical identity, built on first use (D-105).
    running_aliases: std::cell::OnceCell<RunningAliases>,
    /// Each unit's ranking keys, by unit id, computed once per tick (D-105): the keys depend only on
    /// the config and the unit, and every fix lane ranks largely the same units.
    sort_keys: std::cell::RefCell<std::collections::HashMap<String, Keyed>>,
    /// Each promoted unit's next rung (D-148), by unit id, computed once per tick.
    rungs: RungCache,
}

/// unit id -> the lane names of its next rung (D-148); None: no enabled lane is stronger.
type RungCache = std::cell::RefCell<std::collections::HashMap<String, Option<Vec<String>>>>;

/// Units whose status is running, by `canonical_unit` of their id, each list in world order (D-105).
/// [`alias_holder`] scanned every world unit for every candidate it was asked about: with 6,000
/// units and 13 lanes that was the bulk of a tick's CPU.
type RunningAliases = std::collections::HashMap<String, Vec<(String, Option<String>)>>;

fn running_aliases(w: &World) -> RunningAliases {
    let mut out = RunningAliases::new();
    for o in w.units.iter().filter(|o| o.status.is_running()) {
        out.entry(canonical_unit(&o.id)).or_default().push((o.id.clone(), o.lane.clone()));
    }
    out
}

/// Everything one gate may read for one lane.
struct Ctx<'a> {
    cfg: &'a ConfigSet,
    w: &'a World,
    lane: &'a Lane,
    tick: &'a Tick,
    sel: Selection,
}

/// Plan one dispatch tick: for each lane in order, run the gates and pick a unit.
pub fn evaluate(cfg: &ConfigSet, w: &World) -> Plan {
    let index: Index = w.units.iter().map(|u| (u.id.as_str(), u)).collect();
    let mut order: Vec<&Lane> = cfg.lanes.lane.iter().collect();
    // Stable sort (D-49): lanes with a cost_rank come first, cheapest first; lanes without one
    // come after every ranked lane. Then priority, and the lane dispatched longest ago. With no
    // cost_rank set anywhere this is the order it has always been.
    order.sort_by(|a, b| {
        (a.cost_rank.is_none(), a.cost_rank.unwrap_or(0))
            .cmp(&(b.cost_rank.is_none(), b.cost_rank.unwrap_or(0)))
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| last_dispatch(w, a).cmp(&last_dispatch(w, b)))
    });

    let mut tick = Tick::default();
    if cfg.bands_on() || cfg.policy.admission.enabled {
        tick.bands = Some(band_state(cfg, w, &index));
    }
    let mut results = Vec::with_capacity(order.len());
    let mut flow = Vec::new();
    let admission_on = cfg.policy.admission.enabled;
    while !order.is_empty() {
        // With admission on (D-136) the next lane is the one whose band is furthest below its fair
        // share, re-judged after every start; with it off, the sorted order as it stands.
        let next = if admission_on { next_by_deficit(cfg, w, &tick, &order) } else { 0 };
        let lane = order.remove(next);
        if let Some(wait) = overflow_review_wait(cfg, lane, &tick) {
            results.push(wait);
            continue;
        }
        let (result, start, check) = evaluate_lane(cfg, w, &index, lane, &tick);
        flow.extend(check);
        if let Some(start) = start {
            tick.claimed.insert(start.unit.clone(), start.lane.clone());
            tick.planned_ram_gb += lane.needs.ram_gb;
            if admission_on {
                tick.planned_reserves.push(admission::lane_reserve(cfg, w, lane).gb);
                tick.planned_disk_gb += admission::disk_reserve(cfg, Some(lane), lane_role(cfg, lane));
            }
            tick.starts.push(start);
        }
        results.push(result);
    }
    Plan { at: Some(w.now), results, starts: tick.starts, flow }
}

/// D-144: an overflow review lane takes only the reviews the main reviewers cannot. A main (not
/// overflow) review lane that started a session this tick is held by the one-start-per-tick rule,
/// not by its account, family rule or memory, and takes the next review on the next tick, so the
/// overflow lane waits instead of taking the second review that arrived in the same tick (7 of 48
/// reviews on 2026-11-23 went to deepseek-qa/glm-qa while luna-qa was free).
fn overflow_review_wait(cfg: &ConfigSet, lane: &Lane, tick: &Tick) -> Option<GateResult> {
    if !lane.has_flag(kads_core::config::deprecated::OVERFLOW_FLAG) || lane_role(cfg, lane) != LaneRole::Review {
        return None;
    }
    let overflow = |name: &str| {
        cfg.lanes
            .lane
            .iter()
            .find(|l| l.name == name)
            .is_some_and(|l| l.has_flag(kads_core::config::deprecated::OVERFLOW_FLAG))
    };
    let main = tick.starts.iter().find(|s| s.role == LaneRole::Review && !overflow(&s.lane))?;
    let b = block(
        format!(
            "overflow reviewer: {} started {} this tick and takes the next review on the next tick",
            main.lane, main.unit
        ),
        json!({ "main_lane": main.lane, "main_unit": main.unit }),
        "lanes.toml: drop the lane's \"overflow\" flag to let it review alongside the main reviewers",
    );
    Some(refusal(lane, "overflow_wait", *b))
}

fn last_dispatch(w: &World, lane: &Lane) -> Option<DateTime<Utc>> {
    w.lane_runtime.get(&lane.name).and_then(|(last, _)| *last)
}

fn evaluate_lane(
    cfg: &ConfigSet,
    w: &World,
    index: &Index<'_>,
    lane: &Lane,
    tick: &Tick,
) -> (GateResult, Option<Start>, Option<crate::flow::FlowCheck>) {
    let sel = select(cfg, w, index, lane, tick);
    let ctx = Ctx { cfg, w, lane, tick, sel };
    let advisory = sweep_advisory_line(&ctx);
    for gate in GATES {
        if let Err(b) = run_gate(gate, &ctx) {
            return (with_advisory(refusal(lane, gate, *b), advisory), None, None);
        }
    }
    match &ctx.sel.outcome {
        Outcome::Pick { unit, class, candidates } => {
            let picked = unit_by_id(w, unit);
            let choice = lane_choice(&ctx, picked);
            let account = choice.as_ref().map(|c| c.account.clone());
            let via_failover = choice.as_ref().is_some_and(|c| c.via_failover);
            let step = match picked {
                Some(u) if !cfg.classic_default => position(cfg, u).0,
                _ => String::new(),
            };
            let start = Start {
                lane: lane.name.clone(),
                unit: unit.clone(),
                role: lane_role(cfg, lane),
                step,
                account: account.clone(),
                via_failover,
                models: cfg.lane_models(lane).into_iter().map(|(_, m, _)| m).collect(),
            };
            // D-97: the flow's answer for this start. Shadow records a disagreement; on refuses.
            let mut check = None;
            if let Some(d) = crate::flow::drive_of(cfg) {
                let engine = format!("start {unit} on {}", lane.name);
                let action = crate::flow::action_for(&d, &start);
                match crate::flow::check_start(cfg, &d, w, &tick.starts, &start) {
                    Ok((v, _)) => {
                        check = Some(crate::flow::FlowCheck {
                            unit: unit.clone(),
                            action: action.clone(),
                            engine,
                            flow: if v.allowed { v.why.clone() } else { format!("refuse: {}", v.why) },
                            rule: v.rule.clone(),
                            disagree: !v.allowed,
                            fault: false,
                        });
                        if !v.allowed && d.mode == kads_core::prove::drive::Mode::On {
                            let b = block(&v.why, json!({"flow_rule": v.rule, "action": action}), "see `kads flow status` and the rule in flows.toml");
                            return (with_advisory(refusal(lane, "flow", *b), advisory), None, check);
                        }
                    }
                    Err(fault) => {
                        check = Some(crate::flow::FlowCheck {
                            unit: unit.clone(),
                            action,
                            engine,
                            flow: format!("cannot be evaluated: {fault}"),
                            rule: None,
                            disagree: false,
                            fault: true,
                        });
                    }
                }
            }
            let mut evidence = json!({
                "class": class,
                "candidates": candidates,
                "planned_ram_gb": tick.planned_ram_gb,
            });
            if let (Some(bi), Some(map)) = (cfg.lane_band(lane), evidence.as_object_mut()) {
                let mut info = json!({ "band": band_name(cfg, bi) });
                if let Some(u) = picked {
                    if let (Some((ub, by)), Some(o)) = (cfg.unit_band(u), info.as_object_mut()) {
                        o.insert("unit_band".into(), json!(band_name(cfg, ub)));
                        o.insert("unit_band_by".into(), json!(by.as_str()));
                        o.insert("takeover".into(), json!(ub < bi));
                    }
                }
                if let Some((running, alloc)) = band_allowance(cfg, w, tick) {
                    if let Some(o) = info.as_object_mut() {
                        o.insert("slots".into(), json!(alloc.allow[bi]));
                        o.insert("running".into(), json!(running[bi]));
                        o.insert("ledger".into(), json!(band_ledger(cfg, &alloc, bi).trim_start_matches(", ")));
                    }
                }
                map.insert("band".into(), info);
            }
            if let Some(c) = choice.as_ref().filter(|c| c.via_failover) {
                if let Some(map) = evidence.as_object_mut() {
                    map.insert("failover_from".into(), json!(c.primary));
                    map.insert("primary".into(), json!(c.primary_admit.explain(&c.primary)));
                }
            }
            let result = GateResult {
                lane: lane.name.clone(),
                gate: "start".to_string(),
                passed: true,
                reason: match &choice {
                    Some(c) if c.via_failover => {
                        format!("would start {unit} on failover account {} (from {})", c.account, c.primary)
                    }
                    _ => format!("would start {unit}"),
                },
                until: None,
                evidence,
                fix_hint: String::new(),
                unit: Some(unit.clone()),
                account,
            };
            (with_advisory(result, advisory), Some(start), check)
        }
        // Unreachable once the queue gates pass; kept so a logic slip refuses instead of panicking.
        _ => (
            refusal(lane, "queue_has_work_for_tiers", *block("no unit selected", json!({}), "")),
            None,
            None,
        ),
    }
}

fn refusal(lane: &Lane, gate: &str, b: Block) -> GateResult {
    GateResult {
        lane: lane.name.clone(),
        gate: gate.to_string(),
        passed: false,
        reason: b.reason,
        until: b.until,
        evidence: b.evidence,
        fix_hint: b.fix_hint,
        unit: None,
        account: None,
    }
}

fn run_gate(gate: &str, ctx: &Ctx<'_>) -> GateOutcome {
    match gate {
        "enabled" => gate_enabled(ctx),
        "pause_window" => gate_pause_window(ctx),
        "infra_hold" => gate_infra_hold(ctx),
        "network" => gate_network(ctx),
        "policy_hold" => gate_policy_hold(ctx),
        "sweep_gate" => gate_sweep(ctx),
        "slot_group" => gate_slot_group(ctx),
        "max_open" => gate_max_open(ctx),
        "global_cap" => gate_global_cap(ctx),
        "band_capacity" => gate_band_capacity(ctx),
        "build_pool" => gate_build_pool(ctx),
        "review_backlog" => gate_review_backlog(ctx),
        "account_available" => gate_account_available(ctx),
        "account_protect" => gate_account_protect(ctx),
        "weekly_reserve" => gate_weekly_reserve(ctx),
        "account_brake" => gate_account_brake(ctx),
        "quota_window" => gate_quota_window(ctx),
        "pace" => gate_pace(ctx),
        "lane_resting" => gate_lane_resting(ctx),
        "provider_resting" => gate_provider_resting(ctx),
        "model_slots" => gate_model_slots(ctx),
        "schedule_block" => gate_schedule_block(ctx),
        "ram_floor" => gate_ram_floor(ctx),
        "disk_floor" => gate_disk_floor(ctx),
        "btrfs_floor" => gate_btrfs_floor(ctx),
        "account_cap" => gate_account_cap(ctx),
        "outside_ceiling" => gate_outside_ceiling(ctx),
        "band_floor" => gate_band_floor(ctx),
        "memory_pressure" => gate_memory_pressure(ctx),
        "memory_budget" => gate_memory_budget(ctx),
        "disk_budget" => gate_disk_budget(ctx),
        "queue_has_work_for_tiers" => gate_queue_has_work(ctx),
        "claim_conflict" => gate_claim_conflict(ctx),
        "start_gap" => gate_start_gap(ctx),
        other => unreachable!("gate '{other}' is listed in GATES but has no implementation"),
    }
}

// ---------------------------------------------------------------------------------------------
// Gates
// ---------------------------------------------------------------------------------------------

fn gate_enabled(ctx: &Ctx<'_>) -> GateOutcome {
    if ctx.lane.enabled {
        return Ok(());
    }
    Err(block(
        "lane is disabled",
        json!({ "enabled": false }),
        format!("lanes.toml: lane '{}' enabled = true", ctx.lane.name),
    ))
}

/// `[[pause_window]]` (D-66): an active window that stops dispatch refuses every lane until it ends.
fn gate_pause_window(ctx: &Ctx<'_>) -> GateOutcome {
    match active_pause(&ctx.cfg.schedule, ctx.w.now, PauseTarget::Dispatch) {
        None => Ok(()),
        Some(p) => Err(block_until(
            format!("pause window '{}' stops dispatch until {}", p.name, fmt_local(p.until)),
            p.until,
            json!({ "window": p.name, "until": p.until, "note": p.note }),
            format!("schedule.toml [[pause_window]] '{}'", p.name),
        )),
    }
}

/// D-162: an infrastructure hold (a full disk, a read-only file system, no memory, a ref or lock
/// git could not write) pauses every lane's new starts, whatever the account, until it ends. Set by
/// `kads_job::infra::hold` as the rest on `INFRA_REST_TARGET`.
fn gate_infra_hold(ctx: &Ctx<'_>) -> GateOutcome {
    let now = ctx.w.now;
    let target = kads_core::records::INFRA_REST_TARGET;
    match ctx.w.rests.iter().find(|r| r.target == target && r.until > now) {
        None => Ok(()),
        Some(rest) => Err(block_until(
            format!("infra hold until {}: {}", fmt_local(rest.until), rest.reason),
            rest.until,
            json!({ "target": rest.target, "until": rest.until, "rest_reason": rest.reason }),
            format!(
                "clears by itself at {}; meanwhile fix the machine (free disk, memory, git locks); kv `infra.hold` keeps the doubling",
                fmt_local(rest.until)
            ),
        )),
    }
}

/// D-176: the last network probe found none of `[resources] network_probe_hosts` reachable: every
/// lane waits, so an outage does not turn into a run of failed sessions. Passes with the gate off,
/// with no probe yet, and with a probe older than three probe intervals plus a minute (the
/// supervisor that writes it is not probing: nothing to judge by).
fn gate_network(ctx: &Ctx<'_>) -> GateOutcome {
    let res = &ctx.cfg.repo.resources;
    if !res.network_gate {
        return Ok(());
    }
    let Some(p) = &ctx.w.resources.network else { return Ok(()) };
    let stale = Duration::seconds(i64::try_from(res.network_probe_every_s.saturating_mul(3)).unwrap_or(i64::MAX / 2) + 60);
    if p.up || ctx.w.now - p.at > stale {
        return Ok(());
    }
    let since = p.down_since.unwrap_or(p.at);
    Err(block(
        format!("network down since {} (last probe {}): {}", fmt_local(since), fmt_local(p.at), p.detail),
        json!({ "probed_at": p.at, "down_since": since, "detail": p.detail, "hosts": res.network_probe_hosts }),
        "clears by itself when a probe reaches a host again; check the machine's connection (ip route, resolvectl status); repo.toml [resources] network_gate, network_probe_hosts",
    ))
}

/// `[build_pool]` (D-66): a session that builds waits while `max_builds` builds (running, planned
/// this tick, or merge trains) are already in use. Absent table: no limit.
fn gate_build_pool(ctx: &Ctx<'_>) -> GateOutcome {
    let Some(pool) = &ctx.cfg.repo.build_pool else {
        return Ok(());
    };
    let role = lane_role(ctx.cfg, ctx.lane);
    if !session_builds(ctx.cfg, &ctx.lane.name, role) {
        return Ok(());
    }
    let sessions = count_sessions(ctx, |lane, r| session_builds(ctx.cfg, lane, r));
    let used = sessions + ctx.w.build_trains;
    let max = pool.max_builds as usize;
    if used >= max {
        return Err(block(
            format!("build pool: {used} of {max} build slots in use (running builds and the merge train)"),
            json!({ "builds_in_use": used, "max_builds": max, "build_trains": ctx.w.build_trains }),
            "repo.toml [build_pool] max_builds",
        ));
    }
    Ok(())
}

fn gate_policy_hold(ctx: &Ctx<'_>) -> GateOutcome {
    let lane = ctx.lane;
    // Single-queue mode (D-88): features_on holds feature units in selection, not feature lanes.
    if lane.kind == LaneKind::Feature && !ctx.cfg.policy.global.features_on && !crate::queue::single(ctx.cfg) {
        return Err(block(
            "features are off",
            json!({ "features_on": false, "lane": lane.name, "kind": "feature" }),
            "policy.toml [global] features_on",
        ));
    }
    if !lane.when.trim().is_empty() {
        let eval = EvalCtx { cfg: ctx.cfg, world: ctx.w, lane: Some(lane), unit: None, depth: 0, facts: None };
        match Expr::parse(&lane.when) {
            Ok(expr) if expr.eval_bool(&eval) => {}
            Ok(_) => {
                return Err(block(
                    format!("lane condition is false: {}", lane.when),
                    json!({ "when": lane.when }),
                    format!("lanes.toml: lane '{}' when", lane.name),
                ));
            }
            Err(e) => {
                return Err(block(
                    format!("lane condition does not parse ({e}): {}", lane.when),
                    json!({ "when": lane.when }),
                    format!("lanes.toml: lane '{}' when", lane.name),
                ));
            }
        }
    }
    if let Some(p) = applying_policies(ctx.cfg, ctx.w, lane, "block").first() {
        let note = if p.note.is_empty() { String::new() } else { format!(": {}", p.note) };
        return Err(block(
            format!("policy '{}' blocks this lane{note}", p.name),
            json!({ "policy": p.name, "owner": p.owner, "expires": p.expires }),
            format!("policy.toml: policy '{}' enabled = false (or: kads policy disable {})", p.name, p.name),
        ));
    }
    Ok(())
}

/// `[sweep_gate]` (D-57): while the Terra gate is exclusive, a lane starts only a Terra unit or an
/// exempt feature (the filter in `fix_survivors` and `select_review` keeps the rest out). The gate
/// refuses a lane that has nothing of either kind to take. Off, or not exclusive, it always passes.
fn gate_sweep(ctx: &Ctx<'_>) -> GateOutcome {
    if !sweep_exclusive(ctx.cfg, ctx.w) {
        return Ok(());
    }
    match &ctx.sel.outcome {
        Outcome::Pick { .. } => Ok(()),
        _ => Err(block(
            SWEEP_HOLD_REASON,
            json!({ "exclusive": true, "note": ctx.cfg.policy.sweep_gate.note }),
            "kads train why (the terra gate lines); policy.toml [sweep_gate]",
        )),
    }
}

/// The reason shown when the gate holds a lane (enforce) or would hold it (advisory).
const SWEEP_HOLD_REASON: &str =
    "Terra priority: ordinary work is paused while Terra findings and sweeps are open, and this lane has no Terra unit or exempt feature to take";

/// True when the sweep gate is on, in enforce mode, and the tick reported it exclusive. An advisory
/// gate never refuses, so it is never exclusive here (D-81).
fn sweep_exclusive(cfg: &ConfigSet, w: &World) -> bool {
    !cfg.policy.sweep_gate.advisory() && sweep_would_hold(cfg, w)
}

/// True when the sweep gate is on and the tick reported it exclusive, in either mode: what enforce
/// mode would do. Used for the advisory line only.
fn sweep_would_hold(cfg: &ConfigSet, w: &World) -> bool {
    cfg.policy.sweep_gate.enabled && w.signals.get(SWEEP_EXCLUSIVE_SIGNAL) == Some(&true)
}

/// The advisory line for a lane (D-81, `[sweep_gate].mode = "advisory"`): what enforce mode would do
/// with this lane while the Terra gate is exclusive. None when enforce is in force, when the gate is
/// not exclusive, or when the lane's pick is a Terra or exempt unit (enforce would start it too).
fn sweep_advisory_line(ctx: &Ctx<'_>) -> Option<String> {
    let gate = &ctx.cfg.policy.sweep_gate;
    if !gate.advisory() || !sweep_would_hold(ctx.cfg, ctx.w) {
        return None;
    }
    let pick_allowed = match &ctx.sel.outcome {
        Outcome::Pick { unit, .. } => unit_by_id(ctx.w, unit)
            .is_some_and(|u| sweep_terra(gate, ctx.cfg, ctx.w, ctx.lane, u) || sweep_exempt(gate, ctx.cfg, ctx.w, ctx.lane, u)),
        _ => false,
    };
    if pick_allowed {
        return None;
    }
    Some(format!("sweep_gate (advisory): Terra exclusive would hold this lane: {SWEEP_HOLD_REASON}"))
}

/// Puts the advisory line into a gate result's evidence under `advisory`. A no-op when there is none.
fn with_advisory(mut r: GateResult, line: Option<String>) -> GateResult {
    if let Some(line) = line {
        if !r.evidence.is_object() {
            r.evidence = json!({});
        }
        r.evidence["advisory"] = json!(line);
    }
    r
}

/// Whether a unit is a Terra finding for this lane (`[sweep_gate].item_filter`).
fn sweep_terra(gate: &SweepGateCfg, cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> bool {
    let eval = EvalCtx { cfg, world: w, lane: Some(lane), unit: Some(u), depth: 0, facts: None };
    Expr::parse(&gate.item_filter).is_ok_and(|e| e.eval_bool(&eval))
}

/// Whether a unit is exempt from exclusivity for this lane (`[sweep_gate].exclusive_exempt`).
fn sweep_exempt(gate: &SweepGateCfg, cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> bool {
    if gate.exclusive_exempt.trim().is_empty() {
        return false;
    }
    let eval = EvalCtx { cfg, world: w, lane: Some(lane), unit: Some(u), depth: 0, facts: None };
    Expr::parse(&gate.exclusive_exempt).is_ok_and(|e| e.eval_bool(&eval))
}

/// Keeps a unit out of a lane's candidates while the gate is exclusive: anything that is neither a
/// Terra unit nor exempt. Returns the name of the gate when it refuses, for the funnel.
fn sweep_refusal(cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> Option<&'static str> {
    if !sweep_exclusive(cfg, w) {
        return None;
    }
    let gate = &cfg.policy.sweep_gate;
    if sweep_terra(gate, cfg, w, lane, u) || sweep_exempt(gate, cfg, w, lane, u) {
        return None;
    }
    Some("sweep_gate")
}

/// While exclusive, an exempt unit is taken only when no Terra unit survived for the lane. Returns
/// how many survivors were dropped (zero when the gate is off or no Terra unit survived).
fn prefer_terra_over_exempt<T>(
    cfg: &ConfigSet,
    w: &World,
    survivors: &mut Vec<T>,
    is_terra_unit: impl Fn(&T) -> bool,
) -> usize {
    if !sweep_exclusive(cfg, w) || !survivors.iter().any(&is_terra_unit) {
        return 0;
    }
    let before = survivors.len();
    survivors.retain(&is_terra_unit);
    before - survivors.len()
}

/// The policies with the given effect that are in force now and whose scope takes this lane.
fn applying_policies<'c>(cfg: &'c ConfigSet, w: &World, lane: &Lane, effect: &str) -> Vec<&'c Policy> {
    let view = lane_view(cfg, lane);
    cfg.policy
        .policy
        .iter()
        .filter(|p| p.effect == effect)
        .filter(|p| policy_active(cfg, w, &p.name, 0))
        .filter(|p| p.blocks.matches_all(&view) && !p.exempt.matches_any(&view))
        .collect()
}

/// The first prefer policy whose unit_filter is false for this unit, by name.
fn prefer_refusal<'c>(prefers: &[&'c Policy], cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> Option<&'c str> {
    prefers.iter().copied().find(|p| !unit_matches(cfg, w, lane, u, p)).map(|p| p.name.as_str())
}

fn unit_matches(cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit, p: &Policy) -> bool {
    let eval = EvalCtx { cfg, world: w, lane: Some(lane), unit: Some(u), depth: 0, facts: None };
    Expr::parse(&p.unit_filter).is_ok_and(|expr| expr.eval_bool(&eval))
}

fn gate_slot_group(ctx: &Ctx<'_>) -> GateOutcome {
    let group = ctx.lane.slot_group.as_str();
    if group.is_empty() {
        return Ok(());
    }
    // Legacy state can leave several peers holding the group through review. Only running
    // sessions block a peer then; among the review holders the first in lane order drains and the
    // others wait (lane_groups.available in the Python driver). With one holder nothing changes.
    let first_review_holder = ctx
        .cfg
        .lanes
        .lane
        .iter()
        .filter(|l| l.slot_group == group && l.holds_slot_in_review)
        .find(|l| !review_for(ctx.cfg, ctx.w, l).is_empty())
        .map(|l| l.name.as_str());
    let drain_first = first_review_holder == Some(ctx.lane.name.as_str());
    for other in ctx
        .cfg
        .lanes
        .lane
        .iter()
        .filter(|l| l.name != ctx.lane.name && l.slot_group == group)
    {
        let occ = occupancy(ctx.cfg, ctx.w, ctx.tick, other);
        if occ == 0 {
            continue;
        }
        let running = running_for(ctx.w, ctx.tick, &other.name);
        if drain_first && running.is_empty() {
            continue;
        }
        let review = review_for(ctx.cfg, ctx.w, other);
        let held = running
            .first()
            .map(|(u, t)| (u.clone(), *t, "running"))
            .or_else(|| review.first().map(|(u, t)| (u.clone(), *t, "in review")));
        let Some((unit, since, state)) = held else {
            continue;
        };
        let hint = if state == "running" {
            format!("lanes.toml: remove slot_group '{group}' from '{}' to run in parallel", ctx.lane.name)
        } else {
            format!(
                "lanes.toml: lane '{}' holds_slot_in_review = false (or remove slot_group from '{}')",
                other.name, ctx.lane.name
            )
        };
        return Err(block(
            format!(
                "slot_group '{group}' held by {} unit {unit} {state} since {}",
                other.name,
                fmt_local(since)
            ),
            json!({
                "slot_group": group,
                "holder": other.name,
                "occupancy": occ,
                "running": running.len(),
                "held_in_review": review.len(),
                "holds_slot_in_review": other.holds_slot_in_review,
            }),
            hint,
        ));
    }
    Ok(())
}

fn gate_max_open(ctx: &Ctx<'_>) -> GateOutcome {
    let lane = ctx.lane;
    // max_open 0 is unlimited (D-50): no per-lane occupancy cap, only max_new_units below.
    if let Some(max) = lane.open_cap().map(|m| m as usize) {
        let running = running_for(ctx.w, ctx.tick, &lane.name);
        let review = review_for(ctx.cfg, ctx.w, lane);
        let occ = occupancy(ctx.cfg, ctx.w, ctx.tick, lane);
        if occ >= max {
            let mut units: Vec<&str> = running.iter().map(|(u, _)| u.as_str()).collect();
            if lane.holds_slot_in_review {
                units.extend(review.iter().map(|(u, _)| u.as_str()));
            }
            return Err(block(
                format!("lane holds {occ} of max_open {max}: {}", units.join(", ")),
                json!({ "occupancy": occ, "max_open": max, "units": units }),
                format!("lanes.toml: lane '{}' max_open", lane.name),
            ));
        }
    }
    if let Some(limit) = lane.max_new_units {
        let started = ctx.w.lane_runtime.get(&lane.name).map_or(0, |(_, n)| *n);
        // A unit this lane already holds (class A: queued, or rework/retry/precheck) is work
        // coming back to it, so the new-unit cap never blocks it.
        let held_rework = ctx.w.units.iter().any(|u| class_of(ctx.cfg, lane, u) == Some(Class::Own));
        if started >= limit && !held_rework {
            return Err(block(
                format!("max_new_units {limit} reached ({started} started)"),
                json!({ "started": started, "max_new_units": limit, "held_rework": held_rework }),
                format!("lanes.toml: lane '{}' max_new_units", lane.name),
            ));
        }
    }
    Ok(())
}

fn gate_global_cap(ctx: &Ctx<'_>) -> GateOutcome {
    let g = &ctx.cfg.policy.global;
    if is_work_kind_lane(ctx.cfg, ctx.lane) {
        let max = admission::fix_ceiling(ctx.cfg) as usize;
        let total = count_work(ctx);
        if total >= max {
            let (what, key) = if ctx.cfg.policy.admission.enabled && ctx.cfg.policy.admission.ceiling > 0 {
                ("admission safety ceiling", "policy.toml [admission] ceiling")
            } else if ctx.cfg.policy.admission.enabled {
                ("safety ceiling max_concurrent", "policy.toml [global] max_concurrent (or [admission] ceiling)")
            } else {
                ("global max_concurrent", "policy.toml [global] max_concurrent")
            };
            return Err(block(
                format!("{what} {max} reached: {total} fix sessions running"),
                json!({ "max_concurrent": max, "fix_running": total }),
                key,
            ));
        }
        let mut unmet = 0usize;
        let mut first: Option<LaneKind> = None;
        let mut reserved = Map::new();
        // Single-queue mode (D-88) has no lane kinds to reserve slots for.
        let reserves = if crate::queue::single(ctx.cfg) { None } else { Some(&g.reserved) };
        for (key, &reserve) in reserves.into_iter().flatten() {
            let Ok(kind) = LaneKind::from_str(key) else {
                continue;
            };
            if kind == ctx.lane.kind {
                continue;
            }
            let running_k = work_of_kind(ctx, kind);
            let short = (reserve as usize).saturating_sub(running_k);
            unmet += short;
            if short > 0 && first.is_none() {
                first = Some(kind);
            }
            reserved.insert(kind.as_str().to_string(), json!({ "reserve": reserve, "running": running_k }));
        }
        let available = max as i64 - total as i64 - unmet as i64;
        if available <= 0 {
            let who = first.map_or("other lane kinds", |k| k.as_str());
            return Err(block(
                format!("slots reserved for {who}: {total} of {max} fix slots in use, {unmet} held back"),
                json!({
                    "max_concurrent": max,
                    "fix_running": total,
                    "unmet_reserve": unmet,
                    "available": available,
                    "reserved": Value::Object(reserved),
                }),
                "policy.toml [global] reserved",
            ));
        }
    } else if is_review_kind_lane(ctx.cfg, ctx.lane) {
        let max = g.max_reviews as usize;
        let running = count_review(ctx);
        if running >= max {
            return Err(block(
                format!("global max_reviews {max} reached: {running} reviews running"),
                json!({ "max_reviews": max, "review_running": running }),
                "policy.toml [global] max_reviews",
            ));
        }
    }
    // TODO(D-27 item 12): lanes of other kinds (scan, decide, integrate, ...) are capped by
    // `[global] max_by_kind` once that key exists. Until then they are unlimited.
    Ok(())
}

fn gate_review_backlog(ctx: &Ctx<'_>) -> GateOutcome {
    if !is_work_kind_lane(ctx.cfg, ctx.lane) {
        return Ok(());
    }
    let backlog = u32::try_from(ctx.w.units.iter().filter(|u| waiting_at_kind(ctx.cfg, u, RoleKind::Review)).count())
        .unwrap_or(u32::MAX);
    let factor = fixer_factor(backlog, &ctx.cfg.quotas.autoscale);
    let max = admission::fix_ceiling(ctx.cfg);
    let cap = scale(max, factor);
    let running = count_work(ctx);
    if running >= cap as usize {
        return Err(block(
            format!("{backlog} reviews pending: fix starts capped at {cap}"),
            json!({
                "backlog": backlog,
                "factor": factor,
                "cap": cap,
                "max_concurrent": max,
                "fix_running": running,
            }),
            "quotas.toml [autoscale] backlog_slow / backlog_hold",
        ));
    }
    Ok(())
}

/// Admission verdicts for the lane: the account it would start on (as `choose_account` resolves
/// it, failover included), then every other account its sessions may run on.
///
/// A lane with an account of its own is judged on that account, as before. A lane without one is
/// judged on the account of the unit it would start (D-56). With no unit picked there is no single
/// account yet, so every account the lane's agents may run under is judged (conservative: a
/// refusal on any of them holds the lane).
fn account_verdicts(ctx: &Ctx<'_>) -> Vec<(String, Admit)> {
    let mut out: Vec<(String, Admit)> = Vec::new();
    // D-173: a lane with its own account is judged on the picked unit's account too, since a role
    // agent on another provider runs on that provider's account.
    let unit = picked_unit(ctx);
    let primary = lane_choice(ctx, unit);
    if let Some(choice) = &primary {
        out.push((choice.account.clone(), choice.admit.clone()));
    }
    let failover = ctx.cfg.failover_agents(ctx.lane);
    if ctx.lane.account.is_none() && unit.is_none() {
        // The agents of a failover role (D-177) are alternatives: one runs per start, so the lane is
        // held only when none of their accounts admits one. Judging all of them held the train
        // supervisor for 11 h on Claude limits while Terra on codex had room (2026-11-30).
        let mut alternatives: Vec<(String, Admit)> = Vec::new();
        for agent in ctx.cfg.lane_agents(ctx.lane) {
            let Some(account) = ctx.cfg.session_account(ctx.lane, Some(&agent)) else {
                continue;
            };
            if out.iter().any(|(a, _)| *a == account) || alternatives.iter().any(|(a, _)| *a == account) {
                continue;
            }
            let verdict = admit_session(ctx.cfg, &ctx.w.quota, &account, ctx.lane.urgent_only, ctx.w.now, lane_wall(ctx));
            if failover.contains(&agent) {
                alternatives.push((account, verdict));
            } else {
                out.push((account, verdict));
            }
        }
        // The first that admits a start, else the first (its refusal is the reason shown).
        let best = alternatives.iter().position(|(_, v)| v.is_ok()).unwrap_or(0);
        if !alternatives.is_empty() {
            out.push(alternatives.swap_remove(best));
        }
    }
    let primary_name = primary.as_ref().map(|c| c.primary.as_str());
    let models = side_models(ctx.cfg, ctx.lane, unit.and_then(|u| picked_agent(ctx.cfg, ctx.w, ctx.lane, u)).as_deref(), &failover);
    for account in side_accounts_of(ctx.cfg, ctx.lane, primary_name, models) {
        if out.iter().any(|(a, _)| *a == account) {
            continue;
        }
        let verdict = admit_session(ctx.cfg, &ctx.w.quota, &account, ctx.lane.urgent_only, ctx.w.now, lane_wall(ctx));
        out.push((account, verdict));
    }
    out
}

/// The hard wall of one session of the lane (D-131), else a full five hours.
fn lane_wall(ctx: &Ctx<'_>) -> Duration {
    ctx.cfg.lane_wall(ctx.lane).unwrap_or_else(kads_quota::protect::default_wall)
}

/// The account a session of the lane runs under for `unit` (D-56), with its source. The lane's own
/// account wins for a model its provider serves (D-173). Otherwise a unit's session runs as the
/// agent its role selects for the unit, and that agent's account (or its provider's default) is
/// the account. None: no account, or no unit to resolve it for.
fn lane_primary(ctx: &Ctx<'_>, unit: Option<&Unit>) -> Option<SessionAccount> {
    if ctx.lane.account.is_some() {
        let agent = unit.and_then(|u| picked_agent(ctx.cfg, ctx.w, ctx.lane, u));
        return ctx.cfg.resolve_session_account(ctx.lane, agent.as_deref());
    }
    let agent = picked_agent(ctx.cfg, ctx.w, ctx.lane, unit?);
    ctx.cfg.resolve_session_account(ctx.lane, agent.as_deref())
}

/// The agent a unit's session runs as on the lane, when the unit's step is a generic step: the
/// agent the role's selection picks for the unit (`kads_dispatch::select_agent`, the rule the job
/// uses at launch). None for a classic step, which runs the lane's own runner.
fn picked_agent(cfg: &ConfigSet, w: &World, lane: &Lane, unit: &Unit) -> Option<String> {
    if cfg.classic_default {
        return None;
    }
    let step = position(cfg, unit).0;
    let role = cfg.step(&step).and_then(|s| cfg.role(&s.role))?;
    if role.engine != "generic" {
        return None;
    }
    select_agent(cfg, role, unit, Some(lane), w)
}

/// The account a session of the lane starts on for `unit`, with the failover choice (D-02, D-130:
/// chosen afresh at every start). None when the lane has no account for the unit (no account at
/// all, or no unit to resolve it for).
fn lane_choice(ctx: &Ctx<'_>, unit: Option<&Unit>) -> Option<AccountChoice> {
    let primary = lane_primary(ctx, unit)?;
    Some(choose_account_session(ctx.cfg, &ctx.w.quota, &primary.account, ctx.lane.urgent_only, ctx.w.now, lane_wall(ctx)))
}

/// The note a refusal carries when the lane has no account of its own: which account was judged,
/// and where it came from (D-56). Empty for a lane with its own account, so their reasons are
/// unchanged.
fn account_source_note(ctx: &Ctx<'_>, account: &str) -> String {
    let own = ctx.lane.account.is_some();
    match lane_primary(ctx, picked_unit(ctx)).filter(|p| p.account == account && !(own && p.source == AccountSource::Lane)) {
        Some(p) => format!(" (account {account} from {})", p.source),
        None => String::new(),
    }
}

/// The accounts the lane's models run on, other than `primary`: the lane's own account when it is
/// on the model's provider, else the provider's default account. These are the accounts of the
/// subagents and workers a lane runs (D-02, D-54).
pub fn side_accounts(cfg: &ConfigSet, lane: &Lane, primary: Option<&str>) -> Vec<String> {
    side_accounts_of(cfg, lane, primary, cfg.lane_models(lane))
}

/// The models whose accounts a start of `lane` needs besides its primary one. A lane with its own
/// runner: the runner's. A lane that serves roles: when the start's agent is known, that agent's own
/// and its subagents' (the other agents of a ladder or failover list do not run beside it); with no
/// agent yet, every agent's except those of a failover role (judged as alternatives by the caller).
fn side_models(cfg: &ConfigSet, lane: &Lane, picked: Option<&str>, failover: &[String]) -> Vec<(String, String, Option<kads_core::model::Effort>)> {
    if lane.runner.is_some() {
        return cfg.lane_models(lane);
    }
    if let Some(agent) = picked {
        return cfg.agent_models(agent);
    }
    let agent_of = |side: &str| side.split(['/', ':']).next().unwrap_or(side).to_string();
    cfg.lane_models(lane).into_iter().filter(|(side, _, _)| !failover.contains(&agent_of(side))).collect()
}

fn side_accounts_of(
    cfg: &ConfigSet,
    lane: &Lane,
    primary: Option<&str>,
    models: Vec<(String, String, Option<kads_core::model::Effort>)>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, model, _) in models {
        let Some(provider) = cfg.model_provider(&model) else {
            continue;
        };
        let on_provider = lane
            .account
            .as_deref()
            .filter(|a| cfg.account(a).is_some_and(|acc| acc.provider == provider.name));
        let account = on_provider.map(str::to_string).or_else(|| provider.default_account.clone());
        if let Some(a) = account {
            if primary != Some(a.as_str()) && !out.contains(&a) {
                out.push(a);
            }
        }
    }
    out
}

/// A refusal caused by an account verdict. The verdict carries the time it lifts, if any.
fn verdict_block(reason: String, verdict: &Admit, evidence: Value, fix_hint: impl Into<String>) -> GateFail {
    Box::new(Block { reason, until: verdict.until(), evidence, fix_hint: fix_hint.into() })
}

fn gate_account_available(ctx: &Ctx<'_>) -> GateOutcome {
    for (account, verdict) in account_verdicts(ctx) {
        if matches!(verdict, Admit::Unknown | Admit::Disabled | Admit::Identity { .. } | Admit::Manual { .. }) {
            return Err(verdict_block(
                format!("{}{}", verdict_text(ctx, &account, &verdict), account_source_note(ctx, &account)),
                &verdict,
                json!({ "account": account, "admit": verdict }),
                format!("accounts.toml: account '{account}'"),
            ));
        }
    }
    Ok(())
}

/// D-131 / D-132: a protect or weekly-reserve verdict on an account the lane would start on, or on
/// the failover target its quota-blocked account would move to. `pick` says which verdicts the gate
/// owns.
fn protect_gate(ctx: &Ctx<'_>, pick: fn(&Admit) -> bool, hint: &str) -> GateOutcome {
    for (account, verdict) in account_verdicts(ctx) {
        if pick(&verdict) {
            return Err(verdict_block(
                format!("{}{}", verdict_text(ctx, &account, &verdict), account_source_note(ctx, &account)),
                &verdict,
                json!({ "account": account, "admit": verdict }),
                hint,
            ));
        }
    }
    // The lane's own account is quota-blocked and its failover target refuses under this gate: the
    // lane waits for whichever lifts first, and the reason names both.
    let unit = picked_unit(ctx);
    let Some(choice) = lane_choice(ctx, unit).filter(|c| !c.via_failover && !c.primary_admit.is_ok()) else {
        return Ok(());
    };
    let Some((target, verdict)) = choice.failover_refusals.iter().find(|(_, v)| pick(v)) else {
        return Ok(());
    };
    let until = match (choice.primary_admit.until(), verdict.until()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        _ => None,
    };
    Err(Box::new(Block {
        reason: format!(
            "{}; failover to {target} refused: {}",
            verdict_text(ctx, &choice.primary, &choice.primary_admit),
            verdict_text(ctx, target, verdict)
        ),
        until,
        evidence: json!({ "account": choice.primary, "admit": choice.primary_admit, "failover": target, "failover_admit": verdict }),
        fix_hint: hint.to_string(),
    }))
}

fn gate_account_protect(ctx: &Ctx<'_>) -> GateOutcome {
    protect_gate(ctx, |v| matches!(v, Admit::Protected { .. }), "accounts.toml [[account.protect]]")
}

fn gate_weekly_reserve(ctx: &Ctx<'_>) -> GateOutcome {
    protect_gate(ctx, |v| matches!(v, Admit::WeeklyReserve { .. }), "accounts.toml [account.weekly_reserve]")
}

fn gate_account_brake(ctx: &Ctx<'_>) -> GateOutcome {
    for (account, verdict) in account_verdicts(ctx) {
        if matches!(verdict, Admit::Brake { .. }) {
            return Err(verdict_block(
                format!("{}{}", verdict_text(ctx, &account, &verdict), account_source_note(ctx, &account)),
                &verdict,
                json!({ "account": account, "admit": verdict, "urgent": ctx.lane.urgent_only }),
                "accounts.toml brake_five_hour_pct / quotas.toml [[window]] brake_pct",
            ));
        }
    }
    Ok(())
}

fn gate_quota_window(ctx: &Ctx<'_>) -> GateOutcome {
    for (account, verdict) in account_verdicts(ctx) {
        if matches!(verdict, Admit::Limit { .. } | Admit::Stale { .. } | Admit::Infra { .. } | Admit::Reserve { .. }) {
            let hint = quota_hint(&account, &verdict);
            return Err(verdict_block(
                format!("{}{}", verdict_text(ctx, &account, &verdict), account_source_note(ctx, &account)),
                &verdict,
                json!({ "account": account, "admit": verdict }),
                hint,
            ));
        }
    }
    Ok(())
}

/// The pace kind a lane's pick is paced as (D-54): "fix" for a work-kind lane, "review" for a
/// review-kind lane, "scan" for a lane that serves a scan role. None: not paced.
fn pace_kind(cfg: &ConfigSet, lane: &Lane) -> Option<&'static str> {
    if is_work_kind_lane(cfg, lane) {
        return Some("fix");
    }
    if is_review_kind_lane(cfg, lane) {
        return Some("review");
    }
    let scan = cfg.lane_roles(lane).iter().any(|r| cfg.role(r).is_some_and(|role| role.kind == RoleKind::Scan));
    scan.then_some("scan")
}

/// Running plus planned sessions of one paced kind ("fix" or "review") on one account.
fn paced_running(ctx: &Ctx<'_>, account: &str, kind: &str) -> usize {
    let counts = |lane: &str, role: LaneRole| match kind {
        "fix" => counts_as_work(ctx.cfg, lane, role),
        _ => counts_as_review(ctx.cfg, lane, role),
    };
    let running = ctx.w.running.iter().filter(|s| s.account.as_deref() == Some(account) && counts(&s.lane, s.role));
    let planned = ctx.tick.starts.iter().filter(|s| s.account.as_deref() == Some(account) && counts(&s.lane, s.role));
    running.count() + planned.count()
}

/// The weekly pace of the account the unit would start on (D-54, `[[pace]]`, the Python Luna
/// pacing). A scan start is refused while scoping is paused. A fix or review start is refused once
/// the running sessions of its kind on that account reach the paced ceiling. The fix ceiling is
/// the global `max_concurrent` less the fix sessions on other accounts (the slots this account
/// could still use); the review ceiling is `max_reviews`. No enabled pace for the account, no
/// pick, or an unpaced kind passes, so a config without `[[pace]]` changes nothing.
fn gate_pace(ctx: &Ctx<'_>) -> GateOutcome {
    let Outcome::Pick { unit, .. } = &ctx.sel.outcome else {
        return Ok(());
    };
    let Some(kind) = pace_kind(ctx.cfg, ctx.lane) else {
        return Ok(());
    };
    let picked = unit_by_id(ctx.w, unit);
    let Some(account) = lane_choice(ctx, picked).map(|c| c.account) else {
        return Ok(());
    };
    let Some(setting) = ctx.cfg.policy.pace.iter().find(|p| p.enabled && p.account == account) else {
        return Ok(());
    };
    if setting.unpaced.iter().any(|k| k == kind) {
        return Ok(());
    }
    let stale = PaceParams::from_cfg(setting).stale;
    let now = ctx.w.now;
    let stored = ctx.w.quota.paces.get(&account);
    let Some(live) = pace::live(stored, now, stale) else {
        return Ok(());
    };
    let detail = match (live.burn_pct_h, live.budget_pct_h) {
        (Some(burn), Some(budget)) if live.why == "steady" => {
            format!("burn {burn:.1}%/h, budget {budget:.1}%/h")
        }
        _ => live.why.clone(),
    };
    let level = live.level;
    let fix = format!("policy.toml [[pace]] account '{account}'");
    if kind == "scan" {
        if pace::scoping_allowed(stored, &setting.unpaced, now, stale) {
            return Ok(());
        }
        return Err(block(
            format!("pace {account} level {level}: scan sessions paused ({detail}){}", account_source_note(ctx, &account)),
            json!({ "account": account, "kind": kind, "level": level, "why": live.why, "burn_pct_h": live.burn_pct_h, "budget_pct_h": live.budget_pct_h }),
            fix,
        ));
    }
    let ceiling = match kind {
        "fix" => {
            let on_other_accounts = count_work(ctx).saturating_sub(paced_running(ctx, &account, "fix"));
            (ctx.cfg.policy.global.max_concurrent as usize).saturating_sub(on_other_accounts)
        }
        _ => ctx.cfg.policy.global.max_reviews as usize,
    };
    let limit = pace::cap(kind, u32::try_from(ceiling).unwrap_or(u32::MAX), stored, &setting.unpaced, now, stale);
    let running = paced_running(ctx, &account, kind);
    if running < limit as usize {
        return Ok(());
    }
    Err(block(
        format!(
            "pace {account} level {level}: {kind} sessions capped at {limit} ({detail}){}",
            account_source_note(ctx, &account)
        ),
        json!({
            "account": account,
            "kind": kind,
            "level": level,
            "cap": limit,
            "running": running,
            "why": live.why,
            "fix_factor": live.fix_factor,
            "qa_max": live.qa_max,
            "burn_pct_h": live.burn_pct_h,
            "budget_pct_h": live.budget_pct_h,
        }),
        fix,
    ))
}

/// An account verdict's explanation, plus the stale note (D-81, `on_stale = "use_last"`) when the
/// window's sample is stale and still decides the verdict.
fn verdict_text(ctx: &Ctx<'_>, account: &str, verdict: &Admit) -> String {
    let mut text = verdict.explain_with(account, &ctx.w.quota, ctx.w.now);
    let window = match verdict {
        Admit::Brake { window, .. } => Some(*window),
        Admit::Limit { window, .. } => *window,
        _ => None,
    };
    if let Some(note) = window.and_then(|w| stale_used_note(ctx.cfg, &ctx.w.quota, account, w, ctx.w.now)) {
        text.push_str(&format!(" \u{2014} {note}"));
    }
    text
}

fn quota_hint(account: &str, verdict: &Admit) -> String {
    match verdict {
        Admit::Stale { .. } => "quotas.toml [[window]] on_stale, or check probe".to_string(),
        Admit::Limit { until: Some(until), .. } => {
            format!("clears at {} or when a newer sample is below the limit", fmt_local(*until))
        }
        Admit::Limit { until: None, .. } => "clears when a newer sample is below the limit".to_string(),
        _ => match verdict.until() {
            Some(until) => format!("clears at {}", fmt_local(until)),
            None => format!("accounts.toml: account '{account}'"),
        },
    }
}

/// A rest on this lane alone (target `lane:<name>`, stream/rest): a failure local to the lane (its
/// jail, prompt, command line, tool config, a driver error) or an ambiguous refusal. Other lanes on
/// the same models are not held. The reason names the cause.
fn gate_lane_resting(ctx: &Ctx<'_>) -> GateOutcome {
    let now = ctx.w.now;
    let target = format!("lane:{}", ctx.lane.name);
    if let Some(rest) = ctx.w.rests.iter().find(|r| r.target == target && r.until > now) {
        return Err(block_until(
            format!("lane {} resting until {}: {}", ctx.lane.name, fmt_local(rest.until), rest.reason),
            rest.until,
            json!({ "target": rest.target, "until": rest.until, "rest_reason": rest.reason }),
            format!("rest clears at {}; fix the cause, then check it with kads lane test {}", fmt_local(rest.until), ctx.lane.name),
        ));
    }
    Ok(())
}

fn gate_provider_resting(ctx: &Ctx<'_>) -> GateOutcome {
    let now = ctx.w.now;
    for (_, model, _) in ctx.cfg.lane_models(ctx.lane) {
        let cfg_model = ctx.cfg.model(&model);
        if cfg_model.is_some_and(|m| m.retired) {
            return Err(block(
                format!("model {model} is retired"),
                json!({ "model": model, "retired": true }),
                format!("providers.toml: model '{model}' retired"),
            ));
        }
        let provider_target = cfg_model.map(|m| format!("provider:{}", m.provider));
        for rest in &ctx.w.rests {
            let hit = rest.target == model || provider_target.as_deref() == Some(rest.target.as_str());
            if hit && rest.until > now {
                return Err(block_until(
                    format!("{} resting until {}: {}", rest.target, fmt_local(rest.until), rest.reason),
                    rest.until,
                    json!({ "model": model, "target": rest.target, "until": rest.until, "rest_reason": rest.reason }),
                    format!("rest clears at {}", fmt_local(rest.until)),
                ));
            }
        }
    }
    Ok(())
}

/// Per-model session limits (`[[model]].slots` and `slots_by_kind`). Both count sessions that are
/// running (by the model each records) plus starts planned earlier this tick on a lane that runs
/// the model. `slots` is checked for every model of the lane. `slots_by_kind` is checked once a
/// unit is picked, against that unit's kind; a limit of 0 refuses that kind outright.
fn gate_model_slots(ctx: &Ctx<'_>) -> GateOutcome {
    let models = ctx.cfg.lane_models(ctx.lane);
    for (_, model, _) in &models {
        let Some(m) = ctx.cfg.model(model) else {
            continue;
        };
        if m.slots == 0 {
            continue;
        }
        let running = ctx.w.running.iter().filter(|s| &s.model == model).count();
        let planned = ctx.tick.starts.iter().filter(|s| s.models.contains(model)).count();
        let used = running + planned;
        if used >= m.slots as usize {
            return Err(block(
                format!("model {model} has {used} of {} slots in use", m.slots),
                json!({ "model": model, "slots": m.slots, "running": running, "planned": planned }),
                format!("providers.toml: model '{model}' slots"),
            ));
        }
    }
    let Outcome::Pick { unit, .. } = &ctx.sel.outcome else {
        return Ok(());
    };
    let Some(u) = unit_by_id(ctx.w, unit) else {
        return Ok(());
    };
    let kind = u.kind;
    let same_kind = |id: &str| unit_by_id(ctx.w, id).is_some_and(|other| other.kind == kind);
    for (_, model, _) in &models {
        let Some(limit) = ctx.cfg.model(model).and_then(|m| m.slots_by_kind.get(kind.as_str())) else {
            continue;
        };
        let running = ctx.w.running.iter().filter(|s| &s.model == model && same_kind(&s.unit)).count();
        let planned = ctx.tick.starts.iter().filter(|s| s.models.contains(model) && same_kind(&s.unit)).count();
        let used = running + planned;
        if used >= *limit as usize {
            return Err(block(
                format!("model {model} allows {limit} {kind} sessions (running {used})"),
                json!({
                    "model": model,
                    "kind": kind.as_str(),
                    "slots_by_kind": limit,
                    "running": running,
                    "planned": planned,
                    "unit": unit,
                }),
                format!("providers.toml: model '{model}' slots_by_kind"),
            ));
        }
    }
    Ok(())
}

fn gate_schedule_block(ctx: &Ctx<'_>) -> GateOutcome {
    let now = ctx.w.now;
    for (_, model, _) in ctx.cfg.lane_models(ctx.lane) {
        let Some(m) = ctx.cfg.model(&model) else {
            continue;
        };
        let lead = Duration::minutes(i64::from(m.lead_min));
        for b in &m.block {
            let window = TimeWindow::parse(&b.days, &b.from, &b.to, &b.tz).map_err(|e| {
                block(
                    format!("model {model} block window is invalid: {e}"),
                    json!({ "model": model }),
                    format!("providers.toml: model '{model}' block"),
                )
            })?;
            if let Some(end) = window.blocks(now, lead) {
                let why = if b.why.is_empty() { String::new() } else { format!(" ({})", b.why) };
                return Err(block_until(
                    format!("model {model} blocked {} {}-{} {}{why}", b.days, b.from, b.to, b.tz),
                    end,
                    json!({
                        "model": model,
                        "days": b.days,
                        "from": b.from,
                        "to": b.to,
                        "tz": b.tz,
                        "why": b.why,
                        "lead_min": m.lead_min,
                        "until": end,
                    }),
                    format!("providers.toml: model '{model}' block"),
                ));
            }
        }
    }
    Ok(())
}

fn gate_ram_floor(ctx: &Ctx<'_>) -> GateOutcome {
    // With admission on, `memory_budget` holds the floor with the running sessions' reserves (D-135).
    if ctx.cfg.policy.admission.enabled {
        return Ok(());
    }
    let res = &ctx.cfg.repo.resources;
    let gaming = ctx.w.resources.gaming;
    let floor = if gaming { res.ram_floor_gaming_gb } else { res.ram_floor_gb };
    let hint = "repo.toml [resources] ram_floor_gb, lanes.toml needs.ram_gb";
    let Some(avail) = ctx.w.resources.ram_avail_gb else {
        return Err(block(
            "cannot read available RAM (fails closed)",
            json!({ "ram_avail_gb": null, "floor_gb": floor, "gaming": gaming }),
            hint,
        ));
    };
    let planned = ctx.tick.planned_ram_gb;
    let need = ctx.lane.needs.ram_gb;
    let free = avail - floor - planned;
    if free < need {
        let mode = if gaming { " (gaming floor)" } else { "" };
        return Err(block(
            format!(
                "RAM: {avail:.1} GB available - {floor:.1} GB floor{mode} - {planned:.1} GB planned this tick leaves {free:.1} GB, lane needs {need:.1} GB"
            ),
            json!({ "ram_avail_gb": avail, "floor_gb": floor, "planned_ram_gb": planned, "needs_ram_gb": need, "gaming": gaming }),
            hint,
        ));
    }
    Ok(())
}

fn gate_disk_floor(ctx: &Ctx<'_>) -> GateOutcome {
    // With admission on, `disk_budget` holds the floor with every session's disk reserve (D-135).
    if ctx.cfg.policy.admission.enabled {
        return Ok(());
    }
    let floor = ctx.cfg.repo.resources.disk_floor_gb;
    let need = ctx.lane.needs.disk_gb;
    if floor == 0.0 && need == 0.0 {
        return Ok(());
    }
    let hint = "repo.toml [resources] disk_floor_gb, lanes.toml needs.disk_gb";
    let Some(free) = ctx.w.resources.disk_free_gb else {
        return Err(block(
            "cannot read free disk space (fails closed)",
            json!({ "disk_free_gb": null, "floor_gb": floor }),
            hint,
        ));
    };
    let spare = free - floor;
    if spare < need {
        return Err(block(
            format!("disk: {free:.1} GB free - {floor:.1} GB floor leaves {spare:.1} GB, lane needs {need:.1} GB"),
            json!({ "disk_free_gb": free, "floor_gb": floor, "needs_disk_gb": need }),
            hint,
        ));
    }
    Ok(())
}

/// D-163: on btrfs, metadata headroom or unallocated space below its `[resources]` floor stops every
/// new start (statvfs can show tens of GB free while metadata cannot grow). Not btrfs, or sysfs
/// unreadable: passes (`disk_floor` / `disk_budget` still hold).
fn gate_btrfs_floor(ctx: &Ctx<'_>) -> GateOutcome {
    let Some(space) = &ctx.w.resources.btrfs else { return Ok(()) };
    let res = &ctx.cfg.repo.resources;
    let Some(reason) = kads_quota::resources::btrfs::floor_reason(space, res) else { return Ok(()) };
    Err(block(
        reason,
        json!({
            "btrfs_mount": space.mount,
            "unallocated_gb": space.unallocated_gb(),
            "metadata_headroom_gb": space.metadata_headroom_gb(),
            "data_free_gb": space.data_free_gb(),
            "metadata_floor_gb": res.btrfs_metadata_floor_gb,
            "unallocated_floor_gb": res.btrfs_unallocated_floor_gb,
        }),
        format!(
            "{} (gives unallocated space back); repo.toml [resources] btrfs_metadata_floor_gb, btrfs_unallocated_floor_gb",
            kads_quota::resources::btrfs::balance_hint(&space.mount)
        ),
    ))
}

/// The providers a lane's sessions start on: those of its runner models (solo, or both sides of a
/// pairing; an agent lane's agents and subagents), each once.
fn lane_providers(cfg: &ConfigSet, lane: &Lane) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, model, _) in cfg.lane_models(lane) {
        if let Some(m) = cfg.model(&model) {
            if !out.contains(&m.provider) {
                out.push(m.provider.clone());
            }
        }
    }
    out
}

/// The last session start on `provider` the world and this tick know of: (when, lane, unit). The
/// sources are the starts planned earlier this tick (at `now`: the same-tick burst), the running and
/// in-flight sessions, the session rows of the last hour, and each lane's `last_dispatch` (written in
/// the dispatch tick, before the session row exists), so a restart does not reset it.
fn last_provider_start(ctx: &Ctx<'_>, provider: &str) -> Option<(DateTime<Utc>, String, String)> {
    let cfg = ctx.cfg;
    let w = ctx.w;
    let on = |model: &str| cfg.model(model).is_some_and(|m| m.provider == provider);
    let mut best: Option<(DateTime<Utc>, String, String)> = None;
    let mut take = |at: DateTime<Utc>, lane: &str, unit: &str| {
        if best.as_ref().is_none_or(|(t, _, _)| at > *t) {
            best = Some((at, lane.to_string(), unit.to_string()));
        }
    };
    for s in ctx.tick.starts.iter().filter(|s| s.models.iter().any(|m| on(m))) {
        take(w.now, &s.lane, &s.unit);
    }
    for s in w.running.iter().filter(|s| on(&s.model)) {
        take(s.started, &s.lane, &s.unit);
    }
    for s in w.recent_starts.iter().filter(|s| on(&s.model)) {
        take(s.started, &s.lane, &s.unit);
    }
    for (lane, (last, _)) in &w.lane_runtime {
        let Some(at) = last else { continue };
        if now_minus_lookback(w) > *at {
            continue;
        }
        let Some(l) = cfg.lanes.lane.iter().find(|l| &l.name == lane) else { continue };
        if lane_providers(cfg, l).iter().any(|p| p == provider) {
            take(*at, lane, "");
        }
    }
    best
}

fn now_minus_lookback(w: &World) -> DateTime<Utc> {
    w.now - Duration::seconds(crate::world::START_LOOKBACK_S)
}

/// `start_gap` (D-154): two sessions on the same provider never start within the provider's gap
/// (`[[provider]].start_gap_s`, else `[global].provider_start_gap_s`; 0 is off). A burst of starts
/// on one provider (four reviews in one tick) drew 429s and hours of rest. A wait, not a fault: no
/// rest, no failure, and it clears by itself at the `until` it names.
fn gate_start_gap(ctx: &Ctx<'_>) -> GateOutcome {
    for provider in lane_providers(ctx.cfg, ctx.lane) {
        let (gap, key) = ctx.cfg.provider_start_gap(&provider);
        if gap == 0 {
            continue;
        }
        let Some((at, lane, unit)) = last_provider_start(ctx, &provider) else { continue };
        let gap_d = Duration::seconds(gap as i64);
        let ago = (ctx.w.now - at).max(Duration::zero());
        if ago >= gap_d {
            continue;
        }
        let left = gap_d - ago;
        let what = if unit.is_empty() { format!("a session on lane {lane}") } else { format!("{unit} (lane {lane})") };
        return Err(block_until(
            format!(
                "provider {provider} started {what} {}s ago; next start allowed in {}s ({key})",
                ago.num_seconds(),
                (left.num_milliseconds() + 999) / 1000
            ),
            at + gap_d,
            json!({
                "provider": provider,
                "gap_s": gap,
                "last_start": at,
                "last_lane": lane,
                "last_unit": unit,
                "ago_s": ago.num_seconds(),
            }),
            key,
        ));
    }
    Ok(())
}

/// The unit the selection picked, if any.
fn picked_unit<'a>(ctx: &Ctx<'a>) -> Option<&'a Unit> {
    match &ctx.sel.outcome {
        Outcome::Pick { unit, .. } => unit_by_id(ctx.w, unit),
        _ => None,
    }
}

fn unit_by_id<'a>(w: &'a World, id: &str) -> Option<&'a Unit> {
    w.units.iter().find(|u| u.id == id)
}

fn gate_queue_has_work(ctx: &Ctx<'_>) -> GateOutcome {
    if !matches!(ctx.sel.outcome, Outcome::NoWork) {
        return Ok(());
    }
    let f = &ctx.sel.funnel;
    let lane = &ctx.lane.name;
    let policy_note = policy_removals(f);
    if is_review_kind_lane(ctx.cfg, ctx.lane) {
        let mut family_note =
            if f.same_family > 0 { format!(", {} excluded: fixed by this lane's model family (D-107)", f.same_family) } else { String::new() };
        if f.fixer_not_listed > 0 {
            let fixers: Vec<&str> = f.unlisted_fixers.iter().map(String::as_str).collect();
            family_note.push_str(&format!(", {} excluded: fixer {} not in review_fixers (D-169)", f.fixer_not_listed, fixers.join(", ")));
        }
        if f.routed_away > 0 {
            let to: Vec<&str> = f.routed_to.iter().map(String::as_str).collect();
            family_note.push_str(&format!(", {} left to routed reviewer {} (D-169)", f.routed_away, to.join(", ")));
        }
        if f.spot_check_other > 0 {
            let by: Vec<&str> = f.spot_check_by.iter().map(String::as_str).collect();
            family_note.push_str(&format!(", {} awaiting spot check by {} (D-170)", f.spot_check_other, by.join(", ")));
        }
        if f.agent_account_refused > 0 {
            let accts: Vec<&str> = f.refused_accounts.iter().map(String::as_str).collect();
            family_note.push_str(&format!(", {} passed over: their agent's account {} is refused (D-173)", f.agent_account_refused, accts.join(", ")));
        }
        return Err(block(
            format!(
                "review queue has {} units awaiting review, {} match kind {}{family_note}{policy_note}",
                f.ready, f.kind_ok, ctx.lane.kind
            ),
            json!({
                "ready": f.ready,
                "kind_ok": f.kind_ok,
                "same_family": f.same_family,
                "fixer_not_listed": f.fixer_not_listed,
                "routed_away": f.routed_away,
                "routed_to": f.routed_to,
                "spot_check_other": f.spot_check_other,
                "agent_account_refused": f.agent_account_refused,
                "filtered_by_policy": f.filtered_by_policy,
                "claimed": f.claimed,
            }),
            format!("lanes.toml: lane '{lane}' kind"),
        ));
    }
    let mut band_note = if f.other_band > 0 { format!(", other band {}", f.other_band) } else { String::new() };
    if f.below_floor > 0 {
        let strength = ctx.cfg.lane_strength(ctx.lane).map_or_else(|| "unknown".to_string(), crate::strength::score);
        band_note.push_str(&format!(", promoted past this lane's strength {strength}: {}", f.below_floor));
    }
    if f.not_next_rung > 0 {
        band_note.push_str(&format!(", promoted and waiting for a lower rung (D-148): {}", f.not_next_rung));
    }
    Err(block(
        format!(
            "queue has {} ready units, {} match tiers [{}] (kind ok {}, tier {}, urgent {}, pct {}, deps blocked {}, packet not ready {}, held by other lanes {}, filtered by policy {}{band_note}){policy_note}",
            f.ready,
            f.tier_ok,
            f.tiers,
            f.kind_ok,
            f.tier_ok,
            f.urgent_ok,
            f.pct_ok,
            f.deps_blocked,
            f.packet_not_ready,
            f.held_by_other_lanes,
            f.filtered_by_policy,
        ),
        json!({
            "ready": f.ready,
            "kind_ok": f.kind_ok,
            "tier_ok": f.tier_ok,
            "urgent_ok": f.urgent_ok,
            "pct_ok": f.pct_ok,
            "deps_blocked": f.deps_blocked,
            "packet_not_ready": f.packet_not_ready,
            "held_by_other_lanes": f.held_by_other_lanes,
            "filtered_by_policy": f.filtered_by_policy,
            "other_band": f.other_band,
            "below_floor": f.below_floor,
            "not_next_rung": f.not_next_rung,
            "claimed": f.claimed,
        }),
        format!("lanes.toml: lane '{lane}' tiers, kind, urgent_only or max_pct"),
    ))
}

/// " (removed by prefer policy 'x')" when a prefer policy took candidates; empty otherwise.
fn policy_removals(f: &Funnel) -> String {
    if f.filtered_policies.is_empty() {
        return String::new();
    }
    let names: Vec<String> = f.filtered_policies.iter().map(|n| format!("'{n}'")).collect();
    format!(" (removed by prefer policy {})", names.join(", "))
}

fn gate_claim_conflict(ctx: &Ctx<'_>) -> GateOutcome {
    if let Outcome::Claimed { candidates, by, aliases } = &ctx.sel.outcome {
        let mut parts = Vec::new();
        if !by.is_empty() {
            parts.push(format!("this tick by {}", by.join(", ")));
        }
        if !aliases.is_empty() {
            parts.push(format!("through its alias {}, running", aliases.join(", ")));
        }
        let mut evidence = json!({ "candidates": candidates, "claimed_by": by });
        if !aliases.is_empty() {
            evidence["alias_holders"] = json!(aliases);
        }
        return Err(block(
            format!("all {candidates} candidates already claimed {}", parts.join(" and ")),
            evidence,
            format!(
                "lanes.toml: lane '{}' kind or tiers (units go to the first lane in config order)",
                ctx.lane.name
            ),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Occupancy and counts
// ---------------------------------------------------------------------------------------------

/// Sessions on `lane` (including starts planned this tick), with their start times.
fn running_for(w: &World, tick: &Tick, lane: &str) -> Vec<(String, DateTime<Utc>)> {
    let sessions = w.running.iter().filter(|s| s.lane == lane).map(|s| (s.unit.clone(), s.started));
    let planned = tick.starts.iter().filter(|s| s.lane == lane).map(|s| (s.unit.clone(), w.now));
    sessions.chain(planned).collect()
}

/// Units held by `lane` through review and rework, with the time they entered that position.
fn review_for(cfg: &ConfigSet, w: &World, lane: &Lane) -> Vec<(String, DateTime<Utc>)> {
    w.units
        .iter()
        .filter(|u| held_in_review_like(cfg, lane, u))
        .map(|u| (u.id.clone(), u.status_since))
        .collect()
}

/// Slots a lane occupies: its running sessions, plus its review holds when it holds the slot
/// in review.
fn occupancy(cfg: &ConfigSet, w: &World, tick: &Tick, lane: &Lane) -> usize {
    let running = running_for(w, tick, &lane.name).len();
    let review = if lane.holds_slot_in_review { review_for(cfg, w, lane).len() } else { 0 };
    running + review
}

/// Running plus planned sessions for which `counts` holds, across all lanes.
fn count_sessions(ctx: &Ctx<'_>, counts: impl Fn(&str, LaneRole) -> bool) -> usize {
    ctx.w.running.iter().filter(|s| counts(&s.lane, s.role)).count()
        + ctx.tick.starts.iter().filter(|s| counts(&s.lane, s.role)).count()
}

/// Running plus planned sessions of work-kind lanes (the `max_concurrent` count).
fn count_work(ctx: &Ctx<'_>) -> usize {
    count_sessions(ctx, |lane, role| counts_as_work(ctx.cfg, lane, role))
}

/// Running plus planned sessions of review-kind lanes (the `max_reviews` count).
fn count_review(ctx: &Ctx<'_>) -> usize {
    count_sessions(ctx, |lane, role| counts_as_review(ctx.cfg, lane, role))
}

/// Running plus planned work sessions whose lane has the given kind.
fn work_of_kind(ctx: &Ctx<'_>, kind: LaneKind) -> usize {
    count_sessions(ctx, |lane, role| {
        counts_as_work(ctx.cfg, lane, role) && ctx.cfg.lane(lane).is_some_and(|l| l.kind == kind)
    })
}

// ---------------------------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------------------------

fn tier_list(lane: &Lane) -> String {
    if lane.tiers.is_empty() {
        "any".to_string()
    } else {
        lane.tiers.join(", ")
    }
}

/// The lane that holds a unit: `unit.lane`, when that lane exists and is enabled (D-78). A lane that
/// was removed or switched off holds nothing: its waiting units are free for the lanes that are on,
/// so disabling a lane never strands the work it had.
pub fn holder<'a>(cfg: &ConfigSet, u: &'a Unit) -> Option<&'a str> {
    u.lane.as_deref().filter(|l| cfg.lane(l).is_some_and(|lane| lane.enabled))
}

/// A unit held by another lane (see [`holder`]).
fn held_by_other_lane(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    holder(cfg, u).is_some_and(|l| l != lane.name.as_str())
}

/// Whether the unit is a fix-style candidate for the lane: waiting at a step the lane serves, and
/// not at a review-kind step.
fn fix_candidate(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    waiting_at_served_step(cfg, lane, u) && !waiting_at_kind(cfg, u, RoleKind::Review)
}

/// The candidate class of a fix-style unit. Class A (`Own`) is a unit this lane holds. A unit held
/// by no lane is queued, or unowned when it is a rework or retry; a precheck unit with no holder is
/// not a candidate. A rework or retry whose lane no longer exists is unowned; any other unit with a
/// missing lane is not a candidate. `None` when the unit is not a candidate at all.
///
/// The status names decide only the class label, because a step and state cannot tell a fresh
/// unit from a returned one. A unit at a non-classic step with no holder is queued.
fn class_of(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> Option<Class> {
    if !fix_candidate(cfg, lane, u) {
        return None;
    }
    // A lane name that holds nothing (removed or disabled, D-78) counts as no holder.
    let held_by = if u.lane.as_deref() == Some(lane.name.as_str()) { u.lane.as_deref() } else { holder(cfg, u) };
    match held_by {
        Some(l) if l == lane.name.as_str() => Some(Class::Own),
        Some(_) => matches!(u.status, UnitStatus::Rework | UnitStatus::Retry).then_some(Class::Unowned),
        None => match u.status {
            UnitStatus::Rework | UnitStatus::Retry => Some(Class::Unowned),
            UnitStatus::Precheck => None,
            _ => Some(Class::Queued),
        },
    }
}

/// A dependency is met when the unit is Integrated, or when it was split and every child is
/// Integrated (`data["split_into"]`).
fn dep_satisfied(index: &Index<'_>, id: &str) -> bool {
    let Some(dep) = index.get(id) else {
        return false;
    };
    if dep.status == UnitStatus::Integrated {
        return true;
    }
    match dep.data.get("split_into").and_then(Value::as_array) {
        Some(parts) if !parts.is_empty() => parts.iter().all(|p| {
            p.as_str()
                .and_then(|c| index.get(c))
                .is_some_and(|child| child.status == UnitStatus::Integrated)
        }),
        _ => false,
    }
}

/// Whether an `any_tier` lane (D-49) takes this unit past its tier list: the lane sets `any_tier`,
/// and the unit's tier is in the `[any_tier]` set, or the unit has no tier at all (D-72: a unit
/// submitted by hand carries no tier, and a lane that takes every tier takes it too). The kind
/// check is the caller's.
pub fn any_tier_takes(cfg: &ConfigSet, lane: &Lane, u: &Unit) -> bool {
    lane.any_tier && takes_past_tiers(lane, &cfg.any_tier_set(), u)
}

/// `any_tier_takes` with the `[any_tier]` set already computed (the selection reads it per unit).
fn takes_past_tiers(lane: &Lane, any_set: &[String], u: &Unit) -> bool {
    lane.any_tier && u.tier.as_deref().is_none_or(|t| any_set.iter().any(|x| x == t))
}

/// Whether a lane's tier list admits a unit with this tier (D-17). An empty list admits any unit.
/// A unit with a tier must be listed. A unit with no tier passes only when the lane sets `max_pct`
/// or `urgent_only`, the filters that take untouched units by difficulty (the Python bug lanes).
pub(crate) fn tier_admits(lane: &Lane, tier: Option<&str>) -> bool {
    if lane.tiers.is_empty() {
        return true;
    }
    match tier {
        Some(t) => lane.tiers.iter().any(|x| x == t),
        None => lane.max_pct.is_some() || lane.urgent_only,
    }
}

fn pct_of(u: &Unit) -> f64 {
    u.pct.unwrap_or(0.5)
}

/// Plan the lane's pick over the units it may take: fix-style units first, then review-style units.
/// A lane that serves both kinds gets the fix-style pick when there is one.
fn select(cfg: &ConfigSet, w: &World, index: &Index<'_>, lane: &Lane, tick: &Tick) -> Selection {
    let fix = select_fix(cfg, w, index, lane, tick);
    let review = select_review(cfg, w, lane, tick);
    merge_selections(fix, review)
}

fn merge_selections(fix: Selection, review: Selection) -> Selection {
    let Selection { outcome: fix_outcome, mut funnel } = fix;
    let Selection { outcome: review_outcome, funnel: review_funnel } = review;
    funnel.absorb(review_funnel);
    let outcome = match (fix_outcome, review_outcome) {
        (pick @ Outcome::Pick { .. }, _) | (_, pick @ Outcome::Pick { .. }) => pick,
        (
            Outcome::Claimed { candidates: a, mut by, mut aliases },
            Outcome::Claimed { candidates: b, by: more, aliases: more_aliases },
        ) => {
            by.extend(more);
            by.sort();
            by.dedup();
            aliases.extend(more_aliases);
            aliases.sort();
            aliases.dedup();
            Outcome::Claimed { candidates: a + b, by, aliases }
        }
        (claimed @ Outcome::Claimed { .. }, _) | (_, claimed @ Outcome::Claimed { .. }) => claimed,
        _ => Outcome::NoWork,
    };
    Selection { outcome, funnel }
}

/// D-148: whether `lane` is on the unit's next rung. A unit with no floor, and a unit the lane
/// already holds (its own rework after it took the promotion), always is. The caller has checked
/// the floor itself ([`crate::strength::floor_admits`]).
fn on_next_rung(cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit, rungs: &RungCache) -> bool {
    let Some(floor) = u.min_strength else {
        return true;
    };
    if u.lane.as_deref() == Some(lane.name.as_str()) {
        return true;
    }
    if let Some(names) = rungs.borrow().get(&u.id) {
        return names.as_ref().is_some_and(|n| n.contains(&lane.name));
    }
    let names = crate::strength::next_rung(cfg, u, floor, |l| lane_unavailable(cfg, w, l, u))
        .map(|r| r.lanes.iter().map(|l| l.name.clone()).collect::<Vec<_>>());
    let admits = names.as_ref().is_some_and(|n| n.contains(&lane.name));
    rungs.borrow_mut().insert(u.id.clone(), names);
    admits
}

/// D-148: why `lane` cannot take `u` for a while, for the rung rule; None when it could (full,
/// busy, short of memory or resting still count as available: the unit waits for them). Unavailable:
/// the lane's `when` is false (or does not parse), or an account a session of it would run on
/// for `u` (its own or the unit's agent's, after failover; its subagents' accounts) is refused for
/// any reason other than a transient rate limit.
pub fn lane_unavailable(cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> Option<String> {
    if !lane.when.trim().is_empty() {
        let eval = EvalCtx { cfg, world: w, lane: Some(lane), unit: None, depth: 0, facts: None };
        match Expr::parse(&lane.when) {
            Ok(expr) if expr.eval_bool(&eval) => {}
            Ok(_) => return Some(format!("outside its when ({})", lane.when)),
            Err(e) => return Some(format!("its when does not parse ({e})")),
        }
    }
    let wall = cfg.lane_wall(lane).unwrap_or_else(kads_quota::protect::default_wall);
    let blocked = |a: &Admit| !a.is_ok() && !matches!(a, Admit::Limit { window: None, reason, .. } if kads_quota::rate_limit::is_transient(reason));
    // D-173: the unit's agent decides, also for a lane with its own account (same provider: the lane's).
    let agent = picked_agent(cfg, w, lane, u);
    let primary = cfg.resolve_session_account(lane, agent.as_deref());
    let mut judged: Vec<String> = Vec::new();
    if let Some(p) = primary {
        let choice = choose_account_session(cfg, &w.quota, &p.account, lane.urgent_only, w.now, wall);
        if blocked(&choice.admit) {
            return Some(choice.admit.explain_with(&choice.account, &w.quota, w.now));
        }
        judged.push(choice.primary);
        judged.push(choice.account);
    }
    let models = side_models(cfg, lane, agent.as_deref(), &cfg.failover_agents(lane));
    for account in side_accounts_of(cfg, lane, judged.first().map(String::as_str), models) {
        if judged.contains(&account) {
            continue;
        }
        let verdict = admit_session(cfg, &w.quota, &account, lane.urgent_only, w.now, wall);
        if blocked(&verdict) {
            return Some(verdict.explain_with(&account, &w.quota, w.now));
        }
    }
    None
}

/// The fix-style candidates a lane may take, before claims: each with its class, and the funnel
/// counts up to the policy filters.
fn fix_survivors<'a>(
    cfg: &ConfigSet,
    w: &'a World,
    index: &Index<'_>,
    lane: &Lane,
    takeover: &[bool],
    rungs: &RungCache,
) -> (Vec<(Class, &'a Unit)>, Funnel) {
    let mut f = Funnel { tiers: tier_list(lane), ..Funnel::default() };
    let mut survivors: Vec<(Class, &Unit)> = Vec::new();
    let prefers = applying_policies(cfg, w, lane, "prefer");
    let any_set = if lane.any_tier { cfg.any_tier_set() } else { Vec::new() };
    // The lane's part of `unit_hold`, worked out at the first unit that reaches it (D-105).
    let holds = std::cell::OnceCell::new();
    for u in &w.units {
        if !fix_candidate(cfg, lane, u) {
            continue;
        }
        if held_by_other_lane(cfg, lane, u) {
            f.held_by_other_lanes += 1;
            continue;
        }
        let Some(class) = class_of(cfg, lane, u) else {
            continue;
        };
        f.ready += 1;
        if !crate::queue::lane_takes_kind(cfg, lane, u) {
            continue;
        }
        f.kind_ok += 1;
        // D-106: a promoted unit goes only to a strictly stronger lane. Before the tier, any_tier
        // and band filters, so none of them (lending and takeover included) can take it past this.
        if !crate::strength::floor_admits(cfg, lane, u) {
            f.below_floor += 1;
            continue;
        }
        // D-148: and only to the next rung above the floor.
        if !on_next_rung(cfg, w, lane, u, rungs) {
            f.not_next_rung += 1;
            continue;
        }
        let single = crate::queue::single(cfg);
        // Single-queue mode (D-88): a unit with no tier has no difficulty to refuse it by.
        let untiered_ok = single && u.tier.is_none();
        if class != Class::Own && !untiered_ok && !tier_admits(lane, u.tier.as_deref()) && !takes_past_tiers(lane, &any_set, u) {
            continue;
        }
        // A promoted unit's floor picks its lanes (checked above); its band would hold it to the
        // band it failed in, so the band filter does not apply to it (D-106).
        if class != Class::Own && u.min_strength.is_none() && !band_takes(cfg, lane, u, takeover) {
            f.other_band += 1;
            continue;
        }
        f.tier_ok += 1;
        if !single && lane.urgent_only && !u.urgent {
            continue;
        }
        f.urgent_ok += 1;
        if !single && lane.max_pct.is_some_and(|m| pct_of(u) > m) {
            continue;
        }
        f.pct_ok += 1;
        if !u.depends_on.iter().all(|d| dep_satisfied(index, d)) {
            f.deps_blocked += 1;
            continue;
        }
        if u.packet_verdict.is_some_and(|v| v != PacketVerdict::Ready) {
            f.packet_not_ready += 1;
            continue;
        }
        if let Some(name) = prefer_refusal(&prefers, cfg, w, lane, u) {
            f.filtered_by_policy += 1;
            f.filtered_policies.insert(name.to_string());
            continue;
        }
        if let Some(name) = sweep_refusal(cfg, w, lane, u) {
            f.filtered_by_policy += 1;
            f.filtered_policies.insert(name.to_string());
            continue;
        }
        if let Some(name) = crate::queue::unit_hold_in(cfg, holds.get_or_init(|| crate::queue::lane_holds(cfg, w, lane)), u) {
            f.filtered_by_policy += 1;
            f.filtered_policies.insert(name);
            continue;
        }
        survivors.push((class, u));
    }
    let preferred = prefer_terra_over_exempt(cfg, w, &mut survivors, |(_, u)| {
        sweep_terra(&cfg.policy.sweep_gate, cfg, w, lane, u)
    });
    f.filtered_by_policy += preferred;
    if preferred > 0 {
        f.filtered_policies.insert("sweep_gate".to_string());
    }
    (survivors, f)
}

fn select_fix(cfg: &ConfigSet, w: &World, index: &Index<'_>, lane: &Lane, tick: &Tick) -> Selection {
    let takeover = tick.bands.as_ref().map(|b| b.takeover.as_slice()).unwrap_or(&[]);
    let (survivors, mut f) = fix_survivors(cfg, w, index, lane, takeover, &tick.rungs);
    f.claimed = survivors.iter().filter(|(_, u)| claimed_now(w, tick, u)).count();
    let outcome = pick_fix(cfg, w, &survivors, tick);
    Selection { outcome, funnel: f }
}

/// The survivors of each class, ranked (D-48). Classes come in the order `Class::ORDER`; empty
/// classes are left out.
fn rank_by_class<'a>(cfg: &ConfigSet, specs: &[Spec], survivors: &[(Class, &'a Unit)]) -> Vec<(Class, Vec<&'a Unit>)> {
    let mut out = Vec::new();
    for class in Class::ORDER {
        let mut keyed: Vec<(&Unit, Keyed)> = survivors
            .iter()
            .filter(|(c, _)| *c == class)
            .map(|(_, u)| (*u, rank::sort_keys(cfg, specs, u)))
            .collect();
        if keyed.is_empty() {
            continue;
        }
        keyed.sort_by(|a, b| rank::compare(specs, &a.1, &b.1));
        out.push((class, keyed.into_iter().map(|(u, _)| u).collect()));
    }
    out
}

/// The first non-empty class wins. Within it the ranking decides (D-48): by default urgent first,
/// then priority, pct and age (D-15).
fn pick_fix(cfg: &ConfigSet, w: &World, survivors: &[(Class, &Unit)], tick: &Tick) -> Outcome {
    let specs = rank::specs(cfg);
    // Only the first non-empty class is ranked: it wins (as `rank_by_class(..).next()` did), and
    // its units' keys come from the tick's memo (D-105).
    let Some(class) = Class::ORDER.into_iter().find(|class| survivors.iter().any(|(c, _)| c == class)) else {
        return Outcome::NoWork;
    };
    let mut memo = tick.sort_keys.borrow_mut();
    let mut keyed: Vec<(&Unit, Keyed)> = survivors
        .iter()
        .filter(|(c, _)| *c == class)
        .map(|(_, u)| {
            let keys = memo.entry(u.id.clone()).or_insert_with(|| rank::sort_keys(cfg, &specs, u)).clone();
            (*u, keys)
        })
        .collect();
    drop(memo);
    keyed.sort_by(|a, b| rank::compare(&specs, &a.1, &b.1));
    let ranked: Vec<&Unit> = keyed.into_iter().map(|(u, _)| u).collect();
    pick_first_unclaimed(w, &ranked, tick, class.label())
}

/// One fix candidate of a lane, as the lane would take them: its class, its unit id and the keys
/// the ranking read. Used by `kads rank` and the explanations (D-48).
#[derive(Debug, Clone)]
pub struct Candidate {
    pub class: &'static str,
    pub unit: String,
    pub keyed: Keyed,
}

/// The fix candidates of a lane, in the order it takes them (class, then rank), and the specs
/// that ordered them. Claims are not applied: this is the static order.
pub fn ranked_candidates(cfg: &ConfigSet, w: &World, lane: &Lane) -> (Vec<Candidate>, Vec<Spec>) {
    let index: Index = w.units.iter().map(|u| (u.id.as_str(), u)).collect();
    let takeover = if cfg.bands_on() { band_state(cfg, w, &index).takeover } else { Vec::new() };
    let (survivors, _) = fix_survivors(cfg, w, &index, lane, &takeover, &RungCache::default());
    let specs = rank::specs(cfg);
    let mut out = Vec::new();
    for (class, ranked) in rank_by_class(cfg, &specs, &survivors) {
        for u in ranked {
            out.push(Candidate { class: class.label(), unit: u.id.clone(), keyed: rank::keyed(cfg, &specs, u) });
        }
    }
    (out, specs)
}

fn select_review(cfg: &ConfigSet, w: &World, lane: &Lane, tick: &Tick) -> Selection {
    let mut f = Funnel::default();
    let mut survivors: Vec<&Unit> = Vec::new();
    let prefers = applying_policies(cfg, w, lane, "prefer");
    for u in &w.units {
        if !waiting_at_served_review(cfg, lane, u) {
            continue;
        }
        f.ready += 1;
        if !crate::queue::lane_takes_kind(cfg, lane, u) {
            continue;
        }
        f.kind_ok += 1;
        match crate::strength::review_bar(cfg, lane, u) {
            Some(crate::strength::ReviewBar::SpotCheck { by }) => {
                f.spot_check_other += 1;
                f.spot_check_by.insert(by);
                continue;
            }
            Some(crate::strength::ReviewBar::SameFamily) => {
                f.same_family += 1;
                continue;
            }
            Some(crate::strength::ReviewBar::FixerNotListed { fixer }) => {
                f.fixer_not_listed += 1;
                f.unlisted_fixers.insert(fixer);
                continue;
            }
            None => {}
        }
        if lane.review_fixers.is_none() {
            if let Some(to) = routed_reviewer_can_start(cfg, w, tick, lane, u) {
                f.routed_away += 1;
                f.routed_to.insert(to);
                continue;
            }
        }
        if let Some(name) = prefer_refusal(&prefers, cfg, w, lane, u) {
            f.filtered_by_policy += 1;
            f.filtered_policies.insert(name.to_string());
            continue;
        }
        if let Some(name) = sweep_refusal(cfg, w, lane, u) {
            f.filtered_by_policy += 1;
            f.filtered_policies.insert(name.to_string());
            continue;
        }
        if let Some(account) = foreign_agent_account_refused(cfg, w, lane, u) {
            f.agent_account_refused += 1;
            f.refused_accounts.insert(account);
            continue;
        }
        survivors.push(u);
    }
    let preferred = prefer_terra_over_exempt(cfg, w, &mut survivors, |u| {
        sweep_terra(&cfg.policy.sweep_gate, cfg, w, lane, u)
    });
    f.filtered_by_policy += preferred;
    if preferred > 0 {
        f.filtered_policies.insert("sweep_gate".to_string());
    }
    f.claimed = survivors.iter().filter(|u| claimed_now(w, tick, u)).count();
    // CI and urgent units first, then the longest wait.
    survivors.sort_by(|a, b| {
        (!(a.ci || a.urgent))
            .cmp(&!(b.ci || b.urgent))
            .then(a.status_since.cmp(&b.status_since))
    });
    let outcome = pick_first_unclaimed(w, &survivors, tick, "awaiting-review");
    Selection { outcome, funnel: f }
}

/// D-173: the account of `u`'s agent when the lane has an account of its own, the agent runs on
/// another provider's account, and that account is refused now for anything but a transient rate
/// limit. The lane passes such a unit over (it would only hit the limit) and takes the next one, so
/// a CI-triage unit on a limited free provider cannot hold a review lane's queue head.
fn foreign_agent_account_refused(cfg: &ConfigSet, w: &World, lane: &Lane, u: &Unit) -> Option<String> {
    let own = lane.account.as_deref()?;
    let agent = picked_agent(cfg, w, lane, u)?;
    let session = cfg.resolve_session_account(lane, Some(&agent))?;
    if session.account == own {
        return None;
    }
    let wall = cfg.lane_wall(lane).unwrap_or_else(kads_quota::protect::default_wall);
    let choice = choose_account_session(cfg, &w.quota, &session.account, lane.urgent_only, w.now, wall);
    let refused = !choice.admit.is_ok()
        && !matches!(&choice.admit, Admit::Limit { window: None, reason, .. } if kads_quota::rate_limit::is_transient(reason));
    refused.then_some(session.account)
}

/// The gates a routed reviewer (D-169) must pass for the other review lanes to leave a unit to it:
/// the lane's own conditions (enabled, pauses and holds, its `max_open` and model slots, its account
/// and pace, rests, schedule blocks). Not the shared capacity gates, memory or disk, the queue or
/// claim gates: those hold every lane alike or clear within a tick.
pub const ROUTE_GATES: &[&str] = &[
    "enabled",
    "pause_window",
    "infra_hold",
    "policy_hold",
    "max_open",
    "account_available",
    "account_protect",
    "weekly_reserve",
    "account_brake",
    "quota_window",
    "pace",
    "lane_resting",
    "provider_resting",
    "model_slots",
    "schedule_block",
];

/// D-169: the first routed reviewer of `u` (an enabled review lane whose `review_fixers` names the
/// unit's fixer, see [`crate::strength::routed_reviewers`]) other than `lane` that passes
/// [`ROUTE_GATES`] for this unit now, with this tick's starts counted. An unrouted review lane leaves
/// the unit to it; when every routed reviewer is blocked (quota, rest, full, disabled, outside its
/// `when`) the unit is anyone's again.
fn routed_reviewer_can_start(cfg: &ConfigSet, w: &World, tick: &Tick, lane: &Lane, u: &Unit) -> Option<String> {
    for routed in crate::strength::routed_reviewers(cfg, u).into_iter().filter(|r| r.name != lane.name) {
        if lane_unavailable(cfg, w, routed, u).is_some() {
            continue;
        }
        let sel = Selection {
            outcome: Outcome::Pick { unit: u.id.clone(), class: "awaiting-review", candidates: 1 },
            funnel: Funnel::default(),
        };
        let ctx = Ctx { cfg, w, lane: routed, tick, sel };
        if ROUTE_GATES.iter().all(|g| run_gate(g, &ctx).is_ok()) {
            return Some(routed.name.clone());
        }
    }
    None
}

/// The first unit not claimed this tick or through its alias. If every candidate is claimed, report
/// who claimed them: the lanes of this tick, and the alias holders (D-71).
fn pick_first_unclaimed(w: &World, units: &[&Unit], tick: &Tick, class: &'static str) -> Outcome {
    let candidates = units.len();
    let mut by = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    for u in units {
        if let Some(lane) = tick.claimed.get(&u.id) {
            by.insert(lane.clone());
            continue;
        }
        if let Some(lane) = running_on(w, u) {
            by.insert(lane.to_string());
            continue;
        }
        match tick_alias_holder(w, tick, u) {
            None => {
                return Outcome::Pick { unit: u.id.clone(), class, candidates };
            }
            Some(holder) => {
                aliases.insert(holder.label());
            }
        }
    }
    if candidates == 0 {
        Outcome::NoWork
    } else {
        Outcome::Claimed {
            candidates,
            by: by.into_iter().collect(),
            aliases: aliases.into_iter().collect(),
        }
    }
}

/// True when `u` cannot start this tick: its own id was claimed, a session of it is still running
/// (D-183), or its canonical identity is held by another unit (`alias_holder`).
fn claimed_now(w: &World, tick: &Tick, u: &Unit) -> bool {
    tick.claimed.contains_key(&u.id) || running_on(w, u).is_some() || tick_alias_holder(w, tick, u).is_some()
}

/// D-183: the lane of a session of `u` itself that is still running (a session row, or a start the
/// live supervisor has dispatched and not yet recorded). Its worktree is in use, so no other
/// session of the unit starts on it, whatever the unit's status says: a review started beside a
/// fix session still writing the tree was voided as "worktree left dirty" or "HEAD moved".
fn running_on<'a>(w: &'a World, u: &Unit) -> Option<&'a str> {
    w.running.iter().find(|s| s.unit == u.id).map(|s| s.lane.as_str())
}

/// [`alias_holder`] within a tick: the same answer, with the running units looked up through the
/// tick's index instead of a scan of every unit.
fn tick_alias_holder(w: &World, tick: &Tick, u: &Unit) -> Option<AliasHolder> {
    let mine = canonical_unit(&u.id);
    if let Some(found) = planned_or_running_alias(w, &tick.starts, u, &mine) {
        return Some(found);
    }
    tick.running_aliases
        .get_or_init(|| running_aliases(w))
        .get(&mine)?
        .iter()
        .find(|(id, _)| *id != u.id)
        .map(|(id, lane)| AliasHolder { unit: id.clone(), lane: lane.clone() })
}

/// The alias held by a start planned this tick or a running session, the first two sources
/// [`alias_holder`] looks in.
fn planned_or_running_alias(w: &World, planned: &[Start], u: &Unit, mine: &str) -> Option<AliasHolder> {
    let same = |other: &str| other != u.id && canonical_unit(other) == mine;
    if let Some(s) = planned.iter().find(|s| same(&s.unit)) {
        return Some(AliasHolder { unit: s.unit.clone(), lane: Some(s.lane.clone()) });
    }
    w.running
        .iter()
        .find(|s| same(&s.unit))
        .map(|s| AliasHolder { unit: s.unit.clone(), lane: Some(s.lane.clone()) })
}

/// The identity a unit's claim is kept under, as PY `qwen/issue_ledger.py` `issue_id` computes it:
/// every trailing `-port` / `-portN` alias is stripped, doubled ones too (`X-port-port` -> `X`),
/// then any char outside `[A-Za-z0-9_.-]` becomes `-`. `kads_core::records::issue_id` strips one
/// suffix only and serves the ledger; the claim uses this rule (D-71).
pub fn canonical_unit(id: &str) -> String {
    let mut base = id;
    while let Some(stripped) = strip_port_alias(base) {
        base = stripped;
    }
    base.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' }).collect()
}

/// `id` without one trailing `-port` or `-port<digits>`, or `None` when it has no such suffix.
fn strip_port_alias(id: &str) -> Option<&str> {
    let digits = id.len() - id.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    id[..id.len() - digits].strip_suffix("-port")
}

/// A unit other than the candidate that holds the same canonical identity (`canonical_unit`), so
/// that the candidate's claim is taken: a start planned earlier this tick, a running session, or a
/// unit whose status is running (Fixing, Reviewing, Negctl). PY's lock on the issue id did the same.
#[derive(Debug, Clone, PartialEq)]
pub struct AliasHolder {
    pub unit: String,
    pub lane: Option<String>,
}

impl AliasHolder {
    /// `U1 (lane A)`, or `U1` when no lane is known.
    pub fn label(&self) -> String {
        match &self.lane {
            Some(lane) => format!("{} (lane {lane})", self.unit),
            None => self.unit.clone(),
        }
    }
}

pub fn alias_holder(w: &World, planned: &[Start], u: &Unit) -> Option<AliasHolder> {
    let mine = canonical_unit(&u.id);
    let same = |other: &str| other != u.id && canonical_unit(other) == mine;
    if let Some(found) = planned_or_running_alias(w, planned, u, &mine) {
        return Some(found);
    }
    w.units
        .iter()
        .find(|o| o.status.is_running() && same(&o.id))
        .map(|o| AliasHolder { unit: o.id.clone(), lane: o.lane.clone() })
}

// ---------------------------------------------------------------------------------------------
// Bands (D-95)
// ---------------------------------------------------------------------------------------------

/// What the tick measured about the bands before any lane was evaluated.
#[derive(Debug, Clone)]
struct BandState {
    probes: Vec<BandProbe>,
    /// Bands whose units a harder band's lane may take now.
    takeover: Vec<bool>,
    /// The largest memory reserve among each band's lanes that could start (admission, D-136).
    floor_reserve: Vec<f64>,
    /// A review lane could start a review were there room (admission, D-136).
    review_startable: bool,
    /// The largest memory reserve among those review lanes.
    review_reserve: f64,
}

/// Whether the lane may take the unit by band: its own band's units, and the units of an easier
/// band that is stuck (`takeover`), never the other way round. Lanes without a band take anything.
fn band_takes(cfg: &ConfigSet, lane: &Lane, u: &Unit, takeover: &[bool]) -> bool {
    let Some(mine) = cfg.lane_band(lane) else {
        return true;
    };
    let Some((theirs, _)) = cfg.unit_band(u) else {
        return true;
    };
    theirs == mine || (mine > theirs && takeover.get(theirs).copied().unwrap_or(false))
}

/// The banded fix lanes that count toward a band's slots.
fn counted_band_lane(cfg: &ConfigSet, lane: &Lane) -> Option<usize> {
    if bands::is_exempt(lane) || !is_work_kind_lane(cfg, lane) {
        return None;
    }
    cfg.lane_band(lane)
}

/// Running plus planned sessions of each band's counted lanes.
fn band_running(cfg: &ConfigSet, w: &World, tick: &Tick) -> Vec<usize> {
    let mut out = vec![0usize; cfg.policy.band.len()];
    let lanes = w.running.iter().map(|s| (&s.lane, s.role)).chain(tick.starts.iter().map(|s| (&s.lane, s.role)));
    for (name, role) in lanes {
        if let Some(lane) = cfg.lane(name) {
            if counts_as_work(cfg, name, role) {
                if let Some(b) = counted_band_lane(cfg, lane) {
                    out[b] += 1;
                }
            }
        }
    }
    out
}

/// Whether `lane` could start a session now with every gate but the ones `skip` names passing.
fn could_start(cfg: &ConfigSet, w: &World, index: &Index<'_>, lane: &Lane, skip: &[&str]) -> Option<bool> {
    let none = vec![false; cfg.policy.band.len()];
    let tick = Tick {
        bands: Some(BandState {
            probes: Vec::new(),
            takeover: none,
            floor_reserve: Vec::new(),
            review_startable: false,
            review_reserve: 0.0,
        }),
        ..Tick::default()
    };
    let sel = select(cfg, w, index, lane, &tick);
    if matches!(sel.outcome, Outcome::NoWork) {
        return None;
    }
    let ctx = Ctx { cfg, w, lane, tick: &tick, sel };
    Some(GATES.iter().filter(|g| !skip.contains(g)).all(|g| run_gate(g, &ctx).is_ok()))
}

/// The gates a probe skips: with admission on every capacity gate, else the two it always skipped.
fn probe_skips(cfg: &ConfigSet) -> &'static [&'static str] {
    if cfg.policy.admission.enabled {
        CAPACITY_GATES
    } else {
        &["global_cap", "band_capacity", "start_gap"]
    }
}

/// Probe every band: could a lane of it start a session now, every gate but the capacity gates
/// passing? Own-band units only (no takeover): lending is about the band's own work. With admission
/// on, also the reserve each band's floor would need, and whether a review lane could start.
fn band_state(cfg: &ConfigSet, w: &World, index: &Index<'_>) -> BandState {
    let n = cfg.policy.band.len();
    let skip = probe_skips(cfg);
    let admission_on = cfg.policy.admission.enabled;
    let mut probes = vec![BandProbe::default(); n];
    let mut floor_reserve = vec![0.0f64; n];
    for lane in cfg.lanes.lane.iter().filter(|l| l.enabled) {
        let Some(b) = counted_band_lane(cfg, lane) else {
            continue;
        };
        let Some(ok) = could_start(cfg, w, index, lane, skip) else {
            continue;
        };
        probes[b].has_work = true;
        probes[b].startable |= ok;
        if ok && admission_on {
            floor_reserve[b] = floor_reserve[b].max(admission::lane_reserve(cfg, w, lane).gb);
        }
    }
    let (mut review_startable, mut review_reserve) = (false, 0.0f64);
    if admission_on && cfg.policy.admission.review_floor > 0 {
        for lane in cfg.lanes.lane.iter().filter(|l| l.enabled && is_review_kind_lane(cfg, l)) {
            if could_start(cfg, w, index, lane, skip) == Some(true) {
                review_startable = true;
                review_reserve = review_reserve.max(admission::lane_reserve(cfg, w, lane).gb);
            }
        }
    }
    let running = band_running(cfg, w, &Tick::default());
    let takeover = if n > 0 { bands::stuck(cfg, w, &probes, &running) } else { Vec::new() };
    BandState { probes, takeover, floor_reserve, review_startable, review_reserve }
}

fn band_name(cfg: &ConfigSet, i: usize) -> &str {
    &cfg.policy.band[i].name
}

/// The slots of every band right now, from the tick's probes and the sessions running.
fn band_allowance(cfg: &ConfigSet, w: &World, tick: &Tick) -> Option<(Vec<usize>, bands::Allowance)> {
    let state = tick.bands.as_ref()?;
    let running = band_running(cfg, w, tick);
    let shares: Vec<u32> = cfg.policy.band.iter().map(|b| b.share).collect();
    let alloc = bands::allowances(&shares, &running, &state.probes, &bands::orders(cfg), cfg.policy.bands.lend);
    Some((running, alloc))
}

/// A short account of what band `b` lent and borrowed, for the reasons.
fn band_ledger(cfg: &ConfigSet, alloc: &bands::Allowance, b: usize) -> String {
    let mut parts = Vec::new();
    for (to, n) in alloc.lent_by(b) {
        parts.push(format!("lent {n} to {}", band_name(cfg, to)));
    }
    for (from, n) in alloc.borrowed(b) {
        parts.push(format!("borrowed {n} from {}", band_name(cfg, from)));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(", {}", parts.join(", "))
    }
}

/// A banded lane runs only while its band is below its slots: the band's share, less what it lent
/// because it could start nothing, plus what the bands that could start nothing lent to it.
fn gate_band_capacity(ctx: &Ctx<'_>) -> GateOutcome {
    // With admission on, bands keep floors inside the memory budget instead of fixed shares (D-136).
    if ctx.cfg.policy.admission.enabled {
        return Ok(());
    }
    let Some(b) = counted_band_lane(ctx.cfg, ctx.lane) else {
        return Ok(());
    };
    let Some((running, alloc)) = band_allowance(ctx.cfg, ctx.w, ctx.tick) else {
        return Ok(());
    };
    if running[b] < alloc.allow[b] {
        return Ok(());
    }
    let name = band_name(ctx.cfg, b);
    let why_lent: Vec<String> = alloc
        .lent_by(b)
        .into_iter()
        .map(|(to, _)| format!("{name} has no lane that can start now (no work, or its lanes are blocked), so its free slot went to {}", band_name(ctx.cfg, to)))
        .collect();
    Err(block(
        format!(
            "band '{name}' is at its slots: {} running of {} (share {}{}){}",
            running[b],
            alloc.allow[b],
            ctx.cfg.policy.band[b].share,
            band_ledger(ctx.cfg, &alloc, b),
            if why_lent.is_empty() { String::new() } else { format!("; {}", why_lent.join("; ")) },
        ),
        json!({
            "band": name,
            "running": running[b],
            "slots": alloc.allow[b],
            "share": ctx.cfg.policy.band[b].share,
            "lent": alloc.lent_by(b).into_iter().map(|(t, n)| json!({"to": band_name(ctx.cfg, t), "slots": n})).collect::<Vec<_>>(),
            "borrowed": alloc.borrowed(b).into_iter().map(|(f, n)| json!({"from": band_name(ctx.cfg, f), "slots": n})).collect::<Vec<_>>(),
        }),
        "policy.toml [[band]] share, [bands] lend",
    ))
}

// ---------------------------------------------------------------------------------------------
// Admission (WP-A, D-135..D-137)
// ---------------------------------------------------------------------------------------------

/// The memory budget at this point of the tick: the base (nothing planned) once per tick, with the
/// starts planned so far.
fn tick_budget(ctx: &Ctx<'_>) -> admission::Budget {
    let mut b = ctx.tick.base_budget.get_or_init(|| admission::budget(ctx.cfg, ctx.w, &[])).clone();
    b.planned_gb = ctx.tick.planned_reserves.iter().sum::<f64>() + 0.0;
    b.planned = ctx.tick.planned_reserves.len();
    b
}

/// Running plus planned sessions on `account`, any role.
fn account_sessions(ctx: &Ctx<'_>, account: &str) -> usize {
    ctx.w.running.iter().filter(|s| s.account.as_deref() == Some(account)).count()
        + ctx.tick.starts.iter().filter(|s| s.account.as_deref() == Some(account)).count()
}

/// `[admission] account_caps`: sessions at once on the account the lane would start on.
fn gate_account_cap(ctx: &Ctx<'_>) -> GateOutcome {
    let a = &ctx.cfg.policy.admission;
    if !a.enabled || a.account_caps.is_empty() {
        return Ok(());
    }
    let Some(choice) = lane_choice(ctx, picked_unit(ctx)) else {
        return Ok(());
    };
    let Some(&cap) = a.account_caps.get(&choice.account) else {
        return Ok(());
    };
    let n = account_sessions(ctx, &choice.account);
    if n < cap as usize {
        return Ok(());
    }
    Err(block(
        format!("account '{}' runs {n} of its {cap} sessions at once", choice.account),
        json!({ "account": choice.account, "sessions": n, "cap": cap }),
        format!("policy.toml [admission] account_caps.{}", choice.account),
    ))
}

/// Band-exempt work lanes (CI fixes, ports) sit outside the bands (D-136): at most
/// `outside_ceiling` sessions at once across the exempt lanes of one lane kind.
fn gate_outside_ceiling(ctx: &Ctx<'_>) -> GateOutcome {
    let a = &ctx.cfg.policy.admission;
    if !a.enabled || a.outside_ceiling == 0 || !bands::is_exempt(ctx.lane) || !is_work_kind_lane(ctx.cfg, ctx.lane) {
        return Ok(());
    }
    let kind = ctx.lane.kind;
    let n = count_sessions(ctx, |lane, role| {
        counts_as_work(ctx.cfg, lane, role)
            && ctx.cfg.lane(lane).is_some_and(|l| bands::is_exempt(l) && l.kind == kind)
    });
    if n < a.outside_ceiling as usize {
        return Ok(());
    }
    Err(block(
        format!("{} band-exempt {} session(s) run of the outside ceiling {}", n, kind.as_str(), a.outside_ceiling),
        json!({ "kind": kind.as_str(), "running": n, "outside_ceiling": a.outside_ceiling }),
        "policy.toml [admission] outside_ceiling",
    ))
}

/// What the floors of the other bands (and the review floor) hold back from this lane's start:
/// (label, slots, GB) per floor not yet met by a band (or review lane) that could start.
fn unmet_floors(ctx: &Ctx<'_>) -> Vec<(String, usize, f64)> {
    let a = &ctx.cfg.policy.admission;
    let Some(state) = ctx.tick.bands.as_ref() else {
        return Vec::new();
    };
    let mine = counted_band_lane(ctx.cfg, ctx.lane);
    let mut out = Vec::new();
    if a.band_floor > 0 && !state.probes.is_empty() {
        let running = band_running(ctx.cfg, ctx.w, ctx.tick);
        for (b, probe) in state.probes.iter().enumerate() {
            if Some(b) == mine || !probe.startable {
                continue;
            }
            let short = (a.band_floor as usize).saturating_sub(running[b]);
            if short > 0 {
                out.push((band_name(ctx.cfg, b).to_string(), short, short as f64 * state.floor_reserve[b]));
            }
        }
    }
    if a.review_floor > 0 && state.review_startable {
        let short = (a.review_floor as usize).saturating_sub(count_review(ctx));
        if short > 0 {
            out.push(("review".to_string(), short, short as f64 * state.review_reserve));
        }
    }
    out
}

/// Band floors (D-136): a fix start must leave room in the memory budget for one session of every
/// other band that has startable work and runs fewer than `band_floor`, and for `review_floor`
/// reviews while a review could start. A band still under its own floor is not held back by the
/// others' (the deficit order decides between them). Exempt lanes (CI, ports) and review lanes are
/// not held.
fn gate_band_floor(ctx: &Ctx<'_>) -> GateOutcome {
    let a = &ctx.cfg.policy.admission;
    if !a.enabled || !is_work_kind_lane(ctx.cfg, ctx.lane) || bands::is_exempt(ctx.lane) {
        return Ok(());
    }
    if let (Some(b), Some(state)) = (counted_band_lane(ctx.cfg, ctx.lane), ctx.tick.bands.as_ref()) {
        if !state.probes.is_empty() && band_running(ctx.cfg, ctx.w, ctx.tick)[b] < a.band_floor as usize {
            return Ok(());
        }
    }
    let floors = unmet_floors(ctx);
    if floors.is_empty() {
        return Ok(());
    }
    let budget = tick_budget(ctx);
    let Some(headroom) = budget.headroom_gb() else {
        return Ok(()); // memory_budget refuses with the reason
    };
    let need = admission::lane_reserve(ctx.cfg, ctx.w, ctx.lane);
    let kept: f64 = floors.iter().map(|f| f.2).sum();
    let left = headroom - need.gb;
    if left >= kept - 1e-9 {
        return Ok(());
    }
    let parts: Vec<String> =
        floors.iter().map(|(n, k, g)| format!("{n} ({k} slot{}, {})", if *k == 1 { "" } else { "s" }, admission::gb(*g))).collect();
    Err(block(
        format!(
            "band floors: this start ({}) would leave {} of the memory headroom {}, and {} is kept for {}",
            admission::gb(need.gb),
            admission::gb(left.max(0.0)),
            admission::gb(headroom),
            admission::gb(kept),
            parts.join(", ")
        ),
        json!({
            "headroom_gb": headroom,
            "needs_gb": need.gb,
            "kept_gb": kept,
            "floors": floors.iter().map(|(n, k, g)| json!({"for": n, "slots": k, "gb": g})).collect::<Vec<_>>(),
        }),
        "policy.toml [admission] band_floor / review_floor",
    ))
}

/// Memory pressure (D-135): no new session while PSI `some avg60` is at or above the threshold.
fn gate_memory_pressure(ctx: &Ctx<'_>) -> GateOutcome {
    let a = &ctx.cfg.policy.admission;
    if !a.enabled || a.psi_some_avg60_pct <= 0.0 {
        return Ok(());
    }
    let Some(psi) = ctx.w.resources.psi_some_avg60 else {
        return Ok(()); // unreadable PSI does not refuse; the memory bounds still hold
    };
    if psi < a.psi_some_avg60_pct {
        return Ok(());
    }
    Err(block(
        format!("memory pressure: PSI some avg60 {psi:.2}% >= {:.2}%", a.psi_some_avg60_pct),
        json!({ "psi_some_avg60": psi, "threshold": a.psi_some_avg60_pct }),
        "policy.toml [admission] psi_some_avg60_pct",
    ))
}

/// The memory budget (D-135): Σ reserve(running) + Σ reserve(planned) + reserve(new) <= budget.
fn gate_memory_budget(ctx: &Ctx<'_>) -> GateOutcome {
    if !ctx.cfg.policy.admission.enabled {
        return Ok(());
    }
    let b = tick_budget(ctx);
    let need = admission::lane_reserve(ctx.cfg, ctx.w, ctx.lane);
    let evidence = || {
        json!({
            "budget_gb": b.budget_gb,
            "math": b.math(),
            "running_gb": b.running_gb,
            "running": b.running,
            "planned_gb": b.planned_gb,
            "planned": b.planned,
            "needs_gb": need.gb,
            "needs_from": need.source,
            "slice_high_gb": b.slice_high_gb,
            "cgroup_gb": b.cgroup_gb,
            "host_gb": b.host_gb,
            "ram_avail_gb": b.ram_avail_gb,
            "floor_gb": b.floor_gb,
            "resident_gb": b.resident_gb,
            "train_gb": b.train_gb,
        })
    };
    let hint = "policy.toml [admission] (fix_gb, review_gb, build_pool_gb, train_gb, ram_floor_gb); kads-sessions.slice MemoryHigh";
    let Some(budget) = b.budget_gb else {
        return Err(block(format!("memory: cannot read available RAM (fails closed); {}", b.math()), evidence(), hint));
    };
    let total = b.running_gb + b.planned_gb + need.gb;
    if total <= budget + 1e-9 {
        return Ok(());
    }
    Err(block(
        format!(
            "memory: reserved {} ({} running{}) + this lane {} ({}) = {} > budget {}",
            admission::gb(b.running_gb),
            b.running,
            if b.planned > 0 { format!(", {} planned {}", b.planned, admission::gb(b.planned_gb)) } else { String::new() },
            admission::gb(need.gb),
            need.source,
            admission::gb(total),
            b.math()
        ),
        evidence(),
        hint,
    ))
}

/// The disk budget (D-135): free − Σ disk reserve(running + planned) − need >= floor.
fn gate_disk_budget(ctx: &Ctx<'_>) -> GateOutcome {
    if !ctx.cfg.policy.admission.enabled {
        return Ok(());
    }
    let floor = admission::disk_floor(ctx.cfg);
    let need = admission::disk_reserve(ctx.cfg, Some(ctx.lane), lane_role(ctx.cfg, ctx.lane));
    let hint = "policy.toml [admission] disk_floor_gb / disk_fix_gb / disk_review_gb, lanes.toml needs.disk_gb";
    let Some(free) = ctx.w.resources.disk_free_gb else {
        return Err(block("cannot read free disk space (fails closed)", json!({ "disk_free_gb": null, "floor_gb": floor }), hint));
    };
    let running: f64 = ctx.w.running.iter().map(|s| admission::disk_reserve(ctx.cfg, ctx.cfg.lane(&s.lane), s.role)).sum();
    let reserved = running + ctx.tick.planned_disk_gb;
    let left = free - reserved - need;
    if left >= floor {
        return Ok(());
    }
    Err(block(
        format!(
            "disk: {} free − {} reserved by {} session(s) − this lane {} = {} < floor {}",
            admission::gb(free),
            admission::gb(reserved),
            ctx.w.running.len() + ctx.tick.starts.len(),
            admission::gb(need),
            admission::gb(left),
            admission::gb(floor)
        ),
        json!({ "disk_free_gb": free, "reserved_gb": reserved, "needs_disk_gb": need, "floor_gb": floor }),
        hint,
    ))
}

/// Evaluation class of a lane with admission on (D-136): band-exempt work lanes (CI, ports) first,
/// then the banded fix lanes, other fix lanes, the other lanes (reviews, ...), overflow lanes last.
fn admission_class(cfg: &ConfigSet, lane: &Lane) -> u8 {
    if lane.has_flag(kads_core::config::deprecated::OVERFLOW_FLAG) {
        return 4;
    }
    let work = is_work_kind_lane(cfg, lane);
    if work && bands::is_exempt(lane) {
        0
    } else if counted_band_lane(cfg, lane).is_some() {
        1
    } else if work {
        2
    } else {
        3
    }
}

/// The index in `order` of the lane to evaluate next with admission on: lowest class, then (banded
/// lanes) a band under its floor before one at it, then the band running the fewest sessions per
/// unit of `share` (its deficit against a weighted share of the spare room), then the order as
/// sorted (cost rank, priority, last dispatch).
fn next_by_deficit(cfg: &ConfigSet, w: &World, tick: &Tick, order: &[&Lane]) -> usize {
    let running = band_running(cfg, w, tick);
    let floor = cfg.policy.admission.band_floor as usize;
    let key = |lane: &Lane| -> (u8, bool, f64) {
        let class = admission_class(cfg, lane);
        match counted_band_lane(cfg, lane).filter(|_| class == 1) {
            Some(b) => {
                let share = f64::from(cfg.policy.band[b].share);
                let ratio = if share > 0.0 { running[b] as f64 / share } else { f64::INFINITY };
                (class, running[b] >= floor, ratio)
            }
            None => (class, false, 0.0),
        }
    };
    let mut best = 0;
    let mut best_key = key(order[0]);
    for (i, lane) in order.iter().enumerate().skip(1) {
        let k = key(lane);
        if (k.0, k.1).cmp(&(best_key.0, best_key.1)).then(k.2.total_cmp(&best_key.2)) == std::cmp::Ordering::Less {
            best = i;
            best_key = k;
        }
    }
    best
}
