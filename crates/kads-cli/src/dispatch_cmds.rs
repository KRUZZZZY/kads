//! `kads why`, `kads slots` and `kads plan`: explain and shadow-run one dispatch tick. Nothing here
//! writes to the store except `kads plan --record`.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::{EventRecord, SessionRecord, Unit};
use kads_core::timeutil::fmt_local_full;
use kads_dispatch::explain::{render_slots_opts, render_unit_opts, start_lines};
use kads_dispatch::rank;
use kads_dispatch::{evaluate, plan_json, ranked_candidates, render_why, slots_json, world_summary, Plan, World};
use kads_store::Store;
use serde_json::json;

use crate::ctx::Ctx;

/// Arguments of `kads why`.
#[derive(Debug, Default)]
pub struct WhyOpts {
    pub lane: Option<String>,
    pub unit: Option<String>,
    pub train: bool,
    pub all: bool,
    pub json: bool,
    /// Show the rank of the unit under `--unit` even when no `[ranking]` is configured (D-48).
    pub explain_rank: bool,
}

/// The clock a command judges at: `--now` when given (RFC 3339), else the real time.
pub fn parse_now(now: Option<&str>) -> Result<DateTime<Utc>> {
    match now {
        None => Ok(Utc::now()),
        Some(s) => DateTime::parse_from_rfc3339(s)
            .map(|t| t.with_timezone(&Utc))
            .with_context(|| format!("--now '{s}' is not an RFC 3339 time")),
    }
}

/// The status cell of `kads unit list`: `<step>:<state>` for a pipeline unit (one with an explicit
/// step), the classic status otherwise.
pub fn unit_status_cell(set: &ConfigSet, u: &Unit) -> String {
    if u.step.is_some() {
        let (step, state) = kads_dispatch::position::position(set, u);
        format!("{step}:{state}")
    } else {
        u.status.to_string()
    }
}

fn open(ctx: &Ctx) -> Result<(ConfigSet, Store)> {
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    Ok((set, store))
}

/// [`open`] for the read-only views (`why`, `slots`, `rank`): unknown keys are warnings (D-117).
fn open_for_reading(ctx: &Ctx) -> Result<(ConfigSet, Store)> {
    let set = ctx.load_for_reading().map_err(|errs| anyhow::anyhow!(crate::ctx::format_errors(&errs)))?;
    let store = ctx.open_store(&set)?;
    Ok((set, store))
}

/// The world at `now`, and the plan a tick would make on it. Reads only.
pub(crate) fn tick(set: &ConfigSet, store: &Store, now: DateTime<Utc>) -> Result<(World, Plan)> {
    tick_with(set, store, now, trains_from_lock(store), Vec::new())
}

/// 1 when the store's train lock is held by a live process, else 0. The supervisor knows its own
/// trains; a read-only view (`why`, `slots`, `plan`) learns of them here, so admission's train
/// reserve (D-135) and the build pool read the same in both.
fn trains_from_lock(store: &Store) -> usize {
    match store.kv_get(kads_train::train::LOCK_KEY) {
        Ok(Some(v)) if kads_train::train::lock_owner(&v) == kads_train::train::LockOwner::Alive => 1,
        _ => 0,
    }
}

/// `tick`, with the merge trains the supervisor has running (D-66) and the sessions it has
/// dispatched that have no session record yet (`in_flight`: the unit is being claimed or its tree
/// prepared, D-74). The store knows of neither, so only the supervisor can pass them in. The
/// in-flight sessions count as running, so every cap (`max_concurrent`, `max_open`, model slots,
/// pace) holds their slots from dispatch on.
pub(crate) fn tick_with(
    set: &ConfigSet,
    store: &Store,
    now: DateTime<Utc>,
    build_trains: usize,
    in_flight: Vec<SessionRecord>,
) -> Result<(World, Plan)> {
    // The Terra sweep gate (D-57) reaches dispatch as a signal set by the shared world loader (D-60).
    let mut w = kads_train::sweep::dispatch_world(set, store, now, kads_ui::live_resources(set))?;
    w.build_trains = build_trains;
    // The world already holds what the supervisor published; add only what it has not seen.
    for rec in in_flight {
        if !w.running.iter().any(|r| kads_dispatch::world::same_session(r, &rec)) {
            w.running.push(rec);
        }
    }
    let plan = evaluate(set, &w);
    Ok((w, plan))
}

pub fn why(ctx: &Ctx, now_arg: Option<&str>, opts: &WhyOpts) -> Result<i32> {
    if opts.train {
        return crate::ops_cmds::why_train(ctx, now_arg);
    }
    let (set, store) = open_for_reading(ctx)?;
    if let Some(lane) = &opts.lane {
        if set.lane(lane).is_none() {
            eprintln!("no lane named '{lane}' in lanes.toml");
            return Ok(1);
        }
    }
    let now = parse_now(now_arg)?;
    let (w, plan) = tick(&set, &store, now)?;
    if opts.json {
        let v = json!({ "plan": plan_json(&plan), "world_summary": world_summary(&w) });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if let Some(unit) = &opts.unit {
        if !w.units.iter().any(|u| &u.id == unit) {
            eprintln!("no unit named '{unit}' in the store");
            return Ok(1);
        }
        print!("{}", render_unit_opts(&set, &w, &plan, unit, opts.explain_rank));
        if let Some(record) = store.get_unit(unit)? {
            if let Some(section) = crate::pipeline_cmds::step_section(&store, &set, &record)? {
                print!("{section}");
            }
        }
    } else {
        print!("{}", render_why(&set, &w, &plan, opts.lane.as_deref(), opts.all));
    }
    Ok(0)
}

pub fn slots(ctx: &Ctx, now_arg: Option<&str>, json: bool, explain_rank: bool) -> Result<i32> {
    let (set, store) = open_for_reading(ctx)?;
    let now = parse_now(now_arg)?;
    let (w, plan) = tick(&set, &store, now)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&slots_json(&set, &w, &plan))?);
    } else {
        print!("{}", render_slots_opts(&set, &w, &plan, explain_rank));
    }
    Ok(0)
}

/// `kads rank`: the ranked fix candidates of each enabled lane (or of `lane`), in the order the lane
/// takes them: class first, then the ranking's terms (D-48). Read-only.
pub fn rank(ctx: &Ctx, now_arg: Option<&str>, lane: Option<&str>, limit: usize) -> Result<i32> {
    let (set, store) = open_for_reading(ctx)?;
    let now = parse_now(now_arg)?;
    let w = kads_train::sweep::dispatch_world(&set, &store, now, kads_ui::live_resources(&set))?;
    if let Some(name) = lane {
        if set.lane(name).is_none() {
            eprintln!("no lane named '{name}' in lanes.toml");
            return Ok(1);
        }
    }
    let lanes: Vec<&kads_core::config::lanes::Lane> = set
        .lanes
        .lane
        .iter()
        .filter(|l| lane.map_or(l.enabled, |n| l.name == n))
        .collect();
    let ranking = if rank::configured(&set) {
        "configured [ranking]"
    } else {
        "default D-15 order"
    };
    for l in lanes {
        let (cands, specs) = ranked_candidates(&set, &w, l);
        println!("lane {} · {} fix candidate(s) · {ranking}: {}", l.name, cands.len(), rank::describe(&specs));
        if cands.is_empty() {
            println!("  (no candidates)");
            continue;
        }
        for (i, c) in cands.iter().take(limit).enumerate() {
            let values: Vec<String> = specs
                .iter()
                .zip(&c.keyed.shown)
                .map(|(s, v)| format!("{}={v}", s.term.name()))
                .collect();
            println!("  {:>3}  {:<16} {}  {}", i + 1, c.class, c.unit, values.join(" "));
        }
        if cands.len() > limit {
            println!("  ... {} more (raise --limit)", cands.len() - limit);
        }
    }
    Ok(0)
}

/// A shadow tick. Prints the starts it would make. With `record`, stores the tick's gate results
/// and appends one dispatch event whose data is the plan.
pub fn plan(ctx: &Ctx, now_arg: Option<&str>, json: bool, record: bool, explain_rank: bool) -> Result<i32> {
    let (set, mut store) = open(ctx)?;
    let now = parse_now(now_arg)?;
    let (w, plan) = tick(&set, &store, now)?;
    let recorded = if record {
        let tick_no = store.record_tick(now, &plan.results)?;
        let summary = format!("shadow plan: {} starts", plan.starts.len());
        let event = EventRecord::new(EventKind::Dispatch, "plan", summary).at(now).data(plan_json(&plan));
        store.append_event(&event)?;
        Some(tick_no)
    } else {
        None
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&plan_json(&plan))?);
        return Ok(0);
    }
    println!("shadow plan at {}", fmt_local_full(now));
    for s in &plan.starts {
        let via = if s.via_failover { " (via failover)" } else { "" };
        println!("would start {} on {} as {}{via}", s.unit, s.lane, s.account.as_deref().unwrap_or("-"));
        for line in start_lines(&set, &w, s, explain_rank) {
            println!("{line}");
        }
    }
    // The advisory line (D-81) for each lane whose sweep gate would hold it under enforce mode.
    // One line for the whole plan: the text is the same for every lane, so it is not repeated per lane.
    let advised: Vec<&str> = plan.results.iter().filter_map(kads_dispatch::explain::advisory_text).collect();
    if let Some(line) = advised.first() {
        println!("note ({} lane{}): {line}", advised.len(), if advised.len() == 1 { "" } else { "s" });
    }
    let n = plan.starts.len();
    println!("{n} start{}", if n == 1 { "" } else { "s" });
    match recorded {
        Some(tick_no) => println!("recorded tick {tick_no}; 1 dispatch event appended"),
        None => println!("shadow mode: nothing written (pass --record to store this tick)"),
    }
    Ok(0)
}
