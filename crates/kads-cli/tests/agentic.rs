//! The generic runner's agent path end to end (DESIGN-ROLES §2.2, §8): a non-classic config whose
//! sessions are fake scripts. The fake is a real MCP client: it starts `kads mcp --stdio` with the
//! session token, so every tool call goes through the server, its registry and its audit. No model
//! is called and no network is used.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use kads_core::model::StepState;
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

const T0: &str = "2026-11-16T12:00:00Z";
const T1: &str = "2026-11-16T12:00:05Z";
const T2: &str = "2026-11-16T12:00:10Z";
const T3: &str = "2026-11-16T12:00:15Z";
const T4: &str = "2026-11-16T12:00:20Z";

const ROLES: &str = r#"
[[role]]
name = "scan"
kind = "scan"
agents = ["scanner-agent"]
prompt = "prompts/scan.md"
output = "schemas/findings.json"
output_to = "findings"

[[role]]
name = "fixer"
kind = "work"
agents = ["lead"]
prompt = "prompts/fixer.md"
checks = []

[[role]]
name = "reviewer"
kind = "review"
agents = ["lead"]
prompt = "prompts/review.md"
output = "schemas/review.json"
"#;

const PIPELINE: &str = r#"
[pipeline]
name = "agent-flow"
version = 1
entry = ["scan"]

[[trigger]]
on = "manual"
submit = { kind = "code-review", target = "{arg}" }

[[step]]
name = "scan"
role = "scan"
next = { done = "fixer", empty = "complete" }

[[step]]
name = "fixer"
role = "fixer"
next = { pass = "complete", fail = "fixer", "*" = "hold:fixer-stuck" }
max_rounds = 3
"#;

const AGENTS: &str = r#"
[[agent]]
name = "scanner-agent"
runner = { model = "m-scan" }
unsandboxed = true
tools = ["kads_task_get", "kads_finding_submit", "kads_evidence_attach", "kads_result_submit", "kads_train_action"]

[[agent]]
name = "lead"
runner = { model = "m-fix" }
unsandboxed = true
tools = ["kads_task_get", "kads_progress", "kads_subagent_call", "kads_evidence_attach", "kads_result_submit"]

  [[agent.subagent]]
  name = "partner"
  runner = { model = "m-partner" }
  prompt = ["prompts/partner.md"]
  mode = "delegate"
  max_calls = 2
"#;

const LANES: &str = r#"
[[lane]]
name = "scanner"
kind = "any"
role = "fix"
roles = ["scan"]
runner = { model = "m-scan" }
max_pct = 1.0

[[lane]]
name = "fixer"
kind = "any"
role = "fix"
roles = ["fixer"]
runner = { model = "m-fix" }
max_pct = 1.0
"#;

const FINDINGS_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["findings"],
  "properties": {"findings": {"type": "array", "items": {"type": "object", "required": ["title"]}}}
}"#;

const REVIEW_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["outcome"],
  "properties": {"outcome": {"type": "string"}}
}"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    scan_script: PathBuf,
    fix_script: PathBuf,
    partner_script: PathBuf,
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=kads-test", "-c", "user.email=kads-test@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}{}", text(&out.stdout), text(&out.stderr));
}

/// A repo with one commit on `main`, which is the fix base the worktrees branch from.
fn make_repo(repo: &Path) {
    fs::create_dir_all(repo.join("src")).unwrap();
    write(&repo.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n");
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "initial"]);
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    let repo = root.join("repo");
    let scan_script = root.join("scan.json");
    let fix_script = root.join("fix.json");
    let partner_script = root.join("partner.json");
    make_repo(&repo);
    fs::create_dir_all(root.join("worktrees")).unwrap();
    fs::create_dir_all(&home).unwrap();

    write(
        &home.join("repo.toml"),
        &format!(
            r#"[repo]
name = "fixture"
path = "{}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[report]
dir = "reports"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = ""

[resources]
network_gate = false
ram_floor_gb = 0.0
disk_floor_gb = 0.0
btrfs_metadata_floor_gb = 0.0
btrfs_unallocated_floor_gb = 0.0
"#,
            repo.display(),
            root.join("worktrees").display()
        ),
    );
    write(
        &home.join("providers.toml"),
        &format!(
            "[[provider]]\nname = \"fake-scan\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n\
             [[provider]]\nname = \"fake-fix\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n\
             [[provider]]\nname = \"fake-partner\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n\
             [[model]]\nid = \"m-scan\"\nprovider = \"fake-scan\"\nslots = 2\n\n\
             [[model]]\nid = \"m-fix\"\nprovider = \"fake-fix\"\nslots = 2\n\n\
             [[model]]\nid = \"m-partner\"\nprovider = \"fake-partner\"\nslots = 2\n",
            scan_script.display(),
            fix_script.display(),
            partner_script.display()
        ),
    );
    write(&home.join("agents.toml"), AGENTS);
    write(&home.join("roles.toml"), ROLES);
    write(&home.join("pipeline.toml"), PIPELINE);
    write(&home.join("lanes.toml"), LANES);
    write(&home.join("schemas/findings.json"), FINDINGS_SCHEMA);
    write(&home.join("schemas/review.json"), REVIEW_SCHEMA);
    write(&home.join("prompts/scan.md"), "Scan {{ unit.id }}.\n");
    write(&home.join("prompts/fixer.md"), "Fix {{ unit.title }}.\n");
    write(&home.join("prompts/review.md"), "Review {{ unit.id }}.\n");
    write(&home.join("prompts/partner.md"), "You are a partner. Do the task.\n");
    write(&home.join("schedule.toml"), "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n");
    write(&home.join("policy.toml"), "[global]\ntick = \"1s\"\n");
    Fixture { _tmp: tmp, home, scan_script, fix_script, partner_script }
}

/// One scripted session: its report, the MCP calls it makes, and its usage.
fn session(report: &str, mcp_calls: Value, cost_usd: f64) -> Value {
    json!({
        "lines": ["fake session"], "rc": 0, "delay_ms": 0, "outcome": null, "until": null,
        "files": [], "commit_message": null, "report": report, "identity": null,
        "usage": {"requests": 1, "input": 100, "output": 50, "cache_read": 0, "cache_write": 0, "peak_ctx": 0, "cost_usd": cost_usd},
        "session_id": null, "mcp_calls": mcp_calls
    })
}

fn kads(home: &Path, now: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
    // The fake's MCP client and the session's MCP config both name this binary.
    cmd.env("KADS_BIN", env!("CARGO_BIN_EXE_kads"));
    cmd.arg("--home").arg(home);
    if let Some(now) = now {
        cmd.arg("--now").arg(now);
    }
    cmd.args(args).output().expect("run kads")
}

fn ok(out: &Output, what: &str) -> String {
    assert_eq!(out.status.code(), Some(0), "{what}: {}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).expect("open store")
}

/// The run of `unit` at `step` (its only one in these tests).
fn run_at(store: &Store, unit: &str, step: &str) -> kads_core::records::RunRecord {
    store
        .runs_for_unit(unit)
        .unwrap()
        .into_iter()
        .find(|r| r.step == step)
        .unwrap_or_else(|| panic!("no {step} run for {unit}"))
}

fn actor_events(store: &Store, actor: &str) -> Vec<String> {
    store
        .events(&EventFilter::default())
        .unwrap()
        .into_iter()
        .filter(|e| e.actor == actor)
        .map(|e| e.summary)
        .collect()
}

/// Submit a code review of one target and run the scan once. Returns the parent unit's id.
fn submit_and_scan(fx: &Fixture) -> String {
    let out = kads(&fx.home, Some(T0), &["submit", "code-review", "src/lib.rs"]);
    let parent = ok(&out, "submit").trim().to_string();
    assert!(parent.starts_with("code-review-"), "{parent}");
    ok(&kads(&fx.home, Some(T1), &["run", "--once"]), "run scan");
    parent
}

fn scan_findings() -> Value {
    json!([
        {"title": "null check"},
        {"title": "off by one"}
    ])
}

fn write_scripts(fx: &Fixture, scan: Value, fix: Value, partner: Value) {
    write(&fx.scan_script, &serde_json::to_string_pretty(&vec![scan]).unwrap());
    write(&fx.fix_script, &serde_json::to_string_pretty(&vec![fix]).unwrap());
    write(&fx.partner_script, &serde_json::to_string_pretty(&vec![partner]).unwrap());
}

fn scan_script() -> Value {
    session(
        "Two findings.",
        json!([
            {"tool": "kads_task_get", "arguments": {}},
            {"tool": "kads_finding_submit", "arguments": {"findings": scan_findings()}},
            {"tool": "kads_evidence_attach", "arguments": {"name": "scan-notes.txt", "content": "checked src/lib.rs"}},
            {"tool": "kads_train_action", "arguments": {"action": "rerun-gate"}},
            {"tool": "kads_result_submit", "arguments": {"result": {"findings": scan_findings()}}}
        ]),
        0.0,
    )
}

fn fixer_script() -> Value {
    let partner_call = json!({"tool": "kads_subagent_call", "arguments": {"name": "partner", "task": "Check the change", "inputs": {"file": "src/lib.rs"}}});
    session(
        "Fixed.\n```json\n{\"outcome\": \"pass\"}\n```",
        json!([
            {"tool": "kads_task_get", "arguments": {}},
            partner_call.clone(),
            partner_call.clone(),
            partner_call
        ]),
        0.0,
    )
}

fn partner_script() -> Value {
    session("Partner answer.", json!([]), 0.25)
}

#[test]
fn scan_submits_findings_and_evidence_over_mcp_and_refuses_what_its_role_may_not_call() {
    let fx = fixture();
    write_scripts(&fx, scan_script(), fixer_script(), partner_script());
    let parent = submit_and_scan(&fx);

    let store = store(&fx.home);
    let children = store.children_of(&parent).unwrap();
    assert_eq!(children.len(), 2, "{children:?}");
    for child in &children {
        assert_eq!(child.step.as_deref(), Some("fixer"), "{}", child.id);
        assert_eq!(child.state, Some(StepState::Waiting), "{}", child.id);
    }

    // The findings were submitted over MCP and repeated in the result. Each finding is one channel
    // record, linked to its child: the result's copy creates no second set (D-30).
    let records = store.channel_records("findings", &parent).unwrap();
    assert_eq!(records.len(), 2, "{records:?}");
    assert!(records.iter().all(|r| r.child_unit.is_some()), "{records:?}");

    let scan = run_at(&store, &parent, "scan");
    assert_eq!(scan.state, "done", "{:?}", scan.record);
    assert_eq!(scan.record["submitted_result"]["findings"][1]["title"], json!("off by one"));
    let run_dir = PathBuf::from(scan.run_dir.clone().unwrap());
    let evidence = fs::read_to_string(run_dir.join("evidence/scan-notes.txt")).expect("evidence file");
    assert_eq!(evidence, "checked src/lib.rs");

    let calls = actor_events(&store, "mcp:scanner-agent");
    for tool in ["kads_task_get", "kads_finding_submit", "kads_evidence_attach", "kads_result_submit"] {
        assert!(calls.iter().any(|s| s == &format!("tool {tool} ok")), "{tool} not audited ok: {calls:?}");
    }
    assert!(
        calls.iter().any(|s| s.starts_with("tool kads_train_action refused")),
        "out-of-scope call not refused and audited: {calls:?}"
    );
}

#[test]
fn a_scan_parent_waiting_for_its_children_is_dispatched_once() {
    let fx = fixture();
    write_scripts(&fx, scan_script(), fixer_script(), partner_script());
    // A second scan script: if the parent were taken again, its scan would run and add two more
    // children. The scanner lane stays on for every tick below.
    write(&fx.scan_script, &serde_json::to_string_pretty(&vec![scan_script(), scan_script()]).unwrap());
    let parent = submit_and_scan(&fx);

    // The parent now waits at scan with data.join set. Three more ticks must not take it again.
    for now in [T2, T3, T4] {
        ok(&kads(&fx.home, Some(now), &["run", "--once"]), "run tick");
    }

    let store = store(&fx.home);
    assert_eq!(store.children_of(&parent).unwrap().len(), 2, "children must not be emitted twice");
    assert_eq!(store.channel_records("findings", &parent).unwrap().len(), 2);
    let scans = store.runs_for_unit(&parent).unwrap().iter().filter(|r| r.step == "scan").count();
    assert_eq!(scans, 1, "the scan step ran once");
}

#[test]
fn a_fixer_calls_its_partner_under_max_calls_and_the_children_show_in_task() {
    let fx = fixture();
    write_scripts(&fx, scan_script(), fixer_script(), partner_script());
    let parent = submit_and_scan(&fx);
    // Only the fixer lane runs from here on: the scanner is switched off so the ticks below serve
    // the children alone.
    write(&fx.home.join("lanes.toml"), &LANES.replace("name = \"scanner\"\n", "name = \"scanner\"\nenabled = false\n"));

    // Each fixer child runs once; lanes start one unit at a time, so run ticks until both are done.
    let times = [T2, T3, T4];
    let store_path = fx.home.join("state").join("kads.db");
    let mut done = 0;
    for now in times {
        ok(&kads(&fx.home, Some(now), &["run", "--once"]), "run fixer");
        let store = Store::open(&store_path).unwrap();
        done = store
            .children_of(&parent)
            .unwrap()
            .iter()
            .filter(|child| store.runs_for_unit(&child.id).unwrap().iter().any(|r| r.step == "fixer" && r.state == "done"))
            .count();
        if done == 2 {
            break;
        }
    }
    assert_eq!(done, 2, "both fixer children should have run");

    let store = store(&fx.home);
    let children = store.children_of(&parent).unwrap();
    let fixer_children: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
    for unit in &fixer_children {
        let fixer = run_at(&store, unit, "fixer");
        let fixer_dir = PathBuf::from(fixer.run_dir.clone().unwrap());

        let links = store.run_children(fixer.id).unwrap();
        assert_eq!(links.len(), 2, "two partner runs under {unit}: {links:?}");
        for link in &links {
            assert_eq!((link.name.as_str(), link.mode.as_str(), link.source.as_str()), ("partner", "delegate", "kads"));
        }
        assert!(fixer_dir.join("children/01-partner").is_dir(), "{}", fixer_dir.display());
        assert!(fixer_dir.join("children/02-partner").is_dir(), "{}", fixer_dir.display());
        assert!(!fixer_dir.join("children/03-partner").exists());

        let partner = store.get_run(links[0].child_run).unwrap().unwrap();
        assert_eq!(partner.record["model"], json!("m-partner"));
        assert_eq!(partner.record["cost_usd"], json!(0.25));
        assert_eq!(partner.state, "done");

        let session_log = fs::read_to_string(fixer_dir.join("session.log")).unwrap();
        assert!(session_log.contains("max_calls 2 reached"), "third call refused: {session_log}");
    }

    let calls = actor_events(&store, "subagent:partner");
    assert!(calls.iter().filter(|s| s.contains("refused: max_calls 2 reached")).count() >= 2, "{calls:?}");
    assert!(calls.iter().filter(|s| s.contains("ran as run")).count() >= 4, "{calls:?}");

    let task = ok(&kads(&fx.home, Some(T4), &["task", &fixer_children[0]]), "task");
    assert!(task.contains("child partner"), "{task}");
    assert!(task.contains("model=m-partner"), "{task}");
    assert!(task.contains("cost=$0.25"), "{task}");
}

#[test]
fn the_session_token_is_revoked_when_its_session_ends() {
    let fx = fixture();
    write_scripts(&fx, scan_script(), fixer_script(), partner_script());
    let parent = submit_and_scan(&fx);

    let store = store(&fx.home);
    let scan = run_at(&store, &parent, "scan");
    let token = fs::read_to_string(PathBuf::from(scan.run_dir.clone().unwrap()).join("mcp/KADS_SESSION"))
        .expect("the fake wrote its session token");
    assert_eq!(token.len(), 64, "token is 64 hex characters");

    // The same token, used again after its session ended, is refused at the server's start.
    let mut child = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .args(["mcp", "--stdio"])
        .env("KADS_SESSION", token.trim())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"kads_task_get\",\"arguments\":{}}}\n");
    }
    let out = child.wait_with_output().unwrap();
    assert_ne!(out.status.code(), Some(0), "a revoked token must not serve");
    assert!(text(&out.stderr).contains("revoked"), "{}", text(&out.stderr));
    assert!(!text(&out.stdout).contains("\"result\""), "no tool may answer: {}", text(&out.stdout));
}
