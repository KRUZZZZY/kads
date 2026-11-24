//! The `pause_window` gate and the `build_pool` gate (D-66). Fixtures follow `gates.rs`.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{GateResult, QuotaSample, SessionRecord, Unit};
use kads_dispatch::clears_text_at;
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const ACCOUNTS: &str = "[[account]]\nname = \"work\"\nprovider = \"anthropic\"\n";
const QUOTAS: &str = "[[window]]\naccount = \"work\"\nwindow = \"five_hour\"\nbrake_pct = 40.0\n";
const PROVIDERS: &str = "[[provider]]\nname = \"anthropic\"\nadapter = \"claude\"\n\n[[model]]\nid = \"claude-a\"\nprovider = \"anthropic\"\nfamily = \"anthropic\"\n";

fn now() -> DateTime<Utc> {
    // 2026-11-16 12:00 UTC, a Monday.
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn config(repo_extra: &str, lanes: &str, schedule: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), format!("[repo]\nname = \"x\"\npath = \"x\"\n{repo_extra}"));
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), QUOTAS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("schedule.toml".to_string(), schedule.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn lane(name: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nrole = \"fix\"\nkind = \"any\"\nrunner = {{ model = \"claude-a\" }}\naccount = \"work\"\n{extra}\n")
}

fn unit(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = UnitStatus::Queued;
    u
}

fn world(units: Vec<Unit>, running: Vec<SessionRecord>, build_trains: usize) -> World {
    world_at(now(), units, running, build_trains)
}

fn world_at(at: DateTime<Utc>, units: Vec<Unit>, running: Vec<SessionRecord>, build_trains: usize) -> World {
    let sample = QuotaSample {
        account: "work".to_string(),
        window: WindowKind::FiveHour,
        used_pct: 10.0,
        resets_at: Some(at + Duration::hours(5)),
        observed_at: at,
        source: "test".to_string(),
    };
    World {
        now: at,
        units: units.into(),
        running,
        quota: QuotaView { samples: vec![sample], ..Default::default() },
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn result<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).expect("lane result")
}

fn running_fix(id: i64, unit: &str) -> SessionRecord {
    SessionRecord {
        id,
        unit: unit.to_string(),
        lane: "elsewhere".to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        account: Some("work".to_string()),
        model: "claude-a".to_string(),
        adapter: "claude".to_string(),
        started: now() - Duration::minutes(10),
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: None,
        detail: String::new(),
    }
}

const NOON_PAUSE: &str = "[[pause_window]]\nname = \"midday\"\nstart = \"11:00\"\nend = \"13:00\"\ntz = \"UTC\"\nstops = [\"dispatch\"]\nnote = \"owner asked\"\n";

#[test]
fn an_active_pause_refuses_every_lane_and_names_its_end() {
    let cfg = config("", &lane("A", ""), NOON_PAUSE);
    let w = world(vec![unit("U1")], Vec::new(), 0);
    let plan = evaluate(&cfg, &w);
    assert!(plan.starts.is_empty());
    let r = result(&plan, "A");
    assert!(!r.passed);
    assert_eq!(r.gate, "pause_window");
    assert!(r.reason.contains("pause window 'midday' stops dispatch until"), "{}", r.reason);
    assert_eq!(r.until, Some(Utc.with_ymd_and_hms(2026, 11, 16, 13, 0, 0).unwrap()));
    assert_eq!(r.evidence["note"], "owner asked");
    assert!(clears_text_at(r, now()).starts_with("clears at"), "{}", clears_text_at(r, now()));
}

#[test]
fn outside_the_pause_the_lane_starts_as_before() {
    let cfg = config("", &lane("A", ""), NOON_PAUSE);
    let at = Utc.with_ymd_and_hms(2026, 11, 16, 13, 0, 0).unwrap();
    let plan = evaluate(&cfg, &world_at(at, vec![unit("U1")], Vec::new(), 0));
    assert_eq!(plan.starts.len(), 1, "{:?}", plan.starts);
}

#[test]
fn no_pause_table_and_no_build_pool_change_nothing() {
    let cfg = config("", &format!("{}{}", lane("A", ""), lane("B", "")), "");
    let w = world(vec![unit("U1"), unit("U2")], Vec::new(), 0);
    let plan = evaluate(&cfg, &w);
    assert_eq!(plan.starts.len(), 2, "{:?}", plan.starts);
    assert!(plan.results.iter().all(|r| r.gate != "pause_window" && r.gate != "build_pool"));
}

#[test]
fn the_build_pool_admits_max_builds_and_refuses_the_next() {
    let pool = "\n[build_pool]\ntokens = 1\nmax_builds = 1\nmax_jobs = 2\n";
    let cfg = config(pool, &format!("{}{}", lane("A", "priority = 10\n"), lane("B", "priority = 20\n")), "");
    let plan = evaluate(&cfg, &world(vec![unit("U1"), unit("U2")], Vec::new(), 0));
    assert_eq!(plan.starts.len(), 1, "{:?}", plan.starts);
    assert_eq!(plan.starts[0].lane, "A");
    let b = result(&plan, "B");
    assert_eq!(b.gate, "build_pool");
    assert!(b.reason.contains("build pool: 1 of 1 build slots in use"), "{}", b.reason);
    assert_eq!(b.fix_hint, "repo.toml [build_pool] max_builds");
}

#[test]
fn a_running_build_or_a_merge_train_takes_the_slot() {
    let pool = "\n[build_pool]\ntokens = 1\nmax_builds = 1\nmax_jobs = 2\n";
    let cfg = config(pool, &lane("A", ""), "");
    let running = evaluate(&cfg, &world(vec![unit("U1")], vec![running_fix(1, "X1")], 0));
    assert_eq!(result(&running, "A").gate, "build_pool");
    let train = evaluate(&cfg, &world(vec![unit("U1")], Vec::new(), 1));
    let r = result(&train, "A");
    assert_eq!(r.gate, "build_pool");
    assert!(r.reason.contains("the merge train"), "{}", r.reason);
    assert_eq!(r.evidence["build_trains"], 1);
}

#[test]
fn a_running_review_session_takes_no_build_slot() {
    // A review session on a lane that is not flagged `build` does not count against max_builds.
    let pool = "\n[build_pool]\ntokens = 1\nmax_builds = 1\nmax_jobs = 2\n";
    let cfg = config(pool, &lane("A", ""), "");
    let mut review = running_fix(1, "X1");
    review.role = LaneRole::Review;
    let plan = evaluate(&cfg, &world(vec![unit("U1")], vec![review], 0));
    assert_eq!(plan.starts.len(), 1, "{:?}", plan.starts);
}
