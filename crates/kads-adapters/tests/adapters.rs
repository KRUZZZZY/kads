//! Provider adapters: template expansion, stream parsing, limit detection, account
//! checks, and end-to-end `run()` against tiny `sh` scripts that print recorded lines.
//! No real CLI is ever started. Stream-JSON and log fixtures are synthetic; their shapes
//! are assumed from area 06 and are unverified against the real harnesses.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

use chrono::{TimeZone, Utc};
use kads_adapters::template::{expand, TemplateVars};
use kads_adapters::{
    adapter_for, price_usd, run, AccountSpec, Adapter, AdapterError, Caps, CancelToken,
    ClaudeAdapter, CodexAdapter, OpencodeAdapter, Outcome, ScriptAdapter, SessionRequest,
    StopReason, StreamState, Usage,
};
use kads_adapters::codex::usage_from_log;
use kads_core::config::Price;
use kads_core::model::{Effort, LaneRole, WindowKind};
use tempfile::TempDir;

// ---- helpers ----------------------------------------------------------------

fn fast_kill() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::env::set_var("KADS_TEST_FAST_KILL", "1"));
}

fn script(dir: &TempDir, name: &str, body: &str) -> String {
    let path = dir.path().join(name);
    fs::write(&path, format!("{body}\n")).unwrap();
    path.display().to_string()
}

fn sh(path: &str) -> Vec<String> {
    vec!["/bin/sh".to_string(), path.to_string()]
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn request(cwd: &Path, run_dir: PathBuf, command: Vec<String>) -> SessionRequest {
    fast_kill();
    SessionRequest {
        unit: "unit-1".into(),
        lane: "lane-1".into(),
        role: LaneRole::Fix,
        purpose: "test".into(),
        model: "claude-haiku-5-5".into(),
        effort: None,
        prompt: "hello".into(),
        cwd: cwd.to_path_buf(),
        run_dir,
        write: false,
        resume: None,
        account: None,
        caps: Caps::default(),
        env: BTreeMap::new(),
        command,
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

fn account(tmp: &TempDir) -> AccountSpec {
    let config_dir = tmp.path().join("config-a");
    fs::create_dir_all(&config_dir).unwrap();
    AccountSpec {
        name: "acct-a".into(),
        config_dir,
        allow_default_dir: false,
        check_config_dir: true,
        identity_command: vec![],
        expect_identity: String::new(),
    }
}

/// A fresh cwd and run dir under one temp root.
fn dirs(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let cwd = tmp.path().join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    (cwd, tmp.path().join("run"))
}

/// Feed lines to `on_line`, returning the first stop reason.
fn feed(adapter: &dyn Adapter, st: &mut StreamState, caps: &Caps, lines: &[&str]) -> Option<StopReason> {
    let mut first = None;
    for line in lines {
        if let Some(r) = adapter.on_line(line, st, caps) {
            first.get_or_insert(r);
        }
    }
    first
}

fn vars(write: bool, resume: Option<&str>) -> TemplateVars {
    TemplateVars {
        model: "m-1".into(),
        effort: "high".into(),
        cwd: "/work".into(),
        out: "/run/out.md".into(),
        mode: TemplateVars::mode_for(write).into(),
        resume: resume.map(str::to_string),
        session_out: "/run/s.json".into(),
        tools: String::new(),
    }
}

fn assistant(id: &str, input: u64, cache_read: u64, cache_write: u64, output: u64) -> String {
    format!(
        r#"{{"type":"assistant","message":{{"id":"{id}","content":[{{"type":"text","text":"text of {id}"}}],"usage":{{"input_tokens":{input},"cache_read_input_tokens":{cache_read},"cache_creation_input_tokens":{cache_write},"output_tokens":{output}}}}}}}"#
    )
}

fn sub_agent(id: &str, parent: &str, input: u64) -> String {
    format!(
        r#"{{"type":"assistant","parent_tool_use_id":"{parent}","message":{{"id":"{id}","usage":{{"input_tokens":{input},"output_tokens":1}}}}}}"#
    )
}

// ---- template expansion -----------------------------------------------------

#[test]
fn template_substitutes_placeholders_inside_elements() {
    let t = strings(&["--model={model}", "{cwd}/x", "{out}", "{session_out}", "{effort}", "{mode}"]);
    assert_eq!(
        expand(&t, &vars(true, None)),
        strings(&["--model=m-1", "/work/x", "/run/out.md", "/run/s.json", "high", "write"])
    );
}

#[test]
fn template_drops_session_flag_and_value_without_a_resume_id() {
    let t = strings(&["run", "--model", "{model}", "--session", "{resume}"]);
    assert_eq!(expand(&t, &vars(false, None)), strings(&["run", "--model", "m-1"]));
    let kept = expand(&t, &vars(false, Some("ses_1")));
    assert_eq!(kept, strings(&["run", "--model", "m-1", "--session", "ses_1"]));
}

#[test]
fn template_sandbox_vars_follow_write_mode() {
    let t = strings(&["-s", "{mode_sandbox}", "{readonly_flag}", "-"]);
    assert_eq!(expand(&t, &vars(true, None)), strings(&["-s", "danger-full-access", "-"]));
    assert_eq!(
        expand(&t, &vars(false, None)),
        strings(&["-s", "read-only", "--read-only", "-"])
    );
}

// ---- claude: command and env -------------------------------------------------

#[test]
fn claude_command_uses_default_tail_and_haiku_env() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir.clone(), strings(&["python3", "/opt/haiku-exec"]));
    req.account = Some(account(&tmp));
    req.tools = Some(strings(&["Read", "Grep"]));
    req.effort = Some(Effort::Xhigh);

    let spec = ClaudeAdapter::default().command(&req);
    assert_eq!(spec.program, "python3");
    assert_eq!(
        spec.args,
        strings(&[
            "/opt/haiku-exec",
            "-C",
            &cwd.display().to_string(),
            "-o",
            &run_dir.join("out.md").display().to_string(),
            "-s",
            "read-only",
            "-",
        ])
    );
    assert_eq!(spec.stdin, "hello");
    assert_eq!(spec.env["HAIKU_MODEL"], "claude-haiku-5-5");
    assert_eq!(spec.env["HAIKU_EFFORT"], "xhigh");
    assert_eq!(spec.env["HAIKU_LEAN"], "1");
    assert_eq!(
        spec.env["HAIKU_SESSION_OUT"],
        run_dir.join("claude-session.json").display().to_string()
    );
    assert_eq!(spec.env["HAIKU_TOOLS"], "Read,Grep");
    assert_eq!(spec.env["HAIKU_ACCOUNT"], "acct-a");
    assert!(spec.env["CLAUDE_CONFIG_DIR"].ends_with("config-a"));
    assert!(!spec.env.contains_key("HAIKU_PERSIST"));
    assert!(!spec.env.contains_key("HAIKU_RESUME"));
    assert!(!spec.args.iter().any(|a| a == "--resume"));
}

#[test]
fn claude_write_mode_sandbox_and_default_effort() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["python3", "/opt/haiku-exec"]));
    req.account = Some(account(&tmp));
    req.write = true;
    let spec = ClaudeAdapter::default().command(&req);
    let s = spec.args.iter().position(|a| a == "-s").expect("-s present");
    assert_eq!(spec.args[s + 1], "danger-full-access");
    assert_eq!(spec.env["HAIKU_EFFORT"], "high");
    assert!(!spec.env.contains_key("HAIKU_TOOLS"));
}

#[test]
fn claude_resume_sets_persist_and_resume_env() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["python3", "/opt/haiku-exec"]));
    req.account = Some(account(&tmp));
    req.resume = Some("sess-7".into());
    let spec = ClaudeAdapter::default().command(&req);
    assert_eq!(spec.env["HAIKU_RESUME"], "sess-7");
    assert_eq!(spec.env["HAIKU_PERSIST"], "1");
}

#[test]
fn claude_provider_command_with_placeholders_is_used_as_written() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(&cwd, run_dir, strings(&["python3", "haiku", "--cwd", "{cwd}"]));
    let spec = ClaudeAdapter::default().command(&req);
    assert_eq!(spec.args, strings(&["haiku", "--cwd", &cwd.display().to_string()]));
}

#[test]
fn claude_session_without_account_is_account_mismatch() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(&cwd, run_dir.clone(), sh(&script(&tmp, "spawn.sh", "touch spawned.marker")));
    let adapter = ClaudeAdapter::default();
    assert!(matches!(
        adapter.effective_account(&req),
        Err(AdapterError::AccountMismatch(_))
    ));
    let err = run(&adapter, &req, &CancelToken::default()).unwrap_err();
    assert!(matches!(err, AdapterError::AccountMismatch(ref m) if m.contains("lane has no account")));
    assert!(!cwd.join("spawned.marker").exists(), "child must not spawn");
    assert!(!run_dir.join("session.log").exists(), "no log before the account check");
}

// ---- claude: stream parsing ---------------------------------------------------

#[test]
fn claude_same_message_id_counts_once() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let a = assistant("msg_1", 100, 50, 10, 3);
    let b = assistant("msg_1", 100, 50, 10, 4);
    let stop = feed(&adapter, &mut st, &Caps::default(), &[&a, &b]);
    assert_eq!(stop, None);
    assert_eq!(st.usage.requests, 1);
    assert_eq!(st.usage.input, 100);
    assert_eq!(st.usage.cache_read, 50);
    assert_eq!(st.usage.cache_write, 10);
    assert_eq!(st.usage.peak_ctx, 160);
    assert_eq!(st.last_text, "text of msg_1");
}

#[test]
fn claude_sub_agent_message_adds_usage_but_not_requests_or_caps() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let caps = Caps {
        max_requests: Some(1),
        context_cap: Some(100),
        ..Caps::default()
    };
    let top = assistant("msg_top", 10, 0, 0, 1);
    let s1 = sub_agent("msg_s1", "toolu_1", 5000);
    let s2 = sub_agent("msg_s2", "toolu_1", 6000);
    let stop = feed(&adapter, &mut st, &caps, &[&top, &s1, &s2]);
    assert_eq!(stop, None, "sub-agent context must not trip the context cap");
    assert_eq!(st.usage.requests, 1);
    assert_eq!(st.usage.input, 10 + 5000 + 6000);
    assert_eq!(st.usage.peak_ctx, 10);
}

#[test]
fn claude_result_sets_cost_session_and_authoritative_output() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let a = assistant("msg_1", 100, 0, 0, 5);
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"sess-1","total_cost_usd":0.42,"usage":{"output_tokens":1234}}"#;
    let stop = feed(&adapter, &mut st, &Caps::default(), &[&a, result]);
    assert_eq!(stop, None);
    assert_eq!(st.session_id.as_deref(), Some("sess-1"));
    assert_eq!(st.last_text, "done");
    assert_eq!(st.usage.output, 1234);
    assert!((st.usage.cost_usd - 0.42).abs() < 1e-9);
}

#[test]
fn claude_context_cap_kills_with_context_cap() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let caps = Caps {
        context_cap: Some(1000),
        ..Caps::default()
    };
    let big = assistant("msg_big", 900, 200, 0, 1);
    let stop = feed(&adapter, &mut st, &caps, &[&big]);
    assert_eq!(stop, Some(StopReason::ContextCap { got: 1100, cap: 1000 }));
}

#[test]
fn claude_request_cap_kills_on_the_extra_request() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let caps = Caps {
        max_requests: Some(1),
        ..Caps::default()
    };
    let a = assistant("msg_a", 1, 0, 0, 1);
    let b = assistant("msg_b", 1, 0, 0, 1);
    assert_eq!(feed(&adapter, &mut st, &caps, &[&a, &b]), Some(StopReason::RequestCap { cap: 1 }));
}

#[test]
fn claude_cost_cap_kills_on_result() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let caps = Caps {
        cost_cap_usd: Some(1.0),
        ..Caps::default()
    };
    let result = r#"{"type":"result","is_error":false,"result":"x","total_cost_usd":2.5,"usage":{"output_tokens":1}}"#;
    assert_eq!(
        feed(&adapter, &mut st, &caps, &[result]),
        Some(StopReason::CostCap { usd: 2.5, cap: 1.0 })
    );
}

#[test]
fn claude_prices_the_session_when_no_total_cost_arrives() {
    let price = Price {
        input: 2.0,
        output: 10.0,
        cache_read: 0.2,
        cache_write: 2.5,
    };
    let adapter = ClaudeAdapter::with_price(price);
    let mut st = StreamState::default();
    let a = assistant("msg_1", 1_000_000, 0, 0, 0);
    let result = r#"{"type":"result","is_error":false,"result":"x","usage":{"output_tokens":100000}}"#;
    feed(&adapter, &mut st, &Caps::default(), &[&a, result]);
    // 1M input at $2 + 100k output at $10 per million.
    assert!((st.usage.cost_usd - 3.0).abs() < 1e-9, "cost {}", st.usage.cost_usd);
}

#[test]
fn claude_rejected_rate_limit_event_is_structured_with_until_and_window() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let allowed = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1700000000,"rateLimitType":"five_hour"}}"#;
    let rejected = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1800000000,"rateLimitType":"five_hour"}}"#;
    feed(&adapter, &mut st, &Caps::default(), &[allowed, rejected]);
    // The tail is empty: the answer must come from the structured event, not a regex.
    let got = adapter.detect_limit(1, &st, "", 3, &Caps::default());
    assert_eq!(
        got,
        Some(Outcome::Limit {
            reason: "rate limit rejected (five_hour)".into(),
            until: Some(Utc.timestamp_opt(1_800_000_000, 0).unwrap()),
            window: Some(WindowKind::FiveHour),
        })
    );
}

#[test]
fn claude_api_429_result_is_a_limit() {
    let adapter = ClaudeAdapter::default();
    let mut st = StreamState::default();
    let result = r#"{"type":"result","is_error":true,"api_error_status":429,"result":"Rate limited","usage":{"output_tokens":0}}"#;
    feed(&adapter, &mut st, &Caps::default(), &[result]);
    assert!(matches!(
        adapter.detect_limit(1, &st, "", 3, &Caps::default()),
        Some(Outcome::Limit { until: None, window: None, .. })
    ));
}

#[test]
fn claude_regex_fallback_reads_haiku_exec_limit_line_only_when_rc_nonzero() {
    let adapter = ClaudeAdapter::default();
    let st = StreamState::default();
    let tail = "some output\nhaiku-exec: hit your usage limit; resets later\n";
    assert_eq!(
        adapter.detect_limit(1, &st, tail, 3, &Caps::default()),
        Some(Outcome::Limit {
            reason: "haiku-exec: hit your usage limit; resets later".into(),
            until: None,
            window: None,
        })
    );
    assert_eq!(adapter.detect_limit(0, &st, tail, 3, &Caps::default()), None);
}

#[test]
fn claude_transient_hiccup_is_transient_except_rc_0_and_2() {
    let adapter = ClaudeAdapter::default();
    let st = StreamState::default();
    let tail = "API Error: 529 Overloaded, retry later";
    assert!(matches!(
        adapter.detect_limit(1, &st, tail, 3, &Caps::default()),
        Some(Outcome::Transient { .. })
    ));
    assert_eq!(adapter.detect_limit(2, &st, tail, 3, &Caps::default()), None);
    assert_eq!(adapter.detect_limit(0, &st, tail, 3, &Caps::default()), None);
}

// ---- claude: end to end through run() -----------------------------------------

#[test]
fn claude_run_end_to_end_parses_stream_and_passes_env_and_out_path() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = r#"
printf '%s\n' "$HAIKU_MODEL" "$HAIKU_EFFORT" "$HAIKU_LEAN" "$HAIKU_ACCOUNT" "$HAIKU_RESUME" "$HAIKU_PERSIST" "$HAIKU_TOOLS" "$HAIKU_SESSION_OUT" > env.txt
printf 'final answer' > "$4"
printf '%s\n' '{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"partial"}],"usage":{"input_tokens":100,"cache_read_input_tokens":50,"cache_creation_input_tokens":10,"output_tokens":3}}}'
printf '%s\n' '{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"partial"}],"usage":{"input_tokens":100,"cache_read_input_tokens":50,"cache_creation_input_tokens":10,"output_tokens":3}}}'
printf '%s\n' '{"type":"result","is_error":false,"result":"all done","session_id":"sess-42","total_cost_usd":0.25,"usage":{"output_tokens":77}}'
"#;
    let s = script(&tmp, "claude.sh", body);
    let mut req = request(&cwd, run_dir.clone(), sh(&s));
    req.account = Some(account(&tmp));
    req.tools = Some(strings(&["Read", "Grep"]));

    let res = run(&ClaudeAdapter::default(), &req, &CancelToken::default()).expect("run");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.usage.requests, 1);
    assert_eq!(res.usage.input, 100);
    assert_eq!(res.usage.cache_read, 50);
    assert_eq!(res.usage.cache_write, 10);
    assert_eq!(res.usage.output, 77);
    assert!((res.usage.cost_usd - 0.25).abs() < 1e-9);
    assert_eq!(res.session_id.as_deref(), Some("sess-42"));
    // out.md was written by the child at the -o path, and run() reads it back.
    assert_eq!(res.text, "final answer");
    assert_eq!(res.account_proof.as_ref().map(|p| p.account.as_str()), Some("acct-a"));

    let env = fs::read_to_string(cwd.join("env.txt")).unwrap();
    let lines: Vec<&str> = env.lines().collect();
    assert_eq!(lines[0], "claude-haiku-5-5");
    assert_eq!(lines[1], "high");
    assert_eq!(lines[2], "1");
    assert_eq!(lines[3], "acct-a");
    assert_eq!(lines[4], "");
    assert_eq!(lines[5], "");
    assert_eq!(lines[6], "Read,Grep");
    assert_eq!(lines[7], run_dir.join("claude-session.json").display().to_string());
}

#[test]
fn claude_run_rejected_rate_limit_becomes_limit_outcome() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = r#"printf '%s\n' '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1800000000,"rateLimitType":"seven_day"}}'"#;
    let mut req = request(&cwd, run_dir, sh(&script(&tmp, "limit.sh", body)));
    req.account = Some(account(&tmp));
    let res = run(&ClaudeAdapter::default(), &req, &CancelToken::default()).unwrap();
    assert_eq!(
        res.outcome,
        Outcome::Limit {
            reason: "rate limit rejected (seven_day)".into(),
            until: Some(Utc.timestamp_opt(1_800_000_000, 0).unwrap()),
            window: Some(WindowKind::SevenDay),
        }
    );
}

#[test]
fn claude_run_regex_limit_line_is_a_limit() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = "echo 'haiku-exec: hit your usage limit; try later'\nexit 1";
    let mut req = request(&cwd, run_dir, sh(&script(&tmp, "regex.sh", body)));
    req.account = Some(account(&tmp));
    let res = run(&ClaudeAdapter::default(), &req, &CancelToken::default()).unwrap();
    assert!(matches!(res.outcome, Outcome::Limit { until: None, .. }), "{:?}", res.outcome);
}

#[test]
fn claude_run_transient_error_is_transient() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = "echo 'API Error: 529 overloaded' >&2\nexit 1";
    let mut req = request(&cwd, run_dir, sh(&script(&tmp, "transient.sh", body)));
    req.account = Some(account(&tmp));
    let res = run(&ClaudeAdapter::default(), &req, &CancelToken::default()).unwrap();
    assert!(matches!(res.outcome, Outcome::Transient { .. }), "{:?}", res.outcome);
}

#[test]
fn claude_run_cost_cap_kills_the_child() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = r#"printf '%s\n' '{"type":"result","is_error":false,"result":"x","total_cost_usd":9.0,"usage":{"output_tokens":1}}'
sleep 30"#;
    let mut req = request(&cwd, run_dir, sh(&script(&tmp, "cost.sh", body)));
    req.account = Some(account(&tmp));
    req.caps.cost_cap_usd = Some(1.0);
    let res = run(&ClaudeAdapter::default(), &req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Killed { reason: StopReason::CostCap { usd: 9.0, cap: 1.0 } });
    assert!(res.usage.cost_usd > 1.0);
}

// ---- opencode ----------------------------------------------------------------

#[test]
fn opencode_command_drops_session_without_resume_and_keeps_it_with() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["opencode", "run"]));
    req.model = "opencode-go/deepseek-v4.1-flash".into();
    let spec = OpencodeAdapter.command(&req);
    assert_eq!(spec.program, "opencode");
    // The default tail asks for JSON events (`--format json`), which the adapter parses.
    assert_eq!(
        spec.args,
        strings(&["run", "--format", "json", "--model", "opencode-go/deepseek-v4.1-flash"])
    );

    req.resume = Some("ses_77".into());
    let spec = OpencodeAdapter.command(&req);
    assert_eq!(
        spec.args,
        strings(&[
            "run",
            "--format",
            "json",
            "--model",
            "opencode-go/deepseek-v4.1-flash",
            "--session",
            "ses_77"
        ])
    );
}

#[test]
fn opencode_placeholder_command_is_used_as_written() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(
        &cwd,
        run_dir,
        strings(&["opencode", "run", "--model", "{model}", "--session", "{resume}"]),
    );
    let spec = OpencodeAdapter.command(&req);
    assert_eq!(spec.args, strings(&["run", "--model", "claude-haiku-5-5"]));
}

#[test]
fn opencode_read_only_prompt_gets_the_role_prefix_and_write_does_not() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(&cwd, run_dir.clone(), strings(&["opencode", "run"]));
    let ro = OpencodeAdapter.command(&req);
    assert!(ro.stdin.starts_with("READ-ONLY ROLE: do not edit, create or delete files.\n\n"));
    assert!(ro.stdin.ends_with("hello"));

    let mut w = request(&cwd, run_dir, strings(&["opencode", "run"]));
    w.write = true;
    assert_eq!(OpencodeAdapter.command(&w).stdin, "hello");
}

#[test]
fn opencode_step_finish_counts_each_step_as_a_request() {
    let mut st = StreamState::default();
    let s1 = r#"{"type":"step_finish","sessionID":"ses_abc","part":{"type":"step-finish","tokens":{"input":1000,"output":200,"reasoning":50,"cache":{"read":300,"write":20}},"cost":0.01}}"#;
    let s2 = r#"{"type":"step_finish","part":{"tokens":{"input":500,"output":100,"reasoning":0,"cache":{"read":0,"write":0}},"cost":0.01}}"#;
    feed(&OpencodeAdapter, &mut st, &Caps::default(), &[s1, s2]);
    assert_eq!(st.usage.requests, 2);
    assert_eq!(st.usage.input, 1500);
    assert_eq!(st.usage.output, 350);
    assert_eq!(st.usage.cache_read, 300);
    assert_eq!(st.usage.cache_write, 20);
    assert_eq!(st.usage.peak_ctx, 1320);
    assert!((st.usage.cost_usd - 0.02).abs() < 1e-9);
    assert_eq!(st.session_id.as_deref(), Some("ses_abc"));
}

#[test]
fn opencode_dsh_turn_completed_and_step_end_are_usage_lines() {
    let mut st = StreamState::default();
    let turn = r#"{"type":"turn.completed","usage":{"inputTokens":400,"outputTokens":90,"cacheReadTokens":100}}"#;
    let step = r#"{"phase":"step_end","usage":{"inputTokens":10,"outputTokens":5,"cacheReadTokens":0}}"#;
    feed(&OpencodeAdapter, &mut st, &Caps::default(), &[turn, step]);
    assert_eq!(st.usage.requests, 2);
    assert_eq!(st.usage.input, 410);
    assert_eq!(st.usage.output, 95);
    assert_eq!(st.usage.cache_read, 100);
    assert_eq!(st.usage.cost_usd, 0.0);
}

#[test]
fn opencode_request_cap_applies_per_step() {
    let mut st = StreamState::default();
    let caps = Caps {
        max_requests: Some(1),
        ..Caps::default()
    };
    let turn = r#"{"type":"turn.completed","usage":{"inputTokens":1,"outputTokens":1}}"#;
    assert_eq!(
        feed(&OpencodeAdapter, &mut st, &caps, &[turn, turn]),
        Some(StopReason::RequestCap { cap: 1 })
    );
}

#[test]
fn opencode_limit_regex_only_when_rc_nonzero() {
    let st = StreamState::default();
    let tail = "error: insufficient_balance for this account\n";
    assert_eq!(OpencodeAdapter.detect_limit(0, &st, tail, 3, &Caps::default()), None);
    assert!(matches!(
        OpencodeAdapter.detect_limit(1, &st, tail, 3, &Caps::default()),
        Some(Outcome::Limit { until: None, .. })
    ));
    assert!(matches!(
        OpencodeAdapter.detect_limit(1, &st, "OpenCode Go usage limit reached", 3, &Caps::default()),
        Some(Outcome::Limit { .. })
    ));
}

#[test]
fn opencode_transient_as_in_claude() {
    let st = StreamState::default();
    assert!(matches!(
        OpencodeAdapter.detect_limit(1, &st, "socket hang up", 3, &Caps::default()),
        Some(Outcome::Transient { .. })
    ));
    assert_eq!(OpencodeAdapter.detect_limit(2, &st, "socket hang up", 3, &Caps::default()), None);
}

#[test]
fn opencode_run_end_to_end_counts_steps_and_sends_read_only_prompt() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = r#"cat > stdin.txt
printf '%s\n' '{"type":"step_finish","sessionID":"ses_1","part":{"tokens":{"input":10,"output":2,"reasoning":0,"cache":{"read":0,"write":0}},"cost":0.001}}'
printf '%s\n' '{"type":"step_finish","sessionID":"ses_1","part":{"tokens":{"input":20,"output":3,"reasoning":0,"cache":{"read":0,"write":0}},"cost":0.002}}'"#;
    let req = request(&cwd, run_dir, sh(&script(&tmp, "opencode.sh", body)));
    let res = run(&OpencodeAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.usage.requests, 2);
    assert_eq!(res.usage.input, 30);
    assert_eq!(res.session_id.as_deref(), Some("ses_1"));
    let stdin = fs::read_to_string(cwd.join("stdin.txt")).unwrap();
    assert!(stdin.starts_with("READ-ONLY ROLE:"), "{stdin}");
}

#[test]
fn opencode_run_limit_text_with_rc_zero_is_not_a_limit() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let body = "echo 'coding_plan_exhausted'\nexit 0";
    let req = request(&cwd, run_dir.clone(), sh(&script(&tmp, "ok.sh", body)));
    let res = run(&OpencodeAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    let body = "echo 'coding_plan_exhausted'\nexit 1";
    let req = request(&cwd, run_dir, sh(&script(&tmp, "bad.sh", body)));
    let res = run(&OpencodeAdapter, &req, &CancelToken::default()).unwrap();
    assert!(matches!(res.outcome, Outcome::Limit { .. }), "{:?}", res.outcome);
}

// ---- codex -------------------------------------------------------------------

#[test]
fn codex_is_not_resumable_and_cannot_enforce_caps() {
    assert!(!CodexAdapter.resumable());
    assert!(!CodexAdapter.enforces_caps());
    assert!(ClaudeAdapter::default().enforces_caps());
    assert!(OpencodeAdapter.enforces_caps());
    assert!(ScriptAdapter.enforces_caps());
}

#[test]
fn codex_resume_request_returns_not_resumable() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, sh(&script(&tmp, "codex.sh", "exit 0")));
    req.resume = Some("anything".into());
    let err = run(&CodexAdapter, &req, &CancelToken::default()).unwrap_err();
    assert!(matches!(err, AdapterError::NotResumable), "{err:?}");
}

#[test]
fn codex_command_default_tail_read_only_flag_and_luna_model() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(&cwd, run_dir.clone(), strings(&["python3", "/opt/luna-exec"]));
    let spec = CodexAdapter.command(&req);
    assert_eq!(spec.program, "python3");
    assert_eq!(
        spec.args,
        strings(&[
            "/opt/luna-exec",
            "-C",
            &cwd.display().to_string(),
            "-o",
            &run_dir.join("out.md").display().to_string(),
            "--effort",
            "max",
            "--read-only",
            "-",
        ])
    );
    assert_eq!(spec.env["LUNA_MODEL"], "claude-haiku-5-5");
}

#[test]
fn codex_write_mode_drops_read_only_flag_and_uses_requested_effort() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["python3", "/opt/luna-exec"]));
    req.write = true;
    req.effort = Some(Effort::High);
    let spec = CodexAdapter.command(&req);
    assert!(!spec.args.iter().any(|a| a == "--read-only"));
    let e = spec.args.iter().position(|a| a == "--effort").unwrap();
    assert_eq!(spec.args[e + 1], "high");
}

#[test]
fn codex_tokens_used_line_gives_input_and_one_request() {
    let log = "working...\ntokens used\n12,345\nfinal reply\ntokens used\n9,876\n";
    assert_eq!(
        usage_from_log(log),
        Some(Usage {
            requests: 1,
            input: 9876,
            ..Usage::default()
        })
    );
    assert_eq!(usage_from_log("no summary here"), None);
}

#[test]
fn codex_build_log_mentioning_rate_limit_is_not_a_limit() {
    let st = StreamState::default();
    let build_log = "running 3 tests\ntest test_rate_limit ... FAILED\nassertion failed: rate limit exceeded in mock\n";
    assert_eq!(CodexAdapter.detect_limit(1, &st, build_log, 5, &Caps::default()), None);
}

#[test]
fn codex_usage_limit_message_is_a_limit_on_nonzero_rc_only() {
    let st = StreamState::default();
    let tail = "ERROR: You've hit your usage limit. Upgrade for more.";
    assert!(matches!(
        CodexAdapter.detect_limit(1, &st, tail, 5, &Caps::default()),
        Some(Outcome::Limit { until: None, window: None, .. })
    ));
    assert_eq!(CodexAdapter.detect_limit(0, &st, tail, 5, &Caps::default()), None);
}

#[test]
fn codex_run_end_to_end_reports_a_real_limit_and_no_false_positive() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let caps = Caps {
        refuse_window_s: 0,
        ..Caps::default()
    };

    let build = "echo 'test test_rate_limit ... FAILED'\necho 'rate limit exceeded in mock'\nexit 1";
    let mut req = request(&cwd, run_dir.clone(), sh(&script(&tmp, "build.sh", build)));
    req.caps = caps.clone();
    let res = run(&CodexAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Completed { rc: 1 });

    let limit = "echo \"ERROR: You've hit your usage limit\"\nexit 1";
    let mut req = request(&cwd, run_dir, sh(&script(&tmp, "limit.sh", limit)));
    req.caps = caps;
    let res = run(&CodexAdapter, &req, &CancelToken::default()).unwrap();
    assert!(matches!(res.outcome, Outcome::Limit { .. }), "{:?}", res.outcome);
}

// ---- registry and pricing ----------------------------------------------------

#[test]
fn adapter_for_names_the_four_driver_adapters() {
    for (name, id) in [("claude", "claude"), ("opencode", "opencode"), ("codex", "codex"), ("command", "command")] {
        let a = adapter_for(name).unwrap_or_else(|| panic!("{name} resolves"));
        assert_eq!(a.id(), id);
    }
    assert!(adapter_for("fake").is_none());
    assert!(adapter_for("nope").is_none());
}

#[test]
fn price_usd_charges_cache_writes_at_the_cache_write_rate() {
    let price = Price {
        input: 1.0,
        output: 5.0,
        cache_read: 0.1,
        cache_write: 1.25,
    };
    let u = Usage {
        input: 1_000_000,
        output: 1_000_000,
        cache_read: 1_000_000,
        cache_write: 1_000_000,
        ..Usage::default()
    };
    assert!((price_usd(&price, &u) - 7.35).abs() < 1e-9);
}

// ---- extra arguments (MCP config flags) -----------------------------------------

// Changed expectation (2026-11-16): the extra arguments go right after the provider command, not
// just before the stdin marker. Claude's `--mcp-config` is variadic, so a token placed after its path
// that is not a flag is taken as another path; the marker `-` was swallowed that way.
#[test]
fn claude_extra_args_follow_the_provider_command_and_keep_the_stdin_marker_last() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir.clone(), strings(&["python3", "/opt/haiku-exec"]));
    req.extra_args = strings(&["--mcp-config", "x"]);

    let spec = ClaudeAdapter::default().command(&req);
    assert_eq!(
        spec.args,
        strings(&[
            "/opt/haiku-exec",
            "--mcp-config",
            "x",
            "-C",
            &cwd.display().to_string(),
            "-o",
            &run_dir.join("out.md").display().to_string(),
            "-s",
            "read-only",
            "-",
        ])
    );
    assert_eq!(spec.stdin, "hello", "the prompt still travels on stdin");
}

#[test]
fn claude_token_after_the_mcp_config_path_is_a_flag_not_the_stdin_marker() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["python3", "/opt/haiku-exec"]));
    req.extra_args = strings(&["--mcp-config", "/run/kads-mcp/.mcp.json"]);

    let args = ClaudeAdapter::default().command(&req).args;
    let at = args.iter().position(|a| a == "--mcp-config").expect("--mcp-config");
    assert_eq!(args[at + 1], "/run/kads-mcp/.mcp.json");
    assert!(args[at + 2].starts_with('-'), "a variadic flag would take {:?} as a value", args[at + 2]);
    assert_eq!(args.last().map(String::as_str), Some("-"), "the stdin marker stays last");
}

#[test]
fn codex_extra_args_keep_the_stdin_marker_last() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["luna-exec"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    let args = CodexAdapter.command(&req).args;
    assert_eq!(args.last().map(String::as_str), Some("-"));
    let at = args.iter().position(|a| a == "--mcp-config").unwrap();
    assert!(args[at + 2].starts_with('-'), "{args:?}");
}

#[test]
fn opencode_extra_args_follow_the_template_when_it_has_no_stdin_marker() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["opencode", "run"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    let spec = OpencodeAdapter.command(&req);
    // Changed expectation (2026-11-16): the extra arguments come right after the provider command,
    // ahead of the default tail (which now starts with `--format json`).
    assert_eq!(
        spec.args,
        strings(&["run", "--mcp-config", "x", "--format", "json", "--model", "claude-haiku-5-5"])
    );
}

#[test]
fn command_template_placeholders_are_expanded() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(&cwd, run_dir.clone(), strings(&["clef-run", "{model}"]));
    let spec = ScriptAdapter.command(&req);
    assert_eq!(spec.program, "clef-run");
    assert_eq!(spec.args, strings(&["claude-haiku-5-5"]), "the literal placeholder must not reach the wrapper");

    let mut req = request(&cwd, run_dir.clone(), strings(&["wrap", "--cwd={cwd}", "--out", "{out}", "--effort", "{effort}"]));
    req.effort = Some(Effort::High);
    let spec = ScriptAdapter.command(&req);
    assert_eq!(
        spec.args,
        vec![
            format!("--cwd={}", cwd.display()),
            "--out".to_string(),
            run_dir.join("out.md").display().to_string(),
            "--effort".to_string(),
            "high".to_string(),
        ]
    );

    // No effort: the flag and its value are dropped together, as in the other adapters.
    let req = request(&cwd, run_dir, strings(&["wrap", "--effort", "{effort}", "--model", "{model}"]));
    assert_eq!(ScriptAdapter.command(&req).args, strings(&["--model", "claude-haiku-5-5"]));
}

#[test]
fn script_extra_args_come_after_the_command_and_before_resume() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["tool", "--flag"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    req.resume = Some("r1".into());
    let spec = ScriptAdapter.command(&req);
    assert_eq!(spec.program, "tool");
    assert_eq!(spec.args, strings(&["--flag", "--mcp-config", "x", "--resume", "r1"]));
}

// Changed expectation (2026-11-16): for a template (a command with its own `{` placeholders) the extra
// arguments go after the leading plain words of the provider command, not just before a trailing `-`
// or at the very end. A template's own words keep their order, and `-` stays last.
#[test]
fn template_with_placeholders_and_a_trailing_dash_gets_extra_args_at_the_front() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir.clone(), strings(&["wrap", "--model", "{model}", "-"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    assert_eq!(
        ScriptAdapter.command(&req).args,
        strings(&["--mcp-config", "x", "--model", "claude-haiku-5-5", "-"])
    );

    let mut req = request(&cwd, run_dir.clone(), strings(&["clef-run", "{model}"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    let spec = ScriptAdapter.command(&req);
    assert_eq!(spec.program, "clef-run");
    assert_eq!(spec.args, strings(&["--mcp-config", "x", "claude-haiku-5-5"]));

    // Leading plain words of a multi-word provider command stay in front of the extra arguments.
    let mut req = request(&cwd, run_dir, strings(&["opencode", "run", "--model", "{model}"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    let spec = ScriptAdapter.command(&req);
    assert_eq!(spec.program, "opencode");
    assert_eq!(spec.args, strings(&["run", "--mcp-config", "x", "--model", "claude-haiku-5-5"]));
}

#[test]
fn claude_template_with_placeholders_keeps_the_stdin_marker_last_and_extra_args_first() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["python3", "/opt/haiku-exec", "--model", "{model}", "-"]));
    req.extra_args = strings(&["--mcp-config", "x"]);
    let spec = ClaudeAdapter::default().command(&req);
    assert_eq!(spec.program, "python3");
    assert_eq!(
        spec.args,
        strings(&["/opt/haiku-exec", "--mcp-config", "x", "--model", "claude-haiku-5-5", "-"])
    );
}

// ---- command-only adapter stays available -------------------------------------

#[test]
fn script_adapter_still_reads_its_usage_lines() {
    let mut st = StreamState::default();
    let line = r#"{"type":"usage","input":5,"output":6,"cache_read":0,"cache_write":0,"cost_usd":0.1}"#;
    feed(&ScriptAdapter, &mut st, &Caps::default(), &[line]);
    assert_eq!(st.usage.requests, 1);
    assert_eq!(st.usage.output, 6);
}
