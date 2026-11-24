//! The work-account guard at the dispatch gates (D-130..D-132): the `account_protect` and
//! `weekly_reserve` gates name the rule and the next allowed time, a quota-blocked lane names the
//! failover target's refusal, and the lane's sandbox wall decides rule (b).
//!
//! 2026-11-23 is a Monday; Europe/London is UTC in November.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus, WindowKind};
use kads_core::records::{GateResult, QuotaSample, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const ACCOUNTS: &str = r#"
[[account]]
name = "personal"
provider = "anthropic"

[[account]]
name = "work"
provider = "anthropic"

[[account.protect]]
days = "Mon-Fri"
from = "09:00"
to = "17:00"
tz = "Europe/London"

[account.weekly_reserve]
per_protected_hour_pct = 2.4
learn = false

[[failover]]
from = "personal"
to = "work"
"#;

const QUOTAS: &str = r#"
[[window]]
account = "personal"
window = "five_hour"

[[window]]
account = "work"
window = "five_hour"
on_stale = "use_last"

[[window]]
account = "work"
window = "seven_day"
on_stale = "use_last"
"#;

/// `wall` is the claude sandbox's wall limit ("" for no sandbox).
fn config(lanes: &str, wall: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    let sandbox = if wall.is_empty() { String::new() } else { "sandbox = \"claude-session\"\n".to_string() };
    sources.insert(
        "providers.toml".to_string(),
        format!("[[provider]]\nname = \"anthropic\"\nadapter = \"claude\"\n{sandbox}\n[[model]]\nid = \"claude-a\"\nprovider = \"anthropic\"\n"),
    );
    if !wall.is_empty() {
        sources.insert(
            "sandboxes.toml".to_string(),
            format!("[[sandbox]]\nname = \"claude-session\"\nbackend = \"bwrap\"\nlimits = {{ wall = \"{wall}\" }}\n"),
        );
    }
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), QUOTAS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn lane(name: &str, account: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrole = \"fix\"\nkind = \"any\"\nrunner = {{ model = \"claude-a\" }}\naccount = \"{account}\"\n")
}

fn mon(days: i64, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 23, h, m, 0).unwrap() + Duration::days(days)
}

fn sample(account: &str, window: WindowKind, used: f64, resets: Option<DateTime<Utc>>, at: DateTime<Utc>) -> QuotaSample {
    QuotaSample { account: account.into(), window, used_pct: used, resets_at: resets, observed_at: at, source: "test".into() }
}

/// Personal at its limit for three days; work idle (or in a window resetting at `work_resets`),
/// its week at `weekly`.
fn world(now: DateTime<Utc>, work_resets: Option<DateTime<Utc>>, weekly: f64) -> World {
    let mut u = Unit::new("U1", UnitKind::Feature, "title", now);
    u.status = UnitStatus::Queued;
    World {
        now,
        units: vec![u].into(),
        running: Vec::new(),
        quota: QuotaView {
            samples: vec![
                sample("personal", WindowKind::FiveHour, 100.0, Some(now + Duration::days(3)), now),
                sample("work", WindowKind::FiveHour, if work_resets.is_some() { 20.0 } else { 0.0 }, work_resets, now),
                sample("work", WindowKind::SevenDay, weekly, Some(Utc.with_ymd_and_hms(2026, 11, 25, 0, 0, 0).unwrap()), now),
            ],
            ..Default::default()
        },
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn result_of<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

fn refused(plan: &Plan, lane: &str, gate: &str) -> GateResult {
    let r = result_of(plan, lane).clone();
    assert!(!r.passed, "lane {lane} should be refused, got start: {}", r.reason);
    assert_eq!(r.gate, gate, "lane {lane} refused at the wrong gate: {}", r.reason);
    r
}

#[test]
fn a_personal_lane_at_mon_1200_names_work_protection_and_the_next_allowed_time() {
    let cfg = config(&lane("L", "personal"), "3h");
    let plan = evaluate(&cfg, &world(mon(0, 12, 0), None, 10.0));
    let r = refused(&plan, "L", "account_protect");
    assert!(r.reason.contains("account personal five_hour limit"), "{}", r.reason);
    assert!(
        r.reason.contains(
            "failover to work refused: work protected 09:00-17:00 Mon-Fri Europe/London: inside protected hours; next start allowed after Mon 11-23 17:00"
        ),
        "{}",
        r.reason
    );
    assert_eq!(r.until, Some(mon(0, 17, 0)));
    assert!(plan.starts.is_empty());
}

#[test]
fn a_work_lane_inside_protected_hours_is_refused_at_account_protect() {
    let cfg = config(&lane("W", "work"), "3h");
    let plan = evaluate(&cfg, &world(mon(0, 12, 0), None, 10.0));
    let r = refused(&plan, "W", "account_protect");
    assert!(r.reason.starts_with("work protected 09:00-17:00 Mon-Fri"), "{}", r.reason);
    assert!(r.fix_hint.contains("account.protect"), "{}", r.fix_hint);
}

#[test]
fn the_lane_wall_decides_whether_a_window_is_long_enough() {
    // Mon 04:30, work's window resets 08:00. A 3h wall ends 07:30: the start fails over to work.
    let cfg = config(&lane("L", "personal"), "3h");
    let plan = evaluate(&cfg, &world(mon(0, 4, 30), Some(mon(0, 8, 0)), 10.0));
    assert_eq!(plan.starts.len(), 1, "{:?}", result_of(&plan, "L"));
    assert_eq!(plan.starts[0].account.as_deref(), Some("work"));
    assert!(plan.starts[0].via_failover);
    // A 4h wall would outlast the window.
    let cfg = config(&lane("L", "personal"), "4h");
    let plan = evaluate(&cfg, &world(mon(0, 4, 30), Some(mon(0, 8, 0)), 10.0));
    let r = refused(&plan, "L", "account_protect");
    assert!(r.reason.contains("wall 4h00m"), "{}", r.reason);
    // No sandbox wall: five hours are assumed.
    let cfg = config(&lane("L", "personal"), "");
    let plan = evaluate(&cfg, &world(mon(0, 4, 30), Some(mon(0, 8, 0)), 10.0));
    refused(&plan, "L", "account_protect");
}

#[test]
fn mon_1705_fails_over_and_the_weekly_reserve_gate_holds_a_nearly_spent_week() {
    let cfg = config(&lane("L", "personal"), "3h");
    let plan = evaluate(&cfg, &world(mon(0, 17, 5), None, 50.0));
    assert_eq!(plan.starts.len(), 1, "{:?}", result_of(&plan, "L"));
    assert_eq!(plan.starts[0].account.as_deref(), Some("work"));
    // At 80% the Tuesday reserve (5 + 2.4 x 8 = 24.2) is reached.
    let plan = evaluate(&cfg, &world(mon(0, 17, 5), None, 80.0));
    let r = refused(&plan, "L", "weekly_reserve");
    assert!(r.reason.contains("failover to work refused: work weekly reserve: seven_day at 80% >= 75.8%"), "{}", r.reason);
    assert!(r.reason.contains("8 protected h left"), "{}", r.reason);
    // Tue 17:30: only the margin is kept, 90% is fine.
    let plan = evaluate(&cfg, &world(mon(1, 17, 30), None, 90.0));
    assert_eq!(plan.starts.len(), 1, "{:?}", result_of(&plan, "L"));
}
