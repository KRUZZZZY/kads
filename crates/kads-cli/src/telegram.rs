//! Owner chat over Telegram (D-181): `kads telegram serve | once | check`.
//!
//! `serve` long-polls the bot's `getUpdates`. A text message from a user listed in
//! `TELEGRAM_ALLOWED_USERS` becomes a unit of `[telegram] submit_kind` (`kads submit` semantics; the
//! pipeline's manual trigger routes it to a role whose agents fail over by account quota, D-177),
//! with `data.target` = the message and `data.snapshot` = `kads status`, `health` and `agents` text
//! taken at submit time. When the unit is final, the `reply` field of its latest run's
//! `output.json` is sent back to the chat (as a reply to the message). Messages from anyone else
//! are ignored (one `operator` event per unknown sender id per process).
//!
//! `/status` answers at once with the panel headline and the health verdict; `/help` lists the
//! commands. Nothing else is interpreted: every other text goes to an agent.
//!
//! The bot token and every message text go to `curl` on stdin (`--config -`), never in argv, so
//! other processes cannot read them from /proc. State is two kv keys: `telegram.offset` (the next
//! update id) and `telegram.open` (JSON list of units waiting for an answer).

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration as StdDuration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::policy::TelegramCfg;
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_core::timeutil::parse_duration;
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ctx::Ctx;

const ACTOR: &str = "telegram";
const KV_OFFSET: &str = "telegram.offset";
const KV_OPEN: &str = "telegram.open";
/// Telegram's limit is 4096 characters per message; leave room for a "(1/3)" prefix.
const CHUNK: usize = 3900;
/// A message longer than this is cut before it becomes a unit target.
const MAX_TARGET: usize = 6000;
const SNAPSHOT_MAX: usize = 6000;

/// Bot credentials from `[telegram] env_file`.
#[derive(Debug, Clone)]
pub struct Creds {
    pub token: String,
    pub allowed: BTreeSet<i64>,
}

/// One message waiting for its unit to finish.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Open {
    pub unit: String,
    pub chat: i64,
    pub message: i64,
    pub since: DateTime<Utc>,
}

/// A `~/` path under `$HOME`.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Parse `KEY=value` lines (blank lines and `#` comments skipped; one level of matching quotes
/// stripped) into the token and the allowed user ids.
pub fn parse_creds(text: &str) -> Result<Creds> {
    let mut token = None;
    let mut allowed = BTreeSet::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        match key.trim() {
            "TELEGRAM_BOT_TOKEN" if !value.is_empty() => token = Some(value.to_string()),
            "TELEGRAM_ALLOWED_USERS" => {
                for id in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    allowed.insert(id.parse::<i64>().map_err(|_| anyhow!("TELEGRAM_ALLOWED_USERS: '{id}' is not a numeric user id"))?);
                }
            }
            _ => {}
        }
    }
    let token = token.ok_or_else(|| anyhow!("TELEGRAM_BOT_TOKEN is not set"))?;
    if allowed.is_empty() {
        bail!("TELEGRAM_ALLOWED_USERS is empty: the bot would answer nobody");
    }
    Ok(Creds { token, allowed })
}

pub fn load_creds(cfg: &TelegramCfg) -> Result<Creds> {
    let path = expand_home(&cfg.env_file);
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse_creds(&text).with_context(|| format!("in {}", path.display()))
}

/// A string as a double-quoted curl config value.
fn curl_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The curl config for one Bot API call (url with the token, then each form field).
pub fn curl_config(token: &str, method: &str, params: &[(&str, String)]) -> String {
    let mut cfg = format!("url = {}\n", curl_quote(&format!("https://api.telegram.org/bot{token}/{method}")));
    for (k, v) in params {
        cfg.push_str(&format!("data-urlencode = {}\n", curl_quote(&format!("{k}={v}"))));
    }
    cfg
}

/// Call the Bot API; Ok(result) when `ok` is true.
fn api(token: &str, method: &str, params: &[(&str, String)], timeout_s: u64) -> Result<Value> {
    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", &timeout_s.to_string(), "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting curl")?;
    child.stdin.take().context("curl stdin")?.write_all(curl_config(token, method, params).as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("curl {method}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: Value = serde_json::from_slice(&out.stdout).with_context(|| format!("{method}: response is not JSON"))?;
    if v.get("ok").and_then(Value::as_bool) != Some(true) {
        bail!("{method}: {}", v.get("description").and_then(Value::as_str).unwrap_or("not ok"));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// Split `text` into Telegram-sized parts on line boundaries where possible, numbered when more than one.
pub fn chunks(text: &str) -> Vec<String> {
    let text = if text.trim().is_empty() { "(empty answer)" } else { text.trim() };
    let mut parts = Vec::new();
    let mut cur = String::new();
    for line in text.split_inclusive('\n') {
        let mut line = line;
        while cur.chars().count() + line.chars().count() > CHUNK {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            let cut = line.char_indices().nth(CHUNK).map_or(line.len(), |(i, _)| i);
            parts.push(line[..cut].to_string());
            line = &line[cut..];
        }
        cur.push_str(line);
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    let n = parts.len();
    if n > 1 {
        parts = parts.into_iter().enumerate().map(|(i, p)| format!("({}/{n}) {p}", i + 1)).collect();
    }
    parts
}

fn send(token: &str, chat: i64, reply_to: Option<i64>, text: &str) -> Result<()> {
    for (i, part) in chunks(text).into_iter().enumerate() {
        let mut p = vec![("chat_id", chat.to_string()), ("text", part)];
        if let (0, Some(m)) = (i, reply_to) {
            p.push(("reply_to_message_id", m.to_string()));
            p.push(("allow_sending_without_reply", "true".into()));
        }
        api(token, "sendMessage", &p, 30)?;
    }
    Ok(())
}

/// Run this binary with `args` against the same home, at most `secs` seconds; its stdout (cut).
fn self_output(home: &Path, args: &[&str], secs: u64) -> String {
    let Ok(exe) = std::env::current_exe() else { return "(kads binary not found)".into() };
    let Ok(mut child) = Command::new(exe)
        .arg("--home")
        .arg(home)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return format!("(kads {} did not start)", args.join(" "));
    };
    let deadline = Instant::now() + StdDuration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(StdDuration::from_millis(200)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return format!("(kads {} timed out after {secs} s)", args.join(" "));
            }
        }
    }
    let mut s = String::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut s);
    }
    s
}

fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}\n[cut at {max} characters]", &s[..i]),
        None => s.to_string(),
    }
}

/// `kads status`, `health` and `agents`, for the agent to answer from.
fn snapshot(home: &Path) -> String {
    let mut s = String::new();
    for args in [&["status"][..], &["health"], &["agents"]] {
        s.push_str(&format!("$ kads {}\n{}\n", args.join(" "), self_output(home, args, 30).trim_end()));
    }
    cut(&s, SNAPSHOT_MAX)
}

/// The `/status` answer: the panel headline and the health verdict.
fn status_line(home: &Path) -> String {
    let panel = self_output(home, &["status", "--panel"], 30);
    let head = serde_json::from_str::<Value>(panel.trim())
        .ok()
        .and_then(|v| v.pointer("/headline/text").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "KADS status unreadable".into());
    let health = self_output(home, &["health"], 30);
    format!("{head}\n{}", health.lines().next().unwrap_or("").trim())
}

const HELP: &str = "KADS owner chat.\n\
/status  the status line and health verdict, at once\n\
anything else  is sent to an agent (Opus 5.5 on personal, then work, then Terra, then DeepSeek on Vibe: the first whose plan has usage left), which answers here.";

fn load_open(store: &Store) -> Vec<Open> {
    store.kv_get(KV_OPEN).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_open(store: &Store, open: &[Open], now: DateTime<Utc>) -> Result<()> {
    Ok(store.kv_set(KV_OPEN, &serde_json::to_string(open)?, now)?)
}

/// The answer of a final unit: `reply` (else `summary`) of its latest run's `output.json`, or why
/// there is none.
fn answer_of(store: &Store, unit: &str) -> String {
    let runs = store.runs_for_unit(unit).unwrap_or_default();
    let Some(run) = runs.iter().filter(|r| r.run_dir.is_some()).max_by_key(|r| r.started) else {
        return format!("No agent ran for {unit}. `kads task {unit}` has the history.");
    };
    let out = run.run_dir.as_deref().map(|d| Path::new(d).join("output.json"));
    let value = out.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let text = value.as_ref().and_then(|v| v.get("reply").or_else(|| v.get("summary"))).and_then(Value::as_str);
    match text {
        Some(t) if !t.trim().is_empty() => t.to_string(),
        _ => format!(
            "The agent ({}) finished {} without an answer. `kads task {unit}` has the run.",
            run.agent,
            run.outcome.as_deref().unwrap_or(&run.state)
        ),
    }
}

/// Send the answers of finished units and time out the old ones. Returns the open list left.
fn settle(store: &Store, token: &str, open: Vec<Open>, reply_timeout: chrono::Duration, now: DateTime<Utc>) -> Vec<Open> {
    let mut left = Vec::new();
    for o in open {
        let unit = store.get_unit(&o.unit).ok().flatten();
        let text = match &unit {
            None => Some(format!("Unit {} is gone from the store.", o.unit)),
            Some(u) if u.status.is_final() => Some(answer_of(store, &o.unit)),
            Some(u) if now - o.since > reply_timeout => Some(format!(
                "No answer after {} min; {} is {} ({}). I stopped waiting: `kads task {}`.",
                reply_timeout.num_minutes(),
                o.unit,
                u.status.as_str(),
                u.status_reason,
                o.unit
            )),
            Some(_) => None,
        };
        match text {
            Some(t) => {
                if let Err(e) = send(token, o.chat, Some(o.message), &t) {
                    eprintln!("telegram: answer for {} not sent: {e:#}", o.unit);
                    left.push(o); // retried on the next pass
                }
            }
            None => left.push(o),
        }
    }
    left
}

struct Pass<'a> {
    ctx: &'a Ctx,
    unknown_logged: BTreeSet<i64>,
}

impl Pass<'_> {
    /// One poll (`timeout_s` long) and one settle pass. Errors are the poll's; the caller retries.
    fn once(&mut self, timeout_s: u64) -> Result<()> {
        let set: ConfigSet = self.ctx.load_config()?;
        let mut store = self.ctx.open_store(&set)?;
        let tg = set.policy.telegram.clone();
        if !tg.enabled {
            bail!("[telegram] enabled = false in policy.toml");
        }
        let creds = load_creds(&tg)?;
        let reply_timeout = parse_duration(&tg.reply_timeout).map_err(|e| anyhow!("reply_timeout: {e}"))?;
        let home = set.dir.clone();

        let open = settle(&store, &creds.token, load_open(&store), reply_timeout, Utc::now());
        save_open(&store, &open, Utc::now())?;

        let offset: i64 = store.kv_get(KV_OFFSET)?.and_then(|s| s.parse().ok()).unwrap_or(0);
        let params = vec![("offset", offset.to_string()), ("timeout", timeout_s.to_string()), ("allowed_updates", "[\"message\"]".to_string())];
        let updates = api(&creds.token, "getUpdates", &params, timeout_s + 15)?;
        let mut open = load_open(&store);
        for u in updates.as_array().cloned().unwrap_or_default() {
            let now = Utc::now();
            if let Some(id) = u.get("update_id").and_then(Value::as_i64) {
                // Advance first: a message that fails below is not handled twice.
                store.kv_set(KV_OFFSET, &(id + 1).to_string(), now)?;
            }
            let Some(m) = u.get("message") else { continue };
            let from = m.pointer("/from/id").and_then(Value::as_i64).unwrap_or(0);
            let chat = m.pointer("/chat/id").and_then(Value::as_i64).unwrap_or(0);
            let msg_id = m.get("message_id").and_then(Value::as_i64).unwrap_or(0);
            if !creds.allowed.contains(&from) {
                if self.unknown_logged.insert(from) {
                    store.append_event(&EventRecord::new(EventKind::Operator, ACTOR, format!("telegram: message from user {from} ignored (not in TELEGRAM_ALLOWED_USERS)")).at(now))?;
                }
                continue;
            }
            let Some(text) = m.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) else {
                send(&creds.token, chat, Some(msg_id), "Only text messages are understood.")?;
                continue;
            };
            let command = text.split_whitespace().next().unwrap_or("").split('@').next().unwrap_or("");
            match command {
                "/start" | "/help" => send(&creds.token, chat, Some(msg_id), HELP)?,
                "/status" => send(&creds.token, chat, Some(msg_id), &status_line(&home))?,
                _ if open.len() >= tg.max_open as usize => send(
                    &creds.token,
                    chat,
                    Some(msg_id),
                    &format!("Busy: {} question(s) still being answered ({}). Ask again when one is back.", open.len(), open.iter().map(|o| o.unit.as_str()).collect::<Vec<_>>().join(", ")),
                )?,
                _ => {
                    let target = cut(text, MAX_TARGET);
                    let extra = json!({"source": "telegram", "chat": chat, "message": msg_id, "snapshot": snapshot(&home)});
                    match kads_job::pipeline::submit(&mut store, &set, &tg.submit_kind, &target, now, extra) {
                        Ok(id) => {
                            store.append_event(&EventRecord::new(EventKind::Operator, ACTOR, format!("telegram: message submitted as {id}")).at(now).unit(id.clone()))?;
                            open.push(Open { unit: id.clone(), chat, message: msg_id, since: now });
                            save_open(&store, &open, now)?;
                            send(&creds.token, chat, Some(msg_id), &format!("On it ({id})."))?;
                        }
                        Err(e) => send(&creds.token, chat, Some(msg_id), &format!("Could not submit it: {e:#}"))?,
                    }
                }
            }
        }
        save_open(&store, &open, Utc::now())?;
        Ok(())
    }
}

/// `kads telegram serve`: poll until killed. Failures are printed and retried after a pause.
pub fn serve(ctx: &Ctx) -> Result<i32> {
    let mut pass = Pass { ctx, unknown_logged: BTreeSet::new() };
    let mut backoff = 5u64;
    loop {
        let timeout = ctx.load_config().map(|s| s.policy.telegram.poll_timeout_s).unwrap_or(50);
        match pass.once(timeout) {
            Ok(()) => backoff = 5,
            Err(e) => {
                eprintln!("telegram: {e:#}; retrying in {backoff} s");
                std::thread::sleep(StdDuration::from_secs(backoff));
                backoff = (backoff * 2).min(300);
            }
        }
    }
}

/// `kads telegram once`: one non-blocking poll and settle pass.
pub fn once(ctx: &Ctx) -> Result<i32> {
    let mut pass = Pass { ctx, unknown_logged: BTreeSet::new() };
    match pass.once(0) {
        Ok(()) => Ok(0),
        Err(e) => {
            eprintln!("telegram: {e:#}");
            Ok(1)
        }
    }
}

/// `kads telegram check`: config, credentials (never printed), the trigger, and `getMe`.
pub fn check(ctx: &Ctx) -> Result<i32> {
    let set = ctx.load_config()?;
    let tg = &set.policy.telegram;
    println!("enabled: {}", tg.enabled);
    println!("env_file: {}", expand_home(&tg.env_file).display());
    let creds = match load_creds(tg) {
        Ok(c) => c,
        Err(e) => {
            println!("credentials: {e:#}");
            return Ok(1);
        }
    };
    println!("credentials: token set, {} allowed user(s)", creds.allowed.len());
    let trigger = set.pipeline.trigger.iter().any(|t| t.on == "manual" && t.submit.get("kind").and_then(|v| v.as_str()) == Some(tg.submit_kind.as_str()));
    println!("submit kind '{}': {}", tg.submit_kind, if trigger { "has a manual trigger" } else { "NO manual trigger in pipeline.toml" });
    match api(&creds.token, "getMe", &[], 20) {
        Ok(me) => println!("bot: @{}", me.get("username").and_then(Value::as_str).unwrap_or("?")),
        Err(e) => {
            println!("bot: {e:#}");
            return Ok(1);
        }
    }
    Ok(i32::from(!trigger))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_need_a_token_and_numeric_allowed_users() {
        let c = parse_creds("# x\nTELEGRAM_BOT_TOKEN='123:abc'\nexport TELEGRAM_ALLOWED_USERS=\"42, 7\"\nOTHER=1\n").unwrap();
        assert_eq!(c.token, "123:abc");
        assert_eq!(c.allowed, BTreeSet::from([7, 42]));
        assert!(parse_creds("TELEGRAM_ALLOWED_USERS=1\n").is_err());
        assert!(parse_creds("TELEGRAM_BOT_TOKEN=x\n").is_err());
        assert!(parse_creds("TELEGRAM_BOT_TOKEN=x\nTELEGRAM_ALLOWED_USERS=me\n").is_err());
    }

    #[test]
    fn the_curl_config_quotes_every_value() {
        let cfg = curl_config("T0K", "sendMessage", &[("text", "a \"b\"\\c\nd".to_string())]);
        assert_eq!(cfg, "url = \"https://api.telegram.org/botT0K/sendMessage\"\ndata-urlencode = \"text=a \\\"b\\\"\\\\c\\nd\"\n");
    }

    #[test]
    fn long_answers_are_split_and_numbered() {
        assert_eq!(chunks("hi"), vec!["hi".to_string()]);
        assert_eq!(chunks("  "), vec!["(empty answer)".to_string()]);
        let long = "x".repeat(CHUNK * 2 + 10);
        let parts = chunks(&long);
        assert_eq!(parts.len(), 3);
        assert!(parts[0].starts_with("(1/3) "));
        assert!(parts.iter().all(|p| p.chars().count() <= CHUNK + 8));
        let lines = format!("{}\n{}\n", "a".repeat(CHUNK - 5), "b".repeat(20));
        let parts = chunks(&lines);
        assert_eq!(parts.len(), 2);
        assert!(parts[1].ends_with(&"b".repeat(20)));
    }
}
