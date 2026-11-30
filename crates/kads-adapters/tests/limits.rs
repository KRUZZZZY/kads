//! Limit classification from real provider output (WP-B, D-109). The fixtures are lines from the
//! zene instance's run logs: `state/runs/4919.r2/duet/02-worker/session.log:82,84` (Claude, a weekly
//! plan limit reported as HTTP 429) and `state/runs/train-watch-20261120202004-815e/.../session.log`
//! (Codex). The OpenCode lines are quoted from `state/runs/Q050-224.1.*` logs.

use chrono::{DateTime, Datelike, Utc};
use kads_adapters::{Adapter, Caps, ClaudeAdapter, CodexAdapter, OpencodeAdapter, Outcome, StreamState};
use kads_core::model::WindowKind;

const CLAUDE_EVENT_AND_RESULT: &str = include_str!("fixtures/claude-weekly-limit.jsonl");
const CLAUDE_RESULT_ONLY: &str = include_str!("fixtures/claude-weekly-limit-result-only.jsonl");
const CODEX_TAIL: &str = include_str!("fixtures/codex-usage-limit.log");

fn feed(adapter: &dyn Adapter, text: &str) -> StreamState {
    let mut st = StreamState::default();
    for line in text.lines() {
        adapter.on_line(line, &mut st, &Caps::default());
    }
    st
}

fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

/// P0-1: `"api_error_status":429,"api_error":"usage_limit_reached"` with "You've hit your weekly
/// limit · resets Nov 26, 3am" is a plan limit on the seven_day window, not "API error 429: rate
/// limited". The rejected rate-limit event before it keeps its exact reset.
#[test]
fn claude_usage_limit_reached_429_is_a_weekly_plan_limit() {
    let adapter = ClaudeAdapter::default();
    let st = feed(&adapter, CLAUDE_EVENT_AND_RESULT);
    let got = adapter.detect_limit(1, &st, "", 1, &Caps::default());
    let Some(Outcome::Limit { reason, until, window }) = got else { panic!("{got:?}") };
    assert!(reason.starts_with("You've hit your weekly limit"), "{reason}");
    assert_eq!(window, Some(WindowKind::SevenDay));
    // resetsAt 1795662000 from the rejected event = 2026-11-26T03:00:00Z.
    assert_eq!(until, Some(at("2026-11-26T03:00:00Z")));
    assert!(!kads_quota_is_transient(&reason));
}

/// The same result line alone: the window and the reset come from the text.
#[test]
fn claude_result_line_alone_parses_window_and_reset_from_the_words() {
    let adapter = ClaudeAdapter::default();
    let st = feed(&adapter, CLAUDE_RESULT_ONLY);
    let got = adapter.detect_limit(1, &st, "", 1, &Caps::default());
    let Some(Outcome::Limit { window, until, .. }) = got else { panic!("{got:?}") };
    assert_eq!(window, Some(WindowKind::SevenDay));
    let until = until.expect("reset parsed from 'resets Nov 26, 3am (Europe/London)'");
    // The text has no year, so the parser takes the next Nov 26 at or after a day before now (the
    // adapter reads the real clock). Expect the same rule here, so the test does not go stale once
    // Nov 26 2026 has passed. Read in local time: within 14 h of 03:00 UTC whatever the machine's zone.
    let now = Utc::now();
    let this_year = at(&format!("{}-11-26T03:00:00Z", now.year()));
    let expected = if this_year >= now - chrono::Duration::days(1) { this_year } else { at(&format!("{}-11-26T03:00:00Z", now.year() + 1)) };
    assert!((until - expected).num_hours().abs() <= 14, "{until} vs {expected}");
}

/// A plain 429 (no plan words) is a transient rate limit; a 529 is a provider transient.
#[test]
fn claude_plain_429_is_a_rate_limit_and_529_is_transient() {
    let adapter = ClaudeAdapter::default();
    let plain = r#"{"type":"result","is_error":true,"api_error_status":429,"api_error_type":"rate_limit_error","result":"API Error: 429 rate_limit_error"}"#;
    let st = feed(&adapter, plain);
    let got = adapter.detect_limit(1, &st, "", 1, &Caps::default());
    let Some(Outcome::Limit { reason, window: None, until: None }) = got else { panic!("{got:?}") };
    assert!(kads_quota_is_transient(&reason), "{reason}");
    let over = r#"{"type":"result","is_error":true,"api_error_status":529,"result":"API Error: 529 {\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}"}"#;
    let st = feed(&adapter, over);
    assert!(matches!(adapter.detect_limit(1, &st, "", 1, &Caps::default()), Some(Outcome::Transient { .. })));
}

/// Codex: the whole message is kept, so its reset ("try again at Nov 22nd, 2026 9:54 PM") is read.
#[test]
fn codex_usage_limit_keeps_its_reset() {
    let st = StreamState::default();
    let got = CodexAdapter.detect_limit(1, &st, CODEX_TAIL, 1, &Caps::default());
    let Some(Outcome::Limit { reason, until, .. }) = got else { panic!("{got:?}") };
    assert!(reason.contains("try again at Nov 22nd, 2026 9:54 PM"), "{reason}");
    let until = until.expect("reset parsed");
    // D-157: the named reset (Nov 22nd 9:54 PM, local time) moves to the end of its minute; once it
    // has passed (this test runs after it), the limit waits 90 s rather than expiring at once.
    let named = at("2026-11-22T21:54:00Z");
    let now = chrono::Utc::now();
    if now < named - chrono::Duration::hours(14) {
        assert!((until - named).num_hours().abs() <= 14, "{until}");
    } else {
        assert!(until > now + chrono::Duration::seconds(60) && until <= now + chrono::Duration::seconds(95), "{until}");
    }
    // A build log that mentions rate limits is still not a limit.
    assert_eq!(CodexAdapter.detect_limit(1, &st, "compiling rate_limit.rs\nok", 1, &Caps::default()), None);
    // An error line with a plain 429 is a transient rate limit.
    let got = CodexAdapter.detect_limit(1, &st, "ERROR: stream error: 429 Too Many Requests", 1, &Caps::default());
    assert!(matches!(&got, Some(Outcome::Limit { reason, .. }) if kads_quota_is_transient(reason)), "{got:?}");
}

/// OpenCode Go: the window and the relative reset come from the message.
#[test]
fn opencode_go_limit_keeps_window_and_reset() {
    let st = StreamState::default();
    let tail = r#"{"type":"error","error":{"name":"APIError","data":{"message":"GoUsageLimitError: OpenCode Go usage limit reached (monthly, resets in ~12h 37m). To keep going now, turn on Extra Usage"}}}"#;
    let before = Utc::now();
    let got = OpencodeAdapter.detect_limit(1, &st, tail, 1, &Caps::default());
    let Some(Outcome::Limit { window, until, .. }) = got else { panic!("{got:?}") };
    assert_eq!(window, Some(WindowKind::Monthly));
    let secs = (until.unwrap() - before).num_seconds();
    assert!((12 * 3600 + 37 * 60 - 5..=12 * 3600 + 37 * 60 + 60).contains(&secs), "{secs}");
    let coding = "insufficient_balance] Coding Plan quota is exhausted and wallet balance is insufficient. Coding Plan quota resets at 2026-11-17T11:44:24Z; this does not replenish your wallet.";
    let got = OpencodeAdapter.detect_limit(1, &st, coding, 1, &Caps::default());
    assert!(matches!(got, Some(Outcome::Limit { until: Some(u), .. }) if u == at("2026-11-17T11:44:24Z")), "{got:?}");
    // A provider 429 without plan words: a transient rate limit.
    let rl = r#"{"status":429,"response":{"body":"{\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Rate limit exceeded. Please try again later.\"}}"}}"#;
    let got = OpencodeAdapter.detect_limit(1, &st, rl, 1, &Caps::default());
    assert!(matches!(&got, Some(Outcome::Limit { reason, .. }) if kads_quota_is_transient(reason)), "{got:?}");
}

/// D-178: OpenCode's free-model limit says no window or reset in words; the wait is the event's
/// `retryAfterMs`. The real line from a repair-review session (2026-11-27), whose block used to end
/// after the 10-minute fallback.
#[test]
fn opencode_free_limit_takes_its_end_from_retry_after_ms() {
    let st = StreamState::default();
    let tail = r#"{"type":"error","timestamp":1795772898107,"sessionID":"ses_de3982a50ffeFLedBjkxyWRimv","error":{"type":"provider.free-limit","message":"Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models.","status":429,"response":{"body":"{\"type\":\"error\",\"error\":{\"type\":\"FreeUsageLimitError\",\"message\":\"Free usage limit reached. Free models work in OpenCode (https://opencode.ai); subscribe to OpenCode Go to keep going: https://opencode.ai/go\"}}"},"retryAfterMs":51202000}}"#;
    let before = Utc::now();
    let got = OpencodeAdapter.detect_limit(1, &st, tail, 1, &Caps::default());
    let Some(Outcome::Limit { until, reason, .. }) = got else { panic!("{got:?}") };
    assert!(reason.contains("FreeUsageLimitError"), "{reason}");
    let secs = (until.expect("retryAfterMs gives the end") - before).num_seconds();
    assert!((51_202 - 5..=51_202 + 60).contains(&secs), "{secs}");
    // Without the field, nothing is invented: the block keeps no end (the fallback decides).
    let bare = r#"{"type":"error","error":{"type":"provider.free-limit","message":"FreeUsageLimitError"}}"#;
    let got = OpencodeAdapter.detect_limit(1, &st, bare, 1, &Caps::default());
    assert!(matches!(got, Some(Outcome::Limit { until: None, .. })), "{got:?}");
}

/// The classifier `kads_quota::rate_limit::is_transient` uses (kads-quota is not a dependency here).
fn kads_quota_is_transient(reason: &str) -> bool {
    use kads_core::limit_text::{classify, LimitKind};
    matches!(classify(reason), Some(LimitKind::RateLimit | LimitKind::Overloaded))
}

/// A session that hits the 5-hour limit ends with the real result (is_error, usage_limit_reached) and
/// then a second, empty result (is_error false, zero turns) from the CLI's own wrap-up. The second one
/// is not a clean finish: the limit stays the outcome, so the unit is not counted as a no-commit failure
/// (audit 2026-11-28, state/runs/new-p16-104.r1/session.log:207,213,214).
#[test]
fn a_limit_result_followed_by_an_empty_result_is_still_a_limit() {
    let adapter = ClaudeAdapter::default();
    let st = feed(&adapter, include_str!("fixtures/claude-limit-then-empty-result.jsonl"));
    let got = adapter.detect_limit(0, &st, "", 1, &Caps::default());
    let Some(Outcome::Limit { window, .. }) = got else { panic!("{got:?}") };
    assert_eq!(window, Some(WindowKind::FiveHour));
}
