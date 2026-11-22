//! Account admission (DESIGN 4.3, decision D-02): may a lane start a session on an account now,
//! and if not, which failover account may take it. Every check looks only at the account it is
//! asked about, so a limit on one account never blocks another.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use kads_core::config::quotas::WindowCfg;
use kads_core::config::{Account, BrakePeriod, ConfigSet};
use kads_core::model::{BlockKind, OnStale, WindowKind};
use kads_core::records::{AccountBlock, QuotaSample};
use kads_store::Store;
use serde::{Deserialize, Serialize};

use crate::pace::{load_paces, Pace};
use crate::protect::{self, load_weekly_rates, WeeklyRate};
use crate::Result;

/// kv prefix of the latest external-usage record per (account, window) (D-46).
pub const EXTERNAL_KEY_PREFIX: &str = "external.";

/// A usage jump on one (account, window) that no KADS session explains (D-46): the used
/// percentage rose by more than `[reliability].external_usage_pct` between two samples while the
/// KADS sessions of that account in between were none, or used under 1000 tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalUsage {
    pub account: String,
    pub window: WindowKind,
    /// When the jump was recorded (the newer sample's time).
    pub at: DateTime<Utc>,
    pub from_pct: f64,
    pub to_pct: f64,
    pub delta: f64,
    pub kads_sessions: u32,
    /// The older sample's time: the start of the interval the jump happened in.
    pub since: DateTime<Utc>,
}

/// How far back an external-usage record still explains a brake or limit on its window.
fn explanation_period(window: WindowKind) -> Option<Duration> {
    match window {
        WindowKind::FiveHour => Some(Duration::hours(5)),
        WindowKind::SevenDay => Some(Duration::days(7)),
        _ => None,
    }
}

/// The quota state admission reads: latest sample per (account, window), all blocks, and the
/// latest external-usage record per (account, window).
#[derive(Debug, Clone, Default)]
pub struct QuotaView {
    pub samples: Vec<QuotaSample>,
    pub blocks: Vec<AccountBlock>,
    pub external: Vec<ExternalUsage>,
    /// The latest pace per paced account (D-54). Read by the dispatch `pace` gate.
    pub paces: BTreeMap<String, Pace>,
    /// The learned weekly rate per account with a learning `[account.weekly_reserve]` (D-132).
    pub weekly_rates: BTreeMap<String, WeeklyRate>,
}

impl QuotaView {
    pub fn load(store: &Store) -> Result<QuotaView> {
        let external = store
            .kv_prefix(EXTERNAL_KEY_PREFIX)?
            .into_iter()
            .filter_map(|(_, value)| serde_json::from_str::<ExternalUsage>(&value).ok())
            .collect();
        Ok(QuotaView {
            samples: store.latest_samples()?,
            blocks: store.blocks()?,
            external,
            paces: load_paces(store)?,
            weekly_rates: load_weekly_rates(store)?,
        })
    }

    /// The note a brake or limit on `account`/`window` carries when outside usage explains it:
    /// the newest external-usage record for that window, if it is inside the window's period.
    pub fn external_note(&self, account: &str, window: WindowKind, now: DateTime<Utc>) -> Option<String> {
        let period = explanation_period(window)?;
        let record = self
            .external
            .iter()
            .filter(|e| e.account == account && e.window == window && now - e.at <= period)
            .max_by_key(|e| e.at)?;
        Some(format!(
            "{:+.1}% since {}, {} kads session{}",
            record.delta,
            record.since.format("%H:%M"),
            record.kads_sessions,
            if record.kads_sessions == 1 { "" } else { "s" }
        ))
    }
}

/// The verdict for one account at one moment. Anything but `Ok` keeps the lane off the account.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Admit {
    Ok,
    Unknown,
    Disabled,
    Identity { reason: String },
    Limit { window: Option<WindowKind>, until: Option<DateTime<Utc>>, reason: String },
    Infra { until: Option<DateTime<Utc>> },
    Reserve { until: Option<DateTime<Utc>> },
    Manual { reason: String },
    Stale { window: WindowKind, age_s: i64 },
    Brake { window: WindowKind, used_pct: f64, brake_pct: f64, until: Option<DateTime<Utc>> },
    /// D-131: a new session now could put usage in a five-hour window that overlaps protected hours.
    Protected {
        /// The protect window, "09:00-17:00 Mon-Fri Europe/London".
        rule: String,
        /// The earliest time a start may be admitted again (the end of the protected interval, or
        /// the current window's reset).
        next_allowed: Option<DateTime<Utc>>,
        /// `next_allowed` in the rule's zone, "Mon 11-23 17:00".
        next_allowed_local: Option<String>,
        reason: String,
    },
    /// D-132: the weekly window is inside the reserve kept for the owner's protected hours.
    WeeklyReserve {
        used_pct: f64,
        reserve_pct: f64,
        rate_pct_h: f64,
        /// `configured`, `floor` or `learned`.
        rate_source: String,
        protected_hours_left: f64,
        resets_at: DateTime<Utc>,
        until: Option<DateTime<Utc>>,
    },
}

impl Admit {
    pub fn is_ok(&self) -> bool {
        matches!(self, Admit::Ok)
    }

    /// When the verdict is expected to lift, if the verdict carries a time.
    pub fn until(&self) -> Option<DateTime<Utc>> {
        match self {
            Admit::Limit { until, .. }
            | Admit::Infra { until }
            | Admit::Reserve { until }
            | Admit::Brake { until, .. }
            | Admit::WeeklyReserve { until, .. } => *until,
            Admit::Protected { next_allowed, .. } => *next_allowed,
            _ => None,
        }
    }

    /// One human sentence with the numbers behind the verdict.
    pub fn explain(&self, account: &str) -> String {
        match self {
            Admit::Ok => format!("account {account} admitted"),
            Admit::Unknown => format!("account {account} is not defined in accounts.toml"),
            Admit::Disabled => format!("account {account} is disabled"),
            Admit::Identity { reason } => format!("account {account} identity check failed: {reason}"),
            Admit::Limit { window, until, reason } => {
                let w = window.map_or(String::new(), |w| format!("{w} "));
                format!("account {account} {w}limit: {reason}{}", until_text(until))
            }
            Admit::Infra { until } => {
                format!("account {account} infrastructure block{}", until_text(until))
            }
            Admit::Reserve { until } => format!("account {account} held by reserve gate{}", until_text(until)),
            Admit::Manual { reason } => format!("account {account} manual block: {reason}"),
            Admit::Stale { window, age_s } => {
                if *age_s == i64::MAX {
                    format!("account {account} has no {window} sample (on_stale = assume_limited)")
                } else {
                    format!("account {account} {window} sample is {age_s}s old (on_stale = assume_limited)")
                }
            }
            Admit::Brake { window, used_pct, brake_pct, until } => format!(
                "account {account} {window} at {used_pct}% >= brake {brake_pct}%{}",
                until_text(until)
            ),
            Admit::Protected { rule, next_allowed_local, reason, .. } => {
                let next = next_allowed_local
                    .as_ref()
                    .map_or(String::new(), |t| format!("; next start allowed after {t}"));
                format!("{account} protected {rule}: {reason}{next}")
            }
            Admit::WeeklyReserve { used_pct, reserve_pct, rate_pct_h, rate_source, protected_hours_left, resets_at, until } => {
                format!(
                    "{account} weekly reserve: seven_day at {used_pct}% >= {:.1}% (reserve {reserve_pct}% = margin + {rate_pct_h:.2}%/h ({rate_source}) x {protected_hours_left} protected h left before the reset {}){}",
                    100.0 - reserve_pct,
                    resets_at.format("%m-%d %H:%M UTC"),
                    until.map_or(String::new(), |u| format!("; next start allowed after {}", u.format("%m-%d %H:%M UTC")))
                )
            }
        }
    }
}

impl Admit {
    /// [`Admit::explain`], plus the outside-usage note (D-46) when this is a brake or a limit on a
    /// window whose recent usage jump no KADS session explains. Gate reasons, and so stall
    /// reasons, are built with this.
    pub fn explain_with(&self, account: &str, view: &QuotaView, now: DateTime<Utc>) -> String {
        let base = self.explain(account);
        let (window, what) = match self {
            Admit::Brake { window, .. } => (*window, "brake tripped"),
            Admit::Limit { window: Some(window), .. } => (*window, "limit reached"),
            _ => return base,
        };
        match view.external_note(account, window, now) {
            Some(note) => format!("{base} \u{2014} {what} by usage not attributed to kads sessions ({note})"),
            None => base,
        }
    }
}

fn until_text(until: &Option<DateTime<Utc>>) -> String {
    until.map_or(String::new(), |u| format!(" until {}", u.format("%m-%d %H:%M UTC")))
}

/// `until` is None (no end) or later than `now`.
fn is_active(until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match until {
        None => true,
        Some(u) => u > now,
    }
}

/// The active block of `kind` that lasts longest (no end counts as longest).
fn latest_active<'a>(mine: &[&'a AccountBlock], kind: BlockKind, now: DateTime<Utc>) -> Option<&'a AccountBlock> {
    mine.iter()
        .copied()
        .filter(|b| b.kind == kind && is_active(b.until, now))
        .max_by_key(|b| (b.until.is_none(), b.until))
}

/// The limit for a window: the window's own `limit_pct`, else the defaults.
pub(crate) fn limit_for(cfg: &ConfigSet, account: &str, window: WindowKind) -> f64 {
    cfg.quotas
        .window
        .iter()
        .find(|w| w.account == account && w.window == window)
        .and_then(|w| w.limit_pct)
        .unwrap_or(cfg.quotas.defaults.limit_pct)
}

/// The note for a window whose latest sample is stale and whose `on_stale` is `use_last`: the sample
/// still decides the limit and the brake, and the note says so. None when the window is fresh, is
/// not `use_last`, or has no sample.
pub fn stale_used_note(cfg: &ConfigSet, view: &QuotaView, account: &str, window: WindowKind, now: DateTime<Utc>) -> Option<String> {
    let defaults = &cfg.quotas.defaults;
    let w = cfg.quotas.window.iter().find(|w| w.account == account && w.window == window)?;
    let on_stale = w.on_stale.unwrap_or(defaults.on_stale);
    if on_stale != OnStale::UseLast {
        return None;
    }
    let stale_after_s = w.stale_after_s.unwrap_or(defaults.stale_after_s);
    let latest = view
        .samples
        .iter()
        .filter(|s| s.account == account && s.window == window)
        .max_by_key(|s| s.observed_at)?;
    if !older_than(now, latest.observed_at, stale_after_s) {
        return None;
    }
    let age_m = (now - latest.observed_at).num_minutes();
    Some(format!("stale sample (age {age_m}m) used as last known"))
}

/// A window whose probe has stopped (D-112): see [`dead_window`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeadWindow {
    /// Age of the newest sample, in seconds.
    pub age_s: i64,
    /// The age past which the probe counts as dead: `dead_after_polls` x the probe's `every`.
    pub after_s: i64,
    /// The probe that feeds the window.
    pub probe: String,
}

/// The window's brake or limit is below 100, so a missing reading could let a session past it.
fn guarded(acct: &Account, w: &WindowCfg, now: DateTime<Utc>) -> bool {
    let below = |v: Option<f64>| v.is_some_and(|v| v < 100.0);
    below(w.brake_pct)
        || below(w.limit_pct)
        || (w.window == WindowKind::FiveHour
            && (acct.brake_five_hour_pct < 100.0 || active_period(acct, now).is_some() || !acct.protect.is_empty()))
        || (w.window == WindowKind::SevenDay && acct.weekly_reserve.as_ref().is_some_and(|r| r.enabled))
}

/// D-112: a guarded window (a brake or its own limit below 100) whose newest sample is older than
/// `dead_after_polls` intervals of the window's probe. Its `on_stale` no longer applies: it reads as
/// `assume_limited`, so a stopped usage monitor cannot leave a brake blind. `None` when the rule is off
/// (0), the window names no probe, the probe's `every` does not parse, or the window has no sample yet.
pub fn dead_window(cfg: &ConfigSet, acct: &Account, w: &WindowCfg, newest: Option<&QuotaSample>, now: DateTime<Utc>) -> Option<DeadWindow> {
    let polls = w.dead_after_polls.unwrap_or(cfg.quotas.defaults.dead_after_polls);
    if polls == 0 || !guarded(acct, w, now) {
        return None;
    }
    let probe = cfg.quotas.probe.iter().find(|p| p.name == w.probe)?;
    let every = kads_core::timeutil::parse_duration(&probe.every).ok()?.num_seconds();
    let after_s = every.saturating_mul(i64::from(polls));
    let newest = newest?;
    let age_s = (now - newest.observed_at).num_seconds();
    (after_s > 0 && age_s > after_s).then(|| DeadWindow { age_s, after_s, probe: probe.name.clone() })
}

/// Every dead window of every enabled account (D-112), for the pipeline notice.
pub fn dead_windows(cfg: &ConfigSet, view: &QuotaView, now: DateTime<Utc>) -> Vec<(String, WindowKind, DeadWindow)> {
    let mut out = Vec::new();
    for w in &cfg.quotas.window {
        let Some(acct) = cfg.account(&w.account).filter(|a| a.enabled) else { continue };
        let newest = view
            .samples
            .iter()
            .filter(|s| s.account == w.account && s.window == w.window)
            .max_by_key(|s| s.observed_at);
        if let Some(dead) = dead_window(cfg, acct, w, newest, now) {
            out.push((w.account.clone(), w.window, dead));
        }
    }
    out
}

/// True when `observed` is more than `secs` before `now`.
pub(crate) fn older_than(now: DateTime<Utc>, observed: DateTime<Utc>, secs: u64) -> bool {
    let limit_ms = i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX);
    (now - observed).num_milliseconds() > limit_ms
}

fn period_bounds(p: &BrakePeriod) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let start = DateTime::parse_from_rfc3339(&p.start).ok()?.with_timezone(&Utc);
    let end = DateTime::parse_from_rfc3339(&p.end).ok()?.with_timezone(&Utc);
    Some((start, end))
}

/// The account period in force at `now`, if any.
fn active_period(acct: &Account, now: DateTime<Utc>) -> Option<&BrakePeriod> {
    acct.period.iter().find(|p| match period_bounds(p) {
        Some((start, end)) => start <= now && now < end,
        None => false,
    })
}

/// The brake a period sets on the five-hour window: none (100) when the window ends at or before
/// the period's end and the period allows a full window, else the period's own brake.
fn period_brake(p: &BrakePeriod, sample: &QuotaSample) -> f64 {
    let end = period_bounds(p).map(|(_, end)| end);
    let full_window = p.allow_full_window_ending_at_end
        && end.is_some_and(|end| sample.resets_at.is_some_and(|r| r <= end));
    if full_window {
        100.0
    } else {
        p.brake_five_hour_pct
    }
}

/// The brake in force for one window at `now`, given the latest sample. Precedence (five_hour
/// only): an active account period wins over everything, else the window's own `brake_pct`, else
/// the account's `brake_five_hour_pct`. Other windows use only their own `brake_pct`.
fn window_brake(
    acct: &Account,
    window: WindowKind,
    own: Option<f64>,
    sample: &QuotaSample,
    now: DateTime<Utc>,
) -> Option<f64> {
    if window != WindowKind::FiveHour {
        return own;
    }
    if let Some(p) = active_period(acct, now) {
        return Some(period_brake(p, sample));
    }
    Some(own.unwrap_or(acct.brake_five_hour_pct))
}

/// Admission for one account. `urgent` lifts the brake but not a limit, a stale sample or a block.
/// A session's wall is not known here, so the protect rule (D-131) assumes a full five hours; the
/// dispatcher calls [`admit_session`] with the lane's wall.
pub fn admit(cfg: &ConfigSet, view: &QuotaView, account: &str, urgent: bool, now: DateTime<Utc>) -> Admit {
    admit_session(cfg, view, account, urgent, now, protect::default_wall())
}

/// [`admit`] for a session whose hard wall-clock limit is `wall` (D-131).
pub fn admit_session(cfg: &ConfigSet, view: &QuotaView, account: &str, urgent: bool, now: DateTime<Utc>, wall: Duration) -> Admit {
    let Some(acct) = cfg.account(account) else {
        return Admit::Unknown;
    };
    if !acct.enabled {
        return Admit::Disabled;
    }
    let mine: Vec<&AccountBlock> = view.blocks.iter().filter(|b| b.account == account).collect();

    if let Some(b) = mine.iter().find(|b| b.kind == BlockKind::Identity) {
        return Admit::Identity { reason: b.reason.clone() };
    }
    if let Some(b) = latest_active(&mine, BlockKind::Limit, now) {
        return Admit::Limit { window: b.window, until: b.until, reason: b.reason.clone() };
    }
    if let Some(b) = latest_active(&mine, BlockKind::Infra, now) {
        return Admit::Infra { until: b.until };
    }
    if let Some(b) = latest_active(&mine, BlockKind::Reserve, now) {
        return Admit::Reserve { until: b.until };
    }
    if let Some(b) = latest_active(&mine, BlockKind::Manual, now) {
        return Admit::Manual { reason: b.reason.clone() };
    }

    let defaults = &cfg.quotas.defaults;
    // Hard verdicts (stale-as-limited, limit) return at once; a brake is held back so that a
    // hard verdict on a later window still wins over it.
    let mut brake: Option<Admit> = None;
    for w in cfg.quotas.window.iter().filter(|w| w.account == account) {
        let stale_after_s = w.stale_after_s.unwrap_or(defaults.stale_after_s);
        let on_stale = w.on_stale.unwrap_or(defaults.on_stale);
        let newest = view
            .samples
            .iter()
            .filter(|s| s.account == account && s.window == w.window)
            .max_by_key(|s| s.observed_at);
        // D-112: a guarded window whose probe has stopped reads as limited, whatever its on_stale.
        if let Some(dead) = dead_window(cfg, acct, w, newest, now) {
            return Admit::Stale { window: w.window, age_s: dead.age_s };
        }
        // D-112: a sample whose window has reset since says nothing about the window now.
        let latest = newest.filter(|s| !s.resets_at.is_some_and(|r| r <= now));
        // `use_last` (D-81) reads the latest sample whatever its age: staleness alone never blocks.
        let fresh = latest.filter(|s| on_stale == OnStale::UseLast || !older_than(now, s.observed_at, stale_after_s));
        let Some(s) = fresh else {
            if on_stale == OnStale::AssumeLimited {
                let age_s = latest.map_or(i64::MAX, |s| (now - s.observed_at).num_seconds());
                return Admit::Stale { window: w.window, age_s };
            }
            continue;
        };

        let limit = w.limit_pct.unwrap_or(defaults.limit_pct);
        if s.used_pct >= limit {
            return Admit::Limit {
                window: Some(w.window),
                until: s.resets_at,
                reason: format!("sample at {}%", s.used_pct),
            };
        }

        let brake_pct = window_brake(acct, w.window, w.brake_pct, s, now);
        if let Some(b) = brake_pct {
            if !urgent && b < 100.0 && s.used_pct >= b && brake.is_none() {
                brake = Some(Admit::Brake {
                    window: w.window,
                    used_pct: s.used_pct,
                    brake_pct: b,
                    until: s.resets_at,
                });
            }
        }
    }
    // D-131 / D-132: protected hours and the weekly reserve. Neither is lifted by urgency.
    if let Some(v) = protect_and_reserve(cfg, view, acct, now, wall) {
        return v;
    }
    brake.unwrap_or(Admit::Ok)
}

/// The protect verdict (D-131), else the weekly-reserve verdict (D-132), for a session of `wall`.
fn protect_and_reserve(cfg: &ConfigSet, view: &QuotaView, acct: &Account, now: DateTime<Utc>, wall: Duration) -> Option<Admit> {
    let newest = |window: WindowKind| {
        view.samples
            .iter()
            .filter(|s| s.account == acct.name && s.window == window)
            .max_by_key(|s| s.observed_at)
    };
    let rules = protect::rules(acct);
    if !rules.is_empty() {
        let stale_after_s = cfg
            .quotas
            .window
            .iter()
            .find(|w| w.account == acct.name && w.window == WindowKind::FiveHour)
            .and_then(|w| w.stale_after_s)
            .unwrap_or(cfg.quotas.defaults.stale_after_s);
        let five = protect::read_five_hour(newest(WindowKind::FiveHour), stale_after_s, now);
        if let Some(v) = protect::protect_verdict(&rules, five, now, wall) {
            return Some(v);
        }
    }
    let rate = protect::rate_for(acct, &view.weekly_rates, now)?;
    protect::reserve_verdict(acct, rate.rate, &rate.source, newest(WindowKind::SevenDay), now)
}

/// The account a lane's session starts on, and why.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountChoice {
    pub account: String,
    pub via_failover: bool,
    pub admit: Admit,
    pub primary: String,
    pub primary_admit: Admit,
    /// When the primary is quota-blocked: every failover target that was tried and refused, with
    /// its verdict (D-130). `kads why` names them, so a lane held by a protected target says so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_refusals: Vec<(String, Admit)>,
}

/// Verdicts a failover can route around. Unknown, disabled, identity and manual are not quota.
/// A transient rate-limit block (no window, D-98) is not either (D-110): it lifts in minutes.
pub fn is_quota_block(a: &Admit) -> bool {
    match a {
        Admit::Limit { window: None, reason, .. } => !crate::rate_limit::is_transient(reason),
        Admit::Limit { .. }
        | Admit::Brake { .. }
        | Admit::Stale { .. }
        | Admit::Infra { .. }
        | Admit::Reserve { .. }
        | Admit::Protected { .. }
        | Admit::WeeklyReserve { .. } => true,
        _ => false,
    }
}

/// DESIGN 4.3 / D-02, as changed by D-130: the account is chosen afresh at every session start.
/// The lane's account is used whenever it is admitted; only while it is quota-blocked does a start
/// go to the first failover target that is admitted. `unit.account_pin` and `unit.failover_account`
/// are history and are never consulted, so a unit that once ran on the failover account goes back
/// to the lane's account as soon as that account is available again. A running session is never
/// moved. Assumes a five-hour session wall (see [`choose_account_session`]).
pub fn choose_account(cfg: &ConfigSet, view: &QuotaView, lane_account: &str, urgent: bool, now: DateTime<Utc>) -> AccountChoice {
    choose_account_session(cfg, view, lane_account, urgent, now, protect::default_wall())
}

/// [`choose_account`] for a session whose hard wall-clock limit is `wall` (D-131).
pub fn choose_account_session(
    cfg: &ConfigSet,
    view: &QuotaView,
    lane_account: &str,
    urgent: bool,
    now: DateTime<Utc>,
    wall: Duration,
) -> AccountChoice {
    let primary_admit = admit_session(cfg, view, lane_account, urgent, now, wall);
    let mut choice = AccountChoice {
        account: lane_account.to_string(),
        via_failover: false,
        admit: primary_admit.clone(),
        primary: lane_account.to_string(),
        primary_admit: primary_admit.clone(),
        failover_refusals: Vec::new(),
    };
    if primary_admit.is_ok() || !is_quota_block(&primary_admit) {
        return choice;
    }
    for edge in cfg.accounts.failover.iter().filter(|e| e.from == lane_account) {
        let verdict = admit_session(cfg, view, &edge.to, urgent, now, wall);
        if verdict.is_ok() {
            choice.account = edge.to.clone();
            choice.via_failover = true;
            choice.admit = verdict;
            choice.failover_refusals.clear();
            return choice;
        }
        choice.failover_refusals.push((edge.to.clone(), verdict));
    }
    choice
}
