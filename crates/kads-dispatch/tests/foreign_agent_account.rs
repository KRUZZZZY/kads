//! D-173: a lane with its own account runs a role agent on another provider under that agent's
//! account, and passes over units whose such account is refused.
//!
//! Live 2026-11-25: `terra-qa` (review, account codex) took a CI-triage unit whose agent runs the
//! free DeepSeek on OpenCode Zen. Zen's free-tier limit was charged to codex, blocking every codex
//! reviewer for hours; review backlog then held every fix lane at zero.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, StepState, UnitKind, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

const PROVIDERS: &str = r#"
[[provider]]
name = "codexp"
adapter = "fake"
default_account = "codex"

[[provider]]
name = "zenp"
adapter = "fake"
default_account = "zen"

[[model]]
id = "terra"
provider = "codexp"

[[model]]
id = "ds-free"
provider = "zenp"
"#;

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "codexp"
check_config_dir = false

[[account]]
name = "zen"
provider = "zenp"
check_config_dir = false
"#;

const AGENTS: &str = r#"
[[agent]]
name = "triage-zen"
runner = { model = "ds-free" }
account = "zen"
unsandboxed = true

[[agent]]
name = "reviewer"
runner = { model = "terra" }
unsandboxed = true
"#;

const ROLES: &str = r#"
[[role]]
name = "ci-triage"
kind = "review"
engine = "generic"
agents = ["triage-zen"]

[[role]]
name = "review"
kind = "review"
engine = "generic"
agents = ["reviewer"]
"#;

const PIPELINE: &str = r#"
[pipeline]
name = "d173"
version = 1
entry = ["ci-triage", "review"]

[[step]]
name = "ci-triage"
role = "ci-triage"
next = { accept = "complete", "*" = "hold:stuck" }

[[step]]
name = "review"
role = "review"
next = { accept = "complete", "*" = "hold:stuck" }
"#;

const LANES: &str = r#"
[[lane]]
name = "terra-qa"
roles = ["ci-triage", "review"]
kind = "any"
runner = { model = "terra" }
account = "codex"
max_open = 0
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 25, 18, 0, 0).unwrap()
}

fn config() -> ConfigSet {
    let mut s = BTreeMap::new();
    s.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    s.insert("providers.toml".to_string(), PROVIDERS.to_string());
    s.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    s.insert("agents.toml".to_string(), AGENTS.to_string());
    s.insert("roles.toml".to_string(), ROLES.to_string());
    s.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    s.insert("lanes.toml".to_string(), LANES.to_string());
    s.insert("policy.toml".to_string(), "[global]\nmax_concurrent = 1\n".to_string());
    from_sources(Path::new("."), &s).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

/// A unit waiting at `step`; `ci` units sort first in a review queue.
fn unit_at(id: &str, step: &str, ci: bool, age_min: i64) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - chrono::Duration::minutes(age_min));
    u.status = UnitStatus::InQa;
    u.status_since = now() - chrono::Duration::minutes(age_min);
    u.step = Some(step.to_string());
    u.state = Some(StepState::Waiting);
    u.ci = ci;
    u
}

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

/// Zen's free-tier limit, as the live block: no window, no end.
fn zen_limited() -> QuotaView {
    QuotaView {
        blocks: vec![AccountBlock {
            account: "zen".to_string(),
            kind: BlockKind::Limit,
            window: Some(WindowKind::SevenDay),
            until: None,
            reason: "provider usage limit: FreeUsageLimitError".to_string(),
            source: "test".to_string(),
            set_at: now(),
        }],
        ..Default::default()
    }
}

fn started(plan: &Plan) -> Vec<(String, String, Option<String>)> {
    plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone(), s.account.clone())).collect()
}

#[test]
fn a_ci_triage_unit_on_a_codex_review_lane_starts_on_the_triage_agents_account() {
    let cfg = config();
    let w = world(vec![unit_at("CI", "ci-triage", true, 10), unit_at("R", "review", false, 60)], QuotaView::default());
    let plan = evaluate(&cfg, &w);
    // The CI unit sorts first; its session is Zen's, not codex's.
    assert_eq!(started(&plan), vec![("terra-qa".into(), "CI".into(), Some("zen".into()))], "{plan:?}");
}

#[test]
fn a_limited_foreign_account_is_passed_over_and_the_lane_reviews_the_next_unit() {
    let cfg = config();
    let w = world(vec![unit_at("CI", "ci-triage", true, 10), unit_at("R", "review", false, 60)], zen_limited());
    let plan = evaluate(&cfg, &w);
    assert_eq!(started(&plan), vec![("terra-qa".into(), "R".into(), Some("codex".into()))], "{plan:?}");

    // With only the CI unit left, nothing starts and why names the refused account.
    let w = world(vec![unit_at("CI", "ci-triage", true, 10)], zen_limited());
    let plan = evaluate(&cfg, &w);
    assert!(started(&plan).is_empty(), "{plan:?}");
    let r = plan.results.iter().find(|r| r.lane == "terra-qa").unwrap();
    assert!(r.reason.contains("1 passed over: their agent's account zen is refused (D-173)"), "{}", r.reason);
}
