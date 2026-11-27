//! The `codex` adapter: drives the luna-exec wrapper for the Codex CLI (area 06 section 2c).
//!
//! Launch: `<provider.command> -C <cwd> -o <out.md> --effort <effort> [--read-only] -`
//! with the prompt on stdin and `LUNA_MODEL=<model>` in the environment.
//!
//! Limits of this harness: sessions cannot be resumed (`resumable()` is false), and the
//! wrapper gives no per-request stream, so `context_cap` and `max_requests` cannot be
//! enforced (`enforces_caps()` is false). Callers must refuse profiles that set them.
//!
//! Token usage (D-157): the CLI's log ends with one number, `tokens used N`, which is the session's
//! total *less its cached input* and has no output share, so every Codex session used to record
//! `output_tokens = 0` and no cache reads. After the session, [`CodexAdapter::after_exit`] reads the
//! session's rollout file instead (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*-<session id>.jsonl`,
//! the session id is printed in the log header): its last `token_count` event has the whole split
//! (`input_tokens`, `cached_input_tokens`, `output_tokens`), and the largest `last_token_usage` is the
//! peak context. Without a rollout, `usage_from_log` (the log's number, all as input) is the fallback.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;

use crate::adapter::{Adapter, CommandSpec, StreamState};
use crate::types::{AccountProof, AdapterError, Caps, Outcome, SessionRequest, StopReason, Usage};
use kads_core::limit_text::LimitKind;

use crate::{account_env, around, last_chars, optional_account, plan_limit, session_argv, template_vars};

/// Appended to the provider command when it has no placeholders of its own.
const DEFAULT_TAIL: [&str; 8] = [
    "-C",
    "{cwd}",
    "-o",
    "{out}",
    "--effort",
    "{effort}",
    "{readonly_flag}",
    "-",
];

/// Effort used when the request names none (area 06 section 2c).
const DEFAULT_EFFORT: &str = "max";

/// How much of the log tail is searched for a usage-limit message.
const LIMIT_WINDOW_CHARS: usize = 3000;

#[derive(Debug, Clone, Copy, Default)]
pub struct CodexAdapter;

impl Adapter for CodexAdapter {
    fn id(&self) -> &str {
        "codex"
    }

    fn resumable(&self) -> bool {
        false
    }

    fn enforces_caps(&self) -> bool {
        false
    }

    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
        optional_account(req)
    }

    fn command(&self, req: &SessionRequest) -> CommandSpec {
        let session_out = req.run_dir.join("codex-session.json");
        let effort = req
            .effort
            .map(|e| e.to_string())
            .unwrap_or_else(|| DEFAULT_EFFORT.to_string());
        let vars = template_vars(req, effort, &session_out);

        // The direct `codex` CLI takes the session's MCP server as `-c mcp_servers.kads.*` overrides,
        // read from the file the MCP writer made (`KADS_CODEX_MCP_CONFIG`). The luna-exec wrapper is left
        // as it was (it rejects `-c`).
        let direct = req
            .command
            .first()
            .and_then(|p| std::path::Path::new(p).file_name())
            .is_some_and(|n| n == "codex");
        let mcp_args = if direct { req.env.get("KADS_CODEX_MCP_CONFIG").map(|f| mcp_overrides(f)).unwrap_or_default() } else { Vec::new() };
        let (program, args) = if mcp_args.is_empty() {
            session_argv(req, &vars, &DEFAULT_TAIL)
        } else {
            let mut with_mcp = req.clone();
            with_mcp.extra_args.extend(mcp_args);
            session_argv(&with_mcp, &vars, &DEFAULT_TAIL)
        };

        let mut env: BTreeMap<String, String> = account_env(req);
        env.insert("LUNA_MODEL".to_string(), req.model.clone());
        // The account's directory is the Codex home (its login and state), when the account names one.
        if let Some(acc) = req.account.as_ref().filter(|a| !a.config_dir.as_os_str().is_empty()) {
            env.insert("CODEX_HOME".to_string(), acc.config_dir.display().to_string());
        }

        CommandSpec {
            program,
            args,
            env,
            stdin: req.prompt.clone(),
        }
    }

    /// The stream carries no per-request usage, so nothing is counted here.
    fn on_line(&self, _line: &str, _st: &mut StreamState, _caps: &Caps) -> Option<StopReason> {
        None
    }

    /// D-157: the session's usage from its rollout file, with the input, cache and output split.
    fn after_exit(&self, req: &SessionRequest, _rc: i32, st: &mut StreamState) {
        let Ok(log) = std::fs::read_to_string(req.run_dir.join("session.log")) else { return };
        let Some(id) = session_id_of(&log) else { return };
        if st.session_id.is_none() {
            st.session_id = Some(id.clone());
        }
        let home = codex_home(req);
        let Some(path) = find_rollout(&home, &id, chrono::Utc::now()) else { return };
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        if let Some(usage) = usage_from_rollout(&text) {
            st.usage = usage;
        }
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
        // Deliberately no bare "rate limit": a failing test named test_rate_limit is not a
        // usage limit (area 06 P3).
        let window = last_chars(log_tail, LIMIT_WINDOW_CHARS);
        // D-109: the whole message, so its reset ("try again at Nov 22nd, 2026 9:54 PM") is kept.
        if let Some(m) = limit_re().find(window) {
            let said = around(window, m.start(), m.end(), 300).trim();
            return Some(minute_reset(plan_limit(said.chars().take(300).collect(), said), chrono::Utc::now()));
        }
        // D-176: the network is down ("dns error: failed to lookup address information", "error
        // sending request for url"): not an attempt.
        if let Some(o) = crate::network_hit(rc, window) {
            return Some(o);
        }
        // An error line about a rate limit or an overload, with no plan words.
        let err = error_line_re().find_iter(window).last()?;
        let said = err.as_str().trim();
        match kads_core::limit_text::classify(said)? {
            LimitKind::Plan => Some(minute_reset(plan_limit(said.chars().take(300).collect(), said), chrono::Utc::now())),
            LimitKind::RateLimit => Some(Outcome::Limit {
                reason: format!("rate limited: {}", said.chars().take(200).collect::<String>()),
                until: kads_core::limit_text::retry_after(said).map(|d| chrono::Utc::now() + d),
                window: None,
            }),
            LimitKind::Overloaded => Some(Outcome::Transient { reason: format!("exit {rc}: {}", said.chars().take(200).collect::<String>()) }),
        }
    }

    /// A refused Codex login: a failed run whose tail names the login (401, an expired or reused
    /// refresh token, "not logged in").
    fn auth_failure(&self, rc: i32, st: &StreamState, log_tail: &str) -> Option<String> {
        if rc == 0 || st.usage.total_tokens() > 0 {
            return None;
        }
        auth_re().find(last_chars(log_tail, LIMIT_WINDOW_CHARS)).map(|m| m.as_str().to_string())
    }
}

/// Seconds added to a Codex reset time: the CLI names it to the minute ("try again at 10:45 AM").
const RESET_SLACK_S: i64 = 60;
/// Least rest after a Codex limit whose named reset has already come: the window has not turned yet.
const PAST_RESET_REST_S: i64 = 90;

/// D-157: the reset of a Codex plan limit, made safe to wait for. The CLI names it to the minute, and
/// at a window's turn it still refuses for some seconds after hh:mm:00 (2026-11-24 10:45: refused at
/// 10:45:09 and 10:45:25, served at 10:45:41). Read as given, a refusal after hh:mm:00 got a block that
/// had already expired, so the next dispatch tick started another session that was refused again.
/// The reset is moved to the end of its minute, and a reset that is not at least a minute away
/// becomes `now` + 90 s.
pub fn minute_reset(outcome: Outcome, now: chrono::DateTime<chrono::Utc>) -> Outcome {
    match outcome {
        Outcome::Limit { reason, until: Some(t), window } => {
            let until = if t <= now + chrono::Duration::seconds(RESET_SLACK_S) {
                now + chrono::Duration::seconds(PAST_RESET_REST_S)
            } else {
                t + chrono::Duration::seconds(RESET_SLACK_S)
            };
            Outcome::Limit { reason, until: Some(until), window }
        }
        other => other,
    }
}

/// The session id the CLI prints in its log header (`session id: <uuid>`).
pub fn session_id_of(log: &str) -> Option<String> {
    log.lines().take(40).find_map(|l| {
        let id = l.trim().strip_prefix("session id:")?.trim();
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| id.to_string())
    })
}

/// The Codex home of a session: the account's directory, else `CODEX_HOME` in its environment, else
/// `~/.codex`.
fn codex_home(req: &SessionRequest) -> std::path::PathBuf {
    if let Some(acc) = req.account.as_ref().filter(|a| !a.config_dir.as_os_str().is_empty()) {
        return acc.config_dir.clone();
    }
    if let Some(home) = req.env.get("CODEX_HOME").filter(|h| !h.is_empty()) {
        return std::path::PathBuf::from(home);
    }
    std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default().join(".codex")
}

/// The rollout file of session `id` under `home`: `sessions/YYYY/MM/DD/rollout-*-<id>.jsonl`, looked
/// for in the day folders from two days before `now` to the day after (the CLI names the folder by
/// its local date when the session started).
pub fn find_rollout(home: &std::path::Path, id: &str, now: chrono::DateTime<chrono::Utc>) -> Option<std::path::PathBuf> {
    let suffix = format!("-{id}.jsonl");
    (-2..=1).rev().find_map(|days| {
        let day = (now + chrono::Duration::days(days)).date_naive();
        let dir = home.join("sessions").join(day.format("%Y/%m/%d").to_string());
        std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix))
        })
    })
}

/// Usage from a rollout's `token_count` events: the last `total_token_usage` (input less its cached
/// part, the cached part as cache reads, output), the largest `last_token_usage` as the peak context,
/// and one request per event that moved the total. `None` when the rollout has no counted event.
pub fn usage_from_rollout(text: &str) -> Option<Usage> {
    let mut last_total: Option<serde_json::Value> = None;
    let mut last_seen_total = None;
    let mut requests = 0u32;
    let mut peak = 0u64;
    for line in text.lines() {
        if !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(info) = v.pointer("/payload/info").filter(|i| i.is_object()) else { continue };
        let num = |o: Option<&serde_json::Value>, k: &str| o.and_then(|o| o.get(k)).and_then(serde_json::Value::as_u64).unwrap_or(0);
        let last = info.get("last_token_usage");
        peak = peak.max(num(last, "input_tokens") + num(last, "output_tokens"));
        if let Some(total) = info.get("total_token_usage").filter(|t| t.is_object()) {
            let sum = num(Some(total), "total_tokens");
            if last_seen_total != Some(sum) {
                requests += 1;
                last_seen_total = Some(sum);
            }
            last_total = Some(total.clone());
        }
    }
    let total = last_total?;
    let num = |k: &str| total.get(k).and_then(serde_json::Value::as_u64).unwrap_or(0);
    let cached = num("cached_input_tokens");
    Some(Usage {
        requests,
        input: num("input_tokens").saturating_sub(cached),
        output: num("output_tokens"),
        cache_read: cached,
        cache_write: num("cache_write_input_tokens"),
        peak_ctx: peak,
        cost_usd: 0.0,
    })
}

/// `-c` overrides for every key of the `[mcp_servers.*]` tables in the Codex MCP file at `path`, each
/// value written back as TOML. Empty when the file cannot be read or parsed.
pub fn mcp_overrides(path: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(doc) = text.parse::<toml::Table>() else { return Vec::new() };
    let Some(servers) = doc.get("mcp_servers").and_then(|v| v.as_table()) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, server) in servers {
        let Some(table) = server.as_table() else { continue };
        for (key, value) in table {
            out.push("-c".to_string());
            out.push(format!("mcp_servers.{name}.{key}={}", inline_toml(value)));
        }
    }
    out
}

/// A TOML value on one line (tables inline), as `-c key=value` takes it.
fn inline_toml(value: &toml::Value) -> String {
    match value {
        toml::Value::Table(t) => {
            let parts: Vec<String> = t.iter().map(|(k, v)| format!("{} = {}", inline_key(k), inline_toml(v))).collect();
            format!("{{ {} }}", parts.join(", "))
        }
        toml::Value::Array(a) => format!("[{}]", a.iter().map(inline_toml).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}

fn inline_key(key: &str) -> String {
    if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        key.to_string()
    } else {
        toml::Value::String(key.to_string()).to_string()
    }
}

/// A line the CLI prints for an error (`ERROR: ...`, `stream error: ...`).
fn error_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?im)^\s*(?:\[[^\]]*\]\s*)?(?:error|stream error)\b[^\n]*$").expect("codex error line regex"))
}

fn auth_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(401 unauthorized|not logged in|refresh_token_reused|refresh token (was already used|has expired|is invalid)|token_expired|please (re-?)?log ?in|codex login)[^\n]*")
            .expect("codex auth regex")
    })
}

/// Usage from a finished codex log: the number after the last `tokens used` line.
/// Counted as one request with all of it as input, since the wrapper reports no split.
///
/// The CLI prints the label on stderr and the number on stdout, and the final message on stdout too,
/// so the session log can interleave them (`tokens used`, the answer, then the number; seen with
/// codex-cli 0.169.0): the first all-digit line within the next few lines is the count.
pub fn usage_from_log(log: &str) -> Option<Usage> {
    let lines: Vec<&str> = log.lines().collect();
    let at = lines.iter().rposition(|l| l.trim() == "tokens used")?;
    let digits = lines[at + 1..]
        .iter()
        .take(6)
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_digit() || c == ','))?;
    let input: u64 = digits.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().ok()?;
    Some(Usage {
        requests: 1,
        input,
        ..Usage::default()
    })
}

fn limit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(you['’]ve hit your usage limit|usage limit reached|hit your limit)")
            .expect("codex limit regex")
    })
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn the_mcp_file_becomes_inline_overrides() {
        let dir = std::env::temp_dir().join(format!("kads-codex-mcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("codex-config.toml");
        std::fs::write(&file, "[mcp_servers.kads]\ncommand = \"/opt/kads\"\nargs = [\"mcp\", \"--stdio\"]\nenv = { KADS_SESSION = \"tok\" }\n").unwrap();
        let args = mcp_overrides(file.to_str().unwrap());
        assert_eq!(
            args,
            vec![
                "-c", "mcp_servers.kads.args=[\"mcp\", \"--stdio\"]",
                "-c", "mcp_servers.kads.command=\"/opt/kads\"",
                "-c", "mcp_servers.kads.env={ KADS_SESSION = \"tok\" }",
            ]
        );
        assert!(mcp_overrides("/definitely/not/here.toml").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_codex_reset_that_has_come_is_waited_for_not_retried_at_once() {
        use chrono::TimeZone;
        let now = chrono::Utc.with_ymd_and_hms(2026, 11, 24, 10, 45, 9).unwrap();
        let limit = |until| Outcome::Limit { reason: "hit your usage limit".into(), until, window: None };
        // "try again at 10:45 AM", refused at 10:45:09: wait 90 s, not 0.
        let got = minute_reset(limit(Some(chrono::Utc.with_ymd_and_hms(2026, 11, 24, 10, 45, 0).unwrap())), now);
        assert!(matches!(got, Outcome::Limit { until: Some(u), .. } if u == now + chrono::Duration::seconds(90)), "{got:?}");
        // A reset hours away: the end of its minute.
        let later = chrono::Utc.with_ymd_and_hms(2026, 11, 24, 15, 45, 0).unwrap();
        let got = minute_reset(limit(Some(later)), now);
        assert!(matches!(got, Outcome::Limit { until: Some(u), .. } if u == later + chrono::Duration::seconds(60)), "{got:?}");
        // No reset named, or not a limit: unchanged.
        assert!(matches!(minute_reset(limit(None), now), Outcome::Limit { until: None, .. }));
        assert!(matches!(minute_reset(Outcome::Completed { rc: 0 }, now), Outcome::Completed { rc: 0 }));
    }

    /// D-157: two token_count events as codex-cli 0.170.0 writes them (the second is the 2026-11-24
    /// train-sol session 1474, whose log said only "tokens used 111,671").
    const ROLLOUT: &str = concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01a20d29-955a-72a2-8dd9-c5feac370138\"}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":3251456,\"cached_input_tokens\":3151744,\"cache_write_input_tokens\":0,\"output_tokens\":11411,\"reasoning_output_tokens\":2461,\"total_tokens\":3262867},\"last_token_usage\":{\"input_tokens\":96000,\"cached_input_tokens\":95000,\"output_tokens\":300,\"total_tokens\":96300}}}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":3345714,\"cached_input_tokens\":3245568,\"cache_write_input_tokens\":0,\"output_tokens\":11525,\"reasoning_output_tokens\":2461,\"total_tokens\":3357239},\"last_token_usage\":{\"input_tokens\":94258,\"cached_input_tokens\":93824,\"output_tokens\":114,\"total_tokens\":94372}}}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":3345714,\"cached_input_tokens\":3245568,\"cache_write_input_tokens\":0,\"output_tokens\":11525,\"reasoning_output_tokens\":2461,\"total_tokens\":3357239},\"last_token_usage\":{\"input_tokens\":94258,\"cached_input_tokens\":93824,\"output_tokens\":114,\"total_tokens\":94372}}}}\n",
    );

    #[test]
    fn the_rollout_gives_the_input_cache_and_output_split() {
        let u = usage_from_rollout(ROLLOUT).expect("usage");
        // input less its cached part + output = the number the log printed (111,671).
        assert_eq!(u.input + u.output, 111_671);
        assert_eq!(u.input, 100_146);
        assert_eq!(u.output, 11_525, "output tokens are no longer 0");
        assert_eq!(u.cache_read, 3_245_568);
        assert_eq!(u.peak_ctx, 96_300, "the largest single request is the peak context");
        assert_eq!(u.requests, 2, "a repeated total is not another request");
        assert_eq!(usage_from_rollout("{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null}}"), None);
    }

    #[test]
    fn after_exit_reads_the_rollout_of_the_session_the_log_names() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let home = dir.path().join("codex-home");
        std::fs::create_dir_all(&run).unwrap();
        let id = "01a20d29-955a-72a2-8dd9-c5feac370138";
        std::fs::write(run.join("session.log"), format!("OpenAI Codex v0.170.0\n--------\nmodel: gpt-6.2-sol\nsession id: {id}\n--------\ntokens used\n111,671\n")).unwrap();
        let day = home.join("sessions").join(chrono::Utc::now().date_naive().format("%Y/%m/%d").to_string());
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join(format!("rollout-2026-11-24T10-45-58-{id}.jsonl")), ROLLOUT).unwrap();
        let mut req = crate::types::SessionRequest {
            unit: "u".into(),
            lane: "l".into(),
            role: kads_core::model::LaneRole::Fix,
            purpose: "p".into(),
            model: "gpt-6.2-sol".into(),
            effort: None,
            prompt: String::new(),
            cwd: run.clone(),
            run_dir: run.clone(),
            write: false,
            resume: None,
            account: None,
            caps: Caps::default(),
            env: BTreeMap::new(),
            command: Vec::new(),
            tools: None,
            extra_args: Vec::new(),
            sandbox_prefix: Vec::new(),
            env_allow: None,
            duet: None,
        };
        req.env.insert("CODEX_HOME".into(), home.display().to_string());
        let mut st = StreamState::default();
        CodexAdapter.after_exit(&req, 0, &mut st);
        assert_eq!(st.usage.output, 11_525);
        assert_eq!(st.session_id.as_deref(), Some(id));
        // No rollout: nothing is set, and the log fallback (runners.rs CodexUsage) applies.
        let mut st = StreamState::default();
        req.env.insert("CODEX_HOME".into(), dir.path().join("none").display().to_string());
        CodexAdapter.after_exit(&req, 0, &mut st);
        assert_eq!(st.usage, Usage::default());
        assert_eq!(session_id_of("no header"), None);
    }

    #[test]
    fn the_count_is_read_when_the_answer_lands_between_label_and_number() {
        let log = "codex\nKADS-LANE-OK\ntokens used\nKADS-LANE-OK\n2,319\n";
        assert_eq!(usage_from_log(log).map(|u| u.input), Some(2319));
        let plain = "tokens used\n3,288\n";
        assert_eq!(usage_from_log(plain).map(|u| u.input), Some(3288));
        assert_eq!(usage_from_log("tokens used\nno number here\n"), None);
        assert_eq!(usage_from_log("nothing"), None);
    }
}
