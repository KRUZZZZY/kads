//! providers.toml: how to reach each provider (`[[provider]]`) and the models it serves (`[[model]]`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProvidersFile {
    pub provider: Vec<Provider>,
    pub model: Vec<ModelCfg>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub name: String,
    /// One of claude | opencode | codex | fake | command.
    pub adapter: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub default_account: Option<String>,
    #[serde(default = "rest_default")]
    pub rest_s: u64,
    #[serde(default = "limited_rest_default")]
    pub limited_rest_s: u64,
    #[serde(default = "first_event_default")]
    pub first_event_s: u64,
    #[serde(default = "quiet_default")]
    pub quiet_s: u64,
    #[serde(default = "long_notice_default")]
    pub long_notice_h: f64,
    #[serde(default = "yes")]
    pub resumable: bool,
    /// Why this provider's command is not verified yet. Empty means verified. A non-empty note makes
    /// `kads doctor` report an info finding for each enabled agent that uses the provider.
    #[serde(default)]
    pub unverified: String,
}

impl Default for Provider {
    fn default() -> Self {
        Provider {
            name: String::new(),
            adapter: String::new(),
            command: Vec::new(),
            env: BTreeMap::new(),
            default_account: None,
            rest_s: 900,
            limited_rest_s: 1800,
            first_event_s: 240,
            quiet_s: 2700,
            long_notice_h: 6.0,
            resumable: true,
            unverified: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelCfg {
    pub id: String,
    pub provider: String,
    #[serde(default)]
    pub context_cap: Option<u64>,
    #[serde(default)]
    pub max_requests: Option<u32>,
    #[serde(default)]
    pub slots: u32,
    #[serde(default)]
    pub slots_by_kind: BTreeMap<String, u32>,
    #[serde(default)]
    pub shared_channel: Option<String>,
    #[serde(default)]
    pub paid: bool,
    #[serde(default)]
    pub cost_cap_usd: Option<f64>,
    #[serde(default)]
    pub price: Option<Price>,
    #[serde(default)]
    pub block: Vec<BlockWindow>,
    #[serde(default)]
    pub lead_min: u32,
    #[serde(default)]
    pub retired: bool,
    #[serde(default)]
    pub family: String,
}

/// USD per million tokens.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BlockWindow {
    #[serde(default = "every_day")]
    pub days: String,
    pub from: String,
    pub to: String,
    #[serde(default = "utc")]
    pub tz: String,
    #[serde(default)]
    pub why: String,
}

impl Default for BlockWindow {
    fn default() -> Self {
        BlockWindow { days: every_day(), from: String::new(), to: String::new(), tz: utc(), why: String::new() }
    }
}

fn yes() -> bool {
    true
}

fn rest_default() -> u64 {
    900
}

fn limited_rest_default() -> u64 {
    1800
}

fn first_event_default() -> u64 {
    240
}

fn quiet_default() -> u64 {
    2700
}

fn long_notice_default() -> f64 {
    6.0
}

fn every_day() -> String {
    "*".into()
}

fn utc() -> String {
    "UTC".into()
}
