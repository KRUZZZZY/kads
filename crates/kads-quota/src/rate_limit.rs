//! Limits that a session reports (D-98, D-110, D-111).
//!
//! What the message says decides, not its HTTP status (`kads_core::limit_text`, D-109):
//!
//! - A **plan limit** ("usage_limit_reached", "You've hit your weekly limit · resets Nov 26, 3am",
//!   "OpenCode Go usage limit reached (monthly, resets in ~12h 37m)") keeps the reset it names (parsed
//!   from the text when the adapter had none). It blocks the **account** for that window, unless the
//!   account's fresh sample of the window (of every window, when it names none) is well below its
//!   limit (`[defaults].model_limit_margin_pct`): then the limit is the **model's** (a per-model plan
//!   limit, such as a Haiku weekly cap while the account is at 44%) and only the model rests, until
//!   the reset (D-110). A `use_last` sample cannot vouch here: only a fresh one can.
//! - A **transient rate limit** (a 429 with no plan words) or a provider **overload** (529,
//!   "overloaded", 5xx) rests the **model** for the `Retry-After` the message carries, else for a
//!   full-jitter backoff counted per (account, model) in kv `ratelimit.<account>.<model>` (D-111).
//!   No account block: other models on the account keep running, and no failover fires.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::limit_text::{self, LimitKind};
use kads_core::model::{BlockKind, EventKind, WindowKind};
use kads_core::records::{AccountBlock, EventRecord, QuotaSample, Rest};
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::admit::{limit_for, older_than};
use crate::Result;

/// The backoff base: the first rest after a rate limit is drawn below this.
pub const BASE_S: i64 = 600;
/// The ceiling a run of rate limits reaches.
pub const CAP_S: i64 = 7200;
/// The shortest rest a jittered draw gives, so a draw near 0 does not retry at once.
pub const MIN_S: i64 = 60;
/// Rate limits closer together than this count as one run.
pub const RUN_WINDOW_S: i64 = 3600;

const KV_PREFIX: &str = "ratelimit.";

/// True when `reason` is a transient provider rate limit or overload, not a plan usage limit.
/// Plan words win over a 429 (D-109).
pub fn is_transient(reason: &str) -> bool {
    matches!(limit_text::classify(reason), Some(LimitKind::RateLimit | LimitKind::Overloaded))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Run {
    count: u32,
    last: Option<DateTime<Utc>>,
}

/// The backoff ceiling for the `n`th rate limit in a run (1-based): 10 min doubled each time, capped
/// at 2 h. The rest itself is a full-jitter draw below it ([`jittered_s`]).
pub fn backoff_s(n: u32) -> i64 {
    let shift = n.saturating_sub(1).min(16);
    (BASE_S << shift).min(CAP_S)
}

/// Full jitter: `min(cap, base * 2^(n-1)) * frac` with `frac` in [0, 1), never below [`MIN_S`].
pub fn jittered_s(n: u32, frac: f64) -> i64 {
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 1.0 };
    ((backoff_s(n) as f64 * frac) as i64).max(MIN_S)
}

/// A uniform draw in [0, 1) from the standard library's randomly keyed hasher (no extra dependency).
pub fn random_frac() -> f64 {
    let mut h = RandomState::new().build_hasher();
    h.write_i64(Utc::now().timestamp_nanos_opt().unwrap_or_default());
    (h.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// One limit a session reported.
#[derive(Debug, Clone)]
pub struct SessionLimit<'a> {
    /// The account the session ran under; `None` for a session with no account.
    pub account: Option<&'a str>,
    /// The model that hit the limit (a duet's worker, not its lead, when the worker hit it).
    pub model: &'a str,
    pub reason: &'a str,
    pub until: Option<DateTime<Utc>>,
    pub window: Option<WindowKind>,
    pub source: &'a str,
    /// The rest for a plan limit that names no reset (the provider's `limited_rest_s`).
    pub fallback_rest_s: u64,
}

/// What [`record_session_limit`] wrote.
#[derive(Debug, Clone, PartialEq)]
pub enum Settled {
    /// The account is blocked for the window: a plan limit its samples do not contradict.
    Account(AccountBlock),
    /// The model rests (`rests` target = the model id).
    Model(Rest),
}

impl Settled {
    pub fn until(&self) -> Option<DateTime<Utc>> {
        match self {
            Settled::Account(b) => b.until,
            Settled::Model(r) => Some(r.until),
        }
    }
}

/// Record the limit a session reported: an account block or a model rest (see the module notes).
/// `draw` is the jitter fraction for a transient rest (pass [`random_frac`]).
pub fn record_session_limit(store: &Store, cfg: &ConfigSet, l: &SessionLimit, draw: f64, now: DateTime<Utc>) -> Result<Settled> {
    // A structured window (a rejected rate-limit event) is a plan limit whatever the words; so is a
    // limit whose words say nothing known (an adapter's own limit pattern matched).
    let kind = match limit_text::classify(l.reason) {
        Some(k) if l.window.is_none() => k,
        _ => LimitKind::Plan,
    };
    if kind != LimitKind::Plan {
        return transient_rest(store, l, draw, now);
    }
    let window = l.window.or_else(|| limit_text::window_of(l.reason));
    let until = l.until.or_else(|| limit_text::reset_of(l.reason, now));
    let fallback = now + Duration::seconds(i64::try_from(l.fallback_rest_s).unwrap_or(i64::MAX));

    let Some(account) = l.account else {
        return rest_model(store, l, until.unwrap_or(fallback), "plan limit (no account)", json!({"scope": "model"}), now);
    };
    let samples = store.latest_samples()?;
    if let Some(why) = model_scoped(cfg, &samples, account, window, now) {
        let data = json!({ "scope": "model", "window": window, "samples": why });
        return rest_model(store, l, until.unwrap_or(fallback), &format!("plan limit of the model, not the account ({why})"), data, now);
    }
    let block = AccountBlock {
        account: account.to_string(),
        kind: BlockKind::Limit,
        window,
        until,
        reason: l.reason.to_string(),
        source: l.source.to_string(),
        set_at: now,
    };
    store.set_block(&block)?;
    Ok(Settled::Account(block))
}

/// Record the limit a subagent or delegate hit in another model's session (D-127): always a rest of
/// that model, never an account block, since the driver kept working on the same account. A plan
/// limit rests the model until its reset (the provider's `limited_rest_s` when none is known); a rate
/// limit or overload (`transient`) rests it with the D-111 backoff.
pub fn record_model_limit(store: &Store, l: &SessionLimit, transient: bool, draw: f64, now: DateTime<Utc>) -> Result<Settled> {
    let kind = match limit_text::classify(l.reason) {
        Some(k) if l.window.is_none() => k,
        _ => LimitKind::Plan,
    };
    if transient || kind != LimitKind::Plan {
        return transient_rest(store, l, draw, now);
    }
    let until = l.until.or_else(|| limit_text::reset_of(l.reason, now));
    let fallback = now + Duration::seconds(i64::try_from(l.fallback_rest_s).unwrap_or(i64::MAX));
    let data = json!({ "scope": "model", "subagent": true, "window": l.window });
    rest_model(store, l, until.unwrap_or(fallback), "plan limit of a subagent's model", data, now)
}

/// The fresh samples that show a plan limit is the model's, or `None` when the account's own
/// numbers do not rule the account out (no fresh sample, a reset one, or one near its limit).
fn model_scoped(cfg: &ConfigSet, samples: &[QuotaSample], account: &str, window: Option<WindowKind>, now: DateTime<Utc>) -> Option<String> {
    let defaults = &cfg.quotas.defaults;
    let windows: Vec<WindowKind> = match window {
        Some(w) => vec![w],
        None => {
            let mut ws: Vec<WindowKind> = cfg.quotas.window.iter().filter(|w| w.account == account).map(|w| w.window).collect();
            ws.extend(samples.iter().filter(|s| s.account == account).map(|s| s.window));
            ws.sort_by_key(|w| w.as_str());
            ws.dedup();
            ws
        }
    };
    if windows.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for w in windows {
        let stale_after_s = cfg
            .quotas
            .window
            .iter()
            .find(|c| c.account == account && c.window == w)
            .and_then(|c| c.stale_after_s)
            .unwrap_or(defaults.stale_after_s);
        let s = samples.iter().find(|s| s.account == account && s.window == w)?;
        if older_than(now, s.observed_at, stale_after_s) || s.resets_at.is_some_and(|r| r <= now) {
            return None;
        }
        if s.used_pct >= limit_for(cfg, account, w) - defaults.model_limit_margin_pct {
            return None;
        }
        parts.push(format!("{w} {}%", s.used_pct));
    }
    Some(parts.join(", "))
}

fn rest_model(store: &Store, l: &SessionLimit, until: DateTime<Utc>, what: &str, mut data: serde_json::Value, now: DateTime<Utc>) -> Result<Settled> {
    let rest = Rest { target: l.model.to_string(), until, reason: format!("{what}: {}", l.reason) };
    store.set_rest(&rest)?;
    data["model"] = json!(l.model);
    data["until"] = json!(until);
    data["reason"] = json!(l.reason);
    let mut ev = EventRecord::new(
        EventKind::Rest,
        l.source,
        format!("rested model {} until {}: {what}", l.model, until.format("%m-%d %H:%M UTC")),
    )
    .at(now)
    .data(data);
    if let Some(a) = l.account {
        ev = ev.account(a);
    }
    store.append_event(&ev)?;
    Ok(Settled::Model(rest))
}

/// A transient rate limit or overload: rest the model for the message's `Retry-After` (or the
/// adapter's own reset), else a full-jitter backoff counted per (account, model).
fn transient_rest(store: &Store, l: &SessionLimit, draw: f64, now: DateTime<Utc>) -> Result<Settled> {
    let key = format!("{KV_PREFIX}{}.{}", l.account.unwrap_or("-"), l.model);
    let prev: Run = store.kv_get(&key)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let in_run = prev.last.is_some_and(|last| now - last <= Duration::seconds(RUN_WINDOW_S));
    let count = if in_run { prev.count.saturating_add(1) } else { 1 };
    store.kv_set(&key, &serde_json::to_string(&Run { count, last: Some(now) })?, now)?;
    let retry_after = l
        .until
        .filter(|u| *u > now)
        .map(|u| (u - now).num_seconds())
        .or_else(|| limit_text::retry_after(l.reason).map(|d| d.num_seconds()));
    let (secs, how) = match retry_after {
        Some(s) => (s.clamp(1, CAP_S), "retry-after"),
        None => (jittered_s(count, draw), "jittered backoff"),
    };
    let until = now + Duration::seconds(secs);
    let what = format!("transient: rests {secs}s ({how}), rate limit {count} in a row");
    let data = json!({ "scope": "model", "transient": true, "run": count, "rest_s": secs, "how": how });
    rest_model(store, l, until, &what, data, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_rate_limits_apart_from_usage_limits() {
        assert!(is_transient("API error 429: rate limited"));
        assert!(is_transient("Overloaded"));
        assert!(is_transient("HTTP 429 Too Many Requests"));
        assert!(!is_transient("You've hit your usage limit; try again at 15:00"));
        assert!(!is_transient("5-hour limit reached"));
        assert!(!is_transient("rate limit rejected (five_hour)"));
        assert!(!is_transient("provider usage limit: quota exceeded"));
        // The exact line of P0-1: a 429 whose words say it is a plan limit.
        assert!(!is_transient("API error 429 usage_limit_reached: You've hit your weekly limit · resets Nov 26, 3am (Europe/London)"));
    }

    #[test]
    fn backoff_ceiling_doubles_and_caps() {
        assert_eq!(backoff_s(1), 600);
        assert_eq!(backoff_s(2), 1200);
        assert_eq!(backoff_s(3), 2400);
        assert_eq!(backoff_s(4), 4800);
        assert_eq!(backoff_s(5), 7200);
        assert_eq!(backoff_s(40), 7200);
    }

    #[test]
    fn full_jitter_stays_within_its_bounds() {
        for n in 1..8 {
            assert_eq!(jittered_s(n, 0.0), MIN_S);
            assert!(jittered_s(n, 0.999_999) < backoff_s(n));
            for i in 0..100 {
                let s = jittered_s(n, f64::from(i) / 100.0);
                assert!((MIN_S..backoff_s(n)).contains(&s), "n {n} draw {i}: {s}");
            }
        }
        for _ in 0..1000 {
            let f = random_frac();
            assert!((0.0..1.0).contains(&f), "{f}");
        }
    }
}
