//! The `opencode` adapter: drives the `opencode run` CLI and its DeepSeek Harness and
//! MiniMax relatives (area 06 section 2b).
//!
//! Launch: `<provider.command> --model <model> --session <resume>` with the prompt on
//! stdin and the child's cwd set to the request cwd. When the provider command has its
//! own `{...}` placeholders, it is used as written instead of the default tail.
//!
//! Read-only requests prepend a line to the prompt. That line is an instruction, not a
//! sandbox: the child is not prevented from writing files.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::adapter::{Adapter, CommandSpec, StreamState};
use crate::types::{AccountProof, AdapterError, Caps, Outcome, SessionRequest, StopReason, Usage};
use crate::{account_env, around, optional_account, parse_json, plan_limit, session_argv, template_vars, transient_hit, u64_field};

/// Prompt prefix for read-only requests. Advisory only (see the module docs).
pub const READ_ONLY_PREFIX: &str = "READ-ONLY ROLE: do not edit, create or delete files.\n\n";

/// Appended to the provider command when it has no placeholders of its own. `--format json` makes
/// `opencode run` print the JSON event lines that `on_line` parses (`step_finish`).
const DEFAULT_TAIL: [&str; 6] = ["--format", "json", "--model", "{model}", "--session", "{resume}"];

#[derive(Debug, Clone, Copy, Default)]
pub struct OpencodeAdapter;

impl Adapter for OpencodeAdapter {
    fn id(&self) -> &str {
        "opencode"
    }

    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
        optional_account(req)
    }

    fn command(&self, req: &SessionRequest) -> CommandSpec {
        let session_out: PathBuf = req.run_dir.join("opencode-session.json");
        let vars = template_vars(req, String::new(), &session_out);

        let (program, args) = session_argv(req, &vars, &DEFAULT_TAIL);

        let env: BTreeMap<String, String> = account_env(req);

        let stdin = if req.write {
            req.prompt.clone()
        } else {
            format!("{READ_ONLY_PREFIX}{}", req.prompt)
        };

        CommandSpec {
            program,
            args,
            env,
            stdin,
        }
    }

    fn on_line(&self, line: &str, st: &mut StreamState, caps: &Caps) -> Option<StopReason> {
        let v = parse_json(line)?;
        if let Some(id) = session_id_of(&v) {
            st.session_id = Some(id);
        }
        if let Some(text) = text_of(&v) {
            // The answer is the text of the last message. A step that starts after text was seen
            // begins a new message, so the text kept is replaced, not appended to.
            if st.text_closed {
                st.last_text.clear();
                st.text_closed = false;
            }
            st.last_text.push_str(text);
        }
        let step = step_of(&v)?;
        st.text_closed = true;
        apply_step(st, caps, step)
    }

    fn detect_limit(
        &self,
        rc: i32,
        _st: &StreamState,
        log_tail: &str,
        _elapsed_s: u64,
        _caps: &Caps,
    ) -> Option<Outcome> {
        if rc == 0 {
            return None;
        }
        // D-109: the message around the match carries the window and the reset ("OpenCode Go usage
        // limit reached (monthly, resets in ~12h 37m)", "Coding Plan quota resets at <RFC 3339>").
        if let Some(m) = provider_limit_re().find(log_tail) {
            let said = around(log_tail, m.start(), m.end(), 300).replace("\\\"", "\"");
            let mut out = plan_limit(format!("provider usage limit: {}", m.as_str()), &said);
            // D-178: OpenCode's free-model limit names no window or reset in words, only the event's
            // `retryAfterMs` (hours). Without it the block had no end and KADS ended it after 10 min,
            // so every free-model session retried and failed again all day.
            if let Outcome::Limit { until: until @ None, .. } = &mut out {
                *until = kads_core::limit_text::retry_after_ms(&log_tail[m.start()..]).map(|d| chrono::Utc::now() + d);
            }
            return Some(out);
        }
        // A 429 with no plan words is a transient rate limit (it rests the model, with jitter).
        if let Some(m) = rate_limit_re().find(log_tail) {
            let said = around(log_tail, m.start(), m.end(), 200);
            return Some(Outcome::Limit {
                reason: format!("rate limited (429): {}", m.as_str()),
                until: kads_core::limit_text::retry_after(said).map(|d| chrono::Utc::now() + d),
                window: None,
            });
        }
        transient_hit(rc, log_tail)
    }
}

/// Tokens of one request (one step), as the harness reports them.
#[derive(Debug, Default, PartialEq)]
struct Step {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    cost_usd: f64,
}

/// `step_finish` (OpenCode) or `step_end` / `turn.completed` (DeepSeek Harness, MiniMax).
fn step_of(v: &Value) -> Option<Step> {
    if v.get("type").and_then(Value::as_str) == Some("step_finish") {
        // A step without a token record still counts: its cost must reach the cost cap (free routes).
        let part = v.get("part")?;
        let tokens = part.get("tokens");
        let cache = tokens.and_then(|t| t.get("cache"));
        return Some(Step {
            input: u64_field(tokens, "input"),
            // Reasoning tokens are billed as output.
            output: u64_field(tokens, "output").saturating_add(u64_field(tokens, "reasoning")),
            cache_read: u64_field(cache, "read"),
            cache_write: u64_field(cache, "write"),
            cost_usd: part.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
        });
    }
    let is_end = v.get("phase").and_then(Value::as_str) == Some("step_end")
        || v.get("type").and_then(Value::as_str) == Some("turn.completed");
    if is_end {
        let usage = v.get("usage")?;
        return Some(Step {
            input: u64_field(Some(usage), "inputTokens"),
            output: u64_field(Some(usage), "outputTokens"),
            cache_read: u64_field(Some(usage), "cacheReadTokens"),
            cache_write: u64_field(Some(usage), "cacheWriteTokens"),
            cost_usd: 0.0,
        });
    }
    None
}

/// The text of a `text` event (`part.text`), the model's prose. Tool calls and reasoning are not text.
fn text_of(v: &Value) -> Option<&str> {
    if v.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    v.get("part").and_then(|p| p.get("text")).and_then(Value::as_str).filter(|t| !t.is_empty())
}

/// Each step is one request: it counts toward requests, context and cost caps.
fn apply_step(st: &mut StreamState, caps: &Caps, step: Step) -> Option<StopReason> {
    let totals: &mut Usage = &mut st.usage;
    totals.requests = totals.requests.saturating_add(1);
    totals.input = totals.input.saturating_add(step.input);
    totals.output = totals.output.saturating_add(step.output);
    totals.cache_read = totals.cache_read.saturating_add(step.cache_read);
    totals.cache_write = totals.cache_write.saturating_add(step.cache_write);
    totals.cost_usd += step.cost_usd;

    let ctx = step
        .input
        .saturating_add(step.cache_read)
        .saturating_add(step.cache_write);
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
    if let Some(cap) = caps.cost_cap_usd {
        if totals.cost_usd > cap {
            return Some(StopReason::CostCap {
                usd: totals.cost_usd,
                cap,
            });
        }
    }
    None
}

/// The session id from a `sessionID` field, at the top level or inside `part`.
fn session_id_of(v: &Value) -> Option<String> {
    v.get("sessionID")
        .or_else(|| v.get("part").and_then(|p| p.get("sessionID")))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A provider's 429 in OpenCode's error events (`"status":429`, "Rate limit exceeded", "Too Many Requests").
fn rate_limit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\\?"status\\?":\s*429|rate limit exceeded|too many requests"#).expect("opencode rate limit regex"))
}

fn provider_limit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"insufficient_balance|coding_plan_exhausted|GoUsageLimitError|FreeUsageLimitError|Provider usage limit:|OpenCode Go usage limit reached",
        )
        .expect("opencode limit regex")
    })
}
