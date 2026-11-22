//! Solo drivers with subagents (D-122..D-127), on throwaway repositories with scripted sessions.
//! No model is called: the driver and delegate sessions are `FakeAdapter` steps whose stream lines
//! stand in for what Claude Code and OpenCode print.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{AccountSpec, AdapterError, Caps, CancelToken, FakeAdapter, FakeStep, Outcome, SessionRequest, SessionResult, Usage};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_job::run::{run_fix, FixJob, FixOutcome, SessionRunner};
use kads_job::solo::{read_report, DriverKind, SoloRunner, SoloSub, BUILTIN_AGENTS};
use kads_store::Store;
use serde_json::{json, Value};
use tempfile::TempDir;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const PROVIDERS: &str = r#"
[[provider]]
name = "anthropic"
adapter = "claude"

[[model]]
id = "claude-a"
provider = "anthropic"
strength = 48.0

[[model]]
id = "claude-h"
provider = "anthropic"
strength = 36.0
strength_by_effort = { high = 30.0 }
driver = false
"#;

const ACCOUNTS: &str = r#"
[[account]]
name = "personal"
provider = "anthropic"
"#;

const LANES: &str = r#"
[[lane]]
name = "solo-1"
kind = "bug"
runner = { model = "claude-a", effort = "medium" }
account = "personal"
tiers = ["bug-easy"]

[[lane.subagent]]
name = "helper"
runner = { model = "claude-h", effort = "high" }
"#;

struct Fixture {
    dir: TempDir,
    cfg: ConfigSet,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("remote");
    let worktrees = dir.path().join("worktrees");
    let cfg_dir = dir.path().join("config");
    for d in [&repo, &worktrees, &cfg_dir] {
        fs::create_dir_all(d).unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/lib.txt"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let mut sources = BTreeMap::new();
    sources.insert(
        "repo.toml".to_string(),
        format!(
            "[repo]\nname = \"test\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"main\"\nworktree_root = \"{}\"\n\n\
             [report]\ndir = \"reports\"\n\n[product]\ndescription = \"a test product\"\n\n\
             [negctl]\nproduct_globs = [\"src/**\"]\ntest_globs = [\"tests/**\"]\ntest_command = \"sh tests/t.sh\"\ntimeout_s = 60\n",
            repo.display(),
            worktrees.display()
        ),
    );
    sources.insert(
        "tiers.toml".to_string(),
        "[[tier]]\nname = \"bug-easy\"\nkind = \"bug\"\n\n[ladder]\nfeature = [\"bug-easy\", \"human\"]\nbug = [\"bug-easy\", \"defer\"]\n".to_string(),
    );
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("lanes.toml".to_string(), LANES.to_string());
    let cfg = from_sources(&cfg_dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    Fixture { dir, cfg }
}

fn unit(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("Unit {id}"), t0());
    u.tier = Some("bug-easy".to_string());
    u.data = json!({"text": "src/lib.txt still says base", "acceptance": "src/lib.txt reads fixed"});
    u
}

fn personal(fx: &Fixture) -> AccountSpec {
    AccountSpec {
        name: "personal".to_string(),
        config_dir: fx.dir.path().join("cfg-personal"),
        allow_default_dir: false,
        check_config_dir: false,
        identity_command: Vec::new(),
        expect_identity: String::new(),
    }
}

fn helper(model: &str) -> SoloSub {
    SoloSub {
        name: "helper".to_string(),
        model: model.to_string(),
        effort: Some(kads_core::model::Effort::High),
        description: String::new(),
        prompt: "Do the task; do not commit.".to_string(),
        tools: Vec::new(),
        max_calls: 2,
        timeout_s: 600,
        account: None,
    }
}

/// Wraps a runner and keeps the last request it was given.
struct Seen {
    inner: FakeAdapter,
    last: Arc<Mutex<Option<SessionRequest>>>,
}

impl SessionRunner for Seen {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        *self.last.lock().unwrap() = Some(req.clone());
        self.inner.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        "claude".to_string()
    }
}

/// The stream a Claude driver prints when it starts `helper` and the helper hits its weekly limit.
fn stream_with_limited_helper() -> Vec<String> {
    [
        json!({"type": "system", "subtype": "init", "tools": ["Task", "Read"]}),
        json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": "m1", "model": "claude-a",
            "content": [{"type": "tool_use", "id": "t1", "name": "Agent", "input": {"subagent_type": "helper", "prompt": "rename x"}}],
            "usage": {"input_tokens": 10, "output_tokens": 5}}}),
        json!({"type": "system", "subtype": "task_started", "tool_use_id": "t1", "subagent_type": "helper"}),
        json!({"type": "assistant", "parent_tool_use_id": "t1", "subagent_type": "helper", "message": {"id": "m2", "model": "claude-h",
            "content": [{"type": "text", "text": "renaming"}], "usage": {"input_tokens": 3, "output_tokens": 2}}}),
        json!({"type": "system", "subtype": "task_notification", "tool_use_id": "t1", "status": "failed",
            "summary": "You've hit your weekly limit · resets Nov 26, 3am (Europe/London)"}),
        json!({"type": "result", "is_error": false, "total_cost_usd": 0.5, "result": "FIXED",
            "modelUsage": {
                "claude-a": {"inputTokens": 100, "outputTokens": 50, "cacheReadInputTokens": 1000, "cacheCreationInputTokens": 10, "costUSD": 0.4},
                "claude-h": {"inputTokens": 10, "outputTokens": 5, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "costUSD": 0.1}
            }}),
    ]
    .iter()
    .map(Value::to_string)
    .collect()
}

fn claude_solo(inner: Box<dyn SessionRunner>, subs: Vec<SoloSub>, unavailable: Option<&'static str>) -> SoloRunner {
    SoloRunner {
        inner,
        kind: DriverKind::Claude,
        driver_model: "claude-a".to_string(),
        subs,
        delegates: Vec::new(),
        driver_prompt: "## Delegating\n\nYou may delegate:\n{subagents}\nVerify what they did.".to_string(),
        availability: Box::new(move |_, _| unavailable.map(str::to_string)),
        kads_bin: PathBuf::from("/bin/kads"),
        opencode_config: None,
    }
}

#[test]
fn a_claude_driver_gets_the_agent_tool_its_subagents_and_every_built_in_denied() {
    let fx = fixture();
    let last = Arc::new(Mutex::new(None));
    let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
    let solo = claude_solo(Box::new(seen), vec![helper("claude-h")], None);
    let run_dir = fx.dir.path().join("run");
    let req = SessionRequest {
        unit: "u".into(),
        lane: "solo-1".into(),
        role: kads_core::model::LaneRole::Fix,
        purpose: "implementation".into(),
        model: "claude-a".into(),
        effort: None,
        prompt: "the brief".into(),
        cwd: fx.dir.path().to_path_buf(),
        run_dir: run_dir.clone(),
        write: true,
        resume: None,
        account: Some(personal(&fx)),
        caps: Caps::default(),
        env: BTreeMap::new(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    };
    solo.run(&req, &CancelToken::default()).unwrap();
    let got = last.lock().unwrap().clone().unwrap();
    let tools = got.tools.unwrap();
    assert_eq!(tools, ["Read", "Edit", "Write", "Bash", "Grep", "Glob", "Agent"]);
    let agents_file = run_dir.join("agents.json");
    assert_eq!(got.extra_args[0], "--agents");
    assert_eq!(got.extra_args[1], agents_file.display().to_string());
    let deny = &got.extra_args[2];
    for builtin in BUILTIN_AGENTS {
        assert!(deny.contains(&format!("Agent({builtin})")), "{deny}");
    }
    assert!(deny.starts_with("--disallowedTools="), "one argument, so the variadic flag eats nothing: {deny}");
    let agents: Value = serde_json::from_str(&fs::read_to_string(agents_file).unwrap()).unwrap();
    assert_eq!(agents["helper"]["model"], "claude-h");
    assert_eq!(agents["helper"]["effort"], "high");
    assert_eq!(agents["helper"]["prompt"], "Do the task; do not commit.");
    assert_eq!(agents["helper"]["tools"], json!(["Read", "Edit", "Write", "Bash", "Grep", "Glob"]));
    assert!(got.prompt.starts_with("the brief\n\n## Delegating"), "{}", got.prompt);
    assert!(got.prompt.contains("- `helper`: claude-h at high effort."), "{}", got.prompt);
    assert!(!got.prompt.contains("{subagents}"));
}

#[test]
fn a_resting_subagent_is_left_out_and_the_driver_runs_without_the_agent_tool() {
    let fx = fixture();
    let last = Arc::new(Mutex::new(None));
    let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
    let solo = claude_solo(Box::new(seen), vec![helper("claude-h")], Some("claude-h rests until 11-26 03:00 UTC"));
    let run_dir = fx.dir.path().join("run");
    let mut req = request(&fx, &run_dir);
    req.tools = None;
    solo.run(&req, &CancelToken::default()).unwrap();
    let got = last.lock().unwrap().clone().unwrap();
    assert!(got.tools.is_none(), "no Agent tool when no subagent can run");
    assert!(got.extra_args.is_empty());
    assert!(got.prompt.contains("unavailable this session (claude-h rests until 11-26 03:00 UTC); do that work yourself"), "{}", got.prompt);
    let report = read_report(&run_dir).unwrap();
    assert_eq!(report.unavailable, ["helper: claude-h rests until 11-26 03:00 UTC"]);
}

fn request(fx: &Fixture, run_dir: &Path) -> SessionRequest {
    SessionRequest {
        unit: "u".into(),
        lane: "solo-1".into(),
        role: kads_core::model::LaneRole::Fix,
        purpose: "implementation".into(),
        model: "claude-a".into(),
        effort: None,
        prompt: "the brief".into(),
        cwd: fx.dir.path().to_path_buf(),
        run_dir: run_dir.to_path_buf(),
        write: true,
        resume: None,
        account: Some(personal(fx)),
        caps: Caps::default(),
        env: BTreeMap::new(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

#[test]
fn a_subagent_limit_rests_only_its_model_and_every_model_is_recorded() {
    let fx = fixture();
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("608")).unwrap();
    let step = FakeStep {
        lines: stream_with_limited_helper(),
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
            ("reports/cluster-608.md".to_string(), "FIXED\n\n## Self-check\n\nRan `sh tests/t.sh`: rc 0.\n".to_string()),
        ],
        commit_message: Some("fix lib.txt".to_string()),
        session_id: Some("sess-1".to_string()),
        usage: Usage { input: 110, output: 55, cost_usd: 0.5, ..Usage::default() },
        ..FakeStep::default()
    };
    let last = Arc::new(Mutex::new(None));
    let solo = claude_solo(Box::new(Seen { inner: FakeAdapter::new(vec![step]), last }), vec![helper("claude-h")], None);
    let out = run_fix(FixJob {
        cfg: &fx.cfg,
        store: &mut store,
        runner: &solo,
        runs_root: fx.dir.path().join("runs"),
        lane: "solo-1".to_string(),
        unit: "608".to_string(),
        model: "claude-a".to_string(),
        account: Some(personal(&fx)),
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap();
    assert_eq!(out, FixOutcome::InQa, "the driver's session counts although its subagent was limited");

    let sessions = store.sessions_for_unit("608").unwrap();
    let driver = sessions.iter().find(|s| s.purpose == "implementation").unwrap();
    assert_eq!(driver.model, "claude-a");
    assert_eq!(driver.cost_usd, Some(0.4), "the driver's row holds its own share");
    assert_eq!(driver.input_tokens, Some(100));
    let sub = sessions.iter().find(|s| s.purpose == "subagent:helper").expect("a row for the subagent");
    assert_eq!(sub.model, "claude-h");
    assert_eq!(sub.account.as_deref(), Some("personal"));
    assert_eq!(sub.cost_usd, Some(0.1));
    assert_eq!(sub.state, "limit");
    assert_eq!(store.lane_failed_in_a_row("solo-1").unwrap(), 0, "a subagent row is not a failed start of the lane");

    // The helper's model rests until its reset; the account and the driver's model do not.
    let rests = store.rests().unwrap();
    let rest = rests.iter().find(|r| r.target == "claude-h").expect("claude-h rests");
    assert_eq!(rest.until, Utc.with_ymd_and_hms(2026, 11, 26, 3, 0, 0).unwrap());
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "{rests:?}");
    assert!(store.blocks().unwrap().is_empty(), "no account block");

    // D-107: a reviewer of either family is not independent.
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    let fixers: Vec<&str> = u.data["fix_models"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(fixers.contains(&"claude-a") && fixers.contains(&"claude-h"), "{fixers:?}");
}

#[test]
fn a_limit_seen_while_a_subagent_ran_does_not_void_a_driver_that_finished() {
    let fx = fixture();
    let lines: Vec<String> = [
        json!({"type": "system", "subtype": "task_started", "tool_use_id": "t1", "subagent_type": "helper"}),
        json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": "seven_day", "resetsAt": 1795564800}}),
        json!({"type": "system", "subtype": "task_notification", "tool_use_id": "t1", "status": "failed", "summary": "stopped"}),
        json!({"type": "result", "is_error": false, "modelUsage": {"claude-a": {"inputTokens": 5, "outputTokens": 5, "costUSD": 0.2}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect();
    // The adapter turned the rejected event into a session limit (as claude.rs does for a driver).
    let step = FakeStep { lines, outcome: Some("limit".to_string()), until: Some(t0()), ..FakeStep::default() };
    let last = Arc::new(Mutex::new(None));
    let solo = claude_solo(Box::new(Seen { inner: FakeAdapter::new(vec![step]), last }), vec![helper("claude-h")], None);
    let run_dir = fx.dir.path().join("run2");
    let result = solo.run(&request(&fx, &run_dir), &CancelToken::default()).unwrap();
    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });
    let report = read_report(&run_dir).unwrap();
    let limited = report.subagents.iter().find(|s| s.model == "claude-h").expect("the helper carries the limit");
    assert!(limited.limit.is_some());
    assert_eq!(report.driver_usage.cost_usd, 0.2);
}

/// Plays an OpenCode driver: asks the delegate broker (through the socket the MCP config names) for
/// its tools, then calls `delegate_helper` three times.
struct OpencodeSim {
    answers: Arc<Mutex<Vec<Value>>>,
}

fn ask(socket: &str, msg: &Value) -> Value {
    let mut conn = UnixStream::connect(socket).unwrap();
    writeln!(conn, "{msg}").unwrap();
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

impl SessionRunner for OpencodeSim {
    fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let config: Value = serde_json::from_str(&req.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(config["permission"]["task"], "deny", "the provider's own config is kept");
        let server = &config["mcp"]["kads_delegate"];
        assert_eq!(server["command"][1], "delegate-relay");
        assert_eq!(req.env["KADS_BIN"], "/bin/kads", "the jail mounts the relay binary");
        let socket = server["command"][3].as_str().unwrap().to_string();
        let mut answers = self.answers.lock().unwrap();
        answers.push(ask(&socket, &json!({"op": "list"})));
        for task in ["rename x to y in src/lib.txt", "second task", "third task"] {
            answers.push(ask(&socket, &json!({"op": "call", "name": "delegate_helper", "arguments": {"task": task}})));
        }
        Ok(SessionResult {
            outcome: Outcome::Completed { rc: 0 },
            usage: Usage { input: 1000, output: 100, cost_usd: 0.02, ..Usage::default() },
            session_id: Some("ses_1".into()),
            text: "done".into(),
            log_path: req.run_dir.join("session.log"),
            started: Utc::now(),
            finished: Utc::now(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "opencode".to_string()
    }
}

#[test]
fn an_opencode_driver_delegates_through_the_broker_and_goes_on_alone_after_a_limit() {
    let fx = fixture();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let delegate = FakeAdapter::new(vec![
        FakeStep {
            report: Some("renamed x to y".to_string()),
            usage: Usage { input: 50, output: 20, cost_usd: 0.03, ..Usage::default() },
            session_id: Some("h-1".into()),
            ..FakeStep::default()
        },
        FakeStep { outcome: Some("limit".to_string()), until: Some(Utc.with_ymd_and_hms(2026, 11, 26, 3, 0, 0).unwrap()), ..FakeStep::default() },
    ]);
    let mut sub = helper("claude-h");
    sub.max_calls = 5;
    sub.account = Some(personal(&fx));
    // A short run directory: a unix socket path must fit in 108 bytes.
    let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let run_dir = short.path().join("r");
    let solo = SoloRunner {
        inner: Box::new(OpencodeSim { answers: Arc::clone(&answers) }),
        kind: DriverKind::Opencode,
        driver_model: "opencode-go/deepseek".to_string(),
        subs: vec![sub],
        delegates: vec![Box::new(delegate)],
        driver_prompt: "{subagents}".to_string(),
        availability: Box::new(|_, _| None),
        kads_bin: PathBuf::from("/bin/kads"),
        opencode_config: Some(r#"{"permission":{"*":"allow","task":"deny"}}"#.to_string()),
    };
    let mut req = request(&fx, &run_dir);
    req.model = "opencode-go/deepseek".into();
    req.account = None;
    let result = solo.run(&req, &CancelToken::default()).unwrap();
    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(result.usage.cost_usd, 0.02, "the driver keeps its own usage");

    let answers = answers.lock().unwrap();
    assert_eq!(answers[0]["tools"][0]["name"], "delegate_helper");
    assert_eq!(answers[1]["is_error"], false);
    assert!(answers[1]["text"].as_str().unwrap().starts_with("renamed x to y"), "{}", answers[1]);
    assert_eq!(answers[2]["is_error"], true);
    assert_eq!(answers[2]["text"], "claude-h unavailable until 2026-11-26 03:00 UTC (usage limit). Do the work yourself.");
    assert!(answers[3]["text"].as_str().unwrap().contains("unavailable: usage limit, resting until 2026-11-26 03:00 UTC"), "{}", answers[3]);

    let report = read_report(&run_dir).unwrap();
    assert_eq!(report.subagents.len(), 1);
    let h = &report.subagents[0];
    assert_eq!((h.calls, h.account.as_deref()), (2, Some("personal")), "the refused third call ran no session");
    assert_eq!(h.usage.cost_usd, 0.03);
    assert_eq!(h.limit.as_ref().unwrap().until, Some(Utc.with_ymd_and_hms(2026, 11, 26, 3, 0, 0).unwrap()));
    assert_eq!(report.used_models(), ["claude-h"]);
    let calls = fs::read_to_string(run_dir.join("delegate/calls.jsonl")).unwrap();
    let lines: Vec<Value> = calls.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["model"], "claude-h");
    assert_eq!(lines[0]["outcome"], "done");
    assert_eq!(lines[1]["outcome"], "limit");
    assert!(run_dir.join("delegate/01-helper/prompt.md").is_file());
    assert!(!run_dir.join("delegate.sock").exists(), "the socket is removed after the session");
}

/// A real Claude Code 2.1.330 stream (2026-11-22, trimmed of paths): a Haiku driver started a Sonnet
/// subagent in the background, which answered; the CLI then printed two result events.
#[test]
fn the_real_stream_splits_usage_by_model_and_counts_the_start() {
    let log = include_str!("fixtures/claude-2.1.330-subagent.jsonl");
    let sub = SoloSub { name: "kads-sonnet".to_string(), ..helper("claude-sonnet-5-5") };
    let scan = kads_job::solo::scan_claude_log(log, &[sub], "claude-haiku-5-5", t0());
    assert_eq!(scan.final_ok, Some(true));
    assert_eq!(scan.starts.get("kads-sonnet"), Some(&1));
    assert!(scan.unexpected.is_empty());
    assert!(scan.limits.is_empty());
    let sonnet = &scan.model_usage["claude-sonnet-5-5"];
    assert_eq!((sonnet.output, sonnet.cache_write), (4, 3501));
    assert!((sonnet.cost_usd - 0.0087965).abs() < 1e-9);
    let haiku = &scan.model_usage["claude-haiku-5-5"];
    assert!((haiku.cost_usd - 0.00084713).abs() < 1e-9);
}
