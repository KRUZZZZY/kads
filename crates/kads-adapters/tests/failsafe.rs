//! How the real harness adapters end a session that cannot do its work (stream/harness): a refused
//! login, a plan limit, an unknown model id, a program that cannot start, and a wall-clock timeout.
//! Each must end in a state the job can act on (account error, limit, refusal with the CLI's words,
//! spawn error, stall), never as a completed session. The CLIs are stood in for by tiny `sh` scripts
//! that print what the real CLI prints; no model is called.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Instant;

use kads_adapters::{
    run, AccountSpec, AdapterError, Caps, CancelToken, ClaudeAdapter, CodexAdapter, Outcome, SessionRequest, StopReason,
};
use kads_core::model::LaneRole;
use tempfile::TempDir;

fn fast_kill() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::env::set_var("KADS_TEST_FAST_KILL", "1"));
}

fn script(dir: &TempDir, name: &str, body: &str) -> String {
    let path = dir.path().join(name);
    fs::write(&path, format!("{body}\n")).unwrap();
    path.display().to_string()
}

fn account(dir: &Path) -> AccountSpec {
    let config = dir.join("claude-config");
    fs::create_dir_all(&config).unwrap();
    AccountSpec {
        name: "work".into(),
        config_dir: config,
        allow_default_dir: false,
        check_config_dir: true,
        identity_command: Vec::new(),
        expect_identity: String::new(),
    }
}

/// A request whose command is a template (`{model}` in it), so the adapter adds no tail of its own.
fn request(dir: &TempDir, script: &str, caps: Caps) -> SessionRequest {
    fast_kill();
    SessionRequest {
        unit: "u".into(),
        lane: "l".into(),
        role: LaneRole::Fix,
        purpose: "test".into(),
        model: "claude-nope".into(),
        effort: None,
        prompt: "hello".into(),
        cwd: dir.path().to_path_buf(),
        run_dir: dir.path().join("run"),
        write: true,
        resume: None,
        account: Some(account(dir.path())),
        caps,
        env: BTreeMap::new(),
        command: vec!["/bin/sh".into(), script.into(), "{model}".into()],
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

#[test]
fn claude_an_expired_login_is_an_account_error_naming_the_cli_message() {
    let dir = TempDir::new().unwrap();
    let s = script(
        &dir,
        "login.sh",
        r#"echo '{"type":"result","subtype":"success","is_error":true,"result":"OAuth token has expired. Please run /login","usage":{"output_tokens":0},"total_cost_usd":0}'
exit 1"#,
    );
    let err = run(&ClaudeAdapter::default(), &request(&dir, &s, Caps::default()), &CancelToken::default()).unwrap_err();
    match err {
        AdapterError::AccountMismatch(msg) => {
            assert!(msg.starts_with("account work: login refused"), "{msg}");
            assert!(msg.contains("OAuth token has expired"), "{msg}");
        }
        other => panic!("expected an account error, got {other:?}"),
    }
}

#[test]
fn claude_a_plan_limit_message_is_a_limit_with_its_reset_time() {
    let dir = TempDir::new().unwrap();
    let s = script(
        &dir,
        "limit.sh",
        r#"echo '{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1795000000","usage":{"output_tokens":0},"total_cost_usd":0}'
exit 1"#,
    );
    let res = run(&ClaudeAdapter::default(), &request(&dir, &s, Caps::default()), &CancelToken::default()).unwrap();
    match &res.outcome {
        Outcome::Limit { reason, until, .. } => {
            assert!(reason.contains("usage limit reached"), "{reason}");
            assert_eq!(until.map(|u| u.timestamp()), Some(1_795_000_000));
        }
        other => panic!("expected a limit, got {other:?}"),
    }
    assert!(!res.outcome.counts_as_attempt());
}

#[test]
fn claude_an_unknown_model_is_a_refusal_carrying_the_cli_words() {
    let dir = TempDir::new().unwrap();
    let s = script(
        &dir,
        "model.sh",
        r#"echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"There's an issue with the selected model ($1). It may not exist or you may not have access to it.\",\"usage\":{\"output_tokens\":0},\"total_cost_usd\":0}"
exit 1"#,
    );
    let res = run(&ClaudeAdapter::default(), &request(&dir, &s, Caps::default()), &CancelToken::default()).unwrap();
    match &res.outcome {
        Outcome::Refused { reason, .. } => assert!(reason.contains("selected model (claude-nope)"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(!res.outcome.counts_as_attempt());
}

#[test]
fn codex_a_refused_login_is_an_account_error() {
    let dir = TempDir::new().unwrap();
    let s = script(&dir, "codex.sh", "echo 'ERROR: unexpected status 401 Unauthorized: token_expired' >&2\nexit 1");
    let mut req = request(&dir, &s, Caps::default());
    req.account = None;
    let err = run(&CodexAdapter, &req, &CancelToken::default()).unwrap_err();
    assert!(matches!(&err, AdapterError::AccountMismatch(m) if m.contains("401 Unauthorized")), "{err:?}");
}

#[test]
fn a_program_that_does_not_exist_is_a_spawn_error() {
    let dir = TempDir::new().unwrap();
    let mut req = request(&dir, "unused", Caps::default());
    req.command = vec!["/definitely/not/a/claude".into(), "{model}".into()];
    let err = run(&ClaudeAdapter::default(), &req, &CancelToken::default()).unwrap_err();
    assert!(matches!(&err, AdapterError::Spawn(m) if m.contains("/definitely/not/a/claude")), "{err:?}");
}

#[test]
fn a_session_past_its_wall_limit_is_stopped_and_stalls() {
    let dir = TempDir::new().unwrap();
    // Prints a line every 200 ms, so neither the first-event nor the quiet watchdog fires.
    let s = script(&dir, "busy.sh", "while :; do echo '{\"type\":\"system\"}'; sleep 0.2; done");
    let caps = Caps { wall_s: 1, ..Caps::default() };
    let t0 = Instant::now();
    let res = run(&ClaudeAdapter::default(), &request(&dir, &s, caps), &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Stalled { reason: StopReason::WallTimeout { secs: 1 } });
    assert!(!res.outcome.counts_as_attempt());
    assert!(t0.elapsed().as_secs() < 10, "stopped promptly");
    let log = fs::read_to_string(PathBuf::from(&res.log_path)).unwrap();
    assert!(log.contains("[kads] stop: WallTimeout"), "{log}");
}
