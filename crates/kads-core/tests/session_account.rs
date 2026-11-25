//! Session account resolution (D-56): the lane's account, else the agent's, else the default of the
//! provider that serves the agent's model (a pairing's lead model for a pairing).

use std::collections::BTreeMap;
use std::path::Path;

use kads_core::config::{from_sources, AccountSource, ConfigSet};

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "openai"
check_config_dir = false

[[account]]
name = "work"
provider = "anthropic"
check_config_dir = false
"#;

const PROVIDERS: &str = r#"
[[provider]]
name = "openai"
adapter = "fake"
default_account = "codex"

[[provider]]
name = "anthropic"
adapter = "fake"

[[model]]
id = "gpt-x"
provider = "openai"

[[model]]
id = "claude-x"
provider = "anthropic"
"#;

const PAIRINGS: &str = r#"
[profile.lead]
model = "gpt-x"

[profile.worker]
model = "claude-x"

[pairing.p]
lead = "lead"
worker = "worker"
"#;

const AGENTS: &str = r#"
[[agent]]
name = "with-account"
runner = { model = "claude-x" }
account = "work"
unsandboxed = true

[[agent]]
name = "provider-default"
runner = { model = "gpt-x" }
unsandboxed = true

[[agent]]
name = "pair-agent"
runner = { pairing = "p" }
unsandboxed = true

[[agent]]
name = "no-account"
runner = { model = "claude-x" }
unsandboxed = true
"#;

const LANES: &str = r#"
[[lane]]
name = "owned"
role = "fix"
runner = { model = "claude-x" }
account = "work"

[[lane]]
name = "bare-openai"
role = "fix"
runner = { model = "gpt-x" }

[[lane]]
name = "bare-anthropic"
role = "fix"
runner = { model = "claude-x" }
"#;

fn config() -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("pairings.toml".to_string(), PAIRINGS.to_string());
    sources.insert("agents.toml".to_string(), AGENTS.to_string());
    sources.insert("lanes.toml".to_string(), LANES.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

#[test]
fn the_lane_account_wins_for_a_model_on_its_provider() {
    let cfg = config();
    let lane = cfg.lane("owned").unwrap();
    // The agent's model is on anthropic, the lane's account's provider: the lane's account wins.
    let r = cfg.resolve_session_account(lane, Some("with-account")).unwrap();
    assert_eq!((r.account.as_str(), &r.source), ("work", &AccountSource::Lane));
    assert_eq!(cfg.session_account(lane, Some("no-account")).as_deref(), Some("work"));
    // The lane's own runner has no agent to judge: the lane's account, as before.
    assert_eq!(cfg.session_account(lane, None).as_deref(), Some("work"));
}

#[test]
fn an_agent_on_another_provider_runs_on_its_own_account_not_the_lanes() {
    // D-173: live 2026-11-25, a review lane on codex ran a CI-triage agent on OpenCode Zen; the
    // Zen free-tier limit was charged to codex and stalled every codex reviewer for hours.
    let cfg = config();
    let lane = cfg.lane("owned").unwrap();
    let r = cfg.resolve_session_account(lane, Some("provider-default")).unwrap();
    assert_eq!(r.account, "codex");
    assert_eq!(
        r.source,
        AccountSource::Provider { provider: "openai".to_string(), model: "gpt-x".to_string() }
    );
    // A pairing agent is judged by its lead model (gpt-x on openai).
    assert_eq!(cfg.session_account(lane, Some("pair-agent")).as_deref(), Some("codex"));
}

#[test]
fn a_lane_without_an_account_takes_the_agents_account() {
    let cfg = config();
    let lane = cfg.lane("bare-anthropic").unwrap();
    let r = cfg.resolve_session_account(lane, Some("with-account")).unwrap();
    assert_eq!(r.account, "work");
    assert_eq!(r.source, AccountSource::Agent("with-account".to_string()));
}

#[test]
fn an_agent_without_an_account_takes_its_providers_default() {
    let cfg = config();
    let lane = cfg.lane("bare-openai").unwrap();
    let r = cfg.resolve_session_account(lane, Some("provider-default")).unwrap();
    assert_eq!(r.account, "codex");
    assert_eq!(
        r.source,
        AccountSource::Provider { provider: "openai".to_string(), model: "gpt-x".to_string() }
    );
    assert_eq!(r.source.to_string(), "provider openai default for model gpt-x");
}

#[test]
fn a_pairing_agent_resolves_through_the_lead_model() {
    let cfg = config();
    let lane = cfg.lane("bare-anthropic").unwrap();
    // The lead is gpt-x on openai, whose default is codex. The worker's anthropic model is ignored.
    let r = cfg.resolve_session_account(lane, Some("pair-agent")).unwrap();
    assert_eq!(r.account, "codex");
    assert_eq!(
        r.source,
        AccountSource::Provider { provider: "openai".to_string(), model: "gpt-x".to_string() }
    );
}

#[test]
fn no_agent_names_means_the_lanes_own_runner_and_no_account_when_nothing_resolves() {
    let cfg = config();
    // The implicit agent lane:<name> of a runner lane: its model's provider has no default here.
    let anthropic = cfg.lane("bare-anthropic").unwrap();
    assert_eq!(cfg.session_account(anthropic, None), None);
    // An agent with no account and no provider default has no account at all.
    assert_eq!(cfg.session_account(anthropic, Some("no-account")), None);
    // The openai lane's implicit agent reaches the provider default.
    let openai = cfg.lane("bare-openai").unwrap();
    assert_eq!(cfg.session_account(openai, None).as_deref(), Some("codex"));
}

#[test]
fn lane_agents_lists_the_role_agents_or_the_lanes_own_runner() {
    let cfg = config();
    // No role of this config names agents, so the lane falls back to its own runner.
    let lane = cfg.lane("bare-openai").unwrap();
    assert_eq!(cfg.lane_agents(lane), vec!["lane:bare-openai".to_string()]);
}
