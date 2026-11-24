//! MCP server tests. An in-process client calls `Server::handle` directly over a store in a temp
//! directory and an inline non-classic config (scan + work roles, three agents). One test runs a
//! unix-socket round trip. No model is called and nothing is sent over the network.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, StepState, UnitKind, UnitStatus};
use kads_core::records::{EventRecord, RunRecord, Unit};
use kads_mcp::{issue, relay_session, revoke, serve_listener, serve_socket, Server};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

const REPO: &str = "[repo]\nname = \"x\"\npath = \"/work/x\"\n";
const PROVIDERS: &str = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"
";
const PAIRINGS: &str = "\
[profile.p-lead]
model = \"m\"

[profile.p-worker]
model = \"m\"

[pairing.p]
lead = \"p-lead\"
worker = \"p-worker\"
";
const LANES: &str = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"scan\"]\n";
const SANDBOXES: &str = "[[sandbox]]\nname = \"box\"\nbackend = \"landlock\"\n";
const AGENTS: &str = "\
[[agent]]
name = \"scanner\"
runner = { model = \"m\" }
tools = [\"kads.*\"]

[[agent]]
name = \"fixer\"
runner = { model = \"m\" }
tools = [\"kads.*\"]

[[agent]]
name = \"narrow\"
runner = { model = \"m\" }
tools = [\"kads_task_get\"]

[[agent]]
name = \"decider\"
runner = { model = \"m\" }
tools = [\"kads.*\"]

[[agent]]
name = \"boss\"
runner = { model = \"m\" }
tools = [\"kads.*\"]

[[agent]]
name = \"integrator\"
runner = { model = \"m\" }
tools = [\"kads.*\"]
";
const ROLES: &str = "\
[[role]]
name = \"scan\"
kind = \"scan\"
agents = [\"scanner\"]
output = \"scan.schema.json\"

[[role]]
name = \"fix\"
kind = \"work\"
agents = [\"fixer\"]
output = \"fix.schema.json\"

[[role]]
name = \"judge\"
kind = \"decide\"
agents = [\"decider\"]
output = \"decide.schema.json\"

[[role]]
name = \"boss\"
kind = \"supervise\"
agents = [\"boss\"]

[[role]]
name = \"merge\"
kind = \"integrate\"
agents = [\"integrator\"]
output = \"fix.schema.json\"
";
const PIPELINE: &str = "\
[pipeline]
name = \"scan-fix\"
entry = [\"scan\"]

[[step]]
name = \"scan\"
role = \"scan\"
next = { done = \"fix\", empty = \"complete\" }

[[step]]
name = \"fix\"
role = \"fix\"
next = { pass = \"complete\", fail = \"complete\" }
";
const SCAN_SCHEMA: &str = r##"{
  "type": "object",
  "properties": {
    "findings": {"type": "array", "items": {"$ref": "#/$defs/finding"}},
    "outcome": {"type": "string", "enum": ["done", "empty"]}
  },
  "required": ["outcome"],
  "$defs": {
    "finding": {
      "type": "object",
      "properties": {"title": {"type": "string"}, "file": {"type": "string"}},
      "required": ["title"]
    }
  }
}"##;
const DECIDE_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "outcome": {"type": "string", "enum": ["keep", "drop"]},
    "reason": {"type": "string"}
  },
  "required": ["outcome"]
}"#;
const FIX_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "outcome": {"type": "string", "enum": ["pass", "fail"]},
    "summary": {"type": "string"}
  },
  "required": ["outcome", "summary"]
}"#;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

/// A config directory with the schemas on disk, a store holding unit Q1 and one running scan
/// run whose run directory has a prompt.md.
struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    cfg: Arc<ConfigSet>,
    db: PathBuf,
    run: i64,
    run_dir: PathBuf,
}

fn temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("kads-mcp-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("temp dir under target/tmp")
}

fn fixture() -> Fixture {
    let dir = temp_dir();
    let root = dir.path().to_path_buf();
    fs::write(root.join("scan.schema.json"), SCAN_SCHEMA).unwrap();
    fs::write(root.join("fix.schema.json"), FIX_SCHEMA).unwrap();
    fs::write(root.join("decide.schema.json"), DECIDE_SCHEMA).unwrap();
    let mut sources = BTreeMap::new();
    for (file, text) in [
        ("repo.toml", REPO),
        ("providers.toml", PROVIDERS),
        ("pairings.toml", PAIRINGS),
        ("lanes.toml", LANES),
        ("sandboxes.toml", SANDBOXES),
        ("agents.toml", AGENTS),
        ("roles.toml", ROLES),
        ("pipeline.toml", PIPELINE),
    ] {
        sources.insert(file.to_string(), text.to_string());
    }
    let cfg = Arc::new(
        from_sources(&root, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}")),
    );

    let db = root.join("kads.db");
    let store = Store::open(&db).unwrap();
    let mut unit = Unit::new("Q1", UnitKind::Bug, "login crash", t0());
    unit.pipeline = Some("scan-fix".into());
    unit.step = Some("scan".into());
    let worktree = root.join("wt");
    fs::create_dir_all(&worktree).unwrap();
    unit.data = json!({"worktree": worktree.display().to_string()});
    store.upsert_unit(&unit).unwrap();

    let run_dir = root.join("runs").join("Q1").join("01-scan");
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(
        run_dir.join("prompt.md"),
        "# Brief\nFind the login crash.\n",
    )
    .unwrap();
    let run = store
        .start_run(&RunRecord {
            id: 0,
            unit: "Q1".into(),
            pipeline: "scan-fix".into(),
            step: "scan".into(),
            role: "scan".into(),
            agent: "scanner".into(),
            lane: None,
            attempt: 1,
            started: t0(),
            finished: None,
            state: "running".into(),
            outcome: None,
            prompt_sha: None,
            variant: None,
            config_snapshot: None,
            parent_run: None,
            run_dir: Some(run_dir.display().to_string()),
            record: json!({}),
        })
        .unwrap();
    Fixture {
        _dir: dir,
        root,
        cfg,
        db,
        run,
        run_dir,
    }
}

fn server(f: &Fixture, now: DateTime<Utc>) -> Server {
    Server::new(f.cfg.clone(), f.db.clone()).with_clock(Box::new(move || now))
}

/// Issue a token for the run under `agent` (role scan unless the agent is the work agent).
fn token_for(f: &Fixture, agent: &str, ttl: Duration, now: DateTime<Utc>) -> String {
    let store = Store::open(&f.db).unwrap();
    issue(&store, f.run, "Q1", "scan", "scan", agent, ttl, now).unwrap()
}

/// Issue a one-hour token for the run under `role` and `agent`. The role decides the role kind.
fn token_as(f: &Fixture, role: &str, agent: &str, now: DateTime<Utc>) -> String {
    let store = Store::open(&f.db).unwrap();
    issue(&store, f.run, "Q1", "scan", role, agent, Duration::from_secs(3600), now).unwrap()
}

fn rpc(srv: &Server, token: &str, id: u64, method: &str, params: Value) -> Value {
    srv.handle(
        token,
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
    )
    .expect("a request with an id gets a reply")
}

/// Call a tool and return (text, isError).
fn call(srv: &Server, token: &str, name: &str, args: Value) -> (String, bool) {
    let reply = rpc(
        srv,
        token,
        1,
        "tools/call",
        json!({"name": name, "arguments": args}),
    );
    let result = &reply["result"];
    assert!(
        reply.get("error").is_none(),
        "tools/call must not be a protocol error: {reply}"
    );
    (
        result["content"][0]["text"]
            .as_str()
            .expect("text item")
            .to_string(),
        result["isError"].as_bool().expect("isError"),
    )
}

fn call_ok(srv: &Server, token: &str, name: &str, args: Value) -> Value {
    let (text, is_error) = call(srv, token, name, args);
    assert!(!is_error, "{name} should succeed: {text}");
    serde_json::from_str(&text).expect("tool payload is JSON")
}

fn tool_names(reply: &Value) -> Vec<String> {
    let mut names: Vec<String> = reply["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

fn audit(f: &Fixture) -> Vec<kads_core::records::EventRecord> {
    let store = Store::open(&f.db).unwrap();
    store
        .events(&EventFilter {
            unit: Some("Q1".into()),
            kind: Some(EventKind::Supervisor),
            ..Default::default()
        })
        .unwrap()
}

#[test]
fn initialize_and_tools_list_follow_the_session() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let scanner = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let narrow = token_for(&f, "narrow", Duration::from_secs(3600), now);

    let init = rpc(&srv, &scanner, 1, "initialize", json!({}));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "kads");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    // The initialized notification has no id and gets no reply.
    let note = srv.handle(
        &scanner,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    assert!(note.is_none());

    let ping = rpc(&srv, &scanner, 2, "ping", json!({}));
    assert_eq!(ping["result"], json!({}));

    let unknown = rpc(&srv, &scanner, 3, "resources/list", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);

    // The scan role kind sees the scan tools that its agent's kads.* allowlist covers.
    let listed = tool_names(&rpc(&srv, &scanner, 4, "tools/list", json!({})));
    assert_eq!(
        listed,
        vec![
            "kads_ask_human",
            "kads_evidence_attach",
            "kads_finding_submit",
            "kads_findings_list",
            "kads_hold",
            "kads_progress",
            "kads_result_submit",
            "kads_subagent_call",
            "kads_task_get",
        ]
    );
    assert!(
        !listed.iter().any(|n| n == "kads_train_action"),
        "scan may not see train tools"
    );

    // The narrow agent sees only kads_task_get.
    assert_eq!(
        tool_names(&rpc(&srv, &narrow, 5, "tools/list", json!({}))),
        vec!["kads_task_get"]
    );
}

#[test]
fn task_get_returns_the_unit_and_the_brief() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let payload = call_ok(&srv, &token, "kads_task_get", json!({}));
    assert_eq!(payload["unit"]["id"], "Q1");
    assert_eq!(payload["run"]["id"], f.run);
    assert_eq!(payload["dossier"]["run_count"], 1);
    assert!(payload["brief"]
        .as_str()
        .unwrap()
        .contains("Find the login crash."));
}

#[test]
fn finding_submit_stores_valid_items_and_list_finds_them() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let out = call_ok(
        &srv,
        &token,
        "kads_finding_submit",
        json!({"findings": [
            {"title": "login null deref", "file": "src/login.rs"},
            {"title": "logout leaks a session"},
        ]}),
    );
    assert_eq!(out["count"], 2);
    let store = Store::open(&f.db).unwrap();
    assert_eq!(store.channel_records("findings", "Q1").unwrap().len(), 2);

    let found = call_ok(
        &srv,
        &token,
        "kads_findings_list",
        json!({"query": "LOGIN"}),
    );
    assert_eq!(found["total"], 1);
    assert_eq!(found["findings"][0]["record"]["title"], "login null deref");
}

#[test]
fn invalid_finding_is_refused_with_its_pointer_and_nothing_is_stored() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let (text, is_error) = call(
        &srv,
        &token,
        "kads_finding_submit",
        json!({"findings": [{"title": "ok"}, {"file": "no-title.rs"}]}),
    );
    assert!(is_error);
    assert!(
        text.contains("/findings/1"),
        "pointer text expected: {text}"
    );
    assert!(text.contains("nothing was stored"), "{text}");
    let store = Store::open(&f.db).unwrap();
    assert!(
        store.channel_records("findings", "Q1").unwrap().is_empty(),
        "all-or-nothing"
    );
}

#[test]
fn result_submit_is_fixable_and_the_valid_result_is_kept() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);

    let (text, is_error) = call(
        &srv,
        &token,
        "kads_result_submit",
        json!({"result": {"outcome": "bogus"}}),
    );
    assert!(is_error);
    assert!(
        text.contains("/outcome"),
        "validator pointer expected: {text}"
    );

    call_ok(
        &srv,
        &token,
        "kads_result_submit",
        json!({"result": {"outcome": "done"}}),
    );
    let store = Store::open(&f.db).unwrap();
    let run = store.get_run(f.run).unwrap().unwrap();
    assert_eq!(run.record["submitted_result"], json!({"outcome": "done"}));
}

#[test]
fn evidence_attach_writes_content_and_refuses_paths_outside_the_run() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);

    let out = call_ok(
        &srv,
        &token,
        "kads_evidence_attach",
        json!({"name": "log.txt", "content": "hello"}),
    );
    assert_eq!(out["bytes"], 5);
    assert_eq!(
        fs::read_to_string(f.run_dir.join("evidence").join("log.txt")).unwrap(),
        "hello"
    );

    // A file inside the unit worktree is allowed.
    let inside = f.root.join("wt").join("note.txt");
    fs::write(&inside, "from worktree").unwrap();
    call_ok(
        &srv,
        &token,
        "kads_evidence_attach",
        json!({"name": "note.txt", "path": inside.display().to_string()}),
    );
    assert_eq!(
        fs::read_to_string(f.run_dir.join("evidence").join("note.txt")).unwrap(),
        "from worktree"
    );

    // A file elsewhere is refused, and so is a name that escapes the evidence directory.
    let outside = f.root.join("secret.txt");
    fs::write(&outside, "nope").unwrap();
    let (text, is_error) = call(
        &srv,
        &token,
        "kads_evidence_attach",
        json!({"name": "s.txt", "path": outside.display().to_string()}),
    );
    assert!(
        is_error && text.contains("inside the run directory"),
        "{text}"
    );
    let (text, is_error) = call(
        &srv,
        &token,
        "kads_evidence_attach",
        json!({"name": "../x", "content": "x"}),
    );
    assert!(is_error && text.contains("plain file name"), "{text}");
    assert!(!f.run_dir.join("x").exists());
}

#[test]
fn out_of_scope_calls_are_refused_and_audited() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let narrow = token_for(&f, "narrow", Duration::from_secs(3600), now);
    let scanner = token_for(&f, "scanner", Duration::from_secs(3600), now);

    // The narrow agent's allowlist does not name kads_finding_submit.
    let (text, is_error) = call(
        &srv,
        &narrow,
        "kads_finding_submit",
        json!({"findings": [{"title": "x"}]}),
    );
    assert!(is_error);
    assert!(text.contains("does not allow"), "{text}");

    // A scan role may not call a supervise-only tool, even though its allowlist is kads.*.
    let (text, is_error) = call(
        &srv,
        &scanner,
        "kads_train_action",
        json!({"action": "rerun-gate"}),
    );
    assert!(is_error);
    assert!(text.contains("role kind `scan` may not call"), "{text}");

    // Unknown names are refused too.
    let (_, is_error) = call(&srv, &scanner, "kads_nope", json!({}));
    assert!(is_error);

    // Refusals and successes are both in the audit log, with actor and outcome.
    call_ok(&srv, &scanner, "kads_task_get", json!({}));
    let events = audit(&f);
    let refused: Vec<&str> = events
        .iter()
        .filter(|e| {
            e.actor == "mcp:narrow" && e.summary.starts_with("tool kads_finding_submit refused")
        })
        .map(|e| e.summary.as_str())
        .collect();
    assert_eq!(refused.len(), 1, "narrow refusal audited: {events:?}");
    assert!(events.iter().any(
        |e| e.actor == "mcp:scanner" && e.summary.starts_with("tool kads_train_action refused")
    ));
    assert!(events
        .iter()
        .any(|e| e.actor == "mcp:scanner" && e.summary == "tool kads_task_get ok"));
    let ok_row = events
        .iter()
        .find(|e| e.summary == "tool kads_task_get ok")
        .unwrap();
    assert_eq!(ok_row.data["tool"], "kads_task_get");
    assert_eq!(ok_row.data["ok"], true);
    assert_eq!(ok_row.data["args_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn expired_revoked_and_unknown_tokens_are_errors() {
    let f = fixture();
    let issued = t0();
    let srv = server(&f, issued);
    let short = token_for(&f, "scanner", Duration::from_secs(60), issued);

    // Two minutes later the one-minute token has expired.
    let later = server(&f, issued + chrono::Duration::seconds(120));
    let expired = rpc(&later, &short, 1, "tools/list", json!({}));
    assert_eq!(expired["error"]["code"], -32001, "{expired}");
    assert!(expired["error"]["message"]
        .as_str()
        .unwrap()
        .contains("expired"));

    let live = token_for(&f, "scanner", Duration::from_secs(3600), issued);
    assert!(rpc(&srv, &live, 1, "ping", json!({}))
        .get("result")
        .is_some());
    let store = Store::open(&f.db).unwrap();
    assert!(revoke(&store, &live).unwrap());
    let revoked = rpc(&srv, &live, 2, "ping", json!({}));
    assert_eq!(revoked["error"]["code"], -32001);
    assert!(revoked["error"]["message"]
        .as_str()
        .unwrap()
        .contains("revoked"));

    let unknown = rpc(&srv, "not-a-token", 3, "ping", json!({}));
    assert_eq!(unknown["error"]["code"], -32001);
}

#[test]
fn hold_parks_the_unit_and_ask_human_notifies() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);

    call_ok(
        &srv,
        &token,
        "kads_hold",
        json!({"reason": "needs a human decision"}),
    );
    let store = Store::open(&f.db).unwrap();
    let unit = store.get_unit("Q1").unwrap().unwrap();
    assert_eq!(unit.status, UnitStatus::Held);
    assert_eq!(unit.state, Some(StepState::Held));
    assert!(
        unit.status_reason.contains("needs a human decision"),
        "{}",
        unit.status_reason
    );
    drop(store);

    call_ok(
        &srv,
        &token,
        "kads_ask_human",
        json!({"question": "Is the old API still supported?"}),
    );
    let notify: Vec<_> = Store::open(&f.db)
        .unwrap()
        .events(&EventFilter {
            kind: Some(EventKind::Notify),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(notify.len(), 1);
    assert_eq!(notify[0].data["severity"], "pipeline");
    assert_eq!(
        notify[0].data["question"],
        "Is the old API still supported?"
    );
    // The parked unit carries the record `kads resolve` reads: its step's role's outcomes (the step
    // declares no `resolved` route).
    let parked = Store::open(&f.db).unwrap().get_unit("Q1").unwrap().unwrap();
    assert_eq!(parked.state, Some(StepState::Held));
    assert_eq!(parked.data["human"]["step"], json!("scan"));
    assert_eq!(parked.data["human"]["role"], json!("scan"));
    assert_eq!(parked.data["human"]["outcomes"], json!(["done", "empty"]));
}

#[test]
fn progress_keeps_the_last_twenty_notes() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    for i in 0..22 {
        call_ok(
            &srv,
            &token,
            "kads_progress",
            json!({"note": format!("step {i}")}),
        );
    }
    let store = Store::open(&f.db).unwrap();
    let run = store.get_run(f.run).unwrap().unwrap();
    let notes = run.record["progress"].as_array().unwrap();
    assert_eq!(notes.len(), 20);
    assert_eq!(notes[0]["note"], "step 2");
    assert_eq!(notes[19]["note"], "step 21");
}

#[test]
fn rate_limit_refuses_the_201st_call_in_a_run() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    for _ in 0..kads_mcp::RATE_LIMIT_PER_RUN {
        let (_, is_error) = call(&srv, &token, "kads_progress", json!({"note": "tick"}));
        assert!(!is_error);
    }
    let (text, is_error) = call(
        &srv,
        &token,
        "kads_progress",
        json!({"note": "one too many"}),
    );
    assert!(is_error);
    assert!(text.contains("rate limit"), "{text}");
}

#[test]
fn unimplemented_tools_say_so_and_hooks_replace_them() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let (text, is_error) = call(
        &srv,
        &token,
        "kads_subagent_call",
        json!({"name": "partner", "task": "x"}),
    );
    assert!(is_error);
    assert_eq!(text, "subagent calls are not enabled for this session");

    let hooked = Server::new(f.cfg.clone(), f.db.clone())
        .with_clock(Box::new(move || now))
        .with_subagent_hook(Box::new(|scope, args| {
            Ok(json!({"unit": scope.unit, "task": args["task"]}))
        }));
    let out = call_ok(
        &hooked,
        &token,
        "kads_subagent_call",
        json!({"name": "partner", "task": "x"}),
    );
    assert_eq!(out, json!({"unit": "Q1", "task": "x"}));
}

#[test]
fn socket_round_trip_handshake_then_messages() {
    let f = fixture();
    let now = t0();
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mcp-rt.sock");
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let srv = Arc::new(server(&f, now));
    std::thread::spawn(move || {
        let _ = serve_listener(srv, listener);
    });

    // A valid handshake, then JSON-RPC lines on the same connection.
    let mut stream = UnixStream::connect(&path).unwrap();
    stream
        .write_all(format!("{}\n", json!({"token": token})).as_bytes())
        .unwrap();
    stream
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"})
            )
            .as_bytes(),
        )
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 9);
    assert_eq!(tool_names(&reply).len(), 9);
    drop(stream);

    // A bad token is refused on the handshake line, with no session.
    let mut bad = UnixStream::connect(&path).unwrap();
    bad.write_all(format!("{}\n", json!({"token": "forged"})).as_bytes())
        .unwrap();
    let mut reader = BufReader::new(bad);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"]["code"], -32001);
}

/// D-155: the session side of the socket. `kads mcp --relay` (`relay_session`) runs in the jail with
/// only the token: it sends the handshake, passes the CLI's lines to the server outside the jail and
/// its replies back, at a run-directory depth past sun_path.
#[test]
fn a_relay_carries_a_session_to_the_server_over_a_long_socket_path() {
    let f = fixture();
    let now = t0();
    let token = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let deep = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("state/runs/train-watch-20261124045218-3cb5/01-train-watch/children/01-session-relay-test");
    fs::create_dir_all(&deep).unwrap();
    let path = deep.join("kads-mcp.sock");
    assert!(path.as_os_str().len() > 108, "{}", path.display());
    let _ = fs::remove_file(&path);
    let srv = Arc::new(server(&f, now));
    let at = path.clone();
    std::thread::spawn(move || {
        let _ = serve_socket(srv, &at);
    });
    for _ in 0..100 {
        if path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let input = format!(
        "{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    );
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    relay_session(&path, &token, input.as_bytes(), Sink(out.clone())).unwrap();
    let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    let replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 2, "{text}");
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(tool_names(&replies[1]).len(), 9);

    // A forged token gets the handshake refusal back through the relay, and nothing else.
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    relay_session(&path, "forged", input.as_bytes(), Sink(out.clone())).unwrap();
    let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(first["error"]["code"], -32001);
}

#[test]
fn decision_submit_is_validated_like_a_final_answer() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let judge = token_as(&f, "judge", "decider", now);

    let listed = tool_names(&rpc(&srv, &judge, 1, "tools/list", json!({})));
    assert!(listed.contains(&"kads_decision_submit".to_string()), "{listed:?}");
    assert!(listed.contains(&"kads_unit_query".to_string()), "{listed:?}");

    // An invalid decision is refused with the validator's pointer, and nothing is stored.
    let (text, is_error) = call(
        &srv,
        &judge,
        "kads_decision_submit",
        json!({"decision": {"outcome": "maybe"}}),
    );
    assert!(is_error);
    assert!(text.contains("/outcome"), "{text}");
    let store = Store::open(&f.db).unwrap();
    let run = store.get_run(f.run).unwrap().unwrap();
    assert!(run.record.get("submitted_result").is_none(), "{:?}", run.record);
    drop(store);

    // A valid decision lands as the run's submitted_result, as result_submit does.
    let out = call_ok(
        &srv,
        &judge,
        "kads_decision_submit",
        json!({"decision": {"outcome": "keep", "reason": "real crash"}}),
    );
    assert_eq!(out["accepted"], true);
    let store = Store::open(&f.db).unwrap();
    let run = store.get_run(f.run).unwrap().unwrap();
    assert_eq!(
        run.record["submitted_result"],
        json!({"outcome": "keep", "reason": "real crash"})
    );

    // The argument must be called `decision`.
    let (text, is_error) = call(
        &srv,
        &judge,
        "kads_decision_submit",
        json!({"result": {"outcome": "keep"}}),
    );
    assert!(is_error);
    assert!(text.contains("`decision` is required"), "{text}");
}

#[test]
fn unit_query_filters_rows_caps_them_and_changes_nothing() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let judge = token_as(&f, "judge", "decider", now);
    let scanner = token_for(&f, "scanner", Duration::from_secs(3600), now);

    let store = Store::open(&f.db).unwrap();
    let mut child = Unit::new("Q2", UnitKind::Feature, "dark mode", t0());
    child.parent = Some("Q1".into());
    child.step = Some("fix".into());
    child.state = Some(StepState::Running);
    store.upsert_unit(&child).unwrap();
    let mut other = Unit::new("Q3", UnitKind::Feature, "export", t0());
    other.step = Some("fix".into());
    other.state = Some(StepState::Done);
    store.upsert_unit(&other).unwrap();
    drop(store);

    let ids = |v: &Value| -> Vec<String> {
        v["units"]
            .as_array()
            .expect("units array")
            .iter()
            .map(|u| u["id"].as_str().unwrap().to_string())
            .collect()
    };
    let features = call_ok(&srv, &judge, "kads_unit_query", json!({"kind": "feature"}));
    assert_eq!(ids(&features), vec!["Q2", "Q3"]);
    assert_eq!(features["total"], 2);
    let row = &features["units"][0];
    for key in ["id", "kind", "title", "step", "state", "status", "tier", "pct", "lane"] {
        assert!(row.get(key).is_some(), "row has {key}: {row}");
    }
    assert_eq!(ids(&call_ok(&srv, &judge, "kads_unit_query", json!({"state": "running"}))), vec!["Q2"]);
    assert_eq!(ids(&call_ok(&srv, &judge, "kads_unit_query", json!({"parent": "Q1"}))), vec!["Q2"]);
    assert_eq!(
        ids(&call_ok(&srv, &judge, "kads_unit_query", json!({"step": "fix", "state": "done"}))),
        vec!["Q3"]
    );
    assert_eq!(
        ids(&call_ok(&srv, &judge, "kads_unit_query", json!({"status": "no-such-status"}))),
        Vec::<String>::new()
    );

    // The limit caps the rows and still reports the full count.
    let capped = call_ok(&srv, &judge, "kads_unit_query", json!({"limit": 1}));
    assert_eq!(capped["total"], 3);
    assert_eq!(capped["returned"], 1);
    assert_eq!(ids(&capped).len(), 1);
    let (text, is_error) = call(&srv, &judge, "kads_unit_query", json!({"limit": 500}));
    assert!(is_error, "{text}");

    // The scan role kind may not query units at all.
    let (text, is_error) = call(&srv, &scanner, "kads_unit_query", json!({}));
    assert!(is_error);
    assert!(text.contains("role kind `scan` may not call"), "{text}");

    // Read-only: the store still holds the three units, unchanged.
    let store = Store::open(&f.db).unwrap();
    assert_eq!(store.list_units().unwrap().len(), 3);
    assert_eq!(store.get_unit("Q2").unwrap().unwrap().state, Some(StepState::Running));
}

#[test]
fn why_returns_the_explain_text_for_a_unit_a_lane_or_the_train() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let boss = token_as(&f, "boss", "boss", now);

    let out = call_ok(&srv, &boss, "kads_why", json!({"unit": "Q1"}));
    let text = out["text"].as_str().expect("text");
    assert!(text.contains("Q1") && text.contains("login crash"), "{text}");

    let out = call_ok(&srv, &boss, "kads_why", json!({"lane": "f1"}));
    assert!(out["text"].as_str().unwrap().contains("f1"), "{out}");

    let out = call_ok(&srv, &boss, "kads_why", json!({"train": true}));
    assert!(out["text"].as_str().unwrap().contains("last train"), "{out}");

    // Exactly one target; an unknown lane is refused.
    let (_, is_error) = call(&srv, &boss, "kads_why", json!({}));
    assert!(is_error);
    let (_, is_error) = call(&srv, &boss, "kads_why", json!({"unit": "Q1", "lane": "f1"}));
    assert!(is_error);
    let (text, is_error) = call(&srv, &boss, "kads_why", json!({"lane": "nope"}));
    assert!(is_error);
    assert!(text.contains("no lane named"), "{text}");

    // The scan role kind may not ask why.
    let scanner = token_for(&f, "scanner", Duration::from_secs(3600), now);
    let (text, is_error) = call(&srv, &scanner, "kads_why", json!({"unit": "Q1"}));
    assert!(is_error);
    assert!(text.contains("role kind `scan` may not call"), "{text}");
}

#[test]
fn train_action_is_refused_without_a_hook_and_audited() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let boss = token_as(&f, "boss", "boss", now);

    let (text, is_error) = call(
        &srv,
        &boss,
        "kads_train_action",
        json!({"action": "rerun-gate", "args": {"train": "t1"}}),
    );
    assert!(is_error);
    assert_eq!(text, "train actions are not enabled (R7)");

    // An action outside the declared list is refused before any hook could run.
    let (text, is_error) = call(&srv, &boss, "kads_train_action", json!({"action": "deploy-prod"}));
    assert!(is_error);
    assert!(text.contains("unknown train action `deploy-prod`"), "{text}");

    // Both refusals are audited under the supervising agent.
    let events = audit(&f);
    assert!(events.iter().any(|e| e.actor == "mcp:boss"
        && e.summary == "tool kads_train_action refused: train actions are not enabled (R7)"));
    assert!(events.iter().any(|e| e.actor == "mcp:boss"
        && e.summary.starts_with("tool kads_train_action refused: unknown train action")));

    // With a hook, a declared action reaches it with the tool name and the arguments.
    let hooked = Server::new(f.cfg.clone(), f.db.clone())
        .with_clock(Box::new(move || now))
        .with_train_hook(Box::new(|scope, tool, args| {
            Ok(json!({"unit": scope.unit, "tool": tool, "action": args["action"]}))
        }));
    let out = call_ok(&hooked, &boss, "kads_train_action", json!({"action": "bisect"}));
    assert_eq!(out, json!({"unit": "Q1", "tool": "kads_train_action", "action": "bisect"}));
}

#[test]
fn train_status_reads_the_last_trains_and_the_lock() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let boss = token_as(&f, "boss", "boss", now);

    let out = call_ok(&srv, &boss, "kads_train_status", json!({}));
    assert_eq!(out["trains"], json!([]));
    assert!(out["lock"].is_null(), "{out}");
    assert!(out["why"].as_str().unwrap().contains("last train: none recorded"), "{out}");
    assert!(out["candidates"].is_null() || out["candidates"].is_u64(), "{out}");

    let store = Store::open(&f.db).unwrap();
    store
        .append_event(
            &EventRecord::new(EventKind::Train, "train", "train t1 promoted").at(now),
        )
        .unwrap();
    store
        .kv_set(kads_train::train::LOCK_KEY, "4242 2026-11-16T12:00:00Z", now)
        .unwrap();
    drop(store);

    let out = call_ok(&srv, &boss, "kads_train_status", json!({"train": "t1"}));
    assert_eq!(out["trains"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["trains"][0]["summary"], "train t1 promoted");
    assert_eq!(out["lock"], "4242 2026-11-16T12:00:00Z");
    let out = call_ok(&srv, &boss, "kads_train_status", json!({"train": "t9"}));
    assert_eq!(out["trains"], json!([]));
}

#[test]
fn result_submit_keeps_keys_another_writer_added_after_the_token_was_issued() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let scanner = token_for(&f, "scanner", Duration::from_secs(3600), now);

    // Another writer (the runner, say) adds its own key to the run record after the session
    // started and before the session submits.
    let store = Store::open(&f.db).unwrap();
    let mut record = store.get_run(f.run).unwrap().unwrap().record;
    record["runner_pid"] = json!(4242);
    store.update_run_record(f.run, &record).unwrap();
    drop(store);

    call_ok(&srv, &scanner, "kads_progress", json!({"note": "reading the code"}));
    call_ok(
        &srv,
        &scanner,
        "kads_result_submit",
        json!({"result": {"outcome": "done"}}),
    );

    let store = Store::open(&f.db).unwrap();
    let run = store.get_run(f.run).unwrap().unwrap();
    assert_eq!(run.record["runner_pid"], 4242, "{:?}", run.record);
    assert_eq!(run.record["submitted_result"], json!({"outcome": "done"}));
    assert_eq!(run.record["progress"][0]["note"], "reading the code");
}

#[test]
fn integrate_role_may_submit_its_result_and_nothing_supervisory() {
    let f = fixture();
    let now = t0();
    let srv = server(&f, now);
    let integrator = token_as(&f, "merge", "integrator", now);

    let listed = tool_names(&rpc(&srv, &integrator, 1, "tools/list", json!({})));
    assert!(listed.contains(&"kads_result_submit".to_string()), "{listed:?}");
    assert!(!listed.contains(&"kads_why".to_string()), "{listed:?}");

    call_ok(
        &srv,
        &integrator,
        "kads_result_submit",
        json!({"result": {"outcome": "pass", "summary": "merged"}}),
    );
    let store = Store::open(&f.db).unwrap();
    let run = store.get_run(f.run).unwrap().unwrap();
    assert_eq!(run.record["submitted_result"]["summary"], "merged");
    drop(store);

    let (text, is_error) = call(&srv, &integrator, "kads_why", json!({"unit": "Q1"}));
    assert!(is_error);
    assert!(text.contains("role kind `integrate` may not call"), "{text}");
}
