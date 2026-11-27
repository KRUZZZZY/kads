//! Agent harness adapters: the shared subprocess runner, the generic `command`
//! adapter, and the deterministic fake used by integration tests (DESIGN section 8).
//!
//! Provider adapters: `claude` (haiku-exec), `opencode` (OpenCode and its free/DSH
//! relatives), `codex` (luna-exec), `vibe` (Mistral Vibe), `clef` (the local Clef decision model, HTTP, no process), plus
//! `command` (ScriptAdapter) and `fake`.
//! Area 06 section 2 describes each one.

use std::collections::BTreeMap;
use std::path::Path;

use kads_core::config::Price;
use regex::Regex;
use serde_json::Value;

pub mod adapter;
pub mod claude;
pub mod clef;
pub mod codex;
pub mod fake;
pub mod gitsafe;
pub mod loop_guard;
pub mod mcp_config;
pub mod opencode;
pub mod opencode_free;
pub mod sandbox;
pub mod script;
pub mod template;
pub mod types;
pub mod vibe;

pub use adapter::{
    base_env, check_account, filter_env, no_push_env, run, tail, Adapter, CommandSpec, StreamState,
};
pub use claude::ClaudeAdapter;
pub use clef::{ClefAdapter, ClefSettings};
pub use codex::CodexAdapter;
pub use fake::{CallRecord, FakeAdapter, FakeStep};
pub use mcp_config::{write_mcp_config, write_mcp_config_relay, McpConfig};
pub use opencode::OpencodeAdapter;
pub use sandbox::{SandboxCtx, Violation, Wrapper};
pub use script::ScriptAdapter;
pub use template::{expand, TemplateVars};
pub use vibe::VibeAdapter;
pub use types::{
    model_tag, tag_model, AccountProof, AccountSpec, AdapterError, Caps, CancelToken, DuetInput, Outcome,
    SessionRequest, SessionResult, StopReason, Usage,
};

/// The adapter for a provider's `adapter` name, or None for an unknown name.
/// `claude` and `vibe` have no price table here; use their `with_price` to supply one.
pub fn adapter_for(adapter: &str) -> Option<Box<dyn Adapter>> {
    match adapter {
        "claude" => Some(Box::new(ClaudeAdapter::default())),
        "opencode" => Some(Box::new(OpencodeAdapter)),
        "codex" => Some(Box::new(CodexAdapter)),
        "clef" => Some(Box::new(ClefAdapter::default())),
        "command" => Some(Box::new(ScriptAdapter)),
        "vibe" => Some(Box::new(VibeAdapter::default())),
        _ => None,
    }
}

/// Cost in USD of `u` at `price` (rates are per million tokens). Cache writes use the
/// `cache_write` rate. Context-size tiers are not modelled here.
pub fn price_usd(price: &Price, u: &Usage) -> f64 {
    let per = |tokens: u64, rate: f64| tokens as f64 * rate / 1_000_000.0;
    per(u.input, price.input)
        + per(u.output, price.output)
        + per(u.cache_read, price.cache_read)
        + per(u.cache_write, price.cache_write)
}

/// Transient provider hiccup: a non-zero exit other than 0 or 2, and a tail that says so.
/// Shared by the claude and opencode adapters (area 06 section 2a).
/// D-176: a network outage (see [`network_hit`]) is checked first, for any non-zero exit.
pub(crate) fn transient_hit(rc: i32, log_tail: &str) -> Option<Outcome> {
    if let Some(o) = network_hit(rc, log_tail) {
        return Some(o);
    }
    if rc == 0 || rc == 2 {
        return None;
    }
    let re = transient_re();
    re.find(log_tail).map(|m| Outcome::Transient {
        reason: format!("exit {rc}: {}", m.as_str()),
    })
}

fn transient_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(overloaded|529|ECONNRESET|ETIMEDOUT|socket hang up)\b")
            .expect("transient regex")
    })
}

/// How much of a log tail's end [`network_hit`] reads: the CLI's own last error, not text the model
/// wrote earlier in the session (a test log that mentions ECONNREFUSED, say).
pub(crate) const NETWORK_WINDOW_CHARS: usize = 800;

/// D-176: the host could not reach the provider (DNS down, no route, connection refused or never
/// opened). A failed session whose last words say so is `Transient`: it is not an attempt, it rests
/// the model for `rest_s`, and the unit keeps its round and budget. Read in the last
/// [`NETWORK_WINDOW_CHARS`] of the tail; `None` for exit 0.
pub(crate) fn network_hit(rc: i32, log_tail: &str) -> Option<Outcome> {
    if rc == 0 {
        return None;
    }
    let window = last_chars(log_tail, NETWORK_WINDOW_CHARS);
    network_re().find(window).map(|m| Outcome::Transient {
        reason: format!("exit {rc}: network unreachable: {}", m.as_str()),
    })
}

/// The words the agent CLIs print when the network is down (D-176). The error codes are matched
/// case-sensitively and whole (`ENOTFOUND`, not the `NotFound` of `FileNotFoundError`); the phrases
/// in any case. Sources: Node/Bun (Claude Code, OpenCode: `ENOTFOUND`, `EAI_AGAIN`, `ECONNREFUSED`,
/// "Unable to connect. Is the computer able to access the url?" seen in
/// `state/runs/new-p16-330.diag.r6/session.log`), the Anthropic SDK ("API Error: Connection error."),
/// reqwest (Codex: "error sending request for url", "dns error: failed to lookup address
/// information"), httpx (Mistral Vibe: `ConnectError`, "Temporary failure in name resolution",
/// "All connection attempts failed"), curl ("Could not resolve host").
pub(crate) fn network_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"\b(?:ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ENETUNREACH|EHOSTUNREACH|ENETDOWN|EHOSTDOWN|",
            r"ConnectionRefused|FailedToOpenSocket|APIConnectionError|ConnectError|ConnectTimeout)\b",
            r"|(?i:getaddrinfo|network is unreachable|no route to host|name or service not known",
            r"|temporary failure in name resolution|could not resolve host|failed to lookup address",
            r"|dns error|unable to connect\. is the computer able to access the url|api error: connection error|fetch failed",
            r"|error sending request|all connection attempts failed)",
        ))
        .expect("network regex")
    })
}

/// The text around a match: from `radius` characters before it to `radius` after, cut at line ends
/// and on char boundaries. Used to keep a limit message's reset words with the matched words.
pub(crate) fn around(text: &str, start: usize, end: usize, radius: usize) -> &str {
    let mut from = text[..start].rfind('\n').map_or(0, |i| i + 1).max(start.saturating_sub(radius));
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let mut to = text[end..].find('\n').map_or(text.len(), |i| end + i).min(end + radius).min(text.len());
    while !text.is_char_boundary(to) {
        to -= 1;
    }
    &text[from..to]
}

/// A plan limit built from the message around a match: the reset and the window come from its
/// words (D-109).
pub(crate) fn plan_limit(reason: String, said: &str) -> Outcome {
    let now = chrono::Utc::now();
    Outcome::Limit {
        until: kads_core::limit_text::reset_of(said, now),
        window: kads_core::limit_text::window_of(said),
        reason,
    }
}

/// The template variables for one session. `effort` is "" when the request has none.
pub(crate) fn template_vars(req: &SessionRequest, effort: String, session_out: &Path) -> TemplateVars {
    TemplateVars {
        model: req.model.clone(),
        effort,
        cwd: req.cwd.display().to_string(),
        out: req.run_dir.join("out.md").display().to_string(),
        mode: TemplateVars::mode_for(req.write).to_string(),
        resume: req.resume.clone(),
        session_out: session_out.display().to_string(),
        tools: req.tools.as_ref().map(|t| t.join(",")).unwrap_or_default(),
    }
}

/// Environment that names the account for the child: its config dir and name.
/// Empty when the request has no account.
pub(crate) fn account_env(req: &SessionRequest) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(acc) = &req.account {
        env.insert("CLAUDE_CONFIG_DIR".to_string(), acc.config_dir.display().to_string());
        env.insert("KADS_ACCOUNT".to_string(), acc.name.clone());
    }
    env
}

/// Check the account of a request that may or may not have one (opencode, codex, command).
pub(crate) fn optional_account(req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
    match &req.account {
        Some(spec) => check_account(spec).map(Some),
        None => Ok(None),
    }
}

/// Split a command line into (program, args). An empty command gives an empty program,
/// which the runner reports as a spawn failure.
pub(crate) fn split_program(argv: Vec<String>) -> (String, Vec<String>) {
    let mut it = argv.into_iter();
    let program = it.next().unwrap_or_default();
    (program, it.collect())
}

/// A stdout line's JSON object, or None when the line is not JSON.
pub(crate) fn parse_json(line: &str) -> Option<Value> {
    serde_json::from_str::<Value>(line).ok()
}

/// Unsigned integer at `key` of an optional object; 0 when absent.
pub(crate) fn u64_field(obj: Option<&Value>, key: &str) -> u64 {
    obj.and_then(|o| o.get(key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// The argv of one session: the provider's own command expanded with the session's template
/// variables, then `req.extra_args`, then `default_tail` expanded. `default_tail` is used only when
/// the provider command has no `{` placeholder of its own. A command adapter passes `&[]`.
pub(crate) fn session_argv(req: &SessionRequest, vars: &TemplateVars, default_tail: &[&str]) -> (String, Vec<String>) {
    // A template is a command with placeholders of its own: it gets no default tail.
    let template = req.command.iter().any(|t| t.contains('{'));
    // For a template, the extra arguments go after its leading plain words (see `place_extra`). Counted
    // on the unexpanded words: expansion never changes a word without a placeholder.
    let lead = template.then(|| {
        req.command
            .iter()
            .skip(1)
            .take_while(|w| !w.starts_with('-') && !w.contains('{'))
            .count()
    });
    let (program, provider_args) = split_program(expand(&req.command, vars));
    let tail: Vec<String> = if template {
        Vec::new()
    } else {
        let raw: Vec<String> = default_tail.iter().map(|s| s.to_string()).collect();
        expand(&raw, vars)
    };
    (program, place_extra(provider_args, &req.extra_args, tail, lead))
}

/// Place the extra arguments of one session in the argv that follows the program (`provider` is the
/// argv without the program).
///
/// - A template (`lead = Some(n)`, the command has its own `{` placeholders): the extra arguments go
///   after its first `n` words, the leading plain words of the provider command. So
///   `["python3", "/opt/x", "--model", "{model}", "-"]` puts them after `/opt/x`, not between `python3`
///   and its script, and `["opencode", "run", "--model", "{model}"]` puts them after `run`. The template's
///   own flags and a trailing `-` keep their order and stay last.
/// - Otherwise (`lead = None`) the extra arguments go right after the provider command and before the
///   default tail, so the token that follows them is a flag. Claude's `--mcp-config` takes a variable
///   number of values, so an extra argument placed right before the stdin marker `-` would swallow
///   that `-`. When there is no tail and the provider command itself ends with `-`, the extra arguments
///   go before that marker, which stays last.
pub(crate) fn place_extra(mut provider: Vec<String>, extra: &[String], tail: Vec<String>, lead: Option<usize>) -> Vec<String> {
    if let Some(at) = lead {
        let at = at.min(provider.len());
        provider.splice(at..at, extra.iter().cloned());
        return provider;
    }
    if tail.is_empty() && provider.last().is_some_and(|last| last == "-") {
        let at = provider.len() - 1;
        provider.splice(at..at, extra.iter().cloned());
        return provider;
    }
    provider.extend(extra.iter().cloned());
    provider.extend(tail);
    provider
}

/// The last `n` characters of `s`, on a char boundary.
pub(crate) fn last_chars(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    let start = s.char_indices().nth(count - n).map(|(i, _)| i).unwrap_or(0);
    &s[start..]
}
