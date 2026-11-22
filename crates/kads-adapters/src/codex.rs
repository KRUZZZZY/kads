//! The `codex` adapter: drives the luna-exec wrapper for the Codex CLI (area 06 section 2c).
//!
//! Launch: `<provider.command> -C <cwd> -o <out.md> --effort <effort> [--read-only] -`
//! with the prompt on stdin and `LUNA_MODEL=<model>` in the environment.
//!
//! Limits of this harness: sessions cannot be resumed (`resumable()` is false), and the
//! wrapper gives no per-request stream, so `context_cap` and `max_requests` cannot be
//! enforced (`enforces_caps()` is false). Callers must refuse profiles that set them.
//! Token usage is only printed at the end of the log; `usage_from_log` reads it.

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
            return Some(plan_limit(said.chars().take(300).collect(), said));
        }
        // An error line about a rate limit or an overload, with no plan words.
        let err = error_line_re().find_iter(window).last()?;
        let said = err.as_str().trim();
        match kads_core::limit_text::classify(said)? {
            LimitKind::Plan => Some(plan_limit(said.chars().take(300).collect(), said)),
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
    fn the_count_is_read_when_the_answer_lands_between_label_and_number() {
        let log = "codex\nKADS-LANE-OK\ntokens used\nKADS-LANE-OK\n2,319\n";
        assert_eq!(usage_from_log(log).map(|u| u.input), Some(2319));
        let plain = "tokens used\n3,288\n";
        assert_eq!(usage_from_log(plain).map(|u| u.input), Some(3288));
        assert_eq!(usage_from_log("tokens used\nno number here\n"), None);
        assert_eq!(usage_from_log("nothing"), None);
    }
}
