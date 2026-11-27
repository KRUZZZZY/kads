//! policy.toml: global dispatch limits, budgets, review settings, `[[policy]]` rules, CI and
//! notification settings.

use chrono::Duration;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::model::{LaneKind, LaneRole, Severity};
use crate::timeutil::parse_duration;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PolicyFile {
    pub global: Global,
    pub budgets: Budgets,
    pub review: ReviewCfg,
    pub policy: Vec<Policy>,
    pub ci: CiCfg,
    pub notify: NotifyCfg,
    pub reliability: Reliability,
    /// `[actions]`: external or train actions an agent may request over MCP (DESIGN-ROLES §10.9).
    pub actions: ActionsCfg,
    /// `[ranking]` (D-48): the order of ready fix units within a selection class. `None` (the table
    /// absent) keeps the D-15 order, and the ranking is then not shown in explanations.
    pub ranking: Option<Ranking>,
    /// `[any_tier]` (D-49): the tiers a lane with `any_tier = true` may take past its tier list.
    /// `None` (the table absent) or a table without `tiers` uses [`default_any_tier`].
    pub any_tier: Option<AnyTierCfg>,
    /// `[[pace]]` (D-54): one table per paced account. Empty (no table) means nothing is paced.
    pub pace: Vec<PaceCfg>,
    /// `[sweep_gate]` (D-57): the Terra priority gate. Off by default; with the table absent nothing
    /// is gated and no unit is refused.
    pub sweep_gate: SweepGateCfg,
    /// `[queue]` (D-88): one ordered queue (`mode = "single"`) or the lane-kind split (the default).
    pub queue: QueueCfg,
    /// `[intake]` (D-89): dedupe and rank of every incoming unit, by Clef with a rule fallback.
    pub intake: IntakeCfg,
    /// `[patrol]` (D-90): the scheduled bug-finding scan. Off by default.
    pub patrol: PatrolCfg,
    /// `[bands]` and `[[band]]` (D-95): difficulty bands, each with a share of the global slots.
    /// No `[[band]]` table: no bands, and dispatch is unchanged.
    pub bands: super::bands::BandsCfg,
    pub band: Vec<super::bands::Band>,
    /// `[checks]` (STRUCTURE.md item c): what a deterministic check failure does after its bounces.
    pub checks: ChecksCfg,
    /// `[prevention]` (STRUCTURE.md item b): recurring corrections become one request for an executable
    /// check. Off by default.
    pub prevention: PreventionCfg,
    /// `[self_heal]` (STRUCTURE.md item e): stops that a bounded retry resolves instead of the owner.
    /// Off by default.
    pub self_heal: SelfHealCfg,
    /// `[sessions]` (D-115): sessions as transient systemd units (the default) or supervisor threads.
    pub sessions: super::sessions::SessionsCfg,
    /// `[admission]` (WP-A, D-135): memory-budget admission, band floors and per-account caps. Off by
    /// default.
    pub admission: super::admission::AdmissionCfg,
    /// `[telegram]` (D-181): the owner talks to KADS over a Telegram bot (`kads telegram serve`).
    /// Off by default.
    pub telegram: TelegramCfg,
}

/// `[telegram]` (D-181): `kads telegram serve` long-polls a Telegram bot. A text message from an
/// allowed user becomes a unit of `submit_kind` (the pipeline's manual trigger for it routes it to a
/// role whose agents fail over by quota, D-177); its `reply` output is sent back to that chat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct TelegramCfg {
    pub enabled: bool,
    /// Shell-style `KEY=value` file with `TELEGRAM_BOT_TOKEN` and `TELEGRAM_ALLOWED_USERS` (comma-
    /// separated numeric user ids). A leading `~/` is the home directory. Keep it mode 600.
    pub env_file: String,
    /// The `kads submit` kind a message becomes.
    pub submit_kind: String,
    /// Seconds one `getUpdates` long poll waits (1..=100).
    pub poll_timeout_s: u64,
    /// After this long without an answer the chat is told the unit is still open and stops waiting.
    pub reply_timeout: String,
    /// Messages waiting for an answer at once; more are refused with a "busy" reply.
    pub max_open: u32,
}

impl Default for TelegramCfg {
    fn default() -> Self {
        TelegramCfg {
            enabled: false,
            env_file: "~/.config/kads/secrets/telegram.env".into(),
            submit_kind: "owner-chat".into(),
            poll_timeout_s: 50,
            reply_timeout: "30m".into(),
            max_open: 3,
        }
    }
}

/// `[checks]`: a unit whose submit check or negative control fails is bounced back to its fixer. The
/// old rule bounced once and then sent the unit to review whatever the checks said; with
/// `on_repeat_failure = "escalate"` a failing check never reaches a reviewer: the unit is bounced up to
/// `max_bounces` times, then moved up the tier ladder with the failures as its notes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ChecksCfg {
    /// `"review"` (the default, the old rule) or `"escalate"`.
    pub on_repeat_failure: String,
    /// Bounces per unit before the repeat rule applies. 0 is read as 1.
    pub max_bounces: u32,
}

impl Default for ChecksCfg {
    fn default() -> Self {
        ChecksCfg { on_repeat_failure: "review".to_string(), max_bounces: 1 }
    }
}

/// `[prevention]`: the prevention job groups review rejections, check bounces and train drops by a
/// normalised fingerprint over `window_days`; a class seen `threshold` times files ONE unit asking for
/// an executable check (lint, test, gate) or a safer API in the product, with the examples attached. A
/// class with a unit already filed is not filed again, and at most `max_open` such units are open.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PreventionCfg {
    pub enabled: bool,
    pub window_days: u32,
    pub threshold: u32,
    pub max_open: u32,
    /// Examples attached to the filed unit.
    pub max_examples: u32,
    /// Tier the filed unit starts on (a feature-ladder rung). Empty: the first rung.
    pub tier: String,
    /// Unit id prefix of filed units (`<prefix>-<n>`).
    pub id_prefix: String,
}

impl Default for PreventionCfg {
    fn default() -> Self {
        PreventionCfg {
            enabled: false,
            window_days: 14,
            threshold: 3,
            max_open: 3,
            max_examples: 5,
            tier: String::new(),
            id_prefix: "PREVENT".to_string(),
        }
    }
}

/// `[self_heal]`: the autopilot resolves two kinds of stop without the owner. A unit held because its
/// branch kept conflicting with trains (a stale base) is sent back to its fix lane once to merge the
/// current fix base; a budget-exhausted unit is moved one rung up its ladder once with
/// `extra_sessions` more work sessions, and when that is spent too it is parked with its evidence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SelfHealCfg {
    pub enabled: bool,
    /// Automatic requeues of a stale-base hold per unit.
    pub stale_base_requeues: u32,
    /// Work sessions a budget-exhausted unit gets with its one escalation.
    pub extra_sessions: u32,
}

impl Default for SelfHealCfg {
    fn default() -> Self {
        SelfHealCfg { enabled: false, stale_base_requeues: 1, extra_sessions: 2 }
    }
}

pub use super::intake_cfg::{
    IntakeCfg, OffPeakCfg, PatrolCfg, QueueCfg, QUEUE_MODE_SINGLE, QUEUE_MODE_SPLIT,
};

/// The `signal` the dispatch engine reads while the sweep gate is exclusive (kv `signal.<name>`).
/// The train store does not hold it: `kads` sets it on each tick from the gate's snapshot.
pub const SWEEP_EXCLUSIVE_SIGNAL: &str = "sweep_exclusive";

/// `[sweep_gate]` (D-57): a port of the Python Terra priority gate (`qwen/terra_priority.py`). Once
/// the fix base is a train at or after `activate_after_train`, the findings that match `item_filter`
/// are "Terra": every one needs an accepted fix contained in the base before the next train, each
/// sweep kind in `kinds` must have completed for the current base, and while any of that is open
/// ordinary dispatch is exclusive (only Terra units, and units matching `exclusive_exempt`, start).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SweepGateCfg {
    /// Off switch. False gates nothing.
    pub enabled: bool,
    /// The gate applies to a fix base whose name ends `train-<N>` with N at or above this number.
    pub activate_after_train: i64,
    /// Sweep kinds that must each complete for the current base before the next train.
    pub kinds: Vec<String>,
    /// Expression over `unit.*` selecting the Terra findings (e.g. `unit.terra`).
    pub item_filter: String,
    /// Expression over `lane.*` and `unit.*`: units allowed to start while the gate is exclusive
    /// (the owner's feature allowances). Empty: none.
    pub exclusive_exempt: String,
    /// Path template of a sweep's SUMMARY file, with `{train}` (the fix base's last segment) and
    /// `{kind}`. Empty: summaries are not checked.
    pub summary: String,
    /// Why the gate is in force; shown with the gate's reasons.
    pub note: String,
    /// `"enforce"` (the default) holds dispatch and trains as described above. `"advisory"` never
    /// refuses: dispatch admits any unit, trains are not postponed, and `kads why` and the train log
    /// record what enforce mode would have done (owner decision 2026-11-17). Required Terra fixes
    /// still go first in a train. Any other value is refused by validation.
    pub mode: String,
    /// The command that runs each sweep kind, as an argv template: `{train}` (the fix base's last
    /// segment) and `{kind}` are filled in each argument, as in `summary`. The `sweep` job runs a
    /// kind that has a command here and no finished record for the current base. Empty (the
    /// default): KADS runs no sweep itself and only records them (`kads train sweep`).
    pub commands: BTreeMap<String, Vec<String>>,
    /// A `running` sweep record older than this is stale (the supervisor died mid-sweep): the
    /// `sweep` job records it as `error` and runs the kind again (D-91).
    pub stale_after: String,
    /// Run before a sweep, same placeholders as `commands`; a non-zero exit skips the sweep with
    /// its output as the reason (e.g. "the pinned build is this train's"). Empty: no check.
    pub preflight: Vec<String>,
    /// JSONL files the sweep scripts write their findings to (placeholders as `summary`). After a
    /// sweep, every row whose `report_evidence` names a file in the sweep's run folder (the
    /// directory of `summary`) enters through intake as a sweep finding of that train. Empty: none.
    pub findings: Vec<String>,
}

impl SweepGateCfg {
    /// True when the gate is advisory: it records what enforce would do and refuses nothing.
    pub fn advisory(&self) -> bool {
        self.mode == SWEEP_MODE_ADVISORY
    }
}

/// `[sweep_gate].mode` values (validated in kads-core `config/validate.rs`).
pub const SWEEP_MODE_ENFORCE: &str = "enforce";
pub const SWEEP_MODE_ADVISORY: &str = "advisory";

impl Default for SweepGateCfg {
    fn default() -> Self {
        SweepGateCfg {
            enabled: false,
            activate_after_train: 26,
            kinds: vec!["buttons".into(), "session".into()],
            item_filter: "unit.terra".into(),
            exclusive_exempt: String::new(),
            summary: String::new(),
            note: String::new(),
            mode: SWEEP_MODE_ENFORCE.into(),
            commands: BTreeMap::new(),
            stale_after: "6h".into(),
            preflight: Vec::new(),
            findings: Vec::new(),
        }
    }
}

/// `[[pace]]` (D-54): weekly-usage pacing of one account, a port of the Python Luna pacing
/// (`qwen/luna_pace.py`). The account's weekly (`seven_day`) usage sets a level: 0 everything as
/// the ceiling says, 1 scan roles paused, 2 fix ceiling halved, 3 no fix, 4 review qa capped at 1.
/// The level only ever lowers a ceiling. Durations are validated; `kads-quota` parses them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PaceCfg {
    /// Account to pace. Must be defined in accounts.toml.
    pub account: String,
    /// Off switch for this table. A disabled table paces nothing.
    pub enabled: bool,
    /// Percent of the weekly window held back as a reserve. Used at or above `100 - reserve_pct`
    /// forces level 4.
    pub reserve_pct: f64,
    /// Look-back for the burn rate (`"2h"`).
    pub burn_window: String,
    /// Level goes up one when burn exceeds budget times this.
    pub up: f64,
    /// Level goes down one when burn is below budget times this.
    pub down: f64,
    /// Minimum time between two level-up steps (`"30m"`).
    pub up_every: String,
    /// Minimum time between two level-down steps (`"60m"`).
    pub down_every: String,
    /// A pace or weekly sample older than this is ignored: the ceilings apply (`"1h"`).
    pub stale: String,
    /// Kinds that are never paced: `fix`, `review` or `scan`. A review kind keeps the ceiling
    /// (no qa cap), as LUNA-QA-UNPACED did.
    pub unpaced: Vec<String>,
    /// Fix ceiling is 0 while any account in `others` is admitted (Python FIX_ONLY_WHEN_OTHERS_OUT).
    pub fix_only_when_others_out: bool,
    /// Accounts whose availability counts for `fix_only_when_others_out`.
    pub others: Vec<String>,
}

impl Default for PaceCfg {
    fn default() -> Self {
        PaceCfg {
            account: String::new(),
            enabled: true,
            reserve_pct: 5.0,
            burn_window: "2h".into(),
            up: 1.2,
            down: 0.7,
            up_every: "30m".into(),
            down_every: "60m".into(),
            stale: "1h".into(),
            unpaced: Vec::new(),
            fix_only_when_others_out: false,
            others: Vec::new(),
        }
    }
}

/// The kinds a `[[pace]].unpaced` entry may name.
pub const PACE_KINDS: &[&str] = &["fix", "review", "scan"];

/// The term names a `[ranking]` may use (D-48). See `kads_dispatch::rank` for their meaning.
pub const RANK_TERMS: &[&str] = &[
    "ci", "urgent", "terra", "pinned", "priority", "pct", "tier_rank", "escalation", "rework", "age", "kind", "round",
    "clef",
];

/// The order D-15 applies: urgent first, then priority, pct (easiest first) and age. Used when no
/// `[ranking]` is written, through the same machinery as a configured ranking.
pub const DEFAULT_RANK_TERMS: &[(&str, &str)] =
    &[("urgent", "desc"), ("priority", "asc"), ("pct", "asc"), ("age", "asc")];

/// `[ranking]` (D-48): the terms of a lexicographic order over ready fix units. Each term is
/// applied in turn; a later term only decides a tie of the earlier ones.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Ranking {
    pub terms: Vec<RankTerm>,
    /// The order of unit kinds for the `kind` term. A kind not listed ranks after every listed one.
    pub kind_order: Vec<String>,
}

/// One `{ term = "...", order = "asc|desc" }` entry of `[ranking].terms`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RankTerm {
    pub term: String,
    #[serde(default = "asc_order")]
    pub order: String,
}

fn asc_order() -> String {
    "asc".into()
}

/// `[any_tier]` (D-49).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AnyTierCfg {
    /// Tier names. Absent: the default set.
    pub tiers: Option<Vec<String>>,
}

/// Tiers outside tiers.toml's feature tiers that the default `any_tier` set names: the Claude bug
/// tiers (D-49).
pub const DEFAULT_ANY_TIER_BUGS: &[&str] = &["bug", "bug-hard", "bug-easy", "bug-urgent"];

/// `[actions]`: the train actions a supervisor may request over MCP. Default: none. Off by
/// default and never promoting by itself (D-47); enabling any action needs an owner note and an
/// expiry date (validation).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ActionsCfg {
    /// Allowed names from `rerun-gate`, `drop-member`, `promote-request`, `bisect`, `repair-queue`.
    /// `bisect` is declared but refused until it is implemented.
    pub train: Vec<String>,
    /// Why these actions are allowed. Required when `train` is not empty.
    pub owner_note: String,
    /// `YYYY-MM-DD`. After this date every train action is refused. Required when `train` is not
    /// empty.
    pub expires: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Global {
    pub max_concurrent: u32,
    pub max_reviews: u32,
    pub reserved: std::collections::BTreeMap<String, u32>,
    pub max_rounds_bug: u32,
    pub feature_max_rounds: u32,
    pub features_on: bool,
    pub tick: String,
    /// D-154: seconds that must pass between two session starts on the same `[[provider]]` (gate
    /// `start_gap`). 0: off. `[[provider]].start_gap_s` overrides it per provider.
    pub provider_start_gap_s: u64,
}

impl Default for Global {
    fn default() -> Self {
        Global {
            max_concurrent: 5,
            max_reviews: 3,
            reserved: std::collections::BTreeMap::new(),
            max_rounds_bug: 2,
            feature_max_rounds: 2,
            features_on: true,
            tick: "15s".into(),
            provider_start_gap_s: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Budgets {
    pub enabled: bool,
    pub max_new_sessions: u32,
    pub implementation_attempts_per_checkpoint: u32,
    pub max_diagnostics: u32,
    pub max_integration_sessions: u32,
    pub max_auto_revives: u32,
    pub diagnostic_retry_after_h: f64,
}

impl Default for Budgets {
    fn default() -> Self {
        Budgets {
            enabled: true,
            max_new_sessions: 8,
            implementation_attempts_per_checkpoint: 2,
            max_diagnostics: 2,
            max_integration_sessions: 2,
            max_auto_revives: 2,
            diagnostic_retry_after_h: 6.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ReviewCfg {
    pub two_stage_features: bool,
    pub evidence_regex: String,
    pub small_fix: SmallFix,
    pub diversity: Diversity,
    pub platform_note: String,
}

impl Default for ReviewCfg {
    fn default() -> Self {
        ReviewCfg {
            two_stage_features: true,
            evidence_regex: r"(?i)([\w./+-]+\.[A-Za-z0-9]+:\d+|\b(exit|rc|ctest)\b\D{0,12}\d+)".into(),
            small_fix: SmallFix::default(),
            diversity: Diversity::default(),
            platform_note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SmallFix {
    pub enabled: bool,
    pub product_lines: u32,
    pub product_files: u32,
    pub test_lines: u32,
    pub test_files: u32,
    pub commits: u32,
}

impl Default for SmallFix {
    fn default() -> Self {
        SmallFix {
            enabled: true,
            product_lines: 40,
            product_files: 3,
            test_lines: 120,
            test_files: 4,
            commits: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Diversity {
    pub enabled: bool,
    pub mode: String,
    pub max_wait_h: f64,
}

impl Default for Diversity {
    fn default() -> Self {
        Diversity { enabled: false, mode: "require".into(), max_wait_h: 6.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// "block" or "prefer".
    #[serde(default = "block_effect")]
    pub effect: String,
    #[serde(default = "always")]
    pub when: String,
    #[serde(default)]
    pub blocks: Scope,
    #[serde(default)]
    pub exempt: Scope,
    #[serde(default)]
    pub unit_filter: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub owner: String,
    /// YYYY-MM-DD.
    #[serde(default)]
    pub expires: Option<String>,
}

/// Which lanes a policy applies to. An empty dimension does not constrain.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Scope {
    pub kinds: Vec<LaneKind>,
    pub roles: Vec<LaneRole>,
    pub tiers: Vec<String>,
    pub providers: Vec<String>,
    pub lanes: Vec<String>,
    pub flags: Vec<String>,
    pub accounts: Vec<String>,
}

/// The facts about one lane that a [`Scope`] is matched against.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneView<'a> {
    pub name: &'a str,
    pub kind: LaneKind,
    pub role: LaneRole,
    pub tiers: &'a [String],
    pub providers: Vec<String>,
    pub flags: &'a [String],
    pub account: Option<&'a str>,
}

impl Scope {
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
            && self.roles.is_empty()
            && self.tiers.is_empty()
            && self.providers.is_empty()
            && self.lanes.is_empty()
            && self.flags.is_empty()
            && self.accounts.is_empty()
    }

    /// One entry per non-empty dimension: whether the lane hits that dimension.
    fn hits(&self, lane: &LaneView) -> Vec<bool> {
        let mut out = Vec::new();
        if !self.kinds.is_empty() {
            out.push(self.kinds.contains(&lane.kind));
        }
        if !self.roles.is_empty() {
            out.push(self.roles.contains(&lane.role));
        }
        if !self.tiers.is_empty() {
            out.push(overlap(&self.tiers, lane.tiers));
        }
        if !self.providers.is_empty() {
            out.push(overlap(&self.providers, &lane.providers));
        }
        if !self.lanes.is_empty() {
            out.push(self.lanes.iter().any(|n| n.as_str() == lane.name));
        }
        if !self.flags.is_empty() {
            out.push(overlap(&self.flags, lane.flags));
        }
        if !self.accounts.is_empty() {
            out.push(lane.account.is_some_and(|a| self.accounts.iter().any(|x| x.as_str() == a)));
        }
        out
    }

    /// True iff every non-empty dimension matches. An empty scope matches every lane.
    pub fn matches_all(&self, lane: &LaneView) -> bool {
        self.hits(lane).into_iter().all(|h| h)
    }

    /// True iff some non-empty dimension matches. An empty scope matches nothing.
    pub fn matches_any(&self, lane: &LaneView) -> bool {
        self.hits(lane).into_iter().any(|h| h)
    }
}

fn overlap(scope: &[String], lane_values: &[String]) -> bool {
    lane_values.iter().any(|v| scope.contains(v))
}

/// `[ci]`: hosted CI for the train's fix base (port of `qwen/train_ci.py`). Off by default.
///
/// `enabled` gates everything. `push_policy` gates the submit step, the only one that pushes
/// (`command`). `watch_policy` gates the poll step, which only reads (`runs_command`,
/// `failed_log_command`, `run_log_command`). Each one must also name a `[[policy]]` that is active.
/// Every command is an argv with no shell. Placeholders are listed in [`CI_PLACEHOLDERS`]. CONFIG.md
/// documents the output shape each read command must produce.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct CiCfg {
    /// Master switch. False runs no CI command of any kind.
    pub enabled: bool,
    /// Named `[[policy]]` that must be active for the submit step (the push).
    pub push_policy: String,
    /// Named `[[policy]]` that must be active for the poll step (read-only GitHub calls).
    pub watch_policy: String,
    /// Submit argv that pushes the candidate (for example `git push product HEAD:refs/heads/{remote_ref}`).
    /// Runs in the CI checkout at the train's sha. KADS never runs `git push` itself.
    pub command: Vec<String>,
    /// Secret scan argv, run in the CI checkout before the push. Non-zero exit (or no argv) means no
    /// push. Fail closed.
    pub secret_scan: Vec<String>,
    /// argv that prints the workflow runs for the sha as JSON (`workflow_runs[]`, see CONFIG.md).
    pub runs_command: Vec<String>,
    /// argv that prints the failed-job log of one run (`{run_id}`).
    pub failed_log_command: Vec<String>,
    /// argv that prints the whole log of one run (`{run_id}`). Used to verify green test evidence.
    pub run_log_command: Vec<String>,
    /// Lower-cased substrings that mark a failed log as infrastructure. Empty: every failure needs a
    /// reproduction. The instance supplies the list.
    pub infra_markers: Vec<String>,
    /// Template for the pushed branch name. Placeholders: `{train_short}`, `{sha12}`, `{train}`, `{sha}`.
    pub ref_template: String,
    /// Checkout that holds the candidate. Created with `git worktree add --detach` when missing.
    pub worktree: String,
    /// Ref of the public base. The secret scan covers `merge-base(sha, public_ref)..HEAD`.
    pub public_ref: String,
    /// Only runs whose `head_branch` starts with this prefix are CI runs for the candidate.
    pub branch_prefix: String,
    /// Workflow names that must all succeed for a green verdict. Empty: every run must succeed.
    pub required_runs: Vec<String>,
    /// Pattern that starts CI. Parsed only; nothing reads it.
    pub trigger_pattern: String,
    /// Which pushes the `command` makes: `"promoted"` (the promoted fix base, the default) and
    /// `"candidate"` (a train candidate, pushed after its merges and repairs and before its bar, once
    /// per candidate sha). Any other word is refused by config check.
    pub push_on: Vec<String>,
    /// The git remote the push goes to (for example `product`). Empty: the remote is only checked not
    /// to be `origin`. Set: a `git push` must name it, and any other argv must contain it.
    pub remote: String,
    /// Pipeline step a CI failure unit enters to be reviewed before a fix lane takes it (stream/train).
    /// The step's role decides product failure or infrastructure. Empty: the unit is queued as a classic
    /// unit, as before.
    pub triage_step: String,
    /// Tier given to a CI failure unit, so a lane can take CI failures and nothing else. Empty: none.
    pub fix_tier: String,
    /// argv that reruns the failed jobs of one run (`{run_id}`), for a failure that is infrastructure.
    /// It is not a push. Empty: an infrastructure failure only notifies.
    pub rerun_command: Vec<String>,
    /// Reruns allowed per candidate sha before an infrastructure failure needs a person.
    pub max_reruns: u32,
    /// A product CI failure is also handed to the supervise step (`[train.handoff]`, Sol), once per
    /// failing run name and sha.
    pub handoff_sol: bool,
    /// D-152: a submit (promoted and candidate) is skipped while a CI failure unit filed from an
    /// earlier CI record is still open: its fix is not yet merged into the base being submitted, and
    /// it has not reached a final or person-only state. False (the default): submit as before.
    pub submit_after_fixes: bool,
    /// D-152: an open CI failure unit filed longer ago than this no longer holds a submit back; the
    /// submit that proceeds past it records a train event naming it. A duration (`24h`, `2d`).
    pub submit_after_fixes_max_wait: String,
    /// D-153: `"all"` (the default): every open CI fix from an earlier record holds the submit.
    /// `"any"`: only the latest round's fixes count, and one of them merged is enough.
    pub submit_after_fixes_mode: String,
}

impl Default for CiCfg {
    fn default() -> Self {
        CiCfg {
            enabled: false,
            push_policy: String::new(),
            watch_policy: String::new(),
            command: Vec::new(),
            secret_scan: Vec::new(),
            runs_command: Vec::new(),
            failed_log_command: Vec::new(),
            run_log_command: Vec::new(),
            infra_markers: Vec::new(),
            ref_template: "ci/{train_short}-{sha12}".into(),
            worktree: String::new(),
            public_ref: "refs/remotes/product/main".into(),
            branch_prefix: "ci/".into(),
            required_runs: Vec::new(),
            trigger_pattern: String::new(),
            push_on: vec!["promoted".into()],
            remote: String::new(),
            triage_step: String::new(),
            fix_tier: String::new(),
            rerun_command: Vec::new(),
            max_reruns: 2,
            handoff_sol: false,
            submit_after_fixes: false,
            submit_after_fixes_max_wait: "24h".into(),
            submit_after_fixes_mode: "all".into(),
        }
    }
}

/// Whether a destination ref may be written by a `[ci]` push: a `ci/` branch (`refs/heads/ci/...`
/// or the short `ci/...`) or a `v*-test*` tag (`refs/tags/v...-test...`). Nothing else, so never
/// `main`, `master`, or any other branch.
pub fn ci_destination_allowed(dst: &str) -> bool {
    if let Some(tag) = dst.strip_prefix("refs/tags/") {
        return tag.starts_with('v') && tag.contains("-test") && !tag.contains('/') && ci_refname_ok(tag);
    }
    let branch = dst.strip_prefix("refs/heads/").unwrap_or(dst);
    branch.starts_with("ci/") && branch.len() > "ci/".len() && ci_refname_ok(branch)
}

/// The git ref-name rules a `[ci]` destination must also meet (a conservative subset).
fn ci_refname_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && !name.chars().any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
}

/// The refusal for a `[ci]` push whose destination is `reference` (the `ref_template` rendered) and
/// whose argv is `argv`, or None when the push may run. Checked before any `[ci].command` runs, at
/// config check (validate.rs) and at each submit (kads-train `ci.rs`). Fail closed.
pub fn ci_push_refusal(ci: &CiCfg, argv: &[String], reference: &str) -> Option<String> {
    if !ci_destination_allowed(reference) {
        return Some(format!("destination {reference:?} is not a ci/ branch or a v*-test* tag"));
    }
    ci_argv_refusal(ci, argv, reference)
}

/// The argv half of [`ci_push_refusal`]: no forcing, deleting or mirroring, no `+`/`:` refspec, every
/// refspec destination allowed, the reference pushed, and the remote is not `origin` (and is the
/// configured `remote` when one is set). A `git push` is recognised by its program name (`git`) and
/// its first argument (`push`); any other argv is checked by the same rules, with the remote as an
/// element it must contain.
pub fn ci_argv_refusal(ci: &CiCfg, argv: &[String], reference: &str) -> Option<String> {
    let Some(program) = argv.first() else {
        return Some("the push command is empty".into());
    };
    if ci.remote.trim() == "origin" {
        return Some("[ci] remote is origin; the push must go to a non-origin remote".into());
    }
    let bare_ref = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    let git_push = std::path::Path::new(program).file_name().and_then(|n| n.to_str()) == Some("git")
        && argv.get(1).map(String::as_str) == Some("push");
    let mut reached = false;
    for arg in argv.iter().skip(1) {
        if ["--mirror", "--delete", "--prune", "--receive-pack", "--exec", "--repo"].iter().any(|bad| arg == bad || arg.starts_with(&format!("{bad}="))) {
            return Some(format!("push argument {arg} is not allowed"));
        }
        if arg.starts_with("--force") {
            return Some(format!("push argument {arg} is a forced push"));
        }
        if let Some(cluster) = arg.strip_prefix('-').filter(|_| !arg.starts_with("--")) {
            if cluster.contains('f') || cluster.contains('d') {
                return Some(format!("push argument {arg} forces or deletes remote refs"));
            }
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        if arg.starts_with('+') || arg.starts_with(':') {
            return Some(format!("refspec {arg} is forced or deleting"));
        }
        if let Some((_, dst)) = arg.split_once(':') {
            if !ci_destination_allowed(dst) {
                return Some(format!("refspec {arg} writes {dst:?}, not a ci/ branch or a v*-test* tag"));
            }
            if dst == reference || dst.strip_prefix("refs/heads/") == Some(bare_ref) {
                reached = true;
            }
            continue;
        }
        if matches!(arg.as_str(), "origin" | "main" | "master" | "refs/heads/main" | "refs/heads/master") {
            return Some(format!("argument {arg} names origin or a protected branch"));
        }
        if arg == reference || arg == bare_ref {
            reached = true;
        }
    }
    if !reached {
        return Some(format!("no push argument names the destination {reference:?}"));
    }
    if git_push {
        let remote = argv[2..].iter().find(|a| !a.starts_with('-'));
        let Some(remote) = remote else {
            return Some("git push names no remote".into());
        };
        if remote == "origin" || remote.contains('/') || remote.contains(':') {
            return Some(format!("git push remote {remote:?} is not a configured remote name"));
        }
        if !ci.remote.trim().is_empty() && remote != ci.remote.trim() {
            return Some(format!("git push remote {remote:?} is not the configured [ci] remote {:?}", ci.remote));
        }
    } else if !ci.remote.trim().is_empty() && !argv.iter().any(|a| a == ci.remote.trim()) {
        return Some(format!("the push command does not name the configured [ci] remote {:?}", ci.remote));
    }
    None
}

/// Fills `{name}` placeholders in one argv element from `vals`. A name with no value is left as it is.
pub fn ci_fill(arg: &str, vals: &[(&str, String)]) -> String {
    let mut out = arg.to_string();
    for (name, value) in vals {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// The placeholders a `[ci]` argv or `ref_template` may use. Any other `{name}` is refused.
/// `{run_id}` is only filled for the run commands, and `{base}` only for `secret_scan`.
pub const CI_PLACEHOLDERS: &[&str] = &["train", "train_short", "sha", "sha12", "remote_ref", "base", "run_id"];

/// The `{name}` placeholders in one argv element. A brace group whose content is not a plain
/// lower-case identifier is ordinary text and is not returned.
pub fn placeholders_in(arg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = arg;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let name = &after[..close];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            out.push(name.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

/// The notification categories a Notify event may carry in `data.category` (DESIGN-ROLES §10.5).
/// An event without a category counts as `pipeline`.
pub const NOTIFY_CATEGORIES: &[&str] = &["stall", "recovered", "human", "train", "ceiling", "pipeline"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct NotifyCfg {
    /// The single notify command, used when `targets` is empty.
    pub command: Vec<String>,
    pub min_severity: Severity,
    /// Per-category targets. Empty means one implicit target: `command`, for every category.
    pub targets: Vec<NotifyTarget>,
}

impl Default for NotifyCfg {
    fn default() -> Self {
        NotifyCfg { command: Vec::new(), min_severity: Severity::Pipeline, targets: Vec::new() }
    }
}

/// One `[[notify.targets]]` entry: a command that receives the notices of the listed categories.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NotifyTarget {
    pub name: String,
    pub command: Vec<String>,
    /// Categories this target receives. Each is one of [`NOTIFY_CATEGORIES`].
    #[serde(default = "all_categories")]
    pub events: Vec<String>,
    /// A notice below this severity is not sent here. Unset means the `[notify]` threshold.
    #[serde(default)]
    pub min_severity: Option<Severity>,
}

fn all_categories() -> Vec<String> {
    NOTIFY_CATEGORIES.iter().map(|c| c.to_string()).collect()
}

/// `[reliability]`: stall detection, heartbeats and the lane-idle rule (D-45). Durations are
/// strings such as `20m`, `2h`, `3d`; each one must parse (validation).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Reliability {
    /// Ready work, a free enabled lane, and no session start for this long: a stall.
    pub stall_after: String,
    /// `false` writes the stall and recovery events but sends no notice for them.
    pub notify_stalls: bool,
    pub heartbeat: HeartbeatCfg,
    /// `doctor` reports an enabled lane that has started nothing for this many days.
    pub lane_idle_days: u32,
    /// A rise in a window's used percentage above this, between two samples that no KADS session
    /// explains, is recorded as outside usage (D-46).
    pub external_usage_pct: f64,
    /// A session whose owner process is gone is lost once it is older than this when it has no
    /// pid, and a pipeline unit Running with no session row is released after it (D-46).
    pub session_lost_after: String,
    /// `[reliability.loop_guard]`: the log-content loop detector (PY stuck_detector.py, D-68).
    pub loop_guard: LoopGuardCfg,
    /// `[reliability.refusal]`: how far a session that could not start rests (lane or model).
    pub refusal: RefusalCfg,
}

/// `[reliability.refusal]`: the scope of the rest after a session that could not start. A failure
/// local to one lane (its jail, prompt, command line, tool config, a KADS driver error) rests that
/// lane only, with a back-off that doubles per failed start in a row; a failure about the provider
/// or model rests the model as before. An ambiguous refusal (no tokens, no recognisable words)
/// rests the lane, and rests the model too once `escalate_lanes` different lanes on that model have
/// refused that way within `escalate_window`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct RefusalCfg {
    /// Seconds a lane rests after its first failed start in a row.
    pub lane_rest_s: u64,
    /// The longest lane rest; each further failed start in a row doubles the rest up to this.
    pub lane_rest_max_s: u64,
    /// Different lanes on one model whose ambiguous refusals within the window rest the model.
    pub escalate_lanes: u32,
    /// The window for `escalate_lanes` (a duration such as `1h`).
    pub escalate_window: String,
}

impl Default for RefusalCfg {
    fn default() -> Self {
        RefusalCfg { lane_rest_s: 600, lane_rest_max_s: 14_400, escalate_lanes: 2, escalate_window: "1h".into() }
    }
}

/// `[reliability.loop_guard]`: a running session whose recent log lines repeat (one line again and
/// again, a short block repeated, or one error line again and again among other work) gets one
/// `[kads]` line in session.log. `action = "stop"` also ends the session, as a cap does. Off unless
/// `enabled`; the other keys have the Python defaults.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct LoopGuardCfg {
    pub enabled: bool,
    /// `"log"` writes the line only; `"stop"` also ends the session.
    pub action: String,
    /// Log lines read from the end of the session.
    pub window_lines: usize,
    /// Lines shorter than this after normalising are ignored.
    pub min_line_len: usize,
    /// Identical lines in a row that make a repeat.
    pub repeat_single: usize,
    /// Back-to-back repeats of a block of two or more lines that make a cycle.
    pub repeat_cycle: usize,
    /// The longest block a cycle may have.
    pub max_period: usize,
    /// The same error line this many times in the window makes an error loop.
    pub repeat_error: usize,
    /// Seconds between two checks of the log.
    pub check_every_s: u64,
    /// Bytes read from the end of the log per check.
    pub tail_bytes: usize,
}

impl Default for LoopGuardCfg {
    fn default() -> Self {
        LoopGuardCfg {
            enabled: false,
            action: "log".into(),
            window_lines: 600,
            min_line_len: 14,
            repeat_single: 12,
            repeat_cycle: 6,
            max_period: 6,
            repeat_error: 8,
            check_every_s: 120,
            tail_bytes: 262_144,
        }
    }
}

/// `[reliability.heartbeat]`: how old each heartbeat may be before it is stale.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct HeartbeatCfg {
    /// Supervisor cycle (`kv supervisor.tick`).
    pub tick: String,
    /// Newest session start.
    pub session: String,
    /// Newest accepted unit.
    pub accept: String,
    /// Newest finished merge train.
    pub train: String,
    /// Newest quota sample.
    pub quota: String,
}

impl Default for Reliability {
    fn default() -> Self {
        Reliability {
            stall_after: "20m".into(),
            notify_stalls: true,
            heartbeat: HeartbeatCfg::default(),
            lane_idle_days: 3,
            external_usage_pct: 5.0,
            session_lost_after: "30m".into(),
            loop_guard: LoopGuardCfg::default(),
            refusal: RefusalCfg::default(),
        }
    }
}

impl Default for HeartbeatCfg {
    fn default() -> Self {
        HeartbeatCfg {
            tick: "5m".into(),
            session: "2h".into(),
            accept: "24h".into(),
            train: "72h".into(),
            quota: "30m".into(),
        }
    }
}

/// Parse a duration setting, falling back to `default` when it does not parse. Validation
/// refuses a file whose durations do not parse, so the fallback is only for code that runs
/// on a config built without validation.
fn dur_or(text: &str, default: &str) -> Duration {
    parse_duration(text).or_else(|_| parse_duration(default)).unwrap_or_else(|_| Duration::zero())
}

impl Reliability {
    pub fn stall_after(&self) -> Duration {
        dur_or(&self.stall_after, "20m")
    }
    pub fn session_lost_after(&self) -> Duration {
        dur_or(&self.session_lost_after, "30m")
    }
}

impl RefusalCfg {
    pub fn escalate_window(&self) -> Duration {
        dur_or(&self.escalate_window, "1h")
    }
}

impl HeartbeatCfg {
    pub fn tick(&self) -> Duration {
        dur_or(&self.tick, "5m")
    }
    pub fn session(&self) -> Duration {
        dur_or(&self.session, "2h")
    }
    pub fn accept(&self) -> Duration {
        dur_or(&self.accept, "24h")
    }
    pub fn train(&self) -> Duration {
        dur_or(&self.train, "72h")
    }
    pub fn quota(&self) -> Duration {
        dur_or(&self.quota, "30m")
    }
}

fn yes() -> bool {
    true
}

fn block_effect() -> String {
    "block".into()
}

fn always() -> String {
    "true".into()
}

#[cfg(test)]
mod ci_guard_tests {
    //! D-82: the push guard. Each refusal below is one rule of `ci_push_refusal`; each allowed case
    //! is a destination the guard must let through.
    use super::*;

    fn cfg() -> CiCfg {
        CiCfg { push_policy: "ci-push".into(), ..CiCfg::default() }
    }

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn ci_branches_and_v_test_tags_are_allowed() {
        assert!(ci_destination_allowed("ci/m0-train-5-0123456789ab"));
        assert!(ci_destination_allowed("refs/heads/ci/m0-train-5-0123456789ab"));
        assert!(ci_destination_allowed("refs/tags/v0.5.0-test1"));
        assert!(ci_destination_allowed("refs/tags/v0.5.0-test"));
    }

    #[test]
    fn other_destinations_are_refused() {
        for dst in ["main", "master", "refs/heads/main", "refs/heads/master", "origin", "ci/", "refs/heads/feature/x", "refs/tags/v0.5.0", "refs/tags/release-test", "refs/tags/v1/test-x", "ci/a..b", "ci/a b", "ci/a.lock", "", "refs/heads/ci/x:y"] {
            assert!(!ci_destination_allowed(dst), "{dst:?} must be refused");
        }
    }

    #[test]
    fn a_plain_ci_push_is_allowed() {
        let a = argv(&["git", "push", "product", "HEAD:refs/heads/ci/m0-train-5-0123456789ab"]);
        assert_eq!(ci_push_refusal(&cfg(), &a, "ci/m0-train-5-0123456789ab"), None);
        let mut with_remote = cfg();
        with_remote.remote = "product".into();
        assert_eq!(ci_push_refusal(&with_remote, &a, "ci/m0-train-5-0123456789ab"), None);
    }

    #[test]
    fn a_destination_outside_ci_is_refused_before_argv() {
        let a = argv(&["git", "push", "product", "HEAD:refs/heads/main"]);
        let why = ci_push_refusal(&cfg(), &a, "main").expect("refused");
        assert!(why.contains("destination"), "{why}");
    }

    #[test]
    fn force_and_mirror_and_delete_are_refused() {
        for bad in ["-f", "--force", "--force-with-lease", "--force-with-lease=x", "--force-if-includes", "--mirror", "--delete", "-d", "-fu", "--prune"] {
            let a = argv(&["git", "push", bad, "product", "HEAD:refs/heads/ci/x-1"]);
            assert!(ci_push_refusal(&cfg(), &a, "ci/x-1").is_some(), "{bad} must be refused");
        }
    }

    #[test]
    fn plus_and_colon_refspecs_are_refused() {
        let plus = argv(&["git", "push", "product", "+HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&cfg(), &plus, "ci/x-1").unwrap().contains("forced or deleting"));
        let colon = argv(&["git", "push", "product", ":refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&cfg(), &colon, "ci/x-1").unwrap().contains("forced or deleting"));
    }

    #[test]
    fn a_refspec_to_main_is_refused_even_with_a_ci_reference() {
        let a = argv(&["git", "push", "product", "HEAD:refs/heads/ci/x-1", "HEAD:refs/heads/main"]);
        assert!(ci_push_refusal(&cfg(), &a, "ci/x-1").is_some());
    }

    #[test]
    fn origin_is_refused_as_the_remote() {
        let a = argv(&["git", "push", "origin", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&cfg(), &a, "ci/x-1").unwrap().contains("origin"));
        let mut c = cfg();
        c.remote = "origin".into();
        let b = argv(&["git", "push", "product", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&c, &b, "ci/x-1").unwrap().contains("origin"));
    }

    #[test]
    fn a_configured_remote_must_be_the_one_pushed_to() {
        let mut c = cfg();
        c.remote = "product".into();
        let other = argv(&["git", "push", "elsewhere", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&c, &other, "ci/x-1").unwrap().contains("configured [ci] remote"));
        let none = argv(&["git", "push", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&c, &none, "ci/x-1").is_some());
        let url = argv(&["git", "push", "https://example.invalid/x.git", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&cfg(), &url, "ci/x-1").is_some());
    }

    #[test]
    fn a_non_git_argv_must_name_the_configured_remote() {
        let mut c = cfg();
        c.remote = "product".into();
        let a = argv(&["sh", "/tmp/push.sh", "ci/x-1"]);
        assert!(ci_push_refusal(&c, &a, "ci/x-1").unwrap().contains("does not name"));
        let b = argv(&["sh", "/tmp/push.sh", "product", "ci/x-1"]);
        assert_eq!(ci_push_refusal(&c, &b, "ci/x-1"), None);
        // Without a configured remote, a non-git argv that carries the reference is allowed.
        assert_eq!(ci_push_refusal(&cfg(), &a, "ci/x-1"), None);
    }

    #[test]
    fn a_push_that_never_names_the_reference_is_refused() {
        let a = argv(&["git", "push", "product", "HEAD:refs/heads/ci/other-9"]);
        assert!(ci_push_refusal(&cfg(), &a, "ci/x-1").unwrap().contains("no push argument"));
    }

    #[test]
    fn receive_pack_and_exec_are_refused() {
        let a = argv(&["git", "push", "--receive-pack=/bin/sh", "product", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&cfg(), &a, "ci/x-1").is_some());
        let b = argv(&["git", "push", "--exec", "product", "HEAD:refs/heads/ci/x-1"]);
        assert!(ci_push_refusal(&cfg(), &b, "ci/x-1").is_some());
    }

    #[test]
    fn an_empty_argv_is_refused() {
        assert!(ci_push_refusal(&cfg(), &[], "ci/x-1").is_some());
    }

    #[test]
    fn ci_fill_replaces_known_names_only() {
        let vals = [("sha12", "0123456789ab".to_string())];
        assert_eq!(ci_fill("ci/{train_short}-{sha12}", &vals), "ci/{train_short}-0123456789ab");
    }
}
