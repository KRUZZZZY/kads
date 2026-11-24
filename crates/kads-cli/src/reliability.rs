//! Stall detection (D-45). Once per supervisor cycle, after dispatch, this asks whether work is
//! waiting while a lane could take it and nothing has started for `[reliability].stall_after`.
//! When that holds it writes one `stall` event, names every free lane's blocking gate, and attaches
//! the full `kads why` text. A notice goes out once per distinct reason set; when the state clears,
//! a `recovered` event and one notice follow. Read-mostly: the only writes are events and the kv
//! keys below.
//!
//! Self-recovery (REL-b, D-46) runs before dispatch in the same cycle: [`recover`] clears expired
//! blocks, rests and holds, re-verifies identity blocks, and reconciles sessions whose process is
//! gone. Each such change writes its own event.
//!
//! Definitions, all evaluated at the cycle's clock:
//!
//! * READY: units waiting at a step that some enabled lane serves (`position::waiting_at_served_step`).
//! * FREE: enabled lanes whose occupancy is below `max_open` (`slots_view`).
//! * WATCHING: READY > 0 and FREE > 0. The watch clock (kv `stall.watch_since`) starts the first
//!   cycle WATCHING holds and is cleared whenever it does not.
//! * LAST: the later of the watch clock and the newest session start (or dispatch).
//! * STALLED: WATCHING and now - LAST >= `stall_after`.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, LaneRole, Severity, StepState, UnitStatus};
use kads_core::records::{EventRecord, SessionRecord, Unit};
use kads_core::timeutil::fmt_duration;
use kads_dispatch::position::waiting_at_served_step;
use kads_dispatch::{render_why, slots_view, Plan, World};
use kads_job::{ledger, pipeline};
use kads_quota::clear_limits;
use kads_store::{EventFilter, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::dispatch_cmds::tick;
use crate::runners::account_spec;

/// kv key: when the current WATCHING window began (RFC 3339). Absent when not WATCHING.
const WATCH_KEY: &str = "stall.watch_since";
/// kv key: the open stall, as JSON ([`StallState`]). Absent when no stall is open.
const STATE_KEY: &str = "stall.state";
/// Reason used when no free lane has a gate result that explains why nothing started.
const UNEXPLAINED: &str = "unexplained: no gate blocks and nothing started";
/// Reason used when a free lane would start but nothing was launched.
const PLANNED_NOT_LAUNCHED: &str = "dispatch planned starts but none launched";
/// Gate reasons are cut to this many characters in the reason set and the notice.
const REASON_CHARS: usize = 160;

/// The open stall. `key` is the hash of `reasons`; `notified` holds the keys already sent in this
/// stall, so a return to an earlier reason set does not send a second notice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StallState {
    pub since: DateTime<Utc>,
    pub key: String,
    pub reasons: Vec<String>,
    pub notified: Vec<String>,
    /// When the last `stall` event of this stall was written (D-121 event noise): inside one open
    /// stall a changed reason set writes a new event at most once per `stall_after`. Absent in a
    /// state saved before this field: the stall's start stands in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<DateTime<Utc>>,
}

/// Whether a changed reason set inside the open stall `state` may write a new event at `now`.
fn event_due(state: &StallState, now: DateTime<Utc>, every: chrono::Duration) -> bool {
    now - state.last_event.unwrap_or(state.since) >= every
}

/// A refusal that is a wait by design: the owner's pause, a provider's start gap (D-154: a session
/// started on it moments ago, and the gap clears by itself), or (while sessions run) every slot or
/// the admission budget in use (D-135). A memory budget that refuses with nothing running is not: it
/// can never admit, which is a stall worth a notice.
fn waits_by_design(gate: &str, running: usize) -> bool {
    match gate {
        // D-162: an infra hold clears by itself and sent its own notice when it was set.
        "pause_window" | "start_gap" | "infra_hold" => true,
        "global_cap" | "band_capacity" | "memory_budget" | "memory_pressure" | "account_cap" | "outside_ceiling"
        | "band_floor" => running > 0 || gate == "global_cap" || gate == "band_capacity",
        _ => false,
    }
}

/// Run the detector for one cycle at `now`. Called after dispatch, before the notice hook.
pub fn check_stalls(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> anyhow::Result<()> {
    let cfg = &set.policy.reliability;
    let (world, plan) = tick(set, store, now)?;
    let ready = ready_count(set, &world);
    let free = free_lanes(set, &world, &plan);
    // Work that waits because the owner paused dispatch, or because every slot is in use, is not a
    // stall: nothing is wrong and nobody needs to act. Only a wait with some other cause is watched.
    let by_design = !free.is_empty()
        && free.iter().all(|name| {
            plan.results
                .iter()
                .find(|r| &r.lane == name)
                .is_some_and(|r| !r.passed && waits_by_design(&r.gate, world.running.len()))
        });
    let watching = ready > 0 && !free.is_empty() && !by_design;

    if !watching {
        store.kv_delete(WATCH_KEY)?;
    } else if store.kv_get(WATCH_KEY)?.is_none() {
        store.kv_set(WATCH_KEY, &now.to_rfc3339(), now)?;
    }
    let watch_since = match store.kv_get(WATCH_KEY)? {
        Some(text) => DateTime::parse_from_rfc3339(&text).ok().map(|t| t.with_timezone(&Utc)),
        None => None,
    };
    let last = [watch_since, store.last_session_start(None)?].into_iter().flatten().max();
    let stalled = watching && last.is_some_and(|l| now - l >= cfg.stall_after());
    let open = load_state(store)?;

    if !stalled {
        if let Some(state) = open {
            recovered(store, set, &state, now)?;
            store.kv_delete(STATE_KEY)?;
        }
        return Ok(());
    }
    let since = last.unwrap_or(now);
    let reasons = reason_set(store, &plan, &free)?;
    let key = reason_key(&reasons);
    // A new stall, or a changed reason set inside the open stall (which keeps its start time).
    let mut state = match open {
        None => StallState { since, key: key.clone(), reasons: reasons.clone(), notified: Vec::new(), last_event: None },
        Some(s) if s.key == key => return Ok(()),
        // A changed reason set soon after the last event: remembered, not written (the 180 stall
        // events a day of 2026-11-20 were mostly this churn).
        Some(s) if !event_due(&s, now, cfg.stall_after()) => {
            return save_state(store, &StallState { key, reasons, ..s }, now);
        }
        Some(s) => StallState { key: key.clone(), reasons: reasons.clone(), ..s },
    };
    state.last_event = Some(now);

    let summary = stall_summary(now - state.since, ready, free.len(), &reasons);
    let why = render_why(set, &world, &plan, None, false);
    store.append_event(
        &EventRecord::new(EventKind::Stall, "supervisor", summary.clone()).at(now).data(json!({
            "ready": ready,
            "free_lanes": free,
            "since": state.since.to_rfc3339(),
            "reasons": reasons,
            "why": why,
        })),
    )?;
    if cfg.notify_stalls && !state.notified.contains(&key) {
        notice(store, "stall", &summary, now)?;
        state.notified.push(key);
    }
    save_state(store, &state, now)
}

/// READY: units waiting at a step some enabled lane serves.
fn ready_count(set: &ConfigSet, world: &World) -> usize {
    world
        .units
        .iter()
        .filter(|u| set.lanes.lane.iter().any(|l| l.enabled && waiting_at_served_step(set, l, u)))
        .count()
}

/// FREE: names of enabled lanes whose occupancy is below `max_open` (always, when it is 0), in
/// config order.
fn free_lanes(set: &ConfigSet, world: &World, plan: &Plan) -> Vec<String> {
    let slots = slots_view(set, world, plan);
    set.lanes
        .lane
        .iter()
        .filter(|l| l.enabled)
        .filter(|l| {
            let occupancy = slots.lanes.iter().find(|s| s.lane == l.name).map_or(0, |s| s.occupancy);
            l.has_open_slot(occupancy)
        })
        .map(|l| l.name.clone())
        .collect()
}

/// The reason set: sorted, unique `gate: reason` for each free lane whose gate blocked it. A free
/// lane whose gate passed would start but did not launch: that is named, with the supervisor's last
/// start failures. An empty set becomes [`UNEXPLAINED`].
fn reason_set(store: &Store, plan: &Plan, free: &[String]) -> anyhow::Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut planned = false;
    for name in free {
        match plan.results.iter().find(|r| &r.lane == name) {
            Some(r) if !r.passed => out.push(format!("{}: {}", r.gate, cut(&r.reason, REASON_CHARS))),
            Some(_) => planned = true,
            None => {}
        }
    }
    if planned {
        out.push(PLANNED_NOT_LAUNCHED.to_string());
        let failures = store.events(&EventFilter {
            kind: Some(EventKind::Supervisor),
            limit: Some(20),
            ..EventFilter::default()
        })?;
        for e in failures.iter().filter(|e| e.summary.contains("cannot start") || e.summary.contains("failed")) {
            out.push(format!("supervisor: {}", cut(&e.summary, REASON_CHARS)));
        }
    }
    out.sort();
    out.dedup();
    if out.is_empty() {
        out.push(UNEXPLAINED.to_string());
    }
    Ok(out)
}

/// The identity of a reason set. Counts inside the reasons ("3 fix sessions running", "2476
/// ready") change every few minutes without the cause changing, so every run of digits reads as
/// one `#`: only a different gate or wording is a different reason set.
fn reason_key(reasons: &[String]) -> String {
    let mut hasher = Sha256::new();
    let mut text = String::new();
    let mut in_digits = false;
    for c in reasons.join("\n").chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                text.push('#');
            }
            in_digits = true;
        } else {
            text.push(c);
            in_digits = false;
        }
    }
    hasher.update(text.as_bytes());
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn stall_summary(stalled_for: chrono::Duration, ready: usize, free: usize, reasons: &[String]) -> String {
    let first = reasons.first().map_or("", String::as_str);
    let more = match reasons.len() {
        0 | 1 => String::new(),
        n => format!(" (+{} more)", n - 1),
    };
    let lanes = if free == 1 { "lane" } else { "lanes" };
    format!(
        "KADS stalled {}: {ready} ready, {free} free {lanes} \u{2014} {first}{more}",
        fmt_duration(stalled_for)
    )
}

/// Write the `recovered` event and its notice, for the stall `state` that has just cleared.
fn recovered(store: &Store, set: &ConfigSet, state: &StallState, now: DateTime<Utc>) -> anyhow::Result<()> {
    let stalled_for = now - state.since;
    let summary = format!("KADS recovered after {}", fmt_duration(stalled_for));
    store.append_event(&EventRecord::new(EventKind::Recovered, "supervisor", summary.clone()).at(now).data(
        json!({ "stalled_for": stalled_for.num_seconds(), "reasons": state.reasons }),
    ))?;
    if set.policy.reliability.notify_stalls {
        notice(store, "recovered", &summary, now)?;
    }
    Ok(())
}

/// A pipeline-severity Notify event of `category` (`stall` or `recovered`). The supervisor's notice
/// hook sends it on this cycle, to the targets that take the category (DESIGN-ROLES §10.5).
fn notice(store: &Store, category: &str, summary: &str, now: DateTime<Utc>) -> anyhow::Result<()> {
    store.append_event(
        &EventRecord::new(EventKind::Notify, "supervisor", summary)
            .at(now)
            .data(json!({ "severity": Severity::Pipeline.as_str(), "category": category })),
    )?;
    Ok(())
}

fn load_state(store: &Store) -> anyhow::Result<Option<StallState>> {
    match store.kv_get(STATE_KEY)? {
        Some(text) => Ok(Some(serde_json::from_str(&text)?)),
        None => Ok(None),
    }
}

fn save_state(store: &Store, state: &StallState, now: DateTime<Utc>) -> anyhow::Result<()> {
    store.kv_set(STATE_KEY, &serde_json::to_string(state)?, now)?;
    Ok(())
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let head: String = text.chars().take(max).collect();
        format!("{head}...")
    }
}

// ----- self-recovery (REL-b, D-46) -------------------------------------------------------------

/// Event actor of every self-recovery event.
const ACTOR: &str = "recover";
/// kv prefix: when an identity block was last re-verified (`recover.identity.<account>`).
const IDENTITY_CHECKED: &str = "recover.identity.";
/// kv prefix: when a still-failing identity was last reported (`recover.identity-fail.<account>`).
const IDENTITY_FAILED: &str = "recover.identity-fail.";
/// kv prefix: a hung session already warned about (`hung.<session id>`).
const HUNG: &str = "hung.";
/// Unit data key: the RFC 3339 times of the sessions lost on the unit.
const LOST_KEY: &str = "lost_sessions";
/// Losses of one unit inside this window count toward the hold.
const LOSS_WINDOW_H: i64 = 6;
/// Losses within [`LOSS_WINDOW_H`] that hold the unit.
const LOSSES_TO_HOLD: usize = 2;

/// Whether `pid` is a live kads process: its `/proc/<pid>/cmdline` exists and names kads. Reads
/// /proc only; sends no signal.
pub fn process_alive(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| !raw.is_empty() && String::from_utf8_lossy(&raw).contains("kads"))
        .unwrap_or(false)
}

/// The self-recovery sweep (D-46), run every supervisor cycle before dispatch. Each fault that
/// clears by itself gets an event when it clears: expired blocks, rests and holds, limits a newer
/// sample clears, identity blocks that verify again, and sessions whose process is gone. A lost
/// session is not an attempt; a unit that loses two within six hours is held and noticed.
/// `live` says whether a pid is a live process; the supervisor passes [`process_alive`].
pub fn recover(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    live: &dyn Fn(u32) -> bool,
) -> anyhow::Result<()> {
    recover_with(store, cfg, now, live, &[])
}

/// [`recover`], told which units the caller's own threads are still claiming or preparing
/// (`busy`). Those have no session row yet by design (a prepare build can take an hour), so they
/// are never released as stuck (stream/observe: before this, a prepare longer than
/// `session_lost_after` had its unit released under it and started a second time).
pub fn recover_with(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    live: &dyn Fn(u32) -> bool,
    busy: &[String],
) -> anyhow::Result<()> {
    expire_blocks(store, now)?;
    expire_rests(store, now)?;
    clear_limits(store, cfg, now)?;
    verify_identities(store, cfg, now)?;
    reconcile_sessions(store, cfg, now, live)?;
    release_stuck_running(store, cfg, now, busy)?;
    release_stale_classic(store, cfg, now, busy)?;
    release_expired_holds(store, cfg, now)?;
    Ok(())
}

// ----- after a supervisor died (stream/observe) -------------------------------------------------

/// What a starting supervisor finds left over by one that died, released at once (it owns nothing
/// yet, so nothing running can be its own): the predecessor's in-flight sessions (claimed or being
/// prepared, no session row) go back to where they waited; running session rows owned by a dead
/// process or by this very pid (a reused pid) are lost; a train lock and running sweeps whose
/// owner is gone are released. Each change writes an event. Returns how many records it released.
pub fn recover_after_restart(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    live: &dyn Fn(u32) -> bool,
    adopted: &dyn Fn(&SessionRecord) -> bool,
) -> anyhow::Result<usize> {
    let me = std::process::id();
    let mut released = 0;
    if let Some(prev) = store.published_in_flight()? {
        for e in &prev.entries {
            let Some(unit) = store.get_unit(&e.record.unit)? else { continue };
            let claimed = if unit.pipeline.is_some() {
                unit.state == Some(StepState::Running)
            } else {
                unit.status.is_running()
            };
            let has_row = store
                .sessions_for_unit(&unit.id)?
                .iter()
                .any(|s| s.lane == e.record.lane && s.started >= e.record.started);
            // A session unit the new supervisor adopted is still claiming or preparing (D-115).
            if !claimed || has_row || adopted(&e.record) {
                continue;
            }
            // Claimed after the dispatch: the thread was past its claim, preparing the tree.
            let phase = if unit.updated_at >= e.record.started { "preparing" } else { e.phase.as_str() };
            let outcome = restore_lost(store, cfg, &e.record, unit, now)?;
            store.append_event(
                &EventRecord::new(
                    EventKind::Supervisor,
                    ACTOR,
                    format!(
                        "{} on {} was {} when supervisor pid {} stopped: {outcome}",
                        e.record.unit, e.record.lane, phase, prev.pid
                    ),
                )
                .at(now)
                .lane(e.record.lane.as_str())
                .unit(e.record.unit.as_str())
                .data(json!({ "phase": phase, "pid": prev.pid, "dispatched": e.record.started.to_rfc3339() })),
            )?;
            released += 1;
        }
        store.publish_in_flight(me, &[], now)?;
    }
    // Session rows: a dead owner, or this pid (reused: this process has started nothing yet).
    for s in store.running_sessions()? {
        if s.pid.is_some_and(|p| p == me || !live(p)) {
            lose_session(store, cfg, &s, now)?;
            released += 1;
        }
    }
    released += release_owners(store, now, &|pid| pid != me && live(pid), true)?;
    // A late schedule job of the dead supervisor died with it.
    for (key, _) in store.kv_prefix(kads_ui::health::JOB_LATE_PREFIX)? {
        store.kv_delete(&key)?;
    }
    Ok(released)
}

/// The autopilot's sweep (stream/observe): a train lock or a running sweep whose recorded owner
/// process is gone is released, with an event. A record with no owner is left alone here (it may
/// belong to an older build); a supervisor start releases those. Returns how many it released.
pub fn release_dead_owners(store: &Store, now: DateTime<Utc>, live: &dyn Fn(u32) -> bool) -> anyhow::Result<usize> {
    release_owners(store, now, live, false)
}

fn release_owners(store: &Store, now: DateTime<Utc>, live: &dyn Fn(u32) -> bool, ownerless_too: bool) -> anyhow::Result<usize> {
    let mut released = 0;
    if let Some(lock) = store.kv_get(kads_train::train::LOCK_KEY)? {
        let pid = lock.split_whitespace().next().and_then(|p| p.parse::<u32>().ok());
        let dead = match pid {
            Some(p) => !live(p),
            None => ownerless_too,
        };
        if dead {
            store.kv_delete(kads_train::train::LOCK_KEY)?;
            store.append_event(
                &EventRecord::new(
                    EventKind::Supervisor,
                    ACTOR,
                    format!("train lock '{lock}' released: its owner process is gone; the train is due again"),
                )
                .at(now),
            )?;
            released += 1;
        }
    }
    for (rec, owner) in kads_train::sweep::running_records(store)? {
        let dead = match owner {
            Some(p) => !live(p),
            None => ownerless_too,
        };
        if !dead {
            continue;
        }
        kads_train::sweep::release_record(store, &rec, now)?;
        let who = owner.map_or_else(|| "no owner recorded".to_string(), |p| format!("owner pid {p} is gone"));
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                ACTOR,
                format!("sweep {} for {} was running ({who}); marked error, the sweep job runs it again", rec.kind, rec.train),
            )
            .at(now),
        )?;
        released += 1;
    }
    Ok(released)
}

/// After a session thread panicked: its running session rows (this lane and unit, started at or
/// after the dispatch) are finished as lost, and a unit it had claimed goes back to where it waited
/// (or is held after a second loss), as for any lost session. Returns what was done, for the event.
pub fn release_after_panic(
    store: &mut Store,
    cfg: &ConfigSet,
    lane: &str,
    unit: &str,
    dispatched: DateTime<Utc>,
    now: DateTime<Utc>,
) -> anyhow::Result<String> {
    let rows: Vec<SessionRecord> = store
        .running_sessions()?
        .into_iter()
        .filter(|s| s.lane == lane && s.unit == unit && s.started >= dispatched)
        .collect();
    if !rows.is_empty() {
        for s in &rows {
            lose_session(store, cfg, s, now)?;
        }
        return Ok(format!("{} session row(s) finished as lost and the unit released", rows.len()));
    }
    let Some(u) = store.get_unit(unit)? else {
        return Ok("unit is not in the store".to_string());
    };
    let claimed = if u.pipeline.is_some() { u.state == Some(StepState::Running) } else { u.status.is_running() };
    if !claimed || u.updated_at < dispatched {
        return Ok("nothing was claimed".to_string());
    }
    let stand_in = SessionRecord {
        id: 0,
        unit: unit.to_string(),
        lane: lane.to_string(),
        role: cfg.lane(lane).map_or(LaneRole::Fix, |l| l.role),
        purpose: "dispatched".into(),
        account: None,
        model: String::new(),
        adapter: String::new(),
        started: dispatched,
        finished: None,
        state: "running".into(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: Some(std::process::id()),
        detail: String::new(),
    };
    restore_lost(store, cfg, &stand_in, u, now)
}

/// Remove each account block whose `until` has passed. Identity blocks have no expiry and are
/// left to [`verify_identities`].
fn expire_blocks(store: &Store, now: DateTime<Utc>) -> anyhow::Result<()> {
    for b in store.blocks()? {
        if b.kind == BlockKind::Identity || !b.until.is_some_and(|u| u <= now) {
            continue;
        }
        store.clear_block(&b.account, b.kind, b.window)?;
        let kind = if matches!(b.kind, BlockKind::Limit | BlockKind::Brake) {
            EventKind::Limit
        } else {
            EventKind::Supervisor
        };
        store.append_event(
            &EventRecord::new(kind, ACTOR, format!("{} on {} expired (was: {})", b.kind, b.account, b.reason))
                .at(now)
                .account(b.account.clone()),
        )?;
    }
    Ok(())
}

/// Remove each rest whose `until` has passed.
fn expire_rests(store: &Store, now: DateTime<Utc>) -> anyhow::Result<()> {
    for r in store.rests()? {
        if r.until > now {
            continue;
        }
        store.clear_rest(&r.target)?;
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                ACTOR,
                format!("rest on {} expired (was: {})", r.target, r.reason),
            )
            .at(now),
        )?;
    }
    Ok(())
}

/// Re-run the account check for each identity block, at most every 15 minutes. A passing check
/// clears the block; a failing one keeps it and is reported at most once an hour. No session is
/// started.
fn verify_identities(store: &Store, cfg: &ConfigSet, now: DateTime<Utc>) -> anyhow::Result<()> {
    for b in store.blocks()?.into_iter().filter(|b| b.kind == BlockKind::Identity) {
        let checked_key = format!("{IDENTITY_CHECKED}{}", b.account);
        if kv_time(store, &checked_key)?.is_some_and(|t| now - t < Duration::minutes(15)) {
            continue;
        }
        store.kv_set(&checked_key, &now.to_rfc3339(), now)?;
        let Some(spec) = account_spec(cfg, &b.account) else {
            continue;
        };
        let failed_key = format!("{IDENTITY_FAILED}{}", b.account);
        match kads_adapters::check_account(&spec) {
            Ok(_) => {
                store.clear_block(&b.account, BlockKind::Identity, b.window)?;
                store.kv_delete(&failed_key)?;
                store.append_event(
                    &EventRecord::new(
                        EventKind::Supervisor,
                        ACTOR,
                        format!("identity verified again on {}: block cleared", b.account),
                    )
                    .at(now)
                    .account(b.account.clone()),
                )?;
            }
            Err(e) => {
                let due = match kv_time(store, &failed_key)? {
                    None => true,
                    Some(t) => now - t >= Duration::hours(1),
                };
                if due {
                    store.kv_set(&failed_key, &now.to_rfc3339(), now)?;
                    store.append_event(
                        &EventRecord::new(
                            EventKind::Supervisor,
                            ACTOR,
                            format!("identity still failing on {}: {e}", b.account),
                        )
                        .at(now)
                        .account(b.account.clone()),
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Reconcile the running session rows. A session whose owner process is gone is lost: it is
/// finished as `lost`, its ledger rows are cancelled, and its unit goes back to where it waited.
/// A session without a pid counts as gone once it is older than `session_lost_after`. A live one
/// is only checked for hanging.
fn reconcile_sessions(
    store: &mut Store,
    cfg: &ConfigSet,
    now: DateTime<Utc>,
    live: &dyn Fn(u32) -> bool,
) -> anyhow::Result<()> {
    let lost_after = cfg.policy.reliability.session_lost_after();
    for s in store.running_sessions()? {
        let alive = match s.pid {
            Some(pid) => live(pid),
            None => now - s.started <= lost_after,
        };
        if alive {
            warn_if_hung(store, cfg, &s, now)?;
        } else {
            lose_session(store, cfg, &s, now)?;
        }
    }
    Ok(())
}

/// Record one lost session: finish its row, cancel its ledger rows, restore or hold its unit,
/// and write the event that says what was done.
fn lose_session(store: &mut Store, cfg: &ConfigSet, s: &SessionRecord, now: DateTime<Utc>) -> anyhow::Result<()> {
    let owner = s.pid.map_or_else(|| "none".to_string(), |p| p.to_string());
    store.finish_session(
        s.id,
        "lost",
        None,
        now,
        None,
        None,
        None,
        &format!("owner pid {owner} is gone; not counted as an attempt"),
    )?;
    let cancelled = match &s.run_dir {
        Some(dir) => ledger::cancel_run(store, dir)?,
        None => 0,
    };
    let outcome = match store.get_unit(&s.unit)? {
        Some(unit) => restore_lost(store, cfg, s, unit, now)?,
        None => "unit is not in the store".to_string(),
    };
    store.append_event(
        &EventRecord::new(
            EventKind::Supervisor,
            ACTOR,
            format!("session {} on {} lost (owner pid {owner} is gone): {outcome}", s.id, s.unit),
        )
        .at(now)
        .lane(s.lane.as_str())
        .unit(s.unit.as_str())
        .data(json!({
            "session": s.id,
            "pid": s.pid,
            "run_dir": s.run_dir,
            "cancelled_ledger_rows": cancelled,
        })),
    )?;
    Ok(())
}

/// Put a lost session's unit back to the position it waited at, or hold it after the second loss
/// inside the window. Returns the outcome text for the event. A unit that is no longer running,
/// or that another live session still runs, is left as it is.
fn restore_lost(
    store: &mut Store,
    cfg: &ConfigSet,
    s: &SessionRecord,
    mut unit: Unit,
    now: DateTime<Utc>,
) -> anyhow::Result<String> {
    if store.running_sessions()?.iter().any(|r| r.unit == unit.id) {
        return Ok("another session still runs on the unit; left as it is".to_string());
    }
    let pipelined = unit.pipeline.is_some();
    let running_here = if pipelined {
        unit.state == Some(StepState::Running) && unit.step.is_some()
    } else {
        unit.status.is_running()
    };
    if !running_here {
        return Ok(format!("unit is {}; left as it is", unit.status));
    }

    let losses = record_loss(store, &mut unit, now)?;
    let run_dir = s.run_dir.clone().unwrap_or_else(|| "-".to_string());
    if losses >= LOSSES_TO_HOLD {
        let reason = format!("session lost twice (crash or kill?) \u{2014} inspect {run_dir}");
        if pipelined {
            let step = unit.step.clone().unwrap_or_default();
            pipeline::place_at(store, cfg, &unit.id, &step, StepState::Held, None, &reason, now)?;
        } else {
            ledger::hold(store, &unit.id, UnitStatus::Held, &reason, None, now)?;
        }
        store.append_event(
            &EventRecord::new(EventKind::Notify, ACTOR, format!("{} held: {reason}", unit.id))
                .at(now)
                .unit(unit.id.as_str())
                .data(json!({ "severity": Severity::Pipeline.as_str(), "category": "pipeline" })),
        )?;
        return Ok(format!("unit held: {reason}"));
    }

    let reason = "session lost (owner process gone); back to waiting, not an attempt";
    if pipelined {
        let step = unit.step.clone().unwrap_or_default();
        pipeline::place_at(store, cfg, &unit.id, &step, StepState::Waiting, None, reason, now)?;
        Ok(format!("back to waiting at {step}"))
    } else {
        let fallback = if s.role == LaneRole::Review { UnitStatus::InQa } else { UnitStatus::Queued };
        let back = previous_status(store, &unit.id, unit.status)?.unwrap_or(fallback);
        store.set_status(&unit.id, back, reason, ACTOR, now)?;
        Ok(format!("back to {back}"))
    }
}

/// Count the unit's losses inside the window, with this one added, and store the times.
fn record_loss(store: &Store, unit: &mut Unit, now: DateTime<Utc>) -> anyhow::Result<usize> {
    let mut times: Vec<DateTime<Utc>> = unit
        .data
        .get(LOST_KEY)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc))
        .filter(|t| now - *t <= Duration::hours(LOSS_WINDOW_H))
        .collect();
    times.push(now);
    if !unit.data.is_object() {
        unit.data = json!({});
    }
    unit.data[LOST_KEY] = json!(times.iter().map(|t| t.to_rfc3339()).collect::<Vec<String>>());
    store.upsert_unit(unit)?;
    Ok(times.len())
}

/// The status a unit had before it was last claimed into `current`, from its newest status event
/// (a claim records `from`). None when there is no such event or the previous status was running.
fn previous_status(store: &Store, unit: &str, current: UnitStatus) -> anyhow::Result<Option<UnitStatus>> {
    let events = store.events(&EventFilter {
        kind: Some(EventKind::UnitStatus),
        unit: Some(unit.to_string()),
        ..EventFilter::default()
    })?;
    let from = events
        .iter()
        .rev()
        .find(|e| e.data.get("to").and_then(Value::as_str) == Some(current.as_str()))
        .and_then(|e| e.data.get("from").and_then(Value::as_str))
        .and_then(|t| t.parse::<UnitStatus>().ok());
    Ok(from.filter(|s| !s.is_running()))
}

/// A session that is alive but has written nothing to its log for twice its provider's `quiet_s`
/// is hanging. The adapter watchdog owns that case, so this only records one warning per session.
/// The silence is measured from the log's last write or the session start, whichever is later.
fn warn_if_hung(store: &Store, cfg: &ConfigSet, s: &SessionRecord, now: DateTime<Utc>) -> anyhow::Result<()> {
    let Some(provider) = cfg.model_provider(&s.model) else {
        return Ok(());
    };
    if provider.quiet_s == 0 {
        return Ok(());
    }
    let key = format!("{HUNG}{}", s.id);
    if store.kv_get(&key)?.is_some() {
        return Ok(());
    }
    let limit = i64::try_from(provider.quiet_s.saturating_mul(2)).unwrap_or(i64::MAX);
    let since_started = (Utc::now() - s.started).num_seconds();
    let log_age = s
        .run_dir
        .as_ref()
        .and_then(|d| fs::metadata(Path::new(d).join("session.log")).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    let silent = log_age.map_or(since_started, |age| age.min(since_started));
    if silent <= limit {
        return Ok(());
    }
    store.kv_set(&key, &now.to_rfc3339(), now)?;
    store.append_event(
        &EventRecord::new(
            EventKind::Supervisor,
            ACTOR,
            format!(
                "session {} on {} looks hung: no session.log growth for {}; left to the adapter watchdog",
                s.id,
                s.unit,
                fmt_duration(Duration::seconds(silent))
            ),
        )
        .at(now)
        .lane(s.lane.as_str())
        .unit(s.unit.as_str())
        .data(json!({ "level": "warn", "session": s.id, "silent_s": silent })),
    )?;
    Ok(())
}

/// A pipeline unit that is Running with no running session row, for longer than
/// `session_lost_after` since it was last written, goes back to Waiting at its step. This is the
/// state a failed restore leaves behind.
fn release_stuck_running(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>, busy: &[String]) -> anyhow::Result<()> {
    let lost_after = cfg.policy.reliability.session_lost_after();
    let running = store.running_sessions()?;
    // Shared, not copied (D-105): only the few units released are cloned.
    for u in store.units_shared()?.iter() {
        if u.pipeline.is_none() || u.state != Some(StepState::Running) || busy.contains(&u.id) {
            continue;
        }
        if running.iter().any(|s| s.unit == u.id) || now - u.updated_at <= lost_after {
            continue;
        }
        let Some(step) = u.step.clone() else {
            continue;
        };
        pipeline::place_at(
            store,
            cfg,
            &u.id,
            &step,
            StepState::Waiting,
            None,
            "running with no session row; released to waiting",
            now,
        )?;
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                ACTOR,
                format!(
                    "{} at {step} was running with no session for {}; back to waiting",
                    u.id,
                    fmt_duration(now - u.updated_at)
                ),
            )
            .at(now)
            .unit(u.id.as_str()),
        )?;
    }
    Ok(())
}

/// A classic unit in Fixing or Reviewing with no running session row, whose status is older than
/// `session_lost_after`, goes back to Queued (Fixing) or InQa (Reviewing). That is the release of a
/// lost session, not an attempt, so no counter moves. The event says how long it was stuck.
fn release_stale_classic(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>, busy: &[String]) -> anyhow::Result<()> {
    let lost_after = cfg.policy.reliability.session_lost_after();
    let running = store.running_sessions()?;
    for u in store.units_shared()?.iter() {
        if u.pipeline.is_some() || busy.contains(&u.id) {
            continue;
        }
        let back = match u.status {
            UnitStatus::Fixing => UnitStatus::Queued,
            UnitStatus::Reviewing => UnitStatus::InQa,
            _ => continue,
        };
        if running.iter().any(|s| s.unit == u.id) || now - u.status_since <= lost_after {
            continue;
        }
        let mins = (now - u.status_since).num_minutes();
        store.set_status(&u.id, back, &format!("released: no session for {mins} min"), ACTOR, now)?;
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                ACTOR,
                format!("{} released: no session for {mins} min; back to {back}", u.id),
            )
            .at(now)
            .unit(u.id.as_str()),
        )?;
    }
    Ok(())
}

/// A held unit whose `data.hold_until` has passed goes back to waiting: at its step for a
/// pipeline unit, to Queued for a classic one.
fn release_expired_holds(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>) -> anyhow::Result<()> {
    for u in store.units_shared()?.iter() {
        let held = if u.pipeline.is_some() {
            u.state == Some(StepState::Held)
        } else {
            u.status == UnitStatus::Held
        };
        if !held {
            continue;
        }
        let Some(until) = u
            .data
            .get("hold_until")
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
        else {
            continue;
        };
        if until > now {
            continue;
        }
        let back = match (&u.pipeline, &u.step) {
            (Some(_), Some(step)) => {
                pipeline::place_at(store, cfg, &u.id, step, StepState::Waiting, None, "hold expired", now)?;
                format!("waiting at {step}")
            }
            (Some(_), None) => continue,
            (None, _) => {
                store.set_status(&u.id, UnitStatus::Queued, "hold expired", ACTOR, now)?;
                "queued".to_string()
            }
        };
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                ACTOR,
                format!("{} hold expired (hold_until {}); back to {back}", u.id, until.to_rfc3339()),
            )
            .at(now)
            .unit(u.id.as_str()),
        )?;
    }
    Ok(())
}

/// A kv entry read as an RFC 3339 time. None when absent or unreadable.
fn kv_time(store: &Store, key: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
    Ok(store
        .kv_get(key)?
        .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
        .map(|t| t.with_timezone(&Utc)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_admission_budget_waits_by_design_only_while_sessions_run() {
        assert!(waits_by_design("memory_budget", 3));
        assert!(!waits_by_design("memory_budget", 0), "a budget that admits nothing at all is a stall");
        assert!(waits_by_design("global_cap", 0));
        assert!(waits_by_design("pause_window", 0));
        assert!(waits_by_design("start_gap", 0), "D-154: a provider start gap clears by itself");
        assert!(!waits_by_design("quota_window", 5));
    }

    #[test]
    fn empty_reason_set_is_unexplained_and_the_key_is_stable() {
        let store = Store::open_in_memory().unwrap();
        let plan = Plan::default();
        let reasons = reason_set(&store, &plan, &["fixer".to_string()]).unwrap();
        assert_eq!(reasons, vec![UNEXPLAINED.to_string()]);
        assert_eq!(reason_key(&reasons), reason_key(&reasons.clone()));
        assert_ne!(reason_key(&reasons), reason_key(&["x".to_string()]));
    }

    #[test]
    fn counts_inside_reasons_do_not_make_a_new_reason_set() {
        let a = vec!["global_cap: global max_concurrent 3 reached: 3 fix sessions running".to_string()];
        let b = vec!["global_cap: global max_concurrent 3 reached: 12 fix sessions running".to_string()];
        let c = vec!["band_capacity: band 'medium' is at its slots".to_string()];
        assert_eq!(reason_key(&a), reason_key(&b));
        assert_ne!(reason_key(&a), reason_key(&c));
    }

    #[test]
    fn a_changed_reason_set_writes_at_most_one_event_per_stall_after() {
        let t0 = chrono::Utc::now();
        let every = chrono::Duration::minutes(20);
        let mut s = StallState { since: t0, key: "k".into(), reasons: vec![], notified: vec![], last_event: None };
        assert!(!event_due(&s, t0 + chrono::Duration::minutes(5), every), "too soon after the stall opened");
        assert!(event_due(&s, t0 + every, every));
        s.last_event = Some(t0 + every);
        assert!(!event_due(&s, t0 + every + chrono::Duration::minutes(19), every));
        assert!(event_due(&s, t0 + every * 2, every));
        // An old saved state (no last_event) still reads.
        let old: StallState = serde_json::from_str(r#"{"since":"2026-11-20T10:00:00Z","key":"k","reasons":[],"notified":[]}"#).unwrap();
        assert!(old.last_event.is_none());
    }

    #[test]
    fn summary_names_the_first_reason_and_counts_the_rest() {
        let reasons = vec!["a: one".to_string(), "b: two".to_string(), "c: three".to_string()];
        let s = stall_summary(chrono::Duration::minutes(25), 135, 3, &reasons);
        assert_eq!(s, "KADS stalled 25m: 135 ready, 3 free lanes \u{2014} a: one (+2 more)");
    }

    /// A pipeline with one work step, the same shape the supervisor's own tests use.
    fn pipeline_config() -> kads_core::config::ConfigSet {
        const REPO: &str = "[repo]\nname = \"test\"\npath = \"/nonexistent/repo\"\nbase_branch = \"main\"\n\
fix_base = \"main\"\nworktree_root = \"/nonexistent/worktrees\"\n\n[report]\ndir = \"reports\"\n\n\
[product]\ndescription = \"a test product\"\n\n[negctl]\nproduct_globs = [\"src/**\"]\n\
test_globs = [\"tests/**\"]\ntest_command = \"true\"\ntimeout_s = 60\n";
        const ROLES: &str = "[[role]]\nname = \"ask\"\nkind = \"human\"\nengine = \"\"\n\n\
[[role]]\nname = \"gate\"\nkind = \"check\"\nengine = \"internal:negctl\"\n\n\
[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"internal:fix\"\n";
        const PIPELINE: &str = "[pipeline]\nname = \"p\"\nversion = 1\nentry = [\"ask\"]\n\n\
[[step]]\nname = \"ask\"\nrole = \"ask\"\nnext = { \"*\" = \"gate\" }\n\n\
[[step]]\nname = \"gate\"\nrole = \"gate\"\nnext = { \"*\" = \"fix\" }\n\n\
[[step]]\nname = \"fix\"\nrole = \"fix\"\nnext = { \"*\" = \"complete\" }\n";
        let mut sources = std::collections::BTreeMap::new();
        sources.insert("repo.toml".to_string(), REPO.to_string());
        sources.insert("roles.toml".to_string(), ROLES.to_string());
        sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
        kads_core::config::from_sources(std::path::Path::new("."), &sources)
            .unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    #[test]
    fn a_pipeline_unit_stuck_in_running_goes_back_to_waiting_and_a_live_one_does_not() {
        let cfg = pipeline_config();
        let mut store = Store::open_in_memory().unwrap();
        let now = DateTime::parse_from_rfc3339("2026-11-16T12:00:00Z").unwrap().with_timezone(&Utc);
        let running = |id: &str| {
            let mut u = kads_core::records::Unit::new(id, kads_core::model::UnitKind::Feature, "t", now);
            u.pipeline = Some("p".to_string());
            u.step = Some("fix".to_string());
            u.state = Some(StepState::Running);
            u.updated_at = now - Duration::minutes(40);
            u
        };
        store.upsert_unit(&running("STUCK")).unwrap();
        store.upsert_unit(&running("LIVE")).unwrap();
        // LIVE has a running session row whose owner is alive, so it is not stuck.
        store
            .start_session(&SessionRecord {
                id: 0,
                unit: "LIVE".into(),
                lane: "fixer".into(),
                role: LaneRole::Fix,
                purpose: "fix".into(),
                account: None,
                model: "fake-m".into(),
                adapter: "fake".into(),
                started: now - Duration::minutes(40),
                finished: None,
                state: "running".into(),
                rc: None,
                run_dir: None,
                cost_usd: None,
                input_tokens: None,
                output_tokens: None,
                pid: Some(7),
                detail: String::new(),
            })
            .unwrap();

        recover(&mut store, &cfg, now, &|_| true).unwrap();

        assert_eq!(store.get_unit("STUCK").unwrap().unwrap().state, Some(StepState::Waiting));
        assert_eq!(store.get_unit("LIVE").unwrap().unwrap().state, Some(StepState::Running));
        let events = store
            .events(&EventFilter { kind: Some(EventKind::Supervisor), ..EventFilter::default() })
            .unwrap();
        assert!(
            events.iter().any(|e| e.summary.starts_with("STUCK at fix was running with no session")),
            "the release is recorded: {:?}",
            events.iter().map(|e| e.summary.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_classic_unit_stuck_in_fixing_or_reviewing_without_a_session_is_released() {
        let cfg = pipeline_config();
        let mut store = Store::open_in_memory().unwrap();
        let now = DateTime::parse_from_rfc3339("2026-11-16T12:00:00Z").unwrap().with_timezone(&Utc);
        let classic = |id: &str, status: UnitStatus, since: DateTime<Utc>| {
            let mut u = kads_core::records::Unit::new(id, kads_core::model::UnitKind::Bug, "t", now);
            u.status = status;
            u.status_since = since;
            u
        };
        store.upsert_unit(&classic("FIXING", UnitStatus::Fixing, now - Duration::minutes(40))).unwrap();
        store.upsert_unit(&classic("REVIEWING", UnitStatus::Reviewing, now - Duration::minutes(40))).unwrap();
        store.upsert_unit(&classic("FRESH", UnitStatus::Fixing, now - Duration::minutes(5))).unwrap();
        store.upsert_unit(&classic("LIVE", UnitStatus::Fixing, now - Duration::minutes(40))).unwrap();
        store
            .start_session(&SessionRecord {
                id: 0,
                unit: "LIVE".into(),
                lane: "fixer".into(),
                role: LaneRole::Fix,
                purpose: "fix".into(),
                account: None,
                model: "fake-m".into(),
                adapter: "fake".into(),
                started: now - Duration::minutes(40),
                finished: None,
                state: "running".into(),
                rc: None,
                run_dir: None,
                cost_usd: None,
                input_tokens: None,
                output_tokens: None,
                pid: Some(7),
                detail: String::new(),
            })
            .unwrap();

        recover(&mut store, &cfg, now, &|_| true).unwrap();

        assert_eq!(store.get_unit("FIXING").unwrap().unwrap().status, UnitStatus::Queued);
        assert_eq!(store.get_unit("REVIEWING").unwrap().unwrap().status, UnitStatus::InQa);
        assert_eq!(store.get_unit("FRESH").unwrap().unwrap().status, UnitStatus::Fixing, "under session_lost_after");
        assert_eq!(store.get_unit("LIVE").unwrap().unwrap().status, UnitStatus::Fixing, "its session is running");
        let events = store
            .events(&EventFilter { kind: Some(EventKind::Supervisor), ..EventFilter::default() })
            .unwrap();
        assert!(
            events.iter().any(|e| e.summary == "FIXING released: no session for 40 min; back to queued"),
            "{:?}",
            events.iter().map(|e| e.summary.clone()).collect::<Vec<_>>()
        );
        // A release is not an attempt: the unit's rounds and attempts are untouched.
        assert_eq!(store.get_unit("FIXING").unwrap().unwrap().round, 0);
    }

    #[test]
    fn a_unit_the_supervisor_is_still_preparing_is_not_released_as_stuck() {
        // stream/observe: a prepare build longer than session_lost_after has no session row yet;
        // the supervisor names the unit as busy, and it stays claimed.
        let cfg = pipeline_config();
        let mut store = Store::open_in_memory().unwrap();
        let now = DateTime::parse_from_rfc3339("2026-11-16T12:00:00Z").unwrap().with_timezone(&Utc);
        for id in ["PREPARING", "ORPHAN"] {
            let mut u = kads_core::records::Unit::new(id, kads_core::model::UnitKind::Bug, "t", now);
            u.status = UnitStatus::Fixing;
            u.status_since = now - Duration::minutes(50);
            store.upsert_unit(&u).unwrap();
        }
        recover_with(&mut store, &cfg, now, &|_| true, &["PREPARING".to_string()]).unwrap();
        assert_eq!(store.get_unit("PREPARING").unwrap().unwrap().status, UnitStatus::Fixing);
        assert_eq!(store.get_unit("ORPHAN").unwrap().unwrap().status, UnitStatus::Queued);
    }
}
