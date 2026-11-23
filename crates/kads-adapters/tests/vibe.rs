//! The `vibe` adapter (Mistral Vibe CLI): command building, the stream, export parsing and how a run's
//! end maps to an outcome. No real CLI is started: `run()` goes through tiny `sh` scripts that write an
//! export and print recorded lines.
//!
//! Fixtures: `vibe-export-finished.json`, `vibe-export-turn-limit.json`, `vibe-export-invalid-key.json`
//! and `vibe-stream.jsonl` are real (vibe 3.1.4, 2026-11-23; the redacted `config` and `warnings` keys
//! dropped). The `rate_limit`, `usage_limit` and `model_billing_denied` exports below are synthetic:
//! their codes are read from the Vibe source (see `src/vibe.rs`), not observed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use kads_adapters::vibe::{apply_export, export_outcome, next_month_start, VibeAdapter};
use kads_adapters::{
    adapter_for, run, AccountSpec, Adapter, AdapterError, Caps, CancelToken, Outcome, SessionRequest, StopReason,
    StreamState,
};
use kads_core::config::Price;
use kads_core::model::{Effort, LaneRole, WindowKind};
use serde_json::{json, Value};
use tempfile::TempDir;

fn fixture(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

fn export(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Mistral's list price for DeepSeek V4.1 Flash (USD per million tokens).
fn deepseek_price() -> Price {
    Price { input: 0.30, output: 1.20, cache_read: 0.007, cache_write: 0.0 }
}

fn request(cwd: &Path, run_dir: PathBuf, command: Vec<String>) -> SessionRequest {
    std::env::set_var("KADS_TEST_FAST_KILL", "1");
    SessionRequest {
        unit: "unit-1".into(),
        lane: "solo-low-vibe".into(),
        role: LaneRole::Fix,
        purpose: "test".into(),
        model: "deepseek-v4-1-flash-1017".into(),
        effort: None,
        prompt: "fix it".into(),
        cwd: cwd.to_path_buf(),
        run_dir,
        write: true,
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

fn dirs(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let cwd = tmp.path().join("wt");
    let run_dir = tmp.path().join("run");
    fs::create_dir_all(&cwd).unwrap();
    (cwd, run_dir)
}

fn vibe_home(tmp: &TempDir) -> AccountSpec {
    let config_dir = tmp.path().join("vibe-home");
    fs::create_dir_all(&config_dir).unwrap();
    AccountSpec {
        name: "mistral-vibe".into(),
        config_dir,
        allow_default_dir: false,
        check_config_dir: false,
        identity_command: vec![],
        expect_identity: String::new(),
    }
}

// ---- command -----------------------------------------------------------------

#[test]
fn a_write_session_gets_the_default_tail_with_the_prompt_on_stdin() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir.clone(), strings(&["vibe"]));
    req.effort = Some(Effort::High);
    req.account = Some(vibe_home(&tmp));
    let spec = VibeAdapter::default().command(&req);
    assert_eq!(spec.program, "vibe");
    let out = run_dir.join("vibe").display().to_string();
    let wt = cwd.display().to_string();
    assert_eq!(
        spec.args,
        strings(&[
            "--auto-approve", "--disabled-tools", "ask_user_question",
            "--workdir", &wt, "--trust", "--output", "streaming", "--output-dir", &out,
            "--model", "deepseek-v4-1-flash-1017", "--thinking", "high", "-p",
        ])
    );
    assert_eq!(spec.stdin, "fix it");
    assert_eq!(spec.env.get("VIBE_HOME").map(String::as_str), Some(tmp.path().join("vibe-home").to_str().unwrap()));
    assert_eq!(spec.env.get("VIBE_TEST_DISABLE_KEYRING").map(String::as_str), Some("1"));
    assert_eq!(spec.env.get("KADS_ACCOUNT").map(String::as_str), Some("mistral-vibe"));
    assert!(!spec.env.contains_key("CLAUDE_CONFIG_DIR"));
}

#[test]
fn a_read_only_session_loses_the_edit_tools_and_a_resume_names_the_session() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["vibe"]));
    req.write = false;
    req.resume = Some("729efc76".into());
    req.effort = Some(Effort::High);
    let args = VibeAdapter::default().command(&req).args;
    let denied: Vec<&str> = args.windows(2).filter(|w| w[0] == "--disabled-tools").map(|w| w[1].as_str()).collect();
    assert_eq!(denied, ["ask_user_question", "write_file", "edit"]);
    let at = args.iter().position(|a| a == "--resume").unwrap();
    assert_eq!(args[at + 1], "729efc76");
    // Vibe refuses --model on a resumed session; the session keeps its own model and thinking level.
    assert!(!args.iter().any(|a| a == "--thinking" || a == "--model"), "{args:?}");
    assert_eq!(args.last().map(String::as_str), Some("-p"));
}

#[test]
fn the_request_cap_and_the_wall_cap_reach_vibe() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let mut req = request(&cwd, run_dir, strings(&["vibe"]));
    req.caps.max_requests = Some(40);
    req.caps.wall_s = 3 * 3600;
    let args = VibeAdapter::default().command(&req).args;
    let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    assert_eq!(value("--max-turns").as_deref(), Some("40"));
    // A minute inside the wall cap, so Vibe stops itself and writes its export.
    assert_eq!(value("--time-limit").as_deref(), Some("10740"));
    assert!(!VibeAdapter::default().enforces_caps());
}

#[test]
fn a_placeholder_command_is_used_as_written_after_the_adapter_flags() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let req = request(&cwd, run_dir, strings(&["vibe", "--model", "{model}", "--output", "streaming", "-p"]));
    let spec = VibeAdapter::default().command(&req);
    assert_eq!(
        spec.args,
        strings(&["--auto-approve", "--disabled-tools", "ask_user_question", "--model", "deepseek-v4-1-flash-1017", "--output", "streaming", "-p"])
    );
}

#[test]
fn adapter_for_knows_vibe() {
    assert_eq!(adapter_for("vibe").map(|a| a.id().to_string()).as_deref(), Some("vibe"));
}

// ---- stream ------------------------------------------------------------------

#[test]
fn the_stream_gives_the_session_id_and_the_last_assistant_message() {
    let adapter = VibeAdapter::default();
    let mut st = StreamState::default();
    for line in fixture("vibe-stream.jsonl").lines() {
        assert_eq!(adapter.on_line(line, &mut st, &Caps::default()), None);
    }
    assert_eq!(st.session_id.as_deref(), Some("729efc76-7576-0a56-27ec-de3122e628a2"));
    // Reasoning, tool effects and the user's message are not the answer.
    assert_eq!(st.last_text, r#"{"done": true}"#);
    // The stream has no token counts: usage comes from the export.
    assert_eq!(st.usage.total_tokens(), 0);
}

// ---- export ------------------------------------------------------------------

#[test]
fn a_finished_export_gives_usage_with_the_cached_part_split_out_and_costs_a_catalog_model_by_price() {
    let mut st = StreamState::default();
    apply_export(&export("vibe-export-finished.json"), Some(&deepseek_price()), &mut st);
    // input_tokens 44076 includes cached_input_tokens 38144.
    assert_eq!((st.usage.input, st.usage.cache_read, st.usage.output), (5932, 38144, 486));
    assert_eq!(st.usage.requests, 5);
    // The export says cost_usd 0.0 (Vibe has no price for a catalog model); the plan is charged at list price.
    let want = (5932.0 * 0.30 + 486.0 * 1.20 + 38144.0 * 0.007) / 1_000_000.0;
    assert!((st.usage.cost_usd - want).abs() < 1e-12, "{} vs {want}", st.usage.cost_usd);
    assert_eq!(st.session_id.as_deref(), Some("729efc76-7576-0a56-27ec-de3122e628a2"));
    assert_eq!(export_outcome(&export("vibe-export-finished.json"), 0, 0, Utc::now()), None);
}

#[test]
fn a_reported_cost_wins_over_the_price_and_subagents_are_added() {
    let e = json!({
        "outcome": "finished", "session_id": "s", "steps": 3, "cost_usd": 0.0076,
        "usage": {"input_tokens": 33878, "output_tokens": 480, "cached_input_tokens": 27136, "total_tokens": 34358},
        "subagents": [{"session_id": "c", "steps": 2, "cost_usd": 0.001,
                       "usage": {"input_tokens": 1000, "output_tokens": 100, "cached_input_tokens": 0, "total_tokens": 1100}}]
    });
    let mut st = StreamState::default();
    apply_export(&e, Some(&deepseek_price()), &mut st);
    assert_eq!(st.usage.requests, 5);
    assert_eq!((st.usage.input, st.usage.cache_read, st.usage.output), (6742 + 1000, 27136, 580));
    assert!((st.usage.cost_usd - 0.0086).abs() < 1e-12);
}

#[test]
fn a_turn_limit_is_a_request_cap_stop() {
    let o = export_outcome(&export("vibe-export-turn-limit.json"), 3, 0, Utc::now());
    assert_eq!(o, Some(Outcome::Killed { reason: StopReason::RequestCap { cap: 1 } }));
    assert!(o.unwrap().counts_as_attempt());
}

#[test]
fn a_spent_plan_allowance_is_a_monthly_limit_until_the_next_month() {
    let now = Utc.with_ymd_and_hms(2026, 11, 23, 18, 0, 0).unwrap();
    for code in ["usage_limit", "model_billing_denied"] {
        let e = json!({"outcome": "infrastructure_failure", "error": {"code": code, "message": "You have reached your monthly Vibe usage."}, "exit_code": 2});
        let Some(Outcome::Limit { until, window, reason }) = export_outcome(&e, 2, 0, now) else { panic!("{code}") };
        assert_eq!(until, Some(Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()), "{code}");
        assert_eq!(window, Some(WindowKind::Monthly), "{code}");
        assert!(reason.starts_with("Mistral Vibe plan allowance spent"), "{reason}");
    }
}

#[test]
fn a_429_after_vibes_retries_is_a_rate_limit_without_a_window() {
    let e = json!({"outcome": "infrastructure_failure", "error": {"code": "rate_limit", "message": "429 Too Many Requests: retry after 30 seconds"}});
    let Some(Outcome::Limit { until, window, reason }) = export_outcome(&e, 2, 0, Utc::now()) else { panic!() };
    assert_eq!(window, None);
    assert!(until.is_some(), "the Retry-After is kept");
    assert!(reason.starts_with("rate limited (429)"));
}

#[test]
fn other_ends_map_to_the_runner_outcomes() {
    let deadline = json!({"outcome": "deadline", "error": null});
    assert_eq!(export_outcome(&deadline, 3, 10800, Utc::now()), Some(Outcome::Stalled { reason: StopReason::WallTimeout { secs: 10800 } }));
    let infra = json!({"outcome": "infrastructure_failure", "error": {"code": "backend_error", "message": "Server error 503"}});
    assert!(matches!(export_outcome(&infra, 2, 0, Utc::now()), Some(Outcome::Transient { ref reason }) if reason.contains("503")));
    // A refused key and a bad flag keep the runner's default (account error / refusal); so does a refusal by the model.
    assert_eq!(export_outcome(&export("vibe-export-invalid-key.json"), 1, 0, Utc::now()), None);
    assert_eq!(export_outcome(&json!({"outcome": "usage_error", "error": {"message": "Unknown model: x", "code": null}}), 1, 0, Utc::now()), None);
    assert_eq!(export_outcome(&json!({"outcome": "refusal"}), 3, 0, Utc::now()), None);
}

#[test]
fn next_month_rolls_over_the_year() {
    assert_eq!(next_month_start(Utc.with_ymd_and_hms(2026, 12, 31, 23, 0, 0).unwrap()), Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap());
}

// ---- run() end to end ---------------------------------------------------------

/// A fake `vibe`: writes `export` to `<run>/vibe/export.json`, prints the stream fixture and `stderr`,
/// and exits `rc`.
fn fake_vibe(tmp: &TempDir, run_dir: &Path, export: &str, stderr: &str, rc: i32) -> Vec<String> {
    let out = run_dir.join("vibe");
    let script = tmp.path().join("vibe.sh");
    let stream = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vibe-stream.jsonl");
    let export_file = tmp.path().join("export.json");
    fs::write(&export_file, export).unwrap();
    fs::write(
        &script,
        format!(
            "cat > /dev/null\ncat '{}'\nmkdir -p '{}'\ncp '{}' '{}/export.json'\nprintf '%s\\n' '{}' >&2\nexit {rc}\n",
            stream.display(),
            out.display(),
            export_file.display(),
            out.display(),
            stderr
        ),
    )
    .unwrap();
    vec!["/bin/sh".to_string(), script.display().to_string()]
}

#[test]
fn run_reads_usage_and_the_answer_of_a_finished_session() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let cmd = fake_vibe(&tmp, &run_dir, &fixture("vibe-export-finished.json"), "", 0);
    let req = request(&cwd, run_dir, cmd);
    let res = run(&VibeAdapter::with_price(deepseek_price()), &req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.text, r#"{"done": true}"#);
    assert_eq!(res.usage.cache_read, 38144);
    assert!(res.usage.cost_usd > 0.0);
    assert_eq!(res.session_id.as_deref(), Some("729efc76-7576-0a56-27ec-de3122e628a2"));
}

#[test]
fn run_turns_a_spent_allowance_into_a_limit() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let e = r#"{"outcome":"infrastructure_failure","error":{"code":"usage_limit","message":"Payment required"},"usage":{"input_tokens":900,"output_tokens":10,"cached_input_tokens":0,"total_tokens":910},"cost_usd":0.0,"steps":1,"exit_code":2}"#;
    let cmd = fake_vibe(&tmp, &run_dir, e, "Error: Payment required", 2);
    let req = request(&cwd, run_dir, cmd);
    let res = run(&VibeAdapter::default(), &req, &CancelToken::default()).unwrap();
    assert!(matches!(res.outcome, Outcome::Limit { window: Some(WindowKind::Monthly), until: Some(_), .. }), "{:?}", res.outcome);
    assert_eq!(res.usage.input, 900);
}

#[test]
fn run_reports_a_refused_key_as_an_account_error() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let cmd = fake_vibe(
        &tmp,
        &run_dir,
        &fixture("vibe-export-invalid-key.json"),
        "Error: Invalid API key (from env var MISTRAL_API_KEY). Please check your API key and try again.",
        1,
    );
    let mut req = request(&cwd, run_dir, cmd);
    req.account = Some(vibe_home(&tmp));
    match run(&VibeAdapter::default(), &req, &CancelToken::default()) {
        Err(AdapterError::AccountMismatch(m)) => assert!(m.contains("Invalid API key"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn run_without_an_export_falls_back_to_the_log() {
    let tmp = TempDir::new().unwrap();
    let (cwd, run_dir) = dirs(&tmp);
    let script = tmp.path().join("noexport.sh");
    fs::write(&script, "cat > /dev/null\nsleep 1\necho 'Error: 429 Too Many Requests' >&2\nexit 2\n").unwrap();
    let mut req = request(&cwd, run_dir, vec!["/bin/sh".into(), script.display().to_string()]);
    req.caps.refuse_window_s = 0;
    let res = run(&VibeAdapter::default(), &req, &CancelToken::default()).unwrap();
    assert!(matches!(res.outcome, Outcome::Limit { window: None, .. }), "{:?}", res.outcome);
}
