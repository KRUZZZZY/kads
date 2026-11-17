//! Quota probes: where account usage samples come from. A probe reads a file, runs a command,
//! or reads a provider session log. Probes never set blocks; they only produce samples.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::WindowKind;
use kads_core::records::QuotaSample;
use serde_json::Value;

use crate::admit::older_than;
use crate::resources::run_capture;

const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

pub trait QuotaProbe {
    fn name(&self) -> &str;
    fn probe(&self, now: DateTime<Utc>) -> Result<Vec<QuotaSample>, String>;
}

fn parse_rfc3339(s: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| format!("bad RFC 3339 time '{s}': {e}"))
}

/// Seconds since the Unix epoch (possibly fractional) to a UTC instant.
fn epoch_to_utc(secs: f64) -> Option<DateTime<Utc>> {
    if !secs.is_finite() {
        return None;
    }
    let whole = secs.floor();
    let nanos = ((secs - whole) * 1e9).round() as u32;
    DateTime::from_timestamp(whole as i64, nanos)
}

/// `resets_at` / `observed_at` style field: absent or null is None, a string must be RFC 3339.
fn optional_time(v: &Value, key: &str) -> Result<Option<DateTime<Utc>>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => parse_rfc3339(s).map(Some),
        Some(_) => Err(format!("\"{key}\" must be an RFC 3339 string")),
    }
}

/// Parse probe output. Two shapes are accepted:
/// (a) `{"account":"work","windows":[{"window":"five_hour","used_pct":6.0,"resets_at":"...","observed_at":"..."}]}`
///     where `observed_at` defaults to `now` and `account` defaults to `default_account`;
/// (b) the legacy `{"checked_at": <epoch s>, "usage": {"five_hour": {"percent": 6.0, "resets_at": "..."}}}`
///     where the account is `default_account` and `observed_at` is `checked_at` (never `now`).
pub fn parse_probe_json(
    text: &str,
    default_account: Option<&str>,
    source: &str,
    now: DateTime<Utc>,
) -> Result<Vec<QuotaSample>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("probe output is not JSON: {e}"))?;
    if v.get("usage").is_some() {
        parse_legacy(&v, default_account, source)
    } else if v.get("windows").is_some() {
        parse_windows(&v, default_account, source, now)
    } else {
        Err("probe JSON has neither \"windows\" nor \"usage\"".to_string())
    }
}

fn parse_windows(
    v: &Value,
    default_account: Option<&str>,
    source: &str,
    now: DateTime<Utc>,
) -> Result<Vec<QuotaSample>, String> {
    let account = v
        .get("account")
        .and_then(Value::as_str)
        .or(default_account)
        .ok_or_else(|| "probe JSON has no account and no default account".to_string())?;
    let windows = v
        .get("windows")
        .and_then(Value::as_array)
        .ok_or_else(|| "\"windows\" must be an array".to_string())?;
    // An observation with no windows says nothing; refuse it rather than store nothing silently.
    if windows.is_empty() {
        return Err("\"windows\" is empty".to_string());
    }
    let mut out = Vec::with_capacity(windows.len());
    for w in windows {
        let name = w
            .get("window")
            .and_then(Value::as_str)
            .ok_or_else(|| "window entry lacks \"window\"".to_string())?;
        let window = WindowKind::from_str(name)?;
        let used_pct = w
            .get("used_pct")
            .and_then(Value::as_f64)
            .filter(|p| p.is_finite() && (0.0..=100.0).contains(p))
            .ok_or_else(|| format!("window {name} lacks a finite used_pct in 0..=100"))?;
        out.push(QuotaSample {
            account: account.to_string(),
            window,
            used_pct,
            resets_at: optional_time(w, "resets_at")?,
            observed_at: optional_time(w, "observed_at")?.unwrap_or(now),
            source: source.to_string(),
        });
    }
    Ok(out)
}

fn parse_legacy(v: &Value, default_account: Option<&str>, source: &str) -> Result<Vec<QuotaSample>, String> {
    let account = default_account.ok_or_else(|| "legacy probe JSON needs a default account".to_string())?;
    let checked = v
        .get("checked_at")
        .and_then(Value::as_f64)
        .ok_or_else(|| "legacy probe JSON has no numeric checked_at".to_string())?;
    let observed_at = epoch_to_utc(checked).ok_or_else(|| "checked_at is out of range".to_string())?;
    let usage = v
        .get("usage")
        .and_then(Value::as_object)
        .ok_or_else(|| "\"usage\" must be an object".to_string())?;
    let mut out = Vec::new();
    for (name, entry) in usage {
        // Keys that are not window kinds (per-model limits and the like) are skipped.
        let Ok(window) = WindowKind::from_str(name) else {
            continue;
        };
        let Some(used_pct) = entry.get("percent").and_then(Value::as_f64) else {
            continue;
        };
        out.push(QuotaSample {
            account: account.to_string(),
            window,
            used_pct,
            resets_at: optional_time(entry, "resets_at")?,
            observed_at,
            source: source.to_string(),
        });
    }
    Ok(out)
}

/// Reads a probe output file.
pub struct FileProbe {
    pub name: String,
    pub path: PathBuf,
    pub account: Option<String>,
}

impl QuotaProbe for FileProbe {
    fn name(&self) -> &str {
        &self.name
    }

    fn probe(&self, now: DateTime<Utc>) -> Result<Vec<QuotaSample>, String> {
        let text = fs::read_to_string(&self.path)
            .map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        parse_probe_json(&text, self.account.as_deref(), "file", now)
    }
}

/// Runs a command (no shell, 60 s timeout) and parses its stdout.
pub struct CommandProbe {
    pub name: String,
    pub command: Vec<String>,
    pub account: Option<String>,
}

impl QuotaProbe for CommandProbe {
    fn name(&self) -> &str {
        &self.name
    }

    fn probe(&self, now: DateTime<Utc>) -> Result<Vec<QuotaSample>, String> {
        let out = run_capture(&self.command, PROBE_TIMEOUT)?;
        if !out.success {
            return Err(format!(
                "probe {} exited {:?}: {}",
                self.name,
                out.code,
                out.stderr.trim()
            ));
        }
        parse_probe_json(&out.stdout, self.account.as_deref(), "command", now)
    }
}

/// Reads a provider session log (JSON lines) and keeps the last rate-limit event per window.
pub struct SessionLogProbe {
    pub name: String,
    pub path: PathBuf,
    pub account: Option<String>,
}

impl QuotaProbe for SessionLogProbe {
    fn name(&self) -> &str {
        &self.name
    }

    fn probe(&self, now: DateTime<Utc>) -> Result<Vec<QuotaSample>, String> {
        let account = self
            .account
            .as_deref()
            .ok_or_else(|| format!("session_log probe {} needs an account", self.name))?;
        let text = fs::read_to_string(&self.path)
            .map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        // A line without its own timestamp is dated by the file's mtime, else by `now`.
        let file_time = fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok()
            .map(DateTime::<Utc>::from);

        let mut last: BTreeMap<WindowKind, QuotaSample> = BTreeMap::new();
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if v.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
                continue;
            }
            let Some(info) = v.get("rate_limit_info") else {
                continue;
            };
            let Some(window) = info
                .get("rateLimitType")
                .and_then(Value::as_str)
                .and_then(|n| WindowKind::from_str(n).ok())
            else {
                continue;
            };
            let used_pct = if info.get("status").and_then(Value::as_str) == Some("rejected") {
                100.0
            } else {
                match info.get("utilization").and_then(Value::as_f64) {
                    Some(u) => u * 100.0,
                    None => continue,
                }
            };
            let resets_at = info.get("resetsAt").and_then(Value::as_f64).and_then(epoch_to_utc);
            let observed_at = v
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|t| parse_rfc3339(t).ok())
                .or(file_time)
                .unwrap_or(now);
            last.insert(
                window,
                QuotaSample {
                    account: account.to_string(),
                    window,
                    used_pct,
                    resets_at,
                    observed_at,
                    source: "session_log".to_string(),
                },
            );
        }
        Ok(last.into_values().collect())
    }
}

/// Reads a JSON status file and takes one usage sample for one account and window (kind
/// `json-file`, D-56). The percent used comes from `used_pointer`, or as 100 minus
/// `remaining_pointer`. The reset comes from `resets_at_pointer` when set: epoch seconds, or an
/// RFC 3339 (ISO-8601 with a zone offset) string. The sample is dated by the file's modification
/// time, so a file its writer has stopped rewriting goes stale. A missing file, pointer or bad
/// value is an error and no sample is made: nothing is guessed.
pub struct JsonFileProbe {
    pub name: String,
    pub path: PathBuf,
    pub account: String,
    pub window: WindowKind,
    pub used_pointer: Option<String>,
    pub remaining_pointer: Option<String>,
    pub resets_at_pointer: Option<String>,
}

impl QuotaProbe for JsonFileProbe {
    fn name(&self) -> &str {
        &self.name
    }

    fn probe(&self, now: DateTime<Utc>) -> Result<Vec<QuotaSample>, String> {
        let text = fs::read_to_string(&self.path).map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        let observed_at = fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .map(DateTime::<Utc>::from)
            .unwrap_or(now);
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} is not JSON: {e}", self.path.display()))?;
        let used_pct = match (&self.used_pointer, &self.remaining_pointer) {
            (Some(pointer), None) => percent_at(&v, pointer, "used_pointer")?,
            (None, Some(pointer)) => 100.0 - percent_at(&v, pointer, "remaining_pointer")?,
            _ => return Err("json-file probe needs exactly one of used_pointer or remaining_pointer".to_string()),
        };
        let resets_at = match &self.resets_at_pointer {
            Some(pointer) => Some(reset_at(&v, pointer)?),
            None => None,
        };
        Ok(vec![QuotaSample {
            account: self.account.clone(),
            window: self.window,
            used_pct,
            resets_at,
            observed_at,
            source: "json-file".to_string(),
        }])
    }
}

/// The value at a JSON pointer. A pointer that resolves to nothing is an error, not a default.
fn value_at<'a>(v: &'a Value, pointer: &str, key: &str) -> Result<&'a Value, String> {
    v.pointer(pointer).ok_or_else(|| format!("{key} {pointer} is not in the file"))
}

/// A percentage in 0..=100 at a JSON pointer.
fn percent_at(v: &Value, pointer: &str, key: &str) -> Result<f64, String> {
    value_at(v, pointer, key)?
        .as_f64()
        .filter(|x| x.is_finite() && (0.0..=100.0).contains(x))
        .ok_or_else(|| format!("{key} {pointer} is not a number in 0..=100"))
}

/// The reset instant at a JSON pointer: epoch seconds or an RFC 3339 string.
fn reset_at(v: &Value, pointer: &str) -> Result<DateTime<Utc>, String> {
    match value_at(v, pointer, "resets_at_pointer")? {
        Value::Number(n) => n
            .as_f64()
            .and_then(epoch_to_utc)
            .ok_or_else(|| format!("resets_at_pointer {pointer} is not a usable epoch time")),
        Value::String(s) => parse_rfc3339(s),
        _ => Err(format!("resets_at_pointer {pointer} is neither epoch seconds nor a string")),
    }
}

/// `~/` at the start of a path is `$HOME`.
fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(path),
        },
        None => PathBuf::from(path),
    }
}

/// One probe per `[[probe]]` entry of quotas.toml, by kind. Unknown kinds are skipped.
pub fn build_probes(cfg: &ConfigSet) -> Vec<Box<dyn QuotaProbe>> {
    let mut out: Vec<Box<dyn QuotaProbe>> = Vec::new();
    for p in &cfg.quotas.probe {
        let account = p.account.clone();
        match p.kind.as_str() {
            "command" => out.push(Box::new(CommandProbe {
                name: p.name.clone(),
                command: p.command.clone(),
                account,
            })),
            "file" => out.push(Box::new(FileProbe {
                name: p.name.clone(),
                path: PathBuf::from(&p.path),
                account,
            })),
            "session_log" => out.push(Box::new(SessionLogProbe {
                name: p.name.clone(),
                path: PathBuf::from(&p.path),
                account,
            })),
            "json-file" => {
                // Validation (kads-core) requires an account and a window; a config that skipped it
                // gets no probe, so no sample is made.
                let (Some(account), Ok(window)) = (account, WindowKind::from_str(&p.window)) else {
                    continue;
                };
                let text = |t: &String| (!t.is_empty()).then(|| t.clone());
                out.push(Box::new(JsonFileProbe {
                    name: p.name.clone(),
                    path: expand_home(&p.path),
                    account,
                    window,
                    used_pointer: text(&p.used_pointer),
                    remaining_pointer: text(&p.remaining_pointer),
                    resets_at_pointer: text(&p.resets_at_pointer),
                }));
            }
            _ => {}
        }
    }
    out
}

/// Poll only when no retry is pending and the last observation is older than `poll_s`
/// (or there is none).
pub fn should_poll(
    last_observed: Option<DateTime<Utc>>,
    retry_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    poll_s: u64,
) -> bool {
    if retry_at.is_some_and(|r| r > now) {
        return false;
    }
    match last_observed {
        None => true,
        Some(t) => older_than(now, t, poll_s),
    }
}
