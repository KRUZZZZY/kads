//! The Terra sweep gate in dispatch (D-57): while the tick reports the gate exclusive, a lane starts
//! only a Terra unit or an exempt feature. With no `[sweep_gate]` table nothing changes.
use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, WindowKind};
use kads_core::records::{GateResult, QuotaSample, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use serde_json::json;

const REPO: &str = "[repo]\nname = \"x\"\npath = \"x\"\n";
const ACCOUNTS: &str = r#"
[[account]]
name = "personal"
provider = "anthropic"
[[account]]
name = "work"
provider = "anthropic"
"#;
const QUOTAS: &str = r#"
[[window]]
account = "personal"
window = "five_hour"
[[window]]
account = "work"
window = "five_hour"
"#;

/// The instance's item filter and the two owner allowances, as policy.toml writes them.
const SWEEP: &str = r#"
[sweep_gate]
enabled = true
activate_after_train = 26
kinds = ["buttons", "session"]
item_filter = 'unit.terra or unit.angle == "gui-sweep"'
exclusive_exempt = 'unit.kind == "feature" and (lane.account == "work" or lane.difficulty_ladder)'
"#;

fn providers() -> String {
    r#"
[[provider]]
name = "anthropic"
adapter = "claude"
[[model]]
id = "claude-a"
provider = "anthropic"
family = "anthropic"
"#
    .to_string()
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), format!("{REPO}\n"));
    sources.insert("providers.toml".to_string(), providers());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), QUOTAS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

/// One lane on claude-a. The account defaults to `work` unless `extra` names one.
fn lane(name: &str, kind: &str, extra: &str) -> String {
    let account = if extra.contains("account =") { String::new() } else { "account = \"work\"\n".to_string() };
    format!(
        "[[lane]]\nname = \"{name}\"\nrole = \"fix\"\nkind = \"{kind}\"\nrunner = {{ model = \"claude-a\" }}\n{account}{extra}\n"
    )
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap()
}

fn unit(id: &str, kind: UnitKind) -> Unit {
    Unit::new(id, kind, format!("title {id}"), now())
}

fn terra(id: &str) -> Unit {
    let mut u = unit(id, UnitKind::Bug);
    u.data = json!({ "terra": true });
    u
}

fn sample(account: &str, used_pct: f64, observed: DateTime<Utc>) -> QuotaSample {
    QuotaSample {
        account: account.to_string(),
        window: WindowKind::FiveHour,
        used_pct,
        resets_at: Some(observed + Duration::hours(5)),
        observed_at: observed,
        source: "test".to_string(),
    }
}

fn world(units: Vec<Unit>, exclusive: Option<bool>) -> World {
    let mut signals = BTreeMap::new();
    if let Some(on) = exclusive {
        signals.insert("sweep_exclusive".to_string(), on);
    }
    World {
        now: now(),
        units,
        running: Vec::new(),
        // Both accounts healthy at 10%, so the lane's account is admitted.
        quota: QuotaView {
            samples: vec![sample("work", 10.0, now()), sample("personal", 10.0, now())],
            ..Default::default()
        },
        rests: Vec::new(),
        signals,
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
    }
}

fn started(plan: &Plan) -> Vec<(String, String)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect()
}

fn result_of<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

/// Lane `fix` takes any bug or feature; the exempt lane is a feature lane on the work account.
fn fix_lane_config() -> ConfigSet {
    config(&lane("fix", "any", "priority = 10\n"), SWEEP)
}

#[test]
fn no_sweep_gate_table_changes_nothing() {
    // No [sweep_gate] at all: an exclusive signal has no effect, and the plain unit starts.
    let cfg = config(&lane("fix", "any", "priority = 10\n"), "");
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug)], Some(true)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "P".to_string())]);
}

#[test]
fn a_disabled_sweep_gate_changes_nothing() {
    let policy = SWEEP.replace("enabled = true", "enabled = false");
    let cfg = config(&lane("fix", "any", "priority = 10\n"), &policy);
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug)], Some(true)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "P".to_string())]);
}

#[test]
fn exclusive_blocks_a_non_terra_fix() {
    let cfg = fix_lane_config();
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug)], Some(true)));
    assert!(started(&plan).is_empty(), "{:?}", started(&plan));
    let r = result_of(&plan, "fix");
    assert!(!r.passed);
    assert_eq!(r.gate, "sweep_gate");
    assert!(r.reason.starts_with("Terra priority: ordinary work is paused"), "{}", r.reason);
}

#[test]
fn exclusive_allows_a_terra_fix() {
    let cfg = fix_lane_config();
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug), terra("T")], Some(true)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "T".to_string())]);
}

#[test]
fn angle_marker_is_a_terra_finding_too() {
    let cfg = fix_lane_config();
    let mut g = unit("G", UnitKind::Bug);
    g.data = json!({ "angle": "gui-sweep" });
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug), g], Some(true)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "G".to_string())]);
}

#[test]
fn exclusive_allows_an_exempt_feature_when_no_terra_is_available() {
    // The lane is a feature lane on the work account, so the exemption admits its feature units.
    let cfg = config(&lane("wf", "feature", ""), SWEEP);
    let plan = evaluate(&cfg, &world(vec![unit("F", UnitKind::Feature)], Some(true)));
    assert_eq!(started(&plan), vec![("wf".to_string(), "F".to_string())]);
}

#[test]
fn exempt_feature_waits_while_a_terra_unit_is_available_to_its_lane() {
    // This lane takes bugs as well, so the Terra bug is a candidate and must win over the exempt feature.
    let cfg = config(&lane("wf", "any", ""), SWEEP);
    let plan = evaluate(&cfg, &world(vec![unit("F", UnitKind::Feature), terra("T")], Some(true)));
    assert_eq!(started(&plan), vec![("wf".to_string(), "T".to_string())]);
}

#[test]
fn a_claude_ladder_lane_is_exempt_for_features() {
    // The Claude feature ladder is the lanes flagged difficulty_ladder, whatever their account.
    let cfg = config(&lane("lad", "feature", "account = \"personal\"\nflags = [\"difficulty_ladder\"]\n"), SWEEP);
    let plan = evaluate(&cfg, &world(vec![unit("F", UnitKind::Feature)], Some(true)));
    assert_eq!(started(&plan), vec![("lad".to_string(), "F".to_string())]);
}

#[test]
fn exempt_does_not_admit_bugs() {
    // The allowance is for features only: an ordinary bug on the work lane is still refused.
    let cfg = config(&lane("wf", "any", ""), SWEEP);
    let plan = evaluate(&cfg, &world(vec![unit("B", UnitKind::Bug)], Some(true)));
    assert!(started(&plan).is_empty());
    assert_eq!(result_of(&plan, "wf").gate, "sweep_gate");
}

#[test]
fn not_exclusive_lets_ordinary_work_run() {
    let cfg = fix_lane_config();
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug)], Some(false)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "P".to_string())]);
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug)], None));
    assert_eq!(started(&plan), vec![("fix".to_string(), "P".to_string())]);
}

#[test]
fn a_queued_non_terra_unit_is_refused_at_the_gate() {
    let cfg = fix_lane_config();
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug)], Some(true)));
    assert_eq!(result_of(&plan, "fix").gate, "sweep_gate");
}

/// The instance's item filter (policy.toml, D-60): the Python is_terra rule, a cluster starting with
/// `gui-` or the `gui-sweep` angle.
fn python_rule_policy() -> String {
    let policy = SWEEP.replace(
        "item_filter = 'unit.terra or unit.angle == \"gui-sweep\"'",
        "item_filter = 'unit.cluster starts_with \"gui-\" or unit.angle == \"gui-sweep\"'",
    );
    assert_ne!(policy, SWEEP, "the replacement must hit the item_filter line");
    policy
}

fn clustered(id: &str, cluster: &str) -> Unit {
    let mut u = unit(id, UnitKind::Bug);
    u.data = json!({ "cluster": cluster });
    u
}

#[test]
fn a_gui_cluster_is_a_terra_finding_under_the_python_rule() {
    let cfg = config(&lane("fix", "any", "priority = 10\n"), &python_rule_policy());
    let units = vec![unit("P", UnitKind::Bug), clustered("C", "gui-menu-undo")];
    let plan = evaluate(&cfg, &world(units, Some(true)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "C".to_string())]);
}

#[test]
fn a_cluster_that_only_contains_gui_or_differs_in_case_is_not_terra() {
    let cfg = config(&lane("fix", "any", "priority = 10\n"), &python_rule_policy());
    let units = vec![clustered("M", "menu-gui"), clustered("U", "GUI-menu"), clustered("N", "gui")];
    let plan = evaluate(&cfg, &world(units, Some(true)));
    assert!(started(&plan).is_empty(), "{:?}", started(&plan));
    assert_eq!(result_of(&plan, "fix").gate, "sweep_gate");
}

#[test]
fn a_gui_sweep_angle_is_terra_under_the_python_rule_without_a_cluster() {
    let cfg = config(&lane("fix", "any", "priority = 10\n"), &python_rule_policy());
    let mut g = unit("G", UnitKind::Bug);
    g.data = json!({ "angle": "gui-sweep" });
    let plan = evaluate(&cfg, &world(vec![unit("P", UnitKind::Bug), g], Some(true)));
    assert_eq!(started(&plan), vec![("fix".to_string(), "G".to_string())]);
}
