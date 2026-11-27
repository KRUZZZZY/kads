//! Gate behaviour: account choice and failover, the five-hour brake, quota windows, provider
//! rests and retirement, schedule blocks, RAM and disk floors, policy holds and filters, review
//! diversity, and class A (a lane's own queued units).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, LaneRole, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, GateResult, QuotaSample, Rest, SessionRecord, Unit};
use kads_dispatch::clears_text_at;
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use serde_json::json;

const ACCOUNTS: &str = r#"
[[account]]
name = "personal"
provider = "anthropic"

[[account]]
name = "work"
provider = "anthropic"

[[failover]]
from = "personal"
to = "work"
"#;

/// Five-hour windows only. Work brakes at 40% unless a period says otherwise.
const QUOTAS: &str = r#"
[[window]]
account = "personal"
window = "five_hour"

[[window]]
account = "work"
window = "five_hour"
brake_pct = 40.0
"#;

/// Providers: claude-a on anthropic (family anthropic), other-m on op (family deepseek), and
/// old-m, a retired anthropic model. `claude_extra` is appended to claude-a's table.
fn providers(claude_extra: &str) -> String {
    format!(
        r#"
[[provider]]
name = "anthropic"
adapter = "claude"

[[provider]]
name = "op"
adapter = "opencode"

[[model]]
id = "claude-a"
provider = "anthropic"
family = "anthropic"
{claude_extra}

[[model]]
id = "other-m"
provider = "op"
family = "deepseek"

[[model]]
id = "old-m"
provider = "anthropic"
family = "anthropic"
retired = true
"#
    )
}

fn config_with(lanes: &str, policy: &str, repo_resources: &str, claude_extra: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert(
        "repo.toml".to_string(),
        format!("[repo]\nname = \"x\"\npath = \"x\"\n\n[resources]\n{repo_resources}\n"),
    );
    sources.insert("providers.toml".to_string(), providers(claude_extra));
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), QUOTAS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    config_with(lanes, policy, "", "")
}

/// One lane table on claude-a. `extra` holds further keys of the same table.
fn lane(name: &str, role: &str, kind: &str, extra: &str) -> String {
    lane_model(name, role, kind, "claude-a", extra)
}

/// Claude runners must name an account, so an anthropic lane defaults to `work` unless `extra`
/// names one. An account on an opencode lane is rejected by validation, so `other-m` gets none.
fn lane_model(name: &str, role: &str, kind: &str, model: &str, extra: &str) -> String {
    let needs_account = model != "other-m" && !extra.contains("account =");
    let account = if needs_account { "account = \"work\"\n".to_string() } else { String::new() };
    format!(
        "[[lane]]\nname = \"{name}\"\nrole = \"{role}\"\nkind = \"{kind}\"\nrunner = {{ model = \"{model}\" }}\n{account}{extra}\n"
    )
}

fn now() -> DateTime<Utc> {
    // 2026-11-16 is a Monday.
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn unit(id: &str, status: UnitStatus) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = status;
    u
}

fn base_world(units: Vec<Unit>) -> World {
    World {
        now: now(),
        units: units.into(),
        running: Vec::new(),
        // Both accounts healthy at 10%, so a lane's own account is admitted unless a test says so.
        quota: quota(vec![sample("work", 10.0, now()), sample("personal", 10.0, now())], Vec::new()),
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

/// A five_hour sample observed at `observed`, resetting five hours later.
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

fn quota(samples: Vec<QuotaSample>, blocks: Vec<AccountBlock>) -> QuotaView {
    QuotaView { samples, blocks, ..Default::default() }
}

fn limit_block(account: &str, until: DateTime<Utc>) -> AccountBlock {
    AccountBlock {
        account: account.to_string(),
        kind: BlockKind::Limit,
        window: Some(WindowKind::FiveHour),
        until: Some(until),
        reason: "test limit".to_string(),
        source: "test".to_string(),
        set_at: now(),
    }
}

fn result_of<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

fn started(plan: &Plan) -> Vec<(String, String)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect()
}

fn refused(plan: &Plan, lane: &str, gate: &str) -> GateResult {
    let r = result_of(plan, lane).clone();
    assert!(!r.passed, "lane {lane} should be refused, got start: {}", r.reason);
    assert_eq!(r.gate, gate, "lane {lane} refused at the wrong gate: {}", r.reason);
    r
}

// (1) a unit's account_pin is advisory: a limit on the pinned account does not move the lane.
#[test]
fn stale_pin_incident() {
    let cfg = config(&lane("L", "fix", "any", "account = \"work\"\n"), "");
    let mut u = unit("U1", UnitStatus::Queued);
    u.account_pin = Some("personal".to_string());
    let mut w = base_world(vec![u]);
    w.quota = quota(
        vec![sample("work", 10.0, now())],
        vec![limit_block("personal", now() + Duration::days(30))],
    );

    let plan = evaluate(&cfg, &w);

    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
    let s = &plan.starts[0];
    assert_eq!(s.account.as_deref(), Some("work"));
    assert!(!s.via_failover);
    assert_eq!(result_of(&plan, "L").account.as_deref(), Some("work"));
}

// (2) a limit on personal never blocks a lane on work, with or without a pin.
#[test]
fn personal_limit_never_blocks_work_lane() {
    let cfg = config(&lane("L", "fix", "any", "account = \"work\"\n"), "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.quota = quota(
        vec![sample("work", 10.0, now()), sample("personal", 100.0, now())],
        vec![limit_block("personal", now() + Duration::days(30))],
    );

    let plan = evaluate(&cfg, &w);

    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
    assert_eq!(plan.starts[0].account.as_deref(), Some("work"));
    assert!(!plan.starts[0].via_failover);
}

// (3) a lane on personal with personal at its limit fails over to work, and says so.
#[test]
fn failover_starts_on_work_and_explains_why() {
    let cfg = config(&lane("L", "fix", "any", "account = \"personal\"\n"), "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.quota = quota(vec![sample("personal", 100.0, now()), sample("work", 10.0, now())], vec![]);

    let plan = evaluate(&cfg, &w);

    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
    let s = &plan.starts[0];
    assert_eq!(s.account.as_deref(), Some("work"));
    assert!(s.via_failover);
    let r = result_of(&plan, "L");
    assert!(r.passed);
    assert_eq!(r.account.as_deref(), Some("work"));
    assert_eq!(r.evidence["failover_from"], json!("personal"));
    assert!(r.evidence["primary"].as_str().is_some_and(|p| p.contains("personal five_hour limit")), "{}", r.evidence);
}

// (4) D-130: a unit that once ran on a failover account is not held to it. The account is chosen
// at every start: with personal healthy, the unit starts on personal even when work is limited.
#[test]
fn a_unit_that_ran_on_the_failover_account_starts_on_the_lane_account_again() {
    let cfg = config(&lane("L", "fix", "any", "account = \"personal\"\n"), "");
    let mut was_on_work = unit("U1", UnitStatus::Queued);
    was_on_work.failover_account = Some("work".to_string());
    let mut w = base_world(vec![was_on_work]);
    w.quota = quota(vec![sample("personal", 10.0, now()), sample("work", 100.0, now())], vec![]);

    let plan = evaluate(&cfg, &w);
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
    assert_eq!(plan.starts[0].account.as_deref(), Some("personal"));
    assert!(!plan.starts[0].via_failover);
}

// (5) the brake holds a non-urgent lane; an urgent lane passes it.
#[test]
fn brake_blocks_non_urgent_lane_and_urgent_lane_passes() {
    let cfg = config(&lane("L", "fix", "any", "account = \"work\"\n"), "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.quota = quota(vec![sample("work", 45.0, now())], vec![]);

    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "account_brake");
    assert!(r.reason.contains("brake 40%"), "{}", r.reason);
    assert!(r.fix_hint.contains("brake_five_hour_pct"), "{}", r.fix_hint);
    assert!(plan.starts.is_empty());

    let cfg = config(&lane("L", "fix", "any", "account = \"work\"\nurgent_only = true\n"), "");
    let mut urgent = unit("U1", UnitStatus::Queued);
    urgent.urgent = true;
    let mut w = base_world(vec![urgent]);
    w.quota = quota(vec![sample("work", 45.0, now())], vec![]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
}

// (6) a sample older than stale_after_s is treated as a limit under on_stale = assume_limited.
#[test]
fn stale_sample_blocks_at_quota_window() {
    let cfg = config(&lane("L", "fix", "any", "account = \"work\"\n"), "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.quota = quota(vec![sample("work", 10.0, now() - Duration::hours(2))], vec![]);

    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "quota_window");
    assert!(r.reason.contains("7200s old"), "{}", r.reason);
    assert!(r.fix_hint.contains("on_stale"), "{}", r.fix_hint);
}

// (7) a Mon-Fri block window on a model stops it until the window ends; Saturday passes.
#[test]
fn schedule_block_until_window_end_and_weekend_passes() {
    let block = "[[model.block]]\ndays = \"Mon-Fri\"\nfrom = \"09:00\"\nto = \"18:00\"\ntz = \"UTC\"\nwhy = \"maintenance\"\n";
    let cfg = config_with(&lane("L", "fix", "any", ""), "", "", block);
    let w = base_world(vec![unit("U1", UnitStatus::Queued)]);

    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "schedule_block");
    assert_eq!(r.until, Some(Utc.with_ymd_and_hms(2026, 11, 16, 18, 0, 0).unwrap()));
    assert!(r.reason.contains("model claude-a blocked Mon-Fri 09:00-18:00 UTC (maintenance)"), "{}", r.reason);
    assert!(r.fix_hint.contains("model 'claude-a' block"), "{}", r.fix_hint);

    let mut saturday = base_world(vec![unit("U1", UnitStatus::Queued)]);
    saturday.now = Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap();
    saturday.quota = quota(vec![sample("work", 10.0, saturday.now)], Vec::new());
    let plan = evaluate(&cfg, &saturday);
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
}

// (8) rests on a model or on a provider hold the lane until they clear; retired models never run.
#[test]
fn rests_and_retirement_hold_the_lane() {
    let cfg = config(&lane("L", "fix", "any", ""), "");
    let until = now() + Duration::hours(1);

    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.rests = vec![Rest { target: "claude-a".to_string(), until, reason: "transient".to_string() }];
    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "provider_resting");
    assert_eq!(r.until, Some(until));
    assert!(r.fix_hint.contains("rest clears at"), "{}", r.fix_hint);

    // A provider rest holds a lane whose model is on that provider, and not the others.
    let cfg_op = config(&lane_model("O", "fix", "any", "other-m", ""), "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.rests = vec![Rest { target: "provider:op".to_string(), until, reason: "rate".to_string() }];
    let plan = evaluate(&cfg_op, &w);
    let r = refused(&plan, "O", "provider_resting");
    assert_eq!(r.until, Some(until));
    let plan = evaluate(&cfg, &w);
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);

    // An expired rest does not hold.
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.rests = vec![Rest { target: "claude-a".to_string(), until: now() - Duration::seconds(1), reason: "old".to_string() }];
    let plan = evaluate(&cfg, &w);
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);

    // A retired model is refused outright.
    let cfg_old = config(&lane_model("R", "fix", "any", "old-m", ""), "");
    let plan = evaluate(&cfg_old, &base_world(vec![unit("U1", UnitStatus::Queued)]));
    let r = refused(&plan, "R", "provider_resting");
    assert!(r.reason.contains("model old-m is retired"), "{}", r.reason);
    assert!(r.fix_hint.contains("retired"), "{}", r.fix_hint);
}

// (9) RAM: planned RAM from earlier starts this tick counts against the floor; an unreadable RAM
// figure fails closed; gaming uses the gaming floor.
#[test]
fn ram_floor_counts_planned_starts() {
    let lanes = [
        lane("A", "fix", "any", "priority = 10\nneeds = { ram_gb = 3.0 }\n"),
        lane("B", "fix", "any", "priority = 20\nneeds = { ram_gb = 3.0 }\n"),
    ]
    .concat();
    let cfg = config(&lanes, "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued), unit("U2", UnitStatus::Queued)]);
    w.resources.ram_avail_gb = Some(10.0);

    let plan = evaluate(&cfg, &w);
    assert_eq!(plan.starts.len(), 1, "{:?}", plan.starts);
    assert_eq!(plan.starts[0].lane, "A");
    let b = refused(&plan, "B", "ram_floor");
    assert!(b.reason.contains("10.0 GB available - 6.0 GB floor"), "{}", b.reason);
    assert!(b.reason.contains("3.0 GB planned"), "{}", b.reason);
    assert!(b.reason.contains("lane needs 3.0 GB"), "{}", b.reason);
    assert_eq!(b.evidence["planned_ram_gb"], json!(3.0));

    let mut unreadable = base_world(vec![unit("U1", UnitStatus::Queued)]);
    unreadable.resources.ram_avail_gb = None;
    let plan = evaluate(&config(&lane("A", "fix", "any", ""), ""), &unreadable);
    let r = refused(&plan, "A", "ram_floor");
    assert_eq!(r.reason, "cannot read available RAM (fails closed)");

    let mut gaming = base_world(vec![unit("U1", UnitStatus::Queued)]);
    gaming.resources.ram_avail_gb = Some(10.0);
    gaming.resources.gaming = true;
    let plan = evaluate(&config(&lane("A", "fix", "any", ""), ""), &gaming);
    let r = refused(&plan, "A", "ram_floor");
    assert!(r.reason.contains("12.0 GB floor (gaming floor)"), "{}", r.reason);

    let mut ok = base_world(vec![unit("U1", UnitStatus::Queued)]);
    ok.resources.ram_avail_gb = Some(10.0);
    let plan = evaluate(&config(&lane("A", "fix", "any", ""), ""), &ok);
    assert_eq!(started(&plan), vec![("A".to_string(), "U1".to_string())]);
}

// (10) disk: free space above the floor must cover the lane's need; an unreadable disk fails
// closed unless both floor and need are zero.
#[test]
fn disk_floor_covers_need() {
    let lanes = lane("D", "fix", "any", "needs = { disk_gb = 20.0 }\n");
    let cfg = config_with(&lanes, "", "disk_floor_gb = 40.0", "");

    let mut tight = base_world(vec![unit("U1", UnitStatus::Queued)]);
    tight.resources.disk_free_gb = Some(50.0);
    let plan = evaluate(&cfg, &tight);
    let r = refused(&plan, "D", "disk_floor");
    assert!(r.reason.contains("leaves 10.0 GB, lane needs 20.0 GB"), "{}", r.reason);
    assert_eq!(r.evidence["needs_disk_gb"], json!(20.0));

    let mut roomy = base_world(vec![unit("U1", UnitStatus::Queued)]);
    roomy.resources.disk_free_gb = Some(70.0);
    let plan = evaluate(&cfg, &roomy);
    assert_eq!(started(&plan), vec![("D".to_string(), "U1".to_string())]);

    let mut unknown = base_world(vec![unit("U1", UnitStatus::Queued)]);
    unknown.resources.disk_free_gb = None;
    let plan = evaluate(&cfg, &unknown);
    let r = refused(&plan, "D", "disk_floor");
    assert_eq!(r.reason, "cannot read free disk space (fails closed)");

    let zero = config_with(&lane("D", "fix", "any", ""), "", "disk_floor_gb = 0.0", "");
    let plan = evaluate(&zero, &unknown);
    assert_eq!(started(&plan), vec![("D".to_string(), "U1".to_string())]);
}

// D-163: on btrfs, metadata headroom or unallocated space under its floor stops every start (with
// plenty of statvfs free space); not btrfs passes; floors of 0 are off.
#[test]
fn btrfs_floor_holds_starts_while_statvfs_shows_room() {
    use kads_quota::resources::BtrfsSpace;
    let cfg = config_with(&lane("D", "fix", "any", ""), "", "disk_floor_gb = 40.0", "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.resources.disk_free_gb = Some(67.0);
    // The 2026-11-24 incident: 67 GB "free", ~0 unallocated, metadata nearly full.
    w.resources.btrfs = Some(BtrfsSpace::pinned(0.5, 0.0));
    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "D", "btrfs_floor");
    assert!(r.reason.contains("metadata headroom under 2 GB") && r.reason.contains("unallocated under 5 GB"), "{}", r.reason);
    assert!(r.fix_hint.contains("sudo btrfs balance start -dusage=50 -dlimit=10"), "{}", r.fix_hint);
    assert_eq!(r.evidence["unallocated_floor_gb"], json!(5.0));

    // Only unallocated low: still held, the reason names that floor alone.
    w.resources.btrfs = Some(BtrfsSpace::pinned(30.0, 1.0));
    let r = refused(&evaluate(&cfg, &w), "D", "btrfs_floor");
    assert!(!r.reason.contains("metadata headroom under") && r.reason.contains("unallocated under 5 GB"), "{}", r.reason);

    // Healthy btrfs, and not btrfs at all: the lane starts.
    w.resources.btrfs = Some(BtrfsSpace::pinned(30.0, 100.0));
    assert_eq!(started(&evaluate(&cfg, &w)), vec![("D".to_string(), "U1".to_string())]);
    w.resources.btrfs = None;
    assert_eq!(started(&evaluate(&cfg, &w)), vec![("D".to_string(), "U1".to_string())]);

    // Floors of 0 turn the gate off.
    let off = config_with(&lane("D", "fix", "any", ""), "", "btrfs_metadata_floor_gb = 0.0\nbtrfs_unallocated_floor_gb = 0.0", "");
    w.resources.btrfs = Some(BtrfsSpace::pinned(0.0, 0.0));
    assert_eq!(started(&evaluate(&off, &w)), vec![("D".to_string(), "U1".to_string())]);
}

// D-176: a network probe that found no host holds every start; a fresh probe that found one, no
// probe, a stale probe (the supervisor is not probing) and the gate turned off all pass.
#[test]
fn network_gate_holds_starts_while_the_last_probe_found_no_host() {
    use kads_quota::resources::net::NetProbe;
    let cfg = config(&lane("D", "fix", "any", ""), "");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    let down = NetProbe {
        at: now() - chrono::Duration::seconds(30),
        up: false,
        detail: "api.anthropic.com:443: resolve: failed to lookup address information".into(),
        down_since: Some(now() - chrono::Duration::minutes(20)),
    };
    w.resources.network = Some(down.clone());
    let r = refused(&evaluate(&cfg, &w), "D", "network");
    assert!(r.reason.starts_with("network down since") && r.reason.contains("failed to lookup address"), "{}", r.reason);
    assert!(r.fix_hint.contains("network_gate"), "{}", r.fix_hint);
    assert_eq!(r.evidence["hosts"], json!(["api.anthropic.com:443", "api.openai.com:443"]));

    let one = vec![("D".to_string(), "U1".to_string())];
    w.resources.network = Some(NetProbe { up: true, down_since: None, ..down.clone() });
    assert_eq!(started(&evaluate(&cfg, &w)), one);
    w.resources.network = None;
    assert_eq!(started(&evaluate(&cfg, &w)), one);
    // 3 x 60 s + 60 s old: still trusted; older: stale, passes.
    w.resources.network = Some(NetProbe { at: now() - chrono::Duration::seconds(240), ..down.clone() });
    refused(&evaluate(&cfg, &w), "D", "network");
    w.resources.network = Some(NetProbe { at: now() - chrono::Duration::seconds(241), ..down.clone() });
    assert_eq!(started(&evaluate(&cfg, &w)), one);

    let off = config_with(&lane("D", "fix", "any", ""), "", "network_gate = false", "");
    w.resources.network = Some(down);
    assert_eq!(started(&evaluate(&off, &w)), one);
}

// (11) policy holds: a block policy stops lanes it scopes to, unless exempt; features_on = false
// stops feature lanes only; lane.when must hold; an expired or disabled policy does nothing.
#[test]
fn policy_holds() {
    let policy = r#"
[[policy]]
name = "terra_downtime"
effect = "block"
blocks = { providers = ["anthropic"] }
exempt = { flags = ["terra_downtime"] }
note = "terra is down"
owner = "ops"
expires = "2026-12-31"
"#;
    let lanes = [
        lane("L", "fix", "any", "priority = 10\n"),
        lane("E", "fix", "any", "priority = 20\nflags = [\"terra_downtime\"]\n"),
    ]
    .concat();
    let cfg = config(&lanes, policy);
    let w = base_world(vec![unit("U1", UnitStatus::Queued), unit("U2", UnitStatus::Queued)]);
    let plan = evaluate(&cfg, &w);
    let l = refused(&plan, "L", "policy_hold");
    assert_eq!(l.reason, "policy 'terra_downtime' blocks this lane: terra is down");
    assert_eq!(l.evidence["owner"], json!("ops"));
    assert!(l.fix_hint.contains("policy 'terra_downtime' enabled = false"), "{}", l.fix_hint);
    assert_eq!(started(&plan), vec![("E".to_string(), "U1".to_string())]);

    // features_on = false stops feature lanes; a lane of kind any still takes the feature unit.
    let lanes = [
        lane("F", "fix", "feature", "priority = 10\n"),
        lane("B", "fix", "any", "priority = 20\n"),
    ]
    .concat();
    let cfg = config(&lanes, "[global]\nfeatures_on = false\n");
    let plan = evaluate(&cfg, &base_world(vec![unit("U1", UnitStatus::Queued)]));
    let f = refused(&plan, "F", "policy_hold");
    assert_eq!(f.reason, "features are off");
    assert_eq!(f.fix_hint, "policy.toml [global] features_on");
    assert_eq!(started(&plan), vec![("B".to_string(), "U1".to_string())]);

    // lane.when: a false condition holds the lane; a true one lets it run.
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.signals.insert("on".to_string(), true);
    let cfg = config(&lane("W", "fix", "any", "when = \"signal.on and not signal.off\"\n"), "");
    assert_eq!(started(&evaluate(&cfg, &w)), vec![("W".to_string(), "U1".to_string())]);
    let cfg = config(&lane("W", "fix", "any", "when = \"signal.off\"\n"), "");
    let r = refused(&evaluate(&cfg, &w), "W", "policy_hold");
    assert_eq!(r.reason, "lane condition is false: signal.off");
    assert_eq!(r.fix_hint, "lanes.toml: lane 'W' when");

    // An expired policy and a disabled policy do not hold; a live one does.
    let lanes = lane("L", "fix", "any", "");
    let inactive = r#"
[[policy]]
name = "old_freeze"
effect = "block"
blocks = { lanes = ["L"] }
expires = "2026-11-15"

[[policy]]
name = "disabled_freeze"
enabled = false
effect = "block"
blocks = { lanes = ["L"] }
"#;
    let plan = evaluate(&config(&lanes, inactive), &base_world(vec![unit("U1", UnitStatus::Queued)]));
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);
    let live = r#"
[[policy]]
name = "live_freeze"
effect = "block"
blocks = { lanes = ["L"] }
expires = "2026-12-31"
"#;
    let plan = evaluate(&config(&lanes, live), &base_world(vec![unit("U1", UnitStatus::Queued)]));
    let r = refused(&plan, "L", "policy_hold");
    assert!(r.reason.contains("policy 'live_freeze' blocks this lane"), "{}", r.reason);
}

// (12) a prefer policy: a non-exempt lane takes only units its unit_filter admits; an exempt lane
// takes anything.
#[test]
fn prefer_policy_filters_non_exempt_lane() {
    let policy = r#"
[[policy]]
name = "terra_first"
effect = "prefer"
unit_filter = "unit.terra or unit.ci"
exempt = { flags = ["terra_downtime"] }
"#;
    let lanes = [
        lane("N", "fix", "any", "priority = 10\n"),
        lane("E", "fix", "any", "priority = 20\nflags = [\"terra_downtime\"]\n"),
    ]
    .concat();
    let cfg = config(&lanes, policy);
    let mut terra = unit("T", UnitStatus::Queued);
    terra.data = json!({ "terra": true });
    let plain = unit("P", UnitStatus::Queued);

    let plan = evaluate(&cfg, &base_world(vec![plain.clone(), terra.clone()]));
    assert_eq!(
        started(&plan),
        vec![("N".to_string(), "T".to_string()), ("E".to_string(), "P".to_string())]
    );

    let plan = evaluate(&cfg, &base_world(vec![plain]));
    let n = refused(&plan, "N", "queue_has_work_for_tiers");
    assert!(n.reason.contains("removed by prefer policy 'terra_first'"), "{}", n.reason);
    assert_eq!(n.evidence["filtered_by_policy"], json!(1));
    assert_eq!(started(&plan), vec![("E".to_string(), "P".to_string())]);
}

// (13) review diversity: a fixer from the reviewer's family is excluded under `require`; under
// `prefer` it is excluded only until it has waited max_wait_h.
#[test]
fn review_diversity_excludes_same_family_fixer() {
    let policy = "[review.diversity]\nenabled = true\nmode = \"require\"\n";
    let cfg = config(&lane("R", "review", "any", ""), policy);
    let mut same = unit("U1", UnitStatus::InQa);
    same.data = json!({ "fixer_model": "claude-a" });
    let mut other = unit("U2", UnitStatus::InQa);
    other.data = json!({ "fixer_model": "other-m" });

    let plan = evaluate(&cfg, &base_world(vec![same.clone(), other.clone()]));
    assert_eq!(started(&plan), vec![("R".to_string(), "U2".to_string())]);

    let plan = evaluate(&cfg, &base_world(vec![same.clone()]));
    let r = refused(&plan, "R", "queue_has_work_for_tiers");
    assert!(r.reason.contains("fixed by this lane's model family"), "{}", r.reason);
    assert_eq!(r.evidence["same_family"], json!(1));

    // D-107: `prefer` no longer lets a same-family reviewer through after a wait; nothing does.
    let prefer = "[review.diversity]\nenabled = true\nmode = \"prefer\"\nmax_wait_h = 6.0\n";
    let cfg = config(&lane("R", "review", "any", ""), prefer);
    let mut waited = same;
    waited.status_since = now() - Duration::hours(7);
    let plan = evaluate(&cfg, &base_world(vec![waited]));
    assert!(plan.starts.is_empty(), "a same-family review must never start: {:?}", started(&plan));
}

// (14) class A: a queued unit held by this lane is taken by it, and not by another lane.
#[test]
fn class_a_queued_unit_goes_to_its_lane() {
    let lanes = [lane("L", "fix", "any", ""), lane("B", "fix", "any", "priority = 60\n")].concat();
    let cfg = config(&lanes, "");
    let mut held = unit("Q", UnitStatus::Queued);
    held.lane = Some("L".to_string());

    let plan = evaluate(&cfg, &base_world(vec![held]));

    assert_eq!(started(&plan), vec![("L".to_string(), "Q".to_string())]);
    assert_eq!(result_of(&plan, "L").evidence["class"], json!("own-rework"));
    let b = result_of(&plan, "B");
    assert!(!b.passed);
    assert_eq!(b.evidence["held_by_other_lanes"], json!(1));
}

/// A running fix session on `model`, started ten minutes before `now()`.
fn running_session(id: i64, unit: &str, model: &str) -> SessionRecord {
    SessionRecord {
        id,
        unit: unit.to_string(),
        lane: "elsewhere".to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        account: Some("work".to_string()),
        model: model.to_string(),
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

// (15) model_slots: `slots` counts running and planned sessions per model; `slots_by_kind` checks
// the picked unit's kind, and a limit of 0 refuses that kind outright.
#[test]
fn model_slots_counts_running_and_planned_sessions() {
    let cfg = config_with(&lane("L", "fix", "any", ""), "", "", "slots = 1\n");

    // One running session fills the model's only slot.
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.running = vec![running_session(1, "X1", "claude-a")];
    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "model_slots");
    assert!(r.reason.contains("model claude-a has 1 of 1 slots in use"), "{}", r.reason);
    assert_eq!(r.evidence["running"], json!(1));
    assert_eq!(clears_text_at(&r, now()), "when a session on model claude-a finishes");

    // Without it the lane starts.
    let plan = evaluate(&cfg, &base_world(vec![unit("U1", UnitStatus::Queued)]));
    assert_eq!(started(&plan), vec![("L".to_string(), "U1".to_string())]);

    // A start planned earlier this tick takes the slot from a second lane on the same model.
    let two = [lane("A", "fix", "any", ""), lane("B", "fix", "any", "")].concat();
    let cfg2 = config_with(&two, "", "", "slots = 1\n");
    let plan = evaluate(&cfg2, &base_world(vec![unit("U1", UnitStatus::Queued), unit("U2", UnitStatus::Queued)]));
    assert_eq!(started(&plan), vec![("A".to_string(), "U1".to_string())]);
    refused(&plan, "B", "model_slots");
}

#[test]
fn model_slots_by_kind_refuses_a_kind_with_limit_zero() {
    let cfg = config_with(&lane("L", "fix", "any", ""), "", "", "slots_by_kind = { feature = 0 }\n");

    let plan = evaluate(&cfg, &base_world(vec![unit("F1", UnitStatus::Queued)]));
    let r = refused(&plan, "L", "model_slots");
    assert!(r.reason.contains("model claude-a allows 0 feature sessions (running 0)"), "{}", r.reason);
    assert_eq!(r.evidence["slots_by_kind"], json!(0));

    let mut bug = Unit::new("B1", UnitKind::Bug, "title B1".to_string(), now());
    bug.status = UnitStatus::Queued;
    let plan = evaluate(&cfg, &base_world(vec![bug]));
    assert_eq!(started(&plan), vec![("L".to_string(), "B1".to_string())]);
}

#[test]
fn model_slots_by_kind_counts_running_sessions_of_that_kind_only() {
    let cfg = config_with(&lane("L", "fix", "any", ""), "", "", "slots_by_kind = { bug = 1 }\n");
    let mut bug_running = Unit::new("RB", UnitKind::Bug, "running bug".to_string(), now());
    bug_running.status = UnitStatus::Fixing;
    let mut w = base_world(vec![bug_running, unit("F1", UnitStatus::Queued)]);
    w.running = vec![running_session(1, "RB", "claude-a")];

    // A feature may start: the bug session does not count against the feature kind.
    let plan = evaluate(&cfg, &w);
    assert_eq!(started(&plan), vec![("L".to_string(), "F1".to_string())]);

    // A second bug is refused: the one running bug session reaches the bug limit of 1.
    let mut bug2 = Unit::new("B2", UnitKind::Bug, "second bug".to_string(), now());
    bug2.status = UnitStatus::Queued;
    let mut bug_running = Unit::new("RB", UnitKind::Bug, "running bug".to_string(), now());
    bug_running.status = UnitStatus::Fixing;
    let mut w = base_world(vec![bug_running, bug2]);
    w.running = vec![running_session(1, "RB", "claude-a")];
    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "model_slots");
    assert!(r.reason.contains("model claude-a allows 1 bug sessions (running 1)"), "{}", r.reason);
}

/// Python test_review_diversity.py::test_off_by_default, reversed by D-107: without
/// `[review.diversity]` a reviewer still never takes a unit its own family fixed.
#[test]
fn same_family_review_is_excluded_with_diversity_off() {
    // The Python default (diversity off) let a model review its own family's fix. D-107: never.
    let cfg = config(&lane("R", "review", "any", ""), "");
    let mut same = unit("U1", UnitStatus::InQa);
    same.data = json!({ "fixer_model": "claude-a" });

    let plan = evaluate(&cfg, &base_world(vec![same]));
    assert!(plan.starts.is_empty(), "{:?}", started(&plan));
}

/// Python test_review_diversity.py::test_unknown_is_never_the_same_family, in KADS terms: a model
/// with no declared family is never the same family as another, so `require` never excludes it.
#[test]
fn py_test_unknown_is_never_the_same_family() {
    let policy = "[review.diversity]\nenabled = true\nmode = \"require\"\n";
    // The fixer's model is not in the config at all: it has no family.
    let mut unknown = unit("U1", UnitStatus::InQa);
    unknown.data = json!({ "fixer_model": "unknown-m" });

    let cfg = config(&lane("R", "review", "any", ""), policy);
    let plan = evaluate(&cfg, &base_world(vec![unknown.clone()]));
    assert_eq!(started(&plan), vec![("R".to_string(), "U1".to_string())]);

    // A deepseek reviewer takes the family-less fix, and is still held off a same-family (deepseek) fix.
    let cfg = config(&lane_model("R", "review", "any", "other-m", ""), policy);
    let mut same_declared = unit("U2", UnitStatus::InQa);
    same_declared.data = json!({ "fixer_model": "other-m" });
    let plan = evaluate(&cfg, &base_world(vec![unknown]));
    assert_eq!(started(&plan), vec![("R".to_string(), "U1".to_string())]);
    let plan = evaluate(&cfg, &base_world(vec![same_declared]));
    assert!(plan.starts.is_empty(), "same declared family (deepseek) is still excluded under require");
}

// Python: test_parallel_workers.py::test_cloud_and_local_caps_are_independent and
// test_reduced_cap_does_not_cancel_existing_sessions. Model slots are counted per model: a full
// model refuses only the lanes on that model, and a cap lowered below the running count refuses
// new starts and leaves the running sessions alone.

/// Two models with one slot each: claude-a on anthropic, other-m on op.
fn one_slot_per_model_config(lanes: &str) -> ConfigSet {
    let providers = r#"
[[provider]]
name = "anthropic"
adapter = "claude"

[[provider]]
name = "op"
adapter = "opencode"

[[model]]
id = "claude-a"
provider = "anthropic"
family = "anthropic"
slots = 1

[[model]]
id = "other-m"
provider = "op"
family = "deepseek"
slots = 1
"#;
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), providers.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), QUOTAS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), String::new());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

#[test]
fn a_full_model_does_not_block_a_lane_on_another_model() {
    let cfg = one_slot_per_model_config(
        &[lane("C", "fix", "any", ""), lane_model("O", "fix", "any", "other-m", "")].concat(),
    );
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued), unit("U2", UnitStatus::Queued)]);
    w.running = vec![running_session(1, "X1", "claude-a")];

    let plan = evaluate(&cfg, &w);
    let c = refused(&plan, "C", "model_slots");
    assert!(c.reason.contains("model claude-a has 1 of 1 slots in use"), "{}", c.reason);
    let starts = started(&plan);
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].0, "O", "the lane on the free model starts");
}

#[test]
fn a_model_over_its_slots_refuses_new_starts_and_cancels_nothing() {
    let cfg = config_with(&lane("L", "fix", "any", ""), "", "", "slots = 1\n");
    let mut w = base_world(vec![unit("U1", UnitStatus::Queued)]);
    w.running = vec![running_session(1, "X1", "claude-a"), running_session(2, "X2", "claude-a")];

    let plan = evaluate(&cfg, &w);
    let r = refused(&plan, "L", "model_slots");
    assert!(r.reason.contains("model claude-a has 2 of 1 slots in use"), "{}", r.reason);
    assert!(plan.starts.is_empty(), "no new start");
    assert_eq!(w.running.len(), 2, "the running sessions are untouched");
}

// Python: test_terra_priority.py::test_normal_and_feature_reworks_are_left_queued and
// test_ordinary_integration_selector_is_not_called_during_terra_campaign. While a prefer policy is
// in force, a lane that the policy does not exempt takes only the units its filter admits. That
// holds for its own reworks and for integration units too.
const TERRA_FIRST: &str = r#"
[[policy]]
name = "terra_first"
effect = "prefer"
unit_filter = "unit.terra or unit.ci"
exempt = { flags = ["terra_downtime"] }
"#;

#[test]
fn prefer_policy_leaves_non_terra_reworks_queued() {
    let cfg = config(&lane("N", "fix", "any", "priority = 10\n"), TERRA_FIRST);
    let mut rework = unit("R1", UnitStatus::Rework);
    rework.lane = Some("N".to_string());
    let mut terra = unit("T", UnitStatus::Queued);
    terra.data = json!({ "terra": true });
    let plan = evaluate(&cfg, &base_world(vec![rework, terra]));
    assert_eq!(started(&plan), vec![("N".to_string(), "T".to_string())]);
}

#[test]
fn prefer_policy_filters_integration_units_too() {
    let cfg = config(&lane("N", "fix", "any", "priority = 10\n"), TERRA_FIRST);
    let mut integration = Unit::new("I1", UnitKind::Integration, "integrate I1".to_string(), now());
    integration.status = UnitStatus::Queued;
    let mut terra = unit("T", UnitStatus::Queued);
    terra.data = json!({ "terra": true });

    // The Terra unit goes; the ordinary integration unit is not taken while the policy is in force.
    let plan = evaluate(&cfg, &base_world(vec![integration.clone(), terra]));
    assert_eq!(started(&plan), vec![("N".to_string(), "T".to_string())]);

    let plan = evaluate(&cfg, &base_world(vec![integration]));
    let n = refused(&plan, "N", "queue_has_work_for_tiers");
    assert!(n.reason.contains("removed by prefer policy 'terra_first'"), "{}", n.reason);
    assert!(plan.starts.is_empty());
}
