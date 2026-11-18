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
    #[serde(default)]
    pub note: String,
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
