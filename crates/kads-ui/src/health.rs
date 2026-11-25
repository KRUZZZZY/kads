//! The health line (stream/observe): one verdict the owner can trust. It is green only when
//! dispatch ticked recently, every enabled schedule job ran within its interval, no lane has failed
//! its last starts in a row, nothing is stuck, the config is the one on disk and the quota numbers
//! that gate work are fresh. Every check that is not green carries the fix.
//!
//! While the supervisor drains for a restart or a stop (kv [`DRAINING_KEY`], written by a live
//! supervisor), the checks the drain itself holds (the dispatch tick, schedule jobs) are replaced by
//! one `draining` check and the verdict reads DRAINING: not green, not red. Every other check still
//! applies, and a drain past [`DRAIN_LIMIT_H`] hours is red.
//!
//! `kads health` prints it (exit 0 green, 1 red, 3 draining), `kads status` puts it at the top, the view model
//! carries it as `kads.health`, and the supervisor sends a notice for the checks a person must act
//! on (`notify = true`), once per distinct set. Reads only.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState, UnitStatus};
use kads_core::timeutil::fmt_duration;
use kads_dispatch::World;
use kads_stages::{job_when, next_due, When};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

use crate::heartbeat::TICK_KEY;

/// Finished sessions in a row that all failed before a lane counts as failing.
pub const FAILED_STARTS: usize = 3;
/// Session end states that mean the start failed (not the work: a review verdict is not here).
pub const FAILED_STATES: &[&str] = kads_store::FAILED_SESSION_STATES;
/// kv key the supervisor sets while the config on disk is rejected (cleared when one is applied).
pub const CONFIG_REJECTED_KEY: &str = "config.rejected";
/// kv prefix the supervisor sets while a schedule job's run outlives its wait (`job.late.<name>`).
pub const JOB_LATE_PREFIX: &str = "job.late.";
/// kv key the supervisor writes once when a stop or restart begins its drain (JSON: `pid`, `since`
/// RFC 3339, `reason`), and deletes when it exits and at start (stream/observe).
pub const DRAINING_KEY: &str = "supervisor.draining";
/// A drain that has lasted this many hours is red: a session may be stuck.
pub const DRAIN_LIMIT_H: i64 = 2;
/// A job run still going this long after the loop stopped waiting is stuck.
const JOB_STUCK_MIN: i64 = 60;
/// A claimed unit with no session row and no in-flight entry for this long is stuck.
const CLAIMED_NO_SESSION_MIN: i64 = 10;
/// A train lock older than this is stuck.
const TRAIN_LOCK_STUCK_H: i64 = 6;

/// One check: its name, level (`ok`, `warn`, `bad`), what it found, and the fix when not ok.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    pub level: &'static str,
    pub text: String,
    pub fix: String,
    /// A person must act: the supervisor sends one notice for it.
    pub notify: bool,
    /// Numbers that change while the condition lasts (D-163): shown by `kads health`, left out of
    /// the notice line so one episode is told once.
    pub detail: String,
}

impl Check {
    fn ok(name: &str, text: impl Into<String>) -> Check {
        Check { name: name.into(), level: "ok", text: text.into(), fix: String::new(), notify: false, detail: String::new() }
    }
    fn warn(name: &str, text: impl Into<String>, fix: impl Into<String>) -> Check {
        Check { name: name.into(), level: "warn", text: text.into(), fix: fix.into(), notify: false, detail: String::new() }
    }
    fn bad(name: &str, text: impl Into<String>, fix: impl Into<String>, notify: bool) -> Check {
        Check { name: name.into(), level: "bad", text: text.into(), fix: fix.into(), notify, detail: String::new() }
    }
}

/// A drain in progress, as the health reads it: the live supervisor's marker and the sessions left.
#[derive(Debug, Clone, PartialEq)]
pub struct Drain {
    pub pid: u32,
    pub since: DateTime<Utc>,
    pub reason: String,
    /// Sessions still working (as `kads agents` counts them).
    pub sessions: usize,
}

/// The marker value the supervisor writes into [`DRAINING_KEY`].
pub fn drain_marker(pid: u32, since: DateTime<Utc>, reason: &str) -> String {
    json!({ "pid": pid, "since": since.to_rfc3339(), "reason": reason }).to_string()
}

/// The drain marker, when one is recorded and parses: (pid, since, reason).
pub fn read_drain_marker(store: &Store) -> Option<(u32, DateTime<Utc>, String)> {
    let text = store.kv_get(DRAINING_KEY).ok().flatten()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let pid = u32::try_from(v.get("pid")?.as_u64()?).ok()?;
    let since = DateTime::parse_from_rfc3339(v.get("since")?.as_str()?).ok()?.with_timezone(&Utc);
    let reason = v.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
    Some((pid, since, reason))
}

/// The verdict and its checks.
#[derive(Debug, Clone, PartialEq)]
pub struct Health {
    pub checks: Vec<Check>,
    /// Set while a live supervisor drains for a restart or a stop.
    pub drain: Option<Drain>,
}

impl Health {
    /// Green: no check is bad and no drain is in progress. Warnings are shown but do not turn it red.
    pub fn green(&self) -> bool {
        self.state() == "green"
    }

    /// `green`, `draining` (a live supervisor is draining and no check is bad) or `red`.
    pub fn state(&self) -> &'static str {
        if self.checks.iter().any(|c| c.level == "bad") {
            "red"
        } else if self.drain.is_some() {
            "draining"
        } else {
            "green"
        }
    }

    /// `GREEN`, `DRAINING`, or `RED (n bad)`, with the first bad text.
    pub fn line(&self) -> String {
        let bad: Vec<&Check> = self.checks.iter().filter(|c| c.level == "bad").collect();
        let warn = self.checks.iter().filter(|c| c.level == "warn").count();
        if let (true, Some(d)) = (bad.is_empty(), &self.drain) {
            return format!(
                "DRAINING: restart or stop in progress, {} session{} left (since {})",
                d.sessions,
                if d.sessions == 1 { "" } else { "s" },
                hm_local(d.since)
            );
        }
        if bad.is_empty() {
            let w = if warn == 0 { String::new() } else { format!(" ({warn} warning{})", if warn == 1 { "" } else { "s" }) };
            format!("GREEN{w}: dispatch ticking, jobs on time, nothing stuck")
        } else {
            format!("RED ({} bad): {}", bad.len(), bad[0].text)
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "green": self.green(),
            "state": self.state(),
            "line": self.line(),
            "checks": self.checks.iter().map(|c| json!({
                "name": c.name, "level": c.level, "text": c.text, "fix": c.fix, "notify": c.notify, "detail": c.detail,
            })).collect::<Vec<_>>(),
        })
    }

    /// The bad checks a person must act on, as notice lines with their fix.
    pub fn actionable(&self) -> Vec<String> {
        self.checks
            .iter()
            .filter(|c| c.level == "bad" && c.notify)
            .map(|c| format!("{}: {} (fix: {})", c.name, c.text, c.fix))
            .collect()
    }
}

/// The state of one schedule job, as the health and the status chips read it.
#[derive(Debug, Clone, PartialEq)]
pub struct JobState {
    pub name: String,
    pub task: String,
    pub enabled: bool,
    pub last_run: Option<DateTime<Utc>>,
    /// The job's last summary line and whether it failed.
    pub last_summary: Option<(String, bool)>,
    /// Overdue by this much (beyond its grace), when it is.
    pub overdue: Option<Duration>,
    /// `every 10m`, `at 09:00`, or the parse error.
    pub when: String,
}

fn kv_time(store: &Store, key: &str) -> Option<DateTime<Utc>> {
    store
        .kv_get(key)
        .ok()
        .flatten()
        .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
        .map(|t| t.with_timezone(&Utc))
}

/// The cycle interval the supervisor runs at.
pub fn tick_interval(cfg: &ConfigSet) -> Duration {
    kads_core::timeutil::parse_duration(&cfg.policy.global.tick).unwrap_or_else(|_| Duration::seconds(15))
}

/// Every schedule job with its last run, last summary and lateness.
pub fn job_states(cfg: &ConfigSet, store: &Store, now: DateTime<Utc>) -> Vec<JobState> {
    let tick = tick_interval(cfg);
    cfg.schedule
        .job
        .iter()
        .map(|job| {
            let last_run = kv_time(store, &format!("job.{}.last_run", job.name));
            let (when, overdue) = match job_when(job) {
                Ok(w) => {
                    let grace = match &w {
                        When::Every(d) => (*d).max(tick * 3).max(Duration::minutes(2)),
                        _ => Duration::minutes(30),
                    };
                    let late = lateness(&w, last_run, now, grace);
                    let text = match (&job.every, &job.at) {
                        (Some(e), _) => format!("every {e}"),
                        (_, Some(a)) => format!("at {a}"),
                        _ => String::new(),
                    };
                    (text, late)
                }
                Err(e) => (e, None),
            };
            let last_summary = last_run.and_then(|at| job_summary(store, &job.name, at));
            JobState {
                name: job.name.clone(),
                task: job.task.clone(),
                enabled: job.enabled,
                last_run,
                last_summary,
                overdue: if job.enabled { overdue } else { None },
                when,
            }
        })
        .collect()
}

/// How late a job is beyond its grace, or None when it is on time. An `every` job is late once its
/// next run is more than `grace` overdue; an `at` job once an occurrence has gone unrun for `grace`.
/// A job that never ran is not judged here (the supervisor runs every due job on its first cycle).
fn lateness(w: &When, last: Option<DateTime<Utc>>, now: DateTime<Utc>, grace: Duration) -> Option<Duration> {
    let last = last?;
    if last > now - grace {
        return None; // it ran within the grace: on time by definition (also covers a clock set back)
    }
    match w {
        When::Every(d) => {
            let late = now - (last + *d + grace);
            (late > Duration::zero()).then_some(late)
        }
        When::At { .. } => {
            // Due at `now - grace` and still not run since: an occurrence was missed.
            kads_stages::due(w, Some(last), now - grace).then(|| {
                next_due(w, Some(last), now - grace).map_or(Duration::zero(), |d| (now - grace - d).max(Duration::zero()))
            })
        }
        _ => None,
    }
}

/// The supervisor event a job run wrote (`job '<name>': ...` or `job '<name>' failed: ...`).
fn job_summary(store: &Store, name: &str, at: DateTime<Utc>) -> Option<(String, bool)> {
    let events = store
        .events(&EventFilter { since: Some(at), kind: Some(EventKind::Supervisor), limit: Some(400), ..Default::default() })
        .ok()?;
    let ok_prefix = format!("job '{name}': ");
    let failed_prefix = format!("job '{name}' failed: ");
    events.iter().rev().find_map(|e| {
        if let Some(rest) = e.summary.strip_prefix(&failed_prefix) {
            Some((rest.to_string(), true))
        } else {
            e.summary.strip_prefix(&ok_prefix).map(|rest| (rest.to_string(), false))
        }
    })
}

/// A time as local `HH:MM`.
fn hm_local(t: DateTime<Utc>) -> String {
    t.with_timezone(&chrono::Local).format("%H:%M").to_string()
}

fn age(now: DateTime<Utc>, t: DateTime<Utc>) -> String {
    format!("{} ago", fmt_duration(now - t))
}

/// Run every check at `now`. `world` is the dispatch world (it holds the published in-flight
/// sessions). `pid_alive` says whether the supervisor named by the pid file runs (None: no pid file).
fn flow_check(cfg: &ConfigSet, store: &Store, world: &World, now: DateTime<Utc>, checks: &mut Vec<Check>) {
    let st = kads_dispatch::flow::status(cfg, store, world);
    if st.mode == "off" {
        return;
    }
    let fix = "kads flow status; fix the flow rule it names (or the engine, whichever is wrong), then restart";
    let fault_recent = kv_time(store, kads_dispatch::flow::KV_FAULT_AT).is_some_and(|t| now - t < Duration::hours(1));
    if st.mode == "on" && (st.broken.is_some() || fault_recent) {
        let why = st.broken.clone().unwrap_or_else(|| "a decision could not be evaluated in the last hour; the engine's answer was used".into());
        checks.push(Check::bad("flow", format!("drive is on and the flow cannot be evaluated: {why}"), fix, true));
    } else if st.disagreements > 0 || !st.unmapped.is_empty() || st.faults > 0 || st.broken.is_some() {
        checks.push(Check::warn(
            "flow",
            format!(
                "drive {}: {} disagreement(s) and {} fault(s) in {} decisions; {} real state(s) the flow does not describe",
                st.mode, st.disagreements, st.faults, st.compared, st.unmapped.len()
            ),
            fix,
        ));
    } else {
        checks.push(Check::ok("flow", format!("drive {}: {} decisions compared, none disagree", st.mode, st.compared)));
    }
}

pub fn health(cfg: &ConfigSet, store: &Store, world: &World, now: DateTime<Utc>, pid_alive: Option<bool>) -> Health {
    let mut checks = Vec::new();

    // 0. A drain: honoured only while the supervisor that wrote it lives (a pid file naming a dead
    // process, or a marker whose pid is gone, is ignored).
    let drain = read_drain_marker(store)
        .filter(|(pid, _, _)| pid_alive != Some(false) && kads_store::pid_exists(*pid))
        .map(|(pid, since, reason)| Drain {
            pid,
            since,
            reason,
            sessions: crate::agents::working(cfg, store).map(|w| w.len()).unwrap_or(0),
        });

    // 1. The supervisor and its dispatch tick.
    let tick_limit = cfg.policy.reliability.heartbeat.tick();
    match (kv_time(store, TICK_KEY), pid_alive) {
        (_, Some(false)) => checks.push(Check::bad(
            "supervisor",
            "the pid file names a process that is not a running kads run",
            "systemctl --user status kads-zene.service; start it, or remove the stale pid file",
            false,
        )),
        (None, _) => checks.push(Check::bad("supervisor", "no dispatch tick recorded yet", "start the supervisor: kads run", false)),
        // The drain stops the loop: a tick that was fresh when it began is not a fault.
        (Some(t), _) if now - t > tick_limit && drain.as_ref().is_some_and(|d| d.since - t <= tick_limit) => {}
        (Some(t), _) if now - t > tick_limit => checks.push(Check::bad(
            "supervisor",
            format!("last dispatch tick {} (limit {})", age(now, t), fmt_duration(tick_limit)),
            "systemctl --user status kads-zene.service; journalctl --user -u kads-zene.service -n 50",
            false,
        )),
        (Some(t), _) => checks.push(Check::ok("supervisor", format!("ticked {}", age(now, t)))),
    }

    // 1b. The flow (D-97): amber on shadow disagreements and undescribed state, red when the flow
    // drives and cannot be evaluated.
    flow_check(cfg, store, world, now, &mut checks);

    // 2. Config: running on the files on disk, not on the last good copy.
    if let Ok(Some(text)) = store.kv_get(CONFIG_REJECTED_KEY) {
        checks.push(Check::bad(
            "config",
            format!("config on disk rejected; running on the last good config: {}", first_line(&text)),
            "kads config check; fix the file it names (the supervisor applies it at the next cycle)",
            true,
        ));
    }

    // 3. Schedule jobs on time.
    let jobs = job_states(cfg, store, now);
    // While draining, a job that was on time when the drain began is held by it, not late.
    let late_at_drain: Vec<String> = drain.as_ref().map_or_else(Vec::new, |d| {
        job_states(cfg, store, d.since).into_iter().filter(|j| j.overdue.is_some()).map(|j| j.name).collect()
    });
    let mut late = 0;
    let mut held = 0;
    for j in jobs.iter().filter(|j| j.enabled) {
        if j.overdue.is_some() && drain.is_some() && !late_at_drain.contains(&j.name) {
            held += 1;
        } else if let Some(by) = j.overdue {
            late += 1;
            let last = j.last_run.map_or_else(|| "never ran".to_string(), |t| format!("last ran {}", age(now, t)));
            checks.push(Check::bad(
                &format!("job {}", j.name),
                format!("job '{}' ({}) is {} late; {last}", j.name, j.when, fmt_duration(by)),
                "a job on its own thread may hang: kads log --kind supervisor --limit 50; restart the service when idle",
                true,
            ));
        } else if let Some((text, true)) = &j.last_summary {
            checks.push(Check::warn(
                &format!("job {}", j.name),
                format!("job '{}' last run failed: {}", j.name, cut(text, 160)),
                format!("kads log --kind supervisor | grep \"job '{}'\"", j.name),
            ));
        }
    }
    for (key, since) in store.kv_prefix(JOB_LATE_PREFIX).unwrap_or_default() {
        let name = key.trim_start_matches(JOB_LATE_PREFIX);
        let Some(t) = DateTime::parse_from_rfc3339(since.trim()).ok().map(|t| t.with_timezone(&Utc)) else { continue };
        if now - t > Duration::minutes(JOB_STUCK_MIN) {
            late += 1;
            checks.push(Check::bad(
                &format!("job {name}"),
                format!("job '{name}' has been running for {} (it outlived its wait at {})", fmt_duration(now - t), t.format("%H:%M UTC")),
                "a hung job thread cannot be killed from inside: restart the service when no session runs (kads agents)",
                true,
            ));
        }
    }
    if late == 0 && held == 0 {
        let n = jobs.iter().filter(|j| j.enabled).count();
        checks.push(Check::ok("jobs", format!("{n} enabled job(s) on time")));
    }

    // 4. Lanes whose last starts all failed.
    for lane in cfg.lanes.lane.iter().filter(|l| l.enabled) {
        let failed = lane_failed_in_a_row(store, &lane.name);
        if failed >= FAILED_STARTS {
            checks.push(Check::bad(
                &format!("lane {}", lane.name),
                format!("lane {} failed its last {failed} sessions in a row", lane.name),
                format!("kads log --lane {} --limit 20; then kads lane disable {} until fixed", lane.name, lane.name),
                true,
            ));
        }
    }

    // 5. Nothing stuck.
    stuck_checks(cfg, store, world, now, &mut checks);

    // 5b. The post-promotion command (D-166): amber while the current fix base's run did not succeed.
    if let Some(check) = after_promote_check(cfg, store) {
        checks.push(check);
    }

    // 5c. Trains postponed for a dirty worktree the train does not clean by itself (D-168).
    if let Some(check) = train_dirty_check(cfg, store, now) {
        checks.push(check);
    }

    // 6. Quota numbers that gate work.
    for w in &cfg.quotas.window {
        let enabled_lanes = cfg.lanes.lane.iter().any(|l| l.enabled && l.account.as_deref() == Some(w.account.as_str()));
        if !enabled_lanes {
            continue;
        }
        let stale_after = Duration::seconds(i64::try_from(w.stale_after_s.unwrap_or(cfg.quotas.defaults.stale_after_s)).unwrap_or(i64::MAX));
        let newest = world.quota.samples.iter().filter(|s| s.account == w.account && s.window == w.window).map(|s| s.observed_at).max();
        let stale = newest.is_none_or(|t| now - t > stale_after);
        if stale {
            let on_stale = w.on_stale.unwrap_or(cfg.quotas.defaults.on_stale);
            let blocks = on_stale.as_str() == "assume_limited";
            let text = format!(
                "quota {} {}: {} (on_stale = {})",
                w.account,
                w.window.as_str(),
                newest.map_or_else(|| "no sample".to_string(), |t| format!("sample {}", age(now, t))),
                on_stale.as_str()
            );
            let fix = format!("check the probe '{}' source in quotas.toml (kads quota probe)", if w.probe.is_empty() { "-" } else { w.probe.as_str() });
            checks.push(if blocks { Check::bad("quota", text, fix, true) } else { Check::warn("quota", text, fix) });
        }
    }

    // 7. Btrfs chunk allocation (D-163): metadata headroom or unallocated space under its floor.
    if let Some(space) = &world.resources.btrfs {
        let broken = kads_quota::resources::btrfs::floors_broken(space, &cfg.repo.resources);
        if broken.is_empty() {
            checks.push(Check::ok("btrfs", space.describe()));
        } else {
            let mut c = Check::bad(
                "btrfs",
                format!("btrfs {}: {}; no new fix, review or train starts", space.mount.display(), broken.join(", ")),
                format!(
                    "{} (rewrites data chunks at most half full and gives their space back; repeat with -dusage=75 if unallocated stays low)",
                    kads_quota::resources::btrfs::balance_hint(&space.mount)
                ),
                true,
            );
            c.detail = space.describe();
            checks.push(c);
        }
    }

    // The drain itself, first: amber while it runs, red past the limit.
    if let Some(d) = &drain {
        let took = now - d.since;
        let check = if took > Duration::hours(DRAIN_LIMIT_H) {
            Check::bad(
                "draining",
                format!(
                    "draining for {}; a session may be stuck: kads agents ({} session(s) left)",
                    fmt_duration(took),
                    d.sessions
                ),
                "kads agents; end the session that hangs (its process), and the supervisor exits and restarts",
                true,
            )
        } else {
            let reason = if d.reason.is_empty() { "restart or stop requested".to_string() } else { format!("{}: restart or stop requested", d.reason) };
            Check::warn(
                "draining",
                format!(
                    "draining since {} ({reason}): {} session(s) left, starting nothing new",
                    hm_local(d.since),
                    d.sessions
                ),
                format!("wait; kads agents shows what is left (red after {DRAIN_LIMIT_H} h)"),
            )
        };
        checks.insert(0, check);
    }

    Health { checks, drain }
}

/// `[train] after_promote` against the current fix base (D-166): ok when its run succeeded, a warning
/// when it failed, timed out, or did not run for that base. None when no command is configured or
/// no train has promoted.
pub fn after_promote_check(cfg: &ConfigSet, store: &Store) -> Option<Check> {
    use kads_train::integrated::{hook_state, HookState};
    const NAME: &str = "after_promote";
    let fix = "kads why --train; read the command's log, fix the cause and run the command by hand (the next promotion runs it again)";
    match hook_state(store, &cfg.repo) {
        HookState::Off | HookState::NoBase => None,
        HookState::Ok(r) => Some(Check::ok(NAME, format!("ran for {} at {}", r.base, r.finished_at))),
        HookState::Failed(r) => Some(Check::warn(
            NAME,
            format!(
                "after_promote for {} {} at {}; log {}",
                r.base,
                if r.timed_out { "timed out".to_string() } else { format!("failed (rc {})", r.rc) },
                r.finished_at,
                r.log
            ),
            fix,
        )),
        HookState::NotRun { base, last } => Some(Check::warn(
            NAME,
            format!(
                "after_promote has not run for the current fix base {base}{}",
                last.map(|r| format!(" (last run: {} rc {})", r.base, r.rc)).unwrap_or_default()
            ),
            fix,
        )),
    }
}

/// Trains postponed in a row for a dirty train worktree (D-168): bad (with a notice) from the second
/// in a row, or once the first is older than the train's schedule interval; a warning for one. None
/// when the newest train attempt was not such a postponement. The count and the newest reason go in
/// `detail`, so one episode is told once.
pub fn train_dirty_check(cfg: &ConfigSet, store: &Store, now: DateTime<Utc>) -> Option<Check> {
    const NAME: &str = "train_worktree";
    let streak = kads_train::train::dirty_streak(store)?;
    let wt = kads_train::train::train_worktree(&cfg.repo);
    let base = kads_train::current_fix_base(store, &cfg.repo).unwrap_or_default();
    let interval = cfg.schedule.job.iter().filter(|j| j.enabled && j.task == "train").find_map(|j| match job_when(j) {
        Ok(When::Every(d)) => Some(d),
        _ => None,
    });
    let overdue = interval.is_some_and(|d| now - streak.since > d);
    let text = format!(
        "the merge train is postponed: {} ({}); no train promotes until it is clean",
        kads_train::train::DIRTY_REASON,
        wt.display()
    );
    let fix = format!(
        "the train cleans its own branches by itself, so HEAD is on another branch or cleaning failed (a full disk?): `git -C {w} status`; keep what matters, then `git -C {w} reset --hard && git -C {w} clean -fd && git -C {w} checkout {base}` (never clean -x: build/ stays)",
        w = wt.display(),
        base = if base.is_empty() { "<fix base>" } else { base.as_str() }
    );
    let mut c = if streak.count >= 2 || overdue { Check::bad(NAME, text, fix, true) } else { Check::warn(NAME, text, fix) };
    c.detail = format!("{} attempt(s) in a row since {}; last: {}", streak.count, streak.since.to_rfc3339(), streak.reason);
    Some(c)
}

/// How many of the lane's newest finished sessions failed in a row.
/// The same count the lane rest's back-off uses (`Store::lane_failed_in_a_row`).
pub fn lane_failed_in_a_row(store: &Store, lane: &str) -> usize {
    store.lane_failed_in_a_row(lane).unwrap_or(0)
}

fn stuck_checks(cfg: &ConfigSet, store: &Store, world: &World, now: DateTime<Utc>, checks: &mut Vec<Check>) {
    let before = checks.len();
    // An in-flight session still dispatched or preparing past the prepare timeout (plus margin).
    let prepare_limit = Duration::seconds(i64::try_from(cfg.repo.commands.prepare_timeout_s).unwrap_or(0).max(3600)) + Duration::minutes(15);
    if let Ok(entries) = store.live_in_flight(&kads_store::pid_exists) {
        for e in entries {
            let ran = now - e.record.started;
            if ran > prepare_limit {
                checks.push(Check::bad(
                    "stuck",
                    format!("{} on {} has been {} for {}", e.record.unit, e.record.lane, e.phase, fmt_duration(ran)),
                    format!("look at the unit's newest run folder (kads why --unit {}); the session thread may hang", e.record.unit),
                    true,
                ));
            }
        }
    }
    // A claimed unit with neither a session row nor an in-flight entry.
    for u in &world.units {
        let claimed = if u.pipeline.is_some() { u.state == Some(StepState::Running) } else { u.status.is_running() };
        if !claimed || world.running.iter().any(|s| s.unit == u.id) {
            continue;
        }
        let since = if u.pipeline.is_some() { u.updated_at } else { u.status_since };
        if now - since > Duration::minutes(CLAIMED_NO_SESSION_MIN) {
            let what = if u.pipeline.is_some() { "running".to_string() } else { u.status.to_string() };
            checks.push(Check::bad(
                "stuck",
                format!("{} is {what} with no session for {}", u.id, fmt_duration(now - since)),
                format!(
                    "self-recovery releases it after [reliability] session_lost_after; or kads unit set-status {} {} --reason stuck",
                    u.id,
                    if u.status == UnitStatus::Reviewing { "in_qa" } else { "queued" }
                ),
                false,
            ));
        }
    }
    // The train lock.
    if let Ok(Some(lock)) = store.kv_get("train.lock") {
        let started = lock.split_whitespace().nth(1).and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|t| t.with_timezone(&Utc));
        if let Some(t) = started.filter(|t| now - *t > Duration::hours(TRAIN_LOCK_STUCK_H)) {
            checks.push(Check::bad(
                "stuck",
                format!("the train lock has been held for {} ({lock})", fmt_duration(now - t)),
                "if no train runs (ps), self-recovery releases a dead holder's lock; else wait",
                true,
            ));
        }
    }
    // An open stall.
    if let Ok(Some(text)) = store.kv_get("stall.state") {
        let reason = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("reasons").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        checks.push(Check::bad("stuck", format!("dispatch is stalled: {reason}"), "kads why", false));
    }
    if checks.len() == before {
        checks.push(Check::ok("stuck", "nothing stuck"));
    }
}

fn first_line(text: &str) -> String {
    cut(text.lines().next().unwrap_or(""), 200)
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}...", text.chars().take(max).collect::<String>())
    }
}

/// The health as text: the line, then every check that is not ok with its fix.
pub fn render_health(h: &Health) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "health: {}", h.line());
    for c in h.checks.iter().filter(|c| c.level != "ok") {
        let _ = writeln!(out, "  [{}] {}", c.level, c.text);
        if !c.detail.is_empty() {
            let _ = writeln!(out, "        {}", c.detail);
        }
        if !c.fix.is_empty() {
            let _ = writeln!(out, "        fix: {}", c.fix);
        }
    }
    out
}
