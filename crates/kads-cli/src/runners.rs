//! Builds the session runner a lane uses. A lane runs either one model (`runner.model`) or a
//! duet from a pairing (`runner.pairing`), where each side is a profile with its own model,
//! effort and caps. The runner is built per dispatch, so every session starts from the config
//! that is live at that moment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use kads_adapters::{
    adapter_for, codex, AccountSpec, AdapterError, Caps, CancelToken, ClaudeAdapter, ClefAdapter, FakeAdapter,
    SessionRequest, SessionResult, Usage, VibeAdapter,
};
use kads_adapters::sandbox::{git_config_path, git_write_paths, wrap, wrap_read_only_worktree, writes_worktree};
use kads_adapters::SandboxCtx;
use kads_core::config::agents::DuetPrompts;
use kads_core::config::sandboxes::Sandbox;
use kads_core::config::{Agent, ConfigSet, Lane, Profile, Runner};
use kads_core::model::Effort;
use kads_job::duet::{duet_from_config, DuetTemplates};
use kads_job::run::{AdapterRunner, SessionRunner};
use kads_job::solo::{Availability, DriverKind, SoloRunner, SoloSub};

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
    /// Which account this model's sessions run under when the request's account is not on its
    /// provider (one side of a mixed duet, such as a DeepSeek lead with a Haiku worker). `None` keeps
    /// the request's account as it is.
    pub side_account: Option<SideAccount>,
}

/// The account rule of one model in a runner that mixes providers: a session keeps the request's
/// account when that account is on the model's provider, and otherwise runs under the provider's
/// `default_account` (none when the provider names none). So each side of a duet logs in with its
/// own provider's login, and a lane's runner can name any model or pairing whatever its account.
#[derive(Debug, Clone)]
pub struct SideAccount {
    pub provider: String,
    /// accounts.toml: account name -> provider.
    pub account_provider: BTreeMap<String, String>,
    pub default: Option<AccountSpec>,
}

impl SideAccount {
    fn apply(&self, req: &mut SessionRequest) {
        let on_provider = req
            .account
            .as_ref()
            .is_some_and(|a| self.account_provider.get(&a.name) == Some(&self.provider));
        if !on_provider {
            req.account = self.default.clone();
        }
    }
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
        let mut extra_ro: Vec<PathBuf> = git_config_path(&wt).into_iter().collect();
        // A session with an MCP server (an agent's session) starts the kads binary inside the jail.
        if let Some(bin) = req.env.get("KADS_BIN").filter(|b| !b.is_empty()) {
            extra_ro.push(PathBuf::from(bin));
        }
        let tmp = req.run_dir.join("tmp");
        // The session's own login directory (`{account}` in the profile): read-only, or read-write when
        // fs.write names it. An account with no directory (OpenCode, Codex with the default home)
        // mounts nothing.
        let account_dirs: Vec<PathBuf> = req
            .account
            .as_ref()
            .map(|a| a.config_dir.clone())
            .filter(|d| !d.as_os_str().is_empty() && d.is_dir())
            .into_iter()
            .collect();
        let ctx = SandboxCtx {
            worktree: Some(wt),
            run_dir: req.run_dir.clone(),
            tmp: tmp.clone(),
            repo_root: self.repo_root.clone(),
            instance: self.instance.clone(),
            account_dirs,
            unit_branch: String::new(),
            adapter: self.inner_name(),
            unsandboxed: false,
            git_write,
            extra_ro,
        };
        // A duet turn runs in `<run>/duet/<NN-side>`, but the duet prompts send its logs to the brief's
        // log folder `<run>/logs` (haiku-exec bound it as HAIKU_EXTRA_DIRS). Seen denied in the first
        // real GLM duet, 2026-11-18.
        let mut profile = self.profile.clone();
        if let Some(logs) = duet_log_dir(&req.run_dir) {
            std::fs::create_dir_all(&logs).map_err(|e| AdapterError::Other(format!("sandbox: {}: {e}", logs.display())))?;
            profile.fs.write.push(logs.display().to_string());
        }
        let wrapped = if rw { wrap(&profile, &ctx) } else { wrap_read_only_worktree(&profile, &ctx) };
        let wrapper = wrapped.map_err(|e| AdapterError::Other(format!("sandbox: {e}")))?;
        req.sandbox_prefix = wrapper.prefix;
        let mut allow = wrapper.env_allow.unwrap_or_default();
        allow.extend(provider_env.keys().cloned());
        allow.push("TMPDIR".to_string());
        req.env_allow = Some(allow);
        req.env.insert("TMPDIR".to_string(), tmp.display().to_string());
        // A jail that names fs.read hides ~/.config (other tools' settings and service passwords); a
        // tool that insists on a config home (OpenCode creates ~/.config/opencode) gets an empty private one.
        if !self.profile.fs.read.is_empty() && !req.env.contains_key("XDG_CONFIG_HOME") {
            let config_home = tmp.join("xdg-config");
            std::fs::create_dir_all(&config_home)
                .map_err(|e| AdapterError::Other(format!("sandbox: {}: {e}", config_home.display())))?;
            req.env.insert("XDG_CONFIG_HOME".to_string(), config_home.display().to_string());
            if let Some(allow) = req.env_allow.as_mut() {
                allow.push("XDG_CONFIG_HOME".to_string());
            }
        }
        // The profile's wall-clock limit stops a session that runs too long (it ends Stalled: not an
        // attempt, the unit goes back, the model rests).
        if let Some(wall) = self.wall_s() {
            if req.caps.wall_s == 0 || wall < req.caps.wall_s {
                req.caps.wall_s = wall;
            }
        }
        Ok(())
    }

    /// The profile's `limits.wall` in seconds, when it sets one that parses.
    pub fn wall_s(&self) -> Option<u64> {
        let text = self.profile.limits.wall.as_deref()?;
        let d = kads_core::timeutil::parse_duration(text).ok()?;
        u64::try_from(d.num_seconds()).ok().filter(|s| *s > 0)
    }

    fn inner_name(&self) -> String {
        self.profile.name.clone()
    }
}

/// The brief's log folder of a duet turn: `<run>/logs` for a turn directory `<run>/duet/<turn>`.
fn duet_log_dir(turn_dir: &Path) -> Option<PathBuf> {
    let duet = turn_dir.parent()?;
    (duet.file_name()? == "duet").then(|| duet.parent().map(|run| run.join("logs")))?
}

impl SessionRunner for ProfileRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut shaped = req.clone();
        if self.effort.is_some() {
            shaped.effort = self.effort;
        }
        // The runner's caps, except a supervise step's heartbeat (D-47), which is its session's quiet
        // limit. Before D-158 the provider's `quiet_s` overwrote it here, so `[role.supervise]
        // heartbeat` had no effect (the zene Sol sessions ran under openai-codex's 1500 s, not 10m).
        let heartbeat = req.caps.heartbeat_s;
        shaped.caps = self.caps.clone();
        if heartbeat > 0 {
            shaped.caps.quiet_s = heartbeat;
            shaped.caps.heartbeat_s = heartbeat;
        }
        if shaped.command.is_empty() {
            shaped.command = self.command.clone();
        }
        for (key, value) in &self.env {
            shaped.env.entry(key.clone()).or_insert_with(|| value.clone());
        }
        if let Some(side) = &self.side_account {
            side.apply(&mut shaped);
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

/// Sets a lane's auto-compact window (D-171) on every request: `HAIKU_AUTOCOMPACT`, which the claude
/// adapter turns into `--autocompact=<n>` for the direct CLI.
struct AutocompactRunner {
    inner: Box<dyn SessionRunner>,
    window: u64,
}

impl SessionRunner for AutocompactRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut shaped = req.clone();
        shaped.env.insert("HAIKU_AUTOCOMPACT".to_string(), self.window.to_string());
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
    side_account: SideAccount,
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
        "vibe" => {
            // Vibe exports no cost for a catalog model (DeepSeek on Mistral): the model's price fills it.
            let adapter = match model.price.clone() {
                Some(price) => VibeAdapter::with_price(price),
                None => VibeAdapter::default(),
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
    let side_account = SideAccount {
        provider: provider.name.clone(),
        account_provider: cfg.accounts.account.iter().map(|a| (a.name.clone(), a.provider.clone())).collect(),
        default: provider.default_account.as_deref().and_then(|name| account_spec(cfg, name)),
    };
    Ok(ModelParts {
        runner,
        caps,
        command: provider.command.clone(),
        env,
        sandbox,
        side_account,
    })
}

/// The runner of one pairing profile: its model's runner shaped by the profile's effort, caps and
/// autocompact setting, in its provider's jail and under its provider's account rule.
fn profile_runner(cfg: &ConfigSet, profile: &Profile) -> Result<Box<dyn SessionRunner>> {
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
        side_account: Some(parts.side_account),
    }))
}

/// One session-starting side of a runner block, for checks that run each side alone
/// (`kads lane test`): a single model is one side; a pairing is its lead and its worker.
pub struct Side {
    /// `model`, `lead` or `worker`.
    pub side: String,
    pub model: String,
    pub runner: Box<dyn SessionRunner>,
    pub caps: Caps,
}

/// The sides of `runner`, each built exactly as a session of that side is built (adapter, command,
/// jail, account rule, effort and caps). `who` names the block in errors.
pub fn runner_sides(cfg: &ConfigSet, runner: &Runner, who: &str) -> Result<Vec<Side>> {
    if let Some(pairing) = &runner.pairing {
        let p = cfg.pairing(pairing).ok_or_else(|| anyhow!("{who}: no pairing '{pairing}' in pairings.toml"))?;
        let mut out = Vec::new();
        for (side, name) in [("lead", &p.lead), ("worker", &p.worker)] {
            let profile = cfg
                .profile(name)
                .ok_or_else(|| anyhow!("{who}: pairing '{pairing}' {side} profile '{name}' is not in pairings.toml"))?;
            let caps = model_parts(cfg, &profile.model)?.caps;
            out.push(Side {
                side: side.to_string(),
                model: profile.model.clone(),
                runner: profile_runner(cfg, profile)?,
                caps,
            });
        }
        return Ok(out);
    }
    let (runner, model, caps) = build_runner_for(cfg, runner, who)?;
    Ok(vec![Side { side: "model".to_string(), model, runner, caps }])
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
    let (inner, label, caps) = build_runner_for(cfg, runner, &format!("lane '{}'", lane.name))?;
    Ok((wrap_lane_runner(cfg, lane, inner)?, label, caps))
}

/// What a lane adds around its runner's own: the auto-compact window (D-171), and the solo driver
/// wrapper when the lane names `[[lane.subagent]]` (D-122; on a review lane, D-174). A lane without
/// either gets `inner` back unchanged.
fn wrap_lane_runner(cfg: &ConfigSet, lane: &Lane, inner: Box<dyn SessionRunner>) -> Result<Box<dyn SessionRunner>> {
    // D-171: the lane's auto-compact window, as a pairing profile's `autocompact` is passed.
    let inner: Box<dyn SessionRunner> = match lane.autocompact {
        Some(window) => Box::new(AutocompactRunner { inner, window }),
        None => inner,
    };
    if lane.subagent.is_empty() {
        return Ok(inner);
    }
    Ok(Box::new(solo_runner(cfg, lane, inner)?))
}

/// The driver runner of a lane with `[[lane.subagent]]` (D-122): the lane's own runner wrapped so the
/// driver can start its subagents (Claude: the Agent tool; OpenCode: delegate tools).
pub fn solo_runner(cfg: &ConfigSet, lane: &Lane, inner: Box<dyn SessionRunner>) -> Result<SoloRunner> {
    let who = format!("lane '{}'", lane.name);
    let driver_model = lane
        .runner
        .as_ref()
        .filter(|r| r.pairing.is_none())
        .and_then(|r| r.model.clone())
        .ok_or_else(|| anyhow!("{who}: subagents need a solo driver (runner.model)"))?;
    solo_runner_with(cfg, lane, inner, driver_model, false)
}

/// The runner of an agent (generic roles) on `lane` (D-158): wrapped as a solo driver when the lane
/// has no runner of its own and names `[[lane.subagent]]` (the train supervisor's Terra workers);
/// every session of its step then gets the delegates. Otherwise [`build_agent_runner`].
pub fn build_agent_runner_on(cfg: &ConfigSet, agent: &Agent, lane: Option<&Lane>, who: &str) -> Result<(Box<dyn SessionRunner>, String, Caps)> {
    let (inner, label, caps) = build_agent_runner(cfg, agent, who)?;
    let Some(lane) = lane.filter(|l| l.runner.is_none() && !l.subagent.is_empty()) else {
        return Ok((inner, label, caps));
    };
    let Some(model) = agent.runner.model.clone().filter(|_| agent.runner.pairing.is_none()) else {
        return Ok((inner, label, caps));
    };
    Ok((Box::new(solo_runner_with(cfg, lane, inner, model, true)?), label, caps))
}

fn solo_runner_with(cfg: &ConfigSet, lane: &Lane, inner: Box<dyn SessionRunner>, driver_model: String, all_sessions: bool) -> Result<SoloRunner> {
    let who = format!("lane '{}'", lane.name);
    let provider = cfg
        .model_provider(&driver_model)
        .ok_or_else(|| anyhow!("{who}: model '{driver_model}' has no provider"))?;
    let kind = match provider.adapter.as_str() {
        "claude" => DriverKind::Claude,
        "opencode" => DriverKind::Opencode,
        "codex" => DriverKind::Codex,
        other => bail!("{who}: subagents need a claude, opencode or codex driver, not adapter '{other}'"),
    };
    let read = |path: &str| -> Result<String> {
        std::fs::read_to_string(cfg.dir.join(path)).map_err(|e| anyhow!("{who}: {path}: {e}"))
    };
    let mut subs = Vec::new();
    let mut delegates: Vec<Box<dyn SessionRunner>> = Vec::new();
    for sub in &lane.subagent {
        let model = sub.runner.model.clone().ok_or_else(|| anyhow!("{who} subagent '{}': runner.model is required", sub.name))?;
        let prompt = sub.prompt.0.iter().map(|p| read(p)).collect::<Result<Vec<_>>>()?.join("\n\n");
        // A delegate runs as its own session through the broker: every subagent of an OpenCode
        // driver, and a Claude driver's subagent whose model is not on an Anthropic (claude adapter)
        // provider (D-150). A Claude driver's Claude subagents run inside its session.
        let delegate = match kind {
            DriverKind::Opencode | DriverKind::Codex => true,
            DriverKind::Claude => cfg.model_provider(&model).is_some_and(|p| p.adapter != "claude"),
        };
        let account = if delegate {
            let name = sub.account.clone().or_else(|| side_account_name(cfg, lane.account.as_deref(), &model));
            let name = name.ok_or_else(|| anyhow!("{who} subagent '{}': no account for '{model}'", sub.name))?;
            Some(account_spec(cfg, &name).ok_or_else(|| anyhow!("{who} subagent '{}': no account '{name}'", sub.name))?)
        } else {
            None
        };
        if delegate {
            // The delegate's own runner: its model's provider command, jail and account rule, with the
            // subagent's effort and a wall limit of `timeout_s` (the jail's own limit when shorter).
            let parts = model_parts(cfg, &model)?;
            let caps = Caps { wall_s: sub.timeout_s, ..parts.caps.clone() };
            delegates.push(Box::new(ProfileRunner {
                inner: parts.runner,
                effort: sub.runner.effort,
                caps,
                command: parts.command,
                env: parts.env,
                sandbox: parts.sandbox,
                side_account: Some(parts.side_account),
            }));
        }
        subs.push(SoloSub {
            name: sub.name.clone(),
            model,
            effort: sub.runner.effort,
            description: sub.description.clone(),
            prompt,
            tools: sub.tools.clone(),
            max_calls: sub.max_calls,
            timeout_s: sub.timeout_s,
            delegate,
            failover: match &account {
                Some(primary) => cfg
                    .accounts
                    .failover
                    .iter()
                    .filter(|e| e.from == primary.name)
                    .filter_map(|e| account_spec(cfg, &e.to))
                    .collect(),
                None => Vec::new(),
            },
            account,
        });
    }
    let driver_prompt = match &lane.driver_prompt {
        Some(path) => read(path)?,
        None => String::new(),
    };
    let db = cfg.dir.join(&cfg.repo.paths.state_dir).join("kads.db");
    let providers: BTreeMap<String, String> =
        subs.iter().filter_map(|s| cfg.model(&s.model).map(|m| (s.model.clone(), m.provider.clone()))).collect();
    // A failover target (D-145) must also pass its quota admission: protect hours, weekly reserve,
    // brake. The primary keeps the plain block and rest check it always had.
    let failover_targets: std::collections::BTreeSet<String> = subs.iter().flat_map(|s| s.failover.iter().map(|a| a.name.clone())).collect();
    let quota_cfg = cfg.clone();
    let availability: Availability = Box::new(move |model, account| {
        let now = chrono::Utc::now();
        if let Some(why) = subagent_unavailable(&db, &providers, model, account, now) {
            return Some(why);
        }
        let acc = account.filter(|a| failover_targets.contains(*a))?;
        let store = kads_store::Store::open_read_only(&db).ok()?;
        let view = kads_quota::QuotaView::load(&store).ok()?;
        let verdict = kads_quota::admit(&quota_cfg, &view, acc, false, now);
        (!verdict.is_ok()).then(|| verdict.explain(acc))
    });
    let cost_cap_usd = cfg.model(&driver_model).and_then(|m| m.cost_cap_usd);
    Ok(SoloRunner {
        inner,
        kind,
        driver_model,
        subs,
        delegates,
        driver_prompt,
        availability,
        // As for an agent session's MCP server (agent_run.rs): KADS_BIN when set, else this executable.
        kads_bin: std::env::var_os("KADS_BIN")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| PathBuf::from("kads")),
        opencode_config: provider.env.get("OPENCODE_CONFIG_CONTENT").cloned(),
        cost_cap_usd,
        driver_quiet_s: provider.quiet_s,
        all_sessions,
        // D-174: a review lane's review sessions get the subagents (read-only).
        review_sessions: cfg.lane_serves_review_only(lane),
    })
}

/// Why a subagent may not run now: its model (or its provider) rests, or its account is blocked.
/// `None` when it may, or when the store cannot be read (the session then finds out itself).
fn subagent_unavailable(
    db: &Path,
    providers: &BTreeMap<String, String>,
    model: &str,
    account: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let store = kads_store::Store::open_read_only(db).ok()?;
    let provider_target = providers.get(model).map(|p| format!("provider:{p}"));
    if let Ok(rests) = store.rests() {
        if let Some(r) = rests
            .iter()
            .find(|r| r.until > now && (r.target == model || Some(&r.target) == provider_target.as_ref()))
        {
            return Some(format!("{} rests until {}: {}", r.target, r.until.format("%Y-%m-%d %H:%M UTC"), clip_reason(&r.reason)));
        }
    }
    let account = account?;
    let blocks = store.blocks().ok()?;
    let b = blocks.iter().find(|b| b.account == account && b.until.is_none_or(|u| u > now))?;
    let until = b.until.map_or_else(|| "further notice".to_string(), |u| u.format("%Y-%m-%d %H:%M UTC").to_string());
    Some(format!("account {account} is blocked ({}) until {until}: {}", b.kind.as_str(), clip_reason(&b.reason)))
}

fn clip_reason(reason: &str) -> String {
    reason.chars().take(120).collect()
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
        let make = |profile: &Profile| profile_runner(cfg, profile);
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
        side_account: Some(parts.side_account),
    };
    Ok((Box::new(shaped), model.clone(), caps))
}

/// The account a session of `model` runs under when its lane or agent names `account` (the
/// [`SideAccount`] rule): `account` when it is on the model's provider, else the provider's
/// `default_account`.
pub fn side_account_name(cfg: &ConfigSet, account: Option<&str>, model: &str) -> Option<String> {
    let provider = cfg.model_provider(model)?;
    match account.filter(|a| cfg.account(a).is_some_and(|acc| acc.provider == provider.name)) {
        Some(a) => Some(a.to_string()),
        None => provider.default_account.clone(),
    }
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

    /// Records the request it is given and answers nothing.
    #[derive(Default)]
    struct Recorder(std::sync::Arc<std::sync::Mutex<Option<SessionRequest>>>);

    impl SessionRunner for Recorder {
        fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
            *self.0.lock().unwrap() = Some(req.clone());
            Err(AdapterError::Other("recorded".into()))
        }
        fn name(&self) -> String {
            "recorder".into()
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/kads-cli-runners").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("wt")).unwrap();
        dir
    }

    fn request(dir: &Path, account: Option<AccountSpec>, write: bool) -> SessionRequest {
        SessionRequest {
            unit: "u".into(),
            lane: "l".into(),
            role: kads_core::model::LaneRole::Review,
            purpose: "review".into(),
            model: "m".into(),
            effort: None,
            prompt: "p".into(),
            cwd: dir.join("wt"),
            run_dir: dir.join("run"),
            write,
            resume: None,
            account,
            caps: Caps::default(),
            env: BTreeMap::new(),
            command: Vec::new(),
            tools: None,
            extra_args: Vec::new(),
            sandbox_prefix: Vec::new(),
            env_allow: None,
            duet: None,
        }
    }

    /// The request a model's runner hands its adapter, for `req`.
    fn shaped(cfg: &ConfigSet, model: &str, req: &SessionRequest) -> SessionRequest {
        let parts = model_parts(cfg, model).unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let runner = ProfileRunner {
            inner: Box::new(Recorder(seen.clone())),
            effort: None,
            caps: parts.caps,
            command: parts.command,
            env: parts.env,
            sandbox: parts.sandbox,
            side_account: Some(parts.side_account),
        };
        let _ = runner.run(req, &CancelToken::default());
        let got = seen.lock().unwrap().clone();
        got.expect("the inner runner saw a request")
    }

    /// D-171: a lane's `autocompact` puts the window on every request it runs, over a value already there.
    #[test]
    fn a_lane_autocompact_window_reaches_the_request() {
        let dir = scratch("autocompact");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let runner = AutocompactRunner { inner: Box::new(Recorder(seen.clone())), window: 100_000 };
        let mut req = request(&dir, None, false);
        req.env.insert("HAIKU_AUTOCOMPACT".into(), "off".into());
        let _ = runner.run(&req, &CancelToken::default());
        let got = seen.lock().unwrap().clone().expect("a request");
        assert_eq!(got.env.get("HAIKU_AUTOCOMPACT").map(String::as_str), Some("100000"));
    }

    /// One lane parsed from lanes.toml text.
    fn lane_from(text: &str) -> Lane {
        let file: kads_core::config::LanesFile = toml::from_str(text).unwrap_or_else(|e| panic!("{e}"));
        file.lane.into_iter().next().expect("one lane")
    }

    fn personal_spec(dir: &Path) -> AccountSpec {
        AccountSpec {
            name: "personal".into(),
            config_dir: dir.join("cfg-personal"),
            allow_default_dir: false,
            check_config_dir: false,
            identity_command: Vec::new(),
            expect_identity: String::new(),
        }
    }

    /// D-174: a review lane whose runner is one Claude model, with a Haiku subagent: the lane's runner
    /// gives a review session the agents file with read-only tools. The same lane without subagents
    /// hands the request through untouched, as before.
    #[test]
    fn a_review_lane_with_subagents_gives_its_review_session_read_only_agents() {
        let cfg = instance();
        let qa = "[[lane]]\nname = \"sonnet-qa-test\"\nrole = \"review\"\nrunner = { model = \"claude-sonnet-5-5\", effort = \"medium\" }\naccount = \"personal\"\n";
        let with_subs = lane_from(&format!("{qa}\n[[lane.subagent]]\nname = \"haiku\"\nrunner = {{ model = \"claude-haiku-5-5\", effort = \"high\" }}\nmax_calls = 4\n"));
        assert!(cfg.lane_serves_review_only(&with_subs));

        let dir = scratch("review-subagents");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let runner = wrap_lane_runner(&cfg, &with_subs, Box::new(Recorder(seen.clone()))).unwrap();
        let req = request(&dir, Some(personal_spec(&dir)), false);
        let _ = runner.run(&req, &CancelToken::default());
        let got = seen.lock().unwrap().clone().expect("a request");
        let agents_file = dir.join("run").join("agents.json");
        assert_eq!(got.extra_args.first().map(String::as_str), Some("--agents"), "{:?}", got.extra_args);
        assert_eq!(got.extra_args.get(1), Some(&agents_file.display().to_string()));
        let agents: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&agents_file).unwrap()).unwrap();
        assert_eq!(agents["haiku"]["model"], "claude-haiku-5-5");
        let tools: Vec<&str> = agents["haiku"]["tools"].as_array().unwrap().iter().filter_map(|t| t.as_str()).collect();
        assert_eq!(tools, kads_job::solo::REVIEW_SUB_TOOLS);
        assert!(!tools.contains(&"Edit") && !tools.contains(&"Write"), "{tools:?}");
        let driver_tools = got.tools.clone().expect("the driver's tools are named");
        assert!(driver_tools.contains(&"Agent".to_string()), "{driver_tools:?}");
        assert!(!driver_tools.contains(&"Edit".to_string()), "a read-only review driver stays read-only: {driver_tools:?}");
        assert!(got.prompt.starts_with("p\n\n## Subagents"), "{}", got.prompt);

        // The same review lane without subagents: the request reaches the runner exactly as given.
        let plain = lane_from(qa);
        let dir = scratch("review-plain");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let runner = wrap_lane_runner(&cfg, &plain, Box::new(Recorder(seen.clone()))).unwrap();
        let req = request(&dir, Some(personal_spec(&dir)), false);
        let _ = runner.run(&req, &CancelToken::default());
        let got = seen.lock().unwrap().clone().expect("a request");
        assert_eq!(got.tools, req.tools);
        assert_eq!(got.extra_args, req.extra_args);
        assert_eq!(got.env, req.env);
        assert_eq!(got.prompt, req.prompt);
        assert_eq!(got.write, req.write);
        assert!(!dir.join("run").join("agents.json").exists());
    }

    #[test]
    fn a_reviewer_gets_its_worktree_read_only_and_a_writer_gets_it_writable() {
        let cfg = instance();
        let dir = scratch("review-ro");
        let wt = dir.join("wt").display().to_string();
        for model in ["claude-haiku-5-5", "gpt-6.2-sol", "opencode-go/glm-5.3"] {
            let ro = shaped(&cfg, model, &request(&dir, None, false));
            let p = &ro.sandbox_prefix;
            assert_eq!(p.first().map(String::as_str), Some("bwrap"), "{model}: jailed");
            assert!(p.windows(3).any(|t| t[0] == "--ro-bind" && t[1] == wt), "{model}: worktree read-only: {p:?}");
            assert!(!p.windows(3).any(|t| t[0] == "--bind" && t[1] == wt), "{model}: reviewer must not write: {p:?}");
            let rw = shaped(&cfg, model, &request(&dir, None, true));
            assert!(rw.sandbox_prefix.windows(3).any(|t| t[0] == "--bind" && t[1] == wt), "{model}: writer writes");
            assert!(ro.caps.wall_s > 0, "{model}: the jail's wall limit applies");
        }
    }

    #[test]
    fn a_duet_turn_may_write_the_runs_log_folder_and_nothing_else_of_the_run() {
        let cfg = instance();
        let dir = scratch("duet-logs");
        let mut req = request(&dir, None, true);
        req.run_dir = dir.join("run.r1").join("duet").join("02-worker");
        let got = shaped(&cfg, "opencode-go/glm-5.3", &req);
        let logs = dir.join("run.r1").join("logs").display().to_string();
        assert!(got.sandbox_prefix.windows(3).any(|t| t[0] == "--bind" && t[1] == logs), "{:?}", got.sandbox_prefix);
        assert_eq!(duet_log_dir(&dir.join("run.r1")), None, "a plain run gets no extra folder");
    }

    #[test]
    fn each_side_runs_under_its_own_providers_account() {
        let cfg = instance();
        let dir = scratch("side-account");
        let opencode = account_spec(&cfg, "opencode-go");
        let work = account_spec(&cfg, "work");
        // A Haiku side of a lane on the OpenCode account runs under anthropic's default account (work).
        let haiku = shaped(&cfg, "claude-haiku-5-5", &request(&dir, opencode.clone(), true));
        assert_eq!(haiku.account.as_ref().map(|a| a.name.as_str()), Some("work"));
        // A GLM side of a lane on the work account runs under the OpenCode account.
        let glm = shaped(&cfg, "opencode-go/glm-5.3", &request(&dir, work.clone(), true));
        assert_eq!(glm.account.as_ref().map(|a| a.name.as_str()), Some("opencode-go"));
        // A side on its own provider keeps the lane's account.
        let opus = shaped(&cfg, "claude-opus-5-5", &request(&dir, work, true));
        assert_eq!(opus.account.as_ref().map(|a| a.name.as_str()), Some("work"));
        assert_eq!(side_account_name(&cfg, Some("opencode-go"), "claude-haiku-5-5").as_deref(), Some("work"));
        assert_eq!(side_account_name(&cfg, Some("personal"), "claude-haiku-5-5").as_deref(), Some("personal"));
        assert_eq!(side_account_name(&cfg, Some("work"), "gpt-6-luna").as_deref(), Some("codex"));
    }

    #[test]
    fn a_lane_points_at_any_model_or_pairing_by_its_runner_line_alone() {
        let cfg = instance();
        let lane = cfg.lane("duet-any-glm-glm").expect("lane").clone();
        let mut swapped = lane.clone();
        for runner in [
            Runner { model: Some("claude-opus-5-5".into()), pairing: None, effort: None },
            Runner { model: Some("gpt-6.2-sol".into()), pairing: None, effort: None },
            Runner { model: None, pairing: Some("opus-haiku".into()), effort: None },
            Runner { model: None, pairing: Some("deepseek-haiku".into()), effort: None },
        ] {
            swapped.runner = Some(runner.clone());
            let built = build_runner(&cfg, &swapped);
            assert!(built.is_ok(), "{runner:?}: {:?}", built.err());
            let sides = runner_sides(&cfg, &runner, "test").unwrap();
            for side in sides {
                assert!(
                    side_account_name(&cfg, lane.account.as_deref(), &side.model).is_some(),
                    "{runner:?}: side {} has an account",
                    side.side
                );
            }
        }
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
