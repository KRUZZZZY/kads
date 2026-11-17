//! Builds the session runner a lane uses. A lane runs either one model (`runner.model`) or a
//! duet from a pairing (`runner.pairing`), where each side is a profile with its own model,
//! effort and caps. The runner is built per dispatch, so every session starts from the config
//! that is live at that moment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use kads_adapters::{
    adapter_for, codex, AccountSpec, AdapterError, Caps, CancelToken, ClaudeAdapter, ClefAdapter, FakeAdapter,
    SessionRequest, SessionResult, Usage,
};
use kads_adapters::sandbox::{git_config_path, git_write_paths, wrap, wrap_read_only_worktree, writes_worktree};
use kads_adapters::SandboxCtx;
use kads_core::config::agents::DuetPrompts;
use kads_core::config::sandboxes::Sandbox;
use kads_core::config::{Agent, ConfigSet, Lane, Profile, Runner};
use kads_core::model::Effort;
use kads_job::duet::{duet_from_config, DuetTemplates};
use kads_job::run::{AdapterRunner, SessionRunner};

/// Runs `inner` with the request shaped by a lane or a pairing profile: effort, caps, the
/// provider's command and env, and the profile's autocompact setting. Values already on the
/// request win over the provider's env; the command is set only when the request has none.
pub struct ProfileRunner {
    pub inner: Box<dyn SessionRunner>,
    pub effort: Option<Effort>,
    pub caps: Caps,
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The provider's sandbox (D-73). A request that brings its own prefix (an agent's sandbox) keeps it.
    pub sandbox: Option<ProviderSandbox>,
}

/// The jail a provider's sessions run in (`[[provider]].sandbox`, D-73), with the paths its
/// placeholders resolve against.
#[derive(Debug, Clone)]
pub struct ProviderSandbox {
    pub profile: Sandbox,
    pub repo_root: PathBuf,
    pub instance: PathBuf,
}

impl ProviderSandbox {
    /// Wrap `req`: the session's cwd is the worktree, bound writable for a write session and read-only
    /// otherwise; the run directory and its `tmp` are always writable, and `TMPDIR` points at that
    /// `tmp` because the jail's `/tmp` is an empty tmpfs in RAM. The provider's own env keys pass the
    /// profile's allowlist: they are config, not inherited environment.
    fn apply(&self, req: &mut SessionRequest, provider_env: &BTreeMap<String, String>) -> Result<(), AdapterError> {
        let wt = req.cwd.clone();
        let rw = req.write && writes_worktree(&self.profile);
        let git_write = git_write_paths(&wt);
        let extra_ro: Vec<PathBuf> = git_config_path(&wt).into_iter().collect();
        let tmp = req.run_dir.join("tmp");
        let ctx = SandboxCtx {
            worktree: Some(wt),
            run_dir: req.run_dir.clone(),
            tmp: tmp.clone(),
            repo_root: self.repo_root.clone(),
            instance: self.instance.clone(),
            account_dirs: Vec::new(),
            unit_branch: String::new(),
            adapter: self.inner_name(),
            unsandboxed: false,
            git_write,
            extra_ro,
        };
        let wrapped = if rw { wrap(&self.profile, &ctx) } else { wrap_read_only_worktree(&self.profile, &ctx) };
        let wrapper = wrapped.map_err(|e| AdapterError::Other(format!("sandbox: {e}")))?;
        req.sandbox_prefix = wrapper.prefix;
        let mut allow = wrapper.env_allow.unwrap_or_default();
        allow.extend(provider_env.keys().cloned());
        allow.push("TMPDIR".to_string());
        req.env_allow = Some(allow);
        req.env.insert("TMPDIR".to_string(), tmp.display().to_string());
        Ok(())
    }

    fn inner_name(&self) -> String {
        self.profile.name.clone()
    }
}

impl SessionRunner for ProfileRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut shaped = req.clone();
        if self.effort.is_some() {
            shaped.effort = self.effort;
        }
        shaped.caps = self.caps.clone();
        if shaped.command.is_empty() {
            shaped.command = self.command.clone();
        }
        for (key, value) in &self.env {
            shaped.env.entry(key.clone()).or_insert_with(|| value.clone());
        }
        if let Some(sandbox) = self.sandbox.as_ref().filter(|_| shaped.sandbox_prefix.is_empty()) {
            sandbox.apply(&mut shaped, &self.env)?;
        }
        self.inner.run(&shaped, cancel)
    }

    fn name(&self) -> String {
        self.inner.name()
    }
}

/// Fills the usage of a codex session from its log when the adapter reports none.
struct CodexUsage(Box<dyn SessionRunner>);

impl SessionRunner for CodexUsage {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut result = self.0.run(req, cancel)?;
        if result.usage == Usage::default() {
            if let Ok(log) = std::fs::read_to_string(&result.log_path) {
                if let Some(usage) = codex::usage_from_log(&log) {
                    result.usage = usage;
                }
            }
        }
        Ok(result)
    }

    fn name(&self) -> String {
        self.0.name()
    }
}

/// One model's runner with the pieces its profile needs.
struct ModelParts {
    runner: Box<dyn SessionRunner>,
    caps: Caps,
    command: Vec<String>,
    env: BTreeMap<String, String>,
    sandbox: Option<ProviderSandbox>,
}

fn model_parts(cfg: &ConfigSet, model_id: &str) -> Result<ModelParts> {
    let model = cfg
        .model(model_id)
        .ok_or_else(|| anyhow!("no model '{model_id}' in providers.toml"))?;
    let provider = cfg
        .provider(&model.provider)
        .ok_or_else(|| anyhow!("model '{model_id}': no provider '{}' in providers.toml", model.provider))?;

    let runner: Box<dyn SessionRunner> = match provider.adapter.as_str() {
        "fake" => {
            let script = provider.env.get("KADS_FAKE_SCRIPT").ok_or_else(|| {
                anyhow!("provider '{}' (adapter fake) needs env KADS_FAKE_SCRIPT", provider.name)
            })?;
            let fake = FakeAdapter::from_json_file(Path::new(script))
                .map_err(|e| anyhow!("provider '{}': {e}", provider.name))?;
            Box::new(fake)
        }
        "claude" => {
            let adapter = match model.price.clone() {
                Some(price) => ClaudeAdapter::with_price(price),
                None => ClaudeAdapter::default(),
            };
            Box::new(AdapterRunner(Box::new(adapter)))
        }
        "clef" => {
            // Clef is reached over HTTP with the provider's own url, retries and timeouts (CONFIG.md).
            let adapter = ClefAdapter::for_provider(provider)
                .map_err(|e| anyhow!("provider '{}': {e}", provider.name))?;
            Box::new(AdapterRunner(Box::new(adapter)))
        }
        name => {
            let adapter = adapter_for(name)
                .ok_or_else(|| anyhow!("provider '{}': unknown adapter '{name}'", provider.name))?;
            let base = AdapterRunner(adapter);
            if name == "codex" {
                Box::new(CodexUsage(Box::new(base)))
            } else {
                Box::new(base)
            }
        }
    };

    let caps = Caps {
        context_cap: model.context_cap,
        max_requests: model.max_requests,
        cost_cap_usd: model.cost_cap_usd,
        first_event_s: provider.first_event_s,
        quiet_s: provider.quiet_s,
        loop_guard: cfg.policy.reliability.loop_guard.clone(),
        ..Caps::default()
    };
    let sandbox = match &provider.sandbox {
        Some(name) => {
            let profile = cfg
                .sandbox(name)
                .ok_or_else(|| anyhow!("provider '{}': no sandbox '{name}' in sandboxes.toml", provider.name))?;
            Some(ProviderSandbox {
                profile: profile.clone(),
                repo_root: kads_job::brief::repo_path(cfg),
                instance: cfg.dir.clone(),
            })
        }
        None => None,
    };
    // The repository's session environment first (D-75); the provider's own values win.
    let mut env = cfg.repo.session_env_resolved();
    env.extend(provider.env.clone());
    Ok(ModelParts {
        runner,
        caps,
        command: provider.command.clone(),
        env,
        sandbox,
    })
}

/// The caps a pairing profile runs under: the model's, with the profile's overrides.
fn profile_caps(base: &Caps, profile: &Profile, model_max_requests: Option<u32>) -> Caps {
    Caps {
        context_cap: profile.context_cap.or(base.context_cap),
        max_requests: profile.max_requests.or(model_max_requests),
        ..base.clone()
    }
}

/// Build the runner for `lane`. Returns the runner, a label for it (the model id, or
/// `pairing:<name>` for a duet), and the caps for the lane's own sessions.
///
/// `fake` providers replay the script named by their `KADS_FAKE_SCRIPT` env. A plain script is read
/// when the runner is built, so each runner starts from its first step. A `{"cursor": true}` script
/// keeps its position in `<script>.cursor`, so its steps continue across runners built later.
pub fn build_runner(cfg: &ConfigSet, lane: &Lane) -> Result<(Box<dyn SessionRunner>, String, Caps)> {
    let Some(runner) = &lane.runner else {
        bail!("lane '{}' has no runner; its roles name the agents that run on it", lane.name);
    };
    build_runner_for(cfg, runner, &format!("lane '{}'", lane.name))
}

/// The runner for a `runner` block (a lane's, or a subagent's). `who` names the block in errors.
/// Same contract as [`build_runner`].
pub fn build_runner_for(cfg: &ConfigSet, runner: &Runner, who: &str) -> Result<(Box<dyn SessionRunner>, String, Caps)> {
    build_runner_with(cfg, runner, who, None)
}

/// The runner of an agent (generic roles). A pairing runner renders the agent's `duet_prompts` for its
/// turns when it names some (D-61), else the pairing's own (D-65). Otherwise the same as [`build_runner_for`].
pub fn build_agent_runner(cfg: &ConfigSet, agent: &Agent, who: &str) -> Result<(Box<dyn SessionRunner>, String, Caps)> {
    build_runner_with(cfg, &agent.runner, who, Some(&agent.duet_prompts))
}

/// The prompt files a pairing's duet renders for its turns (D-61, D-65). The agent's `duet_prompts`
/// when it names one, else the pairing's own table in pairings.toml. `None` keeps the built-in text of
/// every turn.
pub fn duet_templates(cfg: &ConfigSet, pairing: &str, agent_prompts: Option<&DuetPrompts>) -> Option<DuetTemplates> {
    let files = agent_prompts
        .filter(|p| !p.entries().is_empty())
        .or_else(|| cfg.pairing(pairing).map(|p| &p.duet_prompts))
        .filter(|p| !p.entries().is_empty())?;
    Some(DuetTemplates { dir: cfg.dir.clone(), files: files.clone() })
}

fn build_runner_with(
    cfg: &ConfigSet,
    runner: &Runner,
    who: &str,
    duet_prompts: Option<&DuetPrompts>,
) -> Result<(Box<dyn SessionRunner>, String, Caps)> {
    if let Some(pairing) = &runner.pairing {
        let make = |profile: &Profile| -> Result<Box<dyn SessionRunner>> {
            let parts = model_parts(cfg, &profile.model)?;
            let model_max = cfg.model(&profile.model).and_then(|m| m.max_requests);
            let mut env = parts.env;
            if let Some(n) = profile.autocompact {
                env.insert("HAIKU_AUTOCOMPACT".to_string(), n.to_string());
            }
            Ok(Box::new(ProfileRunner {
                inner: parts.runner,
                effort: profile.effort,
                caps: profile_caps(&parts.caps, profile, model_max),
                command: parts.command,
                env,
                sandbox: parts.sandbox,
            }))
        };
        let mut duet = duet_from_config(cfg, pairing, &make)?;
        duet.templates = duet_templates(cfg, pairing, duet_prompts);
        let lead = cfg
            .pairing(pairing)
            .and_then(|p| cfg.profile(&p.lead))
            .ok_or_else(|| anyhow!("pairing '{pairing}': no lead profile"))?;
        let caps = model_parts(cfg, &lead.model)?.caps;
        return Ok((Box::new(duet), format!("pairing:{pairing}"), caps));
    }

    let Some(model) = &runner.model else {
        bail!("{who} has neither runner.pairing nor runner.model");
    };
    let parts = model_parts(cfg, model)?;
    let caps = parts.caps.clone();
    let shaped = ProfileRunner {
        inner: parts.runner,
        effort: runner.effort,
        caps: caps.clone(),
        command: parts.command,
        env: parts.env,
        sandbox: parts.sandbox,
    };
    Ok((Box::new(shaped), model.clone(), caps))
}

/// The accounts.toml entry `name` as the adapters take it. `~/` in its config dir is expanded
/// against `$HOME`.
pub fn account_spec(cfg: &ConfigSet, name: &str) -> Option<AccountSpec> {
    let account = cfg.account(name)?;
    Some(AccountSpec {
        name: account.name.clone(),
        config_dir: expand_home(&account.config_dir),
        allow_default_dir: account.allow_default_dir,
        check_config_dir: account.check_config_dir,
        identity_command: account.identity_command.clone(),
        expect_identity: account.expect_identity.clone(),
    })
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

/// Adds the build environment (`MAKEFLAGS`, `CMAKE_BUILD_PARALLEL_LEVEL`) to a build session's request
/// (D-66). A value the request already holds wins, as in [`ProfileRunner`].
pub struct BuildEnvRunner {
    inner: Box<dyn SessionRunner>,
    env: BTreeMap<String, String>,
}

impl BuildEnvRunner {
    pub fn new(inner: Box<dyn SessionRunner>, env: BTreeMap<String, String>) -> Self {
        BuildEnvRunner { inner, env }
    }
}

impl SessionRunner for BuildEnvRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut shaped = req.clone();
        for (key, value) in &self.env {
            shaped.env.entry(key.clone()).or_insert_with(|| value.clone());
        }
        self.inner.run(&shaped, cancel)
    }

    fn name(&self) -> String {
        self.inner.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kads_core::prompt::{duet_sample, render_in, PromptContext};

    /// The shipped Zene instance, loaded as the supervisor loads it.
    fn instance() -> ConfigSet {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
        ConfigSet::load(&dir).unwrap_or_else(|e| panic!("{e:#?}"))
    }

    #[test]
    fn a_pairings_duet_prompts_apply_when_the_agent_names_none() {
        let cfg = instance();
        for agent in [None, Some(&DuetPrompts::default())] {
            let t = duet_templates(&cfg, "opus-haiku", agent).expect("the pairing's templates");
            assert_eq!(t.dir, cfg.dir);
            assert_eq!(t.files.plan.as_deref(), Some("prompts/duet-lead-plan.md"));
            assert_eq!(t.files.final_report.as_deref(), Some("prompts/duet-lead-final.md"));
            assert_eq!(t.files.worker.as_deref(), Some("agents/duet-worker.md"));
        }
    }

    #[test]
    fn an_agents_duet_prompts_override_the_pairings_as_a_whole() {
        let cfg = instance();
        let agent = DuetPrompts { plan: Some("agents/own-plan.md".into()), ..DuetPrompts::default() };
        let t = duet_templates(&cfg, "opus-haiku", Some(&agent)).expect("the agent's templates");
        assert_eq!(t.files.plan.as_deref(), Some("agents/own-plan.md"));
        assert_eq!(t.files.review, None, "the pairing's review is not merged in");
    }

    #[test]
    fn a_pairing_without_duet_prompts_keeps_the_built_in_text() {
        let mut cfg = instance();
        cfg.pairings.pairing.get_mut("opus-haiku").expect("pairing").duet_prompts = DuetPrompts::default();
        assert!(duet_templates(&cfg, "opus-haiku", None).is_none());
        assert!(duet_templates(&cfg, "opus-haiku", Some(&DuetPrompts::default())).is_none());
        assert!(duet_templates(&cfg, "no-such-pairing", None).is_none());
    }

    #[test]
    fn a_pairing_with_duet_prompts_renders_the_plan_template_with_the_brief() {
        let cfg = instance();
        let t = duet_templates(&cfg, "opus-haiku", None).expect("the pairing's templates");
        let path = t.files.plan.clone().expect("a plan template");
        let text = std::fs::read_to_string(t.dir.join(&path)).expect("the plan template");
        let mut duet = duet_sample();
        if let serde_json::Value::Object(map) = &mut duet {
            map.insert("brief".to_string(), serde_json::json!("BRIEF-MARKER: add a.txt and b.txt"));
        }
        let mut ctx = PromptContext::sample(&cfg, "", None, "");
        ctx.duet = duet;
        if let serde_json::Value::Object(vars) = &mut ctx.vars {
            vars.insert("max_packets_per_plan".to_string(), serde_json::json!(6));
        }
        let rendered = render_in(&[(path.clone(), text)], &ctx, Some(&t.dir)).expect("the plan template renders");
        assert!(rendered.text.contains("BRIEF-MARKER: add a.txt and b.txt"), "{}", rendered.text);
    }
}
