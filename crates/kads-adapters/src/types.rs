//! Plain data shared by every adapter: requests, caps, usage, outcomes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kads_core::model::{Effort, LaneRole, WindowKind};
use kads_core::prompt::PromptContext;
use serde::{Deserialize, Serialize};

/// The account a session must run under (one `[[account]]` entry).
#[derive(Clone, Debug, PartialEq)]
pub struct AccountSpec {
    pub name: String,
    pub config_dir: PathBuf,
    pub allow_default_dir: bool,
    pub check_config_dir: bool,
    pub identity_command: Vec<String>,
    pub expect_identity: String,
}

/// Per-session limits. A zero `first_event_s` or `quiet_s` disables that watchdog.
#[derive(Clone, Debug, PartialEq)]
pub struct Caps {
    pub context_cap: Option<u64>,
    pub max_requests: Option<u32>,
    pub cost_cap_usd: Option<f64>,
    pub first_event_s: u64,
    pub quiet_s: u64,
    /// A non-zero exit with no tokens within this many seconds is a refusal.
    pub refuse_window_s: u64,
    /// Longest a session may run, in seconds (the sandbox profile's `limits.wall`). 0 disables it.
    pub wall_s: u64,
    /// The log-content loop detector (D-68). Disabled by default.
    pub loop_guard: kads_core::config::policy::LoopGuardCfg,
    /// A supervise step's heartbeat (D-47), in seconds: when non-zero it is the session's `quiet_s`
    /// whatever its runner's provider sets (D-158). 0: the runner's own `quiet_s`.
    pub heartbeat_s: u64,
}

impl Default for Caps {
    fn default() -> Self {
        Caps {
            context_cap: None,
            max_requests: None,
            cost_cap_usd: None,
            first_event_s: 0,
            quiet_s: 0,
            refuse_window_s: 30,
            wall_s: 0,
            loop_guard: kads_core::config::policy::LoopGuardCfg::default(),
            heartbeat_s: 0,
        }
    }
}

/// What a duet runner needs from its caller beyond the request (D-61): the unit's prompt context, which
/// its duet prompts render against, and the argv prefix its lead turns run under when they bind the
/// worktree read-only. Other runners ignore it.
#[derive(Clone, Debug)]
pub struct DuetInput {
    pub prompt_context: Box<PromptContext>,
    /// The lead's sandbox prefix, when the lead binds the worktree read-only. `None` means the lead
    /// runs under the request's own `sandbox_prefix`.
    pub lead_sandbox_prefix: Option<Vec<String>>,
}

/// Everything one session needs. Built by the dispatcher, consumed by `run`.
#[derive(Clone, Debug)]
pub struct SessionRequest {
    pub unit: String,
    pub lane: String,
    pub role: LaneRole,
    pub purpose: String,
    pub model: String,
    pub effort: Option<Effort>,
    pub prompt: String,
    pub cwd: PathBuf,
    pub run_dir: PathBuf,
    pub write: bool,
    pub resume: Option<String>,
    pub account: Option<AccountSpec>,
    pub caps: Caps,
    pub env: BTreeMap<String, String>,
    pub command: Vec<String>,
    pub tools: Option<Vec<String>>,
    /// Arguments the CLI needs for this session beyond its template, such as the MCP config flags
    /// (`--mcp-config <file>`). Each adapter appends them to its command line; a template ending in
    /// the stdin marker `-` keeps the marker last. Empty when the session needs none.
    pub extra_args: Vec<String>,
    /// Argv prefix that wraps the session command, such as `bwrap ... --`, from the sandbox profile
    /// (DESIGN-ROLES §9). Empty when the session runs unwrapped.
    pub sandbox_prefix: Vec<String>,
    /// Environment names the child may keep when a sandbox filters the environment. `None` keeps
    /// the whole allowlisted environment.
    pub env_allow: Option<Vec<String>>,
    /// What a duet runner needs from the caller (D-61). `None` for every other session.
    pub duet: Option<DuetInput>,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    pub requests: u32,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub peak_ctx: u64,
    pub cost_usd: f64,
}

impl Usage {
    pub fn total_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

/// Why the runner stopped a session it had started.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StopReason {
    ContextCap { got: u64, cap: u64 },
    RequestCap { cap: u32 },
    CostCap { usd: f64, cap: f64 },
    FirstEventTimeout { secs: u64 },
    Quiet { secs: u64 },
    /// The session ran past its wall-clock limit (`Caps::wall_s`).
    WallTimeout { secs: u64 },
    /// The log-content loop detector (`[reliability.loop_guard]`, action `stop`) saw a loop (D-68).
    LoopDetected { kind: String, detail: String },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Completed { rc: i32 },
    Refused { reason: String, until: Option<DateTime<Utc>> },
    Limit { reason: String, until: Option<DateTime<Utc>>, window: Option<WindowKind> },
    Transient { reason: String },
    Killed { reason: StopReason },
    Stalled { reason: StopReason },
    DriverError { reason: String },
}

impl Outcome {
    /// Only a session that ran and was stopped by a token/request/cost cap, or
    /// that completed, spends an attempt (DESIGN section 1).
    pub fn counts_as_attempt(&self) -> bool {
        matches!(
            self,
            Outcome::Completed { .. }
                | Outcome::Killed {
                    reason: StopReason::ContextCap { .. }
                        | StopReason::RequestCap { .. }
                        | StopReason::CostCap { .. }
                        | StopReason::LoopDetected { .. },
                }
        )
    }
}

/// Which identity the session actually ran under, as checked before spawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountProof {
    pub account: String,
    pub config_dir: PathBuf,
    pub identity: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SessionResult {
    pub outcome: Outcome,
    pub usage: Usage,
    pub session_id: Option<String>,
    pub text: String,
    pub log_path: PathBuf,
    pub started: DateTime<Utc>,
    pub finished: DateTime<Utc>,
    pub account_proof: Option<AccountProof>,
}

#[derive(thiserror::Error, Debug)]
pub enum AdapterError {
    #[error("account mismatch: {0}")]
    AccountMismatch(String),
    #[error("not resumable")]
    NotResumable,
    #[error("spawn failed: {0}")]
    Spawn(String),
    #[error("{0}")]
    Other(String),
}

/// Cooperative cancellation shared between the dispatcher and a running session.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The marker a duet puts before the reason of a side's stopping outcome, naming the model that
/// stopped (D-110): `"[model=<id>] <reason>"`. The settle step rests that model, not the lane's.
const MODEL_TAG: &str = "[model=";

/// `outcome` with its reason tagged with `model` (limits, transients and refusals; others unchanged).
/// An already tagged reason is kept.
pub fn tag_model(outcome: Outcome, model: &str) -> Outcome {
    let tag = |reason: String| if reason.starts_with(MODEL_TAG) { reason } else { format!("{MODEL_TAG}{model}] {reason}") };
    match outcome {
        Outcome::Limit { reason, until, window } => Outcome::Limit { reason: tag(reason), until, window },
        Outcome::Transient { reason } => Outcome::Transient { reason: tag(reason) },
        Outcome::Refused { reason, until } => Outcome::Refused { reason: tag(reason), until },
        other => other,
    }
}

/// The model a tagged reason names and the reason without the tag; `None` when it has no tag.
pub fn model_tag(reason: &str) -> Option<(&str, &str)> {
    let rest = reason.strip_prefix(MODEL_TAG)?;
    let (model, after) = rest.split_once(']')?;
    (!model.is_empty()).then(|| (model, after.trim_start()))
}

#[cfg(test)]
mod tag_tests {
    use super::*;

    #[test]
    fn a_tag_names_the_model_and_round_trips() {
        let o = tag_model(Outcome::Limit { reason: "You've hit your weekly limit".into(), until: None, window: None }, "claude-haiku-5-5");
        let Outcome::Limit { reason, .. } = &o else { panic!("{o:?}") };
        assert_eq!(model_tag(reason), Some(("claude-haiku-5-5", "You've hit your weekly limit")));
        assert_eq!(tag_model(o.clone(), "other"), o, "kept");
        assert_eq!(model_tag("plain reason"), None);
        assert_eq!(tag_model(Outcome::Completed { rc: 0 }, "m"), Outcome::Completed { rc: 0 });
    }
}
