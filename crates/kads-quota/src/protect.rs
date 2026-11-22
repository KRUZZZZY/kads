//! Protected hours and the weekly reserve (D-131, D-132).
//!
//! `[[account.protect]]` names recurring hours (for example Mon-Fri 09:00-17:00 Europe/London) in
//! which the owner uses the account by hand. No KADS usage may count in a five-hour window that
//! overlaps one of them, so the owner's own five-hour allowance is untouched. A new session is
//! admitted on such an account at `now`, with `wall` its hard wall-clock limit, only when:
//!
//! - (a) `now` is outside every protected interval;
//! - (b) a five-hour window is active (fresh sample, `resets_at > now`): the session ends before the
//!   window does (`now + wall <= resets_at`) and the window ends by the next protected start;
//! - (c) no window is active: one started now ends by the next protected start (`now + 5h`, or
//!   `now + wall + 5h` for a wall longer than five hours);
//! - (d) the sample is stale or missing: the next protected start is more than `5h + wall` away.
//!
//! `[account.weekly_reserve]` keeps the weekly (`seven_day`) window from running out before the
//! owner's last protected hour ahead of its reset: Reserve(now) = margin + rate x protected hours
//! left before `resets_at`, and a new session is refused once `used_pct >= 100 - reserve`.
//!
//! Everything here up to [`step_weekly_rates`] is pure.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use kads_core::config::{Account, BlockWindow, ConfigSet, WeeklyReserve};
use kads_core::model::WindowKind;
use kads_core::records::{QuotaSample, SessionRecord};
use kads_core::timeutil::{fmt_duration, TimeWindow};
use kads_store::Store;
use serde::{Deserialize, Serialize};

use crate::admit::{older_than, Admit};
use crate::Result;

/// A five-hour window's length.
pub fn five_hours() -> Duration {
    Duration::hours(5)
}

/// The wall assumed for a session whose sandbox sets none (or when the caller does not know it):
/// a full five-hour window, the conservative choice.
pub fn default_wall() -> Duration {
    five_hours()
}

/// kv prefix: `weekly_rate.<account>` holds the latest [`WeeklyRate`] of that account as JSON.
pub const WEEKLY_RATE_KEY_PREFIX: &str = "weekly_rate.";

/// Clean protected days needed before the learned rate replaces the configured floor.
pub const LEARN_MIN_DAYS: usize = 3;

/// How far back the rate is learned.
pub fn learn_span() -> Duration {
    Duration::days(14)
}

/// One `[[account.protect]]` window, parsed, with the text `kads why` shows for it.
#[derive(Debug, Clone)]
pub struct ProtectRule {
    pub window: TimeWindow,
    /// "09:00-17:00 Mon-Fri Europe/London".
    pub text: String,
}

fn rule_text(b: &BlockWindow) -> String {
    let why = if b.why.is_empty() { String::new() } else { format!(" ({})", b.why) };
    format!("{}-{} {} {}{why}", b.from, b.to, b.days, b.tz)
}

/// The account's protect windows that parse (validation refuses the others).
pub fn rules(acct: &Account) -> Vec<ProtectRule> {
    acct.protect
        .iter()
        .filter_map(|b| {
            let window = TimeWindow::parse(&b.days, &b.from, &b.to, &b.tz).ok()?;
            (window.from != window.to).then(|| ProtectRule { window, text: rule_text(b) })
        })
        .collect()
}

/// The protected intervals of all `rules` that overlap `[from, to)`, merged where they touch or
/// overlap, oldest first, unclipped. Each carries the text of the rule it started from.
pub fn intervals(rules: &[ProtectRule], from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<(DateTime<Utc>, DateTime<Utc>, String)> {
    let mut all: Vec<(DateTime<Utc>, DateTime<Utc>, String)> = rules
        .iter()
        .flat_map(|r| r.window.occurrences(from, to).into_iter().map(move |(s, e)| (s, e, r.text.clone())))
        .collect();
    all.sort_by_key(|(s, e, _)| (*s, *e));
    let mut out: Vec<(DateTime<Utc>, DateTime<Utc>, String)> = Vec::new();
    for (s, e, text) in all {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e, text)),
        }
    }
    out
}

/// The merged protected interval containing `t`, if any.
pub fn inside(rules: &[ProtectRule], t: DateTime<Utc>) -> Option<(DateTime<Utc>, DateTime<Utc>, String)> {
    extend(rules, intervals(rules, t, t + Duration::seconds(1)).into_iter().find(|(s, e, _)| *s <= t && t < *e)?)
}

/// The next merged protected interval that starts after `t` (looked for up to 8 days ahead).
pub fn next_interval(rules: &[ProtectRule], t: DateTime<Utc>) -> Option<(DateTime<Utc>, DateTime<Utc>, String)> {
    let first = rules.iter().filter_map(|r| r.window.next_start(t).map(|(s, e)| (s, e, r.text.clone()))).min_by_key(|(s, _, _)| *s)?;
    extend(rules, first)
}

/// `iv` grown over every interval that starts at or before its end (back-to-back windows).
fn extend(rules: &[ProtectRule], mut iv: (DateTime<Utc>, DateTime<Utc>, String)) -> Option<(DateTime<Utc>, DateTime<Utc>, String)> {
    for _ in 0..16 {
        let more = intervals(rules, iv.0, iv.1 + Duration::seconds(1));
        let end = more.iter().filter(|(s, _, _)| *s <= iv.1).map(|(_, e, _)| *e).max().unwrap_or(iv.1);
        if end <= iv.1 {
            break;
        }
        iv.1 = end;
    }
    Some(iv)
}

/// Protected hours between `from` and `to` (merged, clipped).
pub fn protected_hours(rules: &[ProtectRule], from: DateTime<Utc>, to: DateTime<Utc>) -> f64 {
    intervals(rules, from, to)
        .iter()
        .map(|(s, e, _)| ((*e).min(to) - (*s).max(from)).num_seconds().max(0) as f64 / 3600.0)
        .sum::<f64>()
        // An empty f64 sum is -0.0; shown as "-0" without this.
        + 0.0
}

/// `t` in the zone of the first rule, as "Mon 17:00", for `kads why`.
pub fn local_text(rules: &[ProtectRule], t: DateTime<Utc>) -> String {
    match rules.first() {
        Some(r) => t.with_timezone(&r.window.zone.offset_at(t)).format("%a %m-%d %H:%M").to_string(),
        None => t.format("%a %m-%d %H:%M UTC").to_string(),
    }
}

/// The five-hour sample as the protect rule reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FiveHour {
    /// A fresh sample of an active window, resetting at the time given.
    Active(DateTime<Utc>),
    /// A fresh sample and no active window.
    Idle,
    /// No fresh sample.
    Unknown,
}

/// Reads the newest five-hour sample: fresh means observed within `stale_after_s`, whatever the
/// window's `on_stale` (the protect rule never trusts an old number near a protected start).
pub fn read_five_hour(sample: Option<&QuotaSample>, stale_after_s: u64, now: DateTime<Utc>) -> FiveHour {
    let Some(s) = sample.filter(|s| !older_than(now, s.observed_at, stale_after_s)) else {
        return FiveHour::Unknown;
    };
    match s.resets_at {
        Some(r) if r > now => FiveHour::Active(r),
        Some(_) => FiveHour::Idle,
        // No reset time: idle only when nothing is used.
        None if s.used_pct <= 0.0 => FiveHour::Idle,
        None => FiveHour::Unknown,
    }
}

/// The protect verdict for a new session of length up to `wall` at `now`. None: admitted (or no
/// protect windows). Rules (b)-(d) apply only when `now + wall + 5h` reaches the next protected
/// start; before that horizon every start is admitted.
pub fn protect_verdict(rules: &[ProtectRule], five: FiveHour, now: DateTime<Utc>, wall: Duration) -> Option<Admit> {
    if rules.is_empty() {
        return None;
    }
    let verdict = |rule: &str, next_allowed: Option<DateTime<Utc>>, reason: String| Admit::Protected {
        rule: rule.to_string(),
        next_allowed,
        next_allowed_local: next_allowed.map(|t| local_text(rules, t)),
        reason,
    };
    if let Some((_, end, text)) = inside(rules, now) {
        return Some(verdict(&text, Some(end), "inside protected hours".to_string()));
    }
    let (start, end, text) = next_interval(rules, now)?;
    // Outside the horizon: usage at any `t <= now + wall` counts in a window that resets by
    // `t + 5h <= now + wall + 5h`, so with that before the next protected start no window this
    // session touches (or rolls into) can reach it, whatever the five-hour sample says.
    if now + wall + five_hours() <= start {
        return None;
    }
    let start_text = local_text(rules, start);
    let horizon = if wall <= five_hours() { now + five_hours() } else { now + wall + five_hours() };
    match five {
        FiveHour::Active(resets) => {
            if resets > start {
                return Some(verdict(
                    &text,
                    Some(end),
                    format!("the active five-hour window resets {}, after the protected start {start_text}", local_text(rules, resets)),
                ));
            }
            if now + wall > resets {
                // Once the window resets, a session may start if a new window would end in time.
                let next = if resets + (horizon - now) <= start { resets } else { end };
                return Some(verdict(
                    &text,
                    Some(next),
                    format!(
                        "a session (wall {}) would outlast the five-hour window resetting {}",
                        fmt_duration(wall),
                        local_text(rules, resets)
                    ),
                ));
            }
            None
        }
        FiveHour::Idle => (horizon > start).then(|| {
            verdict(
                &text,
                Some(end),
                format!(
                    "no five-hour window is active; one started now would end {}, after the protected start {start_text}",
                    local_text(rules, horizon)
                ),
            )
        }),
        FiveHour::Unknown => (start - now < five_hours() + wall).then(|| {
            verdict(
                &text,
                Some(end),
                format!("no fresh five-hour sample within 5h + wall ({}) of the protected start {start_text}", fmt_duration(wall)),
            )
        }),
    }
}

/// The latest time a session starting at `now` may keep using the account (D-131 backstop). Usage
/// at `t` counts in the window in force: the active one (until it resets), or, with none active,
/// the one the session opens at `now` (until `now + 5h`); either is safe when it ends by the next
/// protected start. Past that, usage at `t` counts in a window that ends by `t + 5h`, so it is safe
/// up to five hours before the protected start: the deadline is never earlier than that, the same
/// horizon as [`protect_verdict`]'s free starts. A time at or before `now` means stop now. None: the
/// account has no protect windows ahead.
pub fn running_deadline(rules: &[ProtectRule], five: FiveHour, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if rules.is_empty() {
        return None;
    }
    if inside(rules, now).is_some() {
        return Some(now);
    }
    let (start, _, _) = next_interval(rules, now)?;
    let free = start - five_hours();
    let window_end = match five {
        FiveHour::Active(resets) => Some(resets),
        FiveHour::Idle => Some(now + five_hours()),
        FiveHour::Unknown => None,
    };
    Some(match window_end {
        Some(end) if end > start => now,
        Some(end) => end.max(free),
        None => free,
    })
}

/// The weekly rate an account's reserve uses, with where it came from (kv `weekly_rate.<account>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeeklyRate {
    /// Weekly percent per protected hour in force.
    pub rate: f64,
    /// `configured`, `floor` (fewer than three clean days: the configured value, or the learned
    /// one when higher) or `learned`.
    pub source: String,
    /// The clean protected days the rate was learned from.
    pub days: Vec<DayRate>,
    pub at: DateTime<Utc>,
}

/// One clean protected interval: the weekly increase per hour across it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayRate {
    pub start: DateTime<Utc>,
    pub from_pct: f64,
    pub to_pct: f64,
    pub hours: f64,
    pub rate: f64,
}

/// p75 with linear interpolation (numpy's default). None for no values.
pub fn p75(values: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let pos = 0.75 * (v.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    Some(v[lo] + (v[hi] - v[lo]) * (pos - lo as f64))
}

/// The sample closest to `t` within 30 minutes.
fn near(samples: &[QuotaSample], t: DateTime<Utc>) -> Option<&QuotaSample> {
    samples
        .iter()
        .filter(|s| (s.observed_at - t).num_seconds().abs() <= 1800)
        .min_by_key(|s| (s.observed_at - t).num_seconds().abs())
}

/// The clean protected days in `[now - 14d, now)`: intervals that ended before `now`, in which no
/// `busy` span (a KADS session on the account) ran, with a weekly sample near the start and one near
/// the end (or, when the probe stopped, the last one inside, if it covers half the interval). An
/// interval across a weekly reset, or whose usage fell, is left out.
pub fn clean_days(rules: &[ProtectRule], samples: &[QuotaSample], busy: &[(DateTime<Utc>, DateTime<Utc>)], now: DateTime<Utc>) -> Vec<DayRate> {
    let mut out = Vec::new();
    for (start, end, _) in intervals(rules, now - learn_span(), now) {
        if end > now || start < now - learn_span() {
            continue;
        }
        if busy.iter().any(|(a, b)| *a < end && *b > start) {
            continue;
        }
        let Some(s0) = near(samples, start) else { continue };
        let s1 = near(samples, end).or_else(|| {
            samples
                .iter()
                .filter(|s| s.observed_at > start && s.observed_at <= end)
                .max_by_key(|s| s.observed_at)
                .filter(|s| (s.observed_at - start) * 2 >= end - start)
        });
        let Some(s1) = s1 else { continue };
        let hours = (s1.observed_at - s0.observed_at).num_seconds() as f64 / 3600.0;
        let same_week = match (s0.resets_at, s1.resets_at) {
            (Some(a), Some(b)) => (a - b).num_seconds().abs() <= 3600,
            _ => true,
        };
        if hours <= 0.0 || !same_week || s1.used_pct < s0.used_pct {
            continue;
        }
        let rate = (s1.used_pct - s0.used_pct) / hours;
        out.push(DayRate { start, from_pct: s0.used_pct, to_pct: s1.used_pct, hours: (hours * 100.0).round() / 100.0, rate: (rate * 1000.0).round() / 1000.0 });
    }
    out
}

/// The rate in force: the configured one without `learn`; with it, the p75 of the clean days once
/// there are three, and before that the configured value as a floor.
pub fn learned_rate(cfg: &WeeklyReserve, days: Vec<DayRate>, now: DateTime<Utc>) -> WeeklyRate {
    if !cfg.learn {
        return WeeklyRate { rate: cfg.per_protected_hour_pct, source: "configured".to_string(), days, at: now };
    }
    let values: Vec<f64> = days.iter().map(|d| d.rate).collect();
    let p = p75(&values);
    let (rate, source) = match p {
        Some(p) if days.len() >= LEARN_MIN_DAYS => (p, "learned"),
        Some(p) => (p.max(cfg.per_protected_hour_pct), "floor"),
        None => (cfg.per_protected_hour_pct, "floor"),
    };
    WeeklyRate { rate: (rate * 1000.0).round() / 1000.0, source: source.to_string(), days, at: now }
}

/// The reserve at `now` for a weekly window resetting at `resets_at`: (reserve %, protected hours left).
pub fn reserve_at(cfg: &WeeklyReserve, rate: f64, rules: &[ProtectRule], now: DateTime<Utc>, resets_at: DateTime<Utc>) -> (f64, f64) {
    let hours = protected_hours(rules, now, resets_at);
    (cfg.margin_pct + rate * hours, hours)
}

/// When a reserve verdict lifts with the usage held at `used`: the first time the protected hours
/// left fall to what the headroom allows, else the weekly reset.
pub fn reserve_lifts_at(cfg: &WeeklyReserve, rate: f64, rules: &[ProtectRule], used: f64, now: DateTime<Utc>, resets_at: DateTime<Utc>) -> DateTime<Utc> {
    let room = 100.0 - used - cfg.margin_pct;
    if room <= 0.0 || rate <= 0.0 {
        return resets_at;
    }
    let allowed = room / rate; // protected hours that may still be left ahead
    let total = protected_hours(rules, now, resets_at);
    let mut drop = total - allowed; // hours that must pass first
    for (s, e, _) in intervals(rules, now, resets_at) {
        let (s, e) = (s.max(now), e.min(resets_at));
        let len = (e - s).num_seconds() as f64 / 3600.0;
        if drop <= len {
            return s + Duration::seconds((drop.max(0.0) * 3600.0).ceil() as i64);
        }
        drop -= len;
    }
    resets_at
}

/// The reserve verdict for the account. None: no reserve, the week has reset, or under it.
pub fn reserve_verdict(acct: &Account, rate: f64, rate_source: &str, seven_day: Option<&QuotaSample>, now: DateTime<Utc>) -> Option<Admit> {
    let cfg = acct.weekly_reserve.as_ref().filter(|r| r.enabled)?;
    let rules = rules(acct);
    let s = seven_day?;
    let resets = s.resets_at.filter(|r| *r > now)?;
    let (reserve, hours) = reserve_at(cfg, rate, &rules, now, resets);
    if s.used_pct < 100.0 - reserve {
        return None;
    }
    // The reserve lifts as protected hours pass, so it lifts inside one: a start waits for its end.
    let lifts = reserve_lifts_at(cfg, rate, &rules, s.used_pct, now, resets);
    let until = inside(&rules, lifts).map_or(lifts, |(_, end, _)| end.min(resets).max(lifts));
    Some(Admit::WeeklyReserve {
        used_pct: s.used_pct,
        reserve_pct: (reserve * 10.0).round() / 10.0,
        rate_pct_h: rate,
        rate_source: rate_source.to_string(),
        protected_hours_left: (hours * 10.0).round() / 10.0,
        resets_at: resets,
        until: Some(until),
    })
}

/// A plain line about the reserve for `kads quota show`: reserve, rate, protected hours left.
pub fn reserve_line(acct: &Account, rate: &WeeklyRate, seven_day: Option<&QuotaSample>, now: DateTime<Utc>) -> Option<String> {
    let cfg = acct.weekly_reserve.as_ref()?;
    let state = if cfg.enabled { "" } else { " (disabled)" };
    let rules = rules(acct);
    let days = if rate.days.is_empty() {
        String::new()
    } else {
        format!(
            "; clean days {}",
            rate.days.iter().map(|d| format!("{} {:.2}", local_text(&rules, d.start), d.rate)).collect::<Vec<_>>().join(", ")
        )
    };
    let head = format!("weekly reserve{state}: rate {:.2}%/protected h ({}{days})", rate.rate, rate.source);
    let Some(resets) = seven_day.and_then(|s| s.resets_at).filter(|r| *r > now) else {
        return Some(format!("{head}; no seven_day reset ahead"));
    };
    let (reserve, hours) = reserve_at(cfg, rate.rate, &rules, now, resets);
    let used = seven_day.map_or(0.0, |s| s.used_pct);
    Some(format!(
        "{head}; {hours:.1} protected h left before the reset {} -> reserve {reserve:.1}% (margin {:.1}%), KADS may use the week to {:.1}% (now {used:.1}%)",
        local_text(&rules, resets),
        cfg.margin_pct,
        (100.0 - reserve).max(0.0),
    ))
}

/// The kv rates, keyed by account.
pub fn load_weekly_rates(store: &Store) -> Result<BTreeMap<String, WeeklyRate>> {
    Ok(store
        .kv_prefix(WEEKLY_RATE_KEY_PREFIX)?
        .into_iter()
        .filter_map(|(key, value)| {
            let account = key.strip_prefix(WEEKLY_RATE_KEY_PREFIX)?.to_string();
            Some((account, serde_json::from_str::<WeeklyRate>(&value).ok()?))
        })
        .collect())
}

/// The rate an account's reserve uses now: the stored one when it is under two days old, else the
/// configured value.
pub fn rate_for(acct: &Account, rates: &BTreeMap<String, WeeklyRate>, now: DateTime<Utc>) -> Option<WeeklyRate> {
    let cfg = acct.weekly_reserve.as_ref()?;
    let stored = rates.get(&acct.name).filter(|r| cfg.learn && now - r.at <= Duration::days(2) && now >= r.at);
    Some(stored.cloned().unwrap_or_else(|| WeeklyRate {
        rate: cfg.per_protected_hour_pct,
        source: if cfg.learn { "floor".to_string() } else { "configured".to_string() },
        days: Vec::new(),
        at: now,
    }))
}

/// The spans of the account's KADS sessions that overlap `[from, now)`.
pub fn busy_spans(sessions: &[SessionRecord], account: &str, now: DateTime<Utc>) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    sessions
        .iter()
        .filter(|s| s.account.as_deref() == Some(account))
        .map(|s| (s.started, s.finished.unwrap_or(now)))
        .collect()
}

/// Learns the weekly rate of every account with a learning reserve and stores it in kv (the
/// quota-probe tick). Returns one line per account whose rate changed source or moved by 0.1.
pub fn step_weekly_rates(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    let accounts: Vec<&Account> = set
        .accounts
        .account
        .iter()
        .filter(|a| a.weekly_reserve.as_ref().is_some_and(|r| r.enabled && r.learn) && !a.protect.is_empty())
        .collect();
    if accounts.is_empty() {
        return Ok(notes);
    }
    let since = now - learn_span() - Duration::days(1);
    // Sessions started up to a day before the span can still run into it.
    let sessions = store.sessions_since(since)?;
    let prev = load_weekly_rates(store)?;
    for acct in accounts {
        let cfg = acct.weekly_reserve.as_ref().expect("filtered");
        let samples = store.samples_since(&acct.name, WindowKind::SevenDay, since)?;
        let days = clean_days(&rules(acct), &samples, &busy_spans(&sessions, &acct.name, now), now);
        let rate = learned_rate(cfg, days, now);
        let changed = prev.get(&acct.name).is_none_or(|p| p.source != rate.source || (p.rate - rate.rate).abs() >= 0.1);
        if changed {
            notes.push(format!("weekly rate {}: {:.2}%/protected h ({}, {} clean day(s))", acct.name, rate.rate, rate.source, rate.days.len()));
        }
        store.kv_set(&format!("{WEEKLY_RATE_KEY_PREFIX}{}", acct.name), &serde_json::to_string(&rate)?, now)?;
    }
    Ok(notes)
}
