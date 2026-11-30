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

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use kads_adapters::{AccountSpec, AdapterError, Caps, CancelToken, FakeAdapter, FakeStep, Outcome, SessionRequest, SessionResult, Usage};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus, WindowKind};
use kads_core::records::{QuotaSample, Unit};
use kads_job::review_job::{run_review, ReviewJob, ReviewOutcome};
use kads_job::run::{run_fix, FixJob, FixOutcome, SessionRunner};
use kads_job::solo::{read_report, Availability, DriverKind, SoloRunner, SoloSub, BUILTIN_AGENTS, LEAN_READ_TOOLS, REVIEW_SUB_TOOLS};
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

[[lane]]
name = "plain-1"
kind = "bug"
runner = { model = "claude-a", effort = "medium" }
account = "personal"
tiers = ["bug-easy"]

# D-174: a review lane whose Claude driver hands evidence gathering to a weaker Claude subagent.
[[lane]]
name = "solo-qa"
role = "review"
runner = { model = "claude-a", effort = "medium" }
account = "personal"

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
        delegate: false,
        failover: Vec::new(),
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
        cost_cap_usd: Some(40.0),
        driver_quiet_s: 0,
        all_sessions: false,
        review_sessions: false,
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
    assert_eq!(tools, ["Read", "Edit", "Write", "Bash", "Grep", "Glob", "WebSearch", "WebFetch", "Agent"]);
    let agents_file = run_dir.join("agents.json");
    assert_eq!(got.extra_args[0], "--agents");
    assert_eq!(got.extra_args[1], agents_file.display().to_string());
    let deny = &got.extra_args[2];
    for builtin in BUILTIN_AGENTS {
        assert!(deny.contains(&format!("Agent({builtin})")), "{deny}");
    }
    assert!(deny.starts_with("--disallowedTools="), "one argument, so the variadic flag eats nothing: {deny}");
    assert!(deny.contains("Agent(fork)"), "{deny}");
    let settings_file = run_dir.join("solo-settings.json");
    assert_eq!(got.extra_args[3..7], ["--settings".to_string(), settings_file.display().to_string(), "--setting-sources".to_string(), String::new()]);
    assert_eq!(got.extra_args[7..], ["--max-budget-usd", "40"], "the driver model's cost cap bounds the whole session");
    assert_eq!(got.env["KADS_BIN"], "/bin/kads", "the budget hook's binary is mounted into the jail");
    let settings: Value = serde_json::from_str(&fs::read_to_string(&settings_file).unwrap()).unwrap();
    let hook = &settings["hooks"]["PreToolUse"][0];
    assert_eq!(hook["matcher"], "Agent|Task");
    let command = hook["hooks"][0]["command"].as_str().unwrap();
    assert!(command.starts_with("/bin/kads agent-budget --state ") && command.ends_with("--limit helper=2 || exit 2"), "{command}");
    assert_eq!(settings["env"]["CLAUDE_CODE_DISABLE_CLAUDE_MDS"], "1");
    assert_eq!(settings["env"]["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
    let agents: Value = serde_json::from_str(&fs::read_to_string(agents_file).unwrap()).unwrap();
    assert_eq!(agents["helper"]["model"], "claude-h");
    assert_eq!(agents["helper"]["effort"], "high");
    assert_eq!(agents["helper"]["prompt"], "Do the task; do not commit.");
    assert_eq!(agents["helper"]["tools"], json!(["Read", "Edit", "Write", "Bash", "Grep", "Glob", "WebSearch", "WebFetch"]));
    assert!(got.prompt.starts_with("the brief\n\n## Delegating"), "{}", got.prompt);
    assert!(got.prompt.contains("- `helper`: claude-h at high effort, at most 2 starts this session."), "{}", got.prompt);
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

/// One solo fix session whose helper hit "You've hit your weekly limit", through `run_fix`.
fn fix_with_limited_helper(fx: &Fixture, store: &mut Store) -> FixOutcome {
    fix_with_lines(fx, store, stream_with_limited_helper(), None)
}

/// One solo fix session (`helper`, max_calls 2) through `run_fix`, printing `lines`.
fn fix_with_lines(fx: &Fixture, store: &mut Store, lines: Vec<String>, outcome: Option<&str>) -> FixOutcome {
    store.upsert_unit(&unit("608")).unwrap();
    let step = FakeStep {
        outcome: outcome.map(str::to_string),
        lines,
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
    run_fix(FixJob {
        cfg: &fx.cfg,
        store,
        runner: &solo,
        runs_root: fx.dir.path().join("runs"),
        lane: "solo-1".to_string(),
        unit: "608".to_string(),
        model: "claude-a".to_string(),
        account: Some(personal(fx)),
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap()
}

/// The reset the fake CLI's "resets Nov 26, 3am" text names. It has no year, so the parser takes the
/// next such date at or after a day before now (the runner reads the real clock): a fixed 2026 date
/// goes stale the day after it passes.
fn next_nov_26() -> DateTime<Utc> {
    let now = Utc::now();
    let this_year = Utc.with_ymd_and_hms(now.year(), 11, 26, 3, 0, 0).unwrap();
    if this_year >= now - Duration::days(1) {
        this_year
    } else {
        Utc.with_ymd_and_hms(now.year() + 1, 11, 26, 3, 0, 0).unwrap()
    }
}

#[test]
fn a_subagent_weekly_limit_blocks_the_account_and_every_model_is_recorded() {
    let fx = fixture();
    let mut store = Store::open_in_memory().unwrap();
    let out = fix_with_limited_helper(&fx, &mut store);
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

    // A weekly limit with no fresh sample to rule the account out is the account's (D-110): personal
    // is blocked until the reset, so no next session is sent onto it; no model id rests for every account.
    let blocks = store.blocks().unwrap();
    let b = blocks.iter().find(|b| b.account == "personal").expect("personal is blocked");
    assert_eq!(b.until, Some(next_nov_26()));
    assert!(store.rests().unwrap().is_empty(), "{:?}", store.rests().unwrap());

    // D-107: a reviewer of either family is not independent.
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    let fixers: Vec<&str> = u.data["fix_models"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(fixers.contains(&"claude-a") && fixers.contains(&"claude-h"), "{fixers:?}");
}

#[test]
fn a_subagent_limit_the_accounts_fresh_samples_rule_out_rests_only_that_model() {
    let fx = fixture();
    let mut store = Store::open_in_memory().unwrap();
    for window in [WindowKind::SevenDay, WindowKind::Weekly, WindowKind::FiveHour] {
        store
            .insert_sample(&QuotaSample {
                account: "personal".to_string(),
                window,
                used_pct: 10.0,
                resets_at: Some(Utc::now() + Duration::days(3)),
                observed_at: Utc::now(),
                source: "test".to_string(),
            })
            .unwrap();
    }
    assert_eq!(fix_with_limited_helper(&fx, &mut store), FixOutcome::InQa);
    let rests = store.rests().unwrap();
    let rest = rests.iter().find(|r| r.target == "claude-h").expect("claude-h rests");
    assert_eq!(rest.until, next_nov_26());
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "{rests:?}");
    assert!(store.blocks().unwrap().is_empty(), "the account's own numbers say it is not spent");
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
    assert_eq!(limited.limit.as_ref().unwrap().window, Some(WindowKind::SevenDay), "settled as the account window it names");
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
        cost_cap_usd: None,
        driver_quiet_s: 0,
        all_sessions: false,
        review_sessions: false,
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

/// A 5-hour limit ends the driver with an error result, and the CLI then prints a second, empty result
/// (is_error false, zero turns). The empty one must not make the session look like a clean finish
/// (audit 2026-11-28, state/runs/new-p16-104.r1/session.log:207,213,214).
#[test]
fn an_empty_result_after_an_error_result_does_not_make_the_session_a_clean_finish() {
    let log = include_str!("fixtures/claude-limit-then-empty-result.jsonl");
    let scan = kads_job::solo::scan_claude_log(log, &[helper("claude-haiku-5-5")], "claude-sonnet-5-5", t0());
    assert_eq!(scan.final_ok, Some(false));
}

// ---- review findings 2026-11-22 (ported from the reviewer's scratch tests, inverted) ---------------

fn two_subs_solo(lines: Vec<Value>, outcome: Option<&str>) -> SoloRunner {
    let step = FakeStep { lines: lines.iter().map(Value::to_string).collect(), outcome: outcome.map(str::to_string), ..FakeStep::default() };
    let mut sonnet = helper("claude-s");
    sonnet.name = "sonnet".to_string();
    let mut haiku = helper("claude-h");
    haiku.name = "haiku".to_string();
    claude_solo(Box::new(FakeAdapter::new(vec![step])), vec![sonnet, haiku], None)
}

/// Finding 2: a limit goes only to the model that was running when it came, never to another one.
#[test]
fn a_limit_goes_to_the_running_subagent_and_never_to_an_innocent_one() {
    let fx = fixture();
    let lines = vec![
        json!({"type":"system","subtype":"task_started","tool_use_id":"t0","subagent_type":"haiku"}),
        json!({"type":"system","subtype":"task_notification","tool_use_id":"t0","status":"completed","summary":"ok"}),
        json!({"type":"system","subtype":"task_started","tool_use_id":"t1","subagent_type":"sonnet"}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"seven_day","resetsAt":1795564800}}),
        json!({"type":"system","subtype":"task_notification","tool_use_id":"t1","status":"failed","summary":"stopped"}),
        json!({"type":"result","is_error":false,"modelUsage":{
            "claude-a":{"inputTokens":5,"outputTokens":5,"costUSD":0.2},
            "claude-h":{"inputTokens":5,"outputTokens":5,"costUSD":0.01},
            "claude-s":{"inputTokens":5,"outputTokens":5,"costUSD":0.05}}}),
    ];
    let run_dir = fx.dir.path().join("r");
    let r = two_subs_solo(lines, Some("limit")).run(&request(&fx, &run_dir), &CancelToken::default()).unwrap();
    let rep = read_report(&run_dir).unwrap();
    assert!(rep.subagents.iter().find(|s| s.model == "claude-h").unwrap().limit.is_none(), "haiku had finished: {rep:?}");
    assert!(rep.subagents.iter().find(|s| s.model == "claude-s").unwrap().limit.is_some(), "sonnet was running: {rep:?}");
    assert_eq!(r.outcome, Outcome::Completed { rc: 0 });
}

/// Finding 5: with no final result event, the subagents that ran still count, with their own tokens.
#[test]
fn a_session_without_a_final_result_still_records_its_subagents() {
    let fx = fixture();
    let run_dir = fx.dir.path().join("r");
    let mut solo = two_subs_solo(Vec::new(), None);
    solo.inner = Box::new(FakeAdapter::new(vec![FakeStep {
        lines: solo_lines_again(),
        outcome: Some("stall".into()),
        usage: Usage { input: 5010, output: 505, ..Usage::default() },
        ..FakeStep::default()
    }]));
    let r = solo.run(&request(&fx, &run_dir), &CancelToken::default()).unwrap();
    let rep = read_report(&run_dir).unwrap();
    let used = rep.used_models();
    assert!(used.contains(&"claude-h".to_string()), "haiku ran: {rep:?}");
    assert!(used.contains(&"claude-s".to_string()), "no result: every offered subagent counts for D-107: {rep:?}");
    let h = rep.subagents.iter().find(|s| s.model == "claude-h").unwrap();
    assert_eq!((h.calls, h.usage.input, h.usage.output), (1, 5000, 500), "one message, counted once");
    assert_eq!((r.usage.input, r.usage.output), (10, 5), "the driver row does not absorb the subagent's tokens");
}

fn solo_lines_again() -> Vec<String> {
    [
        json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","model":"claude-a","content":[{"type":"tool_use","id":"t1","name":"Agent","input":{"subagent_type":"haiku"}}],"usage":{"input_tokens":10,"output_tokens":5}}}),
        json!({"type":"system","subtype":"task_started","tool_use_id":"t1","subagent_type":"haiku"}),
        json!({"type":"assistant","parent_tool_use_id":"t1","message":{"id":"m2","model":"claude-h","content":[{"type":"text","text":"edit"}],"usage":{"input_tokens":5000,"output_tokens":500}}}),
        json!({"type":"assistant","parent_tool_use_id":"t1","message":{"id":"m2","model":"claude-h","content":[{"type":"text","text":"edit"}],"usage":{"input_tokens":5000,"output_tokens":500}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect()
}

/// A relay that connects and never writes (OpenCode killed during startup).
struct SilentClient;

impl SessionRunner for SilentClient {
    fn run(&self, req: &SessionRequest, _c: &CancelToken) -> Result<SessionResult, AdapterError> {
        let cfg: Value = serde_json::from_str(&req.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        let sock = cfg["mcp"]["kads_delegate"]["command"][3].as_str().unwrap().to_string();
        let s = UnixStream::connect(&sock).unwrap();
        std::mem::forget(s);
        std::thread::sleep(std::time::Duration::from_millis(300));
        Ok(SessionResult {
            outcome: Outcome::Completed { rc: 0 },
            usage: Usage::default(),
            session_id: None,
            text: String::new(),
            log_path: req.run_dir.join("x.log"),
            started: Utc::now(),
            finished: Utc::now(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "opencode".into()
    }
}

/// A driver whose run panics.
struct Panics;

impl SessionRunner for Panics {
    fn run(&self, _req: &SessionRequest, _c: &CancelToken) -> Result<SessionResult, AdapterError> {
        panic!("driver blew up");
    }

    fn name(&self) -> String {
        "opencode".into()
    }
}

fn opencode_solo(inner: Box<dyn SessionRunner>, delegate: Box<dyn SessionRunner>) -> SoloRunner {
    SoloRunner {
        inner,
        kind: DriverKind::Opencode,
        driver_model: "ds".into(),
        subs: vec![helper("claude-h")],
        delegates: vec![delegate],
        driver_prompt: String::new(),
        availability: Box::new(|_, _| None),
        kads_bin: "/bin/kads".into(),
        opencode_config: None,
        cost_cap_usd: None,
        driver_quiet_s: 0,
        all_sessions: false,
        review_sessions: false,
    }
}

/// Finding 3: a silent relay connection, or a panic in the driver's run, never hangs the session.
#[test]
fn the_broker_never_hangs_the_session() {
    let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    for (n, inner) in [(0, Box::new(SilentClient) as Box<dyn SessionRunner>), (1, Box::new(Panics))] {
        let run_dir = short.path().join(format!("r{n}"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let solo = opencode_solo(inner, Box::new(FakeAdapter::new(vec![])));
            let mut req = SessionRequest { model: "ds".into(), account: None, ..request_bare(&run_dir) };
            req.cwd = run_dir.clone();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| solo.run(&req, &CancelToken::default()).is_ok()));
            let _ = tx.send(r);
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(20));
        assert!(got.is_ok(), "case {n}: the session did not return within 20 s");
    }
}

fn request_bare(run_dir: &Path) -> SessionRequest {
    SessionRequest {
        unit: "u".into(),
        lane: "l".into(),
        role: kads_core::model::LaneRole::Fix,
        purpose: "implementation".into(),
        model: "claude-a".into(),
        effort: None,
        prompt: "brief".into(),
        cwd: run_dir.to_path_buf(),
        run_dir: run_dir.to_path_buf(),
        write: true,
        resume: None,
        account: None,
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

/// Finding 1 and 6: a diagnostic (read-only) session on a solo lane runs the driver alone, with its own
/// tools and write mode, and no report from an earlier session survives.
#[test]
fn a_diagnostic_session_runs_the_driver_alone_and_clears_a_stale_report() {
    let fx = fixture();
    let run_dir = fx.dir.path().join("diag");
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(run_dir.join("subagents.json"), r#"{"driver":"x","subagents":[{"name":"old","model":"claude-h","calls":3}]}"#).unwrap();
    let last = Arc::new(Mutex::new(None));
    let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
    let solo = claude_solo(Box::new(seen), vec![helper("claude-h")], None);
    let mut req = request(&fx, &run_dir);
    req.purpose = "diagnostic".into();
    req.write = false;
    solo.run(&req, &CancelToken::default()).unwrap();
    let got = last.lock().unwrap().clone().unwrap();
    assert!(got.tools.is_none(), "the read-only default tools stay the adapter's choice");
    assert!(got.extra_args.is_empty());
    assert_eq!(got.prompt, "the brief");
    assert!(!got.write);
    assert!(read_report(&run_dir).is_none(), "the stale report is gone and none was written");
}

/// Records the delegate request and answers after a pause.
struct SlowDelegate {
    last: Arc<Mutex<Option<SessionRequest>>>,
}

impl SessionRunner for SlowDelegate {
    fn run(&self, req: &SessionRequest, _c: &CancelToken) -> Result<SessionResult, AdapterError> {
        *self.last.lock().unwrap() = Some(req.clone());
        std::thread::sleep(std::time::Duration::from_millis(800));
        Ok(SessionResult {
            outcome: Outcome::Completed { rc: 0 },
            usage: Usage::default(),
            session_id: None,
            text: "done".into(),
            log_path: req.run_dir.join("x.log"),
            started: Utc::now(),
            finished: Utc::now(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "claude".into()
    }
}

/// Calls `delegate_helper` twice at once.
struct TwoAtOnce {
    answers: Arc<Mutex<Vec<Value>>>,
}

impl SessionRunner for TwoAtOnce {
    fn run(&self, req: &SessionRequest, _c: &CancelToken) -> Result<SessionResult, AdapterError> {
        let cfg: Value = serde_json::from_str(&req.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        let sock = cfg["mcp"]["kads_delegate"]["command"][3].as_str().unwrap().to_string();
        let call = json!({"op": "call", "name": "delegate_helper", "arguments": {"task": "t"}});
        let handles: Vec<_> = (0..2)
            .map(|i| {
                let (sock, call) = (sock.clone(), call.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(i * 200));
                    ask(&sock, &call)
                })
            })
            .collect();
        for h in handles {
            self.answers.lock().unwrap().push(h.join().unwrap());
        }
        Ok(SessionResult {
            outcome: Outcome::Completed { rc: 0 },
            usage: Usage::default(),
            session_id: None,
            text: String::new(),
            log_path: req.run_dir.join("x.log"),
            started: Utc::now(),
            finished: Utc::now(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "opencode".into()
    }
}

/// Findings 10 and 11: a second call while one runs is refused at once, and the delegate inherits the
/// session's build environment.
#[test]
fn a_second_concurrent_delegate_call_is_refused_and_the_delegate_inherits_the_build_env() {
    let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let run_dir = short.path().join("r");
    let answers = Arc::new(Mutex::new(Vec::new()));
    let last = Arc::new(Mutex::new(None));
    let solo = opencode_solo(Box::new(TwoAtOnce { answers: Arc::clone(&answers) }), Box::new(SlowDelegate { last: Arc::clone(&last) }));
    let mut req = request_bare(&run_dir);
    req.model = "ds".into();
    req.env.insert("MAKEFLAGS".into(), "-j3".into());
    solo.run(&req, &CancelToken::default()).unwrap();
    let answers = answers.lock().unwrap();
    assert_eq!(answers.iter().filter(|a| a["is_error"] == false).count(), 1, "{answers:?}");
    assert!(answers.iter().any(|a| a["text"].as_str().unwrap_or("").contains("another delegate call is still running")), "{answers:?}");
    let child = last.lock().unwrap().clone().unwrap();
    assert_eq!(child.env["MAKEFLAGS"], "-j3");
    assert!(!child.env.contains_key("OPENCODE_CONFIG_CONTENT"), "the driver's own config is not the delegate's");
}

/// Finding 4: the Agent hook counts starts per subagent and refuses past the budget, and refuses any
/// agent type that is not a configured subagent (built-ins and `fork` included).
#[test]
fn the_agent_budget_hook_counts_and_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("b.json");
    let limits = vec![("helper".to_string(), 2)];
    let call = |kind: &str| kads_job::solo::agent_budget(&state, &limits, &json!({"tool_name": "Agent", "tool_input": {"subagent_type": kind}}).to_string());
    assert!(call("helper").is_ok());
    assert!(call("helper").is_ok());
    assert!(call("helper").unwrap_err().contains("budget spent (2 of 2 starts this session)"));
    assert!(call("general-purpose").unwrap_err().contains("not allowed"));
    assert!(call("fork").unwrap_err().contains("not allowed"));
    let none = kads_job::solo::agent_budget(&state, &limits, r#"{"tool_name":"Agent","tool_input":{}}"#);
    assert!(none.unwrap_err().contains("'general-purpose' is not allowed"), "a start with no type is the built-in default");
}


// ---- re-review 2026-11-22 (items A-D) --------------------------------------------------------------

/// A: a delegate call that could keep the silent OpenCode driver past its quiet limit is refused, and
/// no delegate session runs.
#[test]
fn a_delegate_call_that_would_pass_the_quiet_limit_is_refused() {
    let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let run_dir = short.path().join("r");
    let answers = Arc::new(Mutex::new(Vec::new()));
    let last = Arc::new(Mutex::new(None));
    let mut solo = opencode_solo(Box::new(OpencodeSim { answers: Arc::clone(&answers) }), Box::new(SlowDelegate { last: Arc::clone(&last) }));
    solo.driver_quiet_s = 700; // the helper's timeout_s is 600: 600 + 180 > 700
    solo.opencode_config = Some(r#"{"permission":{"*":"allow","task":"deny"}}"#.to_string());
    let mut req = request_bare(&run_dir);
    req.model = "ds".into();
    solo.run(&req, &CancelToken::default()).unwrap();
    let answers = answers.lock().unwrap();
    assert!(answers[1]["text"].as_str().unwrap().contains("would pass the 700s quiet limit"), "{answers:?}");
    assert!(last.lock().unwrap().is_none(), "no delegate session ran");
}

/// B: a model-specific limit type while a subagent ran still counts a driver that finished; the limit
/// keeps its window. A limit naming no configured subagent is the session's.
#[test]
fn a_model_specific_or_unknown_limit_during_a_subagent_still_counts_the_driver() {
    assert_eq!(kads_job::solo::limit_window("seven_day_sonnet"), Some(WindowKind::SevenDay));
    assert_eq!(kads_job::solo::limit_window("five_hour"), Some(WindowKind::FiveHour));
    assert_eq!(kads_job::solo::limit_window("mystery"), None);
    let fx = fixture();
    for (n, (agent, kind)) in [("helper", "seven_day_sonnet"), ("mystery", "weird_window")].into_iter().enumerate() {
        let lines: Vec<String> = [
            json!({"type": "system", "subtype": "task_started", "tool_use_id": "t1", "subagent_type": agent}),
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": kind, "resetsAt": 1795564800}}),
            json!({"type": "result", "is_error": false, "modelUsage": {"claude-a": {"inputTokens": 5, "outputTokens": 5, "costUSD": 0.2}}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect();
        let step = FakeStep { lines, outcome: Some("limit".to_string()), until: Some(t0()), ..FakeStep::default() };
        let solo = claude_solo(Box::new(FakeAdapter::new(vec![step])), vec![helper("claude-h")], None);
        let run_dir = fx.dir.path().join(format!("b{n}"));
        let result = solo.run(&request(&fx, &run_dir), &CancelToken::default()).unwrap();
        assert_eq!(result.outcome, Outcome::Completed { rc: 0 }, "{kind}");
        let report = read_report(&run_dir).unwrap();
        if agent == "helper" {
            let h = report.subagents.iter().find(|s| s.model == "claude-h").unwrap();
            assert_eq!(h.limit.as_ref().unwrap().window, Some(WindowKind::SevenDay));
        } else {
            assert_eq!(report.session_limits.len(), 1, "{report:?}");
            assert!(report.session_limits[0].reason.contains("usage limit"), "reads as a plan limit");
        }
    }
}

/// C: the hook refuses when it cannot run (`|| exit 2`), and starts past a budget that the stream shows
/// are recorded and raised as a pipeline notice.
#[test]
fn a_budget_breach_is_recorded_and_noticed() {
    let fx = fixture();
    let mut store = Store::open_in_memory().unwrap();
    let mut lines = Vec::new();
    for i in 0..3 {
        lines.push(json!({"type": "system", "subtype": "task_started", "tool_use_id": format!("t{i}"), "subagent_type": "helper"}).to_string());
        lines.push(json!({"type": "system", "subtype": "task_notification", "tool_use_id": format!("t{i}"), "status": "completed", "summary": "ok"}).to_string());
    }
    lines.push(json!({"type": "result", "is_error": false, "modelUsage": {"claude-a": {"inputTokens": 5, "outputTokens": 5, "costUSD": 0.2}}}).to_string());
    fix_with_lines(&fx, &mut store, lines, None);
    let notices = store.events(&kads_store::EventFilter { kind: Some(kads_core::model::EventKind::Notify), ..Default::default() }).unwrap();
    let n = notices.iter().find(|e| e.summary.contains("subagent helper started 3 times, budget 2")).expect("a notice");
    assert_eq!(n.data["severity"], "pipeline");
    let settings = kads_job::solo::claude_settings_json(Path::new("/bin/kads"), Path::new("/r/b.json"), &[&helper("claude-h")]);
    let command = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap();
    assert!(command.ends_with(" || exit 2"), "{command}");
}

/// D: a stalled session's subagent row has no cost (budgets price its tokens), not a zero.
#[test]
fn a_stalled_sessions_subagent_row_leaves_its_cost_to_be_priced() {
    let fx = fixture();
    let mut store = Store::open_in_memory().unwrap();
    let lines: Vec<String> = solo_lines_again().into_iter().map(|l| l.replace("\"haiku\"", "\"helper\"")).collect();
    fix_with_lines(&fx, &mut store, lines, Some("stall"));
    let sessions = store.sessions_for_unit("608").unwrap();
    let sub = sessions.iter().find(|s| s.purpose == "subagent:helper").expect("a row for the helper");
    assert_eq!(sub.input_tokens, Some(5000));
    assert_eq!(sub.cost_usd, None, "{sub:?}");
}

/// D-145: an OpenCode driver's delegate whose account is unavailable runs on the first failover
/// account that is available, for that session; with every failover refused it is left out.
#[test]
fn an_opencode_delegate_moves_to_an_available_failover_account() {
    let fx = fixture();
    let work = AccountSpec { name: "work".to_string(), ..personal(&fx) };
    let steps = || {
        vec![
            FakeStep { report: Some("renamed x to y".to_string()), ..FakeStep::default() },
            FakeStep { report: Some("second".to_string()), ..FakeStep::default() },
        ]
    };
    let run = |availability: Availability, dir: &str| {
        let answers = Arc::new(Mutex::new(Vec::new()));
        let last = Arc::new(Mutex::new(None));
        let mut sub = helper("claude-h");
        sub.max_calls = 2;
        sub.account = Some(personal(&fx));
        sub.failover = vec![work.clone()];
        let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
        let run_dir = short.path().join(dir);
        let solo = SoloRunner {
            inner: Box::new(OpencodeSim { answers: Arc::clone(&answers) }),
            kind: DriverKind::Opencode,
            driver_model: "opencode-go/deepseek".to_string(),
            subs: vec![sub],
            delegates: vec![Box::new(Seen { inner: FakeAdapter::new(steps()), last: Arc::clone(&last) })],
            driver_prompt: "{subagents}".to_string(),
            availability,
            kads_bin: PathBuf::from("/bin/kads"),
            opencode_config: Some(r#"{"permission":{"*":"allow","task":"deny"}}"#.to_string()),
            cost_cap_usd: None,
            driver_quiet_s: 0,
            all_sessions: false,
            review_sessions: false,
        };
        let mut req = request(&fx, &run_dir);
        req.model = "opencode-go/deepseek".into();
        req.account = None;
        solo.run(&req, &CancelToken::default()).unwrap();
        let seen = last.lock().unwrap().clone();
        let answers = answers.lock().unwrap().clone();
        (read_report(&run_dir).unwrap(), seen, answers, short)
    };

    // personal is blocked, work admits: the delegate runs on work and the report says so.
    let (report, seen, answers, _keep) = run(
        Box::new(|_, a| (a == Some("personal")).then(|| "account personal is blocked (limit)".to_string())),
        "a",
    );
    assert_eq!(seen.expect("the delegate ran").account.map(|a| a.name).as_deref(), Some("work"));
    assert_eq!(answers[1]["is_error"], false, "{}", answers[1]);
    assert_eq!(report.subagents[0].account.as_deref(), Some("work"));
    assert!(report.notes.iter().any(|n| n.contains("runs on failover account work")), "{:?}", report.notes);
    assert!(report.unavailable.is_empty(), "{:?}", report.unavailable);

    // work is refused too (protected hours): the delegate is left out and says why, for both.
    let (report, seen, _, _keep) = run(
        Box::new(|_, a| match a {
            Some("personal") => Some("account personal is blocked (limit)".to_string()),
            Some("work") => Some("work protected 09:00-17:00".to_string()),
            _ => None,
        }),
        "b",
    );
    assert!(seen.is_none(), "no delegate session ran");
    assert_eq!(report.unavailable.len(), 1, "{:?}", report.unavailable);
    assert!(report.unavailable[0].contains("failover work: work protected"), "{:?}", report.unavailable);

    // personal available: no move.
    let (report, seen, _, _keep) = run(Box::new(|_, _| None), "c");
    assert_eq!(seen.unwrap().account.map(|a| a.name).as_deref(), Some("personal"));
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

// ---- D-150: a Claude driver's non-Anthropic subagent is a delegate through the broker -------------

/// Plays a Claude driver with a delegate: reads the relay's MCP config from its `--mcp-config=` argument,
/// asks the broker for its tools and calls `delegate_deepseek` once, then prints a final result.
struct ClaudeDelegateSim {
    answers: Arc<Mutex<Vec<Value>>>,
    last: Arc<Mutex<Option<SessionRequest>>>,
}

impl SessionRunner for ClaudeDelegateSim {
    fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        *self.last.lock().unwrap() = Some(req.clone());
        let file = req.extra_args.iter().find_map(|a| a.strip_prefix("--mcp-config=")).expect("--mcp-config= argument");
        let doc: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        let server = &doc["mcpServers"]["kads_delegate"];
        let socket = server["args"][2].as_str().unwrap().to_string();
        let mut answers = self.answers.lock().unwrap();
        answers.push(ask(&socket, &json!({"op": "list"})));
        answers.push(ask(&socket, &json!({"op": "call", "name": "delegate_deepseek", "arguments": {"task": "rename x to y in src/lib.txt"}})));
        let log = req.run_dir.join("session.log");
        let result = json!({"type": "result", "is_error": false, "result": "FIXED",
            "modelUsage": {"claude-a": {"inputTokens": 100, "outputTokens": 50, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "costUSD": 0.4}}});
        fs::write(&log, format!("{result}\n")).unwrap();
        Ok(SessionResult {
            outcome: Outcome::Completed { rc: 0 },
            usage: Usage { input: 100, output: 50, cost_usd: 0.4, ..Usage::default() },
            session_id: Some("ses_c".into()),
            text: "FIXED".into(),
            log_path: log,
            started: Utc::now(),
            finished: Utc::now(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "claude".to_string()
    }
}

fn vibe_account() -> AccountSpec {
    AccountSpec {
        name: "mistral-vibe".to_string(),
        config_dir: PathBuf::from("/nonexistent/vibe-home"),
        allow_default_dir: false,
        check_config_dir: false,
        identity_command: Vec::new(),
        expect_identity: String::new(),
    }
}

#[test]
fn a_claude_driver_gets_a_non_anthropic_subagent_as_a_delegate_tool_beside_its_native_subagents() {
    let fx = fixture();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let last = Arc::new(Mutex::new(None));
    let delegate_last = Arc::new(Mutex::new(None));
    let delegate = Seen {
        inner: FakeAdapter::new(vec![FakeStep {
            report: Some("renamed x to y".to_string()),
            usage: Usage { input: 70, output: 30, cost_usd: 0.01, ..Usage::default() },
            session_id: Some("v-1".into()),
            ..FakeStep::default()
        }]),
        last: Arc::clone(&delegate_last),
    };
    let mut ds = helper("deepseek-v4-1-flash-1017");
    ds.name = "deepseek".to_string();
    ds.delegate = true;
    ds.max_calls = 3;
    ds.timeout_s = 900;
    ds.account = Some(vibe_account());
    let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let run_dir = short.path().join("r");
    let mut solo = claude_solo(
        Box::new(ClaudeDelegateSim { answers: Arc::clone(&answers), last: Arc::clone(&last) }),
        vec![helper("claude-h"), ds],
        None,
    );
    solo.delegates = vec![Box::new(delegate)];
    let req = request(&fx, &run_dir);
    let result = solo.run(&req, &CancelToken::default()).unwrap();
    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });

    let got = last.lock().unwrap().clone().unwrap();
    // The native Claude subagent keeps the Agent tool path; the delegate is not a Claude agent.
    assert!(got.extra_args.contains(&"--agents".to_string()), "{:?}", got.extra_args);
    let agents: Value = serde_json::from_str(&fs::read_to_string(run_dir.join("agents.json")).unwrap()).unwrap();
    assert!(agents.get("helper").is_some() && agents.get("deepseek").is_none(), "{agents}");
    let settings = fs::read_to_string(run_dir.join("solo-settings.json")).unwrap();
    assert!(settings.contains("--limit helper=2") && !settings.contains("deepseek"), "{settings}");
    // The relay: one `=` argument each, so the variadic flags eat nothing after them.
    let mcp_file = run_dir.join("delegate-mcp.json");
    assert!(got.extra_args.contains(&format!("--mcp-config={}", mcp_file.display())), "{:?}", got.extra_args);
    assert!(got.extra_args.contains(&"--allowedTools=mcp__kads_delegate__delegate_deepseek".to_string()), "{:?}", got.extra_args);
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_file).unwrap()).unwrap();
    let server = &doc["mcpServers"]["kads_delegate"];
    assert_eq!(server["command"], "/bin/kads");
    assert_eq!(server["args"][0], "delegate-relay");
    assert_eq!(server["args"][1], "--socket");
    assert_eq!(server["timeout"], json!((900 + 120) * 1000));
    assert_eq!(server["alwaysLoad"], true);
    assert_eq!(got.env["KADS_BIN"], "/bin/kads", "the jail mounts the relay binary");
    assert!(got.prompt.contains("- tool `mcp__kads_delegate__delegate_deepseek`: deepseek-v4-1-flash-1017 at high effort, at most 3 calls"), "{}", got.prompt);
    assert!(got.prompt.contains("- `helper`: claude-h at high effort, at most 2 starts this session."), "{}", got.prompt);

    // The broker lists only the delegate and runs it through its own runner, on its own account.
    let answers = answers.lock().unwrap();
    let tools: Vec<&str> = answers[0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tools, ["delegate_deepseek"]);
    assert_eq!(answers[1]["is_error"], false, "{}", answers[1]);
    assert!(answers[1]["text"].as_str().unwrap().starts_with("renamed x to y"), "{}", answers[1]);
    let child = delegate_last.lock().unwrap().clone().unwrap();
    assert_eq!(child.model, "deepseek-v4-1-flash-1017");
    assert_eq!(child.account.as_ref().map(|a| a.name.as_str()), Some("mistral-vibe"));
    assert_eq!(child.purpose, "subagent:deepseek");

    let report = read_report(&run_dir).unwrap();
    let d = report.subagents.iter().find(|s| s.name == "deepseek").expect("the delegate is in the report");
    assert_eq!((d.calls, d.account.as_deref(), d.usage.cost_usd), (1, Some("mistral-vibe"), 0.01));
    assert!(report.used_models().contains(&"deepseek-v4-1-flash-1017".to_string()), "{:?}", report.used_models());
    assert!(!report.subagents.iter().any(|s| s.name == "helper"), "the native helper never started: {:?}", report.subagents);
    let calls = fs::read_to_string(run_dir.join("delegate/calls.jsonl")).unwrap();
    assert!(calls.contains("\"model\":\"deepseek-v4-1-flash-1017\""), "{calls}");
    assert!(!run_dir.join("delegate.sock").exists(), "the socket is removed after the session");
}

#[test]
fn a_claude_driver_with_only_claude_subagents_gets_no_relay() {
    let fx = fixture();
    let last = Arc::new(Mutex::new(None));
    let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
    let solo = claude_solo(Box::new(seen), vec![helper("claude-h")], None);
    let run_dir = fx.dir.path().join("run");
    solo.run(&request(&fx, &run_dir), &CancelToken::default()).unwrap();
    let got = last.lock().unwrap().clone().unwrap();
    assert!(!got.extra_args.iter().any(|a| a.starts_with("--mcp-config") || a.starts_with("--allowedTools")), "{:?}", got.extra_args);
    assert!(!run_dir.join("delegate-mcp.json").exists());
}

#[test]
fn a_claude_drivers_delegate_on_a_limited_account_moves_to_its_failover() {
    let fx = fixture();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let last = Arc::new(Mutex::new(None));
    let delegate_last = Arc::new(Mutex::new(None));
    let delegate = Seen {
        inner: FakeAdapter::new(vec![FakeStep { report: Some("ok".to_string()), ..FakeStep::default() }]),
        last: Arc::clone(&delegate_last),
    };
    let mut ds = helper("deepseek-v4-1-flash-1017");
    ds.name = "deepseek".to_string();
    ds.delegate = true;
    ds.account = Some(vibe_account());
    ds.failover = vec![AccountSpec { name: "opencode-go".to_string(), ..vibe_account() }];
    let short = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let run_dir = short.path().join("r");
    let mut solo = claude_solo(
        Box::new(ClaudeDelegateSim { answers: Arc::clone(&answers), last: Arc::clone(&last) }),
        vec![ds],
        None,
    );
    solo.delegates = vec![Box::new(delegate)];
    // The driver's own account is fine; the delegate's primary is limited, its failover is not.
    solo.availability = Box::new(|_, account| (account == Some("mistral-vibe")).then(|| "monthly limit".to_string()));
    solo.run(&request(&fx, &run_dir), &CancelToken::default()).unwrap();
    let child = delegate_last.lock().unwrap().clone().unwrap();
    assert_eq!(child.account.as_ref().map(|a| a.name.as_str()), Some("opencode-go"));
    let got = last.lock().unwrap().clone().unwrap();
    assert!(!got.extra_args.contains(&"--agents".to_string()), "no native subagent, no Agent tool: {:?}", got.extra_args);
    let report = read_report(&run_dir).unwrap();
    assert!(report.notes.iter().any(|n| n.contains("runs on failover account opencode-go")), "{:?}", report.notes);
}

/// Plays a Codex driver (D-158): reads the `-c mcp_servers.kads_delegate.*` overrides, asks the broker
/// for its tools through the socket they name (with the long-path helper, as the relay does), and calls
/// `delegate_terra` once.
struct CodexSim {
    seen: Arc<Mutex<Option<SessionRequest>>>,
    answers: Arc<Mutex<Vec<Value>>>,
}

impl SessionRunner for CodexSim {
    fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        *self.seen.lock().unwrap() = Some(req.clone());
        let args = req.extra_args.join("\n");
        let socket = args
            .lines()
            .find_map(|l| l.strip_prefix("mcp_servers.kads_delegate.args=[\"delegate-relay\", \"--socket\", \""))
            .and_then(|rest| rest.strip_suffix("\"]"))
            .expect("the relay's socket is in the overrides")
            .to_string();
        let ask_long = |msg: &Value| -> Value {
            let mut conn = kads_core::unix_socket::connect(Path::new(&socket)).unwrap();
            writeln!(conn, "{msg}").unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };
        let mut answers = self.answers.lock().unwrap();
        answers.push(ask_long(&json!({"op": "list"})));
        answers.push(ask_long(&json!({"op": "call", "name": "delegate_terra", "arguments": {"task": "summarise the bar log"}})));
        Ok(SessionResult {
            outcome: Outcome::Completed { rc: 0 },
            usage: Usage { input: 100, output: 10, ..Usage::default() },
            session_id: None,
            text: "{\"outcome\":\"done\",\"summary\":\"ok\"}".into(),
            log_path: req.run_dir.join("session.log"),
            started: Utc::now(),
            finished: Utc::now(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "codex".to_string()
    }
}

/// D-158: the train supervisor (a Codex driver on a runner-less supervise lane) gets its Terra
/// delegate in a supervise session (not an implementation run, not a write session), at a run
/// directory deeper than sun_path, and Codex is told to wait for the call.
#[test]
fn a_codex_supervise_driver_delegates_to_terra_through_the_broker_at_a_long_run_dir() {
    let fx = fixture();
    let deep = fx.dir.path().join("state/runs/train-watch-20261124045218-3cb5/01-train-watch/children/01-session");
    assert!(deep.join("delegate.sock").as_os_str().len() > 108, "{}", deep.display());
    let delegate = FakeAdapter::new(vec![FakeStep {
        report: Some("the bar failed in NoteCanvasComplexityGate".to_string()),
        usage: Usage { input: 900, output: 80, cache_read: 5000, ..Usage::default() },
        ..FakeStep::default()
    }]);
    let delegate_seen = Arc::new(Mutex::new(None));
    let delegate = Seen { inner: delegate, last: Arc::clone(&delegate_seen) };
    let terra = SoloSub {
        name: "terra".to_string(),
        model: "gpt-6.1-terra".to_string(),
        effort: Some(kads_core::model::Effort::Medium),
        description: "GPT 6.1 Terra (medium): legwork".to_string(),
        prompt: "You are a worker of the train supervisor.".to_string(),
        tools: Vec::new(),
        max_calls: 8,
        timeout_s: 1200,
        account: Some(AccountSpec { name: "codex".into(), ..personal(&fx) }),
        delegate: true,
        failover: Vec::new(),
    };
    let seen = Arc::new(Mutex::new(None));
    let answers = Arc::new(Mutex::new(Vec::new()));
    let solo = SoloRunner {
        inner: Box::new(CodexSim { seen: Arc::clone(&seen), answers: Arc::clone(&answers) }),
        kind: DriverKind::Codex,
        driver_model: "gpt-6.2-sol".to_string(),
        subs: vec![terra],
        delegates: vec![Box::new(delegate)],
        driver_prompt: "## Workers\n\n{subagents}".to_string(),
        availability: Box::new(|_, _| None),
        kads_bin: PathBuf::from("/bin/kads"),
        opencode_config: None,
        cost_cap_usd: None,
        driver_quiet_s: 1500,
        all_sessions: true,
        review_sessions: false,
    };
    let mut req = request(&fx, &deep);
    req.env.insert("KADS_SESSION".into(), "sol-token".into());
    req.env.insert("KADS_CODEX_MCP_CONFIG".into(), "/run/codex-config.toml".into());
    req.env.insert("MAKEFLAGS".into(), "-j4".into());
    req.purpose = "train-watch".into();
    req.write = false;
    req.model = "gpt-6.2-sol".into();
    req.caps = Caps { quiet_s: 1800, heartbeat_s: 1800, ..Caps::default() };
    let result = solo.run(&req, &CancelToken::default()).unwrap();
    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });

    let got = seen.lock().unwrap().clone().unwrap();
    assert!(got.extra_args.contains(&"mcp_servers.kads_delegate.command=\"/bin/kads\"".to_string()), "{:?}", got.extra_args);
    assert!(got.extra_args.contains(&"mcp_servers.kads_delegate.tool_timeout_sec=1320".to_string()), "{:?}", got.extra_args);
    assert_eq!(got.env["KADS_BIN"], "/bin/kads", "the jail mounts the relay binary");
    assert!(got.prompt.contains("## Workers"), "{}", got.prompt);
    assert!(got.prompt.contains("- tool `delegate_terra`: gpt-6.1-terra at medium effort, at most 8 calls this session."), "{}", got.prompt);

    let answers = answers.lock().unwrap();
    assert_eq!(answers[0]["tools"][0]["name"], "delegate_terra");
    assert_eq!(answers[1]["is_error"], false, "{}", answers[1]);
    assert!(answers[1]["text"].as_str().unwrap().starts_with("the bar failed in NoteCanvasComplexityGate"), "{}", answers[1]);
    let report = read_report(&deep).unwrap();
    let t = &report.subagents[0];
    assert_eq!((t.name.as_str(), t.calls, t.account.as_deref()), ("terra", 1, Some("codex")));
    assert_eq!((t.usage.input, t.usage.output, t.usage.cache_read), (900, 80, 5000), "the worker's tokens are recorded");
    let calls = fs::read_to_string(deep.join("delegate/calls.jsonl")).unwrap();
    assert!(calls.contains("\"model\":\"gpt-6.1-terra\""), "{calls}");
    assert!(!deep.join("delegate.sock").exists(), "the socket is removed after the session");
    let d = delegate_seen.lock().unwrap().clone().unwrap();
    assert!(!d.env.contains_key("KADS_SESSION") && !d.env.contains_key("KADS_CODEX_MCP_CONFIG"), "a worker never gets its driver's MCP session: {:?}", d.env);
    assert_eq!(d.env["MAKEFLAGS"], "-j4", "the build environment is passed on");
    assert!(d.write, "the worker may edit the repair checkout");
}

// ---- D-174: subagents in a review lane's review sessions ---------------------------------------

/// A review session's request, as `review_job` builds it (role review, purpose `review`).
fn review_request(fx: &Fixture, run_dir: &Path, write: bool) -> SessionRequest {
    let mut req = request(fx, run_dir);
    req.lane = "solo-qa".into();
    req.role = kads_core::model::LaneRole::Review;
    req.purpose = "review".into();
    req.prompt = "the review brief".into();
    req.write = write;
    req
}

/// D-174: on a review lane, a review session's Claude driver gets its subagents with read-only tools:
/// no Edit or Write, whatever the subagent names, and the driver keeps the tools it had plus Agent.
#[test]
fn a_review_session_on_a_review_lane_gets_read_only_subagents() {
    let fx = fixture();
    for write in [false, true] {
        let last = Arc::new(Mutex::new(None));
        let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
        let mut named = helper("claude-h");
        named.name = "named".into();
        named.tools = vec!["Read".into(), "Edit".into(), "Bash".into(), "Write".into(), "Grep".into()];
        let mut bare = helper("claude-h");
        bare.prompt = String::new();
        let mut solo = claude_solo(Box::new(seen), vec![bare, named], None);
        solo.review_sessions = true;
        let run_dir = fx.dir.path().join(format!("review-{write}"));
        solo.run(&review_request(&fx, &run_dir, write), &CancelToken::default()).unwrap();
        let got = last.lock().unwrap().clone().unwrap();
        // The driver: the adapter's own default for this write mode, plus the Agent tool.
        let mut want: Vec<String> = if write {
            ["Read", "Edit", "Write", "Bash", "Grep", "Glob", "WebSearch", "WebFetch"].iter().map(|s| s.to_string()).collect()
        } else {
            LEAN_READ_TOOLS.iter().map(|s| s.to_string()).collect()
        };
        want.push("Agent".into());
        assert_eq!(got.tools.as_deref(), Some(want.as_slice()), "write={write}");
        assert_eq!(got.write, write, "the review's own write mode is kept");
        assert_eq!(got.extra_args[0], "--agents");
        let agents_file = run_dir.join("agents.json");
        assert_eq!(got.extra_args[1], agents_file.display().to_string());
        let agents: Value = serde_json::from_str(&fs::read_to_string(agents_file).unwrap()).unwrap();
        assert_eq!(agents["helper"]["tools"], json!(REVIEW_SUB_TOOLS), "write={write}: the read set by default");
        assert_eq!(agents["named"]["tools"], json!(["Read", "Bash", "Grep"]), "write={write}: Edit and Write are stripped");
        assert_eq!(agents["helper"]["model"], "claude-h");
        let prompt = agents["helper"]["prompt"].as_str().unwrap();
        assert!(prompt.contains("subagent of a review session") && prompt.contains("Do not edit"), "{prompt}");
        assert_eq!(agents["named"]["prompt"], "Do the task; do not commit.", "a configured prompt is kept");
        // The driver prompt is appended to the review brief, as to a fix brief.
        assert!(got.prompt.starts_with("the review brief\n\n## Delegating"), "{}", got.prompt);
        assert!(got.prompt.contains("- `helper`: claude-h at high effort, at most 2 starts this session."), "{}", got.prompt);
        assert!(got.prompt.contains("read-only evidence gathering"), "{}", got.prompt);
        let report = read_report(&run_dir).expect("the session's report");
        assert_eq!(report.driver, "claude-a");
    }
}

/// D-174: a review session on a lane that is not a review lane (`review_sessions` off, as every lane
/// before D-174) runs the driver alone, exactly as before: no tools, no arguments, the brief unchanged.
#[test]
fn a_review_session_without_review_subagents_runs_the_driver_alone_as_before() {
    let fx = fixture();
    for write in [false, true] {
        let last = Arc::new(Mutex::new(None));
        let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
        let solo = claude_solo(Box::new(seen), vec![helper("claude-h")], None);
        assert!(!solo.review_sessions);
        let run_dir = fx.dir.path().join(format!("plain-review-{write}"));
        let req = review_request(&fx, &run_dir, write);
        solo.run(&req, &CancelToken::default()).unwrap();
        let got = last.lock().unwrap().clone().unwrap();
        assert!(got.tools.is_none());
        assert!(got.extra_args.is_empty());
        assert!(got.env.is_empty());
        assert_eq!(got.prompt, "the review brief");
        assert_eq!(got.write, write);
        assert!(!run_dir.join("agents.json").exists());
        assert!(read_report(&run_dir).is_none(), "no report is written for a plain session");
    }
    // A review lane's runner does not offer its subagents to a session that is not a review.
    let last = Arc::new(Mutex::new(None));
    let seen = Seen { inner: FakeAdapter::new(vec![FakeStep::default()]), last: Arc::clone(&last) };
    let mut solo = claude_solo(Box::new(seen), vec![helper("claude-h")], None);
    solo.review_sessions = true;
    let run_dir = fx.dir.path().join("qa-diag");
    let mut req = review_request(&fx, &run_dir, false);
    req.purpose = "diagnostic".into();
    solo.run(&req, &CancelToken::default()).unwrap();
    let got = last.lock().unwrap().clone().unwrap();
    assert!(got.tools.is_none() && got.extra_args.is_empty(), "{got:?}");
}

/// D-174: a review whose driver started a Haiku helper. The verdict is the driver's (accepted as
/// before); the helper gets its own session row (role review), and the unit's fix models are not
/// touched (D-107: a reviewer's helper did not fix the branch).
#[test]
fn a_review_with_a_subagent_records_its_session_and_leaves_the_fix_models_alone() {
    let fx = fixture();
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&unit("700")).unwrap();
    let fix_step = FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
            ("reports/cluster-700.md".to_string(), "FIXED\n\n## Self-check\n\nRan `sh tests/t.sh`: rc 0.\n".to_string()),
        ],
        commit_message: Some("fix lib.txt".to_string()),
        session_id: Some("sess-1".to_string()),
        ..FakeStep::default()
    };
    let fixed = run_fix(FixJob {
        cfg: &fx.cfg,
        store: &mut store,
        runner: &FakeAdapter::new(vec![fix_step]),
        runs_root: fx.dir.path().join("runs"),
        lane: "plain-1".to_string(),
        unit: "700".to_string(),
        model: "claude-a".to_string(),
        account: Some(personal(&fx)),
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap();
    assert_eq!(fixed, FixOutcome::InQa);
    let fix_models_before = store.get_unit("700").unwrap().unwrap().data["fix_models"].clone();
    assert_eq!(fix_models_before, json!(["claude-a"]), "a lane without subagents: the driver alone fixed it");

    let answer = format!(
        "Reviewed.\n\n```json\n{}\n```\n",
        json!({"verdict": "ACCEPT", "summary": "reviewed the whole range; the helper ran tests/t.sh: rc 0", "blocking": [], "notes": [], "rework_instructions": ""})
    );
    let lines: Vec<String> = [
        json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": "m1", "model": "claude-a",
            "content": [{"type": "tool_use", "id": "t1", "name": "Agent", "input": {"subagent_type": "helper", "prompt": "run tests/t.sh"}}],
            "usage": {"input_tokens": 10, "output_tokens": 5}}}),
        json!({"type": "system", "subtype": "task_started", "tool_use_id": "t1", "subagent_type": "helper"}),
        json!({"type": "assistant", "parent_tool_use_id": "t1", "subagent_type": "helper", "message": {"id": "m2", "model": "claude-h",
            "content": [{"type": "text", "text": "rc 0"}], "usage": {"input_tokens": 300, "output_tokens": 20}}}),
        json!({"type": "system", "subtype": "task_notification", "tool_use_id": "t1", "status": "completed", "summary": "rc 0"}),
        json!({"type": "result", "is_error": false, "total_cost_usd": 0.3, "result": "ACCEPT",
            "modelUsage": {
                "claude-a": {"inputTokens": 100, "outputTokens": 50, "costUSD": 0.2},
                "claude-h": {"inputTokens": 300, "outputTokens": 20, "costUSD": 0.1}
            }}),
    ]
    .iter()
    .map(Value::to_string)
    .collect();
    let step = FakeStep { lines, report: Some(answer), usage: Usage { input: 400, output: 70, cost_usd: 0.3, ..Usage::default() }, ..FakeStep::default() };
    let last = Arc::new(Mutex::new(None));
    let mut solo = claude_solo(Box::new(Seen { inner: FakeAdapter::new(vec![step]), last: Arc::clone(&last) }), vec![helper("claude-h")], None);
    solo.review_sessions = true;
    let out = run_review(ReviewJob {
        cfg: &fx.cfg,
        store: &mut store,
        runner: &solo,
        runs_root: fx.dir.path().join("runs"),
        lane: "solo-qa".to_string(),
        unit: "700".to_string(),
        model: "claude-a".to_string(),
        account: Some(personal(&fx)),
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap();
    assert_eq!(out, ReviewOutcome::Accepted { verdict: kads_core::model::Verdict::Accept });
    let got = last.lock().unwrap().clone().unwrap();
    assert!(got.extra_args.iter().any(|a| a == "--agents"), "the review got its subagent: {:?}", got.extra_args);

    let sessions = store.sessions_for_unit("700").unwrap();
    let driver = sessions.iter().find(|s| s.purpose == "review").expect("the review's row");
    assert_eq!(driver.model, "claude-a");
    assert_eq!(driver.cost_usd, Some(0.2), "the driver's row holds its own share");
    let sub = sessions.iter().find(|s| s.purpose == "subagent:helper").expect("a row for the review's helper");
    assert_eq!(sub.model, "claude-h");
    assert_eq!(sub.role, kads_core::model::LaneRole::Review, "a reviewer's helper is verification, not a fix");
    assert_eq!(sub.lane, "solo-qa");
    assert_eq!(sub.account.as_deref(), Some("personal"));
    assert_eq!(sub.cost_usd, Some(0.1));
    assert_eq!(sub.input_tokens, Some(300));

    let u = store.get_unit("700").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Accepted);
    assert_eq!(u.data["fix_models"], fix_models_before, "D-107: the review's subagent is not a fixer");
}

/// D-174: a review driver that names no tools keeps the adapter's read set, so the solo runner's copy
/// must match it.
#[test]
fn the_solo_read_set_is_the_claude_adapters() {
    assert_eq!(LEAN_READ_TOOLS.join(","), kads_adapters::claude::LEAN_READ_TOOLS);
    assert_eq!(kads_job::solo::LEAN_WRITE_TOOLS.join(","), kads_adapters::claude::LEAN_WRITE_TOOLS);
}
