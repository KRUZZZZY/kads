//! Adapter `clef`: the local Clef decision model, reached over HTTP the way the legacy pipeline reaches
//! it (PY `patrol/clef_client.py` and `patrol/classify.py`). No child process runs, so a session has no
//! worktree, no sandbox and no tool use: one POST, answered with the `answers` object. The contract is
//! written up in spec/REAL-TRIAL.md, "Clef contract".
//!
//! The session prompt must be one JSON object `{"state": {...}, "questions": {...}}` (surrounding
//! whitespace allowed). Outcomes:
//! - a prompt that is not that object, a write session, or a sandbox prefix: `DriverError` (a bad request
//!   from our side; no network call is made);
//! - the model missing from `GET /api/tags`, or the server unreachable: `Transient` ("Clef model
//!   unavailable"), infrastructure;
//! - no usable response after `retries` POST attempts (HTTP not 200, connection or timeout, bad JSON,
//!   answer keys not the question keys, a value of the wrong type or out of range): `Transient`,
//!   infrastructure, with the last error in the reason;
//! - answers that match the questions: `Completed`, with the answers JSON as the session text.
//!
//! Infrastructure outcomes are never an attempt and never a verdict (`Outcome::counts_as_attempt`).

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use kads_core::config::providers::{
    is_loopback_host, parse_clef_url, ClefEndpoint, Provider, CLEF_RETRIES_DEFAULT,
    CLEF_RETRY_BACKOFF_S_DEFAULT, CLEF_TIMEOUT_S_DEFAULT, CLEF_URL_DEFAULT,
};
use serde_json::{Map, Value};

use crate::adapter::{Adapter, CommandSpec, StreamState};
use crate::types::{
    AccountProof, AdapterError, Caps, CancelToken, Outcome, SessionRequest, SessionResult, StopReason, Usage,
};

/// The `GET /api/tags` pre-flight waits at most this long, as PY `task_pipeline.py` does (timeout=5).
const MODEL_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest response read. Answers are a few hundred bytes; anything bigger is refused as a bad response.
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
/// Granularity of the cancellable retry sleep.
const POLL: Duration = Duration::from_millis(200);

/// Settings of one `clef` provider, after defaults (see `ClefAdapter::for_provider`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClefSettings {
    pub endpoint: ClefEndpoint,
    /// Total POST attempts (PY `clef_client.post(retries=4)` makes 4).
    pub retries: u32,
    /// Sleep after failed attempt n (1-based) is `retry_backoff * n`.
    pub retry_backoff: Duration,
    /// Timeout of each socket operation.
    pub timeout: Duration,
    /// Whether `GET /api/tags` must list the model before a session.
    pub check_model: bool,
    /// Whether a non-loopback host was explicitly allowed.
    pub allow_remote: bool,
}

/// The adapter for one `clef` provider.
#[derive(Debug, Clone, PartialEq)]
pub struct ClefAdapter {
    pub settings: ClefSettings,
}

impl ClefAdapter {
    /// Build from a provider's `clef` keys. Absent keys take the PY defaults. Errors name the bad key.
    pub fn for_provider(p: &Provider) -> Result<Self, String> {
        let endpoint = parse_clef_url(p.url.as_deref().unwrap_or(CLEF_URL_DEFAULT))?;
        let allow_remote = p.allow_remote.unwrap_or(false);
        if !is_loopback_host(&endpoint.host) && !allow_remote {
            return Err(format!(
                "host '{}' is not loopback; set allow_remote = true to allow it",
                endpoint.host
            ));
        }
        let retries = p.retries.unwrap_or(CLEF_RETRIES_DEFAULT);
        if retries == 0 {
            return Err("retries must be at least 1".into());
        }
        let backoff = p.retry_backoff_s.unwrap_or(CLEF_RETRY_BACKOFF_S_DEFAULT);
        if !backoff.is_finite() || backoff < 0.0 {
            return Err(format!("retry_backoff_s {backoff} must be a finite number of seconds, 0 or more"));
        }
        let timeout = p.timeout_s.unwrap_or(CLEF_TIMEOUT_S_DEFAULT);
        if timeout == 0 {
            return Err("timeout_s must be at least 1".into());
        }
        Ok(ClefAdapter {
            settings: ClefSettings {
                endpoint,
                retries,
                retry_backoff: Duration::from_secs_f64(backoff),
                timeout: Duration::from_secs(timeout),
                check_model: p.check_model.unwrap_or(true),
                allow_remote,
            },
        })
    }

    /// One whole session: the pre-flight, the POST attempts and the outcome. Never spawns a process.
    fn session(&self, req: &SessionRequest, cancel: &CancelToken, proof: Option<AccountProof>) -> Result<SessionResult, AdapterError> {
        let started = Utc::now();
        fs::create_dir_all(&req.run_dir)
            .map_err(|e| AdapterError::Other(format!("run dir {}: {e}", req.run_dir.display())))?;
        let log = req.run_dir.join("session.log");
        let finish = |outcome: Outcome, text: String, requests: u32| SessionResult {
            outcome,
            usage: Usage { requests, ..Usage::default() },
            session_id: None,
            text,
            log_path: log.clone(),
            started,
            finished: Utc::now(),
            account_proof: proof.clone(),
        };
        let refuse = |reason: String| -> Result<SessionResult, AdapterError> {
            note(&log, &format!("refused: {reason}"));
            Ok(finish(Outcome::DriverError { reason }, String::new(), 0))
        };

        if req.write {
            return refuse("adapter clef is read-only; a write session is refused".into());
        }
        if !req.sandbox_prefix.is_empty() {
            return refuse("adapter clef runs in-process, so a sandbox prefix cannot wrap it".into());
        }
        let (state, questions) = match parse_request(&req.prompt) {
            Ok(parsed) => parsed,
            Err(e) => return refuse(format!("bad Clef request: {e}")),
        };
        if cancel.is_cancelled() {
            note(&log, "cancelled before the request");
            return Ok(finish(Outcome::Killed { reason: StopReason::Cancelled }, String::new(), 0));
        }
        if self.settings.check_model {
            if let Err(e) = self.check_model(&req.model) {
                note(&log, &format!("model check failed: {e}"));
                return Ok(finish(Outcome::Transient { reason: format!("Clef model unavailable: {e}") }, String::new(), 0));
            }
        }

        let mut body = Map::new();
        body.insert("model".into(), Value::String(req.model.clone()));
        body.insert("state".into(), state);
        body.insert("questions".into(), Value::Object(questions.clone()));
        let body = Value::Object(body).to_string();

        let attempts = self.settings.retries;
        let mut last = String::new();
        for attempt in 1..=attempts {
            if cancel.is_cancelled() {
                note(&log, "cancelled");
                return Ok(finish(Outcome::Killed { reason: StopReason::Cancelled }, String::new(), 0));
            }
            match self.exchange(&body).and_then(|answers| check_answers(&questions, &answers).map(|()| answers)) {
                Ok(answers) => {
                    note(&log, &format!("attempt {attempt}/{attempts}: answers accepted"));
                    let text = Value::Object(answers).to_string();
                    return Ok(finish(Outcome::Completed { rc: 0 }, text, 1));
                }
                Err(e) => {
                    note(&log, &format!("attempt {attempt}/{attempts} failed: {e}"));
                    last = e;
                }
            }
            if attempt < attempts && !pause(self.settings.retry_backoff * attempt, cancel) {
                note(&log, "cancelled while waiting to retry");
                return Ok(finish(Outcome::Killed { reason: StopReason::Cancelled }, String::new(), 0));
            }
        }
        Ok(finish(
            Outcome::Transient { reason: format!("Clef unavailable after {attempts} attempts: {last}") },
            String::new(),
            0,
        ))
    }

    /// One question set outside a session (intake, D-89): the model check when configured, then up
    /// to `retries` POSTs with no pause between them. Returns the checked answers, or the reason no
    /// usable answer came (server down, model missing, garbage), so the caller can fall back.
    pub fn ask(&self, model: &str, state: &Value, questions: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        for (name, question) in questions {
            check_question(question).map_err(|e| format!("question '{name}': {e}"))?;
        }
        if self.settings.check_model {
            self.check_model(model)?;
        }
        let mut body = Map::new();
        body.insert("model".into(), Value::String(model.to_string()));
        body.insert("state".into(), state.clone());
        body.insert("questions".into(), Value::Object(questions.clone()));
        let body = Value::Object(body).to_string();
        let mut last = String::from("no attempt made");
        for _ in 0..self.settings.retries.max(1) {
            match self.exchange(&body).and_then(|answers| check_answers(questions, &answers).map(|()| answers)) {
                Ok(answers) => return Ok(answers),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// One POST. Returns the `answers` object of a 200 response, or the reason it is not usable.
    fn exchange(&self, body: &str) -> Result<Map<String, Value>, String> {
        let (status, raw) = http_request(&self.settings.endpoint, "POST", Some(body), self.settings.timeout)?;
        if status != 200 {
            return Err(format!("HTTP {status}: {}", snippet(&raw)));
        }
        let value: Value = serde_json::from_slice(&raw).map_err(|e| format!("response is not JSON: {e}"))?;
        match value.get("answers") {
            Some(Value::Object(answers)) => Ok(answers.clone()),
            _ => Err("response has no answers object".into()),
        }
    }

    /// `GET /api/tags` on the endpoint's host and port: the model's name before ':' must be listed.
    fn check_model(&self, model: &str) -> Result<(), String> {
        let tags = ClefEndpoint {
            host: self.settings.endpoint.host.clone(),
            port: self.settings.endpoint.port,
            path: "/api/tags".into(),
        };
        let timeout = self.settings.timeout.min(MODEL_CHECK_TIMEOUT);
        let (status, raw) = http_request(&tags, "GET", None, timeout)?;
        if status != 200 {
            return Err(format!("/api/tags answered HTTP {status}"));
        }
        let value: Value = serde_json::from_slice(&raw).map_err(|e| format!("/api/tags is not JSON: {e}"))?;
        let listed = value.get("models").and_then(Value::as_array).is_some_and(|models| {
            models.iter().any(|m| {
                m.get("name").and_then(Value::as_str).is_some_and(|name| name.split(':').next() == Some(model))
            })
        });
        if listed {
            Ok(())
        } else {
            Err(format!("model '{model}' is not listed by /api/tags"))
        }
    }
}

impl Default for ClefAdapter {
    fn default() -> Self {
        ClefAdapter::for_provider(&Provider::default()).expect("the default clef settings are valid")
    }
}

impl Adapter for ClefAdapter {
    fn id(&self) -> &str {
        "clef"
    }

    /// Each session is one stateless request.
    fn resumable(&self) -> bool {
        false
    }

    /// No tokens or requests are reported back, so `context_cap`, `max_requests` and `cost_cap_usd` cannot
    /// be enforced. Profiles that set them are refused by the callers (area 06 P6).
    fn enforces_caps(&self) -> bool {
        false
    }

    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
        crate::optional_account(req)
    }

    /// Unused: `run_in_process` takes every session.
    fn command(&self, _req: &SessionRequest) -> CommandSpec {
        CommandSpec::default()
    }

    fn on_line(&self, _line: &str, _st: &mut StreamState, _caps: &Caps) -> Option<StopReason> {
        None
    }

    fn detect_limit(&self, _rc: i32, _st: &StreamState, _log_tail: &str, _elapsed_s: u64, _caps: &Caps) -> Option<Outcome> {
        None
    }

    fn run_in_process(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
        proof: Option<AccountProof>,
    ) -> Option<Result<SessionResult, AdapterError>> {
        Some(self.session(req, cancel, proof))
    }
}

/// Split a session prompt into `(state, questions)`. The prompt must be exactly the two keys, `state` an
/// object and `questions` a non-empty object whose every question has a known `type` and its criteria.
pub fn parse_request(prompt: &str) -> Result<(Value, Map<String, Value>), String> {
    let value: Value = serde_json::from_str(prompt.trim()).map_err(|e| format!("the prompt is not JSON ({e})"))?;
    let Value::Object(top) = value else {
        return Err("the prompt is not a JSON object".into());
    };
    if let Some(extra) = top.keys().find(|k| k.as_str() != "state" && k.as_str() != "questions") {
        return Err(format!("unexpected top-level key '{extra}'"));
    }
    let state = top.get("state").cloned().ok_or("missing 'state'")?;
    if !state.is_object() {
        return Err("'state' must be an object".into());
    }
    let Some(Value::Object(questions)) = top.get("questions") else {
        return Err("'questions' must be an object".into());
    };
    if questions.is_empty() {
        return Err("'questions' is empty".into());
    }
    for (name, question) in questions {
        check_question(question).map_err(|e| format!("question '{name}': {e}"))?;
    }
    Ok((state, questions.clone()))
}

/// The question types of PY `patrol/classify.py` and `qwen/task_pipeline.py`.
fn check_question(question: &Value) -> Result<(), String> {
    match question_type(question)? {
        "noul" => Ok(()),
        "score" => criteria_list(question).map(|_| ()),
        "choice" => criteria_keys(question).map(|_| ()),
        other => Err(format!("unknown type '{other}' (expected noul, score or choice)")),
    }
}

fn question_type(question: &Value) -> Result<&str, String> {
    question.get("type").and_then(Value::as_str).ok_or_else(|| "has no 'type'".to_string())
}

/// `score` criteria: a non-empty array of labels, indexed from 0.
fn criteria_list(question: &Value) -> Result<Vec<String>, String> {
    match question.get("criteria") {
        Some(Value::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or_else(|| "criteria must be strings".to_string()))
            .collect(),
        _ => Err("a score question needs a non-empty 'criteria' array".into()),
    }
}

/// `choice` criteria: an object whose keys are the choices (PY ranking uses {"A": ..., "B": ...}), or a
/// non-empty array of labels that are the choices.
fn criteria_keys(question: &Value) -> Result<Vec<String>, String> {
    match question.get("criteria") {
        Some(Value::Object(choices)) if !choices.is_empty() => Ok(choices.keys().cloned().collect()),
        Some(Value::Array(_)) => criteria_list(question),
        _ => Err("a choice question needs a non-empty 'criteria' object or array".into()),
    }
}

/// Check a response's answers against the questions. The keys must be exactly the question keys, and each
/// answer must have its type's value: `noul` a number in [0, 1]; `score` a number in [0, criteria - 1];
/// `choice` a `probabilities` object with exactly the criteria as keys, each value in [0, 1].
pub fn check_answers(questions: &Map<String, Value>, answers: &Map<String, Value>) -> Result<(), String> {
    let asked: BTreeSet<&str> = questions.keys().map(String::as_str).collect();
    let got: BTreeSet<&str> = answers.keys().map(String::as_str).collect();
    if asked != got {
        return Err(format!("answer keys {got:?} do not match question keys {asked:?}"));
    }
    for (name, question) in questions {
        let answer = &answers[name.as_str()];
        match question_type(question)? {
            "noul" => {
                let p = number(answer, "noul", name)?;
                probability(p, name)?;
            }
            "score" => {
                let top = criteria_list(question)?.len() as f64 - 1.0;
                let score = number(answer, "score", name)?;
                if !(0.0..=top).contains(&score) {
                    return Err(format!("answer '{name}': score {score} is outside 0..={top}"));
                }
            }
            "choice" => {
                let probs = answer
                    .get("probabilities")
                    .and_then(Value::as_object)
                    .ok_or_else(|| format!("answer '{name}' has no 'probabilities' object"))?;
                let wanted = criteria_keys(question)?;
                let wanted: BTreeSet<&str> = wanted.iter().map(String::as_str).collect();
                let have: BTreeSet<&str> = probs.keys().map(String::as_str).collect();
                if have != wanted {
                    return Err(format!("answer '{name}': probability keys {have:?} do not match criteria {wanted:?}"));
                }
                for (choice, value) in probs {
                    let p = value.as_f64().ok_or_else(|| format!("answer '{name}': '{choice}' is not a number"))?;
                    probability(p, &format!("{name}.{choice}"))?;
                }
            }
            other => return Err(format!("question '{name}': unknown type '{other}'")),
        }
    }
    Ok(())
}

fn number(answer: &Value, key: &str, name: &str) -> Result<f64, String> {
    answer
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("answer '{name}' has no number at '{key}'"))
}

fn probability(p: f64, name: &str) -> Result<(), String> {
    if (0.0..=1.0).contains(&p) {
        Ok(())
    } else {
        Err(format!("answer '{name}': {p} is outside [0, 1]"))
    }
}

/// One HTTP/1.1 exchange with `Connection: close`. Returns the status and the decoded body. Plain `http`
/// only; the connection is made to the endpoint's host, which the caller has checked is loopback unless
/// `allow_remote` was set.
fn http_request(ep: &ClefEndpoint, method: &str, body: Option<&str>, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let addrs: Vec<_> = (ep.host.as_str(), ep.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {}:{}: {e}", ep.host, ep.port))?
        .collect();
    let mut connected = None;
    let mut last = format!("no address for {}:{}", ep.host, ep.port);
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(e) => last = format!("connect {addr}: {e}"),
        }
    }
    let mut stream = connected.ok_or(last)?;
    stream.set_read_timeout(Some(timeout)).map_err(|e| format!("socket: {e}"))?;
    stream.set_write_timeout(Some(timeout)).map_err(|e| format!("socket: {e}"))?;

    let host = if ep.host.contains(':') {
        format!("[{}]:{}", ep.host, ep.port)
    } else {
        format!("{}:{}", ep.host, ep.port)
    };
    let payload = body.unwrap_or("");
    let head = match body {
        Some(_) => format!(
            "{method} {} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            ep.path,
            payload.len()
        ),
        None => format!("{method} {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n", ep.path),
    };
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(payload.as_bytes()))
        .map_err(|e| format!("send: {e}"))?;

    let mut raw = Vec::new();
    Read::take(&mut stream, MAX_RESPONSE_BYTES)
        .read_to_end(&mut raw)
        .map_err(|e| format!("receive: {e}"))?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "response has no header end".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body_raw = &raw[split + 4..];
    let status_line = head.lines().next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let chunked = head.lines().skip(1).any(|line| {
        let line = line.to_ascii_lowercase();
        line.starts_with("transfer-encoding:") && line.contains("chunked")
    });
    let body = if chunked { dechunk(body_raw)? } else { body_raw.to_vec() };
    Ok((status, body))
}

/// Decode a `Transfer-Encoding: chunked` body.
fn dechunk(mut raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let eol = raw
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "chunk size line is missing".to_string())?;
        let size_text = std::str::from_utf8(&raw[..eol]).map_err(|_| "chunk size is not text".to_string())?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| format!("bad chunk size '{size_text}'"))?;
        raw = &raw[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if raw.len() < size + 2 {
            return Err("chunked body is truncated".into());
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
}

/// Sleep for `total` in short steps. False when the session was cancelled meanwhile.
fn pause(total: Duration, cancel: &CancelToken) -> bool {
    let end = Instant::now() + total;
    loop {
        if cancel.is_cancelled() {
            return false;
        }
        let now = Instant::now();
        if now >= end {
            return true;
        }
        thread::sleep((end - now).min(POLL));
    }
}

fn snippet(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    text.chars().take(200).collect()
}

/// One line in the session's log. The prompt (which carries the findings) is never logged.
fn note(log: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "[kads] clef {line}");
    }
}
