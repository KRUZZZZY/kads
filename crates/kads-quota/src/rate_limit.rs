//! Limits that a session reports (D-98). A provider rate limit (HTTP 429, "rate limited",
//! "overloaded") is transient: the account rests for a short, growing time and a fresh quota
//! sample below every limit lifts it early. A plan usage limit keeps the reset it names.

use chrono::{DateTime, Duration, Utc};
use kads_core::model::{BlockKind, EventKind, WindowKind};
use kads_core::records::{AccountBlock, EventRecord};
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Result;

/// The first rest after a rate limit.
pub const BASE_S: i64 = 600;
/// The longest rest a run of rate limits reaches.
pub const CAP_S: i64 = 7200;
/// Rate limits closer together than this count as one run.
pub const RUN_WINDOW_S: i64 = 3600;

const KV_PREFIX: &str = "ratelimit.";

/// Words of a plan usage limit. They win over the rate-limit words: "rate limit rejected
/// (five_hour)" or "5-hour limit reached" is a real limit with its own reset.
const USAGE_WORDS: &[&str] = &[
    "usage limit",
    "session limit",
    "weekly limit",
    "limit reached",
    "hit your",
    "usage_limit_reached",
    "out of extra usage",
    "rate limit rejected",
    "budget",
];

/// Words of a transient provider rate limit.
const RATE_WORDS: &[&str] = &[
    "429",
    "rate limited",
    "rate-limited",
    "rate_limited",
    "rate_limit_error",
    "too many requests",
    "overloaded",
];

/// True when `reason` is a transient provider rate limit, not a plan usage limit.
pub fn is_transient(reason: &str) -> bool {
    let r = reason.to_lowercase();
    !USAGE_WORDS.iter().any(|w| r.contains(w)) && RATE_WORDS.iter().any(|w| r.contains(w))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Run {
    count: u32,
    last: Option<DateTime<Utc>>,
}

/// The rest for the `n`th rate limit in a run (1-based): 10 min, doubled each time, capped at 2 h.
pub fn backoff_s(n: u32) -> i64 {
    let shift = n.saturating_sub(1).min(16);
    (BASE_S << shift).min(CAP_S)
}

/// Record the limit a session on `account` reported. A transient rate limit with no reset gets
/// a backoff rest (counted per account in kv `ratelimit.<account>`); every other limit is stored as
/// given (the store still refuses an endless, windowless one). Returns the block written.
pub fn record_session_limit(
    store: &Store,
    account: &str,
    reason: &str,
    until: Option<DateTime<Utc>>,
    window: Option<WindowKind>,
    source: &str,
    now: DateTime<Utc>,
) -> Result<AccountBlock> {
    let mut block = AccountBlock {
        account: account.to_string(),
        kind: BlockKind::Limit,
        window,
        until,
        reason: reason.to_string(),
        source: source.to_string(),
        set_at: now,
    };
    if until.is_none() && is_transient(reason) {
        let key = format!("{KV_PREFIX}{account}");
        let prev: Run = store
            .kv_get(&key)?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let in_run = prev.last.is_some_and(|l| now - l <= Duration::seconds(RUN_WINDOW_S));
        let count = if in_run { prev.count.saturating_add(1) } else { 1 };
        store.kv_set(&key, &serde_json::to_string(&Run { count, last: Some(now) })?, now)?;
        let secs = backoff_s(count);
        block.until = Some(now + Duration::seconds(secs));
        block.reason = format!("{reason} (transient: rests {}m, rate limit {count} in a row)", secs / 60);
        store.append_event(
            &EventRecord::new(
                EventKind::Limit,
                source,
                format!("transient rate limit on {account}: resting {}m", secs / 60),
            )
            .at(now)
            .account(account)
            .data(json!({ "transient": true, "run": count, "rest_s": secs, "reason": reason })),
        )?;
    }
    store.set_block(&block)?;
    Ok(block)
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
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_s(1), 600);
        assert_eq!(backoff_s(2), 1200);
        assert_eq!(backoff_s(3), 2400);
        assert_eq!(backoff_s(4), 4800);
        assert_eq!(backoff_s(5), 7200);
        assert_eq!(backoff_s(40), 7200);
    }
}
