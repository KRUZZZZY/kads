//! The `vibe` adapter: drives the Mistral Vibe CLI headless (`vibe -p`, checked against vibe 3.1.4 on
//! 2026-11-23).
//!
//! Launch: `<provider.command> --workdir <cwd> --trust --output streaming --output-dir <run>/vibe
//! --model <model> --thinking <effort> --resume <id> -p`, with the prompt on stdin (a bare `-p` reads
//! it there). A resume drops `--model` and `--thinking` (Vibe refuses them on a resumed session). When the provider command has its own `{...}` placeholders it is used as written.
//! Either way the adapter adds its own flags first: `--auto-approve` (the KADS jail is the
//! permission boundary; no prompt can be answered headless), the tools a session never gets
//! (`ask_user_question`; for a read-only session also `write_file` and `edit`), `--max-turns` from
//! the `max_requests` cap and `--time-limit` a minute inside the wall cap, so that Vibe stops itself
//! and still writes its export.
//!
//! Login: the account's `config_dir` is `VIBE_HOME` (Vibe's whole state: config.toml, sessions, logs)
//! and `VIBE_TEST_DISABLE_KEYRING=1` makes Vibe read `MISTRAL_API_KEY` from `$VIBE_HOME/.env` instead
//! of the OS keyring.
//!
//! The stream (`--output streaming`) prints one JSON object per session entry: messages, tool effects
//! and reasoning, but no token counts. Usage and the way the run ended come from
//! `<run>/vibe/export.json`, which Vibe writes on every exit (also on SIGTERM), read in `after_exit`.
//! So the per-request caps (`context_cap`, `cost_cap_usd`) cannot be enforced while the session runs:
//! `enforces_caps()` is false, and only `max_requests` (as `--max-turns`) and the wall cap reach Vibe.
//!
//! How a run ended (vibe/app_server/run_export.py, `RunOutcome`): exit 0 `finished`; 1 `usage_error` /
//! `config_error`; 2 `infrastructure_failure`; 3 `turn_limit`, `token_limit`, `price_limit`,
//! `deadline`, `terminated`, `length`, `refusal`; 4 `aborted`. A failed model call puts a
//! `TurnErrorCode` in `error.code` (vibe/app_server/_unified_harness_backend_adapter.py
//! `_harness_turn_error_code`): HTTP 429 after Vibe's own retries is `rate_limit`, HTTP 402 (the
//! plan allowance spent, pay-as-you-go off) is `usage_limit`, and a 402 from a stream failure keeps the
//! harness code `model_billing_denied` (mistralai_vibe_local_harness/vibe/_completion.py
//! `_stream_failure`). A refused key is `invalid_api_key` (seen with a bogus key: exit 1,
//! `config_error`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Datelike, TimeZone, Utc};
use kads_core::config::Price;
use kads_core::model::WindowKind;
use regex::Regex;
use serde_json::Value;

use crate::adapter::{Adapter, CommandSpec, StreamState};
use crate::types::{AccountProof, AdapterError, Caps, Outcome, SessionRequest, StopReason, Usage};
use crate::{
    account_env, around, last_chars, optional_account, parse_json, plan_limit, price_usd, session_argv, template_vars,
    transient_hit, u64_field,
};

/// Appended to the provider command when it has no placeholders of its own. `{session_out}` is the
/// `--output-dir` (`<run>/vibe`); a bare `-p` takes the prompt from stdin.
const DEFAULT_TAIL: [&str; 14] = [
    "--workdir",
    "{cwd}",
    "--trust",
    "--output",
    "streaming",
    "--output-dir",
    "{session_out}",
    "--model",
    "{model}",
    "--thinking",
    "{effort}",
    "--resume",
    "{resume}",
    "-p",
];

/// Tools no headless session gets: nobody can answer a question.
const DENIED_ALWAYS: [&str; 1] = ["ask_user_question"];
/// Tools a read-only session (a reviewer) does not get. Bash stays (git, build, tests): the jail
/// binds the worktree read-only.
const DENIED_READ_ONLY: [&str; 2] = ["write_file", "edit"];

/// The directory under the run directory that `--output-dir` names.
pub const EXPORT_DIR: &str = "vibe";
/// The file Vibe writes there on every exit.
pub const EXPORT_FILE: &str = "export.json";

/// Seconds Vibe's own `--time-limit` stays inside the wall cap, so it stops and writes its export
/// before the runner kills it.
const TIME_LIMIT_MARGIN_S: u64 = 60;

/// How much of the log tail is searched when there is no export.
const LIMIT_WINDOW_CHARS: usize = 3000;

#[derive(Debug, Clone, Default)]
pub struct VibeAdapter {
    /// The model's price per million tokens. Used when the export reports no cost: Vibe prices only
    /// its built-in models, and a catalog model (DeepSeek on Mistral) exports `cost_usd: 0.0` although
    /// the plan allowance is charged at Mistral's list price.
    pub price: Option<Price>,
}

impl VibeAdapter {
    pub fn with_price(price: Price) -> Self {
        VibeAdapter { price: Some(price) }
    }
}

impl Adapter for VibeAdapter {
    fn id(&self) -> &str {
        "vibe"
    }

    fn enforces_caps(&self) -> bool {
        false
    }

    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
        optional_account(req)
    }

    fn command(&self, req: &SessionRequest) -> CommandSpec {
        let out_dir = export_dir(&req.run_dir);
        let effort = req.effort.map(|e| e.to_string()).unwrap_or_default();
        let mut vars = template_vars(req, effort, &out_dir);
        // A resumed session keeps its model and thinking level: Vibe refuses `--model` on a resume
        // ("--model only applies to a new session", exit 1; seen 2026-11-23), so both pairs drop out.
        if req.resume.is_some() {
            vars.model.clear();
            vars.effort.clear();
        }

        let mut shaped = req.clone();
        let mut own = vec!["--auto-approve".to_string()];
        let denied = DENIED_ALWAYS.iter().chain(if req.write { [].iter() } else { DENIED_READ_ONLY.iter() });
        for tool in denied {
            own.push("--disabled-tools".to_string());
            own.push(tool.to_string());
        }
        if let Some(n) = req.caps.max_requests.filter(|n| *n > 0) {
            own.push("--max-turns".to_string());
            own.push(n.to_string());
        }
        if req.caps.wall_s > 2 * TIME_LIMIT_MARGIN_S {
            own.push("--time-limit".to_string());
            own.push((req.caps.wall_s - TIME_LIMIT_MARGIN_S).to_string());
        }
        own.extend(shaped.extra_args);
        shaped.extra_args = own;
        let (program, args) = session_argv(&shaped, &vars, &DEFAULT_TAIL);

        let mut env = account_env(req);
        env.remove("CLAUDE_CONFIG_DIR");
        if let Some(acc) = req.account.as_ref().filter(|a| !a.config_dir.as_os_str().is_empty()) {
            env.insert("VIBE_HOME".to_string(), acc.config_dir.display().to_string());
        }
        env.insert("VIBE_TEST_DISABLE_KEYRING".to_string(), "1".to_string());

        CommandSpec {
            program,
            args,
            env,
            stdin: req.prompt.clone(),
        }
    }

    fn on_line(&self, line: &str, st: &mut StreamState, _caps: &Caps) -> Option<StopReason> {
        let v = parse_json(line)?;
        if let Some(id) = v.get("sessionId").and_then(Value::as_str) {
            if st.session_id.is_none() {
                st.session_id = Some(id.to_string());
            }
        }
        // The answer is the last assistant message: each line is a whole entry, so it replaces the last.
        if let Some(text) = assistant_text(&v) {
            st.last_text = text;
        }
        None
    }

    fn after_exit(&self, req: &SessionRequest, rc: i32, st: &mut StreamState) {
        let path = export_dir(&req.run_dir).join(EXPORT_FILE);
        let Some(export) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return;
        };
        apply_export(&export, self.price.as_ref(), st);
        st.limit_hint = export_outcome(&export, rc, req.caps.wall_s, Utc::now());
    }

    fn detect_limit(&self, rc: i32, st: &StreamState, log_tail: &str, _elapsed_s: u64, _caps: &Caps) -> Option<Outcome> {
        if st.limit_hint.is_some() {
            return st.limit_hint.clone();
        }
        if rc == 0 {
            return None;
        }
        // No export (Vibe killed before it could write one): Vibe's own `Error: ...` line.
        let window = last_chars(log_tail, LIMIT_WINDOW_CHARS);
        if let Some(m) = budget_re().find(window) {
            let said = around(window, m.start(), m.end(), 300).trim();
            return Some(budget_limit(said, Utc::now()));
        }
        if let Some(m) = rate_limit_re().find(window) {
            let said = around(window, m.start(), m.end(), 200).trim();
            return Some(rate_limited(said));
        }
        transient_hit(rc, log_tail)
    }

    /// A refused key, with nothing spent: Vibe prints "Error: Invalid API key (from env var
    /// MISTRAL_API_KEY). ..." on stderr (and `invalid_api_key` in the export; seen with a bogus key).
    fn auth_failure(&self, rc: i32, st: &StreamState, log_tail: &str) -> Option<String> {
        if rc == 0 || st.usage.total_tokens() > 0 {
            return None;
        }
        auth_re().find(last_chars(log_tail, LIMIT_WINDOW_CHARS)).map(|m| m.as_str().trim().to_string())
    }
}

/// `<run>/vibe`, the directory `--output-dir` names.
pub fn export_dir(run_dir: &Path) -> PathBuf {
    run_dir.join(EXPORT_DIR)
}

/// The text of an assistant message entry (`type: message`, `role: assistant`), its text parts joined.
fn assistant_text(v: &Value) -> Option<String> {
    if v.get("type").and_then(Value::as_str) != Some("message") || v.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let parts = v.get("content")?.as_array()?;
    let text: String = parts
        .iter()
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

/// Usage of one export record (the run's own `usage`, or a subagent's): Vibe's `input_tokens`
/// includes the cached part, KADS counts it as `cache_read`.
fn usage_of(record: &Value) -> Usage {
    let u = record.get("usage");
    let input = u64_field(u, "input_tokens");
    let cached = u64_field(u, "cached_input_tokens").min(input);
    Usage {
        requests: u32::try_from(record.get("steps").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(u32::MAX),
        input: input - cached,
        output: u64_field(u, "output_tokens"),
        cache_read: cached,
        cache_write: 0,
        peak_ctx: 0,
        cost_usd: record.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0),
    }
}

/// Fill `st.usage` and the session id from an export: the run's own usage plus its subagents' (the
/// run's figures leave them out). When the export prices nothing (a catalog model), the cost comes
/// from `price`.
pub fn apply_export(export: &Value, price: Option<&Price>, st: &mut StreamState) {
    let mut total = usage_of(export);
    for sub in export.get("subagents").and_then(Value::as_array).into_iter().flatten() {
        let u = usage_of(sub);
        total.requests = total.requests.saturating_add(u.requests);
        total.input = total.input.saturating_add(u.input);
        total.output = total.output.saturating_add(u.output);
        total.cache_read = total.cache_read.saturating_add(u.cache_read);
        total.cost_usd += u.cost_usd;
    }
    if total.cost_usd <= 0.0 {
        if let Some(price) = price {
            total.cost_usd = price_usd(price, &total);
        }
    }
    if total.total_tokens() > 0 || total.requests > 0 {
        st.usage = total;
    }
    if let Some(id) = export.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        st.session_id = Some(id.to_string());
    }
}

/// How the run ended, as an outcome that overrides the runner's default; `None` keeps the default
/// (`Completed`, or `Refused` for a quick failure that spent nothing: a bad flag, an unknown model).
pub fn export_outcome(export: &Value, rc: i32, wall_s: u64, now: DateTime<Utc>) -> Option<Outcome> {
    let outcome = export.get("outcome").and_then(Value::as_str).unwrap_or("");
    let error = export.get("error");
    let code = error.and_then(|e| e.get("code")).and_then(Value::as_str).unwrap_or("");
    let message = error.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or("").trim();
    match code {
        "usage_limit" | "model_billing_denied" => return Some(budget_limit(message, now)),
        "rate_limit" => return Some(rate_limited(message)),
        _ => {}
    }
    match outcome {
        // Vibe's own `--time-limit` (set inside the wall cap) ran out: what the runner's wall timeout
        // would have said.
        "deadline" => Some(Outcome::Stalled { reason: StopReason::WallTimeout { secs: wall_s } }),
        // `--max-turns` (the max_requests cap): the session ran and was stopped, an attempt.
        "turn_limit" => {
            let cap = export.pointer("/limits/max_turns").and_then(Value::as_u64).unwrap_or(0);
            Some(Outcome::Killed { reason: StopReason::RequestCap { cap: u32::try_from(cap).unwrap_or(u32::MAX) } })
        }
        "infrastructure_failure" | "aborted" => {
            let what = if message.is_empty() { outcome.to_string() } else { message.chars().take(240).collect() };
            Some(Outcome::Transient { reason: format!("exit {rc}: {what}") })
        }
        // D-176: a run that failed because the network is down is not an attempt, whatever outcome
        // name the export gives it.
        _ if rc != 0 => crate::network_re()
            .find(message)
            .map(|m| Outcome::Transient { reason: format!("exit {rc}: network unreachable: {}", m.as_str()) }),
        _ => None,
    }
}

/// The plan allowance is spent (HTTP 402, pay-as-you-go off). The allowance is monthly and resets at
/// the start of the next month (UTC, `reset_at` of /v1/billing/budget); a reset the message names wins.
fn budget_limit(message: &str, now: DateTime<Utc>) -> Outcome {
    let reason = format!("Mistral Vibe plan allowance spent: {}", message.chars().take(240).collect::<String>());
    match plan_limit(reason.clone(), message) {
        Outcome::Limit { reason, until, window } => Outcome::Limit {
            reason,
            until: until.or_else(|| Some(next_month_start(now))),
            window: window.or(Some(WindowKind::Monthly)),
        },
        other => other,
    }
}

/// A 429 that outlasted Vibe's own retries: a short rest, the `Retry-After` when the message has one.
fn rate_limited(message: &str) -> Outcome {
    Outcome::Limit {
        reason: format!("rate limited (429): {}", message.chars().take(200).collect::<String>()),
        until: kads_core::limit_text::retry_after(message).map(|d| Utc::now() + d),
        window: None,
    }
}

/// 00:00 UTC on the first day of the month after `now`.
pub fn next_month_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let (y, m) = if now.month() == 12 { (now.year() + 1, 1) } else { (now.year(), now.month() + 1) };
    Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0).single().unwrap_or(now)
}

fn budget_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b402\b|payment required|usage_limit|model_billing_denied|no credit left|budget (?:exceeded|exhausted|reached)")
            .expect("vibe budget regex")
    })
}

fn rate_limit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b429\b|too many requests|rate limit exceeded|\brate_limit\b").expect("vibe rate limit regex"))
}

fn auth_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(invalid api key|invalid_api_key|401 unauthorized)[^\n]*").expect("vibe auth regex"))
}
