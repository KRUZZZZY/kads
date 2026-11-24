//! `kads mcp`: an MCP client over a real child process. The test writes a minimal config home,
//! issues a session token in its store, spawns `kads mcp --stdio` with `KADS_SESSION` set, and
//! speaks newline-delimited JSON-RPC to it on the child's stdin and stdout. No model is called.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use chrono::Utc;
use kads_core::model::UnitKind;
use kads_core::records::{RunRecord, Unit};
use kads_store::Store;
use serde_json::{json, Value};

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
";
const ROLES: &str = "\
[[role]]
name = \"scan\"
kind = \"scan\"
agents = [\"scanner\"]
output = \"scan.schema.json\"
";
const PIPELINE: &str = "\
[pipeline]
name = \"scan-only\"
entry = [\"scan\"]

[[step]]
name = \"scan\"
role = \"scan\"
next = { done = \"complete\", empty = \"complete\" }
";
const SCAN_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "findings": {"type": "array"},
    "outcome": {"type": "string", "enum": ["done", "empty"]}
  },
  "required": ["outcome"]
}"#;

/// How long the test waits for one reply before it fails instead of hanging.
const REPLY_WAIT: Duration = Duration::from_secs(60);

/// A scratch home with a valid config, a store holding unit Q1 and one running scan run whose
/// run directory has a prompt.md. Returns (home, run id).
fn home_with_session(name: &str) -> (PathBuf, i64) {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mcp_cli").join(name);
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    for (file, text) in [
        ("repo.toml", REPO),
        ("providers.toml", PROVIDERS),
        ("pairings.toml", PAIRINGS),
        ("lanes.toml", LANES),
        ("sandboxes.toml", SANDBOXES),
        ("agents.toml", AGENTS),
        ("roles.toml", ROLES),
        ("pipeline.toml", PIPELINE),
        ("scan.schema.json", SCAN_SCHEMA),
    ] {
        fs::write(home.join(file), text).unwrap();
    }

    let state = home.join("state");
    fs::create_dir_all(&state).unwrap();
    let store = Store::open(&state.join("kads.db")).unwrap();
    let now = Utc::now();
    let mut unit = Unit::new("Q1", UnitKind::Bug, "login crash", now);
    unit.pipeline = Some("scan-only".into());
    unit.step = Some("scan".into());
    store.upsert_unit(&unit).unwrap();

    let run_dir = root.join("runs").join("Q1").join("01-scan");
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(run_dir.join("prompt.md"), "# Brief\nFind the login crash.\n").unwrap();
    let run = store
        .start_run(&RunRecord {
            id: 0,
            unit: "Q1".into(),
            pipeline: "scan-only".into(),
            step: "scan".into(),
            role: "scan".into(),
            agent: "scanner".into(),
            lane: None,
            attempt: 1,
            started: now,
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
    (home, run)
}

/// A session token for `run`, issued in the home's store for one hour from now.
fn issue_token(home: &Path, run: i64) -> String {
    let store = Store::open(&home.join("state").join("kads.db")).unwrap();
    kads_mcp::issue(
        &store,
        run,
        "Q1",
        "scan",
        "scan",
        "scanner",
        Duration::from_secs(3600),
        Utc::now(),
    )
    .unwrap()
}

/// A line-by-line client over a child's stdio. Replies are read on a thread so a silent server
/// fails the test after `REPLY_WAIT` instead of hanging it.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Client {
    fn spawn(home: &Path, token: Option<&str>) -> Client {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
        cmd.arg("--home").arg(home).args(["mcp", "--stdio"]);
        Client::start(cmd, token)
    }

    /// D-155: `kads mcp --relay <socket>`, run with no home at all (as in a jail that has none).
    fn relay(socket: &Path, token: &str) -> Client {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
        cmd.arg("--home").arg("/definitely/not/a/kads/home").arg("mcp").arg("--relay").arg(socket);
        Client::start(cmd, Some(token))
    }

    fn start(mut cmd: Command, token: Option<&str>) -> Client {
        cmd.env_remove("KADS_SESSION");
        if let Some(t) = token {
            cmd.env("KADS_SESSION", t);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn kads mcp --stdio");
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        Client {
            child,
            stdin,
            lines: rx,
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn reply(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(REPLY_WAIT)
            .expect("the server replies within the wait");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("reply is not JSON ({e}): {line}"))
    }

    /// Send one request and read its reply.
    fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.reply()
    }

    /// Close stdin (the session ends) and wait for the child.
    fn finish(mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        self.child.wait().expect("wait for kads mcp")
    }
}

fn kads(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .args(args)
        .output()
        .expect("run kads")
}

#[test]
fn a_session_initializes_lists_its_tools_and_reads_its_task() {
    let (home, run) = home_with_session("session");
    let token = issue_token(&home, run);
    let mut client = Client::spawn(&home, Some(&token));

    let init = client.call(1, "initialize", json!({}));
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "kads", "{init}");
    assert!(init["result"]["capabilities"]["tools"].is_object(), "{init}");

    // A notification gets no reply: the next line read is the tools/list reply.
    client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let listed = client.call(2, "tools/list", json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"kads_task_get"), "{names:?}");
    assert!(names.contains(&"kads_result_submit"), "{names:?}");
    assert!(!names.contains(&"kads_why"), "a scan session sees no supervise tools: {names:?}");

    let got = client.call(3, "tools/call", json!({"name": "kads_task_get", "arguments": {}}));
    assert_eq!(got["result"]["isError"], false, "{got}");
    let payload: Value = serde_json::from_str(got["result"]["content"][0]["text"].as_str().unwrap())
        .expect("task payload is JSON");
    assert_eq!(payload["unit"]["id"], "Q1", "{payload}");
    assert_eq!(payload["run"]["id"], run, "{payload}");
    assert!(
        payload["brief"].as_str().unwrap().contains("Find the login crash"),
        "{payload}"
    );

    let status = client.finish();
    assert!(status.success(), "kads mcp exits 0 when the session ends: {status}");
}

/// D-155: the server listens outside the jail (`kads mcp --socket`, at a run-directory depth past
/// sun_path) and the CLI's relay (`kads mcp --relay`) needs no home: the session works through it.
#[test]
fn a_relay_with_no_home_reaches_the_socket_server_of_the_session() {
    let (home, run) = home_with_session("relay");
    let token = issue_token(&home, run);
    let deep = home.join("state/runs/train-watch-20261124045218-3cb5/01-train-watch/children/01-session");
    fs::create_dir_all(&deep).unwrap();
    let socket = deep.join("kads-mcp.sock");
    assert!(socket.as_os_str().len() > 108, "{}", socket.display());
    let mut server = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .arg("mcp")
        .arg("--socket")
        .arg(&socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kads mcp --socket");
    for _ in 0..400 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(socket.exists(), "the socket server listens");
    let mut client = Client::relay(&socket, &token);
    let init = client.call(1, "initialize", json!({}));
    assert_eq!(init["result"]["serverInfo"]["name"], "kads", "{init}");
    let got = client.call(2, "tools/call", json!({"name": "kads_task_get", "arguments": {}}));
    assert_eq!(got["result"]["isError"], false, "{got}");
    let status = client.finish();
    assert!(status.success(), "the relay exits 0 when the CLI closes it: {status}");
    let _ = server.kill();
    let _ = server.wait();
}

#[test]
fn a_bad_or_missing_token_stops_the_server_before_it_serves() {
    let (home, _run) = home_with_session("bad-token");

    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .args(["mcp", "--stdio"])
        .env_remove("KADS_SESSION")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("KADS_SESSION"));

    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .args(["mcp", "--stdio"])
        .env("KADS_SESSION", "forged")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("session token refused"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_tool_reference_in_spec_is_generated_from_the_registry() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mcp_cli").join("doc");
    let _ = fs::remove_dir_all(&dir);
    let out_path = dir.join("mcp-tools.md");
    let out = kads(&["mcp", "tools", "--write-doc", out_path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));

    let generated = fs::read_to_string(&out_path).unwrap();
    assert!(generated.starts_with("# KADS MCP tools"));
    let committed_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/mcp-tools.md");
    let committed = fs::read_to_string(&committed_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", committed_path.display()));
    assert_eq!(
        committed, generated,
        "spec/mcp-tools.md is stale: regenerate it with `kads mcp tools --write-doc`"
    );

    // The plain table lists every tool once, with who may call it.
    let table = kads(&["mcp", "tools"]);
    let text = String::from_utf8_lossy(&table.stdout);
    assert!(text.lines().any(|l| l.starts_with("kads_why") && l.contains("supervise, human")), "{text}");
    assert_eq!(text.lines().filter(|l| l.starts_with("kads_")).count(), 14, "{text}");
}

#[test]
fn mode_flags_and_the_tools_subcommand_do_not_mix() {
    let (home, _run) = home_with_session("modes");
    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .args(["mcp"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let sock = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mcp_cli").join("unused.sock");
    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .args(["mcp", "--stdio", "--socket"])
        .arg(&sock)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "clap refuses both modes at once");
}
