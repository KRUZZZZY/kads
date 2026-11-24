//! The `pace` dispatch gate (D-54): a paced account's fix starts are capped by its level, its
//! unpaced review starts are not, and a config without `[[pace]]` changes nothing.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::explain::render_why;
use kads_dispatch::world::{Resources, World};
use kads_quota::pace::Pace;
use kads_quota::QuotaView;

const PROVIDERS: &str = r#"
[[provider]]
name = "openai"
adapter = "fake"

[[model]]
id = "m1"
provider = "openai"
"#;

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "openai"
check_config_dir = false
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap()
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

/// Two lanes on the codex account: a fix lane and a review lane.
fn lanes() -> String {
    let lane = |name: &str, role: &str| {
        format!(
            "[[lane]]\nname = \"{name}\"\nrole = \"{role}\"\nkind = \"any\"\nrunner = {{ model = \"m1\" }}\naccount = \"codex\"\n\n"
        )
    };
    format!("{}{}", lane("fixer", "fix"), lane("reviewer", "review"))
}

/// Fix at level 3 (no fix), review unpaced by the table below.
const PACED: &str = r#"
[[pace]]
account = "codex"
unpaced = ["review"]
"#;

fn level3() -> Pace {
    Pace {
        level: 3,
        changed: now() - Duration::hours(1),
        why: "burn 2.4%/h > budget 0.7%/h".to_string(),
        used: 60.0,
        hours_left: Some(100.0),
        budget_pct_h: Some(0.7),
        burn_pct_h: Some(2.4),
        scope: false,
        fix_factor: 0.0,
        qa_max: None,
        others_available: false,
        at: now(),
    }
}

fn world(paces: BTreeMap<String, Pace>) -> World {
    let mut fix = Unit::new("U1", UnitKind::Feature, "fix me".to_string(), now());
    fix.status = UnitStatus::Queued;
    let mut review = Unit::new("U2", UnitKind::Feature, "review me".to_string(), now());
    review.status = UnitStatus::InQa;
    World {
        now: now(),
        units: vec![fix, review].into(),
        running: Vec::new(),
        quota: QuotaView { paces, ..Default::default() },
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn started(plan: &Plan) -> Vec<(String, String)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect()
}

fn gate_of<'a>(plan: &'a Plan, lane: &str) -> &'a kads_core::records::GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for {lane}"))
}

#[test]
fn a_paced_account_at_level_3_starts_no_fix_but_its_unpaced_review_still_starts() {
    let cfg = config(&lanes(), PACED);
    let mut paces = BTreeMap::new();
    paces.insert("codex".to_string(), level3());
    let w = world(paces);
    let plan = evaluate(&cfg, &w);

    assert_eq!(started(&plan), vec![("reviewer".to_string(), "U2".to_string())]);
    let fixer = gate_of(&plan, "fixer");
    assert_eq!(fixer.gate, "pace", "{fixer:?}");
    assert_eq!(
        fixer.reason,
        "pace codex level 3: fix sessions capped at 0 (burn 2.4%/h > budget 0.7%/h)"
    );
    assert_eq!(fixer.evidence["level"], 3);
    assert_eq!(fixer.evidence["cap"], 0);

    // The reason shows in the why text that `kads why` prints.
    let text = render_why(&cfg, &w, &plan, Some("fixer"), false);
    assert!(text.contains("BLOCKED at pace"), "{text}");
    assert!(text.contains("pace codex level 3: fix sessions capped at 0"), "{text}");
    assert!(gate_of(&plan, "reviewer").passed);
}

#[test]
fn with_no_pace_table_a_stored_pace_changes_nothing() {
    let cfg = config(&lanes(), "");
    let mut paces = BTreeMap::new();
    paces.insert("codex".to_string(), level3());
    let plan = evaluate(&cfg, &world(paces));
    assert_eq!(
        started(&plan),
        vec![("fixer".to_string(), "U1".to_string()), ("reviewer".to_string(), "U2".to_string())]
    );

    let plan = evaluate(&cfg, &world(BTreeMap::new()));
    assert_eq!(plan.starts.len(), 2);
}

#[test]
fn a_stale_pace_leaves_the_ceiling_alone() {
    let cfg = config(&lanes(), PACED);
    let mut stale = level3();
    stale.at = now() - Duration::hours(2);
    let mut paces = BTreeMap::new();
    paces.insert("codex".to_string(), stale);
    let plan = evaluate(&cfg, &world(paces));
    assert_eq!(
        started(&plan),
        vec![("fixer".to_string(), "U1".to_string()), ("reviewer".to_string(), "U2".to_string())]
    );
}
