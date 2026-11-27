//! D-176: a session that failed because the host could not reach the provider is `Transient` in
//! every adapter: not a counted attempt, so a home internet outage does not burn units' budgets.
//! The OpenCode line is from `state/runs/new-p16-330.diag.r6/session.log`; the others are the
//! messages each CLI's HTTP stack prints (Anthropic SDK, reqwest, httpx, Node/Bun).

use chrono::Utc;
use kads_adapters::vibe::export_outcome;
use kads_adapters::{Adapter, Caps, ClaudeAdapter, CodexAdapter, OpencodeAdapter, Outcome, StreamState, VibeAdapter};

fn feed(adapter: &dyn Adapter, text: &str) -> StreamState {
    let mut st = StreamState::default();
    for line in text.lines() {
        adapter.on_line(line, &mut st, &Caps::default());
    }
    st
}

fn transient(o: Option<Outcome>) -> String {
    match o {
        Some(Outcome::Transient { reason }) => reason,
        other => panic!("expected Transient, got {other:?}"),
    }
}

const OPENCODE_REFUSED: &str = r#"{"type":"error","timestamp":1795556895956,"sessionID":"ses_x","error":{"type":"unknown","message":"Transport: ECONNREFUSED: Unable to connect. Is the computer able to access the url?"}}"#;

#[test]
fn opencode_connection_refused_from_a_real_log_is_transient() {
    let st = StreamState::default();
    let reason = transient(OpencodeAdapter.detect_limit(1, &st, OPENCODE_REFUSED, 5, &Caps::default()));
    assert!(reason.contains("network unreachable") && reason.contains("ECONNREFUSED"), "{reason}");
}

#[test]
fn opencode_dns_failures_are_transient() {
    let st = StreamState::default();
    for tail in [
        "Error: getaddrinfo ENOTFOUND opencode.ai",
        "error: getaddrinfo EAI_AGAIN api.deepseek.com",
        "TypeError: fetch failed\n  cause: Error: connect ENETUNREACH 1.2.3.4:443",
    ] {
        transient(OpencodeAdapter.detect_limit(1, &st, tail, 5, &Caps::default()));
    }
}

#[test]
fn claude_connection_error_result_is_transient() {
    let adapter = ClaudeAdapter::default();
    let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: Connection error.","session_id":"s1"}"#;
    let st = feed(&adapter, line);
    let reason = transient(adapter.detect_limit(1, &st, line, 30, &Caps::default()));
    assert!(reason.contains("network unreachable"), "{reason}");

    // Plain stderr, no result event.
    let st = StreamState::default();
    let tail = "Unable to connect to API (ConnectionRefused)\n";
    transient(adapter.detect_limit(1, &st, tail, 30, &Caps::default()));
    let tail = "Error: getaddrinfo EAI_AGAIN api.anthropic.com\n";
    transient(adapter.detect_limit(2, &st, tail, 30, &Caps::default()));
}

#[test]
fn codex_dns_and_send_errors_are_transient() {
    let st = StreamState::default();
    for tail in [
        "[2026-11-27T10:00:00] stream error: error sending request for url (https://chatgpt.com/backend-api/codex/responses); retrying 5/5 in 3.2s\nERROR: error sending request for url (https://chatgpt.com/backend-api/codex/responses)",
        "ERROR: dns error: failed to lookup address information: Temporary failure in name resolution",
    ] {
        transient(CodexAdapter.detect_limit(1, &st, tail, 30, &Caps::default()));
    }
}

#[test]
fn vibe_offline_errors_are_transient_with_or_without_an_export() {
    let st = StreamState::default();
    let tail = "Error: httpx.ConnectError: [Errno -3] Temporary failure in name resolution";
    transient(VibeAdapter::default().detect_limit(1, &st, tail, 30, &Caps::default()));

    let export = serde_json::json!({"outcome": "error", "error": {"code": "", "message": "All connection attempts failed"}});
    transient(export_outcome(&export, 1, 600, Utc::now()));
    // A run that succeeded is not turned into a transient by its words.
    assert_eq!(export_outcome(&export, 0, 600, Utc::now()), None);
}

/// Words that only look like the network codes do not count, a clean exit never counts, and the
/// words count only near the end of the tail (the CLI's own last error, not the model's text).
#[test]
fn look_alikes_clean_exits_and_old_text_are_not_network_failures() {
    let st = StreamState::default();
    let caps = Caps::default();
    let tail = "Traceback: FileNotFoundError: no such file\nModuleNotFoundError: No module named lizard";
    assert_eq!(OpencodeAdapter.detect_limit(1, &st, tail, 5, &caps), None);
    assert_eq!(OpencodeAdapter.detect_limit(0, &st, OPENCODE_REFUSED, 5, &caps), None);
    let old = format!("test said ECONNREFUSED\n{}\nfatal: something else", "x".repeat(4000));
    assert!(!matches!(OpencodeAdapter.detect_limit(1, &st, &old, 5, &caps), Some(Outcome::Transient { .. })));
    // Zene's own source prints this (soundio); a session that read it must not look offline.
    let soundio = "fprintf(stderr, \"soundio: unable to connect backend: %s\\n\", soundio_strerror(err));\nfatal: build failed";
    assert!(!matches!(OpencodeAdapter.detect_limit(1, &st, soundio, 5, &caps), Some(Outcome::Transient { .. })));
}

/// A transient is not an attempt (the unit keeps its round and budget; run.rs step 9).
#[test]
fn a_network_transient_does_not_count_as_an_attempt() {
    let st = StreamState::default();
    let o = OpencodeAdapter.detect_limit(1, &st, OPENCODE_REFUSED, 5, &Caps::default()).unwrap();
    assert!(!o.counts_as_attempt());
}
