//! stages.toml: pipeline stages (`[[stage]]`) such as finders, triage, checks and notifiers.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct StagesFile {
    pub stage: Vec<StageCfg>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StageCfg {
    pub name: String,
    /// One of finder | triage | classifier | check | metric | notifier | other.
    pub kind: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub run: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default = "manual")]
    pub schedule: String,
    #[serde(default)]
    pub needs: StageNeeds,
    /// One of log | hold | notify.
    #[serde(default = "log")]
    pub on_fail: String,
    #[serde(default = "hour")]
    pub timeout_s: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct StageNeeds {
    pub gpu: bool,
    pub account: Option<String>,
    pub ram_gb: f64,
}

fn manual() -> String {
    "manual".into()
}

fn log() -> String {
    "log".into()
}

fn hour() -> u64 {
    3600
}
