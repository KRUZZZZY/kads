//! accounts.toml: provider accounts (`[[account]]`), their brake periods, and failover edges.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AccountsFile {
    pub account: Vec<Account>,
    pub failover: Vec<FailoverEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    pub provider: String,
    #[serde(default)]
    pub config_dir: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "hundred")]
    pub brake_five_hour_pct: f64,
    #[serde(default = "yes")]
    pub check_config_dir: bool,
    #[serde(default)]
    pub allow_default_dir: bool,
    #[serde(default)]
    pub identity_command: Vec<String>,
    #[serde(default)]
    pub expect_identity: String,
    #[serde(default)]
    pub period: Vec<BrakePeriod>,
    #[serde(default)]
    pub note: String,
}

impl Default for Account {
    fn default() -> Self {
        Account {
            name: String::new(),
            provider: String::new(),
            config_dir: String::new(),
            enabled: true,
            brake_five_hour_pct: 100.0,
            check_config_dir: true,
            allow_default_dir: false,
            identity_command: Vec::new(),
            expect_identity: String::new(),
            period: Vec::new(),
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BrakePeriod {
    /// RFC 3339.
    pub start: String,
    /// RFC 3339.
    pub end: String,
    pub brake_five_hour_pct: f64,
    #[serde(default)]
    pub allow_full_window_ending_at_end: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FailoverEdge {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub note: String,
}

fn yes() -> bool {
    true
}

fn hundred() -> f64 {
    100.0
}
