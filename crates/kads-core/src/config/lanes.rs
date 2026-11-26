//! lanes.toml: the worker lanes (`[[lane]]`) that run fix and review sessions.

use serde::{Deserialize, Serialize};

use crate::model::{Effort, LaneKind, LaneRole};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct LanesFile {
    pub lane: Vec<Lane>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "any_kind")]
    pub kind: LaneKind,
    #[serde(default = "fix_role")]
    pub role: LaneRole,
    /// Optional (D-39). `runner = { pairing = "x" }` or `runner = { model = "m", effort = "high" }`.
    /// Required when the lane serves a classic role (its `builtin:*` engine reads the lane runner).
    /// A lane without a runner serves generic roles and takes its agents from the roles.
    #[serde(default)]
    pub runner: Option<Runner>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub tiers: Vec<String>,
    #[serde(default)]
    pub slot_group: String,
    /// Concurrent units on this lane. 0 means unlimited (D-50); the global caps still apply.
    #[serde(default = "one")]
    pub max_open: u32,
    #[serde(default)]
    pub holds_slot_in_review: bool,
    #[serde(default = "fifty")]
    pub priority: i64,
    #[serde(default)]
    pub needs: Needs,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default)]
    pub max_pct: Option<f64>,
    #[serde(default)]
    pub urgent_only: bool,
    #[serde(default)]
    pub max_new_units: Option<u32>,
    /// Roles this lane serves (D-28). `None` keeps the legacy `role` translation (see
    /// `ConfigSet::lane_roles`).
    #[serde(default)]
    pub roles: Option<Vec<String>>,
    /// Cost rank (D-49): lower is cheaper. Lanes are evaluated in ascending `cost_rank`, lanes
    /// without one after every ranked lane, then by `priority` and last dispatch as before.
    #[serde(default)]
    pub cost_rank: Option<i32>,
    /// Skip the tier filter (D-17) for units whose tier is in the `[any_tier]` set (D-49). Kind,
    /// `urgent_only`, `max_pct`, deps and policies still apply.
    #[serde(default)]
    pub any_tier: bool,
    /// The difficulty band this lane works for (D-95, policy.toml `[[band]]`). A banded lane takes
    /// the units of its band and runs within the band's share of the global slots.
    #[serde(default)]
    pub band: Option<String>,
    /// Subagents the lane's driver may start itself during a fix session (D-122): `[[lane.subagent]]`.
    /// Only on a lane whose runner is one model (a solo driver). Each must be strictly weaker than
    /// the driver (providers.toml strength at the two efforts) unless it names a
    /// `[[subagent_exception]]` (D-123). A Claude driver starts them as Claude Code subagents (the
    /// Agent tool); an OpenCode driver calls them through a KADS delegate tool (D-124).
    #[serde(default)]
    pub subagent: Vec<LaneSubagent>,
    /// Prompt file (relative to the config directory) appended to the fix brief of a lane with
    /// subagents: when and how the driver delegates (D-126). `{subagents}` in it is replaced by one
    /// line per subagent the session may use.
    #[serde(default)]
    pub driver_prompt: Option<String>,
    /// D-169: a review lane with this key takes only units whose fixer (the model of the unit's
    /// latest fix session, `data.fixer_model`; a pairing is its lead) is named here. An entry names
    /// the fixer by its model family (D-107: providers.toml `family`, else derived from the id) or by
    /// its model id without the route, whole or up to a `-` (`claude-opus` names
    /// `claude-opus-5-5`). Unset: every fixer, as before. Other review lanes leave a unit this lane
    /// is listed for to it while it can start (`kads why` says so).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_fixers: Option<Vec<String>>,
    /// D-170: after this review lane accepts a unit, a sampled share of its accepts is held for a
    /// second review that only the lane `by` may give; that verdict is final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot_check: Option<SpotCheck>,
    /// D-171: Claude Code's auto-compact window for this lane's sessions, in tokens (`claude
    /// --autocompact=<n>`; the CLI takes at least 100000). Only on a lane whose model runs on a
    /// `claude` adapter. Unset: the CLI's default window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autocompact: Option<u64>,
    /// D-172: what the family rule (D-107) compares for this review lane. `"all"` (the default):
    /// every model that fixed the branch, subagents and earlier rounds included. `"lead"`: only the
    /// model that drove the latest fix session (`data.fixer_model`; a pairing is its lead), so a
    /// cheap model used as a subagent does not bar its family from reviewing a stronger lead's work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_independence: Option<String>,
    #[serde(default)]
    pub note: String,
}

/// D-170: `spot_check = { pct = 20, by = "sol-qa" }` on a review lane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SpotCheck {
    /// Share of this lane's accepts, in percent (0..=100), that get the second review.
    pub pct: u32,
    /// The review lane that alone gives the second review.
    pub by: String,
}

impl SpotCheck {
    /// Whether the accept of `unit` at `round` is sampled: [`spot_sample`] below `pct`.
    pub fn samples(&self, unit: &str, round: u32) -> bool {
        spot_sample(unit, round) < self.pct
    }
}

/// The deterministic sample point of one accept (D-170), in 0..100: the first eight bytes of
/// SHA-256 of `<unit>#<round>`, big-endian, modulo 100. Reproducible across runs and hosts.
pub fn spot_sample(unit: &str, round: u32) -> u32 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{unit}#{round}").as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u32::try_from(u64::from_be_bytes(first) % 100).unwrap_or(0)
}

/// D-174: the tools that change files. A review lane's subagent may not name any of them (config
/// error), and a review session strips them from a subagent's tools whatever the entry says.
pub const SUBAGENT_WRITE_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// One `[[lane.subagent]]` (D-122): a model the lane's driver may hand bounded work to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LaneSubagent {
    /// Letters, digits, `-` and `_`. The Claude agent name, and `delegate_<name>` for a delegate tool.
    pub name: String,
    /// `{ model = "...", effort = "..." }`; a pairing is not allowed.
    pub runner: Runner,
    /// What the driver reads about it (the Claude agent description, the delegate tool description).
    /// Empty: a generated line naming the model and effort.
    #[serde(default)]
    pub description: String,
    /// Prompt files (relative to the config directory), joined: the subagent's standing instructions.
    #[serde(default)]
    pub prompt: super::agents::OneOrMany,
    /// Tools the subagent gets. Empty: the lean write set (Read, Edit, Write, Bash, Grep, Glob, WebSearch, WebFetch);
    /// on a review lane (D-174) the read set (Read, Bash, WebSearch, WebFetch), and none of
    /// [`SUBAGENT_WRITE_TOOLS`] may be named.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Delegate calls per session (delegates: an OpenCode driver's subagents and a Claude driver's
    /// non-Anthropic ones, D-150). A Claude subagent's starts are counted by the Agent budget hook.
    #[serde(default = "five")]
    pub max_calls: u32,
    /// Seconds one delegate call may run (delegates): the delegate session's wall limit and
    /// the MCP request timeout. The provider's sandbox wall limit still applies when shorter. It must
    /// end 180 s before the driver provider's `quiet_s` (the driver is silent while it waits).
    #[serde(default = "delegate_timeout")]
    pub timeout_s: u64,
    /// Account of a delegate session (an OpenCode driver's subagent, or a Claude driver's
    /// non-Anthropic one, D-150). Unset: the lane's account when it is on the subagent model's
    /// provider, else that provider's `default_account`. A Claude driver's Claude subagents always
    /// run in the driver's session, under its account.
    #[serde(default)]
    pub account: Option<String>,
    /// Name of a providers.toml `[[subagent_exception]]` that allows this subagent although it is not
    /// strictly weaker than the driver (D-123).
    #[serde(default)]
    pub exception: Option<String>,
}

fn five() -> u32 {
    5
}

fn delegate_timeout() -> u64 {
    1200
}

impl Default for Lane {
    fn default() -> Self {
        Lane {
            name: String::new(),
            enabled: true,
            kind: LaneKind::Any,
            role: LaneRole::Fix,
            runner: None,
            account: None,
            tiers: Vec::new(),
            slot_group: String::new(),
            max_open: 1,
            holds_slot_in_review: false,
            priority: 50,
            needs: Needs::default(),
            when: String::new(),
            flags: Vec::new(),
            max_pct: None,
            urgent_only: false,
            max_new_units: None,
            roles: None,
            cost_rank: None,
            any_tier: false,
            band: None,
            subagent: Vec::new(),
            driver_prompt: None,
            review_fixers: None,
            spot_check: None,
            autocompact: None,
            review_independence: None,
            note: String::new(),
        }
    }
}

impl Lane {
    pub fn has_flag(&self, f: &str) -> bool {
        self.flags.iter().any(|x| x == f)
    }

    /// The `max_open` cap, or None when it is 0 (unlimited, D-50).
    pub fn open_cap(&self) -> Option<u32> {
        (self.max_open > 0).then_some(self.max_open)
    }

    /// Whether a lane holding `occupancy` units has room for one more (D-50).
    pub fn has_open_slot(&self, occupancy: usize) -> bool {
        match self.open_cap() {
            None => true,
            Some(max) => occupancy < max as usize,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Runner {
    pub pairing: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Needs {
    pub ram_gb: f64,
    pub disk_gb: f64,
}

impl Default for Needs {
    fn default() -> Self {
        Needs { ram_gb: 3.0, disk_gb: 0.0 }
    }
}

fn yes() -> bool {
    true
}

fn any_kind() -> LaneKind {
    LaneKind::Any
}

fn fix_role() -> LaneRole {
    LaneRole::Fix
}

fn one() -> u32 {
    1
}

fn fifty() -> i64 {
    50
}
