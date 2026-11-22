//! The delegate relay (D-124): `kads delegate-relay --socket <path>`, the MCP server an OpenCode solo
//! driver starts in its jail. It holds no config, store or login: each `tools/list` and `tools/call`
//! is passed as one line over the unix socket to the broker of the KADS process that runs the
//! session (`kads_job::solo`), which answers with one line. Everything else is answered here.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::{json, Value};

use crate::protocol::{self, INVALID_REQUEST, METHOD_NOT_FOUND, PROTOCOL_VERSION};

/// Ask the broker one question. Each request is its own connection.
pub fn ask(socket: &Path, request: &Value) -> Result<Value, String> {
    let mut conn = UnixStream::connect(socket).map_err(|e| format!("delegate broker {}: {e}", socket.display()))?;
    writeln!(conn, "{request}").map_err(|e| format!("delegate broker: {e}"))?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).map_err(|e| format!("delegate broker: {e}"))?;
    serde_json::from_str(line.trim()).map_err(|e| format!("delegate broker answered no JSON: {e}"))
}

/// The reply to one MCP message, `None` for a notification.
pub fn relay_message(socket: &Path, message: &Value) -> Option<Value> {
    let Some(obj) = message.as_object() else {
        return Some(protocol::error(&Value::Null, INVALID_REQUEST, "message must be a JSON object"));
    };
    let id = obj.get("id").cloned()?;
    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            // Answer with the client's protocol version: the relay uses nothing version-specific.
            let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION);
            protocol::result(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "kads-delegate", "version": env!("CARGO_PKG_VERSION")},
                }),
            )
        }
        "ping" => protocol::result(&id, json!({})),
        "tools/list" => match ask(socket, &json!({"op": "list"})) {
            Ok(v) => protocol::result(&id, json!({"tools": v.get("tools").cloned().unwrap_or_else(|| json!([]))})),
            Err(_) => protocol::result(&id, json!({"tools": []})),
        },
        "tools/call" => {
            let request = json!({
                "op": "call",
                "name": params.get("name").cloned().unwrap_or(Value::Null),
                "arguments": params.get("arguments").cloned().unwrap_or_else(|| json!({})),
            });
            match ask(socket, &request) {
                Ok(v) => protocol::result(
                    &id,
                    protocol::tool_result(
                        v.get("text").and_then(Value::as_str).unwrap_or(""),
                        v.get("is_error").and_then(Value::as_bool).unwrap_or(true),
                    ),
                ),
                Err(e) => protocol::result(&id, protocol::tool_result(&format!("{e}. Do the work yourself."), true)),
            }
        }
        other => protocol::error(&id, METHOD_NOT_FOUND, format!("method not found: {other}")),
    })
}

/// Serve MCP on `input`/`output` (newline-delimited JSON-RPC) until the input ends. Each `tools/call`
/// is answered on its own thread and its own broker connection, so a call made while another one runs
/// reaches the broker at once (which refuses it) instead of waiting behind it in this loop. Replies
/// are written whole, one line each, in the order they are ready (JSON-RPC matches them by id).
pub fn serve_relay<R: BufRead, W: Write + Send>(socket: &Path, input: R, output: W) -> io::Result<()> {
    let output = std::sync::Mutex::new(output);
    let write = |reply: Value| -> io::Result<()> {
        let mut out = output.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(out, "{reply}")?;
        out.flush()
    };
    std::thread::scope(|scope| -> io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let message = match serde_json::from_str::<Value>(&line) {
                Ok(message) => message,
                Err(e) => {
                    write(protocol::error(&Value::Null, protocol::PARSE_ERROR, format!("parse error: {e}")))?;
                    continue;
                }
            };
            if message.get("method").and_then(Value::as_str) == Some("tools/call") {
                let write = &write;
                scope.spawn(move || {
                    if let Some(reply) = relay_message(socket, &message) {
                        let _ = write(reply);
                    }
                });
                continue;
            }
            if let Some(reply) = relay_message(socket, &message) {
                write(reply)?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A socket directory short enough for SUN_LEN (108 bytes): the repo forces TMPDIR into
    /// target/tmp, which is too deep in a long worktree path (the maint loop's), so use /tmp.
    fn sock_dir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("kr").tempdir_in("/tmp").unwrap()
    }

    #[test]
    fn relays_list_and_call_and_answers_initialize_itself() {
        let dir = sock_dir();
        let sock = dir.path().join("d.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let broker = std::thread::spawn(move || {
            for _ in 0..2 {
                let (conn, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&conn).read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                let reply = if req["op"] == "list" {
                    json!({"tools": [{"name": "delegate_haiku"}]})
                } else {
                    json!({"text": format!("did {}", req["arguments"]["task"].as_str().unwrap()), "is_error": false})
                };
                writeln!(&conn, "{reply}").unwrap();
            }
        });
        let input = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "delegate_haiku", "arguments": {"task": "x"}}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let mut out = Vec::new();
        serve_relay(&sock, input.as_bytes(), &mut out).unwrap();
        broker.join().unwrap();
        let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(replies.len(), 3, "a notification gets no reply: {replies:?}");
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(replies[1]["result"]["tools"][0]["name"], "delegate_haiku");
        assert_eq!(replies[2]["result"]["content"][0]["text"], "did x");
        assert_eq!(replies[2]["result"]["isError"], false);
    }

    #[test]
    fn a_missing_broker_is_a_tool_error_the_driver_can_act_on() {
        let dir = sock_dir();
        let msg = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "delegate_haiku", "arguments": {"task": "x"}}});
        let reply = relay_message(&dir.path().join("none.sock"), &msg).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("Do the work yourself"));
    }

    /// Review finding A: a second call made while one runs reaches the broker at once, so the broker's
    /// "one at a time" refusal is what the driver sees, not a wait behind the first call.
    #[test]
    fn a_second_call_reaches_the_broker_while_the_first_one_runs() {
        let dir = sock_dir();
        let sock = dir.path().join("d.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let broker = std::thread::spawn(move || {
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    let (conn, _) = listener.accept().unwrap();
                    let busy = std::sync::Arc::clone(&busy);
                    scope.spawn(move || {
                        let mut line = String::new();
                        BufReader::new(&conn).read_line(&mut line).unwrap();
                        let reply = if busy.swap(true, std::sync::atomic::Ordering::SeqCst) {
                            json!({"text": "another delegate call is still running", "is_error": true})
                        } else {
                            std::thread::sleep(std::time::Duration::from_millis(1500));
                            json!({"text": "first done", "is_error": false})
                        };
                        writeln!(&conn, "{reply}").unwrap();
                    });
                }
            });
        });
        let call = |id: u32| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "delegate_haiku", "arguments": {"task": "x"}}});
        // The second call is written right after the first, as a client that does not wait would.
        let input = format!("{}\n{}\n", call(1), call(2));
        let mut out = Vec::new();
        let started = std::time::Instant::now();
        serve_relay(&sock, input.as_bytes(), &mut out).unwrap();
        broker.join().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_millis(2900), "the calls ran side by side");
        let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(replies.len(), 2);
        // The two calls run side by side, so either one may reach the broker first: match replies by
        // id. Whichever was refused, its reply comes back first, while the other call still runs.
        let mut ids: Vec<i64> = replies.iter().map(|r| r["id"].as_i64().unwrap()).collect();
        ids.sort_unstable();
        assert_eq!(ids, [1, 2], "{replies:?}");
        assert!(replies[0]["result"]["content"][0]["text"].as_str().unwrap().contains("still running"), "{replies:?}");
        assert_eq!(replies[0]["result"]["isError"], true);
        assert_eq!(replies[1]["result"]["content"][0]["text"], "first done", "{replies:?}");
        assert_eq!(replies[1]["result"]["isError"], false);
    }

}
