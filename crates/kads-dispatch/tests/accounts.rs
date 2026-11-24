//! Session accounts (D-56): a lane with no account of its own runs its sessions under the account
//! of the agent its role picks, else that agent's provider default. Quota admission and the pace
//! gate judge that account, and the Start names it. A lane with its own account keeps it.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, StepState, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, GateResult, QuotaSample, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::explain::render_why;
use kads_dispatch::world::{Resources, World};
use kads_quota::pace::Pace;
use kads_quota::QuotaView;

/// `fakep` is the provider. Its default account is codex, so an agent or lane on `m2` with no
/// account of its own reaches codex through the provider.
const PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"
default_account = "codex"

[[model]]
id = "m1"
provider = "fakep"

[[model]]
id = "m2"
provider = "fakep"
"#;

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "fakep"
check_config_dir = false

[[account]]
name = "work"
provider = "fakep"
check_config_dir = false
"#;

/// `agent-a` names codex itself. `agent-b` names no account, so its account is the provider's.
const AGENTS: &str = r#"
[[agent]]
name = "agent-a"
runner = { model = "m1" }
account = "codex"
unsandboxed = true

[[agent]]
name = "agent-b"
runner = { model = "m2" }
unsandboxed = true
"#;

/// Two generic work roles, one per agent. Each role names only its agent.
const ROLES: &str = r#"
[[role]]
name = "pick-a"
kind = "work"
engine = "generic"
agents = ["agent-a"]
checks = []

[[role]]
name = "pick-b"
kind = "work"
engine = "generic"
agents = ["agent-b"]
checks = []
"#;

const PIPELINE: &str = r#"
[pipeline]
name = "agent-accounts"
version = 1
entry = ["pick-a", "pick-b"]

[[step]]
name = "pick-a"
role = "pick-a"
next = { pass = "complete", "*" = "hold:stuck" }

[[step]]
name = "pick-b"
role = "pick-b"
next = { pass = "complete", "*" = "hold:stuck" }
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap()
}

/// A config with the agents above and the given lanes and policy text.
fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("agents.toml".to_string(), AGENTS.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

/// A lane table. `roles` is the TOML list body, `extra` holds further keys of the table.
fn lane(name: &str, roles: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nroles = [{roles}]\nkind = \"any\"\n{extra}\n")
}

/// A fix unit waiting at `step`.
fn unit_at(id: &str, step: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, format!("title {id}"), now());
    u.status = UnitStatus::Queued;
    u.step = Some(step.to_string());
    u.state = Some(StepState::Waiting);
    u
}

/// A world with the given units and quota. Nothing runs.
fn world(units: Vec<Unit>, quota: QuotaView) -> World {
    World {
        now: now(),
        units: units.into(),
        running: Vec::new(),
        quota,
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

/// A block that limits `account` now (a limit with no end is active).
fn limited(account: &str) -> QuotaView {
    QuotaView {
        blocks: vec![AccountBlock {
            account: account.to_string(),
            kind: BlockKind::Limit,
            window: Some(WindowKind::SevenDay),
            until: None,
            reason: "test limit".to_string(),
            source: "test".to_string(),
            set_at: now(),
        }],
        ..Default::default()
    }
}

fn result_of<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for lane {lane}"))
}

fn started(plan: &Plan) -> Vec<(String, String, Option<String>)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone(), s.account.clone())).collect()
}

/// A pace at level 3: no fix starts. The pace is stored under its account's name in the view.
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

fn sample_codex(used: f64) -> QuotaSample {
    QuotaSample {
        account: "codex".to_string(),
        window: WindowKind::SevenDay,
        used_pct: used,
        resets_at: Some(now() + Duration::days(3)),
        observed_at: now(),
        source: "test".to_string(),
    }
}

#[test]
fn lane_without_account_starts_under_its_agents_account_and_a_limit_on_it_blocks_the_lane() {
    let cfg = config(&lane("gen", "\"pick-a\"", ""), "");
    let w = world(vec![unit_at("U1", "pick-a")], limited("codex"));
    let plan = evaluate(&cfg, &w);

    assert!(started(&plan).is_empty(), "{plan:?}");
    let r = result_of(&plan, "gen");
    assert_eq!(r.gate, "quota_window", "{}", r.reason);
    assert!(r.reason.contains("account codex"), "{}", r.reason);
    assert!(r.reason.ends_with("(account codex from agent agent-a)"), "{}", r.reason);

    // With the account free, the start names it.
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-a")], QuotaView::default()));
    assert_eq!(started(&plan), vec![("gen".into(), "U1".into(), Some("codex".into()))]);
}

#[test]
fn lane_with_its_own_account_keeps_it_and_ignores_its_agents_account() {
    // The lane names work; agent-a names codex. codex is limited, work is not: the lane starts on work.
    let cfg = config(&lane("own", "\"pick-a\"", "account = \"work\"\n"), "");
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-a")], limited("codex")));
    assert_eq!(started(&plan), vec![("own".into(), "U1".into(), Some("work".into()))]);

    // Limited work does block it, and the reason names work with no agent source note.
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-a")], limited("work")));
    let r = result_of(&plan, "own");
    assert_eq!(r.gate, "quota_window");
    assert!(r.reason.contains("account work"), "{}", r.reason);
    assert!(!r.reason.contains("from agent"), "{}", r.reason);
}

#[test]
fn lane_without_account_whose_agent_has_none_uses_the_provider_default() {
    // agent-b names no account: its model m2 is on fakep, whose default account is codex.
    let cfg = config(&lane("prov", "\"pick-b\"", ""), "");
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-b")], QuotaView::default()));
    assert_eq!(started(&plan), vec![("prov".into(), "U1".into(), Some("codex".into()))]);

    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-b")], limited("codex")));
    let r = result_of(&plan, "prov");
    assert_eq!(r.gate, "quota_window");
    assert!(r.reason.ends_with("(account codex from provider fakep default for model m2)"), "{}", r.reason);
}

#[test]
fn pace_gate_applies_to_a_codex_agent_on_a_lane_without_an_account() {
    // Level 3 on codex stops fix starts. Both lanes run codex sessions: one through its agent, one
    // through its agent's provider default. Neither has an account of its own.
    let policy = "[[pace]]\naccount = \"codex\"\n";
    let cfg = config(
        &format!("{}{}", lane("gen", "\"pick-a\"", ""), lane("prov", "\"pick-b\"", "")),
        policy,
    );
    let mut quota = QuotaView::default();
    quota.paces.insert("codex".to_string(), level3());
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-a"), unit_at("U2", "pick-b")], quota));

    assert!(started(&plan).is_empty(), "{plan:?}");
    let r = result_of(&plan, "gen");
    assert_eq!(r.gate, "pace");
    assert!(r.reason.starts_with("pace codex level 3: fix sessions capped at 0"), "{}", r.reason);
    assert!(r.reason.ends_with("(account codex from agent agent-a)"), "{}", r.reason);
    assert_eq!(result_of(&plan, "prov").gate, "pace");

    // `kads why` names the blocked gate and the reason.
    let text = render_why(&cfg, &world(vec![unit_at("U1", "pick-a")], QuotaView::default()), &plan, Some("gen"), false);
    assert!(text.contains("BLOCKED at pace"), "{text}");
    assert!(text.contains("pace codex level 3"), "{text}");
}

#[test]
fn with_no_pace_table_the_codex_agent_lane_starts_as_before() {
    let cfg = config(&lane("gen", "\"pick-a\"", ""), "");
    let mut quota = QuotaView::default();
    quota.paces.insert("codex".to_string(), level3());
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-a")], quota));
    assert_eq!(started(&plan), vec![("gen".into(), "U1".into(), Some("codex".into()))]);
}

#[test]
fn a_codex_sample_without_a_window_does_not_block_the_lane() {
    // Admission reads [[window]] entries only, so a weekly sample alone blocks nothing (pacing reads it).
    let cfg = config(&lane("gen", "\"pick-a\"", ""), "");
    let mut quota = QuotaView::default();
    quota.samples.push(sample_codex(100.0));
    let plan = evaluate(&cfg, &world(vec![unit_at("U1", "pick-a")], quota));
    assert_eq!(started(&plan).len(), 1, "{plan:?}");
}
