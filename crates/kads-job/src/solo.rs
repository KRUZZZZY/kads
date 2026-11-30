//! Solo drivers with native subagents (D-122..D-127).
//!
//! A solo lane runs one driver model that may hand bounded work to weaker models itself, instead of
//! KADS orchestrating a lead and a worker (the duet). [`SoloRunner`] wraps the driver's runner:
//!
//! * A **Claude** driver gets Claude Code's own subagents: the Agent tool joins its tools, the
//!   lane's subagents are written to `<run>/agents.json` and passed with `--agents`, and every
//!   built-in agent type is denied (`--disallowedTools=Agent(general-purpose),...`), so only the
//!   configured, weaker models can run. `--agents` is ignored under `--safe-mode` (claude 2.1.330,
//!   checked 2026-11-22), so the adapter's MCP rule applies: `--safe-mode` becomes
//!   `--setting-sources local --disable-slash-commands`. After the session, the stream log is read
//!   for the per-model usage of the final `result` event (`modelUsage`) and for subagent limits.
//! * An **OpenCode** driver cannot run Claude models on the Claude plan, so it gets a delegate tool
//!   per subagent (`delegate_<name>`): an MCP server (`kads delegate-relay`, started by OpenCode in
//!   its jail) relays each call over a unix socket in the run directory to a broker thread here,
//!   which runs a session of the subagent's model in the same worktree, through the subagent's own
//!   runner (its provider's adapter, jail and account: `claude -p`, `vibe -p`, `opencode run`, ...),
//!   at most `max_calls` times, and logs each call to `<run>/delegate/calls.jsonl` as the duet runner
//!   logs its calls.
//! * A **Claude** driver's subagent whose model is not on an Anthropic (`claude` adapter) provider
//!   (DeepSeek on Mistral Vibe or OpenCode Go) cannot be a Claude Code subagent, so it is a delegate
//!   too (D-150): the same broker, and the relay passed to `claude` as one more MCP server
//!   (`--mcp-config=<run>/delegate-mcp.json`, server `kads_delegate`, tools
//!   `mcp__kads_delegate__delegate_<name>` allowed with `--allowedTools=`). Its Claude subagents stay
//!   native.
//!
//! * A **Codex** driver (D-158: the train supervisor, Sol on `codex exec`) gets delegate tools too:
//!   the same broker, and the relay given to `codex` as `-c mcp_servers.kads_delegate.*` overrides
//!   (command, args, and `tool_timeout_sec`, since Codex's own default is 60 s). Its subagents are all
//!   delegates. A runner-less lane serving a supervise role may name subagents: the driver is the
//!   role's agent, and every session of the step gets the delegates, not only an implementation run.
//!
//! * A **review** lane's Claude driver (D-174) gets its Claude subagents in its review sessions, with
//!   read-only tools ([`SoloSub::for_review`]): the reviewer hands evidence gathering to a cheaper model
//!   and gives the verdict itself. No delegates there.
//!
//! A subagent or delegate that hits a usage limit never fails the driver's session: the driver goes
//! on alone, the delegate tool answers "<model> unavailable until <time>, do the work yourself", and
//! the limit is reported for the caller to rest that model only. Everything the caller needs (per
//! model usage, calls, limits) is written to `<run>/subagents.json` ([`REPORT_FILE`]); `run.rs`
//! records it after the session.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use kads_adapters::{AccountSpec, AdapterError, CancelToken, Outcome, SessionRequest, SessionResult, Usage};
use kads_core::limit_text::{self, LimitKind};
use kads_core::model::{Effort, LaneRole, WindowKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::run::SessionRunner;

/// The `sessions.purpose` prefix of a subagent's row; the lane health count skips these rows.
pub const SUBAGENT_PURPOSE: &str = "subagent:";
/// The report a solo session leaves in its run directory.
pub const REPORT_FILE: &str = "subagents.json";
/// Claude Code's built-in agent types (claude 2.1.330: the `agents` list of the init event). They run
/// on the driver's own model or an unconfigured one, so a solo session denies every one of them.
pub const BUILTIN_AGENTS: &[&str] =
    &["claude", "claude-code-guide", "Explore", "fork", "general-purpose", "Plan", "statusline-setup", "web-fetch"];
/// The purpose of a fix session's implementation run: the only session a solo driver starts
/// subagents in. Diagnostic and other sessions on a solo lane run the driver alone.
pub const IMPLEMENTATION: &str = "implementation";
/// D-174: the purpose of a review session. On a lane that serves only review roles
/// ([`SoloRunner::review_sessions`]), it is the session a Claude driver starts its subagents in.
pub const REVIEW: &str = "review";
/// D-174: the tools a review session's subagent gets when its entry names none: read and run (builds,
/// tests, logs, diffs), plus web search and fetch (D-147). Never Edit or Write: a reviewer's helpers
/// gather evidence and do not change the branch under review. Grep and Glob are left out: an instance
/// that bans them for every Claude session (`--disallowedTools Grep,Glob` in the provider command)
/// keeps them banned, and an entry may still name them.
pub const REVIEW_SUB_TOOLS: &[&str] = &["Read", "Bash", "WebSearch", "WebFetch"];
/// The tools of a read-only driver session that names none: the claude adapter's own read set
/// (`kads_adapters::claude::LEAN_READ_TOOLS`), so a review driver keeps the tools it had without
/// subagents, plus the Agent tool.
pub const LEAN_READ_TOOLS: &[&str] = &["Read", "Grep", "Glob", "Bash", "WebSearch", "WebFetch"];
/// The budget file the Agent-tool hook of a Claude solo session counts starts in.
pub const BUDGET_FILE: &str = "agent-budget.json";
/// The settings file a Claude solo session is given with `--settings`.
pub const SETTINGS_FILE: &str = "solo-settings.json";
/// The tools a subagent gets when its entry names none, and a Claude driver's base set: edit, build and
/// test in the worktree, plus web search and fetch (D-147).
pub const LEAN_WRITE_TOOLS: &[&str] = &["Read", "Edit", "Write", "Bash", "Grep", "Glob", "WebSearch", "WebFetch"];
/// The MCP server name of the delegate relay, in both drivers' configs.
pub const DELEGATE_SERVER: &str = "kads_delegate";
/// The MCP config file a Claude driver with delegates is given (D-150).
pub const DELEGATE_MCP_FILE: &str = "delegate-mcp.json";
/// Longest delegate answer handed back to the driver, in characters.
const ANSWER_CHARS: usize = 12_000;

/// Which tool surface a driver gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    /// Claude Code: native subagents through the Agent tool.
    Claude,
    /// OpenCode: one KADS delegate tool per subagent.
    Opencode,
    /// Codex (D-158): one KADS delegate tool per subagent, given as `-c mcp_servers.*` overrides.
    Codex,
}

/// One subagent as the session uses it, resolved from `[[lane.subagent]]`.
#[derive(Debug, Clone)]
pub struct SoloSub {
    pub name: String,
    pub model: String,
    pub effort: Option<Effort>,
    pub description: String,
    /// The subagent's standing instructions (its prompt files, joined).
    pub prompt: String,
    pub tools: Vec<String>,
    pub max_calls: u32,
    pub timeout_s: u64,
    /// The account a delegate session runs under (OpenCode drivers); `None` for Claude subagents,
    /// which run in the driver's session.
    pub account: Option<AccountSpec>,
    /// Runs through the delegate broker as its own session (D-150): set for every subagent of an
    /// OpenCode driver, and for a Claude driver's subagent whose model is not on an Anthropic provider.
    /// An OpenCode driver's subagents are delegates whatever this says.
    pub delegate: bool,
    /// Accounts tried in order when `account` is unavailable at session start (delegates: OpenCode drivers' subagents and Claude drivers' non-Anthropic ones): the
    /// accounts.toml failover edges from it (D-145: personal -> work). Each must pass the availability
    /// check, which for a failover target includes its quota admission (protect hours, weekly reserve).
    pub failover: Vec<AccountSpec>,
}

impl SoloSub {
    fn effort_text(&self) -> String {
        self.effort.map_or_else(|| "default".to_string(), |e| e.to_string())
    }

    fn tools(&self) -> Vec<String> {
        if self.tools.is_empty() {
            LEAN_WRITE_TOOLS.iter().map(|s| s.to_string()).collect()
        } else {
            self.tools.clone()
        }
    }

    /// D-174: this subagent as a review session offers it: its tools without any write tool (the
    /// read set when it names none), and a review-shaped default description and prompt.
    pub fn for_review(&mut self) {
        let write = kads_core::config::SUBAGENT_WRITE_TOOLS;
        self.tools = if self.tools.is_empty() {
            REVIEW_SUB_TOOLS.iter().map(|s| s.to_string()).collect()
        } else {
            self.tools.iter().filter(|t| !write.contains(&t.as_str())).cloned().collect()
        };
        if self.description.trim().is_empty() {
            self.description = format!(
                "{} at {} effort: bounded, read-only evidence gathering for the reviewer (read files and logs, run builds and tests, collect diffs)",
                self.model,
                self.effort_text()
            );
        }
        if self.prompt.trim().is_empty() {
            self.prompt = "You are a subagent of a review session. Gather exactly the evidence you are asked for: read files and \
                           logs, run builds and tests, collect diffs. Do not edit, create or commit any file, and give no verdict: \
                           the reviewer decides. Report what you found, with file:line references and the commands you ran \
                           with their exit codes and the relevant output."
                .to_string();
        }
    }

    fn describe(&self) -> String {
        if self.description.trim().is_empty() {
            format!("{} at {} effort: bounded, well-specified edit or search tasks", self.model, self.effort_text())
        } else {
            self.description.trim().to_string()
        }
    }

    /// The delegate tool's name.
    pub fn tool_name(&self) -> String {
        format!("delegate_{}", self.name.replace('-', "_"))
    }

    /// The delegate tool's name as a Claude session sees it: `mcp__kads_delegate__delegate_<name>`.
    pub fn claude_tool_name(&self) -> String {
        format!("mcp__{DELEGATE_SERVER}__{}", self.tool_name())
    }
}

/// Whether a subagent may run now: `Some(why)` when it may not ("resting until 11-22 15:00 UTC:
/// weekly limit"). Called once per subagent when a session starts.
pub type Availability = Box<dyn Fn(&str, Option<&str>) -> Option<String> + Send + Sync>;

/// A limit one subagent hit during the session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SubLimit {
    pub reason: String,
    pub until: Option<DateTime<Utc>>,
    pub window: Option<WindowKind>,
    /// A rate limit or overload with no plan words: the model rests with backoff (D-111).
    pub transient: bool,
}

/// One model the session used besides its driver.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SubUse {
    /// The configured subagent name, or `(unlisted)` for a model the session used that no entry names.
    pub name: String,
    pub model: String,
    pub account: Option<String>,
    /// Subagent starts (Claude) or delegate calls that ran a session (OpenCode).
    pub calls: u32,
    pub usage: Usage,
    pub limit: Option<SubLimit>,
    /// Counted as used although the session left no proof either way (it ended with no final
    /// `result`): its model goes into the fix models (D-107), conservatively.
    #[serde(default)]
    pub assumed: bool,
}

/// `<run>/subagents.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SoloReport {
    pub driver: String,
    /// The driver's own usage (the session row holds this, not the subagents' share).
    pub driver_usage: Usage,
    pub subagents: Vec<SubUse>,
    /// Agent types the driver started that are not configured subagents (should be none: the
    /// built-ins are denied).
    pub unexpected_agents: Vec<String>,
    /// Subagents left out at start, with why.
    pub unavailable: Vec<String>,
    pub notes: Vec<String>,
    /// Limits of the session that no subagent model carries (run.rs settles them on the driver's model
    /// and account after a session counted as completed).
    #[serde(default)]
    pub session_limits: Vec<SubLimit>,
    /// Subagents started more often than their `max_calls` (the budget hook should have refused it):
    /// `(name, starts, max_calls)`.
    #[serde(default)]
    pub budget_breaches: Vec<(String, u32, u32)>,
}

impl SoloReport {
    /// Every model the session ran besides the driver: a subagent that started or used tokens.
    pub fn used_models(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for s in &self.subagents {
            if (s.calls > 0 || s.usage.total_tokens() > 0 || s.assumed) && !out.contains(&s.model) {
                out.push(s.model.clone());
            }
        }
        out
    }
}

/// Read the report a solo session left in `run_dir`. `None` when there is none (not a solo session).
pub fn read_report(run_dir: &Path) -> Option<SoloReport> {
    let text = fs::read_to_string(run_dir.join(REPORT_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The driver runner of a lane with subagents.
pub struct SoloRunner {
    pub inner: Box<dyn SessionRunner>,
    pub kind: DriverKind,
    pub driver_model: String,
    pub subs: Vec<SoloSub>,
    /// One runner per delegate subagent, in the order of `subs` (each subagent's own model, adapter,
    /// jail and account): every entry of `subs` for an OpenCode driver; for a Claude driver, the
    /// entries with `delegate` set (D-150), none when all its subagents are Claude models.
    pub delegates: Vec<Box<dyn SessionRunner>>,
    /// The lane's `driver_prompt` text (`{subagents}` is filled), empty when the lane names none.
    pub driver_prompt: String,
    pub availability: Availability,
    /// The `kads` binary the OpenCode session starts as its delegate MCP server.
    pub kads_bin: PathBuf,
    /// The provider's `OPENCODE_CONFIG_CONTENT`, which the delegate MCP server is added to.
    pub opencode_config: Option<String>,
    /// The driver model's `cost_cap_usd`: a Claude session gets it as `--max-budget-usd`, so the CLI
    /// itself stops a session (subagents included) at that spend.
    pub cost_cap_usd: Option<f64>,
    /// The driver provider's `quiet_s` (OpenCode drivers): a delegate call that could keep the silent
    /// driver past it is refused. 0: no check. A request whose caps set `quiet_s` (a supervise step's
    /// heartbeat) uses that instead.
    pub driver_quiet_s: u64,
    /// D-158: every session gets the subagents (a supervise step's driver), not only a fix session's
    /// implementation run.
    pub all_sessions: bool,
    /// D-174: the lane serves only review roles. A review session (`role = review`, purpose
    /// [`REVIEW`]) of a Claude driver gets the Claude subagents, read-only ([`SoloSub::for_review`]);
    /// delegates are never offered in it.
    pub review_sessions: bool,
}

impl SessionRunner for SoloRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        // A report is only ever about the session that wrote it.
        let _ = fs::remove_file(req.run_dir.join(REPORT_FILE));
        // D-174: a review session of a review lane's Claude driver gets its Claude subagents, read-only.
        let review = self.review_sessions && self.kind == DriverKind::Claude && req.role == LaneRole::Review && req.purpose == REVIEW;
        // Subagents only in a fix session's implementation run: a diagnostic or read-only session on a
        // solo lane runs the driver alone, with its own tools and write mode (D-127).
        if !self.all_sessions && !review && (!req.write || req.purpose != IMPLEMENTATION) {
            return self.inner.run(req, cancel);
        }
        let mut unavailable: Vec<(usize, String)> = Vec::new();
        // This session's subagents: an OpenCode delegate whose account is unavailable moves to the first
        // failover account that is available (D-145), for this session only.
        let mut subs = self.subs.clone();
        let mut notes = Vec::new();
        for (i, s) in subs.iter_mut().enumerate() {
            if review {
                if self.is_delegate(s) {
                    // Config refuses a delegate on a review lane; never offer one if it got here anyway.
                    unavailable.push((i, "no delegates in a review session (D-174)".to_string()));
                    continue;
                }
                s.for_review();
            }
            let delegate = self.is_delegate(s);
            let account = if delegate { s.account.as_ref().map(|a| a.name.clone()) } else { req.account.as_ref().map(|a| a.name.clone()) };
            let Some(why) = (self.availability)(&s.model, account.as_deref()) else {
                continue;
            };
            let mut refused = Vec::new();
            let mut moved = None;
            if delegate {
                for fo in &s.failover {
                    match (self.availability)(&s.model, Some(fo.name.as_str())) {
                        None => {
                            moved = Some(fo.clone());
                            break;
                        }
                        Some(no) => refused.push(format!("failover {}: {no}", fo.name)),
                    }
                }
            }
            match moved {
                Some(fo) => {
                    notes.push(format!(
                        "{}: {} unavailable ({why}); runs on failover account {} this session",
                        s.name,
                        account.as_deref().unwrap_or("its account"),
                        fo.name
                    ));
                    s.account = Some(fo);
                }
                None if refused.is_empty() => unavailable.push((i, why)),
                None => unavailable.push((i, format!("{why}; {}", refused.join("; ")))),
            }
        }
        fs::create_dir_all(&req.run_dir).map_err(|e| AdapterError::Other(format!("run dir {}: {e}", req.run_dir.display())))?;
        match self.kind {
            DriverKind::Claude => self.run_claude(req, cancel, &unavailable, &subs, notes),
            DriverKind::Opencode | DriverKind::Codex => self.run_opencode(req, cancel, &unavailable, &subs, notes),
        }
    }

    fn name(&self) -> String {
        self.inner.name()
    }
}

impl SoloRunner {
    /// Whether `s` runs through the delegate broker: every subagent of an OpenCode driver, and a
    /// Claude driver's non-Anthropic subagent (D-150).
    pub fn is_delegate(&self, s: &SoloSub) -> bool {
        matches!(self.kind, DriverKind::Opencode | DriverKind::Codex) || s.delegate
    }

    /// Binds the delegate socket in the run directory. `None` (with a note) when it cannot be bound.
    fn bind_delegate_socket(req: &SessionRequest, notes: &mut Vec<String>) -> (PathBuf, Option<UnixListener>) {
        let socket = req.run_dir.join("delegate.sock");
        let _ = fs::remove_file(&socket);
        // D-155: a run directory deeper than sun_path binds through its open directory (a train-sol
        // session's `.../children/NN-session/delegate.sock` is 124 bytes).
        let listener = match kads_core::unix_socket::bind(&socket) {
            Ok(l) => Some(l),
            Err(e) => {
                notes.push(format!("delegate socket {}: {e}: no delegates this session", socket.display()));
                None
            }
        };
        (socket, listener)
    }

    /// Runs the driver's session (`run`) with a broker serving `listener` for `dsubs` (each with its
    /// runner in `runners`, the same order; `gone` are indices into `dsubs` that may not run). The
    /// broker stops, and a delegate still running is cancelled, however the session ends.
    #[allow(clippy::too_many_arguments)]
    fn with_broker(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
        dsubs: &[SoloSub],
        runners: &[Box<dyn SessionRunner>],
        gone: &[(usize, String)],
        listener: Option<&UnixListener>,
        socket: &Path,
        run: impl FnOnce() -> Result<SessionResult, AdapterError>,
    ) -> (Result<SessionResult, AdapterError>, BrokerState) {
        let broker = Broker {
            subs: dsubs,
            runners,
            req,
            dir: req.run_dir.join("delegate"),
            state: Mutex::new(BrokerState::new(dsubs.len(), gone)),
            busy: AtomicBool::new(false),
            cancel: CancelToken::default(),
            quiet_s: if req.caps.heartbeat_s > 0 { req.caps.heartbeat_s } else { self.driver_quiet_s },
            log: req.run_dir.join("session.log"),
        };
        let stop = AtomicBool::new(false);
        let ran = std::thread::scope(|scope| {
            // Whatever way the driver's run ends (a return or a panic), the broker stops and a delegate
            // still running is cancelled: nobody is left to read its answer.
            let _guard = StopGuard { stop: &stop, cancel: &broker.cancel };
            if let Some(l) = listener {
                scope.spawn(|| broker.serve(l, &stop, cancel));
            }
            run()
        });
        let _ = fs::remove_file(socket);
        (ran, broker.state.into_inner().unwrap_or_else(|e| e.into_inner()))
    }

    /// The prompt section appended to the brief: the lane's driver prompt with `{subagents}` filled,
    /// or only the list when the lane names no prompt.
    fn prompt_section(&self, subs: &[SoloSub], unavailable: &[(usize, String)]) -> String {
        let mut lines = Vec::new();
        for (i, s) in subs.iter().enumerate() {
            if let Some((_, why)) = unavailable.iter().find(|(j, _)| *j == i) {
                lines.push(format!("- `{}` ({}): unavailable this session ({why}); do that work yourself.", s.name, s.model));
                continue;
            }
            lines.push(match (self.kind, self.is_delegate(s)) {
                (DriverKind::Claude, false) => format!(
                    "- `{}`: {} at {} effort, at most {} starts this session. {} Start it with the Agent tool, subagent_type \"{}\".",
                    s.name,
                    s.model,
                    s.effort_text(),
                    s.max_calls,
                    s.describe(),
                    s.name
                ),
                (DriverKind::Claude, true) => format!(
                    "- tool `{}`: {} at {} effort, at most {} calls this session, one call at a time. {} \
                     It is a separate session in this worktree, not an Agent-tool subagent: give it the whole task in `task`.",
                    s.claude_tool_name(),
                    s.model,
                    s.effort_text(),
                    s.max_calls,
                    s.describe()
                ),
                (DriverKind::Opencode | DriverKind::Codex, _) => format!(
                    "- tool `{}`: {} at {} effort, at most {} calls this session. {}",
                    s.tool_name(),
                    s.model,
                    s.effort_text(),
                    s.max_calls,
                    s.describe()
                ),
            });
        }
        let list = lines.join("\n");
        if self.driver_prompt.trim().is_empty() {
            format!("\n\n## Subagents\n\n{list}\n")
        } else if self.driver_prompt.contains("{subagents}") {
            format!("\n\n{}\n", self.driver_prompt.trim_end().replace("{subagents}", &list))
        } else {
            format!("\n\n{}\n\n{list}\n", self.driver_prompt.trim_end())
        }
    }

    fn run_claude(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
        unavailable: &[(usize, String)],
        subs: &[SoloSub],
        mut notes: Vec<String>,
    ) -> Result<SessionResult, AdapterError> {
        // Native Claude Code subagents (the Agent tool) and delegates (the broker, D-150).
        let available: Vec<&SoloSub> = subs
            .iter()
            .enumerate()
            .filter(|(i, s)| !s.delegate && !unavailable.iter().any(|(j, _)| j == i))
            .map(|(_, s)| s)
            .collect();
        let delegate_idx: Vec<usize> = (0..subs.len()).filter(|i| subs[*i].delegate).collect();
        let dsubs: Vec<SoloSub> = delegate_idx.iter().map(|i| subs[*i].clone()).collect();
        let mut gone_all: Vec<(usize, String)> = unavailable.to_vec();
        let mut dgone: Vec<(usize, String)> = Vec::new();
        for (d, i) in delegate_idx.iter().enumerate() {
            if let Some((_, why)) = unavailable.iter().find(|(j, _)| j == i) {
                dgone.push((d, why.clone()));
            }
        }
        let live_delegates = dsubs.len() > dgone.len();
        let (socket, listener) = if live_delegates {
            if self.delegates.len() != dsubs.len() {
                notes.push(format!("{} delegate runners for {} delegate subagents: no delegates this session", self.delegates.len(), dsubs.len()));
                (req.run_dir.join("delegate.sock"), None)
            } else {
                Self::bind_delegate_socket(req, &mut notes)
            }
        } else {
            (req.run_dir.join("delegate.sock"), None)
        };
        if live_delegates && listener.is_none() {
            for (d, i) in delegate_idx.iter().enumerate() {
                if !dgone.iter().any(|(j, _)| *j == d) {
                    dgone.push((d, "the delegate tool could not start".to_string()));
                    gone_all.push((*i, "the delegate tool could not start".to_string()));
                }
            }
        }
        let mut shaped = req.clone();
        shaped.prompt.push_str(&self.prompt_section(subs, &gone_all));
        if listener.is_some() {
            let io = |path: &Path, e: std::io::Error| AdapterError::Other(format!("{}: {e}", path.display()));
            let timeout_ms = dsubs.iter().map(|s| s.timeout_s).max().unwrap_or(1800).saturating_add(120).saturating_mul(1000);
            let file = req.run_dir.join(DELEGATE_MCP_FILE);
            let doc = claude_delegate_mcp_json(&self.kads_bin, &socket, timeout_ms);
            fs::write(&file, serde_json::to_string_pretty(&doc).unwrap_or_default()).map_err(|e| io(&file, e))?;
            let live: Vec<&SoloSub> = dsubs.iter().enumerate().filter(|(d, _)| !dgone.iter().any(|(j, _)| j == d)).map(|(_, s)| s).collect();
            shaped.extra_args.extend(claude_delegate_args(&file, &live));
            // The jail mounts KADS_BIN read-only: the relay runs inside it.
            shaped.env.insert("KADS_BIN".to_string(), self.kads_bin.display().to_string());
        }
        if !available.is_empty() {
            let io = |path: &Path, e: std::io::Error| AdapterError::Other(format!("{}: {e}", path.display()));
            let agents = req.run_dir.join("agents.json");
            fs::write(&agents, serde_json::to_string_pretty(&claude_agents_json(&available)).unwrap_or_default()).map_err(|e| io(&agents, e))?;
            let budget = req.run_dir.join(BUDGET_FILE);
            let _ = fs::remove_file(&budget);
            let settings = req.run_dir.join(SETTINGS_FILE);
            let doc = claude_settings_json(&self.kads_bin, &budget, &available);
            fs::write(&settings, serde_json::to_string_pretty(&doc).unwrap_or_default()).map_err(|e| io(&settings, e))?;
            // A request that names no tools keeps the set the adapter would give it (write or read), plus Agent.
            let base = if req.write { LEAN_WRITE_TOOLS } else { LEAN_READ_TOOLS };
            let mut tools = shaped.tools.clone().unwrap_or_else(|| base.iter().map(|s| s.to_string()).collect());
            if !tools.iter().any(|t| t == "Agent" || t == "Task") {
                tools.push("Agent".to_string());
            }
            shaped.tools = Some(tools);
            shaped.extra_args.extend(claude_extra_args(&agents, &settings, self.cost_cap_usd));
            // The budget hook runs `kads agent-budget` inside the session's jail.
            shaped.env.insert("KADS_BIN".to_string(), self.kads_bin.display().to_string());
        }
        let (ran, st) = self.with_broker(req, cancel, &dsubs, &self.delegates, &dgone, listener.as_ref(), &socket, || self.inner.run(&shaped, cancel));
        let mut result = ran?;
        let log = fs::read_to_string(&result.log_path).unwrap_or_default();
        let scan = scan_claude_log(&log, &self.subs, &self.driver_model, Utc::now());
        let account = req.account.as_ref().map(|a| a.name.clone());
        let mut report = SoloReport {
            driver: self.driver_model.clone(),
            unavailable: unavailable.iter().map(|(i, why)| format!("{}: {why}", subs[*i].name)).collect(),
            unexpected_agents: scan.unexpected.iter().cloned().collect(),
            notes,
            ..SoloReport::default()
        };
        // Per-model usage: the final result's `modelUsage`; without one (a stalled or killed session),
        // the subagents' own messages summed from the stream, and the driver keeps the rest.
        let final_usage = !scan.model_usage.is_empty();
        let sub_usage: BTreeMap<String, Usage> = if final_usage {
            scan.model_usage.iter().filter(|(m, _)| **m != self.driver_model).map(|(m, u)| (m.clone(), u.clone())).collect()
        } else {
            scan.stream_usage.clone()
        };
        let driver_usage = match scan.model_usage.get(&self.driver_model) {
            Some(u) => Usage { requests: result.usage.requests, peak_ctx: result.usage.peak_ctx, ..u.clone() },
            None => {
                let mut u = result.usage.clone();
                for s in sub_usage.values() {
                    subtract_usage(&mut u, s);
                }
                u
            }
        };
        let name_of = |model: &str| self.subs.iter().find(|s| s.model == model && !s.delegate).map_or_else(|| "(unlisted)".to_string(), |s| s.name.clone());
        for (model, usage) in &sub_usage {
            let name = name_of(model);
            let calls = scan.starts.get(&name).copied().unwrap_or(0);
            report.subagents.push(SubUse { name, model: model.clone(), account: account.clone(), calls, usage: usage.clone(), ..SubUse::default() });
        }
        // Every configured subagent that started counts, tokens seen or not.
        for (name, n) in &scan.starts {
            if let Some(sub) = self.subs.iter().find(|s| &s.name == name && !s.delegate) {
                if !report.subagents.iter().any(|u| u.model == sub.model) {
                    report.subagents.push(SubUse { name: name.clone(), model: sub.model.clone(), account: account.clone(), calls: *n, ..SubUse::default() });
                }
            }
        }
        // No final result: nothing proves which subagents ran, so every one offered counts (D-107).
        if scan.final_ok.is_none() {
            for sub in &available {
                if !report.subagents.iter().any(|u| u.model == sub.model) {
                    report.subagents.push(SubUse { name: sub.name.clone(), model: sub.model.clone(), account: account.clone(), assumed: true, ..SubUse::default() });
                }
            }
            report.notes.push("the session ended with no final result: subagent usage is read from the stream".to_string());
        }
        // Limits, each on the model of the subagent that was running when it came (never on another).
        for (model, limit) in &scan.limits {
            match report.subagents.iter_mut().find(|s| &s.model == model) {
                Some(s) => s.limit = Some(limit.clone()),
                None => report.subagents.push(SubUse { name: name_of(model), model: model.clone(), account: account.clone(), limit: Some(limit.clone()), ..SubUse::default() }),
            }
        }
        // The adapter turned a rejected rate-limit event into a session limit, but it came while a
        // subagent ran and the driver finished on its own: the session counts. The limit itself stays
        // on record (on the running subagents' models, with its window), and run.rs settles it as any
        // session limit (`record_session_limit`): the account is blocked unless its fresh samples show
        // the limit is the model's, so no next session is sent onto an exhausted account.
        if let Outcome::Limit { reason, .. } = &result.outcome {
            if scan.final_ok == Some(true) && scan.limit_during_subagent {
                report.notes.push(format!("a subagent hit a limit ({reason}); the driver finished on its own"));
                report.session_limits = scan.session_limits.clone();
                result.outcome = Outcome::Completed { rc: 0 };
            }
        }
        // The budget hook runs inside the driver's jail, next to files the driver can write: check the
        // starts the stream shows against each budget too.
        for sub in &available {
            let starts = scan.starts.get(&sub.name).copied().unwrap_or(0);
            if starts > sub.max_calls {
                report.budget_breaches.push((sub.name.clone(), starts, sub.max_calls));
            }
        }
        // Delegates (D-150): the broker knows exactly what each ran, on which account; their usage is
        // not in the driver's stream, so the driver's share is unchanged.
        push_delegate_uses(&mut report, &dsubs, &st);
        result.usage = driver_usage.clone();
        report.driver_usage = driver_usage;
        write_report(&req.run_dir, &report);
        Ok(result)
    }

    fn run_opencode(&self, req: &SessionRequest, cancel: &CancelToken, unavailable: &[(usize, String)],
        subs: &[SoloSub],
        mut notes: Vec<String>,
    ) -> Result<SessionResult, AdapterError> {
        let (socket, listener) = Self::bind_delegate_socket(req, &mut notes);
        let mut gone: Vec<(usize, String)> = unavailable.to_vec();
        if listener.is_none() {
            for i in 0..subs.len() {
                if !gone.iter().any(|(j, _)| *j == i) {
                    gone.push((i, "the delegate tool could not start".to_string()));
                }
            }
        }
        let mut shaped = req.clone();
        shaped.prompt.push_str(&self.prompt_section(subs, &gone));
        if listener.is_some() {
            let timeout_s = subs.iter().map(|s| s.timeout_s).max().unwrap_or(1800).saturating_add(120);
            if self.kind == DriverKind::Codex {
                shaped.extra_args.extend(codex_delegate_args(&self.kads_bin, &socket, timeout_s));
            } else {
                let config = opencode_config_with_delegate(self.opencode_config.as_deref(), &self.kads_bin, &socket, timeout_s.saturating_mul(1000));
                shaped.env.insert("OPENCODE_CONFIG_CONTENT".to_string(), config);
            }
            shaped.env.insert("KADS_BIN".to_string(), self.kads_bin.display().to_string());
        }
        let (ran, st) = self.with_broker(req, cancel, subs, &self.delegates, &gone, listener.as_ref(), &socket, || self.inner.run(&shaped, cancel));
        let result = ran?;
        let mut report = SoloReport {
            driver: self.driver_model.clone(),
            driver_usage: result.usage.clone(),
            unavailable: unavailable.iter().map(|(i, why)| format!("{}: {why}", subs[*i].name)).collect(),
            notes,
            ..SoloReport::default()
        };
        push_delegate_uses(&mut report, subs, &st);
        write_report(&req.run_dir, &report);
        Ok(result)
    }
}

/// One `SubUse` per delegate that ran a session or hit a limit.
fn push_delegate_uses(report: &mut SoloReport, subs: &[SoloSub], st: &BrokerState) {
    for (i, s) in subs.iter().enumerate() {
        let calls = st.calls[i];
        if calls == 0 && st.limits[i].is_none() {
            continue;
        }
        report.subagents.push(SubUse {
            name: s.name.clone(),
            model: s.model.clone(),
            account: s.account.as_ref().map(|a| a.name.clone()),
            calls,
            usage: st.usage[i].clone(),
            limit: st.limits[i].clone(),
            assumed: false,
        });
    }
}

/// The `--mcp-config` document of a Claude driver with delegates (D-150): one stdio server,
/// `kads_delegate`, that runs `kads delegate-relay --socket <socket>`. `timeout` (ms) is the per-call
/// limit (claude 2.1.331's server schema: "Per-server tool-call timeout in milliseconds. Overrides the
/// MCP_TOOL_TIMEOUT environment variable"); `alwaysLoad` keeps the tools in the prompt instead of
/// behind tool search, which a lean session's built-in tool list may not include.
pub fn claude_delegate_mcp_json(kads_bin: &Path, socket: &Path, timeout_ms: u64) -> Value {
    json!({
        "mcpServers": {
            DELEGATE_SERVER: {
                "type": "stdio",
                "command": kads_bin.display().to_string(),
                "args": ["delegate-relay", "--socket", socket.display().to_string()],
                "timeout": timeout_ms,
                "alwaysLoad": true,
            }
        }
    })
}

/// The arguments a Claude driver with delegates adds (D-150): the relay's MCP config, and its tools
/// in the allowed list. Each is one `=` argument, so the variadic flags eat nothing after them; a
/// provider command that already has `--mcp-config` keeps its servers (claude merges every
/// `--mcp-config`, `--strict-mcp-config` included).
pub fn claude_delegate_args(mcp_file: &Path, live: &[&SoloSub]) -> Vec<String> {
    let mut out = vec![format!("--mcp-config={}", mcp_file.display())];
    let names: Vec<String> = live.iter().map(|s| s.claude_tool_name()).collect();
    if !names.is_empty() {
        out.push(format!("--allowedTools={}", names.join(",")));
    }
    out
}

fn write_report(run_dir: &Path, report: &SoloReport) {
    if let Ok(text) = serde_json::to_string_pretty(report) {
        let _ = fs::write(run_dir.join(REPORT_FILE), text);
    }
}

/// The `--agents` document for Claude Code: one agent per available subagent.
pub fn claude_agents_json(subs: &[&SoloSub]) -> Value {
    let mut out = serde_json::Map::new();
    for s in subs {
        let mut prompt = s.prompt.trim().to_string();
        if prompt.is_empty() {
            prompt = "You are a subagent of a fix session. Do exactly the task you are given, in the working tree, \
                      and report what you changed and what you checked."
                .to_string();
        }
        let mut agent = json!({
            "description": s.describe(),
            "prompt": prompt,
            "model": s.model,
            "tools": s.tools(),
        });
        if let Some(e) = s.effort {
            agent["effort"] = json!(e.to_string());
        }
        out.insert(s.name.clone(), agent);
    }
    Value::Object(out)
}

/// The arguments a Claude solo session adds: its agents file, the deny rules for every built-in
/// agent type (one `=` argument, so the variadic flag eats nothing after it), its settings file (the
/// Agent budget hook), no setting files of the worktree or the login (`--setting-sources ""`: no
/// `.claude/settings.local.json` hooks), and the driver model's cost cap as `--max-budget-usd`.
pub fn claude_extra_args(agents_file: &Path, settings_file: &Path, cost_cap_usd: Option<f64>) -> Vec<String> {
    let deny: Vec<String> = BUILTIN_AGENTS.iter().map(|a| format!("Agent({a})")).collect();
    let mut out = vec![
        "--agents".to_string(),
        agents_file.display().to_string(),
        format!("--disallowedTools={}", deny.join(",")),
        "--settings".to_string(),
        settings_file.display().to_string(),
        "--setting-sources".to_string(),
        String::new(),
    ];
    if let Some(cap) = cost_cap_usd.filter(|c| *c > 0.0) {
        out.extend(["--max-budget-usd".to_string(), format!("{cap}")]);
    }
    out
}

/// The `--settings` document of a Claude solo session: a PreToolUse hook on the Agent tool that runs
/// `kads agent-budget` (it refuses an agent type that is not a configured subagent, and a start past
/// the subagent's `max_calls`), and the switches that keep the session lean: no CLAUDE.md files and no
/// auto memory (checked on claude 2.1.330: a CLAUDE.md instruction was not followed with them).
pub fn claude_settings_json(kads_bin: &Path, budget_file: &Path, subs: &[&SoloSub]) -> Value {
    let mut command = vec![shell_quote(&kads_bin.display().to_string()), "agent-budget".to_string(), "--state".to_string(), shell_quote(&budget_file.display().to_string())];
    for s in subs {
        command.push("--limit".to_string());
        command.push(shell_quote(&format!("{}={}", s.name, s.max_calls)));
    }
    json!({
        "hooks": {
            // `|| exit 2`: a hook that cannot run (binary missing, crash) refuses the start too.
            "PreToolUse": [{"matcher": "Agent|Task", "hooks": [{"type": "command", "command": format!("{} || exit 2", command.join(" "))}]}]
        },
        "env": {"CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1", "CLAUDE_CODE_DISABLE_CLAUDE_MDS": "1"},
        "autoMemoryEnabled": false
    })
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=+:,@".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// `kads agent-budget` (the Agent hook of a Claude solo session): read the hook's JSON from `input`,
/// count the start in `state` (locked, so parallel starts count right) and refuse it with a message for
/// the driver when the agent type is not one of `limits` or its budget is spent. `Ok` lets it run.
pub fn agent_budget(state: &Path, limits: &[(String, u32)], input: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    let kind = v.pointer("/tool_input/subagent_type").and_then(Value::as_str).unwrap_or("general-purpose").to_string();
    let Some((_, max)) = limits.iter().find(|(n, _)| *n == kind) else {
        let names: Vec<&str> = limits.iter().map(|(n, _)| n.as_str()).collect();
        return Err(format!("agent type '{kind}' is not allowed in this session; the subagents are: {}", names.join(", ")));
    };
    let file = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(state).map_err(|e| format!("agent budget {}: {e}", state.display()))?;
    use std::os::unix::io::AsRawFd;
    // SAFETY: flock on a file descriptor this function owns; released when `file` is dropped.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if locked != 0 {
        return Err(format!("agent budget {}: cannot lock: {}", state.display(), std::io::Error::last_os_error()));
    }
    let mut counts: BTreeMap<String, u32> = fs::read_to_string(state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let used = counts.get(&kind).copied().unwrap_or(0);
    if used >= *max {
        return Err(format!("subagent '{kind}' budget spent ({used} of {max} starts this session): do the work yourself"));
    }
    counts.insert(kind, used + 1);
    fs::write(state, serde_json::to_string(&counts).unwrap_or_default()).map_err(|e| format!("agent budget {}: {e}", state.display()))?;
    Ok(())
}

/// The OpenCode config of a session with delegates: the provider's config (`OPENCODE_CONFIG_CONTENT`)
/// with a local MCP server `kads_delegate` that runs `kads delegate-relay --socket <socket>`.
pub fn opencode_config_with_delegate(base: Option<&str>, kads_bin: &Path, socket: &Path, timeout_ms: u64) -> String {
    let mut config: Value = base.and_then(|b| serde_json::from_str(b).ok()).unwrap_or_else(|| json!({}));
    if !config.is_object() {
        config = json!({});
    }
    let server = json!({
        "type": "local",
        "command": [kads_bin.display().to_string(), "delegate-relay", "--socket", socket.display().to_string()],
        "enabled": true,
        "timeout": timeout_ms,
    });
    if !config.get("mcp").is_some_and(Value::is_object) {
        config["mcp"] = json!({});
    }
    config["mcp"]["kads_delegate"] = server;
    config.to_string()
}

/// The `-c` overrides that give a Codex driver the delegate relay (D-158): a stdio server
/// `kads_delegate` running `kads delegate-relay --socket <socket>`, with `tool_timeout_sec` (Codex
/// waits 60 s for a tool call by default) and `startup_timeout_sec`. Values are TOML (JSON strings
/// are TOML basic strings).
pub fn codex_delegate_args(kads_bin: &Path, socket: &Path, timeout_s: u64) -> Vec<String> {
    let q = |s: String| Value::String(s).to_string();
    let server = format!("mcp_servers.{DELEGATE_SERVER}");
    vec![
        "-c".to_string(),
        format!("{server}.command={}", q(kads_bin.display().to_string())),
        "-c".to_string(),
        format!("{server}.args=[{}, {}, {}]", q("delegate-relay".into()), q("--socket".into()), q(socket.display().to_string())),
        "-c".to_string(),
        format!("{server}.tool_timeout_sec={timeout_s}"),
        "-c".to_string(),
        format!("{server}.startup_timeout_sec=30"),
    ]
}

/// What the stream log of a Claude solo session says about its subagents.
#[derive(Debug, Default, PartialEq)]
pub struct ClaudeScan {
    /// `modelUsage` of the last `result` event, per model.
    pub model_usage: BTreeMap<String, Usage>,
    /// Whether the last `result` event reported success.
    pub final_ok: Option<bool>,
    /// Subagent starts per agent name.
    pub starts: BTreeMap<String, u32>,
    /// Agent types started that are not configured subagents.
    pub unexpected: BTreeSet<String>,
    /// Limits that a subagent hit, per model.
    pub limits: BTreeMap<String, SubLimit>,
    /// A rejected rate-limit event arrived while a subagent was running.
    pub limit_during_subagent: bool,
    /// The subagents' own messages summed per model (deduplicated by message id): the split when the
    /// session ended with no final `result`.
    pub stream_usage: BTreeMap<String, Usage>,
    /// Rejected limits that came while subagents ran but name no configured subagent model.
    pub session_limits: Vec<SubLimit>,
}

/// Read a Claude stream log (one JSON event per line; other lines are skipped).
pub fn scan_claude_log(log: &str, subs: &[SoloSub], driver_model: &str, now: DateTime<Utc>) -> ClaudeScan {
    let mut scan = ClaudeScan::default();
    // tool_use id of a running subagent -> its agent name.
    let mut running: BTreeMap<String, String> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let model_of = |name: &str| subs.iter().find(|s| s.name == name).map(|s| s.model.clone());
    for line in log.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") if v.get("parent_tool_use_id").is_none_or(Value::is_null) => {
                // The driver's own tool calls: which agent types it starts.
                for block in v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                    if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    if !matches!(block.get("name").and_then(Value::as_str), Some("Agent" | "Task")) {
                        continue;
                    }
                    let kind = block.pointer("/input/subagent_type").and_then(Value::as_str).unwrap_or("general-purpose");
                    if model_of(kind).is_none() {
                        scan.unexpected.insert(kind.to_string());
                    }
                }
            }
            Some("assistant") => {
                // A subagent's message: an API error it got (a limit) carries the words.
                let parent = v.get("parent_tool_use_id").and_then(Value::as_str).unwrap_or("");
                let model = v.pointer("/message/model").and_then(Value::as_str).unwrap_or("");
                let id = v.pointer("/message/id").and_then(Value::as_str).unwrap_or("");
                if !model.is_empty() && model != "<synthetic>" && (id.is_empty() || seen.insert(id.to_string())) {
                    let u = v.pointer("/message/usage");
                    let n = |k: &str| u.and_then(|u| u.get(k)).and_then(Value::as_u64).unwrap_or(0);
                    let total = scan.stream_usage.entry(model.to_string()).or_default();
                    total.requests += 1;
                    total.input += n("input_tokens");
                    total.output += n("output_tokens");
                    total.cache_read += n("cache_read_input_tokens");
                    total.cache_write += n("cache_creation_input_tokens");
                }
                let text = message_text(&v);
                let api_error = v.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
                    || v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
                    || v.get("error").is_some_and(|e| !e.is_null());
                if api_error {
                    let agent = running.get(parent).cloned().or_else(|| v.get("subagent_type").and_then(Value::as_str).map(str::to_string));
                    if let Some(model) = agent.as_deref().and_then(model_of) {
                        note_limit(&mut scan, &model, &text, None, now);
                    }
                }
            }
            Some("system") => match v.get("subtype").and_then(Value::as_str) {
                Some("task_started") => {
                    let id = v.get("tool_use_id").and_then(Value::as_str).unwrap_or("").to_string();
                    let kind = v.get("subagent_type").and_then(Value::as_str).unwrap_or("").to_string();
                    if !kind.is_empty() {
                        *scan.starts.entry(kind.clone()).or_insert(0) += 1;
                        running.insert(id, kind);
                    }
                }
                Some("task_notification") => {
                    let id = v.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                    let agent = running.remove(id);
                    let status = v.get("status").and_then(Value::as_str).unwrap_or("");
                    if status != "completed" {
                        let text = v.get("summary").and_then(Value::as_str).unwrap_or("").to_string();
                        if let Some(model) = agent.as_deref().and_then(model_of) {
                            note_limit(&mut scan, &model, &text, None, now);
                        }
                    }
                }
                _ => {}
            },
            Some("rate_limit_event") => {
                let info = v.get("rate_limit_info");
                if info.and_then(|i| i.get("status")).and_then(Value::as_str) == Some("rejected") && !running.is_empty() {
                    scan.limit_during_subagent = true;
                    let until = info
                        .and_then(|i| i.get("resetsAt"))
                        .and_then(|r| r.as_i64().or_else(|| r.as_f64().map(|f| f as i64)))
                        .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
                    let kind = info.and_then(|i| i.get("rateLimitType")).and_then(Value::as_str).unwrap_or("unknown");
                    let models: Vec<String> = running.values().filter_map(|n| model_of(n)).filter(|m| m != driver_model).collect();
                    let limit = SubLimit {
                        reason: format!("usage limit rejected ({kind}) while the subagent ran"),
                        until,
                        window: limit_window(kind),
                        transient: false,
                    };
                    if models.is_empty() {
                        // No configured subagent model to put it on: it is the session's (its driver's).
                        scan.session_limits.push(limit.clone());
                    }
                    for model in models {
                        scan.limits.entry(model).or_insert(limit.clone());
                    }
                }
            }
            Some("result") => {
                // The CLI sometimes ends with a second, empty result (zero turns, no text, is_error
                // false) after the real one. It says nothing about how the session went: when the real
                // result was an error (a 5-hour limit), it must not turn that into a finish, or the
                // limit became a counted session that "ended without committing" (audit 2026-11-28,
                // new-p16-104.r1/session.log:213-214).
                let empty_wrap_up = v.get("num_turns").and_then(Value::as_u64) == Some(0)
                    && v.get("result").and_then(Value::as_str).unwrap_or("").is_empty();
                if !(empty_wrap_up && scan.final_ok.is_some()) {
                    scan.final_ok = Some(!v.get("is_error").and_then(Value::as_bool).unwrap_or(false));
                }
                if let Some(mu) = v.get("modelUsage").and_then(Value::as_object) {
                    scan.model_usage = mu.iter().map(|(m, u)| (m.clone(), usage_of(u))).collect();
                }
            }
            _ => {}
        }
    }
    scan
}

/// The window of a Claude `rateLimitType`: `five_hour` and `seven_day`, and their model-specific forms
/// (`seven_day_sonnet`, `seven_day_opus`, ...) as the same window, so `record_session_limit` checks the
/// account's samples of that window and rests only the model when they rule the account out. An
/// unknown type has no window; its reason still reads as a usage limit (a plan limit).
pub fn limit_window(kind: &str) -> Option<WindowKind> {
    if kind.starts_with("seven_day") {
        Some(WindowKind::SevenDay)
    } else if kind.starts_with("five_hour") {
        Some(WindowKind::FiveHour)
    } else {
        serde_json::from_value::<WindowKind>(json!(kind)).ok()
    }
}

/// Record a subagent limit when `text` reads as one.
fn note_limit(scan: &mut ClaudeScan, model: &str, text: &str, until: Option<DateTime<Utc>>, now: DateTime<Utc>) {
    // A plan limit rests the model until its reset; a rate limit or an overload is a transient
    // (backoff, D-111). Other failures are not limits.
    let Some(kind) = limit_text::classify(text) else { return };
    scan.limits.entry(model.to_string()).or_insert(SubLimit {
        reason: text.chars().take(200).collect(),
        until: until.or_else(|| limit_text::reset_of(text, now)),
        window: limit_text::window_of(text),
        transient: kind != LimitKind::Plan,
    });
}

fn message_text(v: &Value) -> String {
    v.pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One `modelUsage` entry of a Claude result event.
fn usage_of(u: &Value) -> Usage {
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    Usage {
        requests: 0,
        input: n("inputTokens"),
        output: n("outputTokens"),
        cache_read: n("cacheReadInputTokens"),
        cache_write: n("cacheCreationInputTokens"),
        peak_ctx: 0,
        cost_usd: u.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0),
    }
}

/// What the delegate broker keeps across calls.
struct BrokerState {
    n: u32,
    calls: Vec<u32>,
    usage: Vec<Usage>,
    limits: Vec<Option<SubLimit>>,
    /// Why a subagent may not run now (a limit it hit, or unavailable at start).
    blocked: Vec<Option<String>>,
}

impl BrokerState {
    fn new(n: usize, gone: &[(usize, String)]) -> Self {
        let mut blocked = vec![None; n];
        for (i, why) in gone {
            blocked[*i] = Some(why.clone());
        }
        BrokerState { n: 0, calls: vec![0; n], usage: vec![Usage::default(); n], limits: vec![None; n], blocked }
    }
}

/// Sets the broker's stop flag and cancels its delegate when dropped.
struct StopGuard<'a> {
    stop: &'a AtomicBool,
    cancel: &'a CancelToken,
}

impl Drop for StopGuard<'_> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }
}

/// Seconds a delegate call must leave before its driver's quiet watchdog (as config check, D-124).
const QUIET_MARGIN_S: u64 = 180;

/// Seconds the broker waits for a relay's request line before it drops the connection.
const REQUEST_READ_S: u64 = 10;

/// Runs delegate calls for one OpenCode session, one at a time: a second call while one runs is
/// answered at once (the driver waits or works alone), so nothing runs after the driver gave up on it.
struct Broker<'a> {
    subs: &'a [SoloSub],
    runners: &'a [Box<dyn SessionRunner>],
    req: &'a SessionRequest,
    dir: PathBuf,
    state: Mutex<BrokerState>,
    /// A delegate session is running.
    busy: AtomicBool,
    /// Cancels the running delegate: when the driver's session ends, or when it is cancelled.
    cancel: CancelToken,
    /// The driver provider's `quiet_s` (0: no quiet watchdog), and the driver's session log, whose
    /// last write is the driver's last output.
    quiet_s: u64,
    log: PathBuf,
}

impl Broker<'_> {
    /// Accept relay connections until `stop`: one request line, one reply line per connection, each
    /// connection on its own thread, so a silent or slow one never holds up the loop or the session.
    fn serve(&self, listener: &UnixListener, stop: &AtomicBool, cancel: &CancelToken) {
        if listener.set_nonblocking(true).is_err() {
            return;
        }
        std::thread::scope(|scope| {
            while !stop.load(Ordering::SeqCst) {
                if cancel.is_cancelled() {
                    self.cancel.cancel();
                }
                match listener.accept() {
                    Ok((conn, _)) => {
                        scope.spawn(move || self.answer(conn));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
    }

    fn answer(&self, conn: std::os::unix::net::UnixStream) {
        let _ = conn.set_nonblocking(false);
        let _ = conn.set_read_timeout(Some(Duration::from_secs(REQUEST_READ_S)));
        let mut reader = BufReader::new(&conn);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            return;
        }
        let reply = match serde_json::from_str::<Value>(line.trim()) {
            Ok(msg) => self.handle(&msg, &self.cancel),
            Err(e) => json!({"text": format!("bad request: {e}"), "is_error": true}),
        };
        let mut w = &conn;
        let _ = writeln!(w, "{reply}");
    }

    /// The driver prints nothing while a delegate runs, so its quiet watchdog keeps counting from its
    /// last output: refuse a call that could run past `quiet_s` (a second delegate call chained in
    /// one code-mode step, after the first one used up most of the silence).
    fn too_quiet(&self, sub: &SoloSub) -> Option<String> {
        if self.quiet_s == 0 {
            return None;
        }
        let silent = fs::metadata(&self.log)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map_or(0, |d| d.as_secs());
        let need = silent.saturating_add(sub.timeout_s).saturating_add(QUIET_MARGIN_S);
        (need > self.quiet_s).then(|| {
            format!(
                "{} refused: this session has printed nothing for {silent}s and a call may take {}s, which would pass the {}s quiet limit. \
                 Make one delegate call per step (let the step end first), or do the work yourself.",
                sub.tool_name(),
                sub.timeout_s,
                self.quiet_s
            )
        })
    }

    fn handle(&self, msg: &Value, cancel: &CancelToken) -> Value {
        match msg.get("op").and_then(Value::as_str) {
            Some("list") => json!({"tools": self.subs.iter().map(tool_def).collect::<Vec<_>>()}),
            Some("call") => {
                let name = msg.get("name").and_then(Value::as_str).unwrap_or("");
                let task = msg.pointer("/arguments/task").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let Some(i) = self.subs.iter().position(|s| s.tool_name() == name) else {
                    return json!({"text": format!("unknown tool '{name}'"), "is_error": true});
                };
                if task.is_empty() {
                    return json!({"text": "give the task in `task`: what to change or find, where, and how to check it", "is_error": true});
                }
                if self.busy.swap(true, Ordering::SeqCst) {
                    return json!({
                        "text": "another delegate call is still running; call one at a time (wait for its answer), or do this yourself",
                        "is_error": true
                    });
                }
                let (text, is_error) = self.call(i, &task, cancel);
                self.busy.store(false, Ordering::SeqCst);
                json!({"text": text, "is_error": is_error})
            }
            _ => json!({"text": "unknown op", "is_error": true}),
        }
    }

    /// One delegate call. Never fails the driver: every refusal is an answer it can act on.
    fn call(&self, i: usize, task: &str, cancel: &CancelToken) -> (String, bool) {
        let sub = &self.subs[i];
        let n = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(why) = &st.blocked[i] {
                return (format!("{} unavailable: {why}. Do the work yourself.", sub.model), true);
            }
            if let Some(why) = self.too_quiet(sub) {
                return (why, true);
            }
            if st.calls[i] >= sub.max_calls {
                return (
                    format!("{} call budget spent ({} of {} calls this session). Do the work yourself.", sub.tool_name(), st.calls[i], sub.max_calls),
                    true,
                );
            }
            st.calls[i] += 1;
            st.n += 1;
            st.n
        };
        let dir = self.dir.join(format!("{n:02}-{}", sub.name));
        let _ = fs::create_dir_all(&dir);
        let mut prompt = sub.prompt.trim().to_string();
        if !prompt.is_empty() {
            prompt.push_str("\n\n");
        }
        prompt.push_str("## Task from the driver\n\n");
        prompt.push_str(task);
        prompt.push('\n');
        let _ = fs::write(dir.join("prompt.md"), &prompt);
        let child = SessionRequest {
            unit: self.req.unit.clone(),
            lane: self.req.lane.clone(),
            role: LaneRole::Fix,
            purpose: format!("subagent:{}", sub.name),
            model: sub.model.clone(),
            effort: sub.effort,
            prompt,
            cwd: self.req.cwd.clone(),
            run_dir: dir.clone(),
            write: true,
            resume: None,
            account: sub.account.clone(),
            caps: kads_adapters::Caps::default(),
            // The session's own environment (the build pool's MAKEFLAGS and CMAKE_BUILD_PARALLEL_LEVEL);
            // the delegate's provider adds its own keys and its jail filters the rest. Never the driver's
            // KADS MCP session (D-158): a delegate gets no token, so it cannot act as its driver (a
            // supervisor's train actions).
            env: delegate_env(&self.req.env),
            command: Vec::new(),
            tools: Some(sub.tools()),
            extra_args: Vec::new(),
            sandbox_prefix: Vec::new(),
            env_allow: None,
            duet: None,
        };
        let started = Utc::now();
        let ran = self.runners[i].run(&child, cancel);
        let minutes = (Utc::now() - started).num_milliseconds() as f64 / 60_000.0;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (answer, is_error, outcome, usage, session) = match ran {
            Err(e) => (format!("the {} session could not run ({e}). Do the work yourself.", sub.model), true, "driver-error".to_string(), Usage::default(), None),
            Ok(r) => {
                add_usage(&mut st.usage[i], &r.usage);
                let name = crate::run::state_name(&r.outcome).to_string();
                match &r.outcome {
                    Outcome::Limit { reason, until, window } => {
                        let transient = limit_text::classify(reason).is_some_and(|k| k != LimitKind::Plan) && window.is_none();
                        let when = until.map_or_else(|| "later".to_string(), |u| u.format("%Y-%m-%d %H:%M UTC").to_string());
                        st.limits[i] = Some(SubLimit { reason: reason.clone(), until: *until, window: *window, transient });
                        st.blocked[i] = Some(format!("usage limit, resting until {when}"));
                        (format!("{} unavailable until {when} (usage limit). Do the work yourself.", sub.model), true, name, r.usage.clone(), r.session_id.clone())
                    }
                    Outcome::Transient { reason } => {
                        st.limits[i] = Some(SubLimit { reason: reason.clone(), until: None, window: None, transient: true });
                        st.blocked[i] = Some(format!("provider trouble ({})", clip(reason, 120)));
                        (format!("{} unavailable for now ({}). Do the work yourself.", sub.model, clip(reason, 200)), true, name, r.usage.clone(), r.session_id.clone())
                    }
                    Outcome::Completed { rc: 0 } => {
                        let text = if r.text.trim().is_empty() { "(no final message)".to_string() } else { clip(&r.text, ANSWER_CHARS) };
                        (
                            format!("{text}\n\n[{} finished; {} of {} calls used. Check its changes (git status, git diff) before you build on them.]", sub.tool_name(), st.calls[i], sub.max_calls),
                            false,
                            name,
                            r.usage.clone(),
                            r.session_id.clone(),
                        )
                    }
                    other => (
                        format!(
                            "the {} session ended {} ({}). Check the working tree (git status, git diff) and go on yourself.\n\n{}",
                            sub.model,
                            name,
                            crate::run::detail_of(other),
                            clip(&r.text, 2000)
                        ),
                        true,
                        name,
                        r.usage.clone(),
                        r.session_id.clone(),
                    ),
                }
            }
        };
        drop(st);
        let line = json!({
            "n": n,
            "role": "delegate",
            "name": sub.name,
            "model": sub.model,
            "account": sub.account.as_ref().map(|a| a.name.clone()),
            "outcome": outcome,
            "minutes": (minutes * 100.0).round() / 100.0,
            "usage": usage,
            "session": session,
            "dir": dir.display().to_string(),
            "task_chars": task.chars().count(),
        });
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("calls.jsonl")) {
            let _ = writeln!(f, "{line}");
        }
        (answer, is_error)
    }
}

/// The driver's environment without its KADS MCP session: the token and the files and settings
/// that point a CLI at the driver's MCP server (`kads-adapters/src/mcp_config.rs`).
pub fn delegate_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    const DRIVER_ONLY: &[&str] = &["KADS_SESSION", "KADS_CODEX_MCP_CONFIG", "KADS_MCP_CONFIG", "OPENCODE_CONFIG"];
    env.iter().filter(|(k, _)| !DRIVER_ONLY.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn tool_def(s: &SoloSub) -> Value {
    json!({
        "name": s.tool_name(),
        "description": format!(
            "Hand one bounded, well-specified task to {} ({} effort), which works in this same worktree with \
             {} and answers with what it did. At most {} calls this session. {} \
             Verify what it changed before relying on it.",
            s.model,
            s.effort_text(),
            s.tools().join("/"),
            s.max_calls,
            s.describe()
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "The whole task: what to change or find, the files, and how to check it. The delegate sees nothing else."}
            },
            "required": ["task"]
        }
    })
}

fn subtract_usage(total: &mut Usage, u: &Usage) {
    total.input = total.input.saturating_sub(u.input);
    total.output = total.output.saturating_sub(u.output);
    total.cache_read = total.cache_read.saturating_sub(u.cache_read);
    total.cache_write = total.cache_write.saturating_sub(u.cache_write);
    total.cost_usd = (total.cost_usd - u.cost_usd).max(0.0);
}

fn add_usage(total: &mut Usage, u: &Usage) {
    total.requests = total.requests.saturating_add(u.requests);
    total.input = total.input.saturating_add(u.input);
    total.output = total.output.saturating_add(u.output);
    total.cache_read = total.cache_read.saturating_add(u.cache_read);
    total.cache_write = total.cache_write.saturating_add(u.cache_write);
    total.peak_ctx = total.peak_ctx.max(u.peak_ctx);
    total.cost_usd += u.cost_usd;
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}\n[... clipped at {max} characters]")
}
