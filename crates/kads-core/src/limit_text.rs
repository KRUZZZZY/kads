//! Reading a provider's limit message (WP-B, D-109): is it a plan usage limit, a transient rate
//! limit or a provider overload, which window does it name, and when does it reset.
//!
//! The words win over the HTTP status. Claude reports a spent plan as HTTP 429 with
//! `"api_error":"usage_limit_reached"` and the text "You've hit your weekly limit · resets Nov 26,
//! 3am (Europe/London)"; only a 429 without plan words is a transient rate limit. 529, "overloaded"
//! and 5xx are a provider overload.
//!
//! Real messages this module is tested against (state/runs logs of the zene instance):
//! - Claude: `You've hit your weekly limit · resets Nov 26, 3am (Europe/London)`,
//!   `You've hit your 5-hour limit · resets 7:40pm (Europe/London)`, `Claude AI usage limit reached|<epoch>`.
//! - Codex: `You’ve hit your usage limit. Upgrade to Pro (...) or try again at Nov 22nd, 2026 9:54 PM.`
//! - OpenCode Go: `GoUsageLimitError: OpenCode Go usage limit reached (monthly, resets in ~12h 37m)`,
//!   `insufficient_balance] Coding Plan quota is exhausted ... Coding Plan quota resets at 2026-11-17T11:44:24Z`,
//!   and the transient `"status":429 ... "Rate limit exceeded. Please try again later."`.
//!
//! Times without a zone, or with a named zone (the config has no tz database, D-07), are read in
//! the machine's local zone; `UTC`, `GMT` and `Z` are UTC. A reset that names no year is the next
//! one at or after a day before `now`; a time of day alone is the next such time after `now`.

use std::sync::OnceLock;

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use regex::Regex;

use crate::model::WindowKind;

/// What a limit message is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    /// The plan's usage is spent (a window, a balance, a quota). It lasts until its reset.
    Plan,
    /// The provider throttled requests (a 429 with no plan words). Short; back off.
    RateLimit,
    /// The provider is overloaded or failing (529, "overloaded", 5xx). Short; rest the model.
    Overloaded,
}

/// Plan-limit words, checked first. Lower case.
const PLAN_WORDS: &[&str] = &[
    "usage_limit_reached",
    "usage limit",
    "session limit",
    "weekly limit",
    "5-hour limit",
    "monthly limit",
    "hit your",
    "limit reached",
    "out of extra usage",
    "rate limit rejected",
    "gousagelimiterror",
    "freeusagelimiterror",
    "insufficient_balance",
    "coding_plan_exhausted",
    "quota is exhausted",
    "insufficient_quota",
    "credit balance",
    "budget",
];

/// Transient rate-limit words. Lower case. `429` is matched as a whole word.
const RATE_WORDS: &[&str] = &[
    "rate limited",
    "rate-limited",
    "rate_limited",
    "rate limit exceeded",
    "rate_limit_error",
    "too many requests",
];

/// Overload words. Lower case.
const OVERLOAD_WORDS: &[&str] = &[
    "overloaded",
    "service unavailable",
    "bad gateway",
    "gateway timeout",
    "internal server error",
];

/// HTTP statuses of an overloaded or failing provider, matched as whole words.
const OVERLOAD_CODES: &[&str] = &["500", "502", "503", "504", "529"];

fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

/// Classify a limit message: plan words first, then rate-limit words or a 429, then overload words
/// or a 5xx/529. `None` when the text says none of these.
pub fn classify(text: &str) -> Option<LimitKind> {
    let t = text.to_lowercase();
    if PLAN_WORDS.iter().any(|w| t.contains(w)) {
        return Some(LimitKind::Plan);
    }
    let ws = words(&t);
    if RATE_WORDS.iter().any(|w| t.contains(w)) || ws.contains(&"429") {
        return Some(LimitKind::RateLimit);
    }
    if OVERLOAD_WORDS.iter().any(|w| t.contains(w)) || OVERLOAD_CODES.iter().any(|c| ws.contains(c)) {
        return Some(LimitKind::Overloaded);
    }
    None
}

/// The usage window a plan-limit message names, if any.
pub fn window_of(text: &str) -> Option<WindowKind> {
    let t = text.to_lowercase();
    if t.contains("five_hour") || t.contains("5-hour") || t.contains("5 hour") || t.contains("five-hour") || t.contains("session limit") {
        Some(WindowKind::FiveHour)
    } else if t.contains("seven_day") || t.contains("weekly limit") || t.contains("7-day") || t.contains("(weekly") {
        Some(WindowKind::SevenDay)
    } else if t.contains("(monthly") || t.contains("monthly limit") {
        Some(WindowKind::Monthly)
    } else if t.contains("(rolling") || t.contains("rolling limit") {
        Some(WindowKind::Rolling)
    } else {
        None
    }
}

/// A `Retry-After` the message carries ("retry-after: 30", "retry after 30 seconds",
/// "try again in 5 minutes", "resets in ~12h 37m").
pub fn retry_after(text: &str) -> Option<Duration> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)(?:retry[-_ ]after|try again in|resets in|reset in|retry in)\W{0,4}((?:\d+(?:\.\d+)?\s*(?:hours?|hrs?|h|minutes?|mins?|m|seconds?|secs?|s|days?|d)?\s*){1,3})")
            .expect("retry-after regex")
    });
    let caps = re.captures(text)?;
    relative(caps.get(1)?.as_str())
}

/// OpenCode's machine-readable wait in an error event: `"retryAfterMs":51202000` (D-178; the JSON may
/// be escaped inside a log line, `\"retryAfterMs\":...`). `None` when the field is absent or zero.
pub fn retry_after_ms(text: &str) -> Option<Duration> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"retryAfterMs\\?"?\s*:\s*(\d+)"#).expect("retryAfterMs regex"));
    let ms: i64 = re.captures(text)?.get(1)?.as_str().parse().ok()?;
    (ms > 0).then(|| Duration::milliseconds(ms))
}

/// "12h 37m", "30", "5 minutes", "1d 2h": seconds when no unit is given.
fn relative(s: &str) -> Option<Duration> {
    static PART: OnceLock<Regex> = OnceLock::new();
    let re = PART.get_or_init(|| {
        Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*(hours?|hrs?|h|minutes?|mins?|m|seconds?|secs?|s|days?|d)?").expect("duration part regex")
    });
    let mut total = 0.0f64;
    let mut any = false;
    for c in re.captures_iter(s) {
        let n: f64 = c[1].parse().ok()?;
        let unit = c.get(2).map_or("s", |m| m.as_str()).to_lowercase();
        let mult = match unit.chars().next() {
            Some('d') => 86_400.0,
            Some('h') => 3_600.0,
            Some('m') => 60.0,
            _ => 1.0,
        };
        total += n * mult;
        any = true;
    }
    (any && total.is_finite() && total > 0.0).then(|| Duration::milliseconds((total * 1000.0) as i64))
}

/// The reset a limit message names, read in the machine's local zone (see the module notes).
pub fn reset_of(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    reset_of_with(text, now, &local_zone)
}

/// The resolver for a wall-clock time and the zone name the message gave (if any).
pub type ZoneFn = dyn Fn(NaiveDateTime, Option<&str>) -> Option<DateTime<Utc>>;

/// [`reset_of`] with a given zone resolver (tests pass a UTC one).
pub fn reset_of_with(text: &str, now: DateTime<Utc>, zone: &ZoneFn) -> Option<DateTime<Utc>> {
    // Claude's older form: "...usage limit reached|1795662000".
    if let Some((_, rest)) = text.split_once('|') {
        if let Some(secs) = rest.trim().get(..10).and_then(|s| s.parse::<i64>().ok()) {
            if let Some(t) = Utc.timestamp_opt(secs, 0).single() {
                return Some(t);
            }
        }
    }
    if let Some(d) = retry_after(text) {
        return Some(now + d);
    }
    static ANCHOR: OnceLock<Regex> = OnceLock::new();
    let anchor = ANCHOR.get_or_init(|| {
        Regex::new(r"(?i)(?:resets?|try again|retry|available again)(?:\s+(?:at|on|after))?\s*:?\s*").expect("reset anchor regex")
    });
    for m in anchor.find_iter(text) {
        let rest: String = text[m.end()..].chars().take(80).collect();
        if let Some(t) = absolute(&rest, now, zone) {
            return Some(t);
        }
    }
    None
}

fn month_of(name: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let n = name.to_lowercase();
    MONTHS.iter().position(|m| n.starts_with(m)).map(|i| i as u32 + 1)
}

/// `3am`, `7:40pm`, `9:54 PM`, `17:00`.
fn time_of(h: &str, m: Option<&str>, ampm: Option<&str>) -> Option<NaiveTime> {
    let mut hour: u32 = h.parse().ok()?;
    let minute: u32 = m.map_or(Some(0), |m| m.parse().ok())?;
    match ampm.map(str::to_lowercase).as_deref() {
        Some("am") if hour == 12 => hour = 0,
        Some("pm") if hour < 12 => hour += 12,
        _ => {}
    }
    NaiveTime::from_hms_opt(hour, minute, 0)
}

/// The zone the message names in parentheses after the time, e.g. "(Europe/London)".
fn zone_name(rest: &str) -> Option<&str> {
    let open = rest.find('(')?;
    let close = rest[open..].find(')')? + open;
    let name = rest[open + 1..close].trim();
    (!name.is_empty() && !name.contains(' ')).then_some(name)
}

fn absolute(rest: &str, now: DateTime<Utc>, zone: &ZoneFn) -> Option<DateTime<Utc>> {
    let head = rest.trim_start();
    // RFC 3339 / ISO 8601 with a zone.
    if let Some(token) = head.split(|c: char| c.is_whitespace() || c == ';' || c == ')' || c == ',').next() {
        let token = token.trim_end_matches('.');
        if let Ok(t) = DateTime::parse_from_rfc3339(token) {
            return Some(t.with_timezone(&Utc));
        }
    }
    static DATED: OnceLock<Regex> = OnceLock::new();
    let dated = DATED.get_or_init(|| {
        Regex::new(r"(?i)^([A-Za-z]{3,9})\.?\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s+(\d{4}))?,?\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?")
            .expect("dated reset regex")
    });
    static TIMED: OnceLock<Regex> = OnceLock::new();
    let timed = TIMED.get_or_init(|| Regex::new(r"(?i)^(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b").expect("time reset regex"));
    let named = zone_name(head);

    if let Some(c) = dated.captures(head) {
        let month = month_of(&c[1])?;
        let day: u32 = c[2].parse().ok()?;
        let time = time_of(&c[4], c.get(5).map(|m| m.as_str()), c.get(6).map(|m| m.as_str()))?;
        if let Some(year) = c.get(3).and_then(|y| y.as_str().parse::<i32>().ok()) {
            return zone(NaiveDate::from_ymd_opt(year, month, day)?.and_time(time), named);
        }
        // No year: the next such date at or after a day before now.
        let year = now.year();
        for y in [year, year + 1] {
            let Some(date) = NaiveDate::from_ymd_opt(y, month, day) else { continue };
            if let Some(t) = zone(date.and_time(time), named) {
                if t >= now - Duration::days(1) {
                    return Some(t);
                }
            }
        }
        return None;
    }
    if let Some(c) = timed.captures(head) {
        // A bare number needs a clock shape: "3am", "7:40pm" or "17:00", never "5" alone.
        if c.get(2).is_none() && c.get(3).is_none() {
            return None;
        }
        let time = time_of(&c[1], c.get(2).map(|m| m.as_str()), c.get(3).map(|m| m.as_str()))?;
        // The earliest such time after now (less a little slack), whatever the zone's date is.
        let base = now.date_naive();
        return (-1..=1)
            .filter_map(|add| zone((base + Duration::days(add)).and_time(time), named))
            .filter(|t| *t > now - Duration::minutes(5))
            .min();
    }
    None
}


fn is_utc_name(name: Option<&str>) -> bool {
    matches!(name.map(str::to_ascii_uppercase).as_deref(), Some("UTC" | "GMT" | "Z" | "ETC/UTC" | "ETC/GMT"))
}

/// The default resolver: a UTC name is UTC; anything else (no name, or a named zone, which is
/// normally the machine's own) is local time.
pub fn local_zone(t: NaiveDateTime, name: Option<&str>) -> Option<DateTime<Utc>> {
    if is_utc_name(name) {
        return Some(Utc.from_utc_datetime(&t));
    }
    Local.from_local_datetime(&t).earliest().map(|l| l.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(t: NaiveDateTime, _name: Option<&str>) -> Option<DateTime<Utc>> {
        Some(Utc.from_utc_datetime(&t))
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const CLAUDE_WEEKLY: &str = "You've hit your weekly limit · resets Nov 26, 3am (Europe/London)";
    const CLAUDE_FIVE: &str = "You've hit your 5-hour limit · resets 7:40pm (Europe/London)";
    const CODEX: &str = "ERROR: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at Nov 22nd, 2026 9:54 PM.";
    const GO: &str = "GoUsageLimitError: OpenCode Go usage limit reached (monthly, resets in ~12h 37m)";
    const CODING: &str = "insufficient_balance] Coding Plan quota is exhausted and wallet balance is insufficient. Please top up your wallet to continue now. Coding Plan quota resets at 2026-11-17T11:44:24Z; this does not replenish your wallet.";
    const GO_429: &str = r#""status":429,"response":{"body":"{\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Rate limit exceeded. Please try again later.\""#;

    #[test]
    fn retry_after_ms_reads_plain_and_escaped_json() {
        assert_eq!(retry_after_ms(r#"..."retryAfterMs":51202000}}"#), Some(Duration::milliseconds(51_202_000)));
        assert_eq!(retry_after_ms(r#"\"retryAfterMs\": 6502000"#), Some(Duration::milliseconds(6_502_000)));
        assert_eq!(retry_after_ms(r#""retryAfterMs":0"#), None);
        assert_eq!(retry_after_ms("retry after 30s"), None);
    }

    #[test]
    fn plan_words_win_over_the_status() {
        assert_eq!(classify(&format!("API error 429 usage_limit_reached {CLAUDE_WEEKLY}")), Some(LimitKind::Plan));
        for t in [CLAUDE_WEEKLY, CLAUDE_FIVE, CODEX, GO, CODING, "rate limit rejected (five_hour)"] {
            assert_eq!(classify(t), Some(LimitKind::Plan), "{t}");
        }
        assert_eq!(classify("API error 429: rate limited"), Some(LimitKind::RateLimit));
        assert_eq!(classify(GO_429), Some(LimitKind::RateLimit));
        assert_eq!(classify("HTTP 429 Too Many Requests"), Some(LimitKind::RateLimit));
        assert_eq!(classify("API error 529: Overloaded"), Some(LimitKind::Overloaded));
        assert_eq!(classify("upstream 503 Service Unavailable"), Some(LimitKind::Overloaded));
        assert_eq!(classify("compiled 4290 files"), None);
        assert_eq!(classify("all good"), None);
    }

    #[test]
    fn windows_named_by_the_message() {
        assert_eq!(window_of(CLAUDE_WEEKLY), Some(WindowKind::SevenDay));
        assert_eq!(window_of(CLAUDE_FIVE), Some(WindowKind::FiveHour));
        assert_eq!(window_of(GO), Some(WindowKind::Monthly));
        assert_eq!(window_of(CODEX), None);
    }

    #[test]
    fn resets_with_a_date_and_no_year_take_the_next_one() {
        let now = at("2026-11-21T22:21:48Z");
        assert_eq!(reset_of_with(CLAUDE_WEEKLY, now, &utc), Some(at("2026-11-26T03:00:00Z")));
        // Late December: "Jan 2" is next year.
        let dec = at("2026-12-30T10:00:00Z");
        assert_eq!(reset_of_with("hit your weekly limit · resets Jan 2, 3am", dec, &utc), Some(at("2027-01-02T03:00:00Z")));
    }

    #[test]
    fn a_time_of_day_alone_is_the_next_such_time() {
        assert_eq!(reset_of_with(CLAUDE_FIVE, at("2026-11-21T15:00:00Z"), &utc), Some(at("2026-11-21T19:40:00Z")));
        assert_eq!(reset_of_with(CLAUDE_FIVE, at("2026-11-21T21:00:00Z"), &utc), Some(at("2026-11-22T19:40:00Z")));
        assert_eq!(reset_of_with("hit your 5-hour limit · resets 12:40am (UTC)", at("2026-11-21T21:00:00Z"), &utc), Some(at("2026-11-22T00:40:00Z")));
    }

    #[test]
    fn codex_try_again_at_with_ordinal_and_year() {
        assert_eq!(reset_of_with(CODEX, at("2026-11-21T22:00:00Z"), &utc), Some(at("2026-11-22T21:54:00Z")));
    }

    #[test]
    fn relative_and_rfc3339_resets() {
        let now = at("2026-11-15T01:20:48Z");
        assert_eq!(reset_of_with(GO, now, &utc), Some(now + Duration::minutes(12 * 60 + 37)));
        assert_eq!(reset_of_with(CODING, now, &utc), Some(at("2026-11-17T11:44:24Z")));
        assert_eq!(reset_of_with("Claude AI usage limit reached|1795662000", now, &utc), Utc.timestamp_opt(1_795_662_000, 0).single());
        assert_eq!(retry_after("429 Too Many Requests; retry-after: 30"), Some(Duration::seconds(30)));
        assert_eq!(retry_after("please retry after 2 minutes"), Some(Duration::minutes(2)));
        assert_eq!(retry_after("Rate limit exceeded. Please try again later."), None);
        assert_eq!(reset_of_with(GO_429, now, &utc), None);
    }
}
