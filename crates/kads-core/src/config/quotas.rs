//! quotas.toml: quota defaults, probes (`[[probe]]`), per-window settings (`[[window]]`),
//! the reserve gate and the autoscaler.

use serde::{Deserialize, Serialize};

use crate::model::{OnStale, WindowKind};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct QuotasFile {
    pub defaults: QuotaDefaults,
    pub probe: Vec<Probe>,
    pub window: Vec<WindowCfg>,
    pub reserve: ReserveCfg,
    pub autoscale: AutoscaleCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct QuotaDefaults {
    pub stale_after_s: u64,
    pub on_stale: OnStale,
    pub limit_pct: f64,
    pub poll_s: u64,
    pub max_age_s: u64,
    /// D-112: a window with a brake below 100 or its own `limit_pct` below 100 whose newest sample is
    /// older than this many intervals of its probe (`[[probe]].every`) reads as `assume_limited`
    /// whatever its `on_stale`, and raises one pipeline notice. 0 turns the rule off.
    pub dead_after_polls: u32,
    /// D-110: a plan limit a session reports while every fresh sample of the window it names (or of
    /// every window of the account, when it names none) is below `100 - model_limit_margin_pct` is a
    /// limit of that model, not of the account: the model rests, the account stays admitted.
    pub model_limit_margin_pct: f64,
}

impl Default for QuotaDefaults {
    fn default() -> Self {
        QuotaDefaults {
            stale_after_s: 900,
            on_stale: OnStale::AssumeLimited,
            limit_pct: 100.0,
            poll_s: 300,
            max_age_s: 600,
            dead_after_polls: 3,
            model_limit_margin_pct: 20.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub name: String,
    /// One of command | file | session_log | json-file.
    pub kind: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default = "every_ten_minutes")]
    pub every: String,
    /// kind `json-file` only (D-56): the window the sample is for (`five_hour`, `seven_day`, ...).
    #[serde(default)]
    pub window: String,
    /// kind `json-file` only: JSON pointer to the percent used (0..=100). One of this or
    /// `remaining_pointer` is required.
    #[serde(default)]
    pub used_pointer: String,
    /// kind `json-file` only: JSON pointer to the percent remaining (0..=100); used = 100 - remaining.
    #[serde(default)]
    pub remaining_pointer: String,
    /// kind `json-file` only, optional: JSON pointer to the reset, as epoch seconds or an RFC 3339
    /// (ISO-8601 with a zone) string.
    #[serde(default)]
    pub resets_at_pointer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WindowCfg {
    pub account: String,
    pub window: WindowKind,
    #[serde(default)]
    pub probe: String,
    #[serde(default)]
    pub brake_pct: Option<f64>,
    #[serde(default)]
    pub limit_pct: Option<f64>,
    #[serde(default)]
    pub stale_after_s: Option<u64>,
    #[serde(default)]
    pub on_stale: Option<OnStale>,
    /// Overrides `[defaults].dead_after_polls` for this window (0 turns the rule off for it).
    #[serde(default)]
    pub dead_after_polls: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ReserveCfg {
    pub enabled: bool,
    pub cutoff_pct: f64,
    pub horizon_h: f64,
}

impl Default for ReserveCfg {
    fn default() -> Self {
        ReserveCfg { enabled: false, cutoff_pct: 96.0, horizon_h: 24.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AutoscaleCfg {
    pub enabled: bool,
    pub backlog_slow: u32,
    pub backlog_hold: u32,
}

impl Default for AutoscaleCfg {
    fn default() -> Self {
        AutoscaleCfg { enabled: true, backlog_slow: 12, backlog_hold: 24 }
    }
}

fn every_ten_minutes() -> String {
    "10m".into()
}
