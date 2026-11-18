//! accounts.toml: provider accounts (`[[account]]`), their brake periods, and failover edges.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AccountsFile {
    pub account: Vec<Account>,
    pub failover: Vec<FailoverEdge>,
    /// Prepaid budgets (stream/observe): spend on an account since a date against a sum. When the
    /// spend reaches it, the supervisor blocks the account (its lanes stop with the reason).
    pub budget: Vec<Budget>,
}

/// `[[budget]]`: a prepaid balance on one account. Spend is the sessions' reported cost; a session
/// that reports none (OpenCode Go reports 0) is priced from its tokens at `price_input` and
/// `price_output` (USD per million tokens), else from its model's `[model.price]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub account: String,
    /// The balance in USD.
    pub usd: f64,
    /// Spend counts from this time: RFC 3339 or a date (YYYY-MM-DD, midnight UTC).
    pub since: String,
    #[serde(default)]
    pub price_input: f64,
    #[serde(default)]
    pub price_output: f64,
    /// Warn (once) when the spend passes this share of `usd`, in percent. 0 = no warning.
    #[serde(default = "eighty")]
    pub warn_pct: f64,
    #[serde(default)]
    pub note: String,
}

fn eighty() -> f64 {
    80.0
}

impl Budget {
    /// `since` as an instant, or None when it does not parse.
    pub fn since_utc(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let t = self.since.trim();
        if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
            return Some(d.with_timezone(&chrono::Utc));
        }
        chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .map(|n| n.and_utc())
    }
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
