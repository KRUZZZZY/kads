//! The `claude` adapter: drives Claude Code headless, either through the haiku-exec wrapper or the
//! `claude` CLI itself (area 06 section 2a).
//!
//! Launch: `<provider.command> -C <cwd> -o <out.md> -s <sandbox> -` with the prompt on
//! stdin, unless the provider command carries its own `{...}` placeholders, in which case
//! the command is used as written (the direct form: `claude -p --model {model} ...`, see
//! instances/zene/providers.toml). The wrapper reads everything else from `HAIKU_*` variables; the
//! CLI ignores them.
//! The stream is stream-JSON: assistant messages carry per-request usage, and a result
//! event carries the authoritative output tokens and cost.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::Price;
use kads_core::limit_text::{self, LimitKind};
use kads_core::model::WindowKind;
use regex::Regex;
use serde_json::Value;

use crate::adapter::{check_account, Adapter, CommandSpec, StreamState};
use crate::types::{AccountProof, AdapterError, Caps, Outcome, SessionRequest, StopReason};
use crate::{parse_json, plan_limit, price_usd, session_argv, template_vars, transient_hit, u64_field};

/// Appended to the provider command when it has no placeholders of its own.
const DEFAULT_TAIL: [&str; 7] = ["-C", "{cwd}", "-o", "{out}", "-s", "{mode_sandbox}", "-"];

/// The tools of a write session that names none: edit, build and test in the worktree, plus web
/// search and fetch (D-147: every lane gets web access; neither tool writes to the worktree).
pub const LEAN_WRITE_TOOLS: &str = "Read,Edit,Write,Bash,Grep,Glob,WebSearch,WebFetch";
/// The tools of a read-only session that names none (a reviewer): read, search and run read-only
/// commands, plus web search and fetch (D-147); the jail keeps the worktree read-only.
pub const LEAN_READ_TOOLS: &str = "Read,Grep,Glob,Bash,WebSearch,WebFetch";

/// Without a price table the claude adapter takes `total_cost_usd` as reported.
#[derive(Debug, Clone, Default)]
pub struct ClaudeAdapter {
    /// Used only when a session ends without a `total_cost_usd` in its result event.
    pub price: Option<Price>,
}

impl ClaudeAdapter {
    pub fn with_price(price: Price) -> Self {
        ClaudeAdapter { price: Some(price) }
    }
}

impl Adapter for ClaudeAdapter {
    fn id(&self) -> &str {
        "claude"
    }

    /// An Anthropic session always runs under a named account (area 06 P4).
    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
        match &req.account {
            Some(spec) => check_account(spec).map(Some),
            None => Err(AdapterError::AccountMismatch(format!(
                "lane has no account: lane {} is an Anthropic session and must name one",
                req.lane
            ))),
        }
    }

    fn command(&self, req: &SessionRequest) -> CommandSpec {
        let session_out = req.run_dir.join("claude-session.json");
        let effort = req.effort.map(|e| e.to_string()).unwrap_or_default();
        let mut vars = template_vars(req, effort.clone(), &session_out);
        // A session that names no tools gets the lean set, not the CLI's default set, which includes
        // sub-agents, schedulers and push notifications. `--tools` names built-in tools only: MCP tools
        // of `--mcp-config` servers stay available whatever it lists (claude 2.1.330, checked 2026-11-23).
        if vars.tools.is_empty() {
            vars.tools = if req.write { LEAN_WRITE_TOOLS } else { LEAN_READ_TOOLS }.to_string();
        }

        let (program, mut args) = session_argv(req, &vars, &DEFAULT_TAIL);
        // `--safe-mode` also drops the servers of `--mcp-config` (claude 2.1.326, checked 2026-11-18:
        // init lists no server). A session that has an MCP config (an agent with KADS tools) keeps the
        // lean start another way: only local settings (no user hooks or plug-ins) and no slash commands.
        // A session that chooses its own setting sources (a solo driver: `--setting-sources ""`, D-127)
        // keeps that choice; it only loses the slash commands. An `--mcp-config` written into the provider
        // command itself counts too (claude 2.1.330, checked 2026-11-23: with `--safe-mode` init lists no server).
        let has_mcp = args.iter().any(|a| a == "--mcp-config" || a.starts_with("--mcp-config="));
        if !req.extra_args.is_empty() || has_mcp {
            if let Some(at) = args.iter().position(|a| a == "--safe-mode") {
                let own_sources = args.iter().any(|a| a == "--setting-sources" || a.starts_with("--setting-sources="));
                if own_sources {
                    args.splice(at..=at, ["--disable-slash-commands".to_string()]);
                } else {
                    args.splice(at..=at, ["--setting-sources", "local", "--disable-slash-commands"].map(String::from));
                }
            }
        }

        // D-171: the auto-compact window (`HAIKU_AUTOCOMPACT`, from a lane's `autocompact` or a pairing
        // profile's) reaches the Claude Code CLI as `--autocompact=<n>` (claude 2.1.332: "auto, or at
        // least 100k tokens"). Before, only the haiku-exec wrapper read the variable, so it did nothing
        // once the provider ran `claude` directly (2026-11-18). A wrapper still gets the variable.
        let direct_cli = std::path::Path::new(&program).file_name().is_some_and(|n| n == "claude");
        if let Some(window) = req.env.get("HAIKU_AUTOCOMPACT").and_then(|v| v.trim().parse::<u64>().ok()) {
            let has_flag = args.iter().any(|a| a == "--autocompact" || a.starts_with("--autocompact="));
            if direct_cli && !has_flag {
                let flag = format!("--autocompact={window}");
                match args.last() {
                    Some(last) if last == "-" => {
                        let at = args.len() - 1;
                        args.insert(at, flag);
                    }
                    _ => args.push(flag),
                }
            }
        }

        let mut env = BTreeMap::new();
        env.insert("HAIKU_MODEL".to_string(), req.model.clone());
        env.insert(
            "HAIKU_EFFORT".to_string(),
            if effort.is_empty() { "high".to_string() } else { effort },
        );
        env.insert("HAIKU_LEAN".to_string(), "1".to_string());
        env.insert("HAIKU_SESSION_OUT".to_string(), session_out.display().to_string());
        if let Some(tools) = &req.tools {
            env.insert("HAIKU_TOOLS".to_string(), tools.join(","));
        }
        if let Some(value) = req.env.get("HAIKU_AUTOCOMPACT") {
            env.insert("HAIKU_AUTOCOMPACT".to_string(), value.clone());
        }
        if let Some(id) = &req.resume {
            env.insert("HAIKU_PERSIST".to_string(), "1".to_string());
            env.insert("HAIKU_RESUME".to_string(), id.clone());
        }
        if let Some(acc) = &req.account {
            env.insert("HAIKU_ACCOUNT".to_string(), acc.name.clone());
            env.insert("CLAUDE_CONFIG_DIR".to_string(), acc.config_dir.display().to_string());
            env.insert("KADS_ACCOUNT".to_string(), acc.name.clone());
        }

        CommandSpec {
            program,
            args,
            env,
            stdin: req.prompt.clone(),
        }
    }

    fn on_line(&self, line: &str, st: &mut StreamState, caps: &Caps) -> Option<StopReason> {
        let v = parse_json(line)?;
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => on_assistant(&v, st, caps),
            Some("result") => self.on_result(&v, st, caps),
            Some("rate_limit_event") => {
                on_rate_limit(&v, st);
                None
            }
            _ => None,
        }
    }

    fn detect_limit(
        &self,
        rc: i32,
        st: &StreamState,
        log_tail: &str,
        _elapsed_s: u64,
        _caps: &Caps,
    ) -> Option<Outcome> {
        // Structured hints first (DESIGN 4.3): they carry the reset time.
        if let Some(hint) = &st.limit_hint {
            return Some(hint.clone());
        }
        if rc != 0 {
            if let Some(m) = limit_re().find(log_tail) {
                return Some(plan_limit(m.as_str().to_string(), m.as_str()));
            }
        }
        transient_hit(rc, log_tail)
    }

    /// A refused login: an error before any token was spent whose text names the login (an expired
    /// OAuth token, an invalid key, "Please run /login").
    fn auth_failure(&self, rc: i32, st: &StreamState, log_tail: &str) -> Option<String> {
        if rc == 0 || st.usage.total_tokens() > 0 {
            return None;
        }
        let said = format!("{}\n{}", st.last_text, last_lines(log_tail, 20));
        auth_re().find(&said).map(|m| m.as_str().to_string())
    }
}

/// The last `n` lines of `text`.
fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The Claude CLI's plan-limit messages (the words haiku-exec matched, 2026-10-19).
fn cli_limit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)usage limit|session limit|weekly limit|hit your (\w+ )?limit|limit reached|usage_limit_reached|out of extra usage")
            .expect("claude cli limit regex")
    })
}

/// The Claude CLI's refused-login messages.
fn auth_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(invalid api key|please run /login|oauth token (has )?expired|failed to authenticate|authentication_error|not logged in)[^\n]*")
            .expect("claude auth regex")
    })
}

impl ClaudeAdapter {
    fn on_result(&self, v: &Value, st: &mut StreamState, caps: &Caps) -> Option<StopReason> {
        if let Some(id) = v.get("session_id").and_then(Value::as_str) {
            st.session_id = Some(id.to_string());
        }
        let text = v.get("result").and_then(Value::as_str).unwrap_or("");
        if !text.is_empty() {
            st.last_text = text.to_string();
        }
        if let Some(out) = v.pointer("/usage/output_tokens").and_then(Value::as_u64) {
            st.usage.output = out;
        }

        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        if is_error {
            if let Some(hint) = error_outcome(v, text, st.limit_hint.as_ref(), Utc::now()) {
                st.limit_hint = Some(hint);
            }
        }

        match v.get("total_cost_usd").and_then(Value::as_f64) {
            Some(cost) => st.usage.cost_usd = cost,
            None => {
                if let Some(price) = &self.price {
                    st.usage.cost_usd = price_usd(price, &st.usage);
                }
            }
        }
        if let Some(cap) = caps.cost_cap_usd {
            if st.usage.cost_usd > cap {
                return Some(StopReason::CostCap {
                    usd: st.usage.cost_usd,
                    cap,
                });
            }
        }
        None
    }
}

/// The outcome an error result stands for (D-109). The words win over the HTTP status: Claude reports
/// a spent plan as `"api_error_status":429` with `"api_error":"usage_limit_reached"` and the text
/// "You've hit your weekly limit · resets Nov 26, 3am (Europe/London)", which is a plan limit with
/// that reset, not a rate limit. A `rejected` rate-limit event seen earlier (`prior`) keeps its
/// window and reset; the text fills what it lacks. A 429 with no plan words is a transient rate
/// limit; 529, "overloaded" or another 5xx is a provider transient. `None` for any other error.
pub(crate) fn error_outcome(v: &Value, text: &str, prior: Option<&Outcome>, now: DateTime<Utc>) -> Option<Outcome> {
    let status = v.get("api_error_status").and_then(Value::as_u64);
    let api_error = v.get("api_error").and_then(Value::as_str).unwrap_or("");
    let said = format!("{api_error} {text}");
    let plan = api_error == "usage_limit_reached"
        || cli_limit_re().is_match(text)
        || limit_text::classify(&said) == Some(LimitKind::Plan);
    if plan {
        let (prior_until, prior_window) = match prior {
            Some(Outcome::Limit { until, window, .. }) => (*until, *window),
            _ => (None, None),
        };
        let reason: String = if text.is_empty() { api_error.to_string() } else { text.chars().take(200).collect() };
        return Some(Outcome::Limit {
            until: prior_until.or_else(|| limit_text::reset_of(text, now)),
            window: prior_window.or_else(|| limit_text::window_of(&said)),
            reason,
        });
    }
    // A rejected rate-limit event with an error result that has no words of its own is still that limit.
    if let Some(hint @ Outcome::Limit { window: Some(_), .. }) = prior {
        return Some(hint.clone());
    }
    // D-176: the CLI could not reach the API ("API Error: Connection error.", "Unable to connect to
    // API (ConnectionRefused)"): provider trouble of the host's network, not an attempt.
    if status.is_none() {
        if let Some(m) = crate::network_re().find(&said) {
            return Some(Outcome::Transient { reason: format!("network unreachable: {} ({})", m.as_str(), text.chars().take(200).collect::<String>()) });
        }
    }
    let kind = match status {
        Some(429) => Some(LimitKind::RateLimit),
        Some(500..=599) => Some(LimitKind::Overloaded),
        _ => limit_text::classify(&said),
    };
    let detail: String = text.chars().take(200).collect();
    match kind {
        Some(LimitKind::RateLimit) => Some(Outcome::Limit {
            reason: format!("API error 429: rate limited{}", if detail.is_empty() { String::new() } else { format!(" ({detail})") }),
            until: limit_text::retry_after(text).map(|d| now + d),
            window: None,
        }),
        Some(LimitKind::Overloaded) => Some(Outcome::Transient {
            reason: format!("API error {}: provider overloaded or failing ({detail})", status.map_or("5xx".to_string(), |s| s.to_string())),
        }),
        _ => None,
    }
}

/// One assistant event. Messages are de-duplicated by id: the stream repeats a message
/// once per content block, and its usage must count once. Sub-agent messages
/// (`parent_tool_use_id` set) add usage but are not subject to the caps.
fn on_assistant(v: &Value, st: &mut StreamState, caps: &Caps) -> Option<StopReason> {
    let msg = v.get("message")?;
    if let Some(text) = last_text_block(msg) {
        st.last_text = text;
    }
    if let Some(id) = msg.get("id").and_then(Value::as_str) {
        if !st.seen_ids.insert(id.to_string()) {
            return None;
        }
    }

    let usage = msg.get("usage");
    let input = u64_field(usage, "input_tokens");
    let cache_read = u64_field(usage, "cache_read_input_tokens");
    let cache_write = u64_field(usage, "cache_creation_input_tokens");
    // Output is a streamed snapshot; the result event replaces it with the true total.
    let output_snapshot = u64_field(usage, "output_tokens");

    let totals = &mut st.usage;
    totals.input = totals.input.saturating_add(input);
    totals.cache_read = totals.cache_read.saturating_add(cache_read);
    totals.cache_write = totals.cache_write.saturating_add(cache_write);
    totals.output = totals.output.saturating_add(output_snapshot);

    let sub_agent = v.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
    if sub_agent {
        return None;
    }

    totals.requests = totals.requests.saturating_add(1);
    let ctx = input.saturating_add(cache_read).saturating_add(cache_write);
    totals.peak_ctx = totals.peak_ctx.max(ctx);
    if let Some(cap) = caps.context_cap {
        if ctx > cap {
            return Some(StopReason::ContextCap { got: ctx, cap });
        }
    }
    if let Some(cap) = caps.max_requests {
        if totals.requests > cap {
            return Some(StopReason::RequestCap { cap });
        }
    }
    None
}

fn last_text_block(msg: &Value) -> Option<String> {
    msg.get("content")?
        .as_array()?
        .iter()
        .rev()
        .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|b| b.get("text"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A `rejected` rate-limit event is the structured usage-limit signal (DESIGN 4.3).
fn on_rate_limit(v: &Value, st: &mut StreamState) {
    let Some(info) = v.get("rate_limit_info") else {
        return;
    };
    if info.get("status").and_then(Value::as_str) != Some("rejected") {
        return;
    }
    let kind = info
        .get("rateLimitType")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let until: Option<DateTime<Utc>> = info
        .get("resetsAt")
        .and_then(|r| r.as_i64().or_else(|| r.as_f64().map(|f| f as i64)))
        .and_then(|secs| Utc.timestamp_opt(secs, 0).single());
    let window = info
        .get("rateLimitType")
        .and_then(|w| serde_json::from_value::<WindowKind>(w.clone()).ok());
    st.limit_hint = Some(Outcome::Limit {
        reason: format!("rate limit rejected ({kind})"),
        until,
        window,
    });
}

/// haiku-exec's own limit line, used when no structured hint arrived.
fn limit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^haiku-exec: hit your usage limit.*$").expect("claude limit regex")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn req(extra: Vec<String>) -> SessionRequest {
        SessionRequest {
            unit: "u".into(),
            lane: "l".into(),
            role: kads_core::model::LaneRole::Fix,
            purpose: "t".into(),
            model: "claude-haiku-5-5".into(),
            effort: None,
            prompt: "p".into(),
            cwd: PathBuf::from("/w"),
            run_dir: PathBuf::from("/r"),
            write: true,
            resume: None,
            account: None,
            caps: Caps::default(),
            env: BTreeMap::new(),
            command: ["claude", "-p", "--model", "{model}", "--tools", "{tools}", "--safe-mode", "--strict-mcp-config"]
                .map(String::from)
                .to_vec(),
            tools: None,
            extra_args: extra,
            sandbox_prefix: Vec::new(),
            env_allow: None,
            duet: None,
        }
    }

    #[test]
    fn the_direct_cli_gets_the_lean_tools_and_keeps_safe_mode_without_mcp() {
        let spec = ClaudeAdapter::default().command(&req(Vec::new()));
        assert_eq!(spec.program, "claude");
        assert!(spec.args.windows(2).any(|w| w[0] == "--tools" && w[1] == LEAN_WRITE_TOOLS), "{:?}", spec.args);
        assert!(spec.args.contains(&"--safe-mode".to_string()), "{:?}", spec.args);
        let mut ro = req(Vec::new());
        ro.write = false;
        let spec = ClaudeAdapter::default().command(&ro);
        assert!(spec.args.windows(2).any(|w| w[0] == "--tools" && w[1] == LEAN_READ_TOOLS), "{:?}", spec.args);
    }

    /// D-171: an auto-compact window reaches the direct CLI as one `--autocompact=<n>` argument, a
    /// wrapper only as the variable, and `off` adds nothing.
    #[test]
    fn the_autocompact_window_becomes_the_cli_flag() {
        let mut r = req(Vec::new());
        r.env.insert("HAIKU_AUTOCOMPACT".into(), "100000".into());
        let spec = ClaudeAdapter::default().command(&r);
        assert_eq!(spec.args.iter().filter(|a| a.starts_with("--autocompact")).collect::<Vec<_>>(), vec!["--autocompact=100000"]);
        assert_eq!(spec.env.get("HAIKU_AUTOCOMPACT").map(String::as_str), Some("100000"));

        r.env.insert("HAIKU_AUTOCOMPACT".into(), "off".into());
        let spec = ClaudeAdapter::default().command(&r);
        assert!(!spec.args.iter().any(|a| a.starts_with("--autocompact")), "{:?}", spec.args);

        let mut wrapped = req(Vec::new());
        wrapped.command = ["python3", "/opt/haiku-exec"].map(String::from).to_vec();
        wrapped.env.insert("HAIKU_AUTOCOMPACT".into(), "100000".into());
        let spec = ClaudeAdapter::default().command(&wrapped);
        assert!(!spec.args.iter().any(|a| a.starts_with("--autocompact")), "{:?}", spec.args);
        assert_eq!(spec.env.get("HAIKU_AUTOCOMPACT").map(String::as_str), Some("100000"));
        assert_eq!(spec.args.last().map(String::as_str), Some("-"), "the stdin marker stays last: {:?}", spec.args);
    }

    #[test]
    fn the_lean_sets_include_web_search_and_fetch() {
        for set in [LEAN_WRITE_TOOLS, LEAN_READ_TOOLS] {
            let tools: Vec<&str> = set.split(',').collect();
            assert!(tools.contains(&"WebSearch") && tools.contains(&"WebFetch"), "{set}");
        }
        assert!(!LEAN_READ_TOOLS.split(',').any(|t| t == "Edit" || t == "Write"), "{LEAN_READ_TOOLS}");
    }

    #[test]
    fn an_mcp_config_in_the_provider_command_also_drops_safe_mode() {
        let mut r = req(Vec::new());
        r.command.extend(["--mcp-config", "{\"mcpServers\":{}}"].map(String::from));
        let spec = ClaudeAdapter::default().command(&r);
        assert!(!spec.args.contains(&"--safe-mode".to_string()), "{:?}", spec.args);
        assert!(spec.args.windows(2).any(|w| w[0] == "--setting-sources" && w[1] == "local"), "{:?}", spec.args);
        assert!(spec.args.contains(&"--disable-slash-commands".to_string()), "{:?}", spec.args);
    }

    #[test]
    fn a_session_that_names_its_setting_sources_keeps_them() {
        let extra = vec!["--agents".into(), "/r/agents.json".into(), "--setting-sources".into(), String::new()];
        let spec = ClaudeAdapter::default().command(&req(extra));
        assert!(!spec.args.contains(&"--safe-mode".to_string()), "{:?}", spec.args);
        assert!(!spec.args.iter().any(|a| a == "local"), "no local settings: {:?}", spec.args);
        assert_eq!(spec.args.iter().filter(|a| *a == "--setting-sources").count(), 1, "{:?}", spec.args);
        assert!(spec.args.contains(&"--disable-slash-commands".to_string()));
    }

    #[test]
    fn a_session_with_an_mcp_config_drops_safe_mode_so_the_server_starts() {
        let spec = ClaudeAdapter::default().command(&req(vec!["--mcp-config".into(), "/r/.mcp.json".into()]));
        assert!(!spec.args.contains(&"--safe-mode".to_string()), "{:?}", spec.args);
        assert!(spec.args.windows(2).any(|w| w[0] == "--setting-sources" && w[1] == "local"), "{:?}", spec.args);
        assert!(spec.args.contains(&"--disable-slash-commands".to_string()));
        assert!(spec.args.windows(2).any(|w| w[0] == "--mcp-config" && w[1] == "/r/.mcp.json"), "{:?}", spec.args);
    }
}
