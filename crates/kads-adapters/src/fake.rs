//! Deterministic in-process adapter for integration tests (DESIGN section 8).
//!
//! It does not go through `adapter::run`. Each scripted step describes what a
//! session would have done (files, a commit, a report, a terminal outcome), and
//! `run_fake` replays it against the real filesystem and git.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::adapter::no_push_env;
use crate::types::{
    AccountProof, AdapterError, CancelToken, Outcome, SessionRequest, SessionResult, StopReason,
    Usage,
};

/// One MCP tool call a scripted session makes against `kads mcp --stdio`, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpCall {
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

/// One scripted session. `outcome` is one of "limit", "refused", "transient",
/// "stall", or None for a plain completion with exit code `rc`.
///
/// `mcp_calls` makes the fake a KADS MCP client: it starts `$KADS_BIN mcp --stdio` with the request's
/// `KADS_SESSION` (and `KADS_HOME`, `KADS_NOW` when present), sends `initialize` and each call, and
/// records the replies in the session log and in the result text as `{"mcp_results": [...]}`. The
/// session's token is written to `<run dir>/mcp/KADS_SESSION` (mode 0600), where a test can read it.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct FakeStep {
    pub lines: Vec<String>,
    pub rc: i32,
    pub delay_ms: u64,
    pub outcome: Option<String>,
    pub until: Option<DateTime<Utc>>,
    pub files: Vec<(String, String)>,
    pub commit_message: Option<String>,
    pub report: Option<String>,
    pub identity: Option<String>,
    pub usage: Usage,
    pub session_id: Option<String>,
    #[serde(default)]
    pub mcp_calls: Vec<McpCall>,
}

/// What a caller asked for, recorded for assertions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallRecord {
    pub unit: String,
    pub lane: String,
    pub model: String,
    pub account: Option<String>,
    pub resume: Option<String>,
    pub purpose: String,
}

impl CallRecord {
    fn of(req: &SessionRequest) -> Self {
        CallRecord {
            unit: req.unit.clone(),
            lane: req.lane.clone(),
            model: req.model.clone(),
            account: req.account.as_ref().map(|a| a.name.clone()),
            resume: req.resume.clone(),
            purpose: req.purpose.clone(),
        }
    }
}

/// Serialises every read and advance of a cursor file in this process. Two runners built from one
/// script share the file, so a session must see the index the session before it wrote.
static CURSOR_LOCK: Mutex<()> = Mutex::new(());

/// A script that persists its position in `<script>.cursor` between runners (and processes).
#[derive(Debug)]
struct Cursor {
    path: PathBuf,
    script: Vec<FakeStep>,
}

#[derive(Debug, Default)]
pub struct FakeAdapter {
    /// The in-memory queue: the whole script of a plain array, or steps pushed by a test.
    steps: Mutex<VecDeque<FakeStep>>,
    /// Set for a `{"cursor": true, "steps": [...]}` script: the steps come from `script`, and the
    /// index of the next one is read from and written to the cursor file.
    cursor: Option<Cursor>,
    pub calls: Mutex<Vec<CallRecord>>,
}

impl FakeAdapter {
    pub fn new(steps: Vec<FakeStep>) -> Self {
        FakeAdapter {
            steps: Mutex::new(steps.into()),
            cursor: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// A script from a JSON file. Two shapes are accepted:
    ///
    /// - a plain array of steps: every adapter built from it starts at the first step;
    /// - an object `{"cursor": true, "steps": [...]}`: the position is kept in `<path>.cursor`, so
    ///   each session consumes the next step, across runners built later from the same file.
    pub fn from_json_file(path: &Path) -> Result<Self, AdapterError> {
        let text = fs::read_to_string(path).map_err(|e| io_err(path, &e))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| AdapterError::Other(format!("parse {}: {e}", path.display())))?;
        if let serde_json::Value::Object(object) = &value {
            let steps = object
                .get("steps")
                .ok_or_else(|| AdapterError::Other(format!("parse {}: an object script needs \"steps\"", path.display())))?;
            let steps: Vec<FakeStep> = serde_json::from_value(steps.clone())
                .map_err(|e| AdapterError::Other(format!("parse {}: {e}", path.display())))?;
            if object.get("cursor").and_then(serde_json::Value::as_bool) == Some(true) {
                return Ok(FakeAdapter {
                    steps: Mutex::new(VecDeque::new()),
                    cursor: Some(Cursor { path: cursor_path(path), script: steps }),
                    calls: Mutex::new(Vec::new()),
                });
            }
            return Ok(Self::new(steps));
        }
        let steps: Vec<FakeStep> = serde_json::from_value(value)
            .map_err(|e| AdapterError::Other(format!("parse {}: {e}", path.display())))?;
        Ok(Self::new(steps))
    }

    /// Queue one more step. Only a plain script reads the queue; a cursor script takes its steps
    /// from the file, so a step pushed onto it is never run.
    pub fn push(&self, step: FakeStep) {
        lock(&self.steps).push_back(step);
    }

    /// The next scripted step, consumed. In cursor mode the index is read and advanced under
    /// [`CURSOR_LOCK`], and the cursor file is replaced atomically before the step is returned.
    fn next_step(&self) -> Result<Option<FakeStep>, AdapterError> {
        let Some(cursor) = &self.cursor else {
            return Ok(lock(&self.steps).pop_front());
        };
        let _guard = CURSOR_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let index = read_cursor(&cursor.path)?;
        let Some(step) = cursor.script.get(index).cloned() else {
            return Ok(None);
        };
        write_cursor(&cursor.path, index + 1)?;
        Ok(Some(step))
    }

    pub fn calls(&self) -> Vec<CallRecord> {
        lock(&self.calls).clone()
    }

    /// Replay the next scripted step. Errors only for an account mismatch or a
    /// filesystem failure; a script that ran out returns `DriverError`.
    pub fn run_fake(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<SessionResult, AdapterError> {
        lock(&self.calls).push(CallRecord::of(req));
        let started = Utc::now();
        let log_path = req.run_dir.join("session.log");

        let Some(step) = self.next_step()? else {
            return Ok(driver_error(req, started, "fake script exhausted".to_string()));
        };

        // Checked before anything touches disk: a wrong identity spends nothing.
        if let (Some(got), Some(acc)) = (step.identity.as_ref(), req.account.as_ref()) {
            if !acc.expect_identity.is_empty() && *got != acc.expect_identity {
                return Err(AdapterError::AccountMismatch(format!(
                    "account {}: fake identity {got:?} does not match expected {:?}",
                    acc.name, acc.expect_identity
                )));
            }
        }

        fs::create_dir_all(&req.run_dir).map_err(|e| io_err(&req.run_dir, &e))?;
        for (rel, content) in &step.files {
            let path = req.cwd.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| io_err(&path, &e))?;
            }
            fs::write(&path, content).map_err(|e| io_err(&path, &e))?;
        }
        if let (Some(message), true) = (step.commit_message.as_deref(), req.write) {
            if let Err(e) = git_commit(&req.cwd, message) {
                return Ok(driver_error(req, started, format!("git commit failed: {e}")));
            }
        }
        if let Some(report) = &step.report {
            let path = req.run_dir.join("out.md");
            fs::write(&path, report).map_err(|e| io_err(&path, &e))?;
        }
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| io_err(&log_path, &e))?;
        for line in &step.lines {
            writeln!(log, "{line}").map_err(|e| io_err(&log_path, &e))?;
        }
        let mcp_results = if step.mcp_calls.is_empty() {
            Vec::new()
        } else {
            replay_mcp(req, &step.mcp_calls, &mut log)?
        };

        let mut left = step.delay_ms;
        while left > 0 && !cancel.is_cancelled() {
            let slice = left.min(50);
            thread::sleep(Duration::from_millis(slice));
            left -= slice;
        }
        let outcome = if cancel.is_cancelled() {
            Outcome::Killed {
                reason: StopReason::Cancelled,
            }
        } else {
            match step.outcome.as_deref() {
                None => Outcome::Completed { rc: step.rc },
                Some("limit") => Outcome::Limit {
                    reason: "fake limit".to_string(),
                    until: step.until,
                    window: None,
                },
                Some("refused") => Outcome::Refused {
                    reason: "fake refusal".to_string(),
                    until: step.until,
                },
                Some("transient") => Outcome::Transient {
                    reason: "fake transient".to_string(),
                },
                Some("stall") => Outcome::Stalled {
                    reason: StopReason::Quiet {
                        secs: step.delay_ms / 1000,
                    },
                },
                Some(other) => Outcome::DriverError {
                    reason: format!("unknown fake outcome {other:?}"),
                },
            }
        };

        Ok(SessionResult {
            outcome,
            usage: step.usage.clone(),
            session_id: step.session_id.clone(),
            text: result_text(&mcp_results, step.report.as_deref()),
            log_path,
            started,
            finished: Utc::now(),
            account_proof: req.account.as_ref().map(|a| AccountProof {
                account: a.name.clone(),
                config_dir: a.config_dir.clone(),
                identity: step.identity.clone(),
            }),
        })
    }
}

/// `<script>.cursor`: the sidecar file that holds the index of the next step.
fn cursor_path(script: &Path) -> PathBuf {
    let mut name = script.as_os_str().to_owned();
    name.push(".cursor");
    PathBuf::from(name)
}

/// The stored index. A missing file is index 0.
fn read_cursor(path: &Path) -> Result<usize, AdapterError> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .trim()
            .parse::<usize>()
            .map_err(|e| AdapterError::Other(format!("cursor {}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(io_err(path, &e)),
    }
}

/// Replace the cursor file: write a sibling temporary file, then rename it over the cursor.
fn write_cursor(path: &Path, index: usize) -> Result<(), AdapterError> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, format!("{index}\n")).map_err(|e| io_err(&tmp, &e))?;
    fs::rename(&tmp, path).map_err(|e| io_err(path, &e))
}

/// The result text: the MCP replies as a fenced JSON block first, then the scripted report, so the
/// report's answer stays the last JSON object of the text. The answer parser prefers fenced blocks
/// (`last_json_object`), so a bare-JSON report is fenced too; otherwise the MCP block would win.
fn result_text(mcp_results: &[Value], report: Option<&str>) -> String {
    if mcp_results.is_empty() {
        return report.unwrap_or_default().to_string();
    }
    let block = format!("```json\n{}\n```", json!({"mcp_results": mcp_results}));
    match report {
        Some(report) if serde_json::from_str::<Value>(report.trim()).is_ok_and(|v| v.is_object()) => {
            format!("{block}\n\n```json\n{}\n```", report.trim())
        }
        Some(report) => format!("{block}\n\n{report}"),
        None => block,
    }
}

/// Run `calls` against a fresh `kads mcp --stdio` process for the request's session. Returns one
/// `{tool, reply}` per call, in order. A call with no reply (the server refused the session, say)
/// has a `null` reply, and the server's stderr goes to the log.
fn replay_mcp(req: &SessionRequest, calls: &[McpCall], log: &mut impl Write) -> Result<Vec<Value>, AdapterError> {
    let token = req
        .env
        .get("KADS_SESSION")
        .ok_or_else(|| AdapterError::Other("mcp_calls need KADS_SESSION in the request env".into()))?;
    let bin = req
        .env
        .get("KADS_BIN")
        .ok_or_else(|| AdapterError::Other("mcp_calls need KADS_BIN in the request env".into()))?;

    let dir = req.run_dir.join("mcp");
    fs::create_dir_all(&dir).map_err(|e| io_err(&dir, &e))?;
    let token_path = dir.join("KADS_SESSION");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&token_path)
        .map_err(|e| io_err(&token_path, &e))?;
    file.write_all(token.as_bytes()).map_err(|e| io_err(&token_path, &e))?;

    let mut command = Command::new(bin);
    if let Some(now) = req.env.get("KADS_NOW") {
        command.arg("--now").arg(now);
    }
    command
        .arg("mcp")
        .arg("--stdio")
        .envs(&req.env)
        .envs(no_push_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| AdapterError::Spawn(format!("{bin}: {e}")))?;

    // Request ids: 1 is `initialize`; call i is id i + 2.
    let mut input = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "kads-fake", "version": "0"}}
    })
    .to_string();
    input.push('\n');
    for (i, call) in calls.iter().enumerate() {
        let request = json!({
            "jsonrpc": "2.0", "id": i as u64 + 2, "method": "tools/call",
            "params": {"name": call.tool, "arguments": call.arguments}
        });
        input.push_str(&request.to_string());
        input.push('\n');
    }
    if let Some(mut stdin) = child.stdin.take() {
        // A server that exits early closes its end; the missing replies show as nulls below.
        let _ = stdin.write_all(input.as_bytes());
    }
    let output = child.wait_with_output().map_err(|e| AdapterError::Other(format!("{bin}: {e}")))?;

    let mut replies: HashMap<u64, Value> = HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if let Some(id) = value.get("id").and_then(Value::as_u64) {
                replies.insert(id, value);
            }
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        writeln!(log, "mcp stderr: {}", stderr.trim()).map_err(|e| io_err(&token_path, &e))?;
    }
    let mut results = Vec::with_capacity(calls.len());
    for (i, call) in calls.iter().enumerate() {
        let reply = replies.get(&(i as u64 + 2)).cloned().unwrap_or(Value::Null);
        writeln!(log, "mcp {} -> {reply}", call.tool).map_err(|e| io_err(&token_path, &e))?;
        results.push(json!({"tool": call.tool, "reply": reply}));
    }
    Ok(results)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn io_err(path: &Path, e: &std::io::Error) -> AdapterError {
    AdapterError::Other(format!("{}: {e}", path.display()))
}

fn driver_error(req: &SessionRequest, started: DateTime<Utc>, reason: String) -> SessionResult {
    SessionResult {
        outcome: Outcome::DriverError { reason },
        usage: Usage::default(),
        session_id: None,
        text: String::new(),
        log_path: req.run_dir.join("session.log"),
        started,
        finished: Utc::now(),
        account_proof: None,
    }
}

/// `git add -A && git commit -m <message>` in `cwd`. Identity is passed on the command line.
/// Git runs with `no_push_env()` like every other child (never push, F-010).
fn git_commit(cwd: &Path, message: &str) -> Result<(), String> {
    crate::gitsafe::assert_worktree_root(cwd)?;
    let add = Command::new("git")
        .current_dir(cwd)
        .envs(no_push_env())
        .envs(crate::gitsafe::ceiling_env(cwd))
        .args(["add", "-A"])
        .output()
        .map_err(|e| format!("git add: {e}"))?;
    if !add.status.success() {
        return Err(format!(
            "git add: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        ));
    }
    let commit = Command::new("git")
        .current_dir(cwd)
        .envs(no_push_env())
        .envs(crate::gitsafe::ceiling_env(cwd))
        .args([
            "-c",
            "user.name=kads-fake",
            "-c",
            "user.email=kads-fake@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ])
        .output()
        .map_err(|e| format!("git commit: {e}"))?;
    if !commit.status.success() {
        return Err(format!(
            "git commit: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory under `target/tmp` of this workspace (never the system temp dir).
    fn scratch() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    fn step(line: &str) -> FakeStep {
        FakeStep { lines: vec![line.to_string()], ..FakeStep::default() }
    }

    fn first_line(step: Option<FakeStep>) -> Option<String> {
        step.map(|s| s.lines.join(""))
    }

    #[test]
    fn a_plain_array_restarts_at_the_first_step_for_every_adapter() {
        let dir = scratch();
        let path = dir.path().join("script.json");
        fs::write(&path, serde_json::to_string(&vec![step("a"), step("b")]).unwrap()).unwrap();

        let first = FakeAdapter::from_json_file(&path).unwrap();
        assert_eq!(first_line(first.next_step().unwrap()).as_deref(), Some("a"));
        assert_eq!(first_line(first.next_step().unwrap()).as_deref(), Some("b"));
        assert!(first.next_step().unwrap().is_none());

        let second = FakeAdapter::from_json_file(&path).unwrap();
        assert_eq!(first_line(second.next_step().unwrap()).as_deref(), Some("a"));
        assert!(!cursor_path(&path).exists(), "a plain array keeps no cursor");
    }

    #[test]
    fn a_cursor_script_is_consumed_in_order_across_adapters_built_later() {
        let dir = scratch();
        let path = dir.path().join("script.json");
        let script = json!({"cursor": true, "steps": [step("a"), step("b")]});
        fs::write(&path, script.to_string()).unwrap();

        let one = FakeAdapter::from_json_file(&path).unwrap();
        assert_eq!(first_line(one.next_step().unwrap()).as_deref(), Some("a"));
        assert_eq!(fs::read_to_string(cursor_path(&path)).unwrap().trim(), "1");

        let two = FakeAdapter::from_json_file(&path).unwrap();
        assert_eq!(first_line(two.next_step().unwrap()).as_deref(), Some("b"));
        assert_eq!(fs::read_to_string(cursor_path(&path)).unwrap().trim(), "2");

        let three = FakeAdapter::from_json_file(&path).unwrap();
        assert!(three.next_step().unwrap().is_none(), "an exhausted script yields no step");
        assert_eq!(fs::read_to_string(cursor_path(&path)).unwrap().trim(), "2", "exhaustion does not advance");
        assert!(!cursor_path(&path).with_extension("cursor.tmp").exists());
    }

    #[test]
    fn an_object_without_the_cursor_flag_restarts_like_an_array() {
        let dir = scratch();
        let path = dir.path().join("script.json");
        fs::write(&path, json!({"cursor": false, "steps": [step("a")]}).to_string()).unwrap();

        for _ in 0..2 {
            let adapter = FakeAdapter::from_json_file(&path).unwrap();
            assert_eq!(first_line(adapter.next_step().unwrap()).as_deref(), Some("a"));
        }
        assert!(!cursor_path(&path).exists());
    }

    #[test]
    fn an_object_script_needs_steps_and_a_garbled_cursor_is_an_error() {
        let dir = scratch();
        let path = dir.path().join("script.json");
        fs::write(&path, json!({"cursor": true}).to_string()).unwrap();
        assert!(FakeAdapter::from_json_file(&path).is_err());

        fs::write(&path, json!({"cursor": true, "steps": [step("a")]}).to_string()).unwrap();
        fs::write(cursor_path(&path), "not a number\n").unwrap();
        let adapter = FakeAdapter::from_json_file(&path).unwrap();
        assert!(adapter.next_step().is_err());
    }
}
