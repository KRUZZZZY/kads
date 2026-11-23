//! The adapter trait and the one subprocess runner every harness goes through.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;

use crate::types::{
    AccountProof, AccountSpec, AdapterError, Caps, CancelToken, Outcome, SessionRequest,
    SessionResult, StopReason, Usage,
};

const POLL: Duration = Duration::from_millis(200);
/// How long to keep draining output after the child has exited.
const DRAIN: Duration = Duration::from_secs(1);
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(5);
const LOG_TAIL_BYTES: usize = 8192;
/// The only parent environment variables a child inherits (area 06 P4).
const ENV_ALLOWLIST: [&str; 7] = ["PATH", "HOME", "LANG", "LC_ALL", "TERM", "TMPDIR", "USER"];

/// Per-session parse state, threaded through `on_line` and `detect_limit`.
#[derive(Debug, Clone, Default)]
pub struct StreamState {
    pub usage: Usage,
    pub session_id: Option<String>,
    /// Stdout lines handed to `on_line`.
    pub events: u64,
    pub last_text: String,
    /// The message `last_text` holds has ended (a request finished): the next text starts a new answer.
    pub text_closed: bool,
    pub limit_hint: Option<Outcome>,
    pub seen_ids: HashSet<String>,
}

/// What to exec for one session.
#[derive(Debug, Clone, Default)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub stdin: String,
}

pub trait Adapter: Send + Sync {
    fn id(&self) -> &str;
    fn resumable(&self) -> bool {
        true
    }
    /// False when the harness cannot enforce `context_cap` / `max_requests`. Callers
    /// refuse such profiles (area 06 P6) instead of silently ignoring the caps.
    fn enforces_caps(&self) -> bool {
        true
    }
    /// Verify the account before anything is spawned. `Ok(None)` when no account is set.
    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError>;
    fn command(&self, req: &SessionRequest) -> CommandSpec;
    /// Called for every stdout line. Returning a reason stops the session.
    fn on_line(&self, line: &str, st: &mut StreamState, caps: &Caps) -> Option<StopReason>;
    /// Called once the child has exited and its output is drained, before the outcome is decided
    /// (also after a stop by the runner). An adapter whose CLI reports usage or how it ended in a file
    /// rather than on stdout (vibe: `export.json`) reads it here into `st`. The default does nothing.
    fn after_exit(&self, _req: &SessionRequest, _rc: i32, _st: &mut StreamState) {}
    /// Called once the session is over. `Some` overrides the default outcome.
    fn detect_limit(
        &self,
        rc: i32,
        st: &StreamState,
        log_tail: &str,
        elapsed_s: u64,
        caps: &Caps,
    ) -> Option<Outcome>;
    /// The login the session ran under was refused (an expired or revoked login, a missing key), from
    /// the finished stream and the log tail. `Some` makes the run an account error
    /// ([`AdapterError::AccountMismatch`]): nothing was spent, and the caller blocks the account with
    /// the reason. The default finds nothing.
    fn auth_failure(&self, _rc: i32, _st: &StreamState, _log_tail: &str) -> Option<String> {
        None
    }
    /// A session that needs no child process (adapter `clef`: one HTTP exchange). `proof` is what
    /// `effective_account` returned. `None`, the default, sends the session through the subprocess
    /// runner (`command`, `on_line`, `detect_limit`).
    fn run_in_process(
        &self,
        _req: &SessionRequest,
        _cancel: &CancelToken,
        _proof: Option<AccountProof>,
    ) -> Option<Result<SessionResult, AdapterError>> {
        None
    }
}

/// Run one session through `adapter`. The account is checked before any spawn.
pub fn run(
    adapter: &dyn Adapter,
    req: &SessionRequest,
    cancel: &CancelToken,
) -> Result<SessionResult, AdapterError> {
    if req.resume.is_some() && !adapter.resumable() {
        return Err(AdapterError::NotResumable);
    }
    let proof = adapter.effective_account(req)?;
    if let Some(done) = adapter.run_in_process(req, cancel, proof.clone()) {
        return done;
    }
    let spec = adapter.command(req);

    fs::create_dir_all(&req.run_dir)
        .map_err(|e| AdapterError::Other(format!("run dir {}: {e}", req.run_dir.display())))?;
    let log_path = req.run_dir.join("session.log");
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| AdapterError::Other(format!("log {}: {e}", log_path.display())))?;
    let log = Arc::new(Mutex::new(log_file));

    let mut env = base_env();
    env.extend(no_push_env());
    env.extend(spec.env.clone());
    env.extend(req.env.clone());
    // Re-applied last so no adapter or caller-supplied variable can switch pushing back on.
    env.extend(no_push_env());
    if let Some(allow) = &req.env_allow {
        filter_env(&mut env, allow);
    }
    // A sandbox prefix wraps the command: `prefix[0] prefix[1..] program args`.
    let (program, args) = match req.sandbox_prefix.split_first() {
        Some((wrapper, rest)) => {
            let mut args = rest.to_vec();
            args.push(spec.program.clone());
            args.extend(spec.args.iter().cloned());
            (wrapper.clone(), args)
        }
        None => (spec.program.clone(), spec.args.clone()),
    };

    let started = Utc::now();
    let t0 = Instant::now();
    let mut child = Command::new(&program)
        .args(&args)
        .env_clear()
        .envs(&env)
        .current_dir(&req.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| AdapterError::Spawn(format!("{program}: {e}")))?;
    // process_group(0) makes the child lead a group whose id is its pid.
    let pgid = child.id() as libc::pid_t;

    if let Some(mut stdin) = child.stdin.take() {
        let input = spec.stdin.clone();
        // Own thread: a child that never reads stdin must not block the watchdog.
        thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }

    let (tx, rx) = mpsc::channel::<(bool, String)>();
    if let Some(out) = child.stdout.take() {
        spawn_reader(out, true, Arc::clone(&log), tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_reader(err, false, Arc::clone(&log), tx.clone());
    }
    drop(tx);

    let grace = if std::env::var("KADS_TEST_FAST_KILL").as_deref() == Ok("1") {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(20)
    };
    let mut w = Watch {
        adapter,
        caps: &req.caps,
        st: StreamState::default(),
        stop: None,
        last_line: None,
    };
    let mut logged_stop = false;
    let mut loop_watch = crate::loop_guard::Watch::default();
    let mut term_at: Option<Instant> = None;
    let mut kill_sent = false;

    let exit = loop {
        match rx.recv_timeout(POLL) {
            Ok((stdout, line)) => w.feed(stdout, &line),
            Err(RecvTimeoutError::Timeout) => {}
            // Both readers are done but the child may still run silently.
            Err(RecvTimeoutError::Disconnected) => thread::sleep(POLL),
        }
        // try_wait reaps the child, so until it returns Some the group id is still ours.
        if let Some(status) = child
            .try_wait()
            .map_err(|e| AdapterError::Other(format!("wait: {e}")))?
        {
            break status;
        }
        w.watchdog(t0, cancel);
        // The log-content loop detector (D-68): one `[kads]` line per session, and a stop only when
        // its action is `stop`. Off unless `[reliability.loop_guard]` is enabled.
        if let Some(v) = loop_watch.poll(&log_path, &req.caps.loop_guard, Instant::now()) {
            append_log(
                &log,
                &format!("[kads] looks stuck: {} ({}; {}) - action {}", v.kind, v.detail, v.sample.join(" / "), loop_watch.action),
            );
            if loop_watch.stops() && w.stop.is_none() {
                w.stop = Some(StopReason::LoopDetected { kind: v.kind, detail: v.detail });
            }
        }
        if let Some(reason) = w.stop.clone() {
            if !logged_stop {
                append_log(&log, &format!("[kads] stop: {reason:?}"));
                logged_stop = true;
            }
            if term_at.is_none() {
                signal_group(pgid, libc::SIGTERM);
                term_at = Some(Instant::now());
            }
        }
        if let Some(t) = term_at {
            if !kill_sent && t.elapsed() >= grace {
                signal_group(pgid, libc::SIGKILL);
                kill_sent = true;
            }
        }
    };

    // The child has exited; pick up lines still buffered in the pipes.
    let deadline = Instant::now() + DRAIN;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok((stdout, line)) => w.feed(stdout, &line),
            Err(_) => break,
        }
    }
    if let Some(reason) = w.stop.clone() {
        if !logged_stop {
            append_log(&log, &format!("[kads] stop: {reason:?}"));
        }
    }

    let finished = Utc::now();
    let elapsed_s = t0.elapsed().as_secs();
    let rc = exit_code(exit);
    let Watch { mut st, stop, .. } = w;
    adapter.after_exit(req, rc, &mut st);

    let outcome = match stop {
        Some(r @ (StopReason::FirstEventTimeout { .. } | StopReason::Quiet { .. } | StopReason::WallTimeout { .. })) => {
            Outcome::Stalled { reason: r }
        }
        Some(r) => Outcome::Killed { reason: r },
        None => {
            let tail_text = tail(&log_path, LOG_TAIL_BYTES);
            if let Some(why) = adapter.auth_failure(rc, &st, &tail_text) {
                let account = req.account.as_ref().map_or("(none)", |a| a.name.as_str());
                append_log(&log, &format!("[kads] login refused: {why}"));
                return Err(AdapterError::AccountMismatch(format!("account {account}: login refused: {why}")));
            }
            match adapter.detect_limit(rc, &st, &tail_text, elapsed_s, &req.caps) {
                Some(o) => o,
                None => Outcome::Completed { rc },
            }
        }
    };
    let outcome = match outcome {
        Outcome::Completed { rc }
            if rc != 0
                && st.usage.total_tokens() == 0
                && elapsed_s < req.caps.refuse_window_s =>
        {
            // The CLI's own last words, when it printed any, say why (an unknown model id, a bad flag).
            let mut said: String = st.last_text.trim().chars().take(240).collect();
            if said.is_empty() {
                // Nothing on stdout: the last stderr line the log kept (a jail's own error, say)
                // names the cause, so the refusal can be rested at the right scope (stream/rest).
                said = last_stderr_line(&tail(&log_path, LOG_TAIL_BYTES));
            }
            let reason = if said.is_empty() {
                format!("exited rc={rc} with no tokens within {elapsed_s}s")
            } else {
                format!("exited rc={rc} with no tokens within {elapsed_s}s: {said}")
            };
            Outcome::Refused { reason, until: None }
        }
        other => other,
    };

    let text = fs::read_to_string(req.run_dir.join("out.md"))
        .unwrap_or_else(|_| st.last_text.clone());

    Ok(SessionResult {
        outcome,
        usage: st.usage.clone(),
        session_id: st.session_id.clone(),
        text,
        log_path,
        started,
        finished,
        account_proof: proof,
    })
}

/// The last line of a session log tail that is neither a KADS line nor JSON (stdout events are
/// JSON lines; what is left is the program's stderr), trimmed to 240 characters.
fn last_stderr_line(tail_text: &str) -> String {
    tail_text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("[kads]") && !l.starts_with('{') && !l.starts_with('['))
        .map(|l| l.chars().take(240).collect())
        .unwrap_or_default()
}

/// The allowlisted parent environment. Nothing else leaks into a child.
pub fn base_env() -> BTreeMap<String, String> {
    ENV_ALLOWLIST
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect()
}

/// Keep only the named variables, plus what every session needs: the session token, the no-push
/// variables, `PATH` and `HOME`. Used when a sandbox profile sets `env.allow` (DESIGN-ROLES §9).
pub fn filter_env(env: &mut BTreeMap<String, String>, allow: &[String]) {
    // The session token and the KADS plumbing its MCP server reads (home, binary, clock).
    let always = ["KADS_SESSION", "KADS_HOME", "KADS_BIN", "KADS_NOW", "PATH", "HOME"];
    let no_push_keys: Vec<String> = no_push_env().into_keys().collect();
    env.retain(|key, _| {
        always.contains(&key.as_str())
            || no_push_keys.contains(key)
            || allow.iter().any(|a| a == key)
    });
}

/// Environment that makes `git push` fail in any process it is given to (DESIGN section 1,
/// F-010 / F-050: never push).
///
/// It rewrites every push URL to a bogus `kads-push-blocked://` URL, so git cannot reach a
/// real remote, and sets `push.default=nothing` so a bare `git push` does nothing.
///
/// Why environment and not repository config: a worktree shares its main repository's
/// `.git/config`, which belongs to the owner, so `git config` here would edit the owner's
/// file. `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n` (git >= 2.31) are
/// read in memory, touch no file, and are inherited by every child a process starts. The
/// caller must pass these to each git command it runs (see `run`, `run_identity`, `fake.rs`).
///
/// This is a guard against accidental pushes by children, not a sandbox: a process can
/// overwrite these variables for itself. Real isolation is the job sandbox's job.
pub fn no_push_env() -> BTreeMap<String, String> {
    [
        ("GIT_CONFIG_COUNT", "2"),
        ("GIT_CONFIG_KEY_0", "url.kads-push-blocked://denied/.pushInsteadOf"),
        // Empty prefix: every URL matches, so every push URL is rewritten.
        ("GIT_CONFIG_VALUE_0", ""),
        ("GIT_CONFIG_KEY_1", "push.default"),
        ("GIT_CONFIG_VALUE_1", "nothing"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// Last `bytes` bytes of a file, lossily decoded. Empty when unreadable.
pub fn tail(path: &Path, bytes: usize) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f.seek(SeekFrom::Start(len.saturating_sub(bytes as u64))).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Check an account: config dir present, not the default `~/.claude` unless
/// allowed, and (when configured) the identity command reports the expected id.
pub fn check_account(spec: &AccountSpec) -> Result<AccountProof, AdapterError> {
    let fail = |m: String| AdapterError::AccountMismatch(format!("account {}: {m}", spec.name));

    if spec.check_config_dir && !spec.config_dir.is_dir() {
        return Err(fail(format!(
            "config dir {} does not exist",
            spec.config_dir.display()
        )));
    }
    if !spec.allow_default_dir {
        if let Some(home) = std::env::var_os("HOME") {
            let default = PathBuf::from(home).join(".claude");
            if same_dir(&spec.config_dir, &default) {
                return Err(fail(format!(
                    "config dir {} is the default ~/.claude (set allow_default_dir to permit)",
                    spec.config_dir.display()
                )));
            }
        }
    }

    let mut identity = None;
    if let Some((prog, args)) = spec.identity_command.split_first() {
        let got = run_identity(prog, args, spec).map_err(fail)?;
        let expect = spec.expect_identity.trim();
        // An empty expectation records the identity without comparing it.
        if !expect.is_empty() && got != expect {
            return Err(AdapterError::AccountMismatch(format!(
                "account {}: identity {got:?} does not match expected {expect:?}",
                spec.name
            )));
        }
        identity = Some(got);
    }

    Ok(AccountProof {
        account: spec.name.clone(),
        config_dir: spec.config_dir.clone(),
        identity,
    })
}

/// Shared by `Watch` and the runner: what the watchdog and `on_line` see.
struct Watch<'a> {
    adapter: &'a dyn Adapter,
    caps: &'a Caps,
    st: StreamState,
    stop: Option<StopReason>,
    last_line: Option<Instant>,
}

impl Watch<'_> {
    fn feed(&mut self, stdout: bool, line: &str) {
        self.last_line = Some(Instant::now());
        if !stdout {
            return;
        }
        self.st.events += 1;
        if let Some(reason) = self.adapter.on_line(line, &mut self.st, self.caps) {
            if self.stop.is_none() {
                self.stop = Some(reason);
            }
        }
    }

    fn watchdog(&mut self, start: Instant, cancel: &CancelToken) {
        if self.stop.is_some() {
            return;
        }
        if cancel.is_cancelled() {
            self.stop = Some(StopReason::Cancelled);
            return;
        }
        let now = Instant::now();
        let wall = self.caps.wall_s;
        if wall > 0 && now.duration_since(start) >= Duration::from_secs(wall) {
            self.stop = Some(StopReason::WallTimeout { secs: wall });
            return;
        }
        let first = self.caps.first_event_s;
        let quiet = self.caps.quiet_s;
        let reason = match self.last_line {
            None if first > 0 && now.duration_since(start) >= Duration::from_secs(first) => {
                Some(StopReason::FirstEventTimeout { secs: first })
            }
            Some(t) if quiet > 0 && now.duration_since(t) >= Duration::from_secs(quiet) => {
                Some(StopReason::Quiet { secs: quiet })
            }
            _ => None,
        };
        if reason.is_some() {
            self.stop = reason;
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    stream: R,
    stdout: bool,
    log: Arc<Mutex<File>>,
    tx: mpsc::Sender<(bool, String)>,
) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            let line = String::from_utf8_lossy(&buf).into_owned();
            append_log(&log, &line);
            // Keep reading after the receiver is gone so the child never blocks on a full pipe.
            let _ = tx.send((stdout, line));
        }
    });
}

fn append_log(log: &Mutex<File>, line: &str) {
    if let Ok(mut f) = log.lock() {
        let _ = writeln!(f, "{line}");
    }
}

/// Signal the process group `pgid`, which we spawned ourselves. Never by name (F-044).
fn signal_group(pgid: libc::pid_t, sig: libc::c_int) {
    // SAFETY: `pgid` is the pid of a child spawned with process_group(0), so -pgid
    // names exactly that process group.
    unsafe {
        libc::kill(-pgid, sig);
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(-1)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Run the identity command with the account's config dir, within a timeout.
fn run_identity(prog: &str, args: &[String], spec: &AccountSpec) -> Result<String, String> {
    let mut env = base_env();
    env.extend(no_push_env());
    env.insert(
        "CLAUDE_CONFIG_DIR".to_string(),
        spec.config_dir.display().to_string(),
    );
    env.insert("KADS_ACCOUNT".to_string(), spec.name.clone());

    let mut child = Command::new(prog)
        .args(args)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("identity command failed to start: {e}"))?;
    let pgid = child.id() as libc::pid_t;

    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| "identity command has no stdout".to_string())?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });

    let deadline = Instant::now() + IDENTITY_TIMEOUT;
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if Instant::now() >= deadline {
            signal_group(pgid, libc::SIGKILL);
            let _ = child.wait();
            return Err(format!(
                "identity command timed out after {}s",
                IDENTITY_TIMEOUT.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let bytes = rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "identity command exited {}",
            exit_code(status)
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}
