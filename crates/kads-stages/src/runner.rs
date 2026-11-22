//! Running one stage: the gates (disabled, account), the run (internal or command), and the
//! side effects of the result (kv artifacts, signals, stage state, events).
//!
//! kv keys written here:
//! * `artifact.<output>`: the JSON text of each output of a successful run.
//! * `signal.<name>`: `"true"`/`"false"`, for declared `signal:<name>` outputs only.
//! * `stage.<name>.last_run`: RFC3339 time of every attempt that ran (success or failure).
//! * `stage.<name>.last_ok`: time of the last successful run.
//! * `stage.<name>.last_error`: reason of the last failure; removed by the next success.
//! * `stage.<name>.not_before`: set from a result's `retry_after_s` (D-111); the stage is skipped
//!   until then.
//! * `hold.stage.<name>`: reason, written when `on_fail = "hold"` and the run fails. Nothing
//!   clears it automatically; it is an operator decision.
//!
//! A failure is never silent: it always appends a `stage` event, and `notify` also appends a
//! `notify` event.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Context;
use chrono::{DateTime, Utc};
use kads_core::config::StageCfg;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_store::Store;
use serde_json::{json, Value};

use crate::contract::{parse_output, StageInput, StageOutput};

/// A stage implemented in Rust, run as `run = "internal:<name>"`.
pub trait InternalStage: Send + Sync {
    fn name(&self) -> &str;
    fn run(&self, input: &StageInput) -> anyhow::Result<StageOutput>;
}

/// The built-in stages, keyed by name.
#[derive(Default)]
pub struct Registry {
    map: BTreeMap<String, Box<dyn InternalStage>>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    /// Adds a stage under its `name()`, replacing any stage with that name.
    pub fn register(&mut self, stage: Box<dyn InternalStage>) {
        self.map.insert(stage.name().to_string(), stage);
    }

    pub fn get(&self, name: &str) -> Option<&dyn InternalStage> {
        self.map.get(name).map(|b| b.as_ref())
    }
}

/// The outcome of [`run_stage`].
///
/// `ok: false` with `failure: None` means the stage did not run: it is disabled or its account
/// is unavailable (`summary` says which). `failure: Some(..)` means it ran and failed.
#[derive(Debug, Clone, PartialEq)]
pub struct StageRun {
    pub ok: bool,
    pub summary: String,
    pub duration_s: f64,
    pub failure: Option<String>,
}

/// Time of the last attempt of `stage` (kv `stage.<stage>.last_run`), if any.
pub fn last_run(store: &Store, stage: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
    match store.kv_get(&format!("stage.{stage}.last_run"))? {
        None => Ok(None),
        Some(s) => {
            let t = DateTime::parse_from_rfc3339(&s).with_context(|| format!("bad last_run for stage '{stage}'"))?;
            Ok(Some(t.with_timezone(&Utc)))
        }
    }
}

/// Run one stage.
///
/// * `log_dir`: where a command's stdout and stderr go (`<log_dir>/<stage>.log`).
/// * `account_ok`: called with `needs.account` when set. `Err(reason)` skips the stage (not a
///   failure).
/// * `now`: the clock for kv timestamps, events and the stdin `now` field.
pub fn run_stage(
    cfg: &StageCfg,
    store: &Store,
    registry: &Registry,
    log_dir: &Path,
    account_ok: &dyn Fn(&str) -> Result<(), String>,
    now: DateTime<Utc>,
) -> anyhow::Result<StageRun> {
    if !cfg.enabled {
        return Ok(StageRun { ok: false, summary: "disabled".into(), duration_s: 0.0, failure: None });
    }
    if let Some(account) = &cfg.needs.account {
        if let Err(reason) = account_ok(account) {
            return Ok(StageRun { ok: false, summary: format!("skipped: {reason}"), duration_s: 0.0, failure: None });
        }
    }

    // D-111: a stage that asked for `retry_after_s` is not run again before then (a skip, not a failure).
    let not_before_key = format!("stage.{}.not_before", cfg.name);
    if let Some(t) = store.kv_get(&not_before_key)?.and_then(|t| DateTime::parse_from_rfc3339(&t).ok()) {
        if now < t {
            let summary = format!("skipped: the stage asked not to run before {}", t.with_timezone(&Utc).to_rfc3339());
            return Ok(StageRun { ok: false, summary, duration_s: 0.0, failure: None });
        }
        store.kv_delete(&not_before_key)?;
    }

    let started = Instant::now();
    let input = build_input(cfg, store, now)?;
    let attempt = execute(cfg, &input, registry, log_dir);
    let duration_s = started.elapsed().as_secs_f64();
    store.kv_set(&format!("stage.{}.last_run", cfg.name), &now.to_rfc3339(), now)?;
    if let Some(secs) = attempt.as_ref().ok().and_then(|o| o.retry_after_s).filter(|s| *s > 0) {
        let until = now + chrono::Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX).min(30 * 86_400));
        store.kv_set(&not_before_key, &until.to_rfc3339(), now)?;
    }

    match attempt {
        Ok(out) if out.ok => finish_ok(cfg, store, out, now, duration_s),
        Ok(out) => fail(cfg, store, format!("reported ok=false: {}", out.summary), duration_s, now),
        Err(reason) => fail(cfg, store, reason, duration_s, now),
    }
}

fn actor(cfg: &StageCfg) -> String {
    format!("stage:{}", cfg.name)
}

fn build_input(cfg: &StageCfg, store: &Store, now: DateTime<Utc>) -> anyhow::Result<StageInput> {
    let mut inputs = BTreeMap::new();
    for name in &cfg.inputs {
        let value = match store.kv_get(&format!("artifact.{name}"))? {
            None => Value::Null,
            // Outputs are stored as JSON text; anything that does not parse is passed as a string.
            Some(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
        };
        inputs.insert(name.clone(), value);
    }
    Ok(StageInput { stage: cfg.name.clone(), kind: cfg.kind.clone(), inputs, now, params: BTreeMap::new() })
}

/// The run itself. `Err` is the failure reason.
fn execute(cfg: &StageCfg, input: &StageInput, registry: &Registry, log_dir: &Path) -> Result<StageOutput, String> {
    if let Some(name) = cfg.run.strip_prefix("internal:") {
        let stage = registry.get(name).ok_or_else(|| format!("unknown internal stage '{name}'"))?;
        return stage.run(input).map_err(|e| format!("internal stage error: {e:#}"));
    }
    if cfg.command.is_empty() {
        return Err("no run or command configured".into());
    }
    run_command(cfg, input, log_dir)
}

/// How long to wait for the stdout/stderr readers after the child has gone.
const READ_GRACE: StdDuration = StdDuration::from_secs(2);
const POLL: StdDuration = StdDuration::from_millis(10);

fn run_command(cfg: &StageCfg, input: &StageInput, log_dir: &Path) -> Result<StageOutput, String> {
    let argv = &cfg.command;
    let stdin_json = serde_json::to_vec(input).map_err(|e| format!("could not encode stage input: {e}"))?;
    let log_path = log_dir.join(format!("{}.log", file_stem(&cfg.name)));
    let timeout = StdDuration::from_secs(cfg.timeout_s);

    // No shell: argv[0] is executed directly. A process group lets a timeout kill the whole tree.
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", argv[0]))?;
    let pid = child.id();

    // The input is written on its own thread, so a child that never reads stdin cannot block us.
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            let _ = stdin.write_all(&stdin_json);
        });
    }
    let (tx, rx) = mpsc::channel::<(&'static str, Vec<u8>)>();
    if let Some(mut out) = child.stdout.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            let _ = tx.send(("stdout", buf));
        });
    }
    if let Some(mut err) = child.stderr.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            let _ = tx.send(("stderr", buf));
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_group(pid, &mut child);
                break None;
            }
            Ok(None) => thread::sleep(POLL),
            Err(e) => {
                kill_group(pid, &mut child);
                return Err(format!("could not wait for {}: {e}", argv[0]));
            }
        }
    };

    let (stdout_bytes, stderr_bytes) = collect(&rx);
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let outcome = match &status {
        None => format!("timed out after {}s", cfg.timeout_s),
        Some(st) => match st.code() {
            Some(code) => format!("exit status {code}"),
            None => "killed by a signal".to_string(),
        },
    };
    write_log(&log_path, argv, &outcome, &stdout, &stderr)
        .map_err(|e| format!("could not write log {}: {e}", log_path.display()))?;

    match status {
        None => Err(format!("{outcome} (log: {})", log_path.display())),
        Some(st) if !st.success() => Err(format!("{outcome} (log: {})", log_path.display())),
        Some(_) => parse_output(&stdout).map_err(|e| format!("{e} (log: {})", log_path.display())),
    }
}

/// Run `argv` (no shell) in `cwd` with `input` on stdin, for at most `timeout`, and read its
/// result by the external-command contract ([`contract`]). The check roles of kads-job use this; it
/// keeps no log and writes no store row, so the caller records the result. A non-zero exit, a
/// signal, a timeout or an unreadable result is an `Err` with the reason.
pub fn run_contract_command(
    argv: &[String],
    input: &StageInput,
    cwd: &Path,
    timeout: StdDuration,
) -> Result<StageOutput, String> {
    let Some(program) = argv.first() else {
        return Err("empty command".to_string());
    };
    let stdin_json = serde_json::to_vec(input).map_err(|e| format!("could not encode input: {e}"))?;
    let mut child = Command::new(program)
        .args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("could not start {program}: {e}"))?;
    let pid = child.id();
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            let _ = stdin.write_all(&stdin_json);
        });
    }
    let (tx, rx) = mpsc::channel::<(&'static str, Vec<u8>)>();
    if let Some(mut out) = child.stdout.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            let _ = tx.send(("stdout", buf));
        });
    }
    if let Some(mut err) = child.stderr.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            let _ = tx.send(("stderr", buf));
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_group(pid, &mut child);
                break None;
            }
            Ok(None) => thread::sleep(POLL),
            Err(e) => {
                kill_group(pid, &mut child);
                return Err(format!("could not wait for {program}: {e}"));
            }
        }
    };
    let (stdout_bytes, stderr_bytes) = collect(&rx);
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let mut lines: Vec<&str> = stderr.lines().rev().take(5).collect();
    lines.reverse();
    let tail = lines.join(" | ");
    match status {
        None => Err(format!("timed out after {}s", timeout.as_secs())),
        Some(st) if !st.success() => Err(match st.code() {
            Some(code) => format!("exit status {code}: {tail}"),
            None => format!("killed by a signal: {tail}"),
        }),
        Some(_) => parse_output(&stdout),
    }
}

/// SIGKILL the child's process group, then the child itself, and reap it.
fn kill_group(pid: u32, child: &mut Child) {
    // The child leads its own group (process_group(0)), so this also takes its grandchildren.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn collect(rx: &mpsc::Receiver<(&'static str, Vec<u8>)>) -> (Vec<u8>, Vec<u8>) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for _ in 0..2 {
        match rx.recv_timeout(READ_GRACE) {
            Ok(("stdout", bytes)) => out = bytes,
            Ok((_, bytes)) => err = bytes,
            Err(_) => break,
        }
    }
    (out, err)
}

fn write_log(path: &Path, argv: &[String], outcome: &str, stdout: &str, stderr: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = format!("$ {}\n# {outcome}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n", argv.join(" "));
    std::fs::write(path, text)
}

/// A stage name as a file name: anything outside `[A-Za-z0-9._-]` becomes `_`.
fn file_stem(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect()
}

fn finish_ok(cfg: &StageCfg, store: &Store, out: StageOutput, now: DateTime<Utc>, duration_s: f64) -> anyhow::Result<StageRun> {
    for (name, value) in &out.outputs {
        store.kv_set(&format!("artifact.{name}"), &value.to_string(), now)?;
    }

    let declared: BTreeSet<&str> = cfg.outputs.iter().filter_map(|o| o.strip_prefix("signal:")).collect();
    let mut undeclared = Vec::new();
    for (name, value) in &out.signals {
        if declared.contains(name.as_str()) {
            let text = if *value { "true" } else { "false" };
            store.kv_set(&format!("signal.{name}"), text, now)?;
        } else {
            undeclared.push(name.as_str());
        }
    }

    for ev in &out.events {
        let rec = EventRecord::new(EventKind::Stage, &actor(cfg), &ev.summary).at(now).data(json!({"kind": ev.kind}));
        store.append_event(&rec)?;
    }

    let mut summary = out.summary.clone();
    if !undeclared.is_empty() {
        let note = format!(
            "ignored undeclared signal(s) {}: declare \"signal:<name>\" in outputs to use them",
            undeclared.join(", ")
        );
        let rec = EventRecord::new(EventKind::Stage, &actor(cfg), &note).at(now);
        store.append_event(&rec)?;
        summary = if summary.is_empty() { note } else { format!("{summary} ({note})") };
    }

    store.kv_set(&format!("stage.{}.last_ok", cfg.name), &now.to_rfc3339(), now)?;
    store.kv_delete(&format!("stage.{}.last_error", cfg.name))?;
    Ok(StageRun { ok: true, summary, duration_s, failure: None })
}

fn fail(cfg: &StageCfg, store: &Store, reason: String, duration_s: f64, now: DateTime<Utc>) -> anyhow::Result<StageRun> {
    store.kv_set(&format!("stage.{}.last_error", cfg.name), &reason, now)?;
    let text = format!("stage {} failed: {reason}", cfg.name);
    let rec = EventRecord::new(EventKind::Stage, &actor(cfg), &text).at(now).data(json!({"on_fail": cfg.on_fail}));
    store.append_event(&rec)?;
    match cfg.on_fail.as_str() {
        "hold" => {
            store.kv_set(&format!("hold.stage.{}", cfg.name), &reason, now)?;
        }
        "notify" => {
            let rec = EventRecord::new(EventKind::Notify, &actor(cfg), &text)
                .at(now)
                .data(json!({"severity": "pipeline", "category": "pipeline", "stage": cfg.name}));
            store.append_event(&rec)?;
        }
        // "log", and anything else (config validation rejects unknown values).
        _ => {}
    }
    Ok(StageRun { ok: false, summary: reason.clone(), duration_s, failure: Some(reason) })
}
