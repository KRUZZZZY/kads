//! Plain records persisted by `kads-store` and consumed by dispatch, UI and CLI.

use crate::model::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One unit of work (F-001). Columns used for routing are typed; everything else is in `data`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Unit {
    pub id: String,
    pub kind: UnitKind,
    pub title: String,
    pub status: UnitStatus,
    /// Why the unit is in this status (machine-readable reason, area 04 §10.6).
    #[serde(default)]
    pub status_reason: String,
    pub status_since: DateTime<Utc>,
    /// Tier name; frozen at first ranking, changed only by escalation (area 04 P11).
    #[serde(default)]
    pub tier: Option<String>,
    /// Difficulty percentile, 0 = easiest.
    #[serde(default)]
    pub pct: Option<f64>,
    /// Lower is more urgent (0 = CI regression).
    #[serde(default = "default_priority")]
    pub priority: i64,
    #[serde(default)]
    pub urgent: bool,
    #[serde(default)]
    pub ci: bool,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Lane holding the unit through review and rework (F-095).
    #[serde(default)]
    pub lane: Option<String>,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub round_base: u32,
    #[serde(default)]
    pub escalation_level: u32,
    /// Strength floor (D-106): set when the unit was promoted off a lane; only a lane whose
    /// strength is strictly greater may take it. `None`: any lane its tier admits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_strength: Option<f64>,
    /// Packet verdict from preparation; only READY (or none) dispatches.
    #[serde(default)]
    pub packet_verdict: Option<PacketVerdict>,
    /// Source file, for same-file batching (F-088).
    #[serde(default)]
    pub file: Option<String>,
    /// Advisory history only; never overrides lane config (DESIGN §4.3).
    #[serde(default)]
    pub account_pin: Option<String>,
    /// Set when a unit was started through an explicit failover edge; reworks stay there
    /// while the lane's account is still the edge's `from` (one-way, never rotates back).
    #[serde(default)]
    pub failover_account: Option<String>,
    /// Session to resume on rework (F-114).
    #[serde(default)]
    pub resume: Option<ResumeRef>,
    /// Branch holding the unit's commits (kept across tiers, F-175).
    #[serde(default)]
    pub branch: Option<String>,
    /// Pipeline this unit runs through (DESIGN-ROLES R0). `None` for classic units.
    #[serde(default)]
    pub pipeline: Option<String>,
    /// Current pipeline step (D-26). `None` for classic units until derived.
    #[serde(default)]
    pub step: Option<String>,
    /// Coarse state inside `step` (D-26).
    #[serde(default)]
    pub state: Option<StepState>,
    /// Parent unit for fan-out children (D-30).
    #[serde(default)]
    pub parent: Option<String>,
    /// Set on a child merged into another unit (D-30); the child is then dropped.
    #[serde(default)]
    pub merged_into: Option<String>,
    /// Free-form fields: acceptance, text, goal, batch, integration, legacy item, ...
    #[serde(default)]
    pub data: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_priority() -> i64 {
    50
}

impl Unit {
    /// Rounds spent on the current rung (D-106): the lifetime `round` less `round_base`, which an
    /// escalation or promotion sets to the round it happened at. The round caps compare this.
    pub fn rung_round(&self) -> u32 {
        self.round.saturating_sub(self.round_base)
    }

    pub fn new(id: impl Into<String>, kind: UnitKind, title: impl Into<String>, now: DateTime<Utc>) -> Unit {
        Unit {
            id: id.into(),
            kind,
            title: title.into(),
            status: UnitStatus::Queued,
            status_reason: String::new(),
            status_since: now,
            tier: None,
            pct: None,
            priority: default_priority(),
            urgent: false,
            ci: false,
            depends_on: vec![],
            lane: None,
            round: 0,
            round_base: 0,
            escalation_level: 0,
            min_strength: None,
            packet_verdict: None,
            file: None,
            account_pin: None,
            failover_account: None,
            resume: None,
            branch: None,
            pipeline: None,
            step: None,
            state: None,
            parent: None,
            merged_into: None,
            data: serde_json::Value::Null,
            created_at: now,
            updated_at: now,
        }
    }

    /// Ledger identity: strips `-portN` aliases (area 04 §1.4).
    pub fn issue_id(&self) -> String {
        issue_id(&self.id)
    }
}

/// `608-port3` -> `608`; any char outside `[A-Za-z0-9_.-]` -> `-`.
pub fn issue_id(id: &str) -> String {
    let re = regex::Regex::new(r"-port\d*$").expect("static regex");
    let base = re.replace(id, "");
    base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResumeRef {
    pub adapter: String,
    pub session: String,
    pub model: String,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub context_tokens: Option<u64>,
}

/// One model session (fix, review, diagnostic, duet call...).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionRecord {
    pub id: i64,
    pub unit: String,
    pub lane: String,
    pub role: LaneRole,
    /// implementation | mechanical | integration | diagnostic | review
    pub purpose: String,
    pub account: Option<String>,
    pub model: String,
    pub adapter: String,
    pub started: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
    /// running | done | refused | limit | transient | killed | driver-error | cancelled
    pub state: String,
    pub rc: Option<i32>,
    pub run_dir: Option<String>,
    pub cost_usd: Option<f64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub pid: Option<u32>,
    pub detail: String,
}

/// Append-only audit log row (DESIGN §5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventRecord {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub kind: EventKind,
    pub lane: Option<String>,
    pub unit: Option<String>,
    pub account: Option<String>,
    pub actor: String,
    pub summary: String,
    pub data: serde_json::Value,
}

impl EventRecord {
    pub fn new(kind: EventKind, actor: &str, summary: impl Into<String>) -> EventRecord {
        EventRecord {
            id: 0,
            at: Utc::now(),
            kind,
            lane: None,
            unit: None,
            account: None,
            actor: actor.to_string(),
            summary: summary.into(),
            data: serde_json::Value::Null,
        }
    }
    pub fn at(mut self, at: DateTime<Utc>) -> Self {
        self.at = at;
        self
    }
    pub fn lane(mut self, lane: impl Into<String>) -> Self {
        self.lane = Some(lane.into());
        self
    }
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }
    pub fn account(mut self, a: impl Into<String>) -> Self {
        self.account = Some(a.into());
        self
    }
    pub fn data(mut self, d: serde_json::Value) -> Self {
        self.data = d;
        self
    }
}

/// One measurement of a quota window. `observed_at` is never refreshed by a cache hit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuotaSample {
    pub account: String,
    pub window: WindowKind,
    pub used_pct: f64,
    pub resets_at: Option<DateTime<Utc>>,
    pub observed_at: DateTime<Utc>,
    /// endpoint | session_log | probe | status_file | command | legacy
    pub source: String,
}

/// A block on an account, per window where it has one (DESIGN §4.3: never global).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountBlock {
    pub account: String,
    pub kind: BlockKind,
    /// Window the block belongs to; a newer sample of this window below the limit clears it.
    pub window: Option<WindowKind>,
    pub until: Option<DateTime<Utc>>,
    pub reason: String,
    pub source: String,
    pub set_at: DateTime<Utc>,
}

/// The rest target of an infrastructure hold (D-162): a machine failure (disk full, read-only file
/// system, out of memory, a stale git lock) pauses every lane's new starts, whatever the account,
/// until the rest clears. Gate `infra_hold`.
pub const INFRA_REST_TARGET: &str = "infra";

/// A model or provider resting after a transient failure (F-097) or retired (F-029).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rest {
    /// model id or `provider:<name>`
    pub target: String,
    pub until: DateTime<Utc>,
    pub reason: String,
}

/// The structured outcome of one dispatch gate (DESIGN §4.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GateResult {
    pub lane: String,
    /// The first gate that failed, or `start` / `running` when nothing blocks.
    pub gate: String,
    pub passed: bool,
    pub reason: String,
    pub until: Option<DateTime<Utc>>,
    /// Exact numbers behind the decision.
    pub evidence: serde_json::Value,
    /// The config key that changes the outcome.
    pub fix_hint: String,
    /// Unit chosen when the lane would start.
    pub unit: Option<String>,
    /// Account the start would use.
    pub account: Option<String>,
}

/// A row of the accepted ledger (ACCEPTED.tsv and friends).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AcceptedRow {
    pub unit: String,
    pub branch: String,
    pub head: String,
    pub verdict: Verdict,
    pub title: String,
    pub reviewer: String,
    pub kind: UnitKind,
    pub ci: bool,
    pub at: DateTime<Utc>,
    pub batch_of: Option<String>,
}

impl AcceptedRow {
    /// TSV line in the Python format, with tabs/newlines in the title sanitised (area 02 §6.8).
    pub fn tsv(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        let head12: String = self.head.chars().take(12).collect();
        let mut rev = format!("reviewed-by:{}", clean(&self.reviewer));
        if let Some(b) = &self.batch_of {
            rev.push_str(&format!(" (batch with {})", clean(b)));
        }
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            clean(&self.unit),
            clean(&self.branch),
            head12,
            self.verdict,
            clean(&self.title),
            rev
        )
    }
}

/// One step attempt on one unit (D-29). Groups the sessions, checks and decisions of that
/// attempt; `record` is the full dossier `record.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunRecord {
    pub id: i64,
    pub unit: String,
    pub pipeline: String,
    pub step: String,
    pub role: String,
    pub agent: String,
    pub lane: Option<String>,
    pub attempt: u32,
    pub started: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
    /// running | done | failed | cancelled
    pub state: String,
    pub outcome: Option<String>,
    pub prompt_sha: Option<String>,
    pub variant: Option<String>,
    pub config_snapshot: Option<String>,
    pub parent_run: Option<i64>,
    pub run_dir: Option<String>,
    pub record: serde_json::Value,
}

/// A run nested under another run (D-29).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunChild {
    pub parent_run: i64,
    pub child_run: i64,
    pub name: String,
    pub mode: String,
    /// kads | native
    pub source: String,
}

/// One decision a role made about a unit (D-29).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionRecord {
    pub id: i64,
    pub unit: String,
    pub run: Option<i64>,
    pub role: String,
    pub model: String,
    pub prompt_sha: Option<String>,
    pub input_ids: Vec<String>,
    pub raw_output: String,
    pub applied: serde_json::Value,
    pub valid: bool,
    pub fallback: bool,
    pub rationale: String,
    pub latency_ms: Option<u64>,
    pub cost_usd: Option<f64>,
    pub at: DateTime<Utc>,
}

/// A record written to a named channel by a producer unit; a fan-out child may be created
/// from it (D-29, D-30).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChannelRecord {
    pub id: i64,
    pub channel: String,
    pub producer_unit: String,
    pub producer_run: Option<i64>,
    pub record: serde_json::Value,
    pub child_unit: Option<String>,
    pub at: DateTime<Utc>,
}

/// A hashed bearer token scoped to one run and step (D-29). The raw token is never stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionToken {
    pub token_hash: String,
    pub run: i64,
    pub unit: String,
    pub step: String,
    pub role: String,
    pub agent: String,
    pub expires: DateTime<Utc>,
    pub revoked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn issue_ids() {
        assert_eq!(issue_id("608-port3"), "608");
        assert_eq!(issue_id("Q050-498.1"), "Q050-498.1");
        assert_eq!(issue_id("a b/c"), "a-b-c");
    }
    #[test]
    fn tsv_sanitises() {
        let r = AcceptedRow {
            unit: "1".into(),
            branch: "bugs/1".into(),
            head: "0123456789abcdef".into(),
            verdict: Verdict::AcceptNote,
            title: "a\tb\nc".into(),
            reviewer: "luna".into(),
            kind: UnitKind::Bug,
            ci: false,
            at: Utc::now(),
            batch_of: None,
        };
        assert_eq!(r.tsv(), "1\tbugs/1\t0123456789ab\tACCEPT-NOTE\ta b c\treviewed-by:luna");
    }
}
