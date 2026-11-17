//! Free-only OpenCode routing (PY `qwen/opencode_free.py`): the zero-cost catalogue filter, the
//! isolated OpenCode profile that pins every auxiliary model to the selected free model, and the
//! final answer taken from the event stream (provider errors are not part of it).
//!
//! The nonzero-cost stop itself is the OpenCode adapter's cost cap: a free route sets
//! `cost_cap_usd = 0.0`, so the first step that reports cost above zero stops the session
//! (`opencode::apply_step`). The runner then rests the route for [`NONZERO_COST_REST_S`].
//!
//! Nothing here touches the network. The catalogue text is whatever `opencode models --verbose`
//! printed, passed in by the caller.

use std::collections::BTreeMap;
use std::path::Path;

use regex::Regex;
use serde_json::{json, Map, Value};

/// Zen model ids a free-only route may run at all (PY `ALLOWED`, the catalogue allowlist).
pub const ALLOWED: &[&str] = &[
    "beam-free",
    "muse-spark-1.3-contributor-free",
    "space-bunny-free",
    "mimo-v2.6-flash-free",
    "ll-alpha-free",
    "big-pickle",
    "deepseek-v4.1-flash-free",
    "glm-5.3-flash-free",
    "longcat-2.5-preview-free",
    "longcat-2.5-free",
    "nemotron-3.5-lightning-free",
    "nemotron-3.5-super-vl-free",
    "pulse-alpha-free",
    "crouton-alpha-free",
];

/// Seconds a free route rests after a nonzero cost is observed (PY `run_model`: `paused_until` + 3600).
pub const NONZERO_COST_REST_S: u64 = 3600;

/// True for a number equal to zero. Booleans, strings and null are not zero.
fn zero(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(n)) if n.as_f64() == Some(0.0))
}

/// Whether one catalogue record is a free, tool-capable Zen model on the allowlist (PY `eligible`).
/// A missing `cache` block counts as zero; a present one must hold only zeros.
pub fn eligible(model: &Value, allowed: &[&str]) -> bool {
    let id = model.get("id").and_then(Value::as_str).unwrap_or("");
    let cost = model.get("cost");
    let cache_ok = match cost.and_then(|c| c.get("cache")) {
        None | Some(Value::Null) => true,
        Some(Value::Object(m)) => m.values().all(|v| zero(Some(v))),
        Some(_) => false,
    };
    allowed.contains(&id)
        && model.get("providerID").and_then(Value::as_str) == Some("opencode")
        && model.get("status").and_then(Value::as_str) == Some("active")
        && model.pointer("/capabilities/toolcall") == Some(&Value::Bool(true))
        && zero(cost.and_then(|c| c.get("input")))
        && zero(cost.and_then(|c| c.get("output")))
        && cache_ok
}

/// Parses the catalogue text into the eligible records, keyed by model id (PY `parse_catalog`).
///
/// Each record starts with an `opencode/<id>` line followed by its JSON. Headers for ids off the
/// allowlist are skipped. A record that does not parse, or whose `id` differs from its header, is
/// skipped too: an unverifiable record stays out of the catalogue.
pub fn parse_catalog(text: &str, allowed: &[&str]) -> BTreeMap<String, Value> {
    let header = Regex::new(r"(?m)^opencode/([^\n]+)\n").expect("catalogue header pattern");
    let mut out = BTreeMap::new();
    for m in header.captures_iter(text) {
        let id = m[1].trim().to_string();
        if !allowed.contains(&id.as_str()) {
            continue;
        }
        let rest = text[m.get(0).map_or(0, |h| h.end())..].trim_start();
        let Some(Ok(model)) = serde_json::Deserializer::from_str(rest).into_iter::<Value>().next() else {
            continue;
        };
        if model.get("id").and_then(Value::as_str) == Some(id.as_str()) && eligible(&model, allowed) {
            out.insert(id, model);
        }
    }
    out
}

/// The OpenCode configuration for one free model (PY `profile`). Every agent role and the small
/// model are the selected model, so no auxiliary call goes elsewhere. Subagent tasks, web fetch and
/// web search are denied, and git pushes and the other agent CLIs are refused in bash.
///
/// `cwd` adds the file-search MCP server rooted there, started with `fff_command`.
pub fn profile(model: &str, cwd: Option<&Path>, fff_command: &[String]) -> Value {
    let full = if model.contains('/') { model.to_string() } else { format!("opencode/{model}") };
    let (provider, name) = full.split_once('/').unwrap_or(("opencode", model));
    let mut whitelist = Map::new();
    whitelist.insert(provider.to_string(), json!({ "whitelist": [name] }));
    let agent: Map<String, Value> = ["build", "title", "summary", "compaction"]
        .iter()
        .map(|k| (k.to_string(), json!({ "model": full })))
        .collect();
    let mut config = json!({
        "$schema": "https://opencode.ai/config.json",
        "model": full,
        "small_model": full,
        "enabled_providers": [provider],
        "agent": agent,
        "permission": {
            "*": "allow",
            "task": "deny",
            "webfetch": "deny",
            "websearch": "deny",
            "bash": {
                "*": "allow",
                "opencode*": "deny",
                "codex*": "deny",
                "mcode*": "deny",
                "git push*": "deny",
                "git * push*": "deny",
                "gh *": "deny"
            }
        },
        "share": "disabled",
        "autoupdate": false,
        "lsp": false,
        "formatter": false
    });
    config["provider"] = Value::Object(whitelist);
    if let Some(cwd) = cwd {
        config["mcp"] = json!({
            "fff": {
                "type": "local",
                "enabled": true,
                "cwd": cwd.display().to_string(),
                "command": fff_command,
                "environment": { "FFF_PROXY_MAX_WORKERS": "3", "FFF_MAX_CACHED_FILES": "2000" },
                "timeout": 30000
            }
        });
    }
    config
}

/// The final answer: the text parts of the event stream, joined by blank lines (PY `text_from_events`).
/// Error events and step records never enter it.
pub fn text_from_events(events: &[Value]) -> String {
    events
        .iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("text"))
        .map(|e| e.pointer("/part/text").and_then(Value::as_str).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n\n")
}
