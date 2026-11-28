//! D-183: a unit with a session of its own still running is not started again, whatever its status
//! says. Live 2026-11-27/28: a fix job's unit was released as stuck while the job was still in its
//! post-session checks, claimed a second time, and the first job then set it in-qa; a review started
//! beside the second fix session on the same worktree and was voided ("worktree left dirty",
//! "HEAD moved with verdict ...") nine times in 18 hours.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::{SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"

[[model]]
id = "fix-m"
provider = "fakep"
family = "fixers"

[[model]]
id = "review-m"
provider = "fakep"
family = "reviewers"
"#;

const LANES: &str = r#"
[[lane]]
name = "fixer"
kind = "bug"
role = "fix"
runner = { model = "fix-m" }
max_pct = 1.0
max_open = 0

[[lane]]
name = "fixer-2"
kind = "bug"
role = "fix"
runner = { model = "fix-m" }
max_pct = 1.0
max_open = 0

[[lane]]
name = "reviewer"
kind = "any"
role = "review"
runner = { model = "review-m" }
max_open = 0
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0).unwrap()
}

fn config() -> ConfigSet {
    let mut s = BTreeMap::new();
    s.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    s.insert("providers.toml".to_string(), PROVIDERS.to_string());
    s.insert("lanes.toml".to_string(), LANES.to_string());
    s.insert("policy.toml".to_string(), "[global]\nmax_concurrent = 8\n".to_string());
    from_sources(Path::new("."), &s).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn world(units: Vec<Unit>, running: Vec<SessionRecord>) -> World {
    World {
        now: now(),
        units: units.into(),
        running,
        quota: QuotaView::default(),
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn unit(id: &str, status: UnitStatus) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - Duration::minutes(40));
    u.status = status;
    u.data = serde_json::json!({ "fixer_model": "fix-m", "fix_models": ["fix-m"] });
    u
}

/// A fix session of `unit` on lane `fixer`, still running.
fn fix_session(unit: &str) -> SessionRecord {
    SessionRecord {
        id: 4532,
        unit: unit.to_string(),
        lane: "fixer".to_string(),
        role: LaneRole::Fix,
        purpose: "fix".to_string(),
        account: None,
        model: "fix-m".to_string(),
        adapter: "fake".to_string(),
        started: now() - Duration::minutes(1),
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

fn starts_of(plan: &Plan, lane: &str) -> Vec<String> {
    plan.starts.iter().filter(|s| s.lane == lane).map(|s| s.unit.clone()).collect()
}

#[test]
fn a_unit_in_qa_whose_fix_session_still_runs_is_not_reviewed() {
    let cfg = config();
    let units = vec![unit("new-p18-14", UnitStatus::InQa)];

    let plan = evaluate(&cfg, &world(units.clone(), vec![fix_session("new-p18-14")]));
    assert!(starts_of(&plan, "reviewer").is_empty(), "no review beside a running fix session: {:?}", plan.starts);

    // The same unit with no session running is reviewed as before.
    let plan = evaluate(&cfg, &world(units, Vec::new()));
    assert_eq!(starts_of(&plan, "reviewer"), vec!["new-p18-14".to_string()]);
}

#[test]
fn another_unit_in_qa_is_still_reviewed_beside_it() {
    let cfg = config();
    let units = vec![unit("new-p18-14", UnitStatus::InQa), unit("new-p9-78", UnitStatus::InQa)];
    let plan = evaluate(&cfg, &world(units, vec![fix_session("new-p18-14")]));
    assert_eq!(starts_of(&plan, "reviewer"), vec!["new-p9-78".to_string()]);
}

#[test]
fn a_queued_unit_whose_session_still_runs_is_not_claimed_a_second_time() {
    let cfg = config();
    let units = vec![unit("new-p10-351", UnitStatus::Queued)];
    let plan = evaluate(&cfg, &world(units.clone(), vec![fix_session("new-p10-351")]));
    assert!(plan.starts.is_empty(), "no second session on the unit: {:?}", plan.starts);

    let plan = evaluate(&cfg, &world(units, Vec::new()));
    assert_eq!(plan.starts.len(), 1, "{:?}", plan.starts);
}
