//! The supervisor behind `kads run`: one loop that applies config edits, handles control
//! requests, runs due schedule jobs, dispatches sessions and sends pipeline notices.
//!
//! The loop is plain threads and `std::thread::sleep`, not an async runtime. Each session is a
//! blocking adapter run on its own thread with its own store connection. The loop only sleeps
//! between cycles, and it polls a process-wide flag that SIGINT and SIGTERM set.
//!
//! `--once` runs one cycle and waits for every session that cycle started.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_adapters::{CancelToken, Caps};
use kads_core::buildpool::{build_env, fallback_jobs, token_target, TokenPool};
use kads_core::config::policy::NOTIFY_CATEGORIES;
use kads_core::config::watch::{ConfigWatcher, WatchOutcome};
use kads_core::config::{active_pause, from_sources, parse_file_with, ConfigError, Strictness, ConfigSet, JobCfg, PauseTarget, RepoFile, RoleKind};
use kads_core::diff::sources_diff;
use kads_core::model::{EventKind, LaneRole};
use kads_core::records::{EventRecord, SessionRecord};
use kads_core::timeutil::{fmt_local, parse_duration, TimeWindow};
use kads_dispatch::position::session_builds;
use kads_dispatch::world::World;
use kads_dispatch::Start;
use kads_job::agent_run::{generic_role, run_step, select_agent, StepJob};
use kads_job::check_run;
use kads_job::diagnose::{run_diagnostic, DiagnoseJob};
use kads_job::review_job::{run_review, ReviewJob};
use kads_job::run::{run_fix, FixJob, SessionRunner};
use kads_quota::resources::{available_ram_gb, free_disk_gb};
use kads_quota::{admit, apply_sample, build_probes, clear_limits, QuotaView};
use kads_stages::{default_registry, digest, due, job_when, run_stage};
use kads_store::{EventFilter, InFlightEntry, Store};
use kads_train::ci;
use kads_train::{run_autopilot, run_train, TrainCtx};
use serde_json::{json, Value};

use crate::ctx::{format_errors, Ctx};
use crate::dispatch_cmds::{parse_now, tick_with};
use crate::doctor::{self, Severity};
use crate::reliability;
use crate::runners::{account_spec, build_agent_runner_on, build_runner, BuildEnvRunner};
use crate::session_unit::{self, LaunchSpec, UnitCtl, UnitState};

/// Pid file, inside the state directory.
pub const PID_FILE: &str = "kads.pid";
/// Last config that validated, as a JSON map of file name to text. Read when the live files fail.
const LAST_GOOD_FILE: &str = "config-last-good.json";
/// kv key of the last notify event id handled.
const NOTIFY_CURSOR: &str = "notify.cursor";
/// kv prefix of the notices held over quiet hours, one key per route (a JSON array of texts).
const NOTIFY_QUEUE_PREFIX: &str = "notify.queue.";
/// Pipeline notices sent per cycle; the rest wait for the next cycle.
const PIPELINE_PER_CYCLE: usize = 5;
/// How long a lane's models rest after its runner cannot be built (DESIGN §13). Long enough that
/// a broken adapter config is not retried every tick; `kads why` shows the rest and its reason.
const UNBUILDABLE_REST: Duration = Duration::from_secs(15 * 60);
/// Time a notify command may run.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(30);
/// kv key of the bad-finding set last noticed by the doctor job (sorted messages, newline-joined).
const DOCTOR_LAST_BAD: &str = "doctor.last_bad";
/// Cycle interval when `policy.global.tick` does not parse.
const DEFAULT_TICK: Duration = Duration::from_secs(15);
/// How long the loop waits for a schedule job that runs on its own thread (stream/observe). A job
/// that takes longer keeps running in the background; the loop goes on, and the job is not started
/// again until it ends. Nothing is killed.
const JOB_WAIT: Duration = Duration::from_secs(180);
/// How long the loop waits for a `clef-pass` run before leaving it on its own thread (stream/rest).
const CLEF_PASS_WAIT: Duration = Duration::from_secs(2);
/// Environment variable that shortens [`JOB_WAIT`] (seconds; a test aid, like `KADS_RESOURCES`).
pub const JOB_WAIT_ENV: &str = "KADS_JOB_WAIT_S";

/// kv key: when a schedule job's run outlived the loop's wait (cleared when it ends).
pub fn late_key(job: &str) -> String {
    format!("{}{job}", kads_ui::health::JOB_LATE_PREFIX)
}

fn job_wait() -> Duration {
    std::env::var(JOB_WAIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map_or(JOB_WAIT, Duration::from_secs)
}
/// The machine is sampled this often (stream/observe).
const MACHINE_EVERY: Duration = Duration::from_secs(60);
/// kv key of the health notices already sent (sorted lines, newline-joined).
const HEALTH_NOTIFIED: &str = "health.notified";
/// Store snapshots kept in `state/backups/` (`kads-db-<stamp>.db`), one taken per day at most.
const DB_SNAPSHOTS_KEPT: usize = 3;

/// Environment variable that turns on the per-phase cycle profile (D-105): with it set to `1`, each
/// cycle prints one stderr line per phase with its wall time, the loop thread's CPU time and the
/// bytes it read (`rchar`). Off by default; nothing else changes.
pub const PROFILE_ENV: &str = "KADS_CYCLE_PROFILE";

/// The cycle profile (D-105): a phase's wall time, loop-thread CPU and `rchar` since the last mark.
struct Profile {
    on: bool,
    at: Instant,
    cpu: f64,
    rchar: u64,
    lines: Vec<String>,
}

impl Profile {
    fn new() -> Profile {
        let on = std::env::var(PROFILE_ENV).is_ok_and(|v| v.trim() == "1");
        let (cpu, rchar) = if on { (thread_cpu_s(), thread_rchar()) } else { (0.0, 0) };
        Profile { on, at: Instant::now(), cpu, rchar, lines: Vec::new() }
    }

    fn mark(&mut self, phase: &str) {
        if !self.on {
            return;
        }
        let (cpu, rchar) = (thread_cpu_s(), thread_rchar());
        self.lines.push(format!(
            "{phase}={:.0}ms/{:.0}cpu/{}KB",
            self.at.elapsed().as_secs_f64() * 1000.0,
            (cpu - self.cpu) * 1000.0,
            rchar.saturating_sub(self.rchar) / 1024
        ));
        self.at = Instant::now();
        self.cpu = cpu;
        self.rchar = rchar;
    }

    fn print(&self) {
        if self.on {
            eprintln!("kads cycle profile: {}", self.lines.join(" "));
        }
    }
}

/// CPU seconds the calling thread has used.
fn thread_cpu_s() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes one timespec through a valid pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// Bytes the calling thread has read through read-like syscalls (`rchar` of /proc/thread-self/io).
fn thread_rchar() -> u64 {
    fs::read_to_string("/proc/thread-self/io")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("rchar:").and_then(|v| v.trim().parse().ok())))
        .unwrap_or(0)
}

/// Set by the SIGINT and SIGTERM handler. The loop reads it; the handler only stores to it.
static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler does one atomic store, which is async-signal-safe. The previous
    // dispositions are not restored; the process exits when the supervisor does.
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
}

/// Whether `pid` is a live process whose command line looks like `kads ... run`.
pub fn is_kads_run(pid: u32) -> bool {
    let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let line = String::from_utf8_lossy(&raw).replace('\0', " ");
    line.contains("kads") && line.contains(" run")
}

/// The pid file of a running supervisor. Removed on drop when it still names this process.
pub struct PidFile {
    path: PathBuf,
    pid: u32,
    /// The lock file (`<pid file>.lock`), held with an exclusive `flock` for the life of the
    /// supervisor. The kernel drops it when the process dies, however it dies, so a second
    /// supervisor on the same home can never start, and a dead one never blocks (stream/observe).
    _lock: Option<fs::File>,
}

impl PidFile {
    /// Write this process's pid. Refuses when the file names a live `kads run`. A stale file (a
    /// dead pid, or a live pid that is not a kads run) is replaced.
    pub fn claim(path: &Path) -> Result<PidFile> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let lock_path = path.with_extension("pid.lock");
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("cannot open {}", lock_path.display()))?;
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: flock on a descriptor this function owns; no memory is shared.
            let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let holder = fs::read_to_string(path).unwrap_or_default();
                bail!(
                    "another supervisor holds {} (pid file says {}); refusing to run two on one home",
                    lock_path.display(),
                    holder.trim()
                );
            }
        }
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                if is_kads_run(pid) {
                    bail!("supervisor already running as pid {pid} (pid file {})", path.display());
                }
            }
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let pid = std::process::id();
        fs::write(path, format!("{pid}\n")).with_context(|| format!("cannot write {}", path.display()))?;
        Ok(PidFile { path: path.to_path_buf(), pid, _lock: Some(lock) })
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        let ours = fs::read_to_string(&self.path)
            .map(|t| t.trim() == self.pid.to_string())
            .unwrap_or(false);
        if ours {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// What a [`Running`] entry runs on: a thread of this process, or a session unit (D-115).
enum Work {
    Thread(JoinHandle<()>),
    Unit(Box<UnitRun>),
}

/// A session unit this supervisor tracks (D-115).
struct UnitRun {
    spec: LaunchSpec,
    dir: PathBuf,
    /// The unit's state at the last refresh; `None` before the first.
    state: Option<UnitState>,
    /// No longer active at the last refresh: ready to collect.
    finished: bool,
}

impl Work {
    fn is_finished(&self) -> bool {
        match self {
            Work::Thread(h) => h.is_finished(),
            Work::Unit(u) => u.finished,
        }
    }

    /// Join a finished thread (`Err` when it panicked). A unit has nothing to join.
    fn join(self) -> std::thread::Result<()> {
        match self {
            Work::Thread(h) => h.join(),
            Work::Unit(_) => Ok(()),
        }
    }
}

/// A thread or session unit the supervisor started, with what it is for.
struct Running {
    kind: &'static str,
    handle: Work,
    /// Pool tokens this thread borrowed; returned when it is reaped (D-66).
    tokens: u32,
    /// True for a merge train or a session that builds: it counts against `max_builds` (D-66).
    builds: bool,
    /// For a session thread: the session record its start will write, stamped with the dispatch
    /// time. Until the thread writes it (after the claim, the gate and the prepare step), this
    /// stands in for it in the dispatch world, so the caps count the session from dispatch on.
    dispatched: Option<SessionRecord>,
    /// The harness (adapter) of a session thread's runner, for the agents view.
    harness: String,
    /// For a schedule job that outlived [`JOB_WAIT`]: its name and the channel its result comes on.
    late: Option<(String, Receiver<std::result::Result<String, String>>)>,
}

/// The loop's state. The config is read through `watcher`; `live` is the last config that
/// validated, and it stays live while the files are rejected.
pub struct Supervisor {
    home: PathBuf,
    watcher: Option<ConfigWatcher>,
    live: Arc<ConfigSet>,
    /// The last rejection reported, so the same bad content is reported once.
    last_rejected: Option<String>,
    stop_requested: bool,
    running: Vec<Running>,
    /// The build-slot token pool (D-66). Lends nothing while `[build_pool]` is absent.
    build_pool: TokenPool,
    /// When the machine was last sampled (stream/observe).
    machine_at: Option<Instant>,
    /// The newest event id when this supervisor started: on a home's first start, the notices up to it
    /// are history and are not sent; the first cycle's own are (stream/train).
    history_until: i64,
    /// `kads stop --drain`: wait for the session units too before exiting (D-115).
    drain: bool,
    /// Launches started by this process, for unique ids (D-115).
    launch_seq: u64,
    /// The last reason sessions ran as threads instead of units, said once per change (D-115).
    thread_reason: Option<String>,
    /// The last failure to read the units' states, said once until it clears.
    units_unreadable: Option<String>,
}

/// How long the config on disk may stay rejected before the owner gets a notice (D-117).
pub const CONFIG_SKEW_NOTICE: chrono::Duration = chrono::Duration::minutes(10);

/// kv: when the config on disk was first rejected in the current spell, and when its notice went.
const REJECTED_SINCE_KEY: &str = "config.rejected.since";
const REJECTED_NOTICED_KEY: &str = "config.rejected.noticed";

/// The config on disk loads: no rejection, no spell.
fn clear_rejected(store: &Store) {
    let _ = store.kv_delete(kads_ui::health::CONFIG_REJECTED_KEY);
    let _ = store.kv_delete(REJECTED_SINCE_KEY);
    let _ = store.kv_delete(REJECTED_NOTICED_KEY);
}

/// Whether a rejection that began at `since` is due its notice at `now`.
fn config_skew_due(since: DateTime<Utc>, now: DateTime<Utc>, noticed: bool) -> bool {
    !noticed && now - since >= CONFIG_SKEW_NOTICE
}

/// Run the supervisor until `kads stop`, a signal, or (with `once`) one cycle and its sessions.
/// `now_override` fixes the clock for every cycle; the CLI passes `--now` through it.
pub fn run(ctx: &Ctx, once: bool, now_override: Option<DateTime<Utc>>) -> Result<()> {
    let (live, watcher, rejected) = load_startup(&ctx.home)?;
    let state = ctx.home.join(&live.repo.paths.state_dir);
    let _pid = PidFile::claim(&state.join(PID_FILE))?;
    install_signal_handlers();
    let mut store = match open_checked(ctx, &live) {
        Ok(store) => store,
        Err(e) => {
            // Refuse to limp on a store that cannot be trusted; tell the owner once, then exit
            // non-zero (systemd's start limit stops the restart loop).
            let text = format!("KADS refused to start: {e:#}");
            let _ = send_direct(&live, &text);
            return Err(e);
        }
    };
    let mut sup = Supervisor {
        home: ctx.home.clone(),
        watcher,
        live: Arc::clone(&live),
        last_rejected: None,
        stop_requested: false,
        running: Vec::new(),
        build_pool: TokenPool::new(),
        machine_at: None,
        history_until: store.conn().query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0)).unwrap_or(0),
        drain: false,
        launch_seq: 0,
        thread_reason: None,
        units_unreadable: None,
    };
    let started = clock(now_override);
    // The config on disk loaded: a rejection recorded by an earlier supervisor (for instance one
    // running an older binary that did not know a new key) no longer holds.
    if rejected.is_none() {
        clear_rejected(&store);
    }
    // A drain marker left by a supervisor that died while draining does not describe this one.
    let _ = store.kv_delete(kads_ui::health::DRAINING_KEY);
    // A supervisor that died mid-work left claims behind; this one owns nothing yet, so its
    // predecessor's in-flight sessions, train lock and running sweeps are released now, each with
    // an event (stream/observe).
    // Session units a predecessor started keep running across its restart (D-115): adopt the ones
    // still active and collect the ones that ended meanwhile, before the claims of lost sessions
    // are released, so an adopted unit's claim is never taken for a lost one.
    let adopted = sup.adopt_units(&mut store, &live, started);
    let is_adopted = |rec: &SessionRecord| {
        adopted.iter().any(|a| {
            a.lane == rec.lane && a.unit == rec.unit && a.dispatched_at.timestamp_millis() == rec.started.timestamp_millis()
        })
    };
    if let Err(e) = reliability::recover_after_restart(&mut store, &live, started, &reliability::process_alive, &is_adopted) {
        note(&store, started, format!("restart recovery failed: {e:#}"));
    }
    // D-151: ports queued before their parent's ranking signals were inherited (a CI fix's port
    // ranked like ordinary work) take them now; idempotent, one event per port changed.
    match kads_train::port::backfill_port_signals(&mut store, started) {
        Ok(fixed) if !fixed.is_empty() => {
            note(&store, started, format!("port signals backfilled on {} port unit(s) (D-151)", fixed.len()))
        }
        Ok(_) => {}
        Err(e) => note(&store, started, format!("port signal backfill failed: {e:#}")),
    }
    if let Err(e) = snapshot_store(&store, &state, started) {
        note(&store, started, format!("store snapshot failed: {e:#}"));
    }
    match rejected {
        Some(errors) => sup.reject(&store, started, &errors),
        None => save_last_good(&state, &live)?,
    }
    let mode = if once { "once" } else { "loop" };
    note(&store, started, format!("supervisor started ({mode}) as pid {}", std::process::id()));
    sd_notify("READY=1");

    loop {
        let now = clock(now_override);
        if SIGNALLED.load(Ordering::SeqCst) && !sup.stop_requested {
            sup.request_stop(&store, now, "signal");
            note(&store, now, "signal received: stopping after running sessions finish");
        }
        // A panic anywhere in a cycle is caught: it is recorded and the next cycle runs. A loop that
        // dies would hold every slot and lane until someone noticed (stream/observe).
        match catch_unwind(AssertUnwindSafe(|| sup.cycle(ctx, &mut store, now))) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => note(&store, now, format!("cycle failed: {e:#}")),
            Err(panic) => note(&store, now, format!("cycle panicked: {}; the supervisor goes on", panic_text(&*panic))),
        }
        sup.reap_into(&mut store, now);
        sd_notify("WATCHDOG=1");
        if once || sup.stop_requested {
            // `--once` waits for the sessions its cycle started, units included (D-115).
            sup.drain |= once;
            break;
        }
        pause(tick_of(&sup.live));
    }
    sup.finish(&mut store, clock(now_override));
    Ok(())
}

/// The text of a caught panic.
fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "(no message)".to_string()
    }
}

/// Tell systemd (Type=notify) the supervisor is ready, or alive (WATCHDOG=1). Nothing happens when
/// `NOTIFY_SOCKET` is not set (not under systemd, or not a notify unit). Errors are ignored.
fn sd_notify(state: &str) {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() else { return };
    let bytes = path.as_encoded_bytes();
    if let Some(name) = bytes.strip_prefix(b"@") {
        // An abstract socket (Linux): a leading NUL instead of '@'.
        use std::os::linux::net::SocketAddrExt;
        if let Ok(addr) = std::os::unix::net::SocketAddr::from_abstract_name(name) {
            let _ = sock.send_to_addr(state.as_bytes(), &addr);
        }
    } else {
        let _ = sock.send_to(state.as_bytes(), Path::new(&path));
    }
}

/// Open the store and check it before the supervisor trusts it: `PRAGMA quick_check` must pass.
/// A store that is locked past the busy timeout, unreadable or corrupt is an error with the fix.
fn open_checked(ctx: &Ctx, set: &ConfigSet) -> Result<Store> {
    let path = ctx.db_path(set);
    let store = Store::open(&path).with_context(|| {
        format!(
            "cannot open the store {} (locked by another process, unreadable, or not a database); \
             check `fuser {}` and the file, then start again",
            path.display(),
            path.display()
        )
    })?;
    match store.quick_check() {
        Ok(None) => Ok(store),
        Ok(Some(problems)) => bail!(
            "the store {} failed its integrity check ({problems}); not running on it. Restore the newest \
             snapshot: stop the service, copy {}/backups/kads-db-<stamp>.db over kads.db (remove kads.db-wal \
             and kads.db-shm), then start again",
            path.display(),
            path.parent().map(|p| p.display().to_string()).unwrap_or_default()
        ),
        Err(e) => bail!("the store {} could not be checked: {e}", path.display()),
    }
}

/// Send one line through the configured notify routes, outside the event log (used when the store
/// itself cannot be trusted). Best effort.
fn send_direct(set: &ConfigSet, text: &str) -> Result<()> {
    for route in routes(set) {
        if route.events.iter().any(|e| e == "pipeline") {
            send_notice(&route.command, text)?;
        }
    }
    Ok(())
}

/// A consistent copy of the store (`VACUUM INTO`) at most once a day, at start: `state/backups/
/// kads-db-<stamp>.db`. Only the newest [`DB_SNAPSHOTS_KEPT`] of these files are kept; nothing
/// else in the folder is touched.
fn snapshot_store(store: &Store, state: &Path, now: DateTime<Utc>) -> Result<()> {
    let dir = state.join("backups");
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let mut ours: Vec<PathBuf> = fs::read_dir(&dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            name.starts_with("kads-db-") && name.ends_with(".db")
        })
        .collect();
    ours.sort();
    let today = format!("kads-db-{}", now.format("%Y%m%d"));
    if ours.iter().any(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&today))) {
        return Ok(());
    }
    let dest = dir.join(format!("kads-db-{}.db", now.format("%Y%m%dT%H%M%SZ")));
    store.snapshot_to(&dest).with_context(|| format!("cannot write {}", dest.display()))?;
    ours.push(dest);
    ours.sort();
    while ours.len() > DB_SNAPSHOTS_KEPT {
        let old = ours.remove(0);
        let _ = fs::remove_file(&old);
    }
    Ok(())
}

fn clock(now_override: Option<DateTime<Utc>>) -> DateTime<Utc> {
    now_override.unwrap_or_else(Utc::now)
}

/// Sleep for `total`, in slices, and return early when a signal arrives.
fn pause(total: Duration) {
    let step = Duration::from_millis(200);
    let deadline = Instant::now() + total;
    while !SIGNALLED.load(Ordering::SeqCst) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        thread::sleep(left.min(step));
    }
}

fn tick_of(set: &ConfigSet) -> Duration {
    parse_duration(&set.policy.global.tick)
        .ok()
        .and_then(|d| d.to_std().ok())
        .unwrap_or(DEFAULT_TICK)
}

/// The config a supervisor starts with: the live set, its watcher (None when the live files are
/// rejected), and the rejection to record.
type Startup = (Arc<ConfigSet>, Option<ConfigWatcher>, Option<Vec<ConfigError>>);

/// Load the config at startup. When the live files are rejected, the last good config is used
/// and the rejection is returned for the caller to record.
fn load_startup(home: &Path) -> Result<Startup> {
    match ConfigWatcher::new(home) {
        Ok(watcher) => Ok((watcher.current(), Some(watcher), None)),
        Err(errors) => match load_last_good(home) {
            Ok(set) => Ok((Arc::new(set), None, Some(errors))),
            Err(e) => bail!(
                "config rejected and no last-good config to fall back on:\n{}\n{e:#}",
                format_errors(&errors)
            ),
        },
    }
}

/// The state directory as the repo.toml on disk names it, or the default when that file does not
/// parse. Used only to find the last-good copy when the full config is rejected.
fn fallback_state_dir(home: &Path) -> PathBuf {
    let state = fs::read_to_string(home.join("repo.toml"))
        .ok()
        .and_then(|text| parse_file_with::<RepoFile>("repo.toml", &text, Strictness::Lenient, &mut Vec::new()).ok())
        .map(|repo| repo.paths.state_dir)
        .unwrap_or_else(|| RepoFile::default().paths.state_dir);
    home.join(state)
}

fn save_last_good(state: &Path, set: &ConfigSet) -> Result<()> {
    fs::create_dir_all(state).with_context(|| format!("cannot create {}", state.display()))?;
    let text = serde_json::to_string(&set.sources)?;
    let tmp = state.join(format!("{LAST_GOOD_FILE}.tmp"));
    fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    fs::rename(&tmp, state.join(LAST_GOOD_FILE))?;
    Ok(())
}

pub(crate) fn load_last_good(home: &Path) -> Result<ConfigSet> {
    let path = fallback_state_dir(home).join(LAST_GOOD_FILE);
    let text = fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let sources: std::collections::BTreeMap<String, String> = serde_json::from_str(&text)?;
    from_sources(home, &sources).map_err(|errors| anyhow!(format_errors(&errors)))
}

pub(crate) fn emit(store: &Store, rec: EventRecord) {
    if let Err(e) = store.append_event(&rec) {
        eprintln!("kads: cannot record event: {e}");
    }
}

/// A supervisor event at `now`.
pub(crate) fn note(store: &Store, now: DateTime<Utc>, summary: impl Into<String>) {
    emit(store, EventRecord::new(EventKind::Supervisor, "supervisor", summary).at(now));
}

/// D-176: probe the network when `[resources] network_gate` is on and the last probe (kv
/// `net.probe`) is `network_probe_every_s` old, and store the answer for the `network` gate. A change
/// between up and down writes one supervisor event; the stall detector sends the notice when the
/// outage outlasts `stall_after`. Takes at most `net::PROBE_TIMEOUT`.
fn probe_network(store: &Store, set: &ConfigSet, now: DateTime<Utc>) {
    use kads_quota::resources::net;
    let res = &set.repo.resources;
    if !res.network_gate {
        return;
    }
    let prev = store.kv_get(net::KV_KEY).ok().flatten().as_deref().and_then(net::parse);
    let every = chrono::Duration::seconds(i64::try_from(res.network_probe_every_s).unwrap_or(i64::MAX / 2));
    if prev.as_ref().is_some_and(|p| p.at <= now && now - p.at < every) {
        return;
    }
    let (up, detail) = net::probe(&res.network_probe_hosts, net::PROBE_TIMEOUT);
    let rec = net::record(prev.as_ref(), now, up, detail);
    let was_up = prev.as_ref().is_none_or(|p| p.up);
    if was_up != rec.up {
        let text = if rec.up {
            let since = prev.as_ref().and_then(|p| p.down_since).map_or_else(String::new, |t| format!(" (down since {})", fmt_local(t)));
            format!("network back: {}{since}", rec.detail)
        } else {
            format!("network down: no probe host reachable, new starts held (gate network): {}", rec.detail)
        };
        note(store, now, text);
    }
    match serde_json::to_string(&rec) {
        Ok(text) => {
            if let Err(e) = store.kv_set(net::KV_KEY, &text, now) {
                note(store, now, format!("network probe not stored: {e}"));
            }
        }
        Err(e) => note(store, now, format!("network probe not stored: {e}")),
    }
}

/// kv key a promotion writes so the `sweep` job runs on the next cycle (D-91).
const SWEEP_KICK_KEY: &str = "sweep.kick";

/// True for a `sweep` job when a promotion happened after its last run.
fn sweep_kicked(store: &Store, job: &JobCfg, last: Option<DateTime<Utc>>) -> bool {
    if job.task != "sweep" {
        return false;
    }
    let Ok(Some(text)) = store.kv_get(SWEEP_KICK_KEY) else { return false };
    let Ok(kick) = DateTime::parse_from_rfc3339(&text) else { return false };
    last.is_none_or(|l| kick.with_timezone(&Utc) > l)
}

/// True for a `worktree-gc` job (D-104) when free disk is under `[resources] disk_floor_gb` plus
/// `[worktree_gc] pressure_margin_gb`, or a btrfs floor is broken (D-163), and its last run is at
/// least `pressure_every` ago. The job
/// then runs before this cycle's dispatch, so a `disk_floor` stall frees space within one cycle;
/// `pressure_every` bounds how often (the job's own `last_run` is the limiter).
fn gc_pressure_kicked(set: &ConfigSet, job: &JobCfg, last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    if job.task != "worktree-gc" || !set.repo.worktree_gc.enabled {
        return false;
    }
    let every = parse_duration(&set.repo.worktree_gc.pressure_every).unwrap_or_else(|_| chrono::Duration::minutes(10));
    if last.is_some_and(|l| now - l < every) {
        return false;
    }
    kads_train::worktree_gc::under_pressure(set, disk_free(set)) || kads_train::worktree_gc::btrfs_pressure(set)
}

/// The `worktree-gc` task (D-104): one collector run, in pressure mode when free disk is under the
/// floor plus the margin. The summary carries the bytes freed and the free space before and after.
fn worktree_gc_job(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    if !set.repo.worktree_gc.enabled {
        return Ok("skipped: [worktree_gc] enabled = false".into());
    }
    let before = disk_free(set);
    let pressure = kads_train::worktree_gc::under_pressure(set, before) || kads_train::worktree_gc::btrfs_pressure(set);
    let report = kads_train::worktree_gc::run(store, set, kads_train::worktree_gc::Opts { now, dry_run: false, pressure })?;
    let after = disk_free(set);
    let fmt = |v: Option<f64>| v.map_or_else(|| "?".to_string(), |g| format!("{g:.1} GB"));
    Ok(format!("{}; free disk {} -> {}", report.summary(), fmt(before), fmt(after)))
}

fn job_last_run(store: &Store, job: &str) -> Result<Option<DateTime<Utc>>> {
    match store.kv_get(&format!("job.{job}.last_run"))? {
        None => Ok(None),
        Some(text) => {
            let at = DateTime::parse_from_rfc3339(&text)
                .with_context(|| format!("bad last_run for job '{job}'"))?;
            Ok(Some(at.with_timezone(&Utc)))
        }
    }
}

fn set_job_last_run(store: &Store, job: &str, now: DateTime<Utc>) -> Result<()> {
    store.kv_set(&format!("job.{job}.last_run"), &now.to_rfc3339(), now)?;
    Ok(())
}

fn disk_free(set: &ConfigSet) -> Option<f64> {
    let res = &set.repo.resources;
    let root = if res.disk_path.is_empty() {
        set.repo.repo.path.as_str()
    } else {
        res.disk_path.as_str()
    };
    free_disk_gb(Path::new(root))
}

/// `git rev-parse <fix_base>` in the repository. None when unset or when git fails.
fn fix_base_sha(set: &ConfigSet) -> Option<String> {
    let base = set.repo.repo.fix_base.trim();
    if base.is_empty() {
        return None;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(&set.repo.repo.path)
        .args(["rev-parse", base])
        .envs(kads_adapters::gitsafe::ceiling_env(std::path::Path::new(&set.repo.repo.path)))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

impl Supervisor {
    /// One pass: config, control requests, schedule jobs, dispatch, notices.
    fn cycle(&mut self, ctx: &Ctx, store: &mut Store, now: DateTime<Utc>) -> Result<()> {
        // The heartbeat `kads status` and `kads doctor` read (D-45): written every cycle.
        let mut prof = Profile::new();
        let result = self.cycle_phases(ctx, store, now, &mut prof);
        prof.print();
        result
    }

    fn cycle_phases(&mut self, ctx: &Ctx, store: &mut Store, now: DateTime<Utc>, prof: &mut Profile) -> Result<()> {
        store.kv_set(kads_ui::heartbeat::TICK_KEY, &now.to_rfc3339(), now)?;
        self.poll_config(store, now);
        self.config_skew_notice(store, now);
        prof.mark("config");
        self.control(store, now)?;
        if self.stop_requested {
            return Ok(());
        }
        let set = Arc::clone(&self.live);
        // Self-recovery (REL-b, D-46) runs before any dispatch, so a fault that cleared since the
        // last cycle does not hold this cycle's starts.
        // Units this process is still claiming, preparing, running or finishing are not stuck,
        // whatever their age (D-183: a job thread outlives its session row while it checks and
        // records what the session left; released then, the unit was claimed a second time on
        // the same worktree and reviewed under the second session).
        let busy = self.live_session_units();
        if let Err(e) = reliability::recover_with(store, &set, now, &reliability::process_alive, &busy) {
            note(store, now, format!("recovery sweep failed: {e:#}"));
        }
        prof.mark("recover");
        // Prepaid budgets (stream/observe): a spent account is blocked before dispatch sees it.
        match kads_quota::budget::enforce(store, &set, now) {
            Ok(lines) => {
                for line in lines {
                    note(store, now, format!("budget: {line}"));
                }
            }
            Err(e) => note(store, now, format!("budget check failed: {e:#}")),
        }
        prof.mark("budget");
        self.sample_machine(store, &set, now);
        prof.mark("machine");
        probe_network(store, &set, now);
        prof.mark("network");
        // Check steps run inline, before dispatch: no session and no lane (DESIGN-ROLES §3).
        if !self.stop_requested {
            let runs_root = ctx.home.join(&set.repo.paths.state_dir).join(&set.repo.paths.runs_dir);
            if let Err(e) = check_run::run_waiting(store, &set, &runs_root, now, check_run::CHECKS_PER_CYCLE) {
                note(store, now, format!("check steps failed: {e:#}"));
            }
        }
        prof.mark("checks");
        let mut dispatch_due = false;
        for job in &set.schedule.job {
            if self.stop_requested {
                break;
            }
            if !job.enabled {
                continue;
            }
            let when = match job_when(job) {
                Ok(when) => when,
                Err(e) => {
                    note(store, now, format!("job '{}': {e}", job.name));
                    continue;
                }
            };
            let last = match job_last_run(store, &job.name) {
                Ok(last) => last,
                Err(e) => {
                    note(store, now, format!("job '{}': {e:#}", job.name));
                    continue;
                }
            };
            if !due(&when, last, now) && !sweep_kicked(store, job, last) && !gc_pressure_kicked(&set, job, last, now) {
                continue;
            }
            // A pause window that stops this job uses up its due time and reports it skipped (D-66).
            if let Some(p) = active_pause(&set.schedule, now, PauseTarget::Job(job)) {
                set_job_last_run(store, &job.name, now)?;
                note(
                    store,
                    now,
                    format!("job '{}': skipped: pause window '{}' until {}", job.name, p.name, fmt_local(p.until)),
                );
                continue;
            }
            set_job_last_run(store, &job.name, now)?;
            if matches!(job.task.as_str(), "dispatch" | "review") {
                dispatch_due = true;
                continue;
            }
            match self.run_job_guarded(ctx, store, &set, job, last, now) {
                Ok(summary) => note(store, now, format!("job '{}': {summary}", job.name)),
                Err(e) => note(store, now, format!("job '{}' failed: {e:#}", job.name)),
            }
            prof.mark(&format!("job:{}", job.name));
        }
        prof.mark("jobs");
        self.update_build_pool(store, &set)?;
        if dispatch_due && !self.stop_requested {
            self.dispatch(ctx, store, &set, now)?;
        } else {
            // Every cycle, dispatching or not: phases move (dispatched -> preparing) between ticks.
            self.publish_in_flight(store, now);
        }
        prof.mark(if dispatch_due { "dispatch" } else { "publish" });
        long_session_notices(store, &set, now)?;
        prof.mark("long");
        // Stall detection runs after dispatch, so a start made this cycle counts as progress.
        if let Err(e) = reliability::check_stalls(store, &set, now) {
            note(store, now, format!("stall check failed: {e:#}"));
        }
        prof.mark("stalls");
        self.health_notices(store, &set, now);
        prof.mark("health");
        notify_from(store, &set, now, Some(self.history_until))?;
        flush_quiet(store, &set, now)?;
        prof.mark("notify");
        Ok(())
    }

    /// Sample the machine once a minute into the bounded history (stream/observe).
    fn sample_machine(&mut self, store: &Store, set: &ConfigSet, now: DateTime<Utc>) {
        if self.machine_at.is_some_and(|t| t.elapsed() < MACHINE_EVERY) {
            return;
        }
        self.machine_at = Some(Instant::now());
        let sessions = store.running_sessions().map(|r| r.len()).unwrap_or(0) + self.in_flight(store).map(|r| r.len()).unwrap_or(0);
        let builds = store
            .running_sessions()
            .map(|r| r.iter().filter(|s| session_builds(set, &s.lane, s.role)).count())
            .unwrap_or(0)
            + self.trains_building();
        let state = self.home.join(&set.repo.paths.state_dir);
        let sample = kads_ui::machine::sample(set, Some(&state), builds, sessions, now);
        if let Err(e) = kads_ui::machine::record(store, &sample, now) {
            note(store, now, format!("machine sample not stored: {e}"));
        }
    }

    /// One pipeline notice for the health checks a person must act on, when that set changes;
    /// nothing while it stays the same; the record clears when they clear, so a return is told
    /// again (stream/observe).
    fn health_notices(&self, store: &Store, set: &ConfigSet, now: DateTime<Utc>) {
        // The world a tick reads; its plan is not needed here, so none is evaluated (D-105).
        let Ok(world) = kads_train::sweep::dispatch_world(set, store, now, kads_ui::live_resources(set)) else { return };
        let h = kads_ui::health::health(set, store, &world, now, None);
        let mut lines = h.actionable();
        lines.sort();
        let text = lines.join("\n");
        // On a home's first evaluation, what is already wrong is the starting point, not news: it is
        // recorded and shown by `kads health`, and only a later change is sent.
        let Some(last) = store.kv_get(HEALTH_NOTIFIED).ok().flatten() else {
            let _ = store.kv_set(HEALTH_NOTIFIED, &text, now);
            return;
        };
        if text == last {
            return;
        }
        let new: Vec<&String> = lines.iter().filter(|l| !last.lines().any(|o| o == l.as_str())).collect();
        if !new.is_empty() {
            let summary = format!("KADS needs you: {}", new.iter().map(|l| l.as_str()).collect::<Vec<_>>().join(" | "));
            emit(
                store,
                EventRecord::new(EventKind::Notify, "health", summary)
                    .at(now)
                    .data(json!({ "severity": "pipeline", "category": "pipeline", "checks": new })),
            );
        }
        let _ = store.kv_set(HEALTH_NOTIFIED, &text, now);
    }

    /// Run one schedule job. Train and sweep start their own threads (quick). Every other job runs
    /// on a thread with its own store connection: a panic in it is caught and reported as a failure,
    /// and a job still running after [`JOB_WAIT`] is left to finish in the background, reported when
    /// it does, and not started again until then (stream/observe).
    fn run_job_guarded(
        &mut self,
        ctx: &Ctx,
        store: &mut Store,
        set: &Arc<ConfigSet>,
        job: &JobCfg,
        last: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<String> {
        if matches!(job.task.as_str(), "train" | "sweep") {
            return self.run_job(ctx, store, set, job, last, now);
        }
        if self.running.iter().any(|r| r.late.as_ref().is_some_and(|(name, _)| name == &job.name) && !r.handle.is_finished()) {
            let since = store.kv_get(&late_key(&job.name))?.unwrap_or_default();
            bail!("not started: the previous run is still going (since {since})");
        }
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        let set2 = Arc::clone(set);
        let job2 = job.clone();
        let db = ctx.db_path(set);
        let handle = thread::spawn(move || {
            let result = match Store::open(&db) {
                Err(e) => Err(format!("cannot open store: {e}")),
                Ok(mut store) => match catch_unwind(AssertUnwindSafe(|| run_inline_job(&ctx2, &mut store, &set2, &job2, last, now))) {
                    Ok(Ok(summary)) => Ok(summary),
                    Ok(Err(e)) => Err(format!("{e:#}")),
                    Err(panic) => Err(format!("panicked: {}", panic_text(&*panic))),
                },
            };
            let _ = tx.send(result);
        });
        // The Clef pass ranks for minutes at a time (`[intake].pass_max_s`); dispatch never waits on
        // it (stream/rest).
        let wait = if job.task == "clef-pass" { job_wait().min(CLEF_PASS_WAIT) } else { job_wait() };
        match rx.recv_timeout(wait) {
            Ok(Ok(summary)) => {
                let _ = handle.join();
                Ok(summary)
            }
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(anyhow!(e))
            }
            Err(RecvTimeoutError::Timeout) => {
                // The health reads this: a job still running an hour later is stuck.
                store.kv_set(&late_key(&job.name), &now.to_rfc3339(), now)?;
                self.running.push(Running {
                    kind: "job",
                    handle: Work::Thread(handle),
                    tokens: 0,
                    builds: false,
                    dispatched: None,
                    harness: String::new(),
                    late: Some((job.name.clone(), rx)),
                });
                Ok(format!(
                    "still running after {} s; left to finish in the background (not started again until it ends)",
                    wait.as_secs()
                ))
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                Err(anyhow!("the job thread ended without a result"))
            }
        }
    }

    /// Check the config directory and apply a change that validates. A rejection keeps the
    /// previous config live and is reported once per distinct content.
    fn poll_config(&mut self, store: &Store, now: DateTime<Utc>) {
        let Some(watcher) = self.watcher.as_mut() else {
            self.retry_watcher(store, now);
            return;
        };
        match watcher.poll() {
            WatchOutcome::Unchanged => {}
            WatchOutcome::Applied { diff, warnings, .. } => {
                let current = watcher.current();
                self.adopt(store, now, current, diff, warnings);
            }
            WatchOutcome::Rejected { errors } => self.reject(store, now, &errors),
        }
    }

    /// The watcher was dropped (startup rejection, or a reload): try to build it again.
    fn retry_watcher(&mut self, store: &Store, now: DateTime<Utc>) {
        match ConfigWatcher::new(&self.home) {
            Ok(watcher) => {
                let current = watcher.current();
                self.watcher = Some(watcher);
                if current.fingerprint() != self.live.fingerprint() {
                    let diff = sources_diff(&self.live.sources, &current.sources);
                    self.adopt(store, now, current, diff, Vec::new());
                } else {
                    self.last_rejected = None;
                    clear_rejected(store);
                }
            }
            Err(errors) => self.reject(store, now, &errors),
        }
    }

    fn adopt(
        &mut self,
        store: &Store,
        now: DateTime<Utc>,
        current: Arc<ConfigSet>,
        diff: String,
        warnings: Vec<String>,
    ) {
        let state = self.home.join(&current.repo.paths.state_dir);
        if let Err(e) = save_last_good(&state, &current) {
            note(store, now, format!("could not save the last-good config: {e:#}"));
        }
        self.live = current;
        self.last_rejected = None;
        clear_rejected(store);
        emit(
            store,
            EventRecord::new(EventKind::ConfigChange, "supervisor", "config applied")
                .at(now)
                .data(json!({ "diff": diff, "warnings": warnings })),
        );
    }

    /// A pipeline notice when the config on disk has been rejected (so differs from the live one)
    /// for longer than [`CONFIG_SKEW_NOTICE`] (D-117): a newer config written before its binary, or
    /// a typo nobody saw. Once per rejection spell.
    fn config_skew_notice(&mut self, store: &Store, now: DateTime<Utc>) {
        let since = store
            .kv_get(REJECTED_SINCE_KEY)
            .ok()
            .flatten()
            .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
            .map(|t| t.with_timezone(&Utc));
        let Some(since) = since else { return };
        let noticed = store.kv_get(REJECTED_NOTICED_KEY).ok().flatten().is_some();
        if !config_skew_due(since, now, noticed) {
            return;
        }
        let _ = store.kv_set(REJECTED_NOTICED_KEY, &now.to_rfc3339(), now);
        let text = store.kv_get(kads_ui::health::CONFIG_REJECTED_KEY).ok().flatten().unwrap_or_default();
        let first = text.lines().next().unwrap_or("").to_string();
        let mins = (now - since).num_minutes();
        emit(
            store,
            EventRecord::new(
                EventKind::Notify,
                "supervisor",
                format!(
                    "config on disk rejected for {mins} min; the supervisor runs on the last good config: {first} \
                     (kads config check; a key from a newer kads needs that binary first)"
                ),
            )
            .at(now)
            .data(json!({ "severity": "pipeline", "category": "pipeline", "check": "config_rejected", "since": since.to_rfc3339() })),
        );
    }

    fn reject(&mut self, store: &Store, now: DateTime<Utc>, errors: &[ConfigError]) {
        // The rejection spell's start survives a restart, so a crash-looping supervisor still tells.
        if store.kv_get(REJECTED_SINCE_KEY).ok().flatten().is_none() {
            let _ = store.kv_set(REJECTED_SINCE_KEY, &now.to_rfc3339(), now);
        }
        let text = format_errors(errors);
        if self.last_rejected.as_deref() == Some(text.as_str()) {
            return;
        }
        // The health line reads this: the supervisor runs on the last good config until it clears.
        let _ = store.kv_set(kads_ui::health::CONFIG_REJECTED_KEY, &text, now);
        self.last_rejected = Some(text);
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        let first = lines.first().cloned().unwrap_or_default();
        emit(
            store,
            EventRecord::new(
                EventKind::ConfigRejected,
                "supervisor",
                format!("config rejected, previous config stays live: {first}"),
            )
            .at(now)
            .data(json!({ "errors": lines })),
        );
    }

    /// Stop starting work. The first request writes the drain marker the health reads (DRAINING
    /// instead of red while the running sessions finish); `finish` deletes it.
    fn request_stop(&mut self, store: &Store, now: DateTime<Utc>, reason: &str) {
        if self.stop_requested {
            return;
        }
        self.stop_requested = true;
        let marker = kads_ui::health::drain_marker(std::process::id(), now, reason);
        if let Err(e) = store.kv_set(kads_ui::health::DRAINING_KEY, &marker, now) {
            note(store, now, format!("drain marker not written: {e}"));
        }
    }

    /// Control requests, oldest first. Each is marked done once handled.
    fn control(&mut self, store: &Store, now: DateTime<Utc>) -> Result<()> {
        for (id, request) in store.pending_control()? {
            match request.as_str() {
                "stop" => {
                    self.request_stop(store, now, "kads stop");
                    note(store, now, "stop requested: no new work; session units keep running for the next supervisor, threads finish");
                }
                "stop-drain" => {
                    self.drain = true;
                    self.request_stop(store, now, "kads stop --drain");
                    note(store, now, "stop requested (drain): no new work, running sessions finish");
                }
                "reload" => {
                    note(store, now, "config reload requested");
                    self.watcher = None;
                    self.retry_watcher(store, now);
                }
                other => note(store, now, format!("unknown control request '{other}' ignored")),
            }
            store.mark_control_done(id, now)?;
        }
        Ok(())
    }

    /// A schedule job other than dispatch. Returns the one-line summary for its event.
    fn run_job(
        &mut self,
        ctx: &Ctx,
        store: &mut Store,
        set: &Arc<ConfigSet>,
        job: &JobCfg,
        last: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<String> {
        match job.task.as_str() {
            "train" => {
                // The merge train is a build: it waits for a free build slot (D-66).
                if let Some(pool) = &set.repo.build_pool {
                    let sessions = store
                        .running_sessions()?
                        .iter()
                        .filter(|s| session_builds(set, &s.lane, s.role))
                        .count();
                    let used = sessions + self.trains_building();
                    if used >= pool.max_builds as usize {
                        return Ok(format!(
                            "skipped: build pool full ({used} of {} build slots in use)",
                            pool.max_builds
                        ));
                    }
                }
                Ok(self.start_train(ctx, set, now))
            }
            "sweep" => self.start_sweep(ctx, store, set, now),
            _ => run_inline_job(ctx, store, set, job, last, now),
        }
    }
}

/// A schedule job that runs to completion on the calling thread (every task but train and sweep).
fn run_inline_job(
    ctx: &Ctx,
    store: &mut Store,
    set: &Arc<ConfigSet>,
    job: &JobCfg,
    last: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<String> {
    {
        match job.task.as_str() {
            "quota-probe" => {
                let probed = quota_probe(store, set, now)?;
                // D-54: step each [[pace]] table once per tick. No tables: nothing is added.
                let mut paced = kads_quota::pace::step_paces(store, set, now)?;
                // D-132: learn each weekly-reserve rate. No learning reserve: nothing is added.
                paced.extend(kads_quota::protect::step_weekly_rates(store, set, now)?);
                Ok(if paced.is_empty() { probed } else { format!("{probed}; {}", paced.join("; ")) })
            }
            "train-watch" => Ok(kads_train::watch::tick(store, set, now)?),
            "autopilot" => {
                // The autopilot also releases stale running records a dead supervisor left behind
                // (stream/observe): a train lock or a sweep whose owner is gone.
                let stale = reliability::release_dead_owners(store, now, &reliability::process_alive)?;
                let summary = autopilot(store, set, now)?;
                Ok(if stale == 0 { summary } else { format!("{summary}; {stale} stale record(s) released") })
            }
            "digest" => digest_job(store, set, last, now),
            "doctor" => doctor_job(store, set, now),
            "backup" => {
                let dir = ctx.home.join(&set.repo.paths.state_dir).join("backups");
                let report = kads_train::backup(store, &dir, now)?;
                Ok(format!("snapshot {}", report.dir.display()))
            }
            "import-new" => {
                // D-84: the task preparation that feeds the queue is still the legacy pipeline's.
                let dir = std::path::PathBuf::from(&set.repo.paths.legacy_dir);
                if !dir.is_dir() {
                    return Ok(format!("skipped: [paths] legacy_dir {} is not a directory", dir.display()));
                }
                let got = crate::import::import_new(store, &dir, now, Some(set))?;
                Ok(if got.changed {
                    format!(
                        "{} new unit(s), {} waiting feature(s) now ready; intake: {} duplicate(s), {} refused; {} unreadable row(s)",
                        got.added, got.readied, got.duplicates, got.rejected, got.skipped
                    )
                } else {
                    "legacy files unchanged".to_string()
                })
            }
            "ci" => ci_job(ctx, store, set, now),
            "patrol" => crate::patrol::patrol_job(store, set, now),
            "prevention" => kads_job::prevention::run(store, set, now),
            "worktree-gc" => worktree_gc_job(store, set, now),
            "clef-pass" => {
                let mut intake = kads_job::intake::Intake::new(set);
                let r = intake.clef_pass_report(store, now)?;
                let mut line = format!("{} unit(s) ranked by Clef; {} still waiting for Clef", r.ranked, r.pending);
                if r.sweep {
                    line.push_str(&format!("; re-rank sweep: Clef ranked {} of {} open unit(s)", r.pool_ranked, r.pool_total));
                    if !r.duplicates.is_empty() {
                        line.push_str(&format!("; duplicates linked: {}", r.duplicates.join(", ")));
                    }
                }
                if let Some(ms) = r.ms_per_call {
                    line.push_str(&format!("; {ms:.0} ms per rank"));
                }
                if let Some(why) = &r.stopped {
                    line.push_str(&format!("; stopped: {why}"));
                }
                Ok(line)
            }
            task => match task.strip_prefix("stage:") {
                Some(name) => stage_job(ctx, store, set, name, now),
                None => bail!("unknown task '{task}'"),
            },
        }
    }
}

impl Supervisor {

    /// The merge train runs on its own thread; at most one runs at a time.
    fn start_train(&mut self, ctx: &Ctx, set: &Arc<ConfigSet>, now: DateTime<Utc>) -> String {
        if self.running.iter().any(|r| r.kind == "train" && !r.handle.is_finished()) {
            return "previous train still running; skipped".to_string();
        }
        // D-97: ask the flow before the train starts.
        if let Ok(store) = Store::open(&ctx.db_path(set)) {
            if let Some(why) = kads_dispatch::flow::gate_action(&store, set, now, "train-start", "train", "start the merge train", false) {
                return format!("not started: {why}");
            }
        }
        let set = Arc::clone(set);
        let db = ctx.db_path(&set);
        let handle = thread::spawn(move || {
            let mut store = match Store::open(&db) {
                Ok(store) => store,
                Err(e) => {
                    eprintln!("kads: train: cannot open store: {e}");
                    return;
                }
            };
            let verdict = run_train(TrainCtx {
                repo: &set.repo,
                store: &mut store,
                now,
                force: false,
                dry_run: false,
                disk_free_gb: disk_free(&set),
                cfg: Some(&set),
                sweep: Some(&set.policy.sweep_gate),
            });
            // D-91: a promotion makes the sweep job due at once (it sweeps the new fix base).
            if let Ok(kads_train::verdict::TrainVerdict::Promoted { .. }) = &verdict {
                let _ = store.kv_set(SWEEP_KICK_KEY, &Utc::now().to_rfc3339(), Utc::now());
            }
            let summary = match verdict {
                Ok(verdict) => format!("train {}", verdict.label()),
                Err(e) => format!("train failed: {e:#}"),
            };
            note(&store, Utc::now(), summary);
        });
        self.running.push(Running { kind: "train", handle: Work::Thread(handle), tokens: 0, builds: true, dispatched: None, harness: String::new(), late: None });
        "started".to_string()
    }

    /// The Terra sweep job: picks the next sweep for the current fix base (the gate's base: kv
    /// `fix_base`, else the configured one) and runs it on its own thread, so a long GUI sweep does not
    /// hold up dispatch. At most one sweep runs at a time. The thread records the outcome through
    /// `sweep_run` (`running`, then `complete`, `failed` or `error`) and notes the summary when done.
    fn start_sweep(&mut self, ctx: &Ctx, store: &Store, set: &Arc<ConfigSet>, now: DateTime<Utc>) -> Result<String> {
        use kads_train::sweep::{ingest_findings, next_sweep, preflight, recover_stale, run_picked, SweepPick};
        if self.running.iter().any(|r| r.kind == "sweep" && !r.handle.is_finished()) {
            return Ok("previous sweep still running; skipped".to_string());
        }
        let cfg = &set.policy.sweep_gate;
        let base = kads_train::train::current_fix_base(store, &set.repo)?;
        let mut lines: Vec<String> = Vec::new();
        // D-91: no sweep of ours runs, so a `running` record past stale_after is a dead one.
        if kads_train::sweep::active(cfg, &base) {
            let stale = recover_stale(store, cfg, &base, now)?;
            if !stale.is_empty() {
                lines.push(format!("stale running sweep(s) {} recorded as error and due again", stale.join(", ")));
            }
            // Findings of a finished sweep not yet taken in (the supervisor may have died after the
            // script finished). Intake makes this idempotent; the marker only saves the reread.
            for kind in &cfg.kinds {
                let Some(rec) = kads_train::sweep::sweep_record(store, &base, kind)? else { continue };
                if !matches!(rec.status.as_str(), "complete" | "failed") {
                    continue;
                }
                let marker = format!("sweep.{}.{kind}.ingested", kads_train::sweep::train_suffix(&base));
                if store.kv_get(&marker)?.as_deref() == Some(rec.at.as_str()) {
                    continue;
                }
                let got = ingest_findings(store, set, &base, kind, now)?;
                store.kv_set(&marker, &rec.at, now)?;
                lines.push(format!("sweep {kind} findings: {}", got.line()));
            }
        }
        let (kind, argv) = match next_sweep(store, cfg, &base)? {
            SweepPick::Off => return Ok("gate off".to_string()),
            SweepPick::Nothing(why) => {
                lines.push(why);
                return Ok(lines.join("; "));
            }
            SweepPick::Run { kind, argv } => (kind, argv),
        };
        if let Err(why) = preflight(cfg, &base, &kind) {
            lines.push(format!("sweep {kind} not started: {why}"));
            return Ok(lines.join("; "));
        }
        // D-97: ask the flow before the sweep starts (the phase of this base, read fresh).
        let _ = store.kv_set(kads_dispatch::flow::KV_SWEEP_PHASE, &kads_train::sweep::phase(store, cfg, &base), now);
        if let Some(why) = kads_dispatch::flow::gate_action(store, set, now, "sweep-start", "sweep", &format!("start sweep {kind}"), false) {
            lines.push(format!("sweep {kind} not started: {why}"));
            return Ok(lines.join("; "));
        }
        let set = Arc::clone(set);
        let db = ctx.db_path(&set);
        let started = format!("started sweep {kind} for {}", kads_train::sweep::train_suffix(&base));
        let handle = thread::spawn(move || {
            let store = match Store::open(&db) {
                Ok(store) => store,
                Err(e) => {
                    eprintln!("kads: sweep: cannot open store: {e}");
                    return;
                }
            };
            let mut summary = match run_picked(&store, &set.policy.sweep_gate, &base, &kind, &argv, Utc::now()) {
                Ok(line) => line,
                Err(e) => format!("sweep {kind} failed to record: {e:#}"),
            };
            // D-91: the sweep's findings enter through intake as sweep findings of this train.
            let finished = kads_train::sweep::sweep_record(&store, &base, &kind)
                .ok()
                .flatten()
                .filter(|r| matches!(r.status.as_str(), "complete" | "failed"));
            if let Some(rec) = finished {
                match ingest_findings(&store, &set, &base, &kind, Utc::now()) {
                    Ok(got) => {
                        let marker = format!("sweep.{}.{kind}.ingested", kads_train::sweep::train_suffix(&base));
                        let _ = store.kv_set(&marker, &rec.at, Utc::now());
                        summary.push_str(&format!("; findings: {}", got.line()));
                    }
                    Err(e) => summary.push_str(&format!("; findings not taken in yet ({e:#}); the next sweep job retries")),
                }
            }
            note(&store, Utc::now(), summary);
        });
        self.running.push(Running { kind: "sweep", handle: Work::Thread(handle), tokens: 0, builds: false, dispatched: None, harness: String::new(), late: None });
        lines.push(started);
        Ok(lines.join("; "))
    }

    /// Start a session for each start the tick plans. The runner is built first: a start whose
    /// runner cannot be built is refused (see [`cannot_start`]) and gets no Dispatch event, no
    /// `note_dispatch` and no thread. Otherwise each start gets a Dispatch event, a
    /// `note_dispatch`, and a thread.
    fn dispatch(&mut self, ctx: &Ctx, store: &mut Store, set: &Arc<ConfigSet>, now: DateTime<Utc>) -> Result<()> {
        self.publish_in_flight(store, now);
        let in_flight = self.in_flight(store)?;
        let (world, plan) = tick_with(set, store, now, self.trains_building(), in_flight)?;
        store.record_tick(now, &plan.results)?;
        if kads_dispatch::flow::mode(set) != kads_core::prove::drive::Mode::Off {
            if let Ok(base) = kads_train::train::current_fix_base(store, &set.repo) {
                let _ = store.kv_set(kads_dispatch::flow::KV_SWEEP_PHASE, &kads_train::sweep::phase(store, &set.policy.sweep_gate, &base), now);
            }
        }
        for check in &plan.flow {
            kads_dispatch::flow::record(store, now, check);
        }
        let runs_root = ctx.home.join(&set.repo.paths.state_dir).join(&set.repo.paths.runs_dir);
        let db = ctx.db_path(set);
        for start in plan.starts {
            if skip_non_session(store, set, &start, now)? {
                continue;
            }
            // A step on a generic role runs on the agent its selection picks; classic starts run
            // on the lane's own runner, as before.
            let picked = if generic_role(set, &start.step).is_some() {
                generic_pick(set, &world, &start).map(|(built, pick)| (built, Some(pick)))
            } else {
                match set.lane(&start.lane) {
                    Some(lane) => build_runner(set, lane),
                    None => Err(anyhow!("no lane '{}' in lanes.toml", start.lane)),
                }
                .map(|built| (built, None))
            };
            let (mut built, pick) = match picked {
                Ok(picked) => picked,
                Err(e) => {
                    cannot_start(store, set, &start.lane, &e, now)?;
                    continue;
                }
            };
            // A build session gets its make parallelism from the pool: one job plus the tokens it borrows (D-66).
            let builds = set.repo.build_pool.is_some() && session_builds(set, &start.lane, start.role);
            let mut tokens = 0;
            if let (true, Some(pool)) = (builds, &set.repo.build_pool) {
                tokens = self.build_pool.borrow(fallback_jobs(pool).saturating_sub(1));
                built.0 = Box::new(BuildEnvRunner::new(built.0, build_env(1 + tokens)));
            }
            let via = if start.via_failover { " (via failover)" } else { "" };
            let mut event = EventRecord::new(
                EventKind::Dispatch,
                "supervisor",
                format!(
                    "{} starts {} as {}{via}",
                    start.lane,
                    start.unit,
                    start.account.as_deref().unwrap_or("-")
                ),
            )
            .at(now)
            .lane(start.lane.as_str())
            .unit(start.unit.as_str())
            .data(json!({
                "role": start.role,
                "via_failover": start.via_failover,
                "models": start.models,
            }));
            if let Some(account) = &start.account {
                event = event.account(account.as_str());
            }
            store.append_event(&event)?;
            store.note_dispatch(&start.lane, now)?;
            let dispatched = Some(placeholder(&start, &built.1, pick.as_ref(), now));
            let harness = kads_ui::agents::harness_for(set, &built.1);
            if let Some(unit) = self.try_launch_unit(ctx, store, set, &start, &built.1, &harness, pick.as_ref(), builds.then_some(1 + tokens), now) {
                self.running.push(Running { kind: "session", handle: Work::Unit(Box::new(unit)), tokens, builds, dispatched, harness, late: None });
                continue;
            }
            let handle = spawn_session(Arc::clone(set), db.clone(), runs_root.clone(), start, built, pick, now);
            self.running.push(Running { kind: "session", handle: Work::Thread(handle), tokens, builds, dispatched, harness, late: None });
        }
        // Publish again with this tick's starts, so other processes see them before the next cycle.
        self.publish_in_flight(store, now);
        Ok(())
    }

    /// Write the in-flight set to the store for other processes (`kads status`, `why`, `agents`,
    /// the GUI and MCP). A failure is noted, never fatal: dispatch here does not depend on it.
    fn publish_in_flight(&self, store: &Store, now: DateTime<Utc>) {
        let entries = match self.in_flight_entries(store) {
            Ok(entries) => entries,
            Err(e) => {
                note(store, now, format!("cannot list in-flight sessions: {e:#}"));
                return;
            }
        };
        if let Err(e) = store.publish_in_flight(std::process::id(), &entries, now) {
            note(store, now, format!("cannot publish in-flight sessions: {e:#}"));
        }
    }

    /// Sessions this process dispatched whose thread is alive but has not written its session
    /// record yet: the unit is being claimed, gated, or its tree prepared (D-74, a configure and
    /// build that can take minutes). The store does not list them as running, so without these the
    /// next tick would see their slots free and start more. A thread's record is found by lane,
    /// unit and start time: every job stamps it with the dispatch time (millisecond precision in
    /// the store).
    fn in_flight(&self, store: &Store) -> Result<Vec<SessionRecord>> {
        Ok(self.in_flight_entries(store)?.into_iter().map(|e| e.record).collect())
    }

    /// D-183: the unit of every session thread (or session unit) this process dispatched that has
    /// not finished, whatever its phase: before its session row exists (claim, gate, prepare),
    /// while the row is running, and after the row is finished while the job still runs its
    /// post-session checks (negctl, submit checks, the review decision) and writes the outcome.
    fn live_session_units(&self) -> Vec<String> {
        self.running
            .iter()
            .filter(|r| !r.handle.is_finished())
            .filter_map(|r| r.dispatched.as_ref().map(|rec| rec.unit.clone()))
            .collect()
    }

    /// [`Self::in_flight`] with each session's phase: `dispatched` until its thread has claimed
    /// the unit, then `preparing` (the tree is prepared, the session set up) until its row exists.
    fn in_flight_entries(&self, store: &Store) -> Result<Vec<InFlightEntry>> {
        let mut out = Vec::new();
        for r in &self.running {
            let Some(rec) = &r.dispatched else {
                continue;
            };
            if r.handle.is_finished() {
                continue;
            }
            let at = rec.started.timestamp_millis();
            let written = store
                .sessions_for_unit(&rec.unit)?
                .iter()
                .any(|s| s.lane == rec.lane && s.started.timestamp_millis() >= at);
            if written {
                continue;
            }
            let claimed = store.get_unit(&rec.unit)?.is_some_and(|u| {
                let busy = u.status.is_running() || u.state == Some(kads_core::model::StepState::Running);
                busy && u.updated_at.timestamp_millis() >= at
            });
            let phase = if claimed { "preparing" } else { "dispatched" };
            out.push(InFlightEntry { record: rec.clone(), phase: phase.to_string(), harness: r.harness.clone() });
        }
        Ok(out)
    }

    /// Merge trains running in this process (D-66).
    fn trains_building(&self) -> usize {
        self.running.iter().filter(|r| r.kind == "train" && !r.handle.is_finished()).count()
    }

    /// The pool's token budget for this cycle (D-66): the target for the memory now free, applied
    /// while no build runs. A build in flight keeps its tokens, so none are refilled under it.
    fn update_build_pool(&mut self, store: &Store, set: &ConfigSet) -> Result<()> {
        let Some(cfg) = &set.repo.build_pool else {
            return Ok(());
        };
        self.reap();
        // Unknown free memory counts as none: the pool then lends nothing extra (fail closed).
        let mem = available_ram_gb().unwrap_or(0.0);
        let stored = store.running_sessions()?.iter().any(|s| session_builds(set, &s.lane, s.role));
        let idle = !stored && !self.running.iter().any(|r| r.builds);
        self.build_pool.update(token_target(cfg, mem), idle);
        Ok(())
    }

    /// [`Self::reap`], and record what the reaped threads left to say: the summary of a schedule
    /// job that finished after the loop stopped waiting for it (as the job's own event, so the
    /// health reads it), and a thread that panicked (stream/observe). A session unit that is no
    /// longer active is collected (D-115).
    fn reap_into(&mut self, store: &mut Store, now: DateTime<Utc>) {
        self.refresh_units(store, now);
        let mut keep = Vec::with_capacity(self.running.len());
        for running in self.running.drain(..) {
            if !running.handle.is_finished() {
                keep.push(running);
                continue;
            }
            self.build_pool.give_back(running.tokens);
            let kind = running.kind;
            if let Some((name, rx)) = &running.late {
                match rx.try_recv() {
                    Ok(Ok(summary)) => note(store, now, format!("job '{name}': (finished late) {summary}")),
                    Ok(Err(e)) => note(store, now, format!("job '{name}' failed: (finished late) {e}")),
                    Err(_) => note(store, now, format!("job '{name}' failed: its thread ended without a result")),
                }
                let _ = store.kv_delete(&late_key(name));
            }
            if let Work::Unit(unit) = &running.handle {
                collect_unit(store, &self.live.clone(), unit, now);
            }
            if running.handle.join().is_err() {
                note(store, now, format!("a {kind} thread panicked; its slot is free again"));
            }
        }
        self.running = keep;
    }

    /// Drop the handles of finished threads, and give their tokens back to the pool (D-66). Session
    /// units wait for [`Self::reap_into`], which collects them.
    fn reap(&mut self) {
        let mut keep = Vec::with_capacity(self.running.len());
        for running in self.running.drain(..) {
            if running.handle.is_finished() && matches!(running.handle, Work::Thread(_)) {
                self.build_pool.give_back(running.tokens);
                if running.handle.join().is_err() {
                    eprintln!("kads: a {} thread panicked", running.kind);
                }
            } else {
                keep.push(running);
            }
        }
        self.running = keep;
    }

    /// Read the state of every session unit not yet seen ended, with one `systemctl show` (D-115).
    /// A failure to read keeps them all running (no slot is freed on a guess) and is said once.
    fn refresh_units(&mut self, store: &Store, now: DateTime<Utc>) {
        let names: Vec<String> = self
            .running
            .iter()
            .filter_map(|r| match &r.handle {
                Work::Unit(u) if !u.finished => Some(u.spec.unit_name.clone()),
                _ => None,
            })
            .collect();
        if names.is_empty() {
            return;
        }
        let ctl = UnitCtl::new(&self.live.policy.sessions);
        let states = match ctl.states(&names) {
            Ok(states) => {
                if self.units_unreadable.take().is_some() {
                    note(store, now, "session units readable again");
                }
                states
            }
            Err(e) => {
                let text = format!("{e:#}");
                if self.units_unreadable.as_deref() != Some(text.as_str()) {
                    note(store, now, format!("cannot read the session units' states (they count as running): {text}"));
                    self.units_unreadable = Some(text);
                }
                return;
            }
        };
        for r in &mut self.running {
            if let Work::Unit(u) = &mut r.handle {
                if let Some(st) = states.get(&u.spec.unit_name) {
                    // An outcome on disk is the end even if systemd still shows the unit stopping.
                    u.finished = !st.running() || (st.active == "deactivating" && u.dir.join(session_unit::OUTCOME_FILE).exists());
                    u.state = Some(st.clone());
                }
            }
        }
    }

    /// Start a session unit for `start` when unit mode is on (D-115). None: run it as a thread
    /// (thread mode, or the unit could not be started; said as an event).
    #[allow(clippy::too_many_arguments)]
    fn try_launch_unit(
        &mut self,
        ctx: &Ctx,
        store: &Store,
        set: &ConfigSet,
        start: &Start,
        label: &str,
        harness: &str,
        pick: Option<&GenericPick>,
        build_jobs: Option<u32>,
        now: DateTime<Utc>,
    ) -> Option<UnitRun> {
        let cfg = &set.policy.sessions;
        if let Err(reason) = session_unit::unit_mode(cfg) {
            if self.thread_reason.as_deref() != Some(reason.as_str()) {
                note(store, now, format!("sessions run as supervisor threads: {reason}"));
                self.thread_reason = Some(reason);
            }
            return None;
        }
        self.thread_reason = None;
        self.launch_seq += 1;
        let id = session_unit::new_id(self.launch_seq);
        let (memory_high, memory_max) = session_unit::memory_limits(set, &start.lane, pick.map(|p| p.agent.as_str()));
        let spec = LaunchSpec {
            format: session_unit::LAUNCH_FORMAT,
            unit_name: format!("{}{id}", cfg.unit_prefix),
            id,
            lane: start.lane.clone(),
            unit: start.unit.clone(),
            role: start.role,
            step: start.step.clone(),
            account: start.account.clone(),
            via_failover: start.via_failover,
            models: start.models.clone(),
            agent: pick.map(|p| p.agent.clone()),
            agent_account: pick.and_then(|p| p.account.clone()),
            build_jobs,
            label: label.to_string(),
            harness: harness.to_string(),
            dispatched_at: now,
            memory_high,
            memory_max,
        };
        match session_unit::launch(&UnitCtl::new(cfg), set, &ctx.home, &spec) {
            Ok(dir) => Some(UnitRun { spec, dir, state: None, finished: false }),
            Err(e) => {
                note(
                    store,
                    now,
                    format!("{} on {}: session unit {} not started ({e:#}); running it as a thread", start.lane, start.unit, spec.unit_name),
                );
                None
            }
        }
    }

    /// At start (D-115): every launch not yet collected is adopted when its unit still runs, and
    /// collected when it ended while no supervisor watched. Returns the adopted launches.
    fn adopt_units(&mut self, store: &mut Store, set: &ConfigSet, now: DateTime<Utc>) -> Vec<LaunchSpec> {
        let root = session_unit::launches_root(&self.home, set);
        let pending = session_unit::pending(&root, now);
        if pending.is_empty() {
            return Vec::new();
        }
        let names: Vec<String> = pending.iter().map(|(_, s)| s.unit_name.clone()).collect();
        let states = match UnitCtl::new(&set.policy.sessions).states(&names) {
            Ok(states) => states,
            Err(e) => {
                // Unknown: treat every pending launch as running, so none is released on a guess; the
                // next refresh reads them again.
                note(store, now, format!("cannot read the session units' states at start (all {} adopted): {e:#}", names.len()));
                names.iter().map(|n| (n.clone(), UnitState { active: "active".into(), ..UnitState::default() })).collect()
            }
        };
        let mut adopted = Vec::new();
        for (dir, spec) in pending {
            let st = states.get(&spec.unit_name).cloned().unwrap_or_default();
            let mut unit = UnitRun { spec: spec.clone(), dir, state: Some(st.clone()), finished: !st.running() };
            if unit.finished {
                collect_unit(store, set, &unit, now);
                continue;
            }
            unit.finished = false;
            let tokens = if spec.build_jobs.is_some() { self.build_pool.borrow(spec.tokens()) } else { 0 };
            let dispatched = Some(placeholder(&spec.start(), &spec.label, spec.pick().as_ref(), spec.dispatched_at));
            note(store, now, format!("{} on {}: adopted running session unit {}", spec.lane, spec.unit, spec.unit_name));
            self.running.push(Running {
                kind: "session",
                handle: Work::Unit(Box::new(unit)),
                tokens,
                builds: spec.build_jobs.is_some(),
                dispatched,
                harness: spec.harness.clone(),
                late: None,
            });
            adopted.push(spec);
        }
        adopted
    }

    /// Wait for every thread still running, then record the stop. Session units keep running for
    /// the next supervisor to adopt (D-115), unless this is `--once` or `kads stop --drain`.
    fn finish(&mut self, store: &mut Store, now: DateTime<Utc>) {
        sd_notify("STOPPING=1");
        // Waiting for sessions can take hours: keep the systemd watchdog fed while it does.
        loop {
            let waiting = self.running.iter().any(|r| match &r.handle {
                Work::Thread(h) => !h.is_finished(),
                Work::Unit(u) => self.drain && !u.finished,
            });
            if !waiting {
                break;
            }
            sd_notify("WATCHDOG=1");
            thread::sleep(Duration::from_millis(500));
            if self.drain {
                self.refresh_units(store, now);
            }
        }
        let mut left = Vec::new();
        for running in self.running.drain(..) {
            if let Work::Unit(unit) = &running.handle {
                if unit.finished {
                    collect_unit(store, &self.live, unit, now);
                } else {
                    left.push(unit.spec.unit_name.clone());
                }
                continue;
            }
            let panicked = running.handle.join().is_err();
            if let Some((name, rx)) = &running.late {
                match rx.try_recv() {
                    Ok(Ok(summary)) => note(store, now, format!("job '{name}': (finished late) {summary}")),
                    Ok(Err(e)) => note(store, now, format!("job '{name}' failed: (finished late) {e}")),
                    Err(_) => note(store, now, format!("job '{name}' failed: its thread ended without a result")),
                }
                let _ = store.kv_delete(&late_key(name));
            }
            if panicked {
                note(store, now, format!("a {} thread panicked", running.kind));
            }
        }
        // The stop is stamped when it happens, not when it was asked for: a drain can take hours
        // (live 2026-11-21: asked 23:15, exited 23:53, both stamped 23:15). A fixed `--now` ahead
        // of the clock is kept.
        let now = now.max(Utc::now());
        if !left.is_empty() {
            note(store, now, format!("{} session unit(s) keep running for the next supervisor: {}", left.len(), left.join(", ")));
        }
        let _ = store.publish_in_flight(std::process::id(), &[], now);
        let _ = store.kv_delete(kads_ui::health::DRAINING_KEY);
        note(store, now, "supervisor stopped");
    }
}

/// Collect a session unit that ended (D-115): its outcome was recorded by `kads session-run`; a unit
/// with none (killed, out of memory, crashed) is a lost session: its claims are released as a
/// panicked thread's are, with an event naming the unit and its result.
fn collect_unit(store: &mut Store, set: &ConfigSet, unit: &UnitRun, now: DateTime<Utc>) {
    let spec = &unit.spec;
    if let Some(outcome) = session_unit::read_outcome(&unit.dir) {
        session_unit::mark_collected(&unit.dir, &format!("outcome: {}", outcome.summary));
        return;
    }
    let result = unit.state.as_ref().map(|s| format!("{}/{} result {}", s.active, s.sub, s.result)).unwrap_or_default();
    let released = reliability::release_after_panic(store, set, &spec.lane, &spec.unit, spec.dispatched_at, now)
        .unwrap_or_else(|e| format!("release failed: {e:#}"));
    emit(
        store,
        EventRecord::new(
            EventKind::Supervisor,
            "supervisor",
            format!(
                "{} on {} failed: session unit {} ended without an outcome ({result}; journalctl --user -u {}); {released}",
                spec.lane, spec.unit, spec.unit_name, spec.unit_name
            ),
        )
        .at(now)
        .lane(spec.lane.as_str())
        .unit(spec.unit.as_str())
        .data(json!({ "unit_name": spec.unit_name, "launch": spec.id, "result": result, "lost": true })),
    );
    session_unit::mark_collected(&unit.dir, &format!("lost: {result}"));
}

/// A runner as [`build_runner`] returns it: the runner, its label (model id or `pairing:<name>`),
/// and the lane's caps.
pub(crate) type Built = (Box<dyn SessionRunner>, String, Caps);

/// The stand-in for the session record a dispatched start will write: its lane, unit, role,
/// account and model label as the job records them, started at the dispatch time. It counts in
/// the dispatch world until the real record exists (see [`Supervisor::in_flight`]).
pub(crate) fn placeholder(start: &Start, label: &str, pick: Option<&GenericPick>, now: DateTime<Utc>) -> SessionRecord {
    let account = pick.and_then(|p| p.account.clone()).or_else(|| start.account.clone());
    SessionRecord {
        id: 0,
        unit: start.unit.clone(),
        lane: start.lane.clone(),
        role: start.role,
        purpose: "dispatched".to_string(),
        account,
        model: label.to_string(),
        adapter: String::new(),
        started: now,
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: Some(std::process::id()),
        detail: "dispatched; no session record yet (claim or prepare)".to_string(),
    }
}

/// A start the supervisor cannot run because its runner cannot be built. Records one Supervisor
/// event, and a rest on the lane alone (stream/rest: a runner that cannot be built is the lane's
/// config, never the model's), so the `lane_resting` gate holds this lane until the rest clears
/// while other lanes on the same models keep running. No claim is made and no Dispatch event is
/// written.
fn cannot_start(
    store: &Store,
    set: &ConfigSet,
    lane: &str,
    error: &anyhow::Error,
    now: DateTime<Utc>,
) -> Result<()> {
    note(store, now, format!("lane {lane} cannot start: {error:#}"));
    if set.lane(lane).is_some() {
        let until = now + chrono::Duration::from_std(UNBUILDABLE_REST)?;
        let reason = format!("runner build failed: {error:#}");
        kads_job::rest_scope::rest_lane_for(store, lane, "the lane's runner cannot be built", &reason, until, "supervisor", now)?;
    }
    Ok(())
}

/// The agent a generic-engine start runs as, with the account it runs under.
#[derive(Debug, Clone, PartialEq)]
pub struct GenericPick {
    pub agent: String,
    pub account: Option<String>,
}

/// The kind of a step's role when that kind never runs as a session (human, check). A supervise
/// step does run: `run_step` gives it one read-only session (until R7), so it is dispatched.
fn non_session_kind(set: &ConfigSet, step: &str) -> Option<&'static str> {
    let role = set.role(&set.step(step)?.role)?;
    match role.kind {
        RoleKind::Human => Some("human"),
        RoleKind::Check => Some("check"),
        _ => None,
    }
}

/// Why a start for a non-session kind is not dispatched, as the supervisor event says it.
fn not_dispatched(kind: &str) -> String {
    match kind {
        "check" => "kind check runs inline each supervisor cycle; not dispatched".to_string(),
        _ => format!("kind {kind} is not run as a session; not dispatched"),
    }
}

/// Whether a start is for a step whose role never runs as a session (human, check), and so is not
/// dispatched. Human and check steps never go through the generic runner (DESIGN-ROLES §3). The first such start is said once, as a supervisor event; the kv entry
/// `warned.<step>` keeps later ticks silent.
fn skip_non_session(store: &Store, set: &ConfigSet, start: &Start, now: DateTime<Utc>) -> Result<bool> {
    let Some(kind) = non_session_kind(set, &start.step) else {
        return Ok(false);
    };
    let key = format!("warned.{}", start.step);
    if store.kv_get(&key)?.is_none() {
        store.append_event(
            &EventRecord::new(
                EventKind::Supervisor,
                "supervisor",
                format!("{} at {}: {}", start.unit, start.step, not_dispatched(kind)),
            )
            .at(now)
            .lane(start.lane.as_str())
            .unit(start.unit.as_str())
            .data(json!({"step": start.step, "kind": kind})),
        )?;
        store.kv_set(&key, &now.to_rfc3339(), now)?;
    }
    Ok(true)
}

/// The runner and agent for a start on a generic role: the agent the role's selection picks for
/// the unit (DESIGN-ROLES §2.3), its runner, and the account the start or the agent names.
fn generic_pick(set: &ConfigSet, world: &World, start: &Start) -> Result<(Built, GenericPick)> {
    let role = generic_role(set, &start.step).ok_or_else(|| anyhow!("step '{}' is not generic", start.step))?;
    let unit = world
        .units
        .iter()
        .find(|u| u.id == start.unit)
        .ok_or_else(|| anyhow!("no unit '{}' for step '{}'", start.unit, start.step))?;
    let lane = set.lane(&start.lane);
    let agent = select_agent(set, role, unit, lane, world)
        .ok_or_else(|| anyhow!("role '{}' names no agent that fits unit {}", role.name, unit.id))?;
    let view = set.agent_view(&agent).ok_or_else(|| anyhow!("agent '{agent}' is not declared in agents.toml"))?;
    // D-158: a runner-less lane with [[lane.subagent]] makes the agent a solo driver.
    let built = build_agent_runner_on(set, &view, lane, &format!("agent '{agent}'"))?;
    // The start's account is the engine's pick (D-56). Without one, the agent's own resolution.
    let account = start
        .account
        .clone()
        .or_else(|| match lane {
            Some(l) => set.session_account(l, Some(&agent)),
            None => view.account.clone(),
        });
    Ok((built, GenericPick { agent, account }))
}

/// One session on its own thread. Its outcome becomes a Supervisor event.
fn spawn_session(
    set: Arc<ConfigSet>,
    db: PathBuf,
    runs_root: PathBuf,
    start: Start,
    built: Built,
    pick: Option<GenericPick>,
    now: DateTime<Utc>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut store = match Store::open(&db) {
            Ok(store) => store,
            Err(e) => {
                eprintln!("kads: {} on {}: cannot open store: {e}", start.lane, start.unit);
                return;
            }
        };
        run_and_report(&set, &mut store, &runs_root, &start, built, pick, now);
    })
}

/// How one session ended, as [`run_and_report`] recorded it.
#[derive(Debug, Clone)]
pub(crate) struct SessionEnd {
    /// The Supervisor event's summary.
    pub summary: String,
    /// The job returned an outcome (not an error, not a panic).
    pub ok: bool,
    pub panicked: bool,
}

/// Run one session and record its end as a Supervisor event: the body of a session thread, and of
/// `kads session-run` in a session unit (D-115). A panic inside the session is caught here, so the
/// caller ends normally, and whatever it had claimed is released (stream/observe).
pub(crate) fn run_and_report(
    set: &ConfigSet,
    store: &mut Store,
    runs_root: &Path,
    start: &Start,
    built: Built,
    pick: Option<GenericPick>,
    now: DateTime<Utc>,
) -> SessionEnd {
    let summary_prefix = format!("{} on {}", start.lane, start.unit);
    let outcome = catch_unwind(AssertUnwindSafe(|| run_session(set, store, runs_root, start, built, pick, now)));
    let (rec, ok, panicked) = match outcome {
        Ok(Ok((label, data))) => {
            (EventRecord::new(EventKind::Supervisor, "supervisor", format!("{summary_prefix}: {label}")).data(data), true, false)
        }
        Ok(Err(e)) => (
            EventRecord::new(EventKind::Supervisor, "supervisor", format!("{summary_prefix} failed: {e:#}"))
                .data(json!({ "error": format!("{e:#}") })),
            false,
            false,
        ),
        Err(panic) => {
            let text = panic_text(&*panic);
            let released = reliability::release_after_panic(store, set, &start.lane, &start.unit, now, Utc::now())
                .unwrap_or_else(|e| format!("release failed: {e:#}"));
            (
                EventRecord::new(
                    EventKind::Supervisor,
                    "supervisor",
                    format!("{summary_prefix} failed: the session thread panicked ({text}); {released}"),
                )
                .data(json!({ "error": text, "panicked": true })),
                false,
                true,
            )
        }
    };
    let rec = rec.at(Utc::now()).lane(start.lane.as_str()).unit(start.unit.as_str());
    let end = SessionEnd { summary: rec.summary.clone(), ok, panicked };
    emit(store, rec);
    end
}

/// Run the session a start asks for, with the runner `dispatch` built for it. Returns the outcome
/// label and its JSON. A generic-engine start runs one step through the generic runner.
fn run_session(
    set: &ConfigSet,
    store: &mut Store,
    runs_root: &Path,
    start: &Start,
    built: Built,
    pick: Option<GenericPick>,
    now: DateTime<Utc>,
) -> Result<(String, Value)> {
    let session_account = pick.as_ref().map_or(start.account.clone(), |p| p.account.clone());
    let cancel = CancelToken::default();
    let guard = ProtectGuard::start(set, store, start, session_account.as_deref(), now, cancel.clone());
    let result = run_session_inner(set, store, runs_root, start, built, pick, now, cancel);
    guard.finish(store, start);
    result
}

/// The D-131 backstop: a session on an account with protected hours is cancelled (cleanly, not
/// counted) once its usage could count in a five-hour window that overlaps protected hours. The
/// deadline is fixed at the start from the newest five-hour sample: usage before the active
/// window's reset counts in that window, and usage at `t` otherwise counts in a window that ends by
/// `t + 5h` (`kads_quota::protect::running_deadline`). Admission (D-131 rules b and c) normally
/// ends the session first; this catches a run longer than its wall, such as a duet of many calls.
struct ProtectGuard {
    stop: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
    fired: Arc<AtomicBool>,
    account: String,
    rule: String,
    deadline: Option<DateTime<Utc>>,
}

impl ProtectGuard {
    fn start(
        set: &ConfigSet,
        store: &Store,
        start: &Start,
        account: Option<&str>,
        now: DateTime<Utc>,
        cancel: CancelToken,
    ) -> ProtectGuard {
        let fired = Arc::new(AtomicBool::new(false));
        let mut guard = ProtectGuard { stop: None, handle: None, fired: Arc::clone(&fired), account: String::new(), rule: String::new(), deadline: None };
        // The session's own account and the accounts its other models run on (a duet's side).
        let mut accounts: Vec<String> = account.map(str::to_string).into_iter().collect();
        if let Some(lane) = set.lane(&start.lane) {
            for a in kads_dispatch::engine::side_accounts(set, lane, account) {
                if !accounts.contains(&a) {
                    accounts.push(a);
                }
            }
        }
        let view = QuotaView::load(store).unwrap_or_default();
        for name in &accounts {
            let Some(acct) = set.account(name) else { continue };
            let rules = kads_quota::protect::rules(acct);
            if rules.is_empty() {
                continue;
            }
            let stale_after_s = set
                .quotas
                .window
                .iter()
                .find(|w| w.account == *name && w.window == kads_core::model::WindowKind::FiveHour)
                .and_then(|w| w.stale_after_s)
                .unwrap_or(set.quotas.defaults.stale_after_s);
            let newest = view
                .samples
                .iter()
                .filter(|s| s.account == *name && s.window == kads_core::model::WindowKind::FiveHour)
                .max_by_key(|s| s.observed_at);
            let five = kads_quota::protect::read_five_hour(newest, stale_after_s, now);
            let Some(deadline) = kads_quota::protect::running_deadline(&rules, five, now) else { continue };
            if guard.deadline.is_none_or(|d| deadline < d) {
                guard.deadline = Some(deadline);
                guard.account = name.clone();
                guard.rule = rules[0].text.clone();
            }
        }
        let Some(deadline) = guard.deadline else {
            return guard;
        };
        // The session started at about `now` (the dispatch time); the wait runs on the monotonic
        // clock from here, less the time already gone since dispatch.
        let gone = (Utc::now() - now).clamp(chrono::Duration::zero(), chrono::Duration::hours(1));
        let wait = (deadline - now - gone).to_std().unwrap_or(Duration::ZERO);
        let (tx, rx) = mpsc::channel::<()>();
        guard.stop = Some(tx);
        guard.handle = Some(thread::spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(wait) {
                fired.store(true, Ordering::SeqCst);
                cancel.cancel();
            }
        }));
        guard
    }

    /// Stops the guard thread, and records an event when it cancelled the session.
    fn finish(mut self, store: &Store, start: &Start) {
        drop(self.stop.take());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if !self.fired.load(Ordering::SeqCst) {
            return;
        }
        let deadline = self.deadline.map(|d| d.to_rfc3339()).unwrap_or_default();
        let rec = EventRecord::new(
            EventKind::Supervisor,
            "supervisor",
            format!(
                "{} on {}: cancelled at the protect deadline {deadline}: account {} protected {} (D-131; not counted)",
                start.lane, start.unit, self.account, self.rule
            ),
        )
        .at(Utc::now())
        .lane(start.lane.as_str())
        .unit(start.unit.as_str())
        .account(self.account.as_str())
        .data(json!({ "protect": true, "account": self.account, "rule": self.rule, "deadline": self.deadline }));
        emit(store, rec);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_session_inner(
    set: &ConfigSet,
    store: &mut Store,
    runs_root: &Path,
    start: &Start,
    built: Built,
    pick: Option<GenericPick>,
    now: DateTime<Utc>,
    cancel: CancelToken,
) -> Result<(String, Value)> {
    if let Some(pick) = pick {
        let (runner, model, caps) = built;
        let account = match &pick.account {
            Some(name) => Some(account_spec(set, name).ok_or_else(|| anyhow!("no account '{name}' in accounts.toml"))?),
            None => None,
        };
        let outcome = run_step(StepJob {
            cfg: set,
            store,
            runner: runner.as_ref(),
            runs_root: runs_root.to_path_buf(),
            unit: start.unit.clone(),
            step: start.step.clone(),
            lane: Some(start.lane.clone()),
            agent: pick.agent,
            model,
            account,
            caps,
            now,
            cancel: cancel.clone(),
        })?;
        return Ok((format!("{outcome:?}"), serde_json::to_value(&outcome)?));
    }
    let (runner, model, caps) = built;
    let account = match &start.account {
        Some(name) => Some(account_spec(set, name).ok_or_else(|| anyhow!("no account '{name}' in accounts.toml"))?),
        None => None,
    };
    let runner: &dyn SessionRunner = runner.as_ref();
    let runs_root = runs_root.to_path_buf();

    if start.role == LaneRole::Review {
        let outcome = run_review(ReviewJob {
            cfg: set,
            store,
            runner,
            runs_root,
            lane: start.lane.clone(),
            unit: start.unit.clone(),
            model,
            account,
            caps,
            now,
            cancel: cancel.clone(),
        })?;
        return Ok((format!("{outcome:?}"), serde_json::to_value(&outcome)?));
    }

    let needs_diagnostic = store
        .get_unit(&start.unit)?
        .is_some_and(|u| u.data.get("needs_diagnostic").and_then(Value::as_bool) == Some(true));
    if needs_diagnostic {
        let outcome = run_diagnostic(DiagnoseJob {
            cfg: set,
            store,
            runner,
            runs_root,
            lane: start.lane.clone(),
            unit: start.unit.clone(),
            model,
            account,
            caps,
            now,
            cancel: cancel.clone(),
        })?;
        return Ok((format!("diagnostic {outcome:?}"), serde_json::to_value(&outcome)?));
    }
    let outcome = run_fix(FixJob {
        cfg: set,
        store,
        runner,
        runs_root,
        lane: start.lane.clone(),
        unit: start.unit.clone(),
        model,
        account,
        caps,
        now,
        cancel: cancel.clone(),
    })?;
    Ok((format!("{outcome:?}"), serde_json::to_value(&outcome)?))
}

fn quota_probe(store: &mut Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    let probes = build_probes(set);
    if probes.is_empty() {
        return Ok("no probes configured".to_string());
    }
    let mut applied = 0usize;
    let mut errors = 0usize;
    for probe in &probes {
        match probe.probe(now) {
            Ok(samples) => {
                for sample in &samples {
                    apply_sample(store, set, sample, now)?;
                    applied += 1;
                }
            }
            Err(e) => {
                errors += 1;
                note(store, now, format!("quota probe '{}' failed: {e}", probe.name()));
            }
        }
    }
    clear_limits(store, set, now)?;
    kads_quota::notice_dead_probes(store, set, now)?;
    Ok(format!("{applied} sample(s) applied, {errors} probe error(s)"))
}

fn autopilot(store: &mut Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    let sha = fix_base_sha(set);
    let oom = kads_train::last_train_oom(store)?;
    let report = run_autopilot(store, set, now, &|| sha.clone(), oom)?;
    Ok(format!(
        "{} revived, {} requeued, {} alert(s)",
        report.revived.len(),
        report.diagnostics_requeued.len(),
        report.alerts.len()
    ))
}

/// The digest: recorded as a digest-severity Notify event, and sent by this job itself. The
/// pipeline hook never sends digest-severity events.
fn digest_job(store: &Store, set: &ConfigSet, last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Result<String> {
    let since = last.unwrap_or_else(|| now - chrono::Duration::days(1));
    let text = digest(store, since, now, false)?;
    emit(
        store,
        EventRecord::new(EventKind::Notify, "digest", text.clone())
            .at(now)
            .data(json!({ "severity": "digest", "category": "pipeline" })),
    );
    if set.policy.notify.command.is_empty() && set.policy.notify.targets.is_empty() {
        return Ok("digest recorded (no notify command)".to_string());
    }
    route_notice(store, set, "pipeline", kads_core::model::Severity::Digest, &text, now)?;
    Ok("digest sent".to_string())
}

/// Doctor job: records the bad findings, and sends one pipeline notice when their set differs from
/// the set last noticed (kv `doctor.last_bad`, the sorted messages joined by newlines). An unchanged
/// set gives no new notice. A clean run clears the kv, so a later return of the same findings is
/// noticed again.
fn doctor_job(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    // Inside a running supervisor the pid file exists by definition.
    let findings = doctor::collect(set, store, now, true)?;
    let bad: Vec<_> = findings.iter().filter(|f| f.severity == Severity::Bad).collect();
    if !bad.is_empty() {
        emit(
            store,
            EventRecord::new(EventKind::Doctor, "doctor", format!("{} bad finding(s)", bad.len()))
                .at(now)
                .data(json!({ "findings": bad })),
        );
    }
    let mut messages: Vec<&str> = bad.iter().map(|f| f.message.as_str()).collect();
    messages.sort_unstable();
    let set_text = messages.join("\n");
    let last = store.kv_get(DOCTOR_LAST_BAD)?.unwrap_or_default();
    if set_text != last {
        if !bad.is_empty() {
            let summary = format!("doctor: {} bad finding(s): {}", bad.len(), messages.join("; "));
            store.append_event(
                &EventRecord::new(EventKind::Notify, "doctor", summary)
                    .at(now)
                    .data(json!({ "severity": "pipeline", "category": "pipeline" })),
            )?;
        }
        store.kv_set(DOCTOR_LAST_BAD, &set_text, now)?;
    }
    Ok(format!("{} finding(s), {} bad", findings.len(), bad.len()))
}

fn stage_job(ctx: &Ctx, store: &Store, set: &ConfigSet, name: &str, now: DateTime<Utc>) -> Result<String> {
    let cfg = set
        .stages
        .stage
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| anyhow!("no stage named '{name}' in stages.toml"))?;
    let registry = default_registry(&ctx.db_path(set));
    let log_dir = ctx.home.join(&set.repo.paths.state_dir).join("logs").join("stages");
    fs::create_dir_all(&log_dir).with_context(|| format!("cannot create {}", log_dir.display()))?;
    let quota = QuotaView::load(store)?;
    let account_ok = |account: &str| -> Result<(), String> {
        let verdict = admit(set, &quota, account, false, now);
        if verdict.is_ok() {
            Ok(())
        } else {
            Err(verdict.explain(account))
        }
    };
    let run = run_stage(cfg, store, &registry, &log_dir, &account_ok, now)?;
    let outcome = if run.ok { "ok" } else { "not ok" };
    match run.failure {
        Some(failure) => Ok(format!("{outcome}: {} (failure: {failure})", run.summary)),
        None => Ok(format!("{outcome}: {}", run.summary)),
    }
}

/// Long-session notices (`[[provider]].long_notice_h`): one pipeline-severity Notify event for each
/// running session that has run longer than its provider's threshold. Nothing is killed. The kv key
/// `notice.long.<session id>` keeps each session to one notice.
fn long_session_notices(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<()> {
    for s in store.running_sessions()? {
        let Some(provider) = set.model_provider(&s.model) else {
            continue;
        };
        let ran = now - s.started;
        let limit = chrono::Duration::seconds((provider.long_notice_h * 3600.0) as i64);
        if ran <= limit {
            continue;
        }
        let key = format!("notice.long.{}", s.id);
        if store.kv_get(&key)?.is_some() {
            continue;
        }
        let hours = ran.num_seconds() as f64 / 3600.0;
        let summary = format!(
            "session on {} ({}, {}) has run {hours:.1} h \u{2014} nothing was killed",
            s.unit, s.lane, s.model
        );
        let rec = EventRecord::new(EventKind::Notify, "supervisor", summary)
            .at(now)
            .data(json!({ "severity": "pipeline", "category": "pipeline" }));
        store.append_event(&rec)?;
        store.kv_set(&key, &now.to_rfc3339(), now)?;
    }
    Ok(())
}

/// Pipeline notices: Notify events since the cursor whose severity is at least
/// `[notify].min_severity`, at most [`PIPELINE_PER_CYCLE`] per cycle. Digest-severity events are
/// never sent here: the digest job sends them. The cursor moves past every event it handles,
/// including the ones that were not sent, and past a failed send (the failure is recorded as its
/// own event). With no cursor yet (first start on a home), the cursor is set to the newest notice
/// and nothing is sent, so an old log is not replayed.
#[cfg(test)]
fn notify(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<()> {
    notify_from(store, set, now, None)
}

/// [`notify`], where `history_until` (the newest event id when the supervisor started) bounds what a
/// first start treats as history. None: every notice already recorded is history.
fn notify_from(store: &Store, set: &ConfigSet, now: DateTime<Utc>, history_until: Option<i64>) -> Result<()> {
    let stored = store.kv_get(NOTIFY_CURSOR)?.map(|text| text.parse::<i64>().unwrap_or(0));
    // With a cursor only the notices after it are read (D-105); the first start reads them all.
    let events = store.events(&EventFilter {
        kind: Some(EventKind::Notify),
        after_id: stored,
        ..EventFilter::default()
    })?;
    let cursor = match stored {
        Some(cursor) => cursor,
        None => {
            // First start on this home: notices already in the log are history, not news. Only those
            // recorded before this supervisor started are history: the first cycle's jobs ran before
            // this, and their notices are news (stream/train: the first live cycle's "urgent CI bug
            // queued" of 2026-11-18 00:41 was never sent).
            let until = history_until.unwrap_or(i64::MAX);
            let newest = events.iter().filter(|e| e.id <= until).map(|e| e.id).max().unwrap_or(0);
            store.kv_set(NOTIFY_CURSOR, &newest.to_string(), now)?;
            note(
                store,
                now,
                format!("notify cursor set to {newest}: notices recorded before this start are not sent"),
            );
            newest
        }
    };
    let mut sent = 0usize;
    let mut last = cursor;
    for event in events.iter().filter(|e| e.id > cursor) {
        let min = set.policy.notify.min_severity;
        let sendable = event
            .data
            .get("severity")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<kads_core::model::Severity>().ok())
            .is_some_and(|sev| sev != kads_core::model::Severity::Digest && sev >= min);
        if !sendable {
            last = event.id;
            continue;
        }
        if sent == PIPELINE_PER_CYCLE {
            break;
        }
        sent += 1;
        last = event.id;
        let category = event
            .data
            .get("category")
            .and_then(Value::as_str)
            .filter(|c| NOTIFY_CATEGORIES.contains(c))
            .unwrap_or("pipeline");
        let severity = event
            .data
            .get("severity")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<kads_core::model::Severity>().ok())
            .unwrap_or(kads_core::model::Severity::Pipeline);
        route_notice(store, set, category, severity, &event.summary, now)?;
    }
    if last != cursor {
        store.kv_set(NOTIFY_CURSOR, &last.to_string(), now)?;
    }
    Ok(())
}

/// One place a notice can go: a command, the categories it takes and its severity floor. With no
/// `[[notify.targets]]`, the single implicit route is `[notify].command` for every category.
struct Route {
    name: String,
    command: Vec<String>,
    events: Vec<String>,
    min_severity: Option<kads_core::model::Severity>,
}

fn routes(set: &ConfigSet) -> Vec<Route> {
    if set.policy.notify.targets.is_empty() {
        return vec![Route {
            name: "default".to_string(),
            command: set.policy.notify.command.clone(),
            events: NOTIFY_CATEGORIES.iter().map(|c| c.to_string()).collect(),
            min_severity: None,
        }];
    }
    set.policy
        .notify
        .targets
        .iter()
        .map(|t| Route {
            name: t.name.clone(),
            command: t.command.clone(),
            events: t.events.clone(),
            min_severity: t.min_severity,
        })
        .collect()
}

/// Whether `now` is inside `[schedule.quiet_hours]`.
fn quiet_now(set: &ConfigSet, now: DateTime<Utc>) -> bool {
    let Some(q) = &set.schedule.quiet_hours else {
        return false;
    };
    TimeWindow::parse("daily", &q.from, &q.to, &q.tz).is_ok_and(|window| window.active_until(now).is_some())
}

fn queue_key(target: &str) -> String {
    format!("{NOTIFY_QUEUE_PREFIX}{target}")
}

/// Send one notice of `category` to every route that takes it. During quiet hours only the
/// `urgent` categories go out at once; the rest are queued per route and sent together when the
/// window ends (`flush_quiet`).
fn route_notice(
    store: &Store,
    set: &ConfigSet,
    category: &str,
    severity: kads_core::model::Severity,
    text: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let urgent = set.schedule.quiet_hours.as_ref().is_some_and(|q| q.urgent.iter().any(|u| u == category));
    let quiet = quiet_now(set, now) && !urgent;
    let labelled = !set.policy.notify.targets.is_empty();
    for route in routes(set) {
        if !route.events.iter().any(|e| e == category) || route.min_severity.is_some_and(|min| severity < min) {
            continue;
        }
        if quiet {
            let key = queue_key(&route.name);
            let mut queued: Vec<String> = store.kv_get(&key)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            queued.push(text.to_string());
            store.kv_set(&key, &serde_json::to_string(&queued)?, now)?;
            continue;
        }
        if let Err(e) = send_notice(&route.command, text) {
            let label = if labelled { format!(" ({})", route.name) } else { String::new() };
            note(store, now, format!("notify failed{label}: {e:#}"));
        }
    }
    Ok(())
}

/// Send what quiet hours held back: once the window has ended, one combined message per route.
/// A route whose send fails keeps its queue for the next cycle.
fn flush_quiet(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<()> {
    if quiet_now(set, now) {
        return Ok(());
    }
    for route in routes(set) {
        let key = queue_key(&route.name);
        let queued: Vec<String> = store.kv_get(&key)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if queued.is_empty() {
            store.kv_delete(&key)?;
            continue;
        }
        let message = if queued.len() == 1 {
            queued[0].clone()
        } else {
            format!("{} notices held over quiet hours:\n{}", queued.len(), queued.join("\n"))
        };
        match send_notice(&route.command, &message) {
            Ok(()) => store.kv_delete(&key)?,
            Err(e) => note(store, now, format!("notify failed ({}): {e:#}", route.name)),
        }
    }
    Ok(())
}

/// Run the notify command with `text` as its last argument. No shell is involved.
fn send_notice(command: &[String], text: &str) -> Result<()> {
    let Some((program, args)) = command.split_first() else {
        return Ok(());
    };
    let mut child = Command::new(program)
        .args(args)
        .arg(text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot start notify command {program}"))?;
    let deadline = Instant::now() + NOTIFY_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            bail!("notify command exited with {status}");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("notify command timed out after {} s", NOTIFY_TIMEOUT.as_secs());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// `kads stop` and `kads reload`: queue a control request for the supervisor.
pub fn request(ctx: &Ctx, now_arg: Option<&str>, request: &str) -> Result<i32> {
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let id = store.request_control(request, now)?;
    match status_line(ctx) {
        Some(line) if line.starts_with("supervisor: running") => {
            println!("{request} requested (control request {id}); the supervisor acts on it at its next cycle");
        }
        _ => println!("{request} queued (control request {id}); no supervisor is running, so it waits for the next `kads run`"),
    }
    Ok(0)
}

/// `kads stop`. With a live supervisor, queues the stop as [`request`] does. With none (no pid
/// file, or a stale one), it prints why, queues nothing and exits 1, so a stop cannot sit in the
/// queue and end a later `kads run` by surprise. `queue` keeps the old behaviour: the request
/// waits for the next `kads run`.
pub fn stop(ctx: &Ctx, now_arg: Option<&str>, queue: bool, drain: bool) -> Result<i32> {
    if !queue {
        match status_line(ctx) {
            Some(line) if line.starts_with("supervisor: running") => {}
            _ => {
                println!("no supervisor is running; nothing to stop (use --queue to stop the next run)");
                return Ok(1);
            }
        }
    }
    request(ctx, now_arg, if drain { "stop-drain" } else { "stop" })
}

/// One line for `kads status` when a pid file exists.
/// The supervisor state of a home whose state directory is `state_dir`: running, stopped (no pid
/// file) or stale (the pid file names a process that is not a running `kads run`).
pub fn supervisor_state(state_dir: &Path) -> kads_ui::panel::Supervisor {
    use kads_ui::panel::Supervisor;
    let Ok(text) = fs::read_to_string(state_dir.join(PID_FILE)) else {
        return Supervisor::Stopped;
    };
    match text.trim().parse::<u32>() {
        Ok(pid) if is_kads_run(pid) => Supervisor::Running,
        _ => Supervisor::Stale,
    }
}

pub fn status_line(ctx: &Ctx) -> Option<String> {
    let set = ConfigSet::load_lenient(&ctx.home).ok()?;
    let text = fs::read_to_string(ctx.home.join(&set.repo.paths.state_dir).join(PID_FILE)).ok()?;
    let pid: u32 = text.trim().parse().ok()?;
    Some(if is_kads_run(pid) {
        format!("supervisor: running as pid {pid}")
    } else {
        format!("supervisor: pid file names pid {pid}, which is not a running kads run (stale)")
    })
}

#[cfg(test)]
mod guard_tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use chrono::{TimeZone, Utc};
    use kads_core::config::from_sources;
    use kads_core::model::UnitKind;
    use kads_core::records::Unit;
    use kads_store::EventFilter;

    use super::*;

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

    fn config() -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), REPO.to_string());
        sources.insert("roles.toml".to_string(), ROLES.to_string());
        sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
        from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    fn start(step: &str) -> Start {
        Start {
            lane: "lane-1".into(),
            unit: "u".into(),
            role: LaneRole::Fix,
            step: step.into(),
            account: None,
            via_failover: false,
            models: vec![],
        }
    }

    fn supervisor_events(store: &Store) -> usize {
        store
            .events(&EventFilter { kind: Some(EventKind::Supervisor), ..Default::default() })
            .unwrap()
            .len()
    }

    #[test]
    fn a_start_on_a_human_or_check_step_is_skipped_and_said_once_per_step() {
        let set = config();
        let store = Store::open_in_memory().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap();
        let unit = Unit::new("u", UnitKind::Bug, "t", now);
        store.upsert_unit(&unit).unwrap();

        // Ticks repeat the start: the first is said, the rest are skipped silently.
        for _ in 0..3 {
            assert!(skip_non_session(&store, &set, &start("ask"), now).unwrap());
        }
        assert!(skip_non_session(&store, &set, &start("gate"), now).unwrap());
        assert_eq!(supervisor_events(&store), 2, "one event for each of the two steps");
    }

    #[test]
    fn a_start_on_a_supervise_step_is_not_skipped() {
        // A supervise step runs one session through run_step (DESIGN-ROLES §3), so the start is
        // dispatched. Only human and check steps never run as a session.
        let roles = "[[role]]\nname = \"watch\"\nkind = \"supervise\"\nagents = [\"sol\"]\n";
        let pipeline = "[pipeline]\nname = \"p\"\nversion = 1\nentry = [\"watch\"]\n\n\
[[step]]\nname = \"watch\"\nrole = \"watch\"\nnext = { \"*\" = \"complete\" }\n";
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), REPO.to_string());
        sources.insert("roles.toml".to_string(), roles.to_string());
        sources.insert("pipeline.toml".to_string(), pipeline.to_string());
        let agents = "[[agent]]\nname = \"sol\"\nrunner = { model = \"fake-m\" }\nunsandboxed = true\n";
        sources.insert("agents.toml".to_string(), agents.to_string());
        let providers = "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\n\n[[model]]\nid = \"fake-m\"\nprovider = \"fakep\"\n";
        sources.insert("providers.toml".to_string(), providers.to_string());
        let set = from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));

        let store = Store::open_in_memory().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap();
        assert!(!skip_non_session(&store, &set, &start("watch"), now).unwrap());
        assert_eq!(supervisor_events(&store), 0);
    }

    #[test]
    fn a_start_on_a_work_step_is_not_skipped() {
        let set = config();
        let store = Store::open_in_memory().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap();
        assert!(!skip_non_session(&store, &set, &start("fix"), now).unwrap());
        assert!(!skip_non_session(&store, &set, &start(""), now).unwrap(), "a classic start has no step");
        assert_eq!(supervisor_events(&store), 0);
    }
}

#[cfg(test)]
mod notice_tests {
    //! Notice routing by category and quiet hours (DESIGN-ROLES §10.5). Each route is a temporary
    //! script that appends its text to a log; the real `notify-me` is never run.

    use super::*;
    use kads_core::config::from_sources;
    use kads_core::records::EventRecord;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    fn t_quiet() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-16T23:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn t_morning() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-17T07:30:00Z").unwrap().with_timezone(&Utc)
    }

    /// A script that appends its one argument, as a line, to `log`.
    fn script(dir: &Path, name: &str, log: &Path) -> String {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", log.display())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    fn lines(log: &Path) -> Vec<String> {
        fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect()
    }

    /// A config with the given policy.toml and schedule.toml text (the repo file is fixed).
    fn config(policy: &str, schedule: &str) -> (tempfile::TempDir, ConfigSet) {
        let dir = tempfile::tempdir().unwrap();
        let mut sources = BTreeMap::new();
        sources.insert(
            "repo.toml".to_string(),
            "[repo]\nname = \"t\"\npath = \"/nonexistent/repo\"\nfix_base = \"main\"\n\n[report]\ndir = \"reports\"\n".to_string(),
        );
        sources.insert("policy.toml".to_string(), policy.to_string());
        sources.insert("schedule.toml".to_string(), schedule.to_string());
        let set = from_sources(dir.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
        (dir, set)
    }

    fn notice(store: &Store, category: &str, text: &str, at: DateTime<Utc>) {
        store
            .append_event(
                &EventRecord::new(EventKind::Notify, "test", text)
                    .at(at)
                    .data(json!({"severity": "pipeline", "category": category})),
            )
            .unwrap();
    }

    #[test]
    fn the_first_cycle_sends_its_own_notices_and_not_the_history() {
        let (dir, _) = config("", "");
        let log = dir.path().join("notify.log");
        let policy = format!("[notify]\ncommand = [\"{}\"]\n", script(dir.path(), "notify.sh", &log));
        let (_keep, set) = config(&policy, "");
        let store = Store::open_in_memory().unwrap();
        notice(&store, "pipeline", "an old notice from an import", t_quiet());
        let started: i64 = store.conn().query_row("SELECT MAX(id) FROM events", [], |r| r.get(0)).unwrap();
        notice(&store, "pipeline", "urgent CI bug queued", t_quiet());
        notify_from(&store, &set, t_quiet(), Some(started)).unwrap();
        assert_eq!(lines(&log), vec!["urgent CI bug queued"]);
    }

    #[test]
    fn each_target_receives_only_the_categories_it_lists() {
        let (dir, _) = config("", "");
        let stalls = dir.path().join("stalls.log");
        let trains = dir.path().join("trains.log");
        let policy = format!(
            "[notify]\nmin_severity = \"pipeline\"\n\n[[notify.targets]]\nname = \"stalls\"\ncommand = [\"{}\"]\nevents = [\"stall\"]\n\n[[notify.targets]]\nname = \"trains\"\ncommand = [\"{}\"]\nevents = [\"train\", \"ceiling\"]\n",
            script(dir.path(), "stall.sh", &stalls),
            script(dir.path(), "train.sh", &trains)
        );
        let (_keep, set) = config(&policy, "");
        let store = Store::open_in_memory().unwrap();
        notify(&store, &set, t_quiet()).unwrap(); // the first cycle only sets the cursor
        notice(&store, "stall", "KADS stalled: A", t_quiet());
        notice(&store, "train", "promotion requested: B", t_quiet());
        notice(&store, "ceiling", "supervisor ceiling reached: C", t_quiet());
        notice(&store, "pipeline", "unit D needs a person", t_quiet());
        notify(&store, &set, t_quiet()).unwrap();

        assert_eq!(lines(&stalls), vec!["KADS stalled: A"]);
        assert_eq!(lines(&trains), vec!["promotion requested: B", "supervisor ceiling reached: C"]);
    }

    #[test]
    fn quiet_hours_send_urgent_notices_at_once_and_queue_the_rest_for_one_message() {
        let (dir, _) = config("", "");
        let log = dir.path().join("notify.log");
        let policy = format!("[notify]\ncommand = [\"{}\"]\n", script(dir.path(), "notify.sh", &log));
        let schedule = "[quiet_hours]\nfrom = \"22:00\"\nto = \"07:00\"\ntz = \"UTC\"\nurgent = [\"stall\"]\n";
        let (_keep, set) = config(&policy, schedule);
        let store = Store::open_in_memory().unwrap();
        notify(&store, &set, t_quiet()).unwrap();

        notice(&store, "pipeline", "unit U needs a person", t_quiet());
        notice(&store, "train", "promotion requested: T", t_quiet());
        notice(&store, "stall", "KADS stalled: S", t_quiet());
        notify(&store, &set, t_quiet()).unwrap();
        // The stall went out at once; the two others wait.
        assert_eq!(lines(&log), vec!["KADS stalled: S"]);

        // Still inside the window: nothing is sent.
        flush_quiet(&store, &set, t_quiet() + chrono::Duration::minutes(30)).unwrap();
        assert_eq!(lines(&log), vec!["KADS stalled: S"]);

        // The window has ended: one combined message holds both queued notices.
        flush_quiet(&store, &set, t_morning()).unwrap();
        let sent = lines(&log);
        assert_eq!(sent.len(), 4, "{sent:?}");
        assert_eq!(sent[1], "2 notices held over quiet hours:");
        assert!(sent.contains(&"unit U needs a person".to_string()) && sent.contains(&"promotion requested: T".to_string()));

        // Nothing is sent twice.
        flush_quiet(&store, &set, t_morning() + chrono::Duration::hours(1)).unwrap();
        assert_eq!(lines(&log).len(), 4);
    }
}

#[cfg(test)]
mod oom_flag_tests {
    //! The autopilot's OOM flag comes from the store: the last train row. The flag's effect is
    //! visible in the store: an OOM train halves `train.bar_jobs` (kads-train autopilot.rs).

    use super::*;
    use kads_core::config::from_sources;
    use std::collections::BTreeMap;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-17T09:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn config() -> (tempfile::TempDir, ConfigSet) {
        let dir = tempfile::tempdir().unwrap();
        let mut sources = BTreeMap::new();
        sources.insert(
            "repo.toml".to_string(),
            "[repo]\nname = \"t\"\npath = \"/nonexistent/repo\"\nfix_base = \"main\"\n\n[report]\ndir = \"reports\"\n"
                .to_string(),
        );
        let set = from_sources(dir.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
        (dir, set)
    }

    /// Records one train row, as the train does: `verdict` and `reason` as kads-train writes them.
    fn train_row(store: &Store, verdict: &str, reason: &str) {
        store
            .conn()
            .execute(
                "INSERT INTO trains (name, base, branch, started, finished, verdict, reason, sha, json) \
                 VALUES ('train-1', 'main', 'train-1', '2026-11-17T08:00:00Z', '2026-11-17T08:30:00Z', ?1, ?2, NULL, '{}')",
                (verdict, reason),
            )
            .unwrap();
    }

    fn bar_jobs(store: &Store) -> String {
        store.kv_get("train.bar_jobs").unwrap().unwrap_or_default()
    }

    #[test]
    fn a_last_train_killed_for_memory_makes_the_autopilot_halve_bar_jobs() {
        let (_dir, set) = config();
        let mut store = Store::open_in_memory().unwrap();
        train_row(&store, "promoted", "");
        train_row(&store, "failed", &format!("{} (rc 137)", kads_train::OOM_REASON));
        store.kv_set("train.bar_jobs", "8", t0()).unwrap();

        autopilot(&mut store, &set, t0()).unwrap();
        assert_eq!(bar_jobs(&store), "4", "the OOM flag reached run_autopilot");
    }

    #[test]
    fn a_last_train_that_ended_normally_leaves_bar_jobs_alone() {
        let (_dir, set) = config();
        let mut store = Store::open_in_memory().unwrap();
        train_row(&store, "failed", &format!("{} (rc 137)", kads_train::OOM_REASON));
        train_row(&store, "failed", "bar exited rc 1 with no failing test parsed from its output");
        store.kv_set("train.bar_jobs", "8", t0()).unwrap();

        autopilot(&mut store, &set, t0()).unwrap();
        assert_eq!(bar_jobs(&store), "8", "the newest train is not an OOM kill");
    }

    #[test]
    fn oom_heuristic_reads_exit_137_and_the_log_marker() {
        assert!(kads_train::is_oom_kill(137, ""));
        assert!(kads_train::is_oom_kill(1, "c++: fatal error: Killed signal terminated program cc1plus: out of memory"));
        assert!(!kads_train::is_oom_kill(1, "2 tests failed"));
    }
}

/// The `ci` schedule job (D-62). Its gates and its summary are in `kads_train::ci::job_summary`.
fn ci_job(ctx: &Ctx, store: &mut Store, set: &Arc<ConfigSet>, now: DateTime<Utc>) -> Result<String> {
    if !set.policy.ci.enabled {
        return Ok(format!("skipped: {}", ci::DISABLED));
    }
    let world = kads_train::sweep::dispatch_world(set, store, now, kads_dispatch::Resources::default())?;
    let active = ci::policy_active(set, &world);
    let state_dir = ctx.home.join(&set.repo.paths.state_dir).join("ci");
    // stream/train: the watch routes CI failures through triage, reruns infrastructure failures and
    // reports a CI unit no lane can take.
    Ok(ci::job_summary_cfg(store, set, &active, &state_dir, now))
}

#[cfg(test)]
mod protect_guard_tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use chrono::TimeZone;
    use kads_core::config::from_sources;
    use kads_core::model::WindowKind;
    use kads_core::records::QuotaSample;
    use kads_store::EventFilter;

    use super::*;

    const ACCOUNTS: &str = "[[account]]\nname = \"work\"\nprovider = \"anthropic\"\n\n\
[[account.protect]]\ndays = \"Mon-Fri\"\nfrom = \"09:00\"\nto = \"17:00\"\ntz = \"Europe/London\"\n\n\
[[account]]\nname = \"other\"\nprovider = \"anthropic\"\n";

    fn config() -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
        sources.insert("providers.toml".to_string(), "[[provider]]\nname = \"anthropic\"\nadapter = \"claude\"\n".to_string());
        sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
        from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    fn start(account: &str) -> Start {
        Start {
            lane: "lane-1".into(),
            unit: "u".into(),
            role: LaneRole::Fix,
            step: String::new(),
            account: Some(account.into()),
            via_failover: false,
            models: vec![],
        }
    }

    fn wait_cancelled(cancel: &CancelToken) -> bool {
        for _ in 0..100 {
            if cancel.is_cancelled() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// D-131 backstop: a session on a protected account whose deadline has passed is cancelled, and
    /// the end records one event naming the account and the rule.
    #[test]
    fn a_session_past_its_protect_deadline_is_cancelled_and_recorded() {
        let set = config();
        let store = Store::open_in_memory().unwrap();
        // Monday 2026-11-23 06:00 UTC, no window, no sample: the deadline is 04:00, already gone.
        let now = Utc.with_ymd_and_hms(2026, 11, 23, 6, 0, 0).unwrap();
        let cancel = CancelToken::default();
        let guard = ProtectGuard::start(&set, &store, &start("work"), Some("work"), now, cancel.clone());
        assert_eq!(guard.deadline, Some(Utc.with_ymd_and_hms(2026, 11, 23, 4, 0, 0).unwrap()));
        assert!(wait_cancelled(&cancel), "the guard cancels the session");
        guard.finish(&store, &start("work"));
        let events = store.events(&EventFilter::default()).unwrap();
        let hit: Vec<_> = events.iter().filter(|e| e.summary.contains("protect deadline")).collect();
        assert_eq!(hit.len(), 1, "{events:?}");
        assert!(hit[0].summary.contains("account work protected 09:00-17:00 Mon-Fri Europe/London"), "{}", hit[0].summary);
    }

    /// A session that ends before its deadline is left alone and records nothing; an account
    /// without protect windows gets no guard.
    #[test]
    fn a_session_inside_its_deadline_or_on_an_unprotected_account_is_left_alone() {
        let set = config();
        let store = Store::open_in_memory().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 23, 2, 0, 0).unwrap();
        store
            .insert_sample(&QuotaSample {
                account: "work".into(),
                window: WindowKind::FiveHour,
                used_pct: 0.0,
                resets_at: None,
                observed_at: now,
                source: "test".into(),
            })
            .unwrap();
        let cancel = CancelToken::default();
        let guard = ProtectGuard::start(&set, &store, &start("work"), Some("work"), now, cancel.clone());
        // Idle at 02:00: its own window ends 07:00, before 09:00.
        assert_eq!(guard.deadline, Some(Utc.with_ymd_and_hms(2026, 11, 23, 7, 0, 0).unwrap()));
        guard.finish(&store, &start("work"));
        assert!(!cancel.is_cancelled());

        let guard = ProtectGuard::start(&set, &store, &start("other"), Some("other"), now, CancelToken::default());
        assert_eq!(guard.deadline, None);
        assert!(guard.handle.is_none());
        guard.finish(&store, &start("other"));
        let events = store.events(&EventFilter::default()).unwrap();
        assert!(events.iter().all(|e| !e.summary.contains("protect deadline")), "{events:?}");
    }
}
