//! providers.toml: how to reach each provider (`[[provider]]`) and the models it serves (`[[model]]`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProvidersFile {
    pub provider: Vec<Provider>,
    pub model: Vec<ModelCfg>,
    /// Named exceptions to the subagent strength rule (D-123): a lane's subagent that is not
    /// strictly weaker than its driver is allowed only when it names one of these.
    pub subagent_exception: Vec<SubagentException>,
}

/// `[[subagent_exception]]` (D-123): `driver` may start `subagent` although the subagent's strength is
/// not below the driver's. A lane opts in per subagent with `exception = "<name>"`; nothing else is
/// loosened.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubagentException {
    pub name: String,
    /// The driver's model id.
    pub driver: String,
    /// The subagent's model id.
    pub subagent: String,
    /// Who asked for it and why.
    #[serde(default)]
    pub why: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub name: String,
    /// One of claude | opencode | codex | fake | command.
    pub adapter: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub default_account: Option<String>,
    #[serde(default = "rest_default")]
    pub rest_s: u64,
    #[serde(default = "limited_rest_default")]
    pub limited_rest_s: u64,
    /// D-175: a session that stalls (no first output within `first_event_s`, or quiet for `quiet_s`)
    /// is killed and does not count, but one stall rests nothing. The model rests, for `rest_s`, once
    /// this many sessions on it have stalled within `stall_window_s`. 0: stalls never rest the model;
    /// 1: every stall does.
    #[serde(default = "stall_rest_after_default")]
    pub stall_rest_after: u32,
    /// D-175: the window, in seconds, that `stall_rest_after` stalls must fall within.
    #[serde(default = "stall_window_default")]
    pub stall_window_s: u64,
    #[serde(default = "first_event_default")]
    pub first_event_s: u64,
    #[serde(default = "quiet_default")]
    pub quiet_s: u64,
    #[serde(default = "long_notice_default")]
    pub long_notice_h: f64,
    #[serde(default = "yes")]
    pub resumable: bool,
    /// Why this provider's command is not verified yet. Empty means verified. A non-empty note makes
    /// `kads doctor` report an info finding for each enabled agent that uses the provider.
    #[serde(default)]
    pub unverified: String,
    /// Name of a `[[sandbox]]` (sandboxes.toml) that wraps every session a lane's own runner starts on
    /// this provider: the built-in fix and review sessions and the turns of a pairing (D-73). Unset
    /// means the provider's command is its own jail (haiku-exec, luna-exec) or runs unjailed. Agent
    /// sessions of generic roles take their sandbox from the agent, not from here.
    #[serde(default)]
    pub sandbox: Option<String>,
    /// Adapter `clef` only: the endpoint, `http://host:port/path`. Absent: `CLEF_URL_DEFAULT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Adapter `clef` only: total POST attempts before an infrastructure outcome. Absent: `CLEF_RETRIES_DEFAULT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// Adapter `clef` only: seconds slept after attempt n is `retry_backoff_s * n`. Absent: `CLEF_RETRY_BACKOFF_S_DEFAULT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_backoff_s: Option<f64>,
    /// Adapter `clef` only: seconds for each socket operation. Absent: `CLEF_TIMEOUT_S_DEFAULT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// Adapter `clef` only: check `GET /api/tags` for the model before each session. Absent: true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_model: Option<bool>,
    /// Adapter `clef` only: allow a non-loopback host. Absent: false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_remote: Option<bool>,
    /// D-154: seconds between two session starts on this provider (gate `start_gap`). Unset: the
    /// global `[global].provider_start_gap_s`. 0 turns the gap off for this provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_gap_s: Option<u64>,
}

/// Defaults of the `clef` adapter, as PY `patrol/clef_client.py` (HOST, retries=4, timeout=300) and
/// `patrol/classify.py` (the retry sleep is 3 s here, as in clef_client.py).
pub const CLEF_URL_DEFAULT: &str = "http://127.0.0.1:11434/v1/systemone";
pub const CLEF_RETRIES_DEFAULT: u32 = 4;
pub const CLEF_RETRY_BACKOFF_S_DEFAULT: f64 = 3.0;
pub const CLEF_TIMEOUT_S_DEFAULT: u64 = 300;

/// A parsed `http://host:port/path` endpoint. KADS speaks plain HTTP only (no TLS), so `https` is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClefEndpoint {
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// Parse a Clef endpoint URL. A missing port is 80, a missing path is `/`.
pub fn parse_clef_url(url: &str) -> Result<ClefEndpoint, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("url '{url}' must start with http:// (https is not supported)"))?;
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], rest[at..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(format!("url '{url}' has no plain host"));
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']').ok_or_else(|| format!("url '{url}' has an unclosed [ in its host"))?;
        let host = &bracketed[..end];
        let after = &bracketed[end + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) => p,
            None if after.is_empty() => "80",
            None => return Err(format!("url '{url}' has junk after its host")),
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, p),
            None => (authority, "80"),
        }
    };
    if host.is_empty() {
        return Err(format!("url '{url}' has no host"));
    }
    let port: u16 = port.parse().map_err(|_| format!("url '{url}' has a bad port '{port}'"))?;
    Ok(ClefEndpoint { host: host.to_string(), port, path })
}

/// True for `localhost` and loopback IP literals. Any other name counts as remote (no DNS lookup).
pub fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl Provider {
    /// True when any `clef`-only key is set.
    pub fn has_clef_keys(&self) -> bool {
        self.url.is_some()
            || self.retries.is_some()
            || self.retry_backoff_s.is_some()
            || self.timeout_s.is_some()
            || self.check_model.is_some()
            || self.allow_remote.is_some()
    }
}

impl Default for Provider {
    fn default() -> Self {
        Provider {
            name: String::new(),
            adapter: String::new(),
            command: Vec::new(),
            env: BTreeMap::new(),
            default_account: None,
            rest_s: 900,
            limited_rest_s: 1800,
            stall_rest_after: 3,
            stall_window_s: 600,
            first_event_s: 240,
            quiet_s: 2700,
            long_notice_h: 6.0,
            resumable: true,
            unverified: String::new(),
            sandbox: None,
            url: None,
            retries: None,
            retry_backoff_s: None,
            timeout_s: None,
            check_model: None,
            allow_remote: None,
            start_gap_s: None,
        }
    }
}

#[cfg(test)]
mod clef_url_tests {
    use super::*;

    #[test]
    fn parses_the_py_default_endpoint() {
        let ep = parse_clef_url(CLEF_URL_DEFAULT).unwrap();
        assert_eq!(ep, ClefEndpoint { host: "127.0.0.1".into(), port: 11434, path: "/v1/systemone".into() });
        assert!(is_loopback_host(&ep.host));
    }

    #[test]
    fn defaults_port_and_path_and_refuses_https() {
        assert_eq!(parse_clef_url("http://localhost").unwrap().port, 80);
        assert_eq!(parse_clef_url("http://localhost").unwrap().path, "/");
        assert!(parse_clef_url("https://127.0.0.1:11434/v1/systemone").unwrap_err().contains("https is not supported"));
        assert!(parse_clef_url("http://127.0.0.1:notaport/x").is_err());
        assert!(parse_clef_url("http:///path").is_err());
    }

    #[test]
    fn loopback_check_is_by_name_or_literal() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("::1"));
        assert!(!is_loopback_host("10.0.0.5"));
        assert!(!is_loopback_host("clef.example.org"));
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelCfg {
    pub id: String,
    pub provider: String,
    #[serde(default)]
    pub context_cap: Option<u64>,
    #[serde(default)]
    pub max_requests: Option<u32>,
    #[serde(default)]
    pub slots: u32,
    #[serde(default)]
    pub slots_by_kind: BTreeMap<String, u32>,
    #[serde(default)]
    pub shared_channel: Option<String>,
    #[serde(default)]
    pub paid: bool,
    #[serde(default)]
    pub cost_cap_usd: Option<f64>,
    #[serde(default)]
    pub price: Option<Price>,
    #[serde(default)]
    pub block: Vec<BlockWindow>,
    #[serde(default)]
    pub lead_min: u32,
    #[serde(default)]
    pub retired: bool,
    /// Model family (D-107): a reviewer never shares a family with a model that fixed the unit.
    /// Empty: derived from the id by [`derive_family`].
    #[serde(default)]
    pub family: String,
    /// Strength score (D-106), e.g. the Artificial Analysis Intelligence Index. A unit promoted
    /// off a lane is only taken by a strictly stronger lane. `None`: unknown.
    #[serde(default)]
    pub strength: Option<f64>,
    /// Per-effort strength (`{ medium = 61.0, xhigh = 66.0 }`); an effort not listed uses `strength`.
    #[serde(default)]
    pub strength_by_effort: BTreeMap<String, f64>,
    /// Artificial Analysis Coding Agent Index per effort (`{ high = 58.2, max = 55.7 }`), the
    /// harness-specific coding score next to the general `strength`. Reference only: routing and
    /// promotion still read `strength` / `strength_by_effort`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub coding_index_by_effort: BTreeMap<String, f64>,
    /// `false`: the model never drives a fix lane (D-122): it may only be a subagent. Haiku is marked
    /// so on the Zene instance (its price rises past 100K context, so it is good only in a fresh
    /// subagent context). Unset means true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<bool>,
}

impl ModelCfg {
    /// Whether the model may drive a fix lane (D-122): `driver` unset or true.
    pub fn may_drive(&self) -> bool {
        self.driver.unwrap_or(true)
    }

    /// The model's family: the configured `family`, else [`derive_family`] of its id.
    pub fn family_name(&self) -> String {
        if self.family.trim().is_empty() {
            derive_family(&self.id)
        } else {
            self.family.trim().to_ascii_lowercase()
        }
    }

    /// The strength at `effort`: the per-effort value when listed, else the plain one.
    pub fn strength_at(&self, effort: Option<crate::model::Effort>) -> Option<f64> {
        effort
            .and_then(|e| self.strength_by_effort.get(e.as_str()).copied())
            .or(self.strength)
    }
}

/// The family of a model id (D-107), when providers.toml gives none: the route prefix (anything up
/// to the last `/`) is dropped, then `claude-*` is `claude`, `gpt-*` (and `o1`..`o9` ids) `openai`,
/// and anything else the first dash-separated token (`deepseek-v4.1-flash-free` -> `deepseek`,
/// `glm-5.3` -> `glm`). Lower case.
pub fn derive_family(id: &str) -> String {
    let bare = id.rsplit('/').next().unwrap_or(id).trim().to_ascii_lowercase();
    let first = bare.split(['-', '_', ':', '.']).next().unwrap_or("").to_string();
    match first.as_str() {
        "gpt" | "chatgpt" | "codex" => "openai".to_string(),
        f if f.len() == 2 && f.starts_with('o') && f[1..].chars().all(|c| c.is_ascii_digit()) => "openai".to_string(),
        _ if first.is_empty() => bare,
        _ => first,
    }
}

#[cfg(test)]
mod family_tests {
    use super::derive_family;

    #[test]
    fn family_is_derived_from_the_id_without_its_route() {
        assert_eq!(derive_family("opencode-go/deepseek-v4.1-flash"), "deepseek");
        assert_eq!(derive_family("opencode/deepseek-v4.1-flash-free"), "deepseek");
        assert_eq!(derive_family("deepseek-v4.1-flash"), "deepseek");
        assert_eq!(derive_family("claude-opus-5-5"), "claude");
        assert_eq!(derive_family("claude-haiku-5-5"), "claude");
        assert_eq!(derive_family("gpt-6-luna"), "openai");
        assert_eq!(derive_family("gpt-6.1-sol"), "openai");
        assert_eq!(derive_family("opencode-go/glm-5.3"), "glm");
        assert_eq!(derive_family("longcat-2.5-free"), "longcat");
        assert_eq!(derive_family("clef-flash"), "clef");
        assert_eq!(derive_family("Qwen3"), "qwen3");
        assert_eq!(derive_family("m"), "m");
        assert_eq!(derive_family("o3"), "openai");
    }
}

/// USD per million tokens.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BlockWindow {
    #[serde(default = "every_day")]
    pub days: String,
    pub from: String,
    pub to: String,
    #[serde(default = "utc")]
    pub tz: String,
    #[serde(default)]
    pub why: String,
}

impl Default for BlockWindow {
    fn default() -> Self {
        BlockWindow { days: every_day(), from: String::new(), to: String::new(), tz: utc(), why: String::new() }
    }
}

fn yes() -> bool {
    true
}

fn rest_default() -> u64 {
    900
}

fn limited_rest_default() -> u64 {
    1800
}

fn stall_rest_after_default() -> u32 {
    3
}

fn stall_window_default() -> u64 {
    600
}

fn first_event_default() -> u64 {
    240
}

fn quiet_default() -> u64 {
    2700
}

fn long_notice_default() -> f64 {
    6.0
}

fn every_day() -> String {
    "*".into()
}

fn utc() -> String {
    "UTC".into()
}
