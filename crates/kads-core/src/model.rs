//! Closed enums shared by every crate. String forms are the exact strings the Python
//! pipeline wrote (area 02 §7.1 item 3), so exports and dashboards stay compatible.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

macro_rules! string_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name { $( #[serde(rename = $s)] $var ),+ }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$var),+];
            pub fn as_str(&self) -> &'static str { match self { $($name::$var => $s),+ } }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
        }
        impl FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                let t = s.trim();
                $( if t.eq_ignore_ascii_case($s) { return Ok($name::$var); } )+
                Err(format!("unknown {} '{}' (expected one of: {})", stringify!($name), s,
                    [$($s),+].join(", ")))
            }
        }
    };
}

string_enum!(
    /// What a unit of work is (F-001, F-002). Never inferred from an id prefix (area 04 P14).
    UnitKind {
        Bug => "bug",
        Claim => "claim",
        Feature => "feature",
        Port => "port",
        Integration => "integration",
        TestFix => "test-fix",
        Doctor => "doctor",
    }
);

string_enum!(
    /// Unit state machine (area 07 §3). Infrastructure failures return a unit to the state it
    /// was in with no counter change.
    UnitStatus {
        Waiting => "waiting",
        Queued => "queued",
        Fixing => "fixing",
        Retry => "retry",
        Precheck => "precheck",
        Negctl => "negctl",
        InQa => "in-qa",
        Reviewing => "reviewing",
        FeatureVerify => "feature-verify",
        Rework => "rework",
        Escalated => "escalated",
        Deferred => "deferred",
        Parked => "parked",
        Accepted => "accepted",
        Integrating => "integrating",
        PortPending => "port-pending",
        IntegrationRequest => "integration-request",
        Integrated => "integrated",
        BlockedBuild => "blocked-build",
        BlockedDiagnostic => "blocked-diagnostic",
        Held => "held",
        DriverError => "driver-error",
        NoResult => "no-result",
        BuildFailed => "build-failed",
        FrontierExhausted => "frontier-exhausted",
        HumanQueue => "human-queue",
        Exhausted => "budget-exhausted",
        Dropped => "dropped",
    }
);

impl UnitStatus {
    /// A fix lane may start a session on a unit in this state.
    pub fn is_fix_dispatchable(&self) -> bool {
        matches!(self, UnitStatus::Queued | UnitStatus::Rework | UnitStatus::Retry | UnitStatus::Precheck)
    }
    /// A review lane may start a review on a unit in this state.
    pub fn awaiting_review(&self) -> bool {
        matches!(self, UnitStatus::InQa | UnitStatus::FeatureVerify)
    }
    /// A session or review is running on the unit right now.
    pub fn is_running(&self) -> bool {
        matches!(self, UnitStatus::Fixing | UnitStatus::Reviewing | UnitStatus::Negctl)
    }
    /// Terminal (BP 13 final outcomes plus the explicit dead ends).
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            UnitStatus::Integrated
                | UnitStatus::DriverError
                | UnitStatus::NoResult
                | UnitStatus::Dropped
        )
    }
    /// Work is still owed by the pipeline (used by drain reports and the cohort wait).
    pub fn is_open(&self) -> bool {
        !self.is_final() && !matches!(self, UnitStatus::Accepted | UnitStatus::Integrating)
    }
}

string_enum!(
    /// Which unit kinds a lane takes (DESIGN §3.1).
    LaneKind {
        Feature => "feature",
        Bug => "bug",
        Ci => "ci",
        Integration => "integration",
        Any => "any",
    }
);

impl LaneKind {
    pub fn accepts(&self, kind: UnitKind, ci: bool) -> bool {
        match self {
            LaneKind::Any => true,
            LaneKind::Feature => kind == UnitKind::Feature,
            LaneKind::Bug => matches!(kind, UnitKind::Bug | UnitKind::Claim | UnitKind::TestFix),
            LaneKind::Ci => ci,
            LaneKind::Integration => {
                matches!(kind, UnitKind::Port | UnitKind::Integration | UnitKind::Doctor)
            }
        }
    }
}

string_enum!(
    /// Fix lanes run implementation sessions; review lanes run independent reviews.
    LaneRole {
        Fix => "fix",
        Review => "review",
    }
);

string_enum!(
    /// Coarse state of a unit inside one pipeline step (DESIGN-ROLES §4.3). Derived for classic
    /// units from `UnitStatus` through the pipeline's `[status_map]`.
    StepState {
        Pending => "pending",
        Waiting => "waiting",
        Running => "running",
        Held => "held",
        Done => "done",
        Dropped => "dropped",
        Failed => "failed",
    }
);

string_enum!(
    Effort {
        Low => "low",
        Medium => "medium",
        High => "high",
        Xhigh => "xhigh",
        Max => "max",
    }
);

string_enum!(
    /// Review verdicts (F-155). `QaError` is synthetic: two unusable reviews.
    Verdict {
        Accept => "ACCEPT",
        AcceptNote => "ACCEPT-NOTE",
        AcceptFixed => "ACCEPT-FIXED",
        Confirm => "CONFIRM",
        Rework => "REWORK",
        Dispute => "DISPUTE",
        Reject => "REJECT",
        QaError => "QA-ERROR",
    }
);

impl Verdict {
    pub fn parse_loose(s: &str) -> Option<Verdict> {
        let u = s.trim().to_ascii_uppercase().replace('_', "-");
        Verdict::ALL.iter().copied().find(|v| v.as_str() == u)
    }
    pub fn is_accept(&self) -> bool {
        matches!(self, Verdict::Accept | Verdict::AcceptNote | Verdict::AcceptFixed | Verdict::Confirm)
    }
    pub fn is_rejection(&self) -> bool {
        matches!(self, Verdict::Rework | Verdict::Reject | Verdict::Dispute)
    }
}

string_enum!(
    /// First line of a fixer report (F-111).
    FixerVerdict {
        Implemented => "implemented",
        Fixed => "fixed",
        AlreadyFixed => "already-fixed",
        FalsePositive => "false-positive",
        NeedsContext => "needs-context",
        Blocked => "blocked",
    }
);

string_enum!(
    /// Closed list of blocking categories (F-156; area 02 lists 12 incl. bug-exists, wrong-approach).
    BlockCategory {
        NotFixed => "not-fixed",
        Regression => "regression",
        CrashOrDataLoss => "crash-or-data-loss",
        Realtime => "realtime",
        CiCompile => "ci-compile",
        TestProvesNothing => "test-proves-nothing",
        WeakenedCheck => "weakened-check",
        NewGateItem => "new-gate-item",
        MissingPath => "missing-path",
        OutOfScope => "out-of-scope",
        BugExists => "bug-exists",
        WrongApproach => "wrong-approach",
    }
);

string_enum!(
    /// Packet preparation verdict. Only `Ready` is dispatchable (area 04 §10.5).
    PacketVerdict {
        Ready => "ready",
        AlreadyDone => "already_done",
        NotABug => "not_a_bug",
        NeedsClarification => "needs_clarification",
        Split => "split",
    }
);

string_enum!(
    /// Audit-log event kinds (DESIGN §5).
    EventKind {
        Dispatch => "dispatch",
        Gate => "gate",
        SessionStart => "session_start",
        SessionEnd => "session_end",
        Verdict => "verdict",
        ConfigChange => "config_change",
        ConfigRejected => "config_rejected",
        QuotaSample => "quota_sample",
        Limit => "limit",
        Failover => "failover",
        Operator => "operator",
        UnitStatus => "unit_status",
        Ledger => "ledger",
        Train => "train",
        Stage => "stage",
        Notify => "notify",
        Import => "import",
        Doctor => "doctor",
        Supervisor => "supervisor",
        Housekeeping => "housekeeping",
        Stall => "stall",
        Recovered => "recovered",
        ExternalUsage => "external_usage",
        Rest => "rest",
        FlowDisagreement => "flow_disagreement",
        FlowFault => "flow_fault",
    }
);

string_enum!(
    /// Window kinds probed per account (area 03 §8.3).
    WindowKind {
        FiveHour => "five_hour",
        SevenDay => "seven_day",
        Rolling => "rolling",
        Weekly => "weekly",
        Monthly => "monthly",
    }
);

string_enum!(
    /// What happens when a quota sample is older than `stale_after_s` (DESIGN §4.3). `use_last` (D-81,
    /// owner 2026-11-17) uses the stale sample's numbers as last known, so staleness alone never blocks.
    OnStale {
        AssumeOk => "assume_ok",
        AssumeLimited => "assume_limited",
        UseLast => "use_last",
    }
);

string_enum!(
    /// Kind of an account block (replaces CLAUDE-{BRAKE,LIMIT,INFRA}-UNTIL files).
    BlockKind {
        Brake => "brake",
        Limit => "limit",
        Infra => "infra",
        Reserve => "reserve",
        Identity => "identity",
        Manual => "manual",
    }
);

string_enum!(
    /// Severity for notifications (F-031): only `Pipeline` is sent at once; the rest go to the digest.
    Severity {
        Info => "info",
        Digest => "digest",
        Pipeline => "pipeline",
    }
);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_strings() {
        for s in UnitStatus::ALL {
            assert_eq!(s.as_str().parse::<UnitStatus>().unwrap(), *s);
        }
        assert_eq!(Verdict::parse_loose("accept_note"), Some(Verdict::AcceptNote));
        assert_eq!(Verdict::parse_loose(" accept-fixed "), Some(Verdict::AcceptFixed));
        assert!("nonsense".parse::<LaneKind>().is_err());
    }
    #[test]
    fn parses_uppercase_literals_case_insensitively() {
        assert_eq!("ACCEPT-NOTE".parse::<Verdict>(), Ok(Verdict::AcceptNote));
        assert_eq!("accept-note".parse::<Verdict>(), Ok(Verdict::AcceptNote));
        assert_eq!("  ACCEPT  ".parse::<Verdict>(), Ok(Verdict::Accept));
        assert_eq!("in-qa".parse::<UnitStatus>(), Ok(UnitStatus::InQa));
        assert_eq!("IN-QA".parse::<UnitStatus>(), Ok(UnitStatus::InQa));
        assert!("ACCEPT-SOMETIMES".parse::<Verdict>().is_err());
    }

    #[test]
    fn lane_kind_matching() {
        assert!(LaneKind::Bug.accepts(UnitKind::Claim, false));
        assert!(!LaneKind::Feature.accepts(UnitKind::Bug, false));
        assert!(LaneKind::Ci.accepts(UnitKind::Bug, true));
        assert!(!LaneKind::Ci.accepts(UnitKind::Bug, false));
        assert!(LaneKind::Any.accepts(UnitKind::Doctor, false));
    }
}
