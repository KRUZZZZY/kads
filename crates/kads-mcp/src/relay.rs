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

/// Serve MCP on `input`/`output` (newline-delimited JSON-RPC) until the input ends.
pub fn serve_relay<R: BufRead, W: Write>(socket: &Path, input: R, mut output: W) -> io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => relay_message(socket, &message),
            Err(e) => Some(protocol::error(&Value::Null, protocol::PARSE_ERROR, format!("parse error: {e}"))),
        };
        if let Some(reply) = reply {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn relays_list_and_call_and_answers_initialize_itself() {
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let msg = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "delegate_haiku", "arguments": {"task": "x"}}});
        let reply = relay_message(&dir.path().join("none.sock"), &msg).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("Do the work yourself"));
    }
}
