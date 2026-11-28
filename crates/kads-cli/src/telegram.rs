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
//! D-184: the snapshot binary survives a deploy (`resolve_self_exe`); the snapshot has four capped
//! parts (status, health, agents, train) run side by side, and a part that fails says why; the
//! acknowledgement names the agent the role would pick (or why the lane waits) and the usual time;
//! "typing" is sent for every open question on every pass (the long-poll is cut to 4 s while any
//! is open) and one progress line after 3 minutes; the last 3 exchanges per chat (kv
//! `telegram.history.<chat>`) go to the brief as `data.history`; `/agents` and `/why` answer at once.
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
    /// The question, cut, for the chat history once answered (D-184).
    #[serde(default)]
    pub question: String,
    /// The one progress line was sent (D-184).
    #[serde(default)]
    pub progress_sent: bool,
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

/// The kads binary to run for snapshots and commands (D-184). `exe` is `current_exe()`: after a
/// deploy replaced the file, Linux reports it as `<path> (deleted)`, and spawning that fails. Then
/// the same path without the suffix (the new binary) is used when it exists, else `kads` on PATH.
pub fn resolve_self_exe(exe: Option<PathBuf>, exists: &dyn Fn(&Path) -> bool) -> PathBuf {
    let Some(exe) = exe else { return PathBuf::from("kads") };
    let text = exe.to_string_lossy();
    if let Some(stripped) = text.strip_suffix(" (deleted)") {
        let stripped = PathBuf::from(stripped);
        return if exists(&stripped) { stripped } else { PathBuf::from("kads") };
    }
    if exists(&exe) {
        exe
    } else {
        PathBuf::from("kads")
    }
}

fn self_exe() -> PathBuf {
    resolve_self_exe(std::env::current_exe().ok(), &|p: &Path| p.is_file())
}

/// Run this binary with `args` against the same home, at most `secs` seconds. Ok(stdout) when it
/// printed something (a red `health` exits non-zero and is still an answer); otherwise why not.
fn run_self(home: &Path, args: &[&str], secs: u64) -> std::result::Result<String, String> {
    let exe = self_exe();
    let shown = format!("kads {}", args.join(" "));
    let mut child = match Command::new(&exe)
        .arg("--home")
        .arg(home)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Err(format!("{shown} did not start ({}: {e})", exe.display())),
    };
    // Read both pipes on their own threads so a long output cannot block the child.
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let deadline = Instant::now() + StdDuration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(StdDuration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{shown} timed out after {secs} s"));
            }
        }
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    if out.trim().is_empty() {
        let why = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output");
        return Err(format!("{shown} printed nothing (exit {}): {}", status.code().map_or("signal".into(), |c| c.to_string()), cut(why, 300)));
    }
    Ok(out)
}

/// `run_self`, with the failure as text.
fn self_output(home: &Path, args: &[&str], secs: u64) -> String {
    run_self(home, args, secs).unwrap_or_else(|e| format!("({e})"))
}

fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}\n[cut at {max} characters]", &s[..i]),
        None => s.to_string(),
    }
}

/// The parts of the snapshot: title, arguments, character cap.
const SNAPSHOT_PARTS: &[(&str, &[&str], usize)] = &[
    ("status", &["status"], 2600),
    ("health", &["health"], 1200),
    ("agents working", &["agents"], 2600),
    ("merge train", &["why", "--train"], 1800),
];

/// One snapshot section: its title, the command, and the output or why there is none.
pub fn snapshot_section(title: &str, args: &[&str], max: usize, result: &std::result::Result<String, String>) -> String {
    let body = match result {
        Ok(text) => cut(text.trim_end(), max),
        Err(why) => format!("UNAVAILABLE: {why}"),
    };
    format!("== {title} (kads {}) ==\n{body}\n", args.join(" "))
}

/// `kads status`, `health`, `agents` and `why --train`, run side by side, each capped. A part that
/// fails says so and why; the snapshot is never silently empty.
fn snapshot(home: &Path) -> String {
    let handles: Vec<_> = SNAPSHOT_PARTS
        .iter()
        .map(|(_, args, _)| {
            let home = home.to_path_buf();
            std::thread::spawn(move || run_self(&home, args, 30))
        })
        .collect();
    let mut s = String::new();
    for ((title, args, max), h) in SNAPSHOT_PARTS.iter().zip(handles) {
        let r = h.join().unwrap_or_else(|_| Err("the reader thread panicked".into()));
        s.push_str(&snapshot_section(title, args, *max, &r));
    }
    cut(&s, SNAPSHOT_MAX)
}

/// The `/status` answer: the panel headline and the health verdict.
fn status_line(home: &Path) -> String {
    let head = match run_self(home, &["status", "--panel"], 30) {
        Ok(panel) => serde_json::from_str::<Value>(panel.trim())
            .ok()
            .and_then(|v| v.pointer("/headline/text").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "KADS status: the panel output is not readable".into()),
        Err(e) => format!("KADS status unavailable: {e}"),
    };
    let health = self_output(home, &["health"], 30);
    format!("{head}\n{}", health.lines().next().unwrap_or("").trim())
}

/// `/why <unit|lane|train>`: the explain engine's answer, from this binary.
fn why_answer(set: &ConfigSet, home: &Path, arg: Option<&str>) -> String {
    let Some(arg) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
        return "Usage: /why <unit id | lane name | train>".into();
    };
    let args: Vec<&str> = if arg == "train" {
        vec!["why", "--train"]
    } else if set.lane(arg).is_some() {
        vec!["why", arg]
    } else {
        vec!["why", "--unit", arg]
    };
    cut(self_output(home, &args, 45).trim(), 7000)
}

/// A model id as people say it: `claude-opus-5-5` -> `Opus 5.5`, `gpt-6.1-terra` -> `GPT 6.1 Terra`,
/// `deepseek-v4-1-flash-1017` -> `DeepSeek V4.1 Flash 1017`.
pub fn model_label(model: &str) -> String {
    let m = model.strip_prefix("claude-").unwrap_or(model);
    let mut words: Vec<String> = Vec::new();
    for tok in m.split('-').filter(|t| !t.is_empty()) {
        let numeric = tok.len() <= 2 && tok.chars().all(|c| c.is_ascii_digit());
        let prev_ends_digit = words.last().is_some_and(|w| w.chars().last().is_some_and(|c| c.is_ascii_digit()));
        if numeric && prev_ends_digit && !words.last().is_some_and(|w| w.contains('.')) {
            let last = words.last_mut().expect("checked");
            last.push('.');
            last.push_str(tok);
            continue;
        }
        let word = match tok {
            "gpt" => "GPT".to_string(),
            "deepseek" => "DeepSeek".to_string(),
            "glm" => "GLM".to_string(),
            t => {
                let mut c = t.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
        };
        words.push(word);
    }
    words.join(" ")
}

/// `<model> (<account>)` for an agent of the config, else its name.
fn agent_label(set: &ConfigSet, agent: &str) -> String {
    match set.agent(agent) {
        Some(a) => match (a.runner.model.as_deref(), a.account.as_deref()) {
            (Some(m), Some(acc)) => format!("{} ({acc})", model_label(m)),
            (Some(m), None) => model_label(m),
            _ => agent.to_string(),
        },
        None => agent.to_string(),
    }
}

/// The role a submit kind's manual trigger starts at, and the enabled lanes that serve it.
fn chat_role<'a>(set: &'a ConfigSet, kind: &str) -> Option<(&'a kads_core::config::Role, Vec<String>)> {
    let trigger = set
        .pipeline
        .trigger
        .iter()
        .filter(|t| t.on == "manual")
        .find(|t| t.submit.get("kind").and_then(|v| v.as_str()) == Some(kind))?;
    let step = set.step(trigger.step.as_deref()?)?;
    let role = set.role(&step.role)?;
    let lanes = match &step.lane {
        Some(l) => vec![l.clone()],
        None => set
            .lanes
            .lane
            .iter()
            .filter(|l| l.enabled && l.roles.as_ref().is_some_and(|r| r.iter().any(|n| n == &role.name)))
            .map(|l| l.name.clone())
            .collect(),
    };
    Some((role, lanes))
}

const HELP_HEAD: &str = "KADS owner chat.\n\
/status  the status line and health verdict, at once\n\
/agents  the agents working now (kads agents), at once\n\
/why <unit | lane | train>  why it is (not) moving, from the explain engine, at once\n\
/help  this text\n\n\
Anything else is a question for an agent. I reply at once with who is answering (or why it has to \
wait), show \"typing\" while it works, send one progress line if it takes more than 3 minutes, and \
reply to your message with the answer. The agent sees KADS as it was when you wrote (status, \
health, agents, train), your last 3 questions and answers here, and read-only KADS tools. It \
changes nothing; for a change it tells you the command to run.";

fn help_text(set: &ConfigSet, kind: &str) -> String {
    let order = match chat_role(set, kind) {
        Some((role, _)) if !role.agents.is_empty() => {
            let names: Vec<String> = role.agents.iter().map(|a| agent_label(set, a)).collect();
            format!("\n\nWho answers: the first of {} whose plan has usage left.", names.join(", then "))
        }
        _ => String::new(),
    };
    format!("{HELP_HEAD}{order}")
}

/// What the dispatcher says about the chat lane right now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaneView {
    /// The agent the role would pick, as a label.
    pub agent: Option<String>,
    /// `Some(reason)` when the lane would not start now.
    pub blocked: Option<String>,
}

/// The chat lane's state for `unit` (or for no unit yet): one read-only dispatch tick.
fn lane_view(set: &ConfigSet, store: &Store, kind: &str, unit: &str, now: DateTime<Utc>) -> LaneView {
    let Some((role, lanes)) = chat_role(set, kind) else { return LaneView::default() };
    let Ok((w, plan)) = crate::dispatch_cmds::tick(set, store, now) else { return LaneView::default() };
    let lane_cfg = lanes.first().and_then(|l| set.lane(l));
    let agent = w
        .units
        .iter()
        .find(|u| u.id == unit)
        .and_then(|u| kads_dispatch::select::select_agent(set, role, u, lane_cfg, &w))
        .map(|a| agent_label(set, &a));
    let results: Vec<_> = plan.results.iter().filter(|r| lanes.contains(&r.lane)).collect();
    let starts = plan.starts.iter().any(|s| s.unit == unit) || results.iter().any(|r| r.passed);
    let blocked = if starts || results.is_empty() {
        None
    } else {
        let r = results[0];
        let until = r.until.map(|t| format!(" (clears {} UTC)", t.format("%H:%M"))).unwrap_or_default();
        Some(format!("the {} lane waits at {}: {}{until}", r.lane, r.gate, cut(&r.reason, 300)))
    };
    LaneView { agent, blocked }
}

/// The median minutes of the role's last finished runs, when there are at least 3.
pub fn typical_minutes(durations_s: &[i64]) -> Option<i64> {
    if durations_s.len() < 3 {
        return None;
    }
    let mut d = durations_s.to_vec();
    d.sort_unstable();
    Some(((d[d.len() / 2] + 59) / 60).max(1))
}

fn role_typical_minutes(store: &Store, role: &str) -> Option<i64> {
    let runs = store.recent_runs(400).ok()?;
    let d: Vec<i64> = runs
        .iter()
        .filter(|r| r.role == role && r.state == "done")
        .filter_map(|r| r.finished.map(|f| (f - r.started).num_seconds()))
        .take(10)
        .collect();
    typical_minutes(&d)
}

/// The acknowledgement for a submitted question (D-184).
pub fn ack_text(view: &LaneView, typical_min: Option<i64>, unit: &str) -> String {
    let who = view.agent.as_deref().map_or("an agent".to_string(), |a| a.to_string());
    let usually = match typical_min {
        Some(m) if m <= 1 => "Usually about a minute".to_string(),
        Some(m) => format!("Usually about {m} minutes"),
        None => "Usually 1 to 2 minutes".to_string(),
    };
    match &view.blocked {
        None => format!("Got it, asking {who}. {usually}; I'll reply to this message. (ref: {unit})"),
        Some(reason) => format!(
            "Got it, but it has to wait: {reason}. {who} answers when the lane opens; I'll reply to this message. (ref: {unit})"
        ),
    }
}

/// The one progress line for a question open past [`PROGRESS_AFTER`].
fn progress_text(set: &ConfigSet, store: &Store, kind: &str, o: &Open, now: DateTime<Utc>) -> String {
    let mins = (now - o.since).num_minutes();
    let runs = store.runs_for_unit(&o.unit).unwrap_or_default();
    if let Some(run) = runs.iter().filter(|r| r.state == "running").max_by_key(|r| r.started) {
        let ran = (now - run.started).num_minutes();
        return format!("Still working: {} is running, {ran} min in ({mins} min since your message).", agent_label(set, &run.agent));
    }
    let view = lane_view(set, store, kind, &o.unit, now);
    match view.blocked {
        Some(reason) => format!("Waiting, {mins} min in: {reason}."),
        None => {
            let status = store.get_unit(&o.unit).ok().flatten().map(|u| format!("{} ({})", u.status.as_str(), u.status_reason)).unwrap_or_default();
            format!("Still queued, {mins} min in: no session has started yet; the unit is {status}. It should start at the next dispatch tick.")
        }
    }
}

/// One question and its answer, kept per chat for follow-ups (D-184).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Exchange {
    pub q: String,
    pub a: String,
    pub at: DateTime<Utc>,
}

/// Exchanges kept per chat.
const HISTORY_KEEP: usize = 3;
const HISTORY_Q_MAX: usize = 800;
const HISTORY_A_MAX: usize = 1500;

fn history_key(chat: i64) -> String {
    format!("telegram.history.{chat}")
}

fn load_history(store: &Store, chat: i64) -> Vec<Exchange> {
    store.kv_get(&history_key(chat)).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// `history` with one exchange added, each side cut, the oldest dropped past [`HISTORY_KEEP`].
pub fn push_history(mut history: Vec<Exchange>, q: &str, a: &str, at: DateTime<Utc>) -> Vec<Exchange> {
    history.push(Exchange { q: cut(q, HISTORY_Q_MAX), a: cut(a, HISTORY_A_MAX), at });
    let n = history.len();
    if n > HISTORY_KEEP {
        history.drain(..n - HISTORY_KEEP);
    }
    history
}

fn save_history(store: &Store, chat: i64, q: &str, a: &str, now: DateTime<Utc>) {
    let h = push_history(load_history(store, chat), q, a, now);
    if let Ok(text) = serde_json::to_string(&h) {
        let _ = store.kv_set(&history_key(chat), &text, now);
    }
}

/// A question this old with no answer gets one progress line.
const PROGRESS_AFTER_MIN: i64 = 3;
/// The long-poll is cut to this while questions are open, so "typing" (shown ~5 s) stays on.
const TYPING_POLL_S: u64 = 4;

fn load_open(store: &Store) -> Vec<Open> {
    store.kv_get(KV_OPEN).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_open(store: &Store, open: &[Open], now: DateTime<Utc>) -> Result<()> {
    Ok(store.kv_set(KV_OPEN, &serde_json::to_string(open)?, now)?)
}

/// The answer of a final unit: `reply` (else `summary`) of its latest run's `output.json`, or why
/// there is none. `Ok` for a real answer (kept in the chat history), `Err` for the explanation.
fn answer_of(store: &Store, unit: &str) -> std::result::Result<String, String> {
    let runs = store.runs_for_unit(unit).unwrap_or_default();
    let Some(run) = runs.iter().filter(|r| r.run_dir.is_some()).max_by_key(|r| r.started) else {
        return Err(format!("No agent ran for {unit}. /why {unit} has the history."));
    };
    let out = run.run_dir.as_deref().map(|d| Path::new(d).join("output.json"));
    let value = out.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let text = value.as_ref().and_then(|v| v.get("reply").or_else(|| v.get("summary"))).and_then(Value::as_str);
    match text {
        Some(t) if !t.trim().is_empty() => Ok(t.to_string()),
        _ => Err(format!(
            "The agent ({}) finished {} without an answer. /why {unit} has the run.",
            run.agent,
            run.outcome.as_deref().unwrap_or(&run.state)
        )),
    }
}

/// Send the answers of finished units, time out the old ones, and send one progress line for a
/// question open past [`PROGRESS_AFTER_MIN`]. Returns the open list left.
fn settle(set: &ConfigSet, store: &Store, token: &str, kind: &str, open: Vec<Open>, reply_timeout: chrono::Duration, now: DateTime<Utc>) -> Vec<Open> {
    let mut left = Vec::new();
    for mut o in open {
        let unit = store.get_unit(&o.unit).ok().flatten();
        let (text, answered) = match &unit {
            None => (Some(format!("Unit {} is gone from the store.", o.unit)), None),
            Some(u) if u.status.is_final() => match answer_of(store, &o.unit) {
                Ok(a) => (Some(a.clone()), Some(a)),
                Err(e) => (Some(e), None),
            },
            Some(u) if now - o.since > reply_timeout => (
                Some(format!(
                    "No answer after {} min; {} is {} ({}). I stopped waiting: /why {}.",
                    reply_timeout.num_minutes(),
                    o.unit,
                    u.status.as_str(),
                    u.status_reason,
                    o.unit
                )),
                None,
            ),
            Some(_) => (None, None),
        };
        match text {
            Some(t) => match send(token, o.chat, Some(o.message), &t) {
                Ok(()) => {
                    if let Some(a) = answered {
                        if !o.question.is_empty() {
                            save_history(store, o.chat, &o.question, &a, now);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("telegram: answer for {} not sent: {e:#}", o.unit);
                    left.push(o); // retried on the next pass
                }
            },
            None => {
                if !o.progress_sent && now - o.since >= chrono::Duration::minutes(PROGRESS_AFTER_MIN) {
                    let line = progress_text(set, store, kind, &o, now);
                    match send(token, o.chat, Some(o.message), &line) {
                        Ok(()) => o.progress_sent = true,
                        Err(e) => eprintln!("telegram: progress for {} not sent: {e:#}", o.unit),
                    }
                }
                left.push(o)
            }
        }
    }
    left
}

/// The chats with a question open, once each.
pub fn typing_chats(open: &[Open]) -> Vec<i64> {
    open.iter().map(|o| o.chat).collect::<BTreeSet<_>>().into_iter().collect()
}

/// The long-poll timeout for a pass: capped while questions are open, so "typing" is refreshed.
pub fn poll_timeout(configured: u64, open: usize) -> u64 {
    if open > 0 {
        configured.min(TYPING_POLL_S)
    } else {
        configured
    }
}

fn typing(token: &str, chat: i64) {
    if let Err(e) = api(token, "sendChatAction", &[("chat_id", chat.to_string()), ("action", "typing".into())], 10) {
        eprintln!("telegram: typing for chat {chat} not sent: {e:#}");
    }
}

struct Pass<'a> {
    ctx: &'a Ctx,
    unknown_logged: BTreeSet<i64>,
}

impl Pass<'_> {
    /// One poll (`timeout_s` long, less while questions are open) and one settle pass. Errors are
    /// the poll's; the caller retries.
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

        let open = settle(&set, &store, &creds.token, &tg.submit_kind, load_open(&store), reply_timeout, Utc::now());
        save_open(&store, &open, Utc::now())?;
        for chat in typing_chats(&open) {
            typing(&creds.token, chat);
        }
        let timeout_s = poll_timeout(timeout_s, open.len());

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
            let mut words = text.splitn(2, char::is_whitespace);
            let command = words.next().unwrap_or("").split('@').next().unwrap_or("");
            let rest = words.next();
            match command {
                "/start" | "/help" => send(&creds.token, chat, Some(msg_id), &help_text(&set, &tg.submit_kind))?,
                "/status" => send(&creds.token, chat, Some(msg_id), &status_line(&home))?,
                "/agents" => send(&creds.token, chat, Some(msg_id), &cut(self_output(&home, &["agents"], 30).trim(), 7000))?,
                "/why" => send(&creds.token, chat, Some(msg_id), &why_answer(&set, &home, rest))?,
                _ if open.len() >= tg.max_open as usize => send(
                    &creds.token,
                    chat,
                    Some(msg_id),
                    &format!("Busy: {} question(s) still being answered ({}). Ask again when one is back.", open.len(), open.iter().map(|o| o.unit.as_str()).collect::<Vec<_>>().join(", ")),
                )?,
                _ => {
                    // The snapshot takes some seconds: show that something is happening.
                    typing(&creds.token, chat);
                    let target = cut(text, MAX_TARGET);
                    let history = load_history(&store, chat);
                    let extra = json!({"source": "telegram", "chat": chat, "message": msg_id, "snapshot": snapshot(&home), "history": history});
                    let now = Utc::now();
                    match kads_job::pipeline::submit(&mut store, &set, &tg.submit_kind, &target, now, extra) {
                        Ok(id) => {
                            store.append_event(&EventRecord::new(EventKind::Operator, ACTOR, format!("telegram: message submitted as {id}")).at(now).unit(id.clone()))?;
                            open.push(Open { unit: id.clone(), chat, message: msg_id, since: now, question: cut(text, HISTORY_Q_MAX), progress_sent: false });
                            save_open(&store, &open, now)?;
                            let view = lane_view(&set, &store, &tg.submit_kind, &id, now);
                            let typical = chat_role(&set, &tg.submit_kind).and_then(|(r, _)| role_typical_minutes(&store, &r.name));
                            send(&creds.token, chat, Some(msg_id), &ack_text(&view, typical, &id))?;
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

/// `kads telegram check`: config, credentials (never printed), the trigger, the binary snapshots
/// run, and `getMe`.
pub fn check(ctx: &Ctx) -> Result<i32> {
    let set = ctx.load_config()?;
    let tg = &set.policy.telegram;
    println!("enabled: {}", tg.enabled);
    println!("env_file: {}", expand_home(&tg.env_file).display());
    println!("kads binary for snapshots: {}", self_exe().display());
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
    if let Some((role, lanes)) = chat_role(&set, &tg.submit_kind) {
        println!("role '{}' (read_tools {:?}), lanes {:?}", role.name, role.read_tools, lanes);
    }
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

    #[test]
    fn a_replaced_binary_resolves_to_its_new_file_or_to_path() {
        let live = PathBuf::from("/home/u/.local/bin/kads");
        let deleted = PathBuf::from("/home/u/.local/bin/kads (deleted)");
        let only_live = |p: &Path| p == Path::new("/home/u/.local/bin/kads");
        let nothing = |_: &Path| false;
        // The running file was replaced by a deploy: the new file at the same path.
        assert_eq!(resolve_self_exe(Some(deleted.clone()), &only_live), live);
        // Replaced and removed: the one on PATH.
        assert_eq!(resolve_self_exe(Some(deleted), &nothing), PathBuf::from("kads"));
        // Unchanged: itself.
        assert_eq!(resolve_self_exe(Some(live.clone()), &only_live), live);
        // Gone without the suffix, or unknown: PATH.
        assert_eq!(resolve_self_exe(Some(live), &nothing), PathBuf::from("kads"));
        assert_eq!(resolve_self_exe(None, &only_live), PathBuf::from("kads"));
    }

    #[test]
    fn a_missing_binary_is_reported_in_its_snapshot_section_not_left_empty() {
        let ok = snapshot_section("health", &["health"], 10, &Ok("health: GREEN and a long tail\n".into()));
        assert!(ok.starts_with("== health (kads health) ==\nhealth: GR"), "{ok}");
        assert!(ok.contains("[cut at 10 characters]"));
        let bad = snapshot_section("merge train", &["why", "--train"], 10, &Err("kads why --train timed out after 30 s".into()));
        assert_eq!(bad, "== merge train (kads why --train) ==\nUNAVAILABLE: kads why --train timed out after 30 s\n");
    }

    #[test]
    fn models_are_named_as_people_say_them() {
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("claude-sonnet-5-5"), "Sonnet 5.5");
        assert_eq!(model_label("gpt-6.1-terra"), "GPT 6.1 Terra");
        assert_eq!(model_label("deepseek-v4-1-flash-1017"), "DeepSeek V4.1 Flash 1017");
    }

    #[test]
    fn the_ack_names_the_agent_and_the_wait() {
        let view = LaneView { agent: Some("GPT 6.1 Terra (codex)".into()), blocked: None };
        assert_eq!(
            ack_text(&view, Some(2), "owner-chat-1"),
            "Got it, asking GPT 6.1 Terra (codex). Usually about 2 minutes; I'll reply to this message. (ref: owner-chat-1)"
        );
        assert!(ack_text(&LaneView::default(), None, "x").starts_with("Got it, asking an agent. Usually 1 to 2 minutes"));
        let blocked = LaneView { agent: Some("Opus 5.5 (personal)".into()), blocked: Some("the owner-chat lane waits at quota_window: personal at 100% (clears 13:50 UTC)".into()) };
        let t = ack_text(&blocked, Some(1), "x");
        assert!(t.starts_with("Got it, but it has to wait: the owner-chat lane waits at quota_window"), "{t}");
        assert!(t.contains("Opus 5.5 (personal) answers when the lane opens"), "{t}");
    }

    #[test]
    fn typical_minutes_is_the_median_rounded_up() {
        assert_eq!(typical_minutes(&[60, 70]), None);
        assert_eq!(typical_minutes(&[30, 200, 61]), Some(2));
        assert_eq!(typical_minutes(&[5, 10, 20]), Some(1));
    }

    #[test]
    fn history_keeps_the_last_three_exchanges_cut() {
        let t = Utc::now();
        let mut h = Vec::new();
        for i in 0..5 {
            h = push_history(h, &format!("q{i}"), &"a".repeat(HISTORY_A_MAX + 10), t);
        }
        assert_eq!(h.iter().map(|e| e.q.as_str()).collect::<Vec<_>>(), ["q2", "q3", "q4"]);
        assert!(h[0].a.ends_with(&format!("[cut at {HISTORY_A_MAX} characters]")));
    }

    #[test]
    fn typing_is_refreshed_while_questions_are_open() {
        assert_eq!(poll_timeout(50, 0), 50);
        assert_eq!(poll_timeout(50, 2), TYPING_POLL_S);
        assert_eq!(poll_timeout(0, 1), 0);
        let o = |chat| Open { unit: "u".into(), chat, message: 1, since: Utc::now(), question: String::new(), progress_sent: false };
        assert_eq!(typing_chats(&[o(5), o(3), o(5)]), vec![3, 5]);
    }

    #[test]
    fn an_open_list_written_before_d184_still_loads() {
        let old = r#"[{"unit":"owner-chat-1","chat":1,"message":2,"since":"2026-11-28T13:10:50Z"}]"#;
        let v: Vec<Open> = serde_json::from_str(old).unwrap();
        assert_eq!(v[0].question, "");
        assert!(!v[0].progress_sent);
    }
}
