//! providers.toml: how to reach each provider (`[[provider]]`) and the models it serves (`[[model]]`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProvidersFile {
    pub provider: Vec<Provider>,
    pub model: Vec<ModelCfg>,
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
    #[serde(default)]
    pub family: String,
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
