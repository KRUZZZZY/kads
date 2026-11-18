//! Computer performance (stream/observe): CPU load, RAM, swap, free disk on the paths that matter,
//! running builds and the supervisor's own process tree. The supervisor samples once a minute and
//! keeps a bounded history in the kv store ([`HISTORY_KEY`], one point per [`HISTORY_EVERY_S`],
//! at most [`HISTORY_POINTS`]); status and the view model show the current values and that history.
//!
//! The dispatch guards stay where they were: the `ram_floor` and `disk_floor` gates stop NEW
//! starts (and `kads why` names the numbers); nothing here ever stops running work. Free disk for
//! the gate is the lowest of the configured disk path and the worktree root (where trees and their
//! builds go), see [`crate::snapshot::live_resources`].

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use kads_core::config::ConfigSet;
use kads_quota::resources::{available_ram_gb, free_disk_gb};
use kads_store::Store;
use serde_json::{json, Value};

/// kv key of the newest sample (JSON).
pub const CURRENT_KEY: &str = "machine.current";
/// kv key of the history (JSON array of compact points, oldest first).
pub const HISTORY_KEY: &str = "machine.history";
/// One history point per this many seconds.
pub const HISTORY_EVERY_S: i64 = 300;
/// History points kept (24 h at one per five minutes).
pub const HISTORY_POINTS: usize = 288;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// One reading of the machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub at: DateTime<Utc>,
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub cpus: usize,
    pub ram_avail_gb: Option<f64>,
    pub ram_total_gb: Option<f64>,
    pub swap_used_gb: Option<f64>,
    pub swap_total_gb: Option<f64>,
    /// (label, path, free GB) for each distinct filesystem that matters.
    pub disks: Vec<(String, String, Option<f64>)>,
    pub builds: usize,
    pub sessions: usize,
    /// Resident memory of the supervisor and every process below it (sessions, builds).
    pub tree_rss_gb: Option<f64>,
}

fn meminfo() -> Option<(f64, f64, f64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| -> Option<f64> {
        let line = text.lines().find(|l| l.starts_with(name))?;
        let kib: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kib * 1024.0 / GIB)
    };
    Some((field("MemTotal:")?, field("SwapTotal:")?, field("SwapFree:")?))
}

fn loadavg() -> (Option<f64>, Option<f64>) {
    let Ok(text) = std::fs::read_to_string("/proc/loadavg") else { return (None, None) };
    let mut it = text.split_whitespace().map(|x| x.parse::<f64>().ok());
    (it.next().flatten(), it.next().flatten())
}

/// The paths whose free space matters: the configured disk path (or the repository), the worktree
/// root, the state directory (the store and run folders) and the train worktree. One entry per
/// filesystem; paths that do not exist are skipped.
pub fn disk_paths(cfg: &ConfigSet, state_dir: Option<&Path>) -> Vec<(String, PathBuf)> {
    let res = &cfg.repo.resources;
    let mut candidates: Vec<(String, PathBuf)> = vec![
        ("disk_path".into(), PathBuf::from(if res.disk_path.is_empty() { &cfg.repo.repo.path } else { &res.disk_path })),
        ("worktrees".into(), PathBuf::from(&cfg.repo.repo.worktree_root)),
    ];
    if let Some(dir) = state_dir {
        candidates.push(("store".into(), dir.to_path_buf()));
    }
    if !cfg.repo.train.worktree.is_empty() {
        candidates.push(("train".into(), PathBuf::from(&cfg.repo.train.worktree)));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (label, path) in candidates {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if seen.insert(meta.dev()) {
            out.push((label, path));
        }
    }
    out
}

/// Resident memory of `root` and all its descendants, in GiB, from /proc.
pub fn tree_rss_gb(root: u32) -> Option<f64> {
    let page = 4096.0;
    let mut parent: Vec<(u32, u32, u64)> = Vec::new();
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // Fields after the command (which may hold spaces) start after the last ')'.
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 2..]) else { continue };
        let f: Vec<&str> = rest.split_whitespace().collect();
        let ppid = f.get(1).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
        let rss = f.get(21).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        parent.push((pid, ppid, rss));
    }
    let mut tree: BTreeSet<u32> = BTreeSet::from([root]);
    loop {
        let before = tree.len();
        for (pid, ppid, _) in &parent {
            if tree.contains(ppid) {
                tree.insert(*pid);
            }
        }
        if tree.len() == before {
            break;
        }
    }
    let pages: u64 = parent.iter().filter(|(p, _, _)| tree.contains(p)).map(|(_, _, r)| *r).sum();
    Some(pages as f64 * page / GIB)
}

/// Read the machine now. `builds` and `sessions` are what the caller knows is running.
pub fn sample(cfg: &ConfigSet, state_dir: Option<&Path>, builds: usize, sessions: usize, now: DateTime<Utc>) -> Sample {
    let (load1, load5) = loadavg();
    let mem = meminfo();
    Sample {
        at: now,
        load1,
        load5,
        cpus: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        ram_avail_gb: available_ram_gb(),
        ram_total_gb: mem.map(|m| m.0),
        swap_used_gb: mem.map(|m| m.1 - m.2),
        swap_total_gb: mem.map(|m| m.1),
        disks: disk_paths(cfg, state_dir)
            .into_iter()
            .map(|(label, path)| {
                let free = free_disk_gb(&path);
                (label, path.display().to_string(), free)
            })
            .collect(),
        builds,
        sessions,
        tree_rss_gb: tree_rss_gb(std::process::id()),
    }
}

fn r1(x: Option<f64>) -> Value {
    x.map_or(Value::Null, |v| json!((v * 10.0).round() / 10.0))
}

impl Sample {
    pub fn to_json(&self) -> Value {
        json!({
            "at": self.at.to_rfc3339_opts(SecondsFormat::Secs, true),
            "load1": self.load1, "load5": self.load5, "cpus": self.cpus,
            "ram_avail_gb": r1(self.ram_avail_gb), "ram_total_gb": r1(self.ram_total_gb),
            "swap_used_gb": r1(self.swap_used_gb), "swap_total_gb": r1(self.swap_total_gb),
            "disks": self.disks.iter().map(|(l, p, f)| json!({"label": l, "path": p, "free_gb": r1(*f)})).collect::<Vec<_>>(),
            "builds": self.builds, "sessions": self.sessions,
            "tree_rss_gb": r1(self.tree_rss_gb),
        })
    }

    /// The compact history point: time, load, RAM available, swap used, lowest free disk, builds.
    fn point(&self) -> Value {
        let min_disk = self.disks.iter().filter_map(|d| d.2).fold(None, |m: Option<f64>, f| Some(m.map_or(f, |m| m.min(f))));
        json!({
            "at": self.at.to_rfc3339_opts(SecondsFormat::Secs, true),
            "load1": self.load1.map(|l| (l * 10.0).round() / 10.0),
            "ram": r1(self.ram_avail_gb),
            "swap": r1(self.swap_used_gb),
            "disk": r1(min_disk),
            "builds": self.builds,
            "sessions": self.sessions,
        })
    }
}

/// Store a sample: always as the current one; into the history when the newest point is at least
/// [`HISTORY_EVERY_S`] old (or the clock went back). The history keeps [`HISTORY_POINTS`].
pub fn record(store: &Store, s: &Sample, now: DateTime<Utc>) -> kads_store::Result<()> {
    store.kv_set(CURRENT_KEY, &s.to_json().to_string(), now)?;
    let mut points: Vec<Value> = store
        .kv_get(HISTORY_KEY)?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let newest = points
        .last()
        .and_then(|p| p.get("at").and_then(Value::as_str))
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc));
    let due = newest.is_none_or(|t| now - t >= Duration::seconds(HISTORY_EVERY_S) || t > now);
    if due {
        points.push(s.point());
        if points.len() > HISTORY_POINTS {
            let drop = points.len() - HISTORY_POINTS;
            points.drain(..drop);
        }
        store.kv_set(HISTORY_KEY, &Value::Array(points).to_string(), now)?;
    }
    Ok(())
}

/// `{current, history, age_s}` for the view model: the newest sample, the last 12 history points
/// (an hour), and how old the current sample is. Null fields when nothing was recorded.
pub fn history_json(store: &Store, now: DateTime<Utc>) -> Value {
    let current: Value = store.kv_get(CURRENT_KEY).ok().flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let points: Vec<Value> = store.kv_get(HISTORY_KEY).ok().flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let age = current
        .get("at")
        .and_then(Value::as_str)
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| (now - t.with_timezone(&Utc)).num_seconds());
    let tail: Vec<Value> = points.iter().rev().take(12).rev().cloned().collect();
    json!({ "current": current, "history": tail, "age_s": age, "points": points.len() })
}

/// Text: the current reading and a short history line.
pub fn render_machine(v: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let c = v.get("current").unwrap_or(&Value::Null);
    if c.is_null() {
        let _ = writeln!(out, "  machine: no sample yet (the supervisor samples once a minute)");
        return out;
    }
    let f = |k: &str| c.get(k).and_then(Value::as_f64);
    let g = |x: Option<f64>| x.map_or_else(|| "?".to_string(), |v| format!("{v:.1}"));
    let _ = writeln!(
        out,
        "  load {} / {} cpus; RAM {} of {} GB available; swap {} of {} GB used; {} build(s), {} session(s); KADS tree {} GB",
        g(f("load1")),
        c.get("cpus").and_then(Value::as_u64).unwrap_or(0),
        g(f("ram_avail_gb")),
        g(f("ram_total_gb")),
        g(f("swap_used_gb")),
        g(f("swap_total_gb")),
        c.get("builds").and_then(Value::as_u64).unwrap_or(0),
        c.get("sessions").and_then(Value::as_u64).unwrap_or(0),
        g(f("tree_rss_gb")),
    );
    for d in c.get("disks").and_then(Value::as_array).into_iter().flatten() {
        let _ = writeln!(
            out,
            "  disk {:<10} {} GB free  {}",
            d.get("label").and_then(Value::as_str).unwrap_or(""),
            g(d.get("free_gb").and_then(Value::as_f64)),
            d.get("path").and_then(Value::as_str).unwrap_or("")
        );
    }
    let hist = v.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
    if hist.len() > 1 {
        let series = |k: &str| -> String {
            hist.iter().map(|p| p.get(k).and_then(Value::as_f64).map_or("?".to_string(), |x| format!("{x:.0}"))).collect::<Vec<_>>().join(" ")
        };
        let _ = writeln!(out, "  last hour (5 min steps): load {} | RAM GB {} | disk GB {}", series("load1"), series("ram"), series("disk"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(at: DateTime<Utc>) -> Sample {
        Sample {
            at,
            load1: Some(1.5),
            load5: Some(1.0),
            cpus: 8,
            ram_avail_gb: Some(10.0),
            ram_total_gb: Some(32.0),
            swap_used_gb: Some(0.5),
            swap_total_gb: Some(8.0),
            disks: vec![("worktrees".into(), "/x".into(), Some(100.0)), ("store".into(), "/y".into(), Some(50.0))],
            builds: 1,
            sessions: 2,
            tree_rss_gb: Some(3.0),
        }
    }

    #[test]
    fn history_is_one_point_per_five_minutes_and_bounded() {
        let store = Store::open_in_memory().unwrap();
        let t0 = DateTime::parse_from_rfc3339("2026-11-18T00:00:00Z").unwrap().with_timezone(&Utc);
        // A sample a minute for 30 hours.
        for m in 0..(30 * 60) {
            let now = t0 + Duration::minutes(m);
            record(&store, &s(now), now).unwrap();
        }
        let end = t0 + Duration::minutes(30 * 60 - 1);
        let v = history_json(&store, end);
        assert_eq!(v["points"], json!(HISTORY_POINTS));
        assert_eq!(v["history"].as_array().unwrap().len(), 12);
        assert_eq!(v["current"]["disks"][1]["free_gb"], json!(50.0));
        assert_eq!(v["history"][0]["disk"], json!(50.0), "the point keeps the lowest free disk");
        assert!(render_machine(&v).contains("RAM 10.0 of 32.0 GB available"));
    }

    #[test]
    fn the_own_process_tree_has_some_memory() {
        assert!(tree_rss_gb(std::process::id()).unwrap() > 0.0);
    }
}
