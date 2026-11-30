//! A role that is a failover list (`select = "cheapest-available"`, D-177) names alternatives: one runs
//! per start. A refusal on the account of one of them must not hold a lane while another admits a
//! start. Before this, every agent's account was judged as if they all ran together, and the train
//! supervisor (Terra on codex, then Claude on personal, then Claude on work) sat 11 h with its failed
//! train waiting because the Claude accounts were limited and blocked by hand (2026-11-30).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, StepState, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, GateResult, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const PROVIDERS: &str = r#"
[[provider]]
name = "p-codex"
adapter = "fake"
default_account = "codex"

[[provider]]
name = "p-claude"
adapter = "fake"
default_account = "personal"

[[model]]
id = "m-codex"
provider = "p-codex"

[[model]]
id = "m-claude"
provider = "p-claude"
"#;

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "p-codex"
check_config_dir = false

[[account]]
name = "personal"
provider = "p-claude"
check_config_dir = false

[[account]]
name = "work"
provider = "p-claude"
check_config_dir = false
"#;

const AGENTS: &str = r#"
[[agent]]
name = "sup-codex"
runner = { model = "m-codex" }
account = "codex"
unsandboxed = true

[[agent]]
name = "sup-personal"
runner = { model = "m-claude" }
account = "personal"
unsandboxed = true

[[agent]]
name = "sup-work"
runner = { model = "m-claude" }
account = "work"
unsandboxed = true
"#;

const ROLES: &str = r#"
[[role]]
name = "supervise"
kind = "work"
engine = "generic"
agents = ["sup-codex", "sup-personal", "sup-work"]
select = "cheapest-available"
checks = []
"#;

const PIPELINE: &str = r#"
[pipeline]
name = "failover"
version = 1
entry = ["supervise"]

[[step]]
name = "supervise"
role = "supervise"
next = { pass = "complete", "*" = "hold:stuck" }
"#;

const LANES: &str = "[[lane]]\nname = \"sup\"\nroles = [\"supervise\"]\nkind = \"any\"\n";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
}

fn config() -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("agents.toml".to_string(), AGENTS.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    sources.insert("lanes.toml".to_string(), LANES.to_string());
    sources.insert("policy.toml".to_string(), String::new());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn waiting_unit() -> Unit {
    let mut u = Unit::new("U1", UnitKind::Feature, "title U1", now());
    u.status = UnitStatus::Queued;
    u.step = Some("supervise".to_string());
    u.state = Some(StepState::Waiting);
    u
}

fn world(units: Vec<Unit>, blocks: &[(&str, BlockKind)]) -> World {
    let blocks = blocks
        .iter()
        .map(|(account, kind)| AccountBlock {
            account: account.to_string(),
            kind: *kind,
            window: (*kind == BlockKind::Limit).then_some(WindowKind::SevenDay),
            until: None,
            reason: "test".to_string(),
            source: "test".to_string(),
            set_at: now(),
        })
        .collect();
    World {
        now: now(),
        units: units.into(),
        running: Vec::new(),
        quota: QuotaView { blocks, ..Default::default() },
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

fn started(plan: &Plan) -> Vec<(String, Option<String>)> {
    plan.starts.iter().map(|s| (s.unit.clone(), s.account.clone())).collect()
}

#[test]
fn a_manual_block_and_limits_on_the_claude_accounts_do_not_hold_the_lane_while_codex_admits() {
    let cfg = config();
    let blocks = [("work", BlockKind::Manual), ("personal", BlockKind::Limit)];
    let plan = evaluate(&cfg, &world(vec![waiting_unit()], &blocks));
    assert_eq!(started(&plan), vec![("U1".to_string(), Some("codex".to_string()))], "{:?}", result_of(&plan, "sup"));
}

#[test]
fn with_no_unit_waiting_the_lane_is_not_shown_as_blocked_on_an_account_while_one_alternative_admits() {
    let cfg = config();
    let blocks = [("work", BlockKind::Manual), ("personal", BlockKind::Limit)];
    let plan = evaluate(&cfg, &world(Vec::new(), &blocks));
    let r = result_of(&plan, "sup");
    assert!(!matches!(r.gate.as_str(), "account_available" | "quota_window"), "{}: {}", r.gate, r.reason);
}

#[test]
fn the_lane_is_held_when_every_alternative_is_refused() {
    let cfg = config();
    let blocks = [("work", BlockKind::Manual), ("personal", BlockKind::Limit), ("codex", BlockKind::Limit)];
    let plan = evaluate(&cfg, &world(vec![waiting_unit()], &blocks));
    assert!(started(&plan).is_empty(), "{plan:?}");
    let r = result_of(&plan, "sup");
    assert!(matches!(r.gate.as_str(), "account_available" | "quota_window"), "{}: {}", r.gate, r.reason);
}
