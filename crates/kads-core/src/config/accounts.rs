//! accounts.toml: provider accounts (`[[account]]`), their brake periods, and failover edges.

use serde::{Deserialize, Serialize};

use super::providers::BlockWindow;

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
    /// Recurring protected hours (D-131): no KADS usage on this account may count in a five-hour
    /// window that overlaps one of them. Same shape as `[[model.block]]`.
    #[serde(default)]
    pub protect: Vec<BlockWindow>,
    /// Weekly reserve to the `seven_day` reset (D-132). Absent: no reserve.
    #[serde(default)]
    pub weekly_reserve: Option<WeeklyReserve>,
    #[serde(default)]
    pub note: String,
}

/// `[account.weekly_reserve]` (D-132): keep enough of the weekly (`seven_day`) window for the owner's
/// own protected hours up to the reset. Reserve(now) = `margin_pct` + rate x protected hours left
/// before the reset; a new session is refused once `used_pct >= 100 - reserve`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct WeeklyReserve {
    pub enabled: bool,
    /// Weekly percent the owner uses per protected hour. With `learn`, the floor until three
    /// clean protected days have been observed.
    pub per_protected_hour_pct: f64,
    pub margin_pct: f64,
    /// Learn the rate (p75 of the weekly increase per protected hour over 14 days, counting only
    /// protected intervals in which no KADS session ran on the account).
    pub learn: bool,
}

/// Default `per_protected_hour_pct` (D-132): the work account's weekly increase per protected hour on
/// the one full clean protected day in the live store (Wed 2026-11-18, 3% -> 22% over 7.94 h =
/// 2.39 %/h; the partial Fri 2026-11-20 gave 1.56 %/h; Thu 2026-11-19 had KADS sessions on work).
pub const DEFAULT_PER_PROTECTED_HOUR_PCT: f64 = 2.4;

impl Default for WeeklyReserve {
    fn default() -> Self {
        WeeklyReserve { enabled: true, per_protected_hour_pct: DEFAULT_PER_PROTECTED_HOUR_PCT, margin_pct: 5.0, learn: true }
    }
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
            protect: Vec::new(),
            weekly_reserve: None,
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
