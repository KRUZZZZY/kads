//! The `patrol` schedule task (D-90): automatic bug-finding scans of the product source.
//!
//! Each run submits at most one scan unit (`[patrol].kind`, a manual trigger of pipeline.toml) for
//! one area of the source at the current fix base. The scan's role runs the finder read-only (its
//! agent is whatever roles.toml names: any model, any harness), and its findings enter the queue
//! through intake (`kads_job::intake::admit_children`). The job refuses, with the reason as its
//! summary line, while patrol is off, outside `off_peak`, while a scan is in flight, once
//! `runs_per_day` scans were submitted this UTC day, or while `max_open_findings` patrol findings
//! are open and not yet reviewed.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Duration, Utc};
use kads_core::config::policy::PatrolCfg;
use kads_core::config::ConfigSet;
use kads_core::model::{StepState, UnitStatus};
use kads_core::records::Unit;
use kads_core::timeutil::TimeWindow;
use kads_store::Store;
use serde_json::{json, Value};

/// One area's sweep record in kv `patrol.area.<area>`.
fn area_key(area: &str) -> String {
    format!("patrol.area.{area}")
}

fn is_scan(u: &Unit, cfg: &PatrolCfg) -> bool {
    u.data.get("kind").and_then(Value::as_str) == Some(cfg.kind.as_str())
}

/// A scan unit still to run or running (not waiting for its findings' fixes, not finished).
fn in_flight(u: &Unit) -> bool {
    let waiting_children = u.data.get("join").is_some();
    match u.state {
        Some(StepState::Pending | StepState::Waiting | StepState::Running) => !waiting_children,
        Some(_) => false,
        None => u.status.is_open() && !waiting_children,
    }
}

/// A patrol finding that is open and not reviewed yet: queued, in rework or being fixed.
fn open_unreviewed(u: &Unit) -> bool {
    u.data.pointer("/intake/source").and_then(Value::as_str) == Some("patrol")
        && u.data.pointer("/intake/decision").and_then(Value::as_str) == Some("queued")
        && u.status.is_open()
        && !u.status.awaiting_review()
        && u.status != UnitStatus::Reviewing
}

/// The reason the job must not submit a scan now, or None.
pub fn hold_reason(cfg: &PatrolCfg, units: &[Unit], now: DateTime<Utc>) -> Result<Option<String>> {
    if !cfg.enabled {
        return Ok(Some("patrol off ([patrol].enabled = false)".into()));
    }
    if let Some(op) = &cfg.off_peak {
        let window = TimeWindow::parse(&op.days, &op.from, &op.to, &op.tz).map_err(|e| anyhow!("[patrol].off_peak: {e}"))?;
        if window.blocks(now, Duration::zero()).is_none() {
            return Ok(Some(format!("outside off-peak hours ({} {}-{} {})", op.days, op.from, op.to, op.tz)));
        }
    }
    if let Some(u) = units.iter().find(|u| is_scan(u, cfg) && in_flight(u)) {
        return Ok(Some(format!("scan {} still in flight", u.id)));
    }
    let today = now.date_naive();
    let runs = units.iter().filter(|u| is_scan(u, cfg) && u.created_at.date_naive() == today).count();
    if runs >= cfg.runs_per_day as usize {
        return Ok(Some(format!("daily budget used: {runs} of runs_per_day {} scans today", cfg.runs_per_day)));
    }
    let open = units.iter().filter(|u| open_unreviewed(u)).count();
    if open >= cfg.max_open_findings as usize {
        return Ok(Some(format!(
            "paused: {open} patrol findings open and unreviewed (max_open_findings {})",
            cfg.max_open_findings
        )));
    }
    Ok(None)
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    kads_adapters::gitsafe::guard(repo, args).map_err(anyhow::Error::msg)?;
    let out = Command::new("git").arg("-C").arg(repo).args(args).envs(kads_adapters::gitsafe::ceiling_env(repo)).output()?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The areas to choose from: `[patrol].areas`, else every directory directly under `area_root` at `base`.
fn areas(cfg: &PatrolCfg, repo: &Path, base: &str) -> Result<Vec<String>> {
    if !cfg.areas.is_empty() {
        return Ok(cfg.areas.clone());
    }
    let root = cfg.area_root.trim_matches('/');
    let listing = git(repo, &["ls-tree", "-d", "--name-only", &format!("{base}:{root}")])?;
    Ok(listing.lines().filter(|l| !l.is_empty()).map(|l| if root.is_empty() { l.to_string() } else { format!("{root}/{l}") }).collect())
}

/// One candidate area: the last commit that touched it at `base`, and when this job last swept it.
#[derive(Debug, Clone, PartialEq)]
pub struct AreaState {
    pub area: String,
    pub head: String,
    pub head_time: i64,
    pub swept_head: Option<String>,
    pub swept_at: Option<DateTime<Utc>>,
}

impl AreaState {
    pub fn changed(&self) -> bool {
        self.swept_head.as_deref() != Some(self.head.as_str())
    }
}

/// The area to scan: one changed since it was last swept (never-swept first, then the one swept
/// longest ago, then the most recent change); with none changed, the one swept longest ago.
pub fn pick_area(states: &[AreaState]) -> Option<(&AreaState, &'static str)> {
    let order = |a: &&AreaState, b: &&AreaState| {
        a.swept_at.cmp(&b.swept_at).then(b.head_time.cmp(&a.head_time)).then(a.area.cmp(&b.area))
    };
    if let Some(a) = states.iter().filter(|s| s.changed() && !s.head.is_empty()).min_by(order) {
        return Some((a, "changed since it was last swept"));
    }
    states.iter().filter(|s| !s.head.is_empty()).min_by(order).map(|a| (a, "least recently swept"))
}

/// The `patrol` job: submit one scan, or say why not.
pub fn patrol_job(store: &mut Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    let cfg = &set.policy.patrol;
    let units = store.list_units()?;
    if let Some(why) = hold_reason(cfg, &units, now)? {
        return Ok(why);
    }
    let repo = Path::new(&set.repo.repo.path);
    let base = kads_train::train::current_fix_base(store, &set.repo)?;
    let mut states = Vec::new();
    for area in areas(cfg, repo, &base)? {
        let last = git(repo, &["log", "-1", "--format=%H %ct", &base, "--", &area]).unwrap_or_default();
        let mut parts = last.split_whitespace();
        let head = parts.next().unwrap_or("").to_string();
        let head_time = parts.next().and_then(|t| t.parse().ok()).unwrap_or(0);
        let rec: Option<Value> = store.kv_get(&area_key(&area))?.and_then(|t| serde_json::from_str(&t).ok());
        let swept_head = rec.as_ref().and_then(|r| r.get("head")).and_then(Value::as_str).map(str::to_string);
        let swept_at = rec
            .as_ref()
            .and_then(|r| r.get("at"))
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc));
        states.push(AreaState { area, head, head_time, swept_head, swept_at });
    }
    let Some((pick, why)) = pick_area(&states) else {
        return Ok(format!("no area with source at {base} (areas: {})", states.len()));
    };
    let files = area_files(repo, &base, &pick.area, cfg.max_files as usize)?;
    let scans = units.iter().filter(|u| is_scan(u, cfg)).count();
    let angle = if cfg.angles.is_empty() { None } else { Some(cfg.angles[scans % cfg.angles.len()].clone()) };
    let mut extra = json!({
        "area": pick.area,
        "base": base,
        "area_head": pick.head,
        "files": files,
        "max_findings": cfg.max_findings_per_run,
    });
    if let Some(a) = &angle {
        extra["angle"] = json!(a);
    }
    let id = kads_job::pipeline::submit(store, set, &cfg.kind, &pick.area, now, extra)?;
    store.kv_set(&area_key(&pick.area), &json!({ "head": pick.head, "at": now.to_rfc3339(), "unit": id }).to_string(), now)?;
    Ok(format!("submitted scan {id} of {} ({why}; {} files listed)", pick.area, files.len()))
}

/// The files of an area at `base`, most recently changed first, at most `max`.
fn area_files(repo: &Path, base: &str, area: &str, max: usize) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let recent = git(repo, &["log", "--name-only", "--format=", "-n", "300", base, "--", area]).unwrap_or_default();
    let all = git(repo, &["ls-tree", "-r", "--name-only", base, "--", area])?;
    let present: BTreeSet<&str> = all.lines().collect();
    for f in recent.lines().chain(all.lines()) {
        if out.len() >= max {
            break;
        }
        if !f.is_empty() && present.contains(f) && seen.insert(f.to_string()) {
            out.push(f.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use kads_core::config::policy::OffPeakCfg;
    use kads_core::model::UnitKind;

    fn t(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 18, h, 0, 0).unwrap()
    }

    fn on() -> PatrolCfg {
        PatrolCfg { enabled: true, runs_per_day: 2, max_open_findings: 2, ..PatrolCfg::default() }
    }

    fn scan(id: &str, state: StepState, at: DateTime<Utc>) -> Unit {
        let mut u = Unit::new(id, UnitKind::Bug, "patrol: src/a", at);
        u.data = json!({ "kind": "patrol" });
        u.state = Some(state);
        u
    }

    fn finding(id: &str, status: UnitStatus) -> Unit {
        let mut u = Unit::new(id, UnitKind::Bug, "f", t(1));
        u.status = status;
        u.data = json!({ "intake": { "source": "patrol", "decision": "queued" } });
        u
    }

    #[test]
    fn off_by_default_and_says_so() {
        let why = hold_reason(&PatrolCfg::default(), &[], t(3)).unwrap().unwrap();
        assert!(why.contains("patrol off"), "{why}");
    }

    #[test]
    fn off_peak_window_is_respected() {
        let mut cfg = on();
        cfg.off_peak = Some(OffPeakCfg { days: "mon-sun".into(), from: "22:00".into(), to: "06:00".into(), tz: "UTC".into() });
        assert!(hold_reason(&cfg, &[], t(12)).unwrap().unwrap().contains("off-peak"));
        assert_eq!(hold_reason(&cfg, &[], t(23)).unwrap(), None);
    }

    #[test]
    fn one_scan_in_flight_and_a_daily_budget() {
        let cfg = on();
        let running = scan("P1", StepState::Running, t(1));
        assert!(hold_reason(&cfg, &[running], t(3)).unwrap().unwrap().contains("in flight"));
        let done = |id: &str| scan(id, StepState::Done, t(1));
        assert!(hold_reason(&cfg, &[done("P1"), done("P2")], t(3)).unwrap().unwrap().contains("daily budget"));
        // A scan waiting for its findings' fixes (join) is not in flight.
        let mut joined = scan("P3", StepState::Waiting, t(1));
        joined.data["join"] = json!("all-children");
        assert_eq!(hold_reason(&cfg, &[joined], t(3)).unwrap(), None);
    }

    #[test]
    fn open_unreviewed_findings_pause_the_patrol() {
        let cfg = on();
        let units = vec![finding("F1", UnitStatus::Queued), finding("F2", UnitStatus::Fixing)];
        assert!(hold_reason(&cfg, &units, t(3)).unwrap().unwrap().contains("max_open_findings"));
        // Reviewed or done findings do not count.
        let units = vec![finding("F1", UnitStatus::InQa), finding("F2", UnitStatus::Accepted)];
        assert_eq!(hold_reason(&cfg, &units, t(3)).unwrap(), None);
    }

    #[test]
    fn changed_areas_first_then_least_recently_swept() {
        let st = |area: &str, head: &str, swept: Option<&str>, at: Option<u32>, ht: i64| AreaState {
            area: area.into(),
            head: head.into(),
            head_time: ht,
            swept_head: swept.map(str::to_string),
            swept_at: at.map(t),
        };
        let states = vec![st("a", "h1", Some("h1"), Some(1), 10), st("b", "h2", Some("h0"), Some(5), 20), st("c", "h3", None, None, 5)];
        let (pick, why) = pick_area(&states).unwrap();
        assert_eq!((pick.area.as_str(), why), ("c", "changed since it was last swept"));
        let states = vec![st("a", "h1", Some("h1"), Some(3), 10), st("b", "h2", Some("h2"), Some(1), 20)];
        let (pick, why) = pick_area(&states).unwrap();
        assert_eq!((pick.area.as_str(), why), ("b", "least recently swept"));
    }
}
