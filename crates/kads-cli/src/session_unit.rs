//! Sessions as transient systemd user units (D-115).
//!
//! In unit mode the supervisor does not run a session on one of its own threads. It writes a
//! launch spec to `<state>/sessions/<id>/launch.json` and starts
//!
//! ```text
//! systemd-run --user --unit <prefix><id> --slice <slice> --collect -p Type=exec
//!     -p MemoryHigh=... -p MemoryMax=... -- kads --home <home> session-run <id>
//! ```
//!
//! `kads session-run <id>` does exactly what the session thread did (claim, prepare, run, decide,
//! the Supervisor event), then records the unit's cgroup `memory.peak` on the session rows and
//! writes `outcome.json` (atomically) next to the spec. The supervisor tracks its units by name:
//! a unit that is no longer active is collected (its outcome read, or, with none, its claims
//! released as a lost session), and `collected` is written. A supervisor that starts re-adopts
//! the units still running and collects the ones that ended while no supervisor was there, so a
//! restart, an update or a crash of the supervisor neither drains nor loses sessions.
//!
//! The session's sandbox (bwrap) runs inside the unit unchanged. The unit gets the supervisor's
//! environment (minus systemd's per-service variables), its working directory, and a log file
//! `session-run.log` in the launch directory.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::buildpool::build_env;
use kads_core::config::sessions::SessionsCfg;
use kads_core::config::ConfigSet;
use kads_core::model::LaneRole;
use kads_dispatch::Start;
use kads_store::Store;
use serde::{Deserialize, Serialize};

use crate::ctx::Ctx;
use crate::runners::{build_agent_runner_on, build_runner, BuildEnvRunner};
use crate::supervisor::{self, Built, GenericPick};

/// The launch spec format this binary writes and reads.
pub const LAUNCH_FORMAT: u32 = 1;
/// Environment variable that overrides `[sessions] mode` (`unit` or `thread`).
pub const MODE_ENV: &str = "KADS_SESSIONS_MODE";
/// Launch files.
pub const LAUNCH_FILE: &str = "launch.json";
pub const OUTCOME_FILE: &str = "outcome.json";
pub const COLLECTED_FILE: &str = "collected";
pub const LOG_FILE: &str = "session-run.log";
/// Collected launch directories older than this are removed when the supervisor starts.
const KEEP_COLLECTED_DAYS: i64 = 7;

/// What the supervisor dispatched, for `kads session-run` to run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaunchSpec {
    pub format: u32,
    /// The launch id; the unit is `<unit_prefix><id>.service`.
    pub id: String,
    pub unit_name: String,
    pub lane: String,
    pub unit: String,
    pub role: LaneRole,
    #[serde(default)]
    pub step: String,
    pub account: Option<String>,
    pub via_failover: bool,
    pub models: Vec<String>,
    /// A generic-role start: the agent the selection picked and its account.
    pub agent: Option<String>,
    pub agent_account: Option<String>,
    /// Make jobs of a build session (1 + borrowed pool tokens; D-66). None: not a build session.
    pub build_jobs: Option<u32>,
    /// The runner's label (model id or `pairing:<name>`) and harness, for the in-flight view.
    pub label: String,
    pub harness: String,
    /// The dispatch time: the session record's start, as the thread's was.
    pub dispatched_at: DateTime<Utc>,
    pub memory_high: Option<u64>,
    pub memory_max: Option<u64>,
}

impl LaunchSpec {
    pub fn start(&self) -> Start {
        Start {
            lane: self.lane.clone(),
            unit: self.unit.clone(),
            role: self.role,
            step: self.step.clone(),
            account: self.account.clone(),
            via_failover: self.via_failover,
            models: self.models.clone(),
        }
    }

    pub fn pick(&self) -> Option<GenericPick> {
        self.agent.as_ref().map(|agent| GenericPick { agent: agent.clone(), account: self.agent_account.clone() })
    }

    /// Tokens this launch borrowed from the build pool.
    pub fn tokens(&self) -> u32 {
        self.build_jobs.map_or(0, |j| j.saturating_sub(1))
    }
}

/// What `kads session-run` leaves when it ends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Outcome {
    pub id: String,
    pub summary: String,
    pub ok: bool,
    pub panicked: bool,
    pub finished_at: DateTime<Utc>,
    /// The unit cgroup's `memory.peak` in bytes, when readable.
    pub memory_peak: Option<u64>,
    /// The session rows this launch wrote (lane, unit, started at or after the dispatch).
    pub sessions: Vec<i64>,
}

/// `<state>/sessions`: one directory per launch.
pub fn launches_root(home: &Path, set: &ConfigSet) -> PathBuf {
    home.join(&set.repo.paths.state_dir).join("sessions")
}

/// Whether this supervisor runs sessions as units. `Err` carries why it runs threads instead.
pub fn unit_mode(cfg: &SessionsCfg) -> std::result::Result<(), String> {
    unit_mode_with(cfg, std::env::var(MODE_ENV).ok().as_deref(), run_by_systemd())
}

/// Whether this process is the one a systemd service executed: `SYSTEMD_EXEC_PID` (systemd 248+)
/// names this pid. `INVOCATION_ID` alone is not enough: every process started under a service or a
/// terminal scope inherits it (a `cargo test` in a desktop terminal has it), and such a process must
/// not scatter sessions into the user manager.
fn run_by_systemd() -> bool {
    std::env::var("SYSTEMD_EXEC_PID").ok().and_then(|p| p.trim().parse::<u32>().ok()) == Some(std::process::id())
}

fn unit_mode_with(cfg: &SessionsCfg, env_mode: Option<&str>, under_systemd: bool) -> std::result::Result<(), String> {
    match env_mode.map(str::trim).filter(|m| !m.is_empty()) {
        Some("unit") => return Ok(()),
        Some("thread") => return Err(format!("{MODE_ENV}=thread")),
        Some(other) => return Err(format!("{MODE_ENV}={other} is not unit or thread; sessions run as threads")),
        None => {}
    }
    if cfg.mode == "thread" {
        return Err("[sessions] mode = \"thread\"".to_string());
    }
    if !under_systemd {
        return Err("the supervisor is not the process a systemd service started (SYSTEMD_EXEC_PID is not its pid); set KADS_SESSIONS_MODE=unit to force units".to_string());
    }
    Ok(())
}

/// The memory limits of a session unit, in bytes: `MemoryMax` is the largest `limits.mem_gb` of
/// the sandbox profiles the session's models run in (sandboxes.toml; before D-115 never read),
/// else `[sessions] memory_max_gb`; `MemoryHigh` is `memory_high_fraction` of it. None: no limit.
pub fn memory_limits(set: &ConfigSet, lane: &str, agent: Option<&str>) -> (Option<u64>, Option<u64>) {
    let sides = match agent.and_then(|a| set.agent_view(a).map(|v| (a, v))) {
        Some((name, view)) => set.runner_sides(name, &view.runner),
        None => set.lane(lane).map(|l| set.lane_models(l)).unwrap_or_default(),
    };
    let mut gb: Option<f64> = None;
    for (_, model, _) in &sides {
        let limit = set
            .model(model)
            .and_then(|m| set.provider(&m.provider))
            .and_then(|p| p.sandbox.as_deref())
            .and_then(|s| set.sandbox(s))
            .and_then(|s| s.limits.mem_gb)
            .filter(|g| *g > 0.0);
        if let Some(g) = limit {
            gb = Some(gb.map_or(g, |cur: f64| cur.max(g)));
        }
    }
    let cfg = &set.policy.sessions;
    let max_gb = gb.or((cfg.memory_max_gb > 0.0).then_some(cfg.memory_max_gb));
    let Some(max_gb) = max_gb else { return (None, None) };
    let max = (max_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    let high = (max as f64 * cfg.memory_high_fraction) as u64;
    (Some(high), Some(max))
}

/// A new launch id: wall-clock milliseconds, this pid and a sequence, so ids never repeat even
/// when the supervisor runs with a fixed `--now`.
pub fn new_id(seq: u64) -> String {
    format!("{}-{}-{seq}", Utc::now().format("%Y%m%dT%H%M%S%3f"), std::process::id())
}

/// Writes `bytes` to `path` through a temporary file and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| format!("cannot rename {}", tmp.display()))?;
    Ok(())
}

pub fn read_spec(dir: &Path) -> Result<LaunchSpec> {
    let path = dir.join(LAUNCH_FILE);
    let text = fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let spec: LaunchSpec = serde_json::from_str(&text).with_context(|| format!("bad launch spec {}", path.display()))?;
    if spec.format > LAUNCH_FORMAT {
        bail!("launch spec format {} is newer than this binary reads ({LAUNCH_FORMAT})", spec.format);
    }
    Ok(spec)
}

pub fn read_outcome(dir: &Path) -> Option<Outcome> {
    serde_json::from_str(&fs::read_to_string(dir.join(OUTCOME_FILE)).ok()?).ok()
}

/// The systemd user manager, through `systemd-run` and `systemctl` (or the stubs `[sessions]` names).
pub struct UnitCtl {
    pub systemd_run: String,
    pub systemctl: String,
}

/// One unit's state as `systemctl show` reports it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UnitState {
    pub active: String,
    pub sub: String,
    pub result: String,
}

impl UnitState {
    /// Still running (or starting, or stopping): not to be collected yet.
    pub fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "activating" | "deactivating" | "reloading" | "refreshing")
    }
}

/// The variables the user bus needs, when the environment lacks them (D-115). A user service gets
/// `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` from the user manager; a shell under `su` or a
/// cron job may not, and `systemd-run --user` then fails with "Failed to connect to bus".
pub fn bus_env(get: &dyn Fn(&str) -> Option<String>, uid: u32, exists: &dyn Fn(&Path) -> bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let runtime = match get("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => dir,
        None => {
            let dir = format!("/run/user/{uid}");
            if !exists(Path::new(&dir)) {
                return out;
            }
            out.push(("XDG_RUNTIME_DIR".to_string(), dir.clone()));
            dir
        }
    };
    if get("DBUS_SESSION_BUS_ADDRESS").filter(|v| !v.is_empty()).is_none() {
        let bus = Path::new(&runtime).join("bus");
        if exists(&bus) {
            out.push(("DBUS_SESSION_BUS_ADDRESS".to_string(), format!("unix:path={}", bus.display())));
        }
    }
    out
}

/// Variables systemd sets for one service; the session unit gets its own, never the supervisor's.
const NOT_PASSED: &[&str] = &[
    "NOTIFY_SOCKET", "WATCHDOG_PID", "WATCHDOG_USEC", "INVOCATION_ID", "JOURNAL_STREAM", "LISTEN_FDS",
    "LISTEN_PID", "LISTEN_FDNAMES", "MANAGERPID", "SYSTEMD_EXEC_PID", "MAINPID", "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE", "TRIGGER_UNIT", "TRIGGER_TIMER_REALTIME_USEC", "TRIGGER_TIMER_MONOTONIC_USEC",
];

impl UnitCtl {
    pub fn new(cfg: &SessionsCfg) -> UnitCtl {
        UnitCtl { systemd_run: cfg.systemd_run.clone(), systemctl: cfg.systemctl.clone() }
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        let uid = unsafe { libc::getuid() };
        for (k, v) in bus_env(&|k| std::env::var(k).ok(), uid, &|p| p.exists()) {
            cmd.env(k, v);
        }
        cmd
    }

    /// Start the unit for `spec`, running `exe --home <home> session-run <id>` in `cwd`.
    pub fn start(&self, cfg: &SessionsCfg, spec: &LaunchSpec, dir: &Path, exe: &Path, home: &Path, cwd: &Path) -> Result<()> {
        let mut cmd = self.command(&self.systemd_run);
        cmd.arg("--user")
            .arg(format!("--unit={}", spec.unit_name))
            .arg(format!("--slice={}", cfg.slice))
            .arg("--collect")
            .arg("--quiet")
            .arg("--property=Type=exec")
            .arg(format!("--working-directory={}", cwd.display()))
            .arg(format!("--description=KADS session {} on {} ({})", spec.unit, spec.lane, spec.id));
        let log = dir.join(LOG_FILE);
        cmd.arg(format!("--property=StandardOutput=append:{}", log.display()));
        cmd.arg(format!("--property=StandardError=append:{}", log.display()));
        if let Some(high) = spec.memory_high {
            cmd.arg(format!("--property=MemoryHigh={high}"));
        }
        if let Some(max) = spec.memory_max {
            cmd.arg(format!("--property=MemoryMax={max}"));
        }
        let mut env: BTreeMap<String, String> = std::env::vars().filter(|(k, _)| !NOT_PASSED.contains(&k.as_str())).collect();
        let uid = unsafe { libc::getuid() };
        env.extend(bus_env(&|k| std::env::var(k).ok(), uid, &|p| p.exists()));
        for (k, v) in &env {
            cmd.arg(format!("--setenv={k}={v}"));
        }
        cmd.arg("--").arg(exe).arg("--home").arg(home).arg("session-run").arg(&spec.id);
        let out = cmd.stdin(Stdio::null()).output().with_context(|| format!("cannot run {}", self.systemd_run))?;
        if !out.status.success() {
            bail!(
                "{} exited {}: {}",
                self.systemd_run,
                out.status.code().map_or("by signal".to_string(), |c| c.to_string()),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    /// The states of `names` (`<name>.service`), one `systemctl --user show` for all. A name
    /// systemd does not know is reported inactive (a collected unit is gone).
    pub fn states(&self, names: &[String]) -> Result<BTreeMap<String, UnitState>> {
        let mut out = BTreeMap::new();
        if names.is_empty() {
            return Ok(out);
        }
        let mut cmd = self.command(&self.systemctl);
        cmd.arg("--user").arg("show").arg("--property=Id,ActiveState,SubState,Result");
        for n in names {
            cmd.arg(format!("{n}.service"));
        }
        let res = cmd.stdin(Stdio::null()).output().with_context(|| format!("cannot run {}", self.systemctl))?;
        if !res.status.success() {
            bail!("{} show exited {}: {}", self.systemctl, res.status, String::from_utf8_lossy(&res.stderr).trim());
        }
        let text = String::from_utf8_lossy(&res.stdout);
        for block in text.split("\n\n") {
            let mut id = String::new();
            let mut st = UnitState::default();
            for line in block.lines() {
                let Some((k, v)) = line.split_once('=') else { continue };
                match k {
                    "Id" => id = v.trim().trim_end_matches(".service").to_string(),
                    "ActiveState" => st.active = v.trim().to_string(),
                    "SubState" => st.sub = v.trim().to_string(),
                    "Result" => st.result = v.trim().to_string(),
                    _ => {}
                }
            }
            if !id.is_empty() {
                out.insert(id, st);
            }
        }
        for n in names {
            out.entry(n.clone()).or_insert_with(|| UnitState { active: "inactive".into(), sub: "dead".into(), result: String::new() });
        }
        Ok(out)
    }
}

/// The binary a session unit runs: this one, by the path it was started from. After an in-place
/// update the old path names the new binary, which is what a new session should run.
pub fn session_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find this binary")?;
    let text = exe.display().to_string();
    match text.strip_suffix(" (deleted)") {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(exe),
    }
}

/// Write the spec and start its unit. Returns the launch directory.
pub fn launch(ctl: &UnitCtl, set: &ConfigSet, home: &Path, spec: &LaunchSpec) -> Result<PathBuf> {
    let dir = launches_root(home, set).join(&spec.id);
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    write_atomic(&dir.join(LAUNCH_FILE), serde_json::to_string_pretty(spec)?.as_bytes())?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| home.to_path_buf());
    if let Err(e) = ctl.start(&set.policy.sessions, spec, &dir, &session_exe()?, home, &cwd) {
        // Never started: nothing to collect, so the directory says so.
        let _ = fs::write(dir.join(COLLECTED_FILE), format!("not started: {e:#}\n"));
        return Err(e);
    }
    Ok(dir)
}

/// Launch directories not yet collected, oldest first. Collected ones older than a week are removed.
pub fn pending(root: &Path, now: DateTime<Utc>) -> Vec<(PathBuf, LaunchSpec)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else { return out };
    for e in entries.flatten() {
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        if dir.join(COLLECTED_FILE).exists() {
            let old = fs::metadata(dir.join(COLLECTED_FILE))
                .and_then(|m| m.modified())
                .ok()
                .map(DateTime::<Utc>::from)
                .is_some_and(|t| now - t > chrono::Duration::days(KEEP_COLLECTED_DAYS));
            if old {
                let _ = fs::remove_dir_all(&dir);
            }
            continue;
        }
        if let Ok(spec) = read_spec(&dir) {
            out.push((dir, spec));
        }
    }
    out.sort_by(|a, b| a.1.dispatched_at.cmp(&b.1.dispatched_at).then_with(|| a.1.id.cmp(&b.1.id)));
    out
}

/// Mark a launch collected.
pub fn mark_collected(dir: &Path, how: &str) {
    let _ = fs::write(dir.join(COLLECTED_FILE), format!("{how}\n"));
}

/// The `memory.peak` of the cgroup this process is in (cgroup v2), in bytes.
pub fn cgroup_memory_peak() -> Option<u64> {
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = text.lines().find_map(|l| l.strip_prefix("0::"))?.trim();
    let path = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/')).join("memory.peak");
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The session rows a launch wrote: its lane and unit, started at or after the dispatch (the job
/// stamps the dispatch time, millisecond precision).
pub fn session_rows(store: &Store, spec: &LaunchSpec) -> Result<Vec<i64>> {
    let at = spec.dispatched_at.timestamp_millis();
    Ok(store
        .sessions_for_unit(&spec.unit)?
        .iter()
        .filter(|s| s.lane == spec.lane && s.started.timestamp_millis() >= at)
        .map(|s| s.id)
        .collect())
}

/// `kads session-run <id>`: run one launched session inside its unit and leave its outcome.
pub fn session_run(ctx: &Ctx, id: &str) -> Result<i32> {
    // The config the supervisor runs on (its last good copy), else the files on disk.
    let set = supervisor::load_last_good(&ctx.home).or_else(|_| ctx.load_config())?;
    let dir = launches_root(&ctx.home, &set).join(id);
    let spec = read_spec(&dir)?;
    if spec.id != id {
        bail!("launch {} names id {}", dir.display(), spec.id);
    }
    let mut store = ctx.open_store(&set)?;
    let runs_root = ctx.home.join(&set.repo.paths.state_dir).join(&set.repo.paths.runs_dir);
    let start = spec.start();
    let pick = spec.pick();
    let built: Result<Built> = match &pick {
        Some(p) => set
            .agent_view(&p.agent)
            .ok_or_else(|| anyhow!("agent '{}' is not declared in agents.toml", p.agent))
            .and_then(|view| build_agent_runner_on(&set, &view, set.lane(&spec.lane), &format!("agent '{}'", p.agent))),
        None => set
            .lane(&spec.lane)
            .ok_or_else(|| anyhow!("no lane '{}' in lanes.toml", spec.lane))
            .and_then(|lane| build_runner(&set, lane)),
    };
    let end = match built {
        Ok(mut built) => {
            if let Some(jobs) = spec.build_jobs {
                built.0 = Box::new(BuildEnvRunner::new(built.0, build_env(jobs)));
            }
            supervisor::run_and_report(&set, &mut store, &runs_root, &start, built, pick, spec.dispatched_at)
        }
        Err(e) => {
            // Nothing was claimed: the runner is built before the job starts.
            let summary = format!("{} on {} failed: the session unit could not build its runner: {e:#}", spec.lane, spec.unit);
            supervisor::emit(
                &store,
                kads_core::records::EventRecord::new(kads_core::model::EventKind::Supervisor, "supervisor", summary.clone())
                    .at(Utc::now())
                    .lane(spec.lane.as_str())
                    .unit(spec.unit.as_str())
                    .data(serde_json::json!({ "error": format!("{e:#}"), "launch": spec.id })),
            );
            supervisor::SessionEnd { summary, ok: false, panicked: false }
        }
    };
    let peak = cgroup_memory_peak();
    let sessions = session_rows(&store, &spec).unwrap_or_default();
    if let Some(bytes) = peak {
        for sid in &sessions {
            let _ = store.set_session_memory_peak(*sid, bytes);
        }
    }
    let outcome = Outcome {
        id: spec.id.clone(),
        summary: end.summary,
        ok: end.ok,
        panicked: end.panicked,
        finished_at: Utc::now(),
        memory_peak: peak,
        sessions,
    };
    write_atomic(&dir.join(OUTCOME_FILE), serde_json::to_string_pretty(&outcome)?.as_bytes())?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_env_override_wins_then_config_then_systemd() {
        let unit = SessionsCfg::default();
        let thread = SessionsCfg { mode: "thread".into(), ..SessionsCfg::default() };
        assert!(unit_mode_with(&unit, None, true).is_ok());
        assert!(unit_mode_with(&unit, None, false).unwrap_err().contains("SYSTEMD_EXEC_PID"));
        assert!(unit_mode_with(&thread, None, true).unwrap_err().contains("mode = \"thread\""));
        assert!(unit_mode_with(&thread, Some("unit"), false).is_ok());
        assert!(unit_mode_with(&unit, Some("thread"), true).is_err());
    }

    #[test]
    fn the_bus_is_found_under_the_runtime_dir_when_unset() {
        let none = |_: &str| None;
        let yes = |_: &Path| true;
        let env = bus_env(&none, 1000, &yes);
        assert_eq!(
            env,
            vec![
                ("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string()),
                ("DBUS_SESSION_BUS_ADDRESS".to_string(), "unix:path=/run/user/1000/bus".to_string()),
            ]
        );
        let set = |k: &str| match k {
            "XDG_RUNTIME_DIR" => Some("/run/user/7".to_string()),
            "DBUS_SESSION_BUS_ADDRESS" => Some("unix:path=/x".to_string()),
            _ => None,
        };
        assert!(bus_env(&set, 7, &yes).is_empty(), "nothing is overridden");
        assert!(bus_env(&none, 1000, &|_: &Path| false).is_empty(), "no runtime dir: nothing to offer");
    }

    #[test]
    fn systemctl_show_blocks_are_parsed_and_unknown_units_are_inactive() {
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("systemctl");
        fs::write(
            &stub,
            "#!/bin/sh\nprintf 'Id=kads-s-a.service\\nActiveState=active\\nSubState=running\\nResult=success\\n\\nId=kads-s-b.service\\nActiveState=failed\\nSubState=failed\\nResult=oom-kill\\n'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let ctl = UnitCtl { systemd_run: "false".into(), systemctl: stub.display().to_string() };
        let st = ctl.states(&["kads-s-a".into(), "kads-s-b".into(), "kads-s-c".into()]).unwrap();
        assert!(st["kads-s-a"].running());
        assert_eq!(st["kads-s-b"].result, "oom-kill");
        assert!(!st["kads-s-b"].running());
        assert_eq!(st["kads-s-c"].active, "inactive");
    }

    fn set_with(sessions: &str) -> ConfigSet {
        let src: BTreeMap<String, String> = [
            ("repo.toml", "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n"),
            (
                "providers.toml",
                "[[provider]]\nname = \"big\"\nadapter = \"fake\"\nsandbox = \"big\"\n\n[[provider]]\nname = \"small\"\nadapter = \"fake\"\nsandbox = \"small\"\n\n[[provider]]\nname = \"free\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m-big\"\nprovider = \"big\"\n\n[[model]]\nid = \"m-small\"\nprovider = \"small\"\n\n[[model]]\nid = \"m-free\"\nprovider = \"free\"\n",
            ),
            (
                "sandboxes.toml",
                "[[sandbox]]\nname = \"big\"\nbackend = \"bwrap\"\nlimits = { mem_gb = 6 }\n\n[[sandbox]]\nname = \"small\"\nbackend = \"bwrap\"\nlimits = { mem_gb = 2 }\n",
            ),
            (
                "pairings.toml",
                "[profile.lead]\nmodel = \"m-small\"\n\n[profile.worker]\nmodel = \"m-big\"\n\n[pairing.duo]\nlead = \"lead\"\nworker = \"worker\"\n",
            ),
            (
                "lanes.toml",
                "[[lane]]\nname = \"solo\"\nrunner = { model = \"m-small\" }\n\n[[lane]]\nname = \"duo\"\nrunner = { pairing = \"duo\" }\n\n[[lane]]\nname = \"free\"\nrunner = { model = \"m-free\" }\n",
            ),
            ("policy.toml", sessions),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        kads_core::config::from_sources(Path::new("."), &src).unwrap_or_else(|e| panic!("{e:?}"))
    }

    #[test]
    fn sandbox_mem_gb_becomes_the_unit_memory_max() {
        const GB: u64 = 1 << 30;
        let set = set_with("[sessions]\nmemory_high_fraction = 0.5\n");
        assert_eq!(memory_limits(&set, "solo", None), (Some(GB), Some(2 * GB)));
        // A duet runs both sides in one unit: the larger profile limit.
        assert_eq!(memory_limits(&set, "duo", None), (Some(3 * GB), Some(6 * GB)));
        // No sandbox limit and no [sessions] memory_max_gb: no limit.
        assert_eq!(memory_limits(&set, "free", None), (None, None));
        let set = set_with("[sessions]\nmemory_max_gb = 4\nmemory_high_fraction = 0.5\n");
        assert_eq!(memory_limits(&set, "free", None), (Some(2 * GB), Some(4 * GB)));
    }

}
