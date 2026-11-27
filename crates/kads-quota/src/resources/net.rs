//! D-176: is the internet reachable? The live supervisor probes `[resources] network_probe_hosts`
//! (resolve the name, then open a TCP connection) at most every `network_probe_every_s` seconds and
//! stores the answer in kv [`KV_KEY`]; the `network` dispatch gate reads that record, so `kads why`,
//! the UI and the tests never touch the network themselves.

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// kv key of the last probe, as JSON ([`NetProbe`]).
pub const KV_KEY: &str = "net.probe";

/// How long one probe may take in all. Every host is tried at once; a host whose name lookup hangs
/// (the resolver's own timeouts can reach tens of seconds) is left behind on its thread.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// One probe's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetProbe {
    pub at: DateTime<Utc>,
    /// At least one host answered.
    pub up: bool,
    /// The host that answered, or each host's failure (`host: error`), joined with `; `.
    pub detail: String,
    /// When the network was last seen down without a break since (the start of this outage).
    /// None while up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_since: Option<DateTime<Utc>>,
}

/// Whether one `host:port` can be reached: its name resolves and a TCP connection to one of its
/// addresses opens within `timeout`. The error names the failing step.
pub fn reach(host: &str, timeout: Duration) -> Result<(), String> {
    let addrs: Vec<_> = host.to_socket_addrs().map_err(|e| format!("resolve: {e}"))?.collect();
    if addrs.is_empty() {
        return Err("resolve: no address".to_string());
    }
    let mut last = String::new();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(_) => return Ok(()),
            Err(e) => last = format!("connect {addr}: {e}"),
        }
    }
    Err(last)
}

/// Probe `hosts` in parallel; up when any one answers within `timeout`. `(up, detail)`.
/// No hosts: up (nothing to judge by).
pub fn probe(hosts: &[String], timeout: Duration) -> (bool, String) {
    if hosts.is_empty() {
        return (true, "no hosts to probe".to_string());
    }
    let (tx, rx) = mpsc::channel();
    for host in hosts {
        let tx = tx.clone();
        let host = host.clone();
        thread::spawn(move || {
            let got = reach(&host, timeout);
            let _ = tx.send((host, got));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let mut failures: Vec<String> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok((host, Ok(()))) => return (true, format!("{host} reachable")),
            Ok((host, Err(e))) => failures.push(format!("{host}: {e}")),
            Err(_) => break,
        }
    }
    for host in hosts {
        if !failures.iter().any(|f| f.starts_with(&format!("{host}: "))) {
            failures.push(format!("{host}: no answer within {}s", timeout.as_secs()));
        }
    }
    (false, failures.join("; "))
}

/// The record after a probe at `now` that found `up`, given the previous record: `down_since` keeps
/// the start of an outage that goes on.
pub fn record(prev: Option<&NetProbe>, now: DateTime<Utc>, up: bool, detail: String) -> NetProbe {
    let down_since = if up { None } else { Some(prev.and_then(|p| p.down_since).unwrap_or(now)) };
    NetProbe { at: now, up, detail, down_since }
}

/// Parse a stored record; None when absent or unreadable.
pub fn parse(text: &str) -> Option<NetProbe> {
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_listening_loopback_port_is_up_and_a_closed_one_is_down() {
        let open = TcpListener::bind("127.0.0.1:0").unwrap();
        let open_addr = open.local_addr().unwrap().to_string();
        // Bind then drop: the port is (almost surely) closed now.
        let closed_addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();

        let (up, detail) = probe(&[closed_addr.clone(), open_addr.clone()], Duration::from_secs(2));
        assert!(up, "{detail}");
        assert_eq!(detail, format!("{open_addr} reachable"));

        let (up, detail) = probe(std::slice::from_ref(&closed_addr), Duration::from_secs(2));
        assert!(!up);
        assert!(detail.starts_with(&format!("{closed_addr}: connect")), "{detail}");
    }

    #[test]
    fn a_host_without_a_port_is_down_and_no_hosts_is_up() {
        // Refused before any lookup (no port), so the test sends nothing beyond the host.
        let (up, detail) = probe(&["no-port-here".to_string()], Duration::from_secs(1));
        assert!(!up);
        assert!(detail.starts_with("no-port-here: resolve:"), "{detail}");
        assert!(probe(&[], Duration::from_secs(1)).0);
    }

    #[test]
    fn down_since_keeps_the_start_of_an_outage() {
        let t0 = DateTime::parse_from_rfc3339("2026-11-27T10:00:00Z").unwrap().with_timezone(&Utc);
        let t1 = t0 + chrono::Duration::minutes(1);
        let first = record(None, t0, false, "x".into());
        assert_eq!(first.down_since, Some(t0));
        let second = record(Some(&first), t1, false, "x".into());
        assert_eq!(second.down_since, Some(t0));
        let back = record(Some(&second), t1, true, "ok".into());
        assert_eq!(back.down_since, None);
        assert_eq!(parse(&serde_json::to_string(&back).unwrap()), Some(back));
    }
}
