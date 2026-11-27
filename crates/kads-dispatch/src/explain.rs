//! Explanations of one dispatch plan: why each lane starts or waits, what clears a refusal, what a
//! unit is waiting for, and where the slots go. Everything here is read-only: it takes a `Plan`
//! and a `World` and returns text or JSON.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use kads_core::config::lanes::Lane;
use kads_core::config::roles::RoleKind;
use kads_core::config::ConfigSet;
use kads_core::model::{LaneKind, LaneRole, StepState, UnitStatus};
use kads_core::records::{GateResult, Unit};
use kads_core::timeutil::{fmt_duration, fmt_local, fmt_local_full};
use kads_quota::autoscale::{fixer_factor, scale};
use serde::Serialize;
use serde_json::{json, Value};

use crate::engine::{alias_holder, any_tier_takes, canonical_unit, ranked_candidates, tier_admits, Candidate, Plan};
use crate::rank::{self, Spec};
use crate::position::{
    counts_as_review, counts_as_work, held_in_review_like, is_review_kind_lane, position, serves_step, step_kind,
    waiting_at_kind, waiting_at_served_review, waiting_at_served_step, waits_for_children,
};
use crate::admission;
use crate::world::World;
use crate::engine::Start;

/// When a refused lane may start, as text. Empty for a lane that passed. The "in <duration>" part
/// is measured from the current time; `clears_text_at` takes the clock explicitly.
pub fn clears_text(r: &GateResult) -> String {
    clears_text_at(r, Utc::now())
}

/// `clears_text` judged at `now`, so rendered output is reproducible.
pub fn clears_text_at(r: &GateResult, now: DateTime<Utc>) -> String {
    if r.passed {
        return String::new();
    }
    if let Some(until) = r.until {
        let left = until - now;
        return if left > Duration::zero() {
            format!("clears at {} (in {})", fmt_local(until), fmt_duration(left))
        } else {
            format!("clears at {} (already passed)", fmt_local(until))
        };
    }
    if r.gate == "model_slots" {
        let model = r.evidence.get("model").and_then(Value::as_str).unwrap_or("?");
        return format!("when a session on model {model} finishes");
    }
    let text = match r.gate.as_str() {
        "enabled" => "when the lane is enabled",
        "policy_hold" => "when the policy is disabled or its condition turns false",
        "slot_group" => "when the holder's unit leaves review or finishes",
        "max_open" => "when one of the lane's units finishes or leaves review",
        "global_cap" | "review_backlog" => "when running sessions finish / reviews drain",
        "account_available" | "account_brake" | "quota_window" => {
            "when a newer quota sample shows room, or at the window reset"
        }
        "pace" => "when a newer weekly sample steps the account's pace down",
        "provider_resting" | "lane_resting" => "at the end of the rest",
        "schedule_block" => "at the end of the window",
        "ram_floor" | "disk_floor" => "when memory/disk frees up",
        "network" => "when a network probe reaches a host again (probed every network_probe_every_s)",
        "memory_budget" => "when a running session ends or memory frees up",
        "memory_pressure" => "when memory pressure falls below the threshold",
        "disk_budget" => "when disk frees up or a session ends",
        "btrfs_floor" => "when a btrfs balance gives unallocated space back or metadata frees up",
        "account_cap" => "when a session on the account ends",
        "outside_ceiling" => "when the running session of that kind ends",
        "band_floor" => "when the other band starts or loses its work, or memory frees up",
        "sweep_gate" => "when the Terra findings have accepted fixes and the sweeps complete (the Terra gate clears)",
        "queue_has_work_for_tiers" => "when a unit matching the lane's kind and tiers becomes ready",
        "claim_conflict" => "next tick",
        "build_pool" => "when a running build or the merge train finishes",
        _ => "when the blocking condition changes",
    };
    text.to_string()
}

/// The text of one lane's answer in `render_why`.
pub fn render_why(cfg: &ConfigSet, w: &World, plan: &Plan, only_lane: Option<&str>, all: bool) -> String {
    let mut out = format!(
        "kads why — {}   ({} lanes, {} running sessions, {} would start)\n\n",
        fmt_local_full(w.now),
        cfg.lanes.lane.len(),
        w.running.len(),
        plan.starts.len(),
    );
    if let Some(a) = admission_view(cfg, w, plan) {
        for line in admission_lines(&a, false) {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
    }
    if let Some(name) = only_lane {
        let Some(lane) = cfg.lane(name) else {
            out.push_str(&format!("no lane named '{name}' in lanes.toml\n"));
            return out;
        };
        // `[[lane]].note` is documentation for people; it is shown here and by `kads lane show`.
        if !lane.note.is_empty() {
            out.push_str(&format!("note: {}\n\n", lane.note));
        }
    }
    let shown: Vec<&GateResult> = plan
        .results
        .iter()
        .filter(|r| match only_lane {
            Some(name) => r.lane == name,
            None => all || lane_enabled(cfg, &r.lane),
        })
        .collect();
    let pad = shown.iter().map(|r| r.lane.len()).max().unwrap_or(0);
    for r in &shown {
        out.push_str(&lane_block(cfg, w, r, pad));
    }
    if only_lane.is_none() && !all {
        let disabled: Vec<&str> =
            plan.results.iter().filter(|r| !lane_enabled(cfg, &r.lane)).map(|r| r.lane.as_str()).collect();
        if !disabled.is_empty() {
            out.push_str(&format!("disabled: {}\n", disabled.join(", ")));
        }
    }
    out
}

fn lane_enabled(cfg: &ConfigSet, name: &str) -> bool {
    cfg.lane(name).is_some_and(|l| l.enabled)
}

fn lane_block(cfg: &ConfigSet, w: &World, r: &GateResult, pad: usize) -> String {
    let mut out = String::new();
    let name = format!("{:<width$}", r.lane, width = pad);
    let lane = cfg.lane(&r.lane);
    for (i, s) in w.running.iter().filter(|s| s.lane == r.lane).enumerate() {
        out.push_str(&format!(
            "{name}  RUNNING {}: {} ({}, {}, since {})\n",
            i + 1,
            s.unit,
            s.model,
            s.account.as_deref().unwrap_or("-"),
            fmt_local(s.started),
        ));
    }
    let state = if r.passed {
        let mut s = format!(
            "WOULD START {} on {}",
            r.unit.as_deref().unwrap_or("?"),
            r.account.as_deref().unwrap_or("-"),
        );
        if let Some(from) = r.evidence.get("failover_from").and_then(Value::as_str) {
            s.push_str(&format!(" via failover from {from}"));
        }
        s
    } else {
        format!("BLOCKED at {}", r.gate)
    };
    out.push_str(&format!("{name}  {state}\n"));
    if let Some(lane) = lane.filter(|l| l.cost_rank.is_some() || l.any_tier) {
        push_field(&mut out, "cost:", &cost_text(lane));
    }
    if r.passed {
        if let Some(note) = r.unit.as_deref().and_then(|u| any_tier_note(cfg, w, &r.lane, u)) {
            push_field(&mut out, "any_tier:", &note);
        }
    }
    if let Some(band) = lane.and_then(|l| l.band.as_deref()) {
        push_field(&mut out, "band:", &band_text(band, r));
    }
    push_field(&mut out, "why:", &r.reason);
    push_field(&mut out, "clears:", &clears_text_at(r, w.now));
    push_field(&mut out, "change:", &r.fix_hint);
    // The advisory line (D-81) is shown on a lane that would start: it says what enforce mode would
    // have held. On a lane that is blocked anyway it explains nothing, so it is left out.
    if let (true, Some(line)) = (r.passed, advisory_text(r)) {
        out.push_str(&format!("  note:   {line}\n"));
    }
    out
}

/// `medium: 2 of 2 slots running, borrowed 1 from bottom; unit is bottom (difficulty), taken by a harder band`:
/// the lane's band (D-95) and, on a lane that would start, what the band's slots and the unit say.
fn band_text(band: &str, r: &GateResult) -> String {
    let Some(b) = r.evidence.get("band").filter(|b| b.get("slots").is_some()) else {
        return band.to_string();
    };
    let n = |k: &str| b.get(k).and_then(Value::as_u64).unwrap_or(0);
    let mut s = format!("{band}: {} running of {} slots", n("running"), n("slots"));
    if let Some(l) = b.get("ledger").and_then(Value::as_str).filter(|l| !l.is_empty()) {
        s.push_str(&format!(", {l}"));
    }
    if let (Some(ub), Some(by)) = (b.get("unit_band").and_then(Value::as_str), b.get("unit_band_by").and_then(Value::as_str)) {
        s.push_str(&format!("; unit is {ub} (by {by})"));
        if b.get("takeover").and_then(Value::as_bool) == Some(true) {
            s.push_str(", taken by a harder band after its wait");
        }
    }
    s
}

/// The advisory line of a lane (D-81, `[sweep_gate].mode = "advisory"`), when the tick set one.
pub fn advisory_text(r: &GateResult) -> Option<&str> {
    r.evidence.get("advisory").and_then(Value::as_str)
}

/// `rank 2 (any_tier)` and the like: a lane's cost line (D-49).
fn cost_text(lane: &Lane) -> String {
    let rank = match lane.cost_rank {
        Some(n) => format!("cost_rank {n}"),
        None => "no cost_rank (evaluated after ranked lanes)".to_string(),
    };
    if lane.any_tier {
        format!("{rank}, any_tier")
    } else {
        rank
    }
}

/// `lane L (cost_rank N, any_tier) took <unit> (tier T, not in lane tiers: any_tier)` when the lane
/// took a unit past its tier list through `any_tier` (D-49). None otherwise.
pub fn any_tier_note(cfg: &ConfigSet, w: &World, lane_name: &str, unit: &str) -> Option<String> {
    let lane = cfg.lane(lane_name)?;
    let u = w.units.iter().find(|u| u.id == unit)?;
    let tier = u.tier.as_deref()?;
    if !lane.any_tier || lane.tiers.iter().any(|t| t == tier) || lane.tiers.is_empty() {
        return None;
    }
    let cost = match lane.cost_rank {
        Some(n) => format!("cost_rank {n}, any_tier"),
        None => "any_tier".to_string(),
    };
    Some(format!("lane {} ({cost}) took {unit} (tier {tier}, not in lane tiers: any_tier)", lane.name))
}

/// One indented labelled line; an empty value is omitted.
fn push_field(out: &mut String, label: &str, value: &str) {
    if !value.is_empty() {
        out.push_str(&format!("  {label:<8}{value}\n"));
    }
}

/// The unit's own record, why it is where it is, and the lanes that could take it.
pub fn render_unit(cfg: &ConfigSet, w: &World, plan: &Plan, unit_id: &str) -> String {
    render_unit_opts(cfg, w, plan, unit_id, false)
}

/// `render_unit`, with the rank of the unit under each lane that could take it shown when the
/// ranking is configured or `explain_rank` is set (D-48).
pub fn render_unit_opts(cfg: &ConfigSet, w: &World, plan: &Plan, unit_id: &str, explain_rank: bool) -> String {
    let Some(u) = w.units.iter().find(|u| u.id == unit_id) else {
        return format!("no unit named '{unit_id}' in the store\n");
    };
    let mut out = String::new();
    row(&mut out, "unit", &u.id);
    row(&mut out, "kind", u.kind.as_str());
    row(&mut out, "title", &u.title);
    // A pipeline unit (one with an explicit step) is described by its position, which is what the
    // dispatcher reads. A classic unit keeps the status line and its note.
    let pipeline = u.step.is_some();
    let (step, state) = position(cfg, u);
    // D-148: the promoted unit's next rung, judged with the engine's availability.
    let rung = u.min_strength.and_then(|floor| {
        crate::strength::next_rung(cfg, u, floor, |l| crate::engine::lane_unavailable(cfg, w, l, u))
    });
    let rung = rung.as_ref();
    if pipeline {
        let name = u
            .pipeline
            .clone()
            .or_else(|| cfg.pipeline.pipeline.as_ref().map(|h| h.name.clone()))
            .unwrap_or_else(|| "-".to_string());
        row(&mut out, "status", &format!("pipeline {name} · step {step} · state {state}"));
        row(&mut out, "state", &pipeline_state_note(state));
    } else {
        let status = if u.status_reason.is_empty() {
            u.status.as_str().to_string()
        } else {
            format!("{} ({})", u.status.as_str(), u.status_reason)
        };
        row(&mut out, "status", &status);
        row(&mut out, "state", &status_note(u.status));
    }
    row(
        &mut out,
        "since",
        &format!("{} ({} ago)", fmt_local_full(u.status_since), fmt_duration(w.now - u.status_since)),
    );
    // A unit whose -port alias (or the issue it ports) is running cannot start: name that unit (D-71).
    if let Some(holder) = alias_holder(w, &plan.starts, u) {
        let on = holder.lane.as_deref().map(|l| format!(" on lane {l}")).unwrap_or_default();
        row(
            &mut out,
            "alias claim",
            &format!("{} is running{on} (same issue, {}); this unit waits until it stops", holder.unit, canonical_unit(&u.id)),
        );
    }
    row(&mut out, "tier", u.tier.as_deref().unwrap_or("-"));
    let pct = match u.pct {
        Some(p) => format!("{p:.2}"),
        None => "- (treated as 0.50 by max_pct)".to_string(),
    };
    row(&mut out, "pct", &pct);
    if let Some((i, by)) = cfg.unit_band(u) {
        row(&mut out, "band", &format!("{} (by {})", cfg.policy.band[i].name, by.as_str()));
    }
    row(
        &mut out,
        "priority/urgent/ci",
        &format!("{} / {} / {}", u.priority, yes_no(u.urgent), yes_no(u.ci)),
    );
    let holder = match u.lane.as_deref() {
        Some(l) if cfg.lane(l).is_some_and(|lane| lane.enabled) => l.to_string(),
        Some(l) if cfg.lane(l).is_some() => format!("{l} (disabled: holds nothing)"),
        Some(l) => format!("{l} (not in lanes.toml)"),
        None => "-".to_string(),
    };
    row(&mut out, "holding lane", &holder);
    if let Some(floor) = u.min_strength {
        let failed = crate::strength::last_promotion(u)
            .map(|(l, s)| format!(" (failed on {l} at {})", crate::strength::score(s)))
            .unwrap_or_default();
        let next = match rung {
            Some(r) if !r.all_unavailable => format!(", the next rung: {}", r.lane_list(cfg)),
            _ => String::new(),
        };
        row(&mut out, "strength floor", &format!("{}{failed}: only a stronger lane may take it{next}", crate::strength::score(floor)));
    }
    let fixed_by = crate::strength::fix_families(cfg, u);
    if !fixed_by.is_empty() {
        row(&mut out, "fixed by", &fixed_by.into_iter().collect::<Vec<_>>().join(", "));
    }
    // D-169 / D-170: who reviews it, when a lane routes reviews by fixer or a spot check is pending.
    if let Some(text) = crate::strength::spot_check_wait_text(u) {
        row(&mut out, "spot check", &text);
    } else if u.status.awaiting_review() || state == StepState::Waiting && step_kind(cfg, &step) == Some(RoleKind::Review) {
        let routed = crate::strength::routed_reviewers(cfg, u);
        if !routed.is_empty() {
            let fixer = crate::strength::review_fixer(cfg, u).unwrap_or_else(|| "unknown".to_string());
            let names: Vec<&str> = routed.iter().map(|l| l.name.as_str()).collect();
            row(
                &mut out,
                "review route",
                &format!(
                    "fixer {fixer} is listed by {} (review_fixers); other review lanes take it only while none of them can start (D-169)",
                    names.join(", ")
                ),
            );
        }
    }
    match &u.account_pin {
        Some(a) => row(&mut out, "account_pin", &format!("{a} (advisory only, not used for routing)")),
        None => row(&mut out, "account_pin", "-"),
    }
    row(&mut out, "failover_account", u.failover_account.as_deref().unwrap_or("-"));
    if u.depends_on.is_empty() {
        row(&mut out, "depends_on", "-");
    }
    for dep in &u.depends_on {
        let dep_state = w.units.iter().find(|d| &d.id == dep).map_or("missing".to_string(), |d| {
            d.status.as_str().to_string()
        });
        row(&mut out, "depends_on", &format!("{dep}: {dep_state}"));
    }

    out.push_str("\nlanes that could take it:\n");
    let show_rank = rank::configured(cfg) || explain_rank;
    let mut any = false;
    for lane in cfg
        .lanes
        .lane
        .iter()
        .filter(|l| l.enabled && (!pipeline || serves_step(cfg, l, &step)) && take_refusal(cfg, l, u, rung).is_none())
    {
        any = true;
        out.push_str(&format!("  {:<width$}  {}\n", lane.name, verdict_for(plan, &lane.name, &u.id), width = name_pad(cfg)));
        if show_rank {
            if let Some(text) = rank_text(cfg, w, &lane.name, &u.id) {
                out.push_str(&format!("  {:<width$}  {text}\n", "", width = name_pad(cfg)));
            }
        }
    }
    if !any {
        out.push_str("  (none)\n");
        out.push_str(&no_taker_reasons(cfg, u, rung));
    }
    if let Some(text) = waiting_text(cfg, w, plan, u) {
        out.push_str(&format!("  {text}\n"));
    }
    if let Some(t) = u.tier.as_deref() {
        let fix_serves = cfg.lanes.lane.iter().any(|l| l.enabled && serves_step(cfg, l, &step) && serves_tier(l, t));
        let fix_style = state == StepState::Waiting
            && step_kind(cfg, &step) != Some(RoleKind::Review)
            && cfg.lanes.lane.iter().any(|l| serves_step(cfg, l, &step));
        if fix_style && !fix_serves {
            out.push_str(&format!("  no enabled lane serves tier {t} — add the tier to a lane in lanes.toml\n"));
        }
    }
    out
}

/// D-106 / D-107 / D-148: what a promoted or freshly fixed unit waits for, when no start this tick
/// takes it. A promoted unit waits for the next rung above its floor (disabled lanes do not count;
/// a rung whose lanes are all quota-blocked or outside their `when` is passed over, and the text
/// names it); a unit in QA with no independent enabled review lane waits for one.
pub fn waiting_text(cfg: &ConfigSet, w: &World, plan: &Plan, u: &Unit) -> Option<String> {
    if plan.starts.iter().any(|s| s.unit == u.id) {
        return None;
    }
    crate::strength::unit_wait_text_with(cfg, u, |l| crate::engine::lane_unavailable(cfg, w, l, u))
}

fn row(out: &mut String, label: &str, value: &str) {
    out.push_str(&format!("{label:<18}{value}\n"));
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn name_pad(cfg: &ConfigSet) -> usize {
    cfg.lanes.lane.iter().map(|l| l.name.len()).max().unwrap_or(0)
}

fn serves_tier(lane: &Lane, tier: &str) -> bool {
    lane.tiers.is_empty() || lane.tiers.iter().any(|t| t == tier)
}

/// A filter that keeps one lane from taking one unit. `on_kind` marks the kind filter, which the
/// summary in `no_taker_reasons` needs to recognise.
struct Refusal {
    on_kind: bool,
    text: String,
}

/// The first filter that keeps this lane from taking the unit, in the engine's order, or None when
/// the lane could take it. The filters mirror `engine`: the take-set is `waiting_at_served_step`,
/// a unit at a review-kind step is judged review-style (kind only), and any other unit fix-style
/// (held by another existing lane, kind, tier, urgent_only, max_pct). The tier rule is
/// `engine::tier_admits`.
fn take_refusal(cfg: &ConfigSet, lane: &Lane, u: &Unit, rung: Option<&crate::strength::Rung<'_>>) -> Option<Refusal> {
    let refuse = |on_kind: bool, text: String| Some(Refusal { on_kind, text });
    if !waiting_at_served_step(cfg, lane, u) {
        if u.step.is_some() {
            let (step, state) = position(cfg, u);
            let text = if state == StepState::Waiting && waits_for_children(u) {
                format!("waiting at {step} for its children (data.join): not dispatchable")
            } else if state == StepState::Waiting {
                format!("lane does not serve step {step}")
            } else {
                format!("unit is at step {step} in state {state}, not waiting")
            };
            return refuse(false, text);
        }
        return if is_review_kind_lane(cfg, lane) {
            refuse(false, format!("unit is in status {}, not awaiting review", u.status.as_str()))
        } else {
            refuse(false, format!("unit is in status {}, not dispatchable", u.status.as_str()))
        };
    }
    if waiting_at_served_review(cfg, lane, u) {
        if !crate::queue::lane_takes_kind(cfg, lane, u) {
            return refuse(true, kind_text(u, lane));
        }
        return match crate::strength::review_bar(cfg, lane, u) {
            None => None,
            Some(crate::strength::ReviewBar::SpotCheck { by }) => refuse(false, format!("awaiting spot check by {by} (D-170)")),
            Some(crate::strength::ReviewBar::SameFamily) => {
                let fams: Vec<String> = cfg.lane_review_families(lane).into_iter().collect();
                refuse(false, format!("not independent: its family ({}) fixed this unit (D-107)", fams.join(", ")))
            }
            Some(crate::strength::ReviewBar::FixerNotListed { fixer }) => refuse(
                false,
                format!(
                    "fixer {fixer} not in review_fixers [{}] (D-169)",
                    lane.review_fixers.as_deref().unwrap_or_default().join(", ")
                ),
            ),
        };
    }
    let held_here = u.lane.as_deref() == Some(lane.name.as_str());
    if !held_here {
        if let Some(other) = crate::engine::holder(cfg, u) {
            return refuse(false, format!("held by lane {other}"));
        }
    }
    if !crate::queue::lane_takes_kind(cfg, lane, u) {
        return refuse(true, kind_text(u, lane));
    }
    if !crate::strength::floor_admits(cfg, lane, u) {
        let s = cfg.lane_strength(lane).map_or_else(|| "unknown".to_string(), crate::strength::score);
        let floor = u.min_strength.map_or_else(|| "-".to_string(), crate::strength::score);
        return refuse(false, format!("lane strength {s} is not above the unit's floor {floor} (D-106)"));
    }
    if let Some(floor) = u.min_strength.filter(|_| !held_here) {
        if !rung.is_some_and(|r| r.admits(lane)) {
            let s = cfg.lane_strength(lane).map_or_else(|| "unknown".to_string(), crate::strength::score);
            let next = rung.map_or_else(|| "-".to_string(), |r| r.lane_list(cfg));
            return refuse(
                false,
                format!(
                    "lane strength {s} is above the floor {} but not on the next rung: {next} (D-148)",
                    crate::strength::score(floor)
                ),
            );
        }
    }
    let single = crate::queue::single(cfg);
    let untiered_ok = single && u.tier.is_none();
    if !held_here && !untiered_ok && !tier_admits(lane, u.tier.as_deref()) && !any_tier_takes(cfg, lane, u) {
        let text = match u.tier.as_deref() {
            Some(t) => format!("tier {t} not in lane tiers [{}]", lane.tiers.join(", ")),
            None => "untiered unit and lane has no any_tier, max_pct or urgent_only".to_string(),
        };
        return refuse(false, text);
    }
    if !single && lane.urgent_only && !u.urgent {
        return refuse(false, "urgent_only lane, unit not urgent".to_string());
    }
    if let Some(m) = lane.max_pct.filter(|_| !single) {
        let p = u.pct.unwrap_or(0.5);
        if p > m {
            return refuse(false, format!("pct {p:.2} > max_pct {m:.2}"));
        }
    }
    None
}

fn kind_text(u: &Unit, lane: &Lane) -> String {
    format!("kind {} not accepted (lane kind {})", u.kind.as_str(), lane.kind)
}

/// Why no enabled lane takes a unit: one line per enabled lane that serves the unit's step, naming
/// its first failing filter, then one summary line. A unit not waiting at a served step gets the
/// status line instead.
fn no_taker_reasons(cfg: &ConfigSet, u: &Unit, rung: Option<&crate::strength::Rung<'_>>) -> String {
    let (step, state) = position(cfg, u);
    let served = state == StepState::Waiting && cfg.lanes.lane.iter().any(|l| serves_step(cfg, l, &step));
    if !served {
        let place = if u.step.is_some() {
            format!("at step {step} in state {state}")
        } else {
            format!("in status {}", u.status.as_str())
        };
        return format!("  no lane takes a unit {place} (see state above)\n");
    }
    let lanes: Vec<&Lane> = cfg.lanes.lane.iter().filter(|l| l.enabled && serves_step(cfg, l, &step)).collect();
    if lanes.is_empty() {
        return format!("  no enabled {step} lane in lanes.toml\n");
    }
    let mut out = String::new();
    let mut all_on_kind = true;
    for lane in &lanes {
        if let Some(r) = take_refusal(cfg, lane, u, rung) {
            all_on_kind &= r.on_kind;
            out.push_str(&format!("  {}: no — {}\n", lane.name, r.text));
        }
    }
    if all_on_kind {
        let example = cfg
            .lanes
            .lane
            .iter()
            .find(|l| !l.enabled && serves_step(cfg, l, &step) && crate::queue::lane_takes_kind(cfg, l, u))
            .map(|l| format!(" (e.g. {})", l.name))
            .unwrap_or_default();
        out.push_str(&format!(
            "  no enabled lane accepts kind {} — enable a {} lane in lanes.toml{example}\n",
            u.kind.as_str(),
            u.kind.as_str(),
        ));
    } else {
        out.push_str(&format!("  no enabled {step} lane can take it; the failing filter per lane is above\n"));
    }
    out
}

fn verdict_for(plan: &Plan, lane: &str, unit: &str) -> String {
    let Some(r) = plan.results.iter().find(|r| r.lane == lane) else {
        return "no result in this plan".to_string();
    };
    if !r.passed {
        return format!("blocked at {}: {}", r.gate, r.reason);
    }
    let on = r.account.as_deref().map(|a| format!(" on {a}")).unwrap_or_default();
    match r.unit.as_deref() {
        Some(u) if u == unit => format!("would start THIS unit{on}"),
        Some(other) => format!("would start {other} first"),
        None => "would start (no unit recorded)".to_string(),
    }
}

/// What a unit is waiting for, by status. Dispatchable states say so; the rest name the lane or
/// person that moves them.
fn status_note(s: UnitStatus) -> String {
    use UnitStatus::*;
    match s {
        Queued | Rework | Retry | Precheck => "dispatchable: a fix lane may start a session on it".into(),
        Fixing => "running: a fix session is on it now".into(),
        Negctl => "running: a negative-control check is on it now".into(),
        InQa | FeatureVerify => "waiting for a review lane (in-qa -> review lanes take it)".into(),
        Reviewing => "running: a review is on it now".into(),
        Escalated => "escalated: waiting for an escalation lane or a human".into(),
        Accepted | Integrating => "accepted: waiting for the merge train".into(),
        PortPending | IntegrationRequest => "waiting for an integration lane".into(),
        Integrated | Dropped => "final: nothing more to dispatch".into(),
        Deferred | Parked | Held => "held: a human or a policy must release it; no lane takes it".into(),
        DriverError | NoResult | BuildFailed | BlockedBuild | BlockedDiagnostic | FrontierExhausted
        | HumanQueue | Exhausted => "stopped: needs a human before any lane takes it".into(),
        Waiting => "waiting: not dispatched in this state (see status_reason)".into(),
    }
}

/// What a pipeline unit is doing at its step, by state. The lanes that serve the step are listed
/// under the unit, so the note says only what the state means.
fn pipeline_state_note(s: StepState) -> String {
    match s {
        StepState::Pending => "pending: not yet waiting at this step".into(),
        StepState::Waiting => "waiting: a lane serving this step may take it".into(),
        StepState::Running => "running: a session for this step is on it now".into(),
        StepState::Held => "held: a human or a policy must release it; no lane takes it".into(),
        StepState::Done => "done at this step: nothing more to dispatch here".into(),
        StepState::Dropped => "dropped: final, nothing more to dispatch".into(),
        StepState::Failed => "failed: needs a human before any lane takes it".into(),
    }
}

// ---------------------------------------------------------------------------------------------
// Slots
// ---------------------------------------------------------------------------------------------

/// The slot picture for one tick: global counts, reserves, slot groups and per-lane occupancy.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SlotsView {
    pub at: DateTime<Utc>,
    /// Live sessions on the configured lanes: the sum of `lanes[].running`.
    pub running: usize,
    /// Starts planned this tick: the sum of `lanes[].planned`.
    pub planned: usize,
    /// Live fix sessions, by role. The cap in `max_concurrent` counts these.
    pub fix_running: usize,
    /// Fix starts planned this tick, by role.
    pub fix_planned: usize,
    pub max_concurrent: u32,
    /// Running plus planned reviews.
    pub reviews: usize,
    pub max_reviews: u32,
    pub review_backlog: u32,
    pub backlog_factor: f64,
    pub backlog_cap: u32,
    pub reserved: Vec<ReservedSlot>,
    pub groups: Vec<GroupSlot>,
    pub lanes: Vec<LaneSlot>,
    /// The memory-budget picture (D-135) while `[admission]` is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission: Option<AdmissionView>,
}

/// What admission sees at the end of the planned tick (D-135).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AdmissionView {
    /// `min(slice …, MemAvailable …) = X GB`.
    pub math: String,
    pub budget_gb: Option<f64>,
    pub running: usize,
    pub running_gb: f64,
    pub planned: usize,
    pub planned_gb: f64,
    /// budget − running − planned.
    pub headroom_gb: Option<f64>,
    pub fix_default_gb: f64,
    pub review_default_gb: f64,
    /// More sessions that fit in the headroom at the default reserves.
    pub more_fix: usize,
    pub more_reviews: usize,
    pub psi_some_avg60: Option<f64>,
    pub psi_threshold: f64,
    pub disk_free_gb: Option<f64>,
    pub disk_reserved_gb: f64,
    pub disk_floor_gb: f64,
    pub ceiling: u32,
    /// (account, sessions running + planned, cap).
    pub accounts: Vec<(String, usize, u32)>,
    /// (lane, reserve GB, where it came from), enabled lanes.
    pub reserves: Vec<(String, f64, String)>,
}

/// The admission picture after `plan`'s starts, or None while `[admission]` is off.
pub fn admission_view(cfg: &ConfigSet, w: &World, plan: &Plan) -> Option<AdmissionView> {
    let a = &cfg.policy.admission;
    if !a.enabled {
        return None;
    }
    let planned: Vec<f64> =
        plan.starts.iter().filter_map(|s| cfg.lane(&s.lane)).map(|l| admission::lane_reserve(cfg, w, l).gb).collect();
    let b = admission::budget(cfg, w, &planned);
    let headroom = b.headroom_gb();
    let disk_reserved: f64 = w
        .running
        .iter()
        .map(|s| admission::disk_reserve(cfg, cfg.lane(&s.lane), s.role))
        .chain(plan.starts.iter().map(|s| admission::disk_reserve(cfg, cfg.lane(&s.lane), s.role)))
        .sum();
    let accounts = a
        .account_caps
        .iter()
        .map(|(acct, &cap)| {
            let n = w.running.iter().filter(|s| s.account.as_deref() == Some(acct)).count()
                + plan.starts.iter().filter(|s| s.account.as_deref() == Some(acct)).count();
            (acct.clone(), n, cap)
        })
        .collect();
    let reserves = cfg
        .lanes
        .lane
        .iter()
        .filter(|l| l.enabled)
        .map(|l| {
            let r = admission::lane_reserve(cfg, w, l);
            (l.name.clone(), r.gb, r.source)
        })
        .collect();
    Some(AdmissionView {
        math: b.math(),
        budget_gb: b.budget_gb,
        running: b.running,
        running_gb: b.running_gb,
        planned: b.planned,
        planned_gb: b.planned_gb,
        headroom_gb: headroom,
        fix_default_gb: a.fix_gb,
        review_default_gb: a.review_gb,
        more_fix: headroom.map_or(0, |h| admission::fits(h, a.fix_gb)),
        more_reviews: headroom.map_or(0, |h| admission::fits(h, a.review_gb)),
        psi_some_avg60: w.resources.psi_some_avg60,
        psi_threshold: a.psi_some_avg60_pct,
        disk_free_gb: w.resources.disk_free_gb,
        disk_reserved_gb: disk_reserved,
        disk_floor_gb: admission::disk_floor(cfg),
        ceiling: admission::fix_ceiling(cfg),
        accounts,
        reserves,
    })
}

/// The admission picture as text lines (`kads slots`, the head of `kads why`).
pub fn admission_lines(v: &AdmissionView, with_reserves: bool) -> Vec<String> {
    let g = admission::gb;
    let mut out = vec![match v.budget_gb {
        Some(b) => format!("admission: budget {} = {}", g(b), v.math),
        None => format!("admission: {}", v.math),
    }];
    let headroom = match v.headroom_gb {
        Some(h) => format!(
            ", headroom {} ({} more fix at {}, {} more reviews at {})",
            g(h),
            v.more_fix,
            g(v.fix_default_gb),
            v.more_reviews,
            g(v.review_default_gb)
        ),
        None => String::new(),
    };
    out.push(format!(
        "  reserved {} by {} running, planned {} ({}){headroom}",
        g(v.running_gb),
        v.running,
        v.planned,
        g(v.planned_gb)
    ));
    let psi = match v.psi_some_avg60 {
        Some(p) if v.psi_threshold > 0.0 => format!("PSI some avg60 {p:.2}% (refuses at {:.2}%)", v.psi_threshold),
        Some(p) => format!("PSI some avg60 {p:.2}% (not checked)"),
        None => "PSI unreadable (not checked)".to_string(),
    };
    let disk = match v.disk_free_gb {
        Some(f) => format!("disk {} free − {} reserved, floor {}", g(f), g(v.disk_reserved_gb), g(v.disk_floor_gb)),
        None => "disk unreadable".to_string(),
    };
    out.push(format!("  {psi}; {disk}; fix ceiling {}", v.ceiling));
    if !v.accounts.is_empty() {
        let parts: Vec<String> = v.accounts.iter().map(|(a, n, c)| format!("{a} {n}/{c}")).collect();
        out.push(format!("  accounts: {}", parts.join(", ")));
    }
    if with_reserves && !v.reserves.is_empty() {
        let parts: Vec<String> = v.reserves.iter().map(|(l, gb, src)| format!("{l} {} ({src})", g(*gb))).collect();
        out.push(format!("  reserves: {}", parts.join("; ")));
    }
    out
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReservedSlot {
    pub kind: String,
    pub reserve: u32,
    /// Live fix sessions of that kind.
    pub running: usize,
    /// Fix starts planned this tick for that kind.
    pub planned: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct GroupSlot {
    pub group: String,
    pub members: Vec<String>,
    /// The first member that occupies the group, or None when the group is free.
    pub holder: Option<Holder>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Holder {
    pub lane: String,
    pub unit: String,
    /// "running", "planned" (started this tick) or "in review".
    pub state: String,
    pub since: DateTime<Utc>,
    pub holds_slot_in_review: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LaneSlot {
    pub lane: String,
    pub max_open: u32,
    /// Live sessions on this lane.
    pub running: usize,
    /// Starts this tick planned on this lane.
    pub planned: usize,
    pub held_in_review: usize,
    pub counts_review: bool,
    /// Running plus planned plus review holds (when the lane holds its slot in review).
    pub occupancy: usize,
}

struct Occupant {
    unit: String,
    since: DateTime<Utc>,
    state: &'static str,
}

/// Live sessions of a lane, then the starts planned this tick.
fn running_of_lane(w: &World, plan: &Plan, lane: &str) -> Vec<Occupant> {
    let live = w.running.iter().filter(|s| s.lane == lane).map(|s| Occupant {
        unit: s.unit.clone(),
        since: s.started,
        state: "running",
    });
    let planned_at = plan.at.unwrap_or(w.now);
    let planned = plan.starts.iter().filter(|s| s.lane == lane).map(|s| Occupant {
        unit: s.unit.clone(),
        since: planned_at,
        state: "planned",
    });
    live.chain(planned).collect()
}

/// Units the lane holds through review (the engine's `held_in_review_like`).
fn review_of_lane(cfg: &ConfigSet, w: &World, lane: &Lane) -> Vec<Occupant> {
    w.units
        .iter()
        .filter(|u| held_in_review_like(cfg, lane, u))
        .map(|u| Occupant { unit: u.id.clone(), since: u.status_since, state: "in review" })
        .collect()
}

fn lane_kind(cfg: &ConfigSet, name: &str) -> Option<LaneKind> {
    cfg.lane(name).map(|l| l.kind)
}

pub fn slots_view(cfg: &ConfigSet, w: &World, plan: &Plan) -> SlotsView {
    let g = &cfg.policy.global;
    let fix_running = w.running.iter().filter(|s| counts_as_work(cfg, &s.lane, s.role)).count();
    let fix_planned = plan.starts.iter().filter(|s| counts_as_work(cfg, &s.lane, s.role)).count();
    let reviews = w.running.iter().filter(|s| counts_as_review(cfg, &s.lane, s.role)).count()
        + plan.starts.iter().filter(|s| counts_as_review(cfg, &s.lane, s.role)).count();

    let reserved = g
        .reserved
        .iter()
        .filter_map(|(key, &reserve)| {
            let kind = LaneKind::from_str(key).ok()?;
            let on_kind = |lane: &str| lane_kind(cfg, lane) == Some(kind);
            let live = w.running.iter().filter(|s| counts_as_work(cfg, &s.lane, s.role) && on_kind(&s.lane)).count();
            let planned = plan.starts.iter().filter(|s| counts_as_work(cfg, &s.lane, s.role) && on_kind(&s.lane)).count();
            Some(ReservedSlot { kind: kind.as_str().to_string(), reserve, running: live, planned })
        })
        .collect();

    let backlog = u32::try_from(w.units.iter().filter(|u| waiting_at_kind(cfg, u, RoleKind::Review)).count())
        .unwrap_or(u32::MAX);
    let backlog_factor = fixer_factor(backlog, &cfg.quotas.autoscale);

    let group_names: BTreeSet<&str> =
        cfg.lanes.lane.iter().map(|l| l.slot_group.as_str()).filter(|g| !g.is_empty()).collect();
    let groups = group_names
        .into_iter()
        .map(|name| {
            let members: Vec<&Lane> = cfg.lanes.lane.iter().filter(|l| l.slot_group == name).collect();
            GroupSlot {
                group: name.to_string(),
                members: members.iter().map(|l| l.name.clone()).collect(),
                holder: members.iter().find_map(|l| holder_of(cfg, w, plan, l)),
            }
        })
        .collect();

    let lanes: Vec<LaneSlot> = cfg
        .lanes
        .lane
        .iter()
        .map(|l| {
            let running = w.running.iter().filter(|s| s.lane == l.name).count();
            let planned = plan.starts.iter().filter(|s| s.lane == l.name).count();
            let held_in_review = review_of_lane(cfg, w, l).len();
            let occupancy = running + planned + if l.holds_slot_in_review { held_in_review } else { 0 };
            LaneSlot {
                lane: l.name.clone(),
                max_open: l.max_open,
                running,
                planned,
                held_in_review,
                counts_review: l.holds_slot_in_review,
                occupancy,
            }
        })
        .collect();

    SlotsView {
        at: w.now,
        running: lanes.iter().map(|l| l.running).sum(),
        planned: lanes.iter().map(|l| l.planned).sum(),
        fix_running,
        fix_planned,
        max_concurrent: admission::fix_ceiling(cfg),
        reviews,
        max_reviews: g.max_reviews,
        review_backlog: backlog,
        backlog_factor,
        backlog_cap: scale(g.max_concurrent, backlog_factor),
        reserved,
        groups,
        lanes,
        admission: admission_view(cfg, w, plan),
    }
}

/// The occupant of a lane's slot, if it holds one: a live or planned session first, then (only
/// when the lane holds its slot in review) a unit in review.
fn holder_of(cfg: &ConfigSet, w: &World, plan: &Plan, lane: &Lane) -> Option<Holder> {
    let running = running_of_lane(w, plan, &lane.name);
    let review = if lane.holds_slot_in_review { review_of_lane(cfg, w, lane) } else { Vec::new() };
    let first = running.into_iter().next().or_else(|| review.into_iter().next())?;
    Some(Holder {
        lane: lane.name.clone(),
        unit: first.unit,
        state: first.state.to_string(),
        since: first.since,
        holds_slot_in_review: lane.holds_slot_in_review,
    })
}

pub fn render_slots(cfg: &ConfigSet, w: &World, plan: &Plan) -> String {
    render_slots_opts(cfg, w, plan, false)
}

/// `render_slots`, with the rank of each planned fix start shown when the ranking is configured or
/// `explain_rank` is set (D-48).
pub fn render_slots_opts(cfg: &ConfigSet, w: &World, plan: &Plan, explain_rank: bool) -> String {
    let v = slots_view(cfg, w, plan);
    let mut out = format!(
        "global: running {} (fix {}/{}), planned {}, reviews {}/{}, review backlog {} (factor {:.2}, cap {})\n",
        v.running,
        v.fix_running,
        v.max_concurrent,
        v.planned,
        v.reviews,
        v.max_reviews,
        v.review_backlog,
        v.backlog_factor,
        v.backlog_cap,
    );
    if let Some(a) = &v.admission {
        for line in admission_lines(a, true) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    if !v.reserved.is_empty() {
        let parts: Vec<String> = v
            .reserved
            .iter()
            .map(|r| format!("{} {} (running {}, planned {})", r.kind, r.reserve, r.running, r.planned))
            .collect();
        out.push_str(&format!("reserved: {}\n", parts.join(", ")));
    }
    for g in &v.groups {
        out.push('\n');
        out.push_str(&format!("group '{}': members [{}]\n", g.group, g.members.join(", ")));
        match &g.holder {
            None => out.push_str("  free\n"),
            Some(h) => {
                let state = if h.state == "in review" {
                    "in review (holds_slot_in_review=true)".to_string()
                } else {
                    h.state.clone()
                };
                out.push_str(&format!("  held by {} unit {} {} since {}\n", h.lane, h.unit, state, fmt_local(h.since)));
            }
        }
    }
    if !v.lanes.is_empty() {
        out.push_str("\nlanes:\n");
        let rows: Vec<Vec<String>> = v
            .lanes
            .iter()
            .map(|l| {
                vec![
                    l.lane.clone(),
                    // 0 is unlimited (D-50).
                    if l.max_open == 0 { "unlimited".to_string() } else { l.max_open.to_string() },
                    l.running.to_string(),
                    l.planned.to_string(),
                    l.held_in_review.to_string(),
                    yes_no(l.counts_review).to_string(),
                    l.occupancy.to_string(),
                ]
            })
            .collect();
        out.push_str(&table(
            &["lane", "max_open", "running", "planned", "held_in_review", "counts_review", "occupancy"],
            &rows,
        ));
    }
    if rank::configured(cfg) || explain_rank {
        let mut lines = Vec::new();
        for start in plan.starts.iter().filter(|s| s.role == LaneRole::Fix) {
            if let Some(text) = rank_text(cfg, w, &start.lane, &start.unit) {
                lines.push(format!("  {} {text}", start.unit));
            }
        }
        if !lines.is_empty() {
            out.push_str("\nplanned starts, ranked:\n");
            for l in lines {
                out.push_str(&format!("{l}\n"));
            }
        }
    }
    out
}

/// The lines `kads plan` and `kads why` print under one planned start: the `any_tier` sentence
/// when the lane took the unit past its tier list (D-49), and its rank when shown (D-48). Empty
/// for a classic start, so classic output does not change.
pub fn start_lines(cfg: &ConfigSet, w: &World, start: &Start, explain_rank: bool) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(note) = any_tier_note(cfg, w, &start.lane, &start.unit) {
        out.push(format!("  {note}"));
    }
    if rank::configured(cfg) || explain_rank {
        if let Some(text) = rank_text(cfg, w, &start.lane, &start.unit) {
            out.push(format!("  {text}"));
        }
    }
    out
}

/// `rank N of M · decided by: <term>=<unit value> (vs <other value>), ...` for a unit among one
/// lane's fix candidates, within its class. The other unit is the next candidate of the class, or
/// the previous one when the unit is last. None when the lane does not rank the unit.
pub fn rank_text(cfg: &ConfigSet, w: &World, lane_name: &str, unit: &str) -> Option<String> {
    let lane = cfg.lane(lane_name)?;
    let (cands, specs) = ranked_candidates(cfg, w, lane);
    rank_in(&cands, &specs, unit)
}

/// `rank_text` over an already computed candidate list.
pub fn rank_in(cands: &[Candidate], specs: &[Spec], unit: &str) -> Option<String> {
    let chosen = cands.iter().find(|c| c.unit == unit)?;
    let in_class: Vec<&Candidate> = cands.iter().filter(|c| c.class == chosen.class).collect();
    let m = in_class.len();
    let n = in_class.iter().position(|c| c.unit == unit)? + 1;
    let head = format!("rank {n} of {m} in {}", chosen.class);
    if m == 1 {
        return Some(format!("{head} · only candidate"));
    }
    let (other, which) = if n < m { (in_class[n], "next") } else { (in_class[n - 2], "previous") };
    let diffs = rank::differing(specs, &chosen.keyed, &other.keyed, 3);
    if diffs.is_empty() {
        return Some(format!("{head} · tie with {which} {} on every term (input order)", other.unit));
    }
    let parts: Vec<String> = diffs.iter().map(|(t, a, b)| format!("{t}={a} (vs {b})")).collect();
    Some(format!("{head} · decided by: {} · {which} {}", parts.join(", "), other.unit))
}

/// Plain columns, two spaces apart, each line indented by two.
fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.chars().count());
            }
        }
    }
    let mut out = String::new();
    let mut line = |cells: &[String]| {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{:<width$}", c, width = widths.get(i).copied().unwrap_or(0)))
            .collect();
        out.push_str(&format!("  {}\n", parts.join("  ").trim_end()));
    };
    let header: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    line(&header);
    for row in rows {
        line(row);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------------

/// The plan as JSON: `at`, `results` (one GateResult per lane, in evaluation order) and `starts`.
/// Keys and field names are fixed; a consumer may rely on them.
pub fn plan_json(plan: &Plan) -> Value {
    json!({
        "at": plan.at,
        "results": plan.results,
        "starts": plan.starts,
    })
}

/// A compact summary of the world a plan was judged on.
pub fn world_summary(w: &World) -> Value {
    let mut by_status: BTreeMap<&str, usize> = BTreeMap::new();
    for u in &w.units {
        *by_status.entry(u.status.as_str()).or_default() += 1;
    }
    json!({
        "at": w.now,
        "units": w.units.len(),
        "units_by_status": by_status,
        "running": w.running.len(),
        "rests": w.rests.len(),
        "resources": {
            "ram_avail_gb": w.resources.ram_avail_gb,
            "disk_free_gb": w.resources.disk_free_gb,
            "gaming": w.resources.gaming,
        },
    })
}

/// The slot picture as JSON (the same data `render_slots` prints).
pub fn slots_json(cfg: &ConfigSet, w: &World, plan: &Plan) -> Value {
    serde_json::to_value(slots_view(cfg, w, plan)).unwrap_or(Value::Null)
}
