//! JSON-RPC 2.0 framing and the MCP methods KADS serves (DESIGN-ROLES §8, D-33).
//!
//! Framing is newline-delimited JSON: one message per line, on stdio and on the unix socket.
//! UNVERIFIED (D-33): the protocol version and the `initialize` result shape are written from
//! memory of the MCP specification. No real CLI has been run against this server; the tests use
//! an in-process client.

use serde_json::{json, Value};

/// UNVERIFIED (D-33): written from memory; not checked against a real MCP client.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
/// Server-defined (JSON-RPC reserves -32000..-32099): the session token is unknown, expired or
/// revoked, so the message is not served.
pub const UNAUTHORIZED: i64 = -32001;

/// A successful JSON-RPC response.
pub fn result(id: &Value, value: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": value})
}

/// A JSON-RPC error response.
pub fn error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

/// The `result` of `tools/call`: one text item carrying the JSON payload (or the refusal text).
pub fn tool_result(text: &str, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// The `result` of `initialize`. UNVERIFIED (D-33): shape written from memory of the spec.
pub fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "kads", "version": env!("CARGO_PKG_VERSION")},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_result_carries_one_text_item() {
        let v = tool_result("{\"ok\":true}", false);
        assert_eq!(v["content"][0]["type"], "text");
        assert_eq!(v["content"][0]["text"], "{\"ok\":true}");
        assert_eq!(v["isError"], false);
    }

    #[test]
    fn error_has_the_jsonrpc_shape() {
        let v = error(&json!(7), METHOD_NOT_FOUND, "nope");
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], 7);
        assert_eq!(v["error"]["code"], -32601);
    }
}
