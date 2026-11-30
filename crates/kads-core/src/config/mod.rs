//! Typed configuration for the KADS queue: one struct per TOML file, loaded together and
//! validated together. Every file is parsed with `deny_unknown_fields`, so a misspelt key is an
//! error with a file, line and column instead of being silently ignored.

pub mod accounts;
pub mod admission;
pub mod agents;
pub mod bands;
pub mod compat;
pub mod deprecated;
pub mod edit;
pub mod intake_cfg;
pub mod lanes;
pub mod pairings;
pub mod pipeline;
pub mod policy;
pub mod providers;
pub mod quotas;
pub mod repo;
pub mod roles;
pub mod sandboxes;
pub mod schedule;
pub mod sessions;
pub mod stages;
pub mod tiers;
pub mod validate;
pub mod watch;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub use compat::{Strictness, KADS_VERSION, MIN_VERSION_KEY};
pub use accounts::{Account, AccountsFile, BrakePeriod, FailoverEdge, WeeklyReserve, DEFAULT_PER_PROTECTED_HOUR_PCT};
pub use agents::{Agent, AgentsFile, Budget, OneOrMany, Subagent, SubagentMode};
pub use lanes::{spot_sample, Lane, LaneSubagent, LanesFile, Needs, Runner, SpotCheck, SUBAGENT_WRITE_TOOLS};
pub use pairings::{Pairing, PairingsFile, Profile};
pub use pipeline::{PipelineFile, PipelineHead, StatusMap, Step, StepBudget, Trigger};
pub use policy::{ActionsCfg, NotifyTarget, Policy, PolicyFile, Scope, NOTIFY_CATEGORIES};
pub use providers::{derive_family, BlockWindow, ModelCfg, Price, Provider, ProvidersFile, SubagentException};
pub use quotas::QuotasFile;
pub use repo::{BuildPoolCfg, RepoFile};
pub use roles::{OnInvalid, Role, RoleKind, RoleNeeds, RolesFile, Select, SuperviseCfg};
pub use sandboxes::{Sandbox, SandboxesFile};
pub use schedule::{active_pause, ActivePause, JobCfg, PauseTarget, PauseWindow, QuietHours, ScheduleFile};
pub use stages::{StageCfg, StageNeeds, StagesFile};
pub use tiers::{Ladders, Tier, TiersFile};

use crate::model::{Effort, LaneRole, StepState, UnitKind, UnitStatus};

/// The config files, in load order. `repo.toml` is required; the rest default when absent.
pub const FILES: [&str; 10] = [
    "repo.toml",
    "lanes.toml",
    "providers.toml",
    "accounts.toml",
    "quotas.toml",
    "pairings.toml",
    "tiers.toml",
    "policy.toml",
    "stages.toml",
    "schedule.toml",
];

/// The roles-model files (DESIGN-ROLES §1). Optional, loaded like [`FILES`] but kept out of it:
/// `kads init` writes exactly [`FILES`], and a config without these files runs the classic
/// pipeline (see [`ConfigSet::classic_default`]).
pub const ROLE_FILES: [&str; 4] = ["agents.toml", "roles.toml", "pipeline.toml", "sandboxes.toml"];

/// The embedded classic roles and pipeline (D-26), used when neither roles.toml nor
/// pipeline.toml is present.
const CLASSIC: &str = include_str!("classic.toml");

/// Every file the config set reads, in load order.
/// The flow file (D-86): the automation's rules and laws, proved when the config loads. Optional.
pub const FLOW_FILE: &str = "flows.toml";

fn all_files() -> impl Iterator<Item = &'static str> {
    FILES.iter().copied().chain(ROLE_FILES.iter().copied()).chain(std::iter::once(FLOW_FILE))
}

/// Directory of extra lane files (D-120). Every `*.toml` file under it (subdirectories included,
/// hidden names skipped) holds only `[[lane]]` tables; its lanes follow the lanes of `lanes.toml`,
/// files in path order. Typical use: `lanes.d/disabled.toml` for lanes kept for later.
pub const LANES_DIR: &str = "lanes.d";

/// True for a source name of a lane include file: `lanes.d/<path>.toml`.
pub fn is_lane_include(name: &str) -> bool {
    name.strip_prefix("lanes.d/").is_some_and(|rest| {
        rest.ends_with(".toml") && !rest.split('/').any(|part| part.is_empty() || part.starts_with('.') || part == "..")
    })
}

/// True for every name a config source may have: a fixed config file or a lane include.
pub fn is_config_source(name: &str) -> bool {
    all_files().any(|f| f == name) || is_lane_include(name)
}

/// The lane include files under `dir/lanes.d`, as source names (`lanes.d/a.toml`,
/// `lanes.d/disabled/b.toml`), sorted. Empty when the directory is absent.
pub fn lane_includes(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let child = format!("{rel}/{name}");
            match entry.file_type() {
                Ok(t) if t.is_dir() => walk(root, &child, out),
                Ok(_) if is_lane_include(&child) => out.push(child),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, LANES_DIR, &mut out);
    out.sort();
    out
}

/// Lane include files laid after `lanes.toml` in one text, so the lane checks (which find a lane's
/// line in the `lanes.toml` source) see every lane. `segments` maps a line of the joined text back
/// to its file: (source name, first line of the file in the joined text minus one, line count).
struct JoinedLanes {
    text: String,
    segments: Vec<(String, usize, usize)>,
}

fn join_lanes(sources: &BTreeMap<String, String>) -> Option<JoinedLanes> {
    let includes: Vec<(&String, &String)> = sources.iter().filter(|(k, _)| is_lane_include(k)).collect();
    if includes.is_empty() {
        return None;
    }
    let mut text = sources.get("lanes.toml").cloned().unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let mut segments = Vec::new();
    for (name, body) in includes {
        let start = text.lines().count();
        text.push_str(body);
        if !body.ends_with('\n') {
            text.push('\n');
        }
        segments.push((name.clone(), start, body.lines().count()));
    }
    Some(JoinedLanes { text, segments })
}

impl JoinedLanes {
    /// An error the checks placed in `lanes.toml` past its own lines belongs to an include file.
    fn remap(&self, e: &mut ConfigError) {
        if e.file != "lanes.toml" {
            return;
        }
        if let Some((name, start, _)) = self.segments.iter().find(|(_, start, n)| e.line > *start && e.line <= start + n) {
            e.file = name.clone();
            e.line -= start;
        }
    }
}

/// Shape of classic.toml: roles and pipeline sections in one file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassicDoc {
    #[serde(default)]
    role: Vec<Role>,
    #[serde(default)]
    pipeline: Option<PipelineHead>,
    #[serde(default)]
    trigger: Vec<Trigger>,
    #[serde(default)]
    step: Vec<Step>,
    #[serde(default)]
    status_map: BTreeMap<String, String>,
}

/// The classic roles and pipeline from the embedded classic.toml.
pub fn classic_roles_and_pipeline() -> (RolesFile, PipelineFile) {
    let doc: ClassicDoc = parse_file("classic.toml", CLASSIC)
        .unwrap_or_else(|e| panic!("embedded classic.toml must parse: {e}"));
    (
        RolesFile { role: doc.role },
        PipelineFile { pipeline: doc.pipeline, trigger: doc.trigger, step: doc.step, status_map: doc.status_map },
    )
}

/// One problem in one config file. `line` and `col` are 1-based; 0 means "no position".
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{file}:{line}:{col}: {message}")]
pub struct ConfigError {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub message: String,
}

/// A fully parsed and validated configuration directory.
/// Where a session's account came from (D-56). Shown by `kads why` and the doctor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountSource {
    /// The lane's own `account` (lanes.toml).
    Lane,
    /// The agent's `account` (agents.toml), or the lane's own runner read as `lane:<name>`.
    Agent(String),
    /// The default account of the provider that serves the agent's model. For a pairing, the lead's model.
    Provider { provider: String, model: String },
}

impl std::fmt::Display for AccountSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountSource::Lane => write!(f, "lane account"),
            AccountSource::Agent(agent) => write!(f, "agent {agent}"),
            AccountSource::Provider { provider, model } => {
                write!(f, "provider {provider} default for model {model}")
            }
        }
    }
}

/// A session's account and its source (D-56).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAccount {
    pub account: String,
    pub source: AccountSource,
}

#[derive(Debug, Clone)]
pub struct ConfigSet {
    pub dir: PathBuf,
    pub repo: RepoFile,
    pub lanes: LanesFile,
    pub providers: ProvidersFile,
    pub accounts: AccountsFile,
    pub quotas: QuotasFile,
    pub pairings: PairingsFile,
    pub tiers: TiersFile,
    pub policy: PolicyFile,
    pub stages: StagesFile,
    pub schedule: ScheduleFile,
    pub agents: AgentsFile,
    pub roles: RolesFile,
    pub pipeline: PipelineFile,
    pub sandboxes: SandboxesFile,
    /// flows.toml (D-86). Empty when the file is absent.
    pub flows: crate::prove::FlowsFile,
    /// True when neither roles.toml nor pipeline.toml exists: `roles` and `pipeline` are then the
    /// embedded classic set (D-26).
    pub classic_default: bool,
    /// File name -> raw text, for each config file that existed. Feeds [`ConfigSet::fingerprint`].
    pub sources: BTreeMap<String, String>,
    /// Non-fatal findings from [`validate::validate`], e.g. a tier no enabled lane uses.
    pub warnings: Vec<String>,
}

/// Parse one TOML file into `T`, strictly: an unknown key is an error. On failure the error carries
/// the position of the offending byte in `text` (when toml reports one) and toml's own message. A
/// top-level `kads_min_version` is checked against this binary and taken out first (D-117).
pub fn parse_file<T: DeserializeOwned>(file: &str, text: &str) -> Result<T, ConfigError> {
    parse_file_with(file, text, Strictness::Strict, &mut Vec::new())
}

/// [`parse_file`] with a strictness. Lenient: each key the file's struct does not know is cut from
/// the text and named in `warnings` (`file:line: unknown field ... ignored`), and the parse is
/// retried; any other error is returned as strict parsing returns it (D-117).
pub fn parse_file_with<T: DeserializeOwned>(
    file: &str,
    text: &str,
    mode: Strictness,
    warnings: &mut Vec<String>,
) -> Result<T, ConfigError> {
    let mut text = compat::take_min_version(file, text, compat::KADS_VERSION)?;
    // Each pass drops one unknown key; a file with more than this many is not worth reading.
    for _ in 0..64 {
        let e = match toml::from_str::<T>(&text) {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        let cut = match (mode, e.span()) {
            (Strictness::Lenient, Some(span)) if e.message().starts_with("unknown field") => {
                compat::key_value_range(&text, span.start)
            }
            _ => None,
        };
        let Some(range) = cut else {
            return Err(toml_error(file, &text, &e));
        };
        let (line, _) = line_col(&text, range.start);
        let what = e.message().split(", expected").next().unwrap_or("unknown field");
        warnings.push(format!(
            "{file}:{line}: {what} ignored (this reader is lenient; the supervisor and `kads config check` refuse it)"
        ));
        text.replace_range(range, "");
    }
    toml::from_str::<T>(&text).map_err(|e| toml_error(file, &text, &e))
}

fn toml_error(file: &str, text: &str, e: &toml::de::Error) -> ConfigError {
    let (line, col) = match e.span() {
        Some(span) => line_col(text, span.start),
        None => (0, 0),
    };
    ConfigError { file: file.to_string(), line, col, message: e.message().to_string() }
}

/// 1-based (line, column) of a byte offset. Columns count characters.
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let mut off = offset.min(text.len());
    while !text.is_char_boundary(off) {
        off -= 1;
    }
    let before = &text[..off];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let col = before[line_start..].chars().count() + 1;
    (line, col)
}

/// 1-based line of the first line of `text` that contains `needle`, or 1 if none does.
pub fn line_of(text: &str, needle: &str) -> usize {
    text.lines().position(|l| l.contains(needle)).map_or(1, |i| i + 1)
}

impl ConfigSet {
    /// Load every config file from `dir`, then validate the set.
    pub fn load(dir: &Path) -> Result<ConfigSet, Vec<ConfigError>> {
        let sources = read_sources(dir)?;
        from_sources(dir, &sources)
    }

    /// [`ConfigSet::load`] for a read-only reader (D-117): unknown keys are dropped and listed in
    /// `warnings` instead of failing the set. Never for the supervisor or a command that writes.
    pub fn load_lenient(dir: &Path) -> Result<ConfigSet, Vec<ConfigError>> {
        let sources = read_sources(dir)?;
        from_sources_with(dir, &sources, Strictness::Lenient)
    }

    /// SHA-256 (hex) over `name\0text\0` for each source, in file-name order. Changes whenever
    /// any config file's text changes.
    pub fn fingerprint(&self) -> String {
        let mut h = Sha256::new();
        for (name, text) in &self.sources {
            h.update(name.as_bytes());
            h.update([0u8]);
            h.update(text.as_bytes());
            h.update([0u8]);
        }
        format!("{:x}", h.finalize())
    }

    pub fn lane(&self, name: &str) -> Option<&Lane> {
        self.lanes.lane.iter().find(|l| l.name == name)
    }

    pub fn model(&self, id: &str) -> Option<&ModelCfg> {
        self.providers.model.iter().find(|m| m.id == id)
    }

    pub fn provider(&self, name: &str) -> Option<&Provider> {
        self.providers.provider.iter().find(|p| p.name == name)
    }

    pub fn account(&self, name: &str) -> Option<&Account> {
        self.accounts.account.iter().find(|a| a.name == name)
    }

    pub fn pairing(&self, name: &str) -> Option<&Pairing> {
        self.pairings.pairing.get(name)
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.pairings.profile.get(name)
    }

    pub fn tier(&self, name: &str) -> Option<&Tier> {
        self.tiers.tier.iter().find(|t| t.name == name)
    }

    /// True when policy.toml writes `[[band]]` tables (D-95).
    pub fn bands_on(&self) -> bool {
        !self.policy.band.is_empty()
    }

    /// The band index (in `[[band]]` order, easiest first) a lane works for. None: no bands, or an
    /// unbanded lane.
    pub fn lane_band(&self, lane: &Lane) -> Option<usize> {
        let name = lane.band.as_deref()?;
        self.policy.band.iter().position(|b| b.name == name)
    }

    /// The band of a unit and the signal that decided it. None when no bands are written.
    pub fn unit_band(&self, u: &crate::records::Unit) -> Option<(usize, bands::BandBy)> {
        self.bands_on().then(|| bands::assign(&self.policy.band, &self.policy.bands.default, u))
    }

    pub fn policy_named(&self, name: &str) -> Option<&Policy> {
        self.policy.policy.iter().find(|p| p.name == name)
    }

    /// The tiers a lane with `any_tier = true` may take past its tier list (D-49): the `[any_tier]`
    /// tiers when written, else every tier of kind feature plus the Claude bug tiers.
    pub fn any_tier_set(&self) -> Vec<String> {
        if let Some(tiers) = self.policy.any_tier.as_ref().and_then(|a| a.tiers.as_ref()) {
            return tiers.clone();
        }
        let mut out: Vec<String> = self
            .tiers
            .tier
            .iter()
            .filter(|t| t.kind == UnitKind::Feature)
            .map(|t| t.name.clone())
            .collect();
        for bug in policy::DEFAULT_ANY_TIER_BUGS {
            if !out.iter().any(|t| t == bug) {
                out.push((*bug).to_string());
            }
        }
        out
    }

    /// The models one agent runs, as (side, model id, effort): its own runner under the agent's name,
    /// and each subagent's under `<agent>/<subagent>` (the shape [`ConfigSet::lane_models`] lists).
    pub fn agent_models(&self, name: &str) -> Vec<(String, String, Option<Effort>)> {
        let Some(agent) = self.agent_view(name) else { return Vec::new() };
        let mut out = self.runner_sides(name, &agent.runner);
        for sub in &agent.subagent {
            out.extend(self.runner_sides(&format!("{name}/{}", sub.name), &sub.runner));
        }
        out
    }

    /// The agents of the roles a lane serves whose role is a failover list (`select =
    /// "cheapest-available"`, D-177): alternatives, of which one runs per start, not a team that runs
    /// together. Empty for a lane with its own runner.
    pub fn failover_agents(&self, lane: &Lane) -> Vec<String> {
        if lane.runner.is_some() {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::new();
        for role in self.lane_roles(lane).iter().filter_map(|r| self.role(r)) {
            if role.select == roles::Select::CheapestAvailable {
                for a in &role.agents {
                    if !out.contains(a) {
                        out.push(a.clone());
                    }
                }
            }
        }
        out
    }

    /// The models a lane runs, as (side, model id, effort). A `model` runner gives one "solo"
    /// side. A `pairing` runner gives "lead" and "worker" sides, each resolved through the
    /// pairing to its profile. Unknown pairing or profile names are skipped.
    ///
    /// A lane without a runner (D-39) runs the agents of the roles it serves: each agent's models
    /// are listed under the agent's name, and each subagent's under `<agent>/<subagent>`. The gates
    /// that match a lane's providers and accounts read these the same way.
    pub fn lane_models(&self, lane: &Lane) -> Vec<(String, String, Option<Effort>)> {
        let Some(runner) = &lane.runner else {
            let mut out = Vec::new();
            for role in self.lane_roles(lane).iter().filter_map(|r| self.role(r)) {
                for name in &role.agents {
                    out.extend(self.agent_models(name));
                }
            }
            return out;
        };
        let mut out = Vec::new();
        if let Some(model) = &runner.model {
            out.push(("solo".to_string(), model.clone(), runner.effort));
        }
        if let Some(pairing) = runner.pairing.as_deref().and_then(|n| self.pairing(n)) {
            for (side, profile_name) in [("lead", &pairing.lead), ("worker", &pairing.worker)] {
                if let Some(profile) = self.profile(profile_name) {
                    out.push((side.to_string(), profile.model.clone(), profile.effort));
                }
            }
        }
        out
    }

    /// The hard wall-clock limit of one session of the lane (D-131): the longest `limits.wall` of
    /// the sandboxes its sessions run in (each model's provider sandbox, and each agent's own
    /// sandbox). None when a model's provider sets no wall (the session is unbounded) or the lane
    /// has no models.
    pub fn lane_wall(&self, lane: &Lane) -> Option<chrono::Duration> {
        let wall_of = |name: Option<&str>| {
            let text = name.and_then(|n| self.sandbox(n))?.limits.wall.clone()?;
            crate::timeutil::parse_duration(&text).ok().filter(|d| *d > chrono::Duration::zero())
        };
        let mut max: Option<chrono::Duration> = None;
        for (_, model, _) in self.lane_models(lane) {
            let wall = wall_of(self.model_provider(&model).and_then(|p| p.sandbox.as_deref()))?;
            max = max.max(Some(wall));
        }
        for name in self.lane_agents(lane) {
            if let Some(wall) = self.agent_view(&name).and_then(|a| wall_of(a.sandbox.as_deref())) {
                max = max.max(Some(wall));
            }
        }
        max
    }

    /// The family of a model id (D-107): the model's configured or derived family; an id not in
    /// providers.toml is derived from the id alone.
    pub fn model_family(&self, id: &str) -> String {
        self.model(id).map_or_else(|| providers::derive_family(id), ModelCfg::family_name)
    }

    /// Whether one `review_fixers` entry (D-169) names the fixer model `model`: the entry (lower
    /// case) is the model's family (D-107), or the model id without its route is the entry or starts
    /// with `<entry>-`. So `anthropic` or `claude` names every Claude model, `claude-opus` names
    /// `claude-opus-5-5` but not `claude-haiku-5-5`, and `deepseek` names every DeepSeek route.
    pub fn fixer_entry_matches(&self, entry: &str, model: &str) -> bool {
        let entry = entry.trim().to_ascii_lowercase();
        if entry.is_empty() || model.trim().is_empty() {
            return false;
        }
        if self.model_family(model) == entry {
            return true;
        }
        let bare = model.rsplit('/').next().unwrap_or(model).trim().to_ascii_lowercase();
        bare == entry || bare.strip_prefix(entry.as_str()).is_some_and(|rest| rest.starts_with('-'))
    }

    /// Whether a review lane takes units fixed by `model` (D-169): it has no `review_fixers`, or one
    /// entry names the model.
    pub fn lane_admits_fixer(&self, lane: &Lane, model: &str) -> bool {
        match &lane.review_fixers {
            None => true,
            Some(list) => list.iter().any(|e| self.fixer_entry_matches(e, model)),
        }
    }

    /// The model that drives a lane's fix sessions, the one recorded as a unit's fixer (D-169): the
    /// runner model, or a pairing's lead profile model. `None` for a lane without a runner.
    pub fn lane_fixer_model(&self, lane: &Lane) -> Option<String> {
        let runner = lane.runner.as_ref()?;
        if let Some(m) = &runner.model {
            return Some(m.clone());
        }
        let pairing = self.pairing(runner.pairing.as_deref()?)?;
        self.profile(&pairing.lead).map(|p| p.model.clone())
    }

    /// The strength of a model at an effort (D-106), `None` when providers.toml gives none.
    pub fn model_strength(&self, id: &str, effort: Option<Effort>) -> Option<f64> {
        self.model(id).and_then(|m| m.strength_at(effort))
    }

    /// A lane's strength (D-106): a pairing lane's `strength` override when set, else the
    /// strongest model the lane runs (a pairing's lead and worker profiles, a solo model, or the
    /// agents of a runner-less lane). `None` when no model it runs has a strength: such a lane
    /// takes only units with no strength floor.
    pub fn lane_strength(&self, lane: &Lane) -> Option<f64> {
        if let Some(s) = lane
            .runner
            .as_ref()
            .and_then(|r| r.pairing.as_deref())
            .and_then(|p| self.pairing(p))
            .and_then(|p| p.strength)
        {
            return Some(s);
        }
        self.lane_models(lane)
            .iter()
            .filter_map(|(_, m, e)| self.model_strength(m, *e))
            .fold(None, |acc: Option<f64>, s| Some(acc.map_or(s, |a| a.max(s))))
    }

    /// The families a lane's verdict comes from when it reviews (D-107). A pairing lane's review is
    /// answered by its lead alone (duet.rs, ed98ca6), so only the lead counts; any other lane
    /// counts every model it runs.
    pub fn lane_review_families(&self, lane: &Lane) -> BTreeSet<String> {
        let models = self.lane_models(lane);
        let paired = lane.runner.as_ref().is_some_and(|r| r.pairing.is_some() && r.model.is_none());
        models
            .iter()
            .filter(|(side, _, _)| !paired || side == "lead")
            .map(|(_, m, _)| self.model_family(m))
            .collect()
    }

    /// Every family a lane's fix sessions run (D-107): both sides of a pairing, and every subagent a
    /// solo driver may start (D-122).
    pub fn lane_families(&self, lane: &Lane) -> BTreeSet<String> {
        self.lane_models(lane)
            .iter()
            .map(|(_, m, _)| m.clone())
            .chain(self.lane_subagent_models(lane).into_iter().map(|(_, m, _)| m))
            .map(|m| self.model_family(&m))
            .collect()
    }

    /// The subagents a lane's driver may start (D-122), as (subagent name, model id, effort). Not part
    /// of [`ConfigSet::lane_models`]: a lane is gated, rested and ranked by its driver alone, so a
    /// resting subagent model never holds the lane (the driver works on without it).
    pub fn lane_subagent_models(&self, lane: &Lane) -> Vec<(String, String, Option<Effort>)> {
        lane.subagent
            .iter()
            .filter_map(|s| s.runner.model.clone().map(|m| (s.name.clone(), m, s.runner.effort)))
            .collect()
    }

    /// A providers.toml `[[subagent_exception]]` by name (D-123).
    pub fn subagent_exception(&self, name: &str) -> Option<&providers::SubagentException> {
        self.providers.subagent_exception.iter().find(|e| e.name == name)
    }

    /// The models one runner block resolves to, under `side`. Same shape as [`ConfigSet::lane_models`]
    /// for a lane runner, with the pairing sides named `<side>:lead` and `<side>:worker`.
    pub fn runner_sides(&self, side: &str, runner: &Runner) -> Vec<(String, String, Option<Effort>)> {
        let mut out = Vec::new();
        if let Some(model) = &runner.model {
            out.push((side.to_string(), model.clone(), runner.effort));
        }
        if let Some(pairing) = runner.pairing.as_deref().and_then(|n| self.pairing(n)) {
            for (part, profile_name) in [("lead", &pairing.lead), ("worker", &pairing.worker)] {
                if let Some(profile) = self.profile(profile_name) {
                    out.push((format!("{side}:{part}"), profile.model.clone(), profile.effort));
                }
            }
        }
        out
    }

    /// The provider that serves a model id, if both exist.
    pub fn model_provider(&self, model_id: &str) -> Option<&Provider> {
        self.model(model_id).and_then(|m| self.provider(&m.provider))
    }

    /// D-154: the start gap of a provider in seconds and the key it comes from: its own
    /// `[[provider]].start_gap_s` when set, else `[global].provider_start_gap_s`. 0: no gap.
    pub fn provider_start_gap(&self, provider: &str) -> (u64, String) {
        match self.provider(provider).and_then(|p| p.start_gap_s) {
            Some(gap) => (gap, format!("providers.toml [[provider]] '{provider}' start_gap_s = {gap}")),
            None => {
                let gap = self.policy.global.provider_start_gap_s;
                (gap, format!("policy.toml [global].provider_start_gap_s = {gap}"))
            }
        }
    }

    pub fn role(&self, name: &str) -> Option<&Role> {
        self.roles.role.iter().find(|r| r.name == name)
    }

    /// The outcomes a role may report (DESIGN-ROLES §4.2). The role's own `outcomes` win. Else the
    /// `outcome` enum of its output schema, when the schema declares one. Else the kind's defaults.
    /// A schema that cannot be read or parsed is skipped here; validation reports it.
    pub fn role_outcomes(&self, role: &Role) -> Vec<String> {
        if !role.outcomes.is_empty() {
            return role.outcomes.clone();
        }
        if !role.output.is_empty() {
            let schema = std::fs::read_to_string(self.dir.join(&role.output))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
            if let Some(outcomes) = schema.as_ref().and_then(crate::jsonschema::outcome_enum) {
                return outcomes;
            }
        }
        role.declared_outcomes()
    }

    /// A declared agent from agents.toml. Use [`ConfigSet::agent_view`] to also resolve
    /// `pairing:<p>` and `lane:<l>` names.
    pub fn agent(&self, name: &str) -> Option<&Agent> {
        self.agents.agent.iter().find(|a| a.name == name)
    }

    pub fn sandbox(&self, name: &str) -> Option<&Sandbox> {
        self.sandboxes.sandbox.iter().find(|s| s.name == name)
    }

    pub fn step(&self, name: &str) -> Option<&Step> {
        self.pipeline.step.iter().find(|s| s.name == name)
    }

    /// The agent a role name refers to, in the form the engine uses (DESIGN-ROLES §2.1):
    /// a declared agent; `pairing:<p>` synthesised as a lead agent with a `partner` subagent; or
    /// `lane:<l>` synthesised from the lane's own runner (D-28). `None` when nothing matches.
    pub fn agent_view(&self, name: &str) -> Option<Agent> {
        if let Some(p) = name.strip_prefix("pairing:") {
            return self.pairing_agent(name, p);
        }
        if let Some(l) = name.strip_prefix("lane:") {
            let lane = self.lane(l)?;
            let runner = lane.runner.clone().unwrap_or_default();
            if let Some(p) = runner.pairing.as_deref() {
                let mut agent = self.pairing_agent(name, p)?;
                agent.account = lane.account.clone();
                return Some(agent);
            }
            return Some(Agent {
                name: name.to_string(),
                runner,
                account: lane.account.clone(),
                ..Agent::default()
            });
        }
        self.agent(name).cloned()
    }

    /// The account a session of `lane` runs under when the agent `agent` runs it (D-56), and where
    /// that account came from. Order: the lane's own `account`; else the agent's `account`; else the
    /// default account of the provider that serves the agent's model (a pairing's lead model).
    /// `agent` is any name [`ConfigSet::agent_view`] resolves. None means the lane's own runner, the
    /// implicit agent `lane:<name>`. None: the session runs under no account at all.
    ///
    /// D-173: the lane's account wins only for a model its provider serves. A role agent on another
    /// provider (a review lane on codex taking a CI-triage step whose agent runs on OpenCode Zen)
    /// runs, and is charged, on the agent's own account or its provider's default: otherwise a limit
    /// of the agent's provider blocks the lane's account and stalls every lane on it.
    pub fn resolve_session_account(&self, lane: &Lane, agent: Option<&str>) -> Option<SessionAccount> {
        let name = agent.map_or_else(|| format!("lane:{}", lane.name), str::to_string);
        if let Some(account) = &lane.account {
            if agent.is_none() || self.lane_account_serves(account, &name) {
                return Some(SessionAccount { account: account.clone(), source: AccountSource::Lane });
            }
        }
        let view = self.agent_view(&name)?;
        if let Some(account) = &view.account {
            return Some(SessionAccount { account: account.clone(), source: AccountSource::Agent(name) });
        }
        let model = self.runner_model(&view.runner)?;
        let provider = self.model_provider(&model)?;
        let account = provider.default_account.clone()?;
        Some(SessionAccount {
            account,
            source: AccountSource::Provider { provider: provider.name.clone(), model },
        })
    }

    /// False only when the agent's model is known to be served by a provider other than the
    /// account's (D-173). An agent, model or account the config cannot place keeps the lane's
    /// account, as before.
    fn lane_account_serves(&self, account: &str, agent: &str) -> bool {
        let Some(acc) = self.account(account) else { return true };
        let Some(model) = self.agent_view(agent).and_then(|v| self.runner_model(&v.runner)) else { return true };
        let Some(provider) = self.model_provider(&model) else { return true };
        provider.name == acc.provider
    }

    /// The account name of [`ConfigSet::resolve_session_account`], without its source.
    pub fn session_account(&self, lane: &Lane, agent: Option<&str>) -> Option<String> {
        self.resolve_session_account(lane, agent).map(|r| r.account)
    }

    /// The model a runner block serves: its `model`, or a pairing's lead model.
    fn runner_model(&self, runner: &Runner) -> Option<String> {
        runner.model.clone().or_else(|| {
            let pairing = self.pairing(runner.pairing.as_deref()?)?;
            Some(self.profile(&pairing.lead)?.model.clone())
        })
    }

    /// The agents a lane's sessions may run as, before a unit is picked (D-56): for each role the
    /// lane serves, the role's agents, or `lane:<name>` (the lane's own runner) when the role names
    /// none. Deduplicated, in role order.
    pub fn lane_agents(&self, lane: &Lane) -> Vec<String> {
        let own = format!("lane:{}", lane.name);
        let mut out: Vec<String> = Vec::new();
        for role in self.lane_roles(lane).iter().filter_map(|r| self.role(r)) {
            let names = if role.agents.is_empty() { vec![own.clone()] } else { role.agents.clone() };
            for name in names {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        if out.is_empty() {
            out.push(own);
        }
        out
    }

    /// Expand a pairing into a lead agent (the lead profile's model and effort) with one
    /// `partner` subagent (the worker profile).
    fn pairing_agent(&self, name: &str, pairing: &str) -> Option<Agent> {
        let pairing = self.pairing(pairing)?;
        let lead = self.profile(&pairing.lead)?;
        let worker = self.profile(&pairing.worker)?;
        Some(Agent {
            name: name.to_string(),
            runner: Runner { pairing: None, model: Some(lead.model.clone()), effort: lead.effort },
            context_cap: lead.context_cap,
            max_requests: lead.max_requests,
            subagent: vec![Subagent {
                name: "partner".to_string(),
                runner: Runner { pairing: None, model: Some(worker.model.clone()), effort: worker.effort },
                prompt: OneOrMany::default(),
                mode: SubagentMode::Delegate,
                max_calls: 5,
                budget: Budget::default(),
                when: String::new(),
                tools: Vec::new(),
            }],
            ..Agent::default()
        })
    }

    /// Roles a lane serves (D-28): its explicit `roles`, else every role of kind `work` for a
    /// `role = "fix"` lane or of kind `review` for a `role = "review"` lane.
    pub fn lane_roles(&self, lane: &Lane) -> Vec<String> {
        if let Some(explicit) = &lane.roles {
            return explicit.clone();
        }
        let kind = match lane.role {
            LaneRole::Fix => RoleKind::Work,
            LaneRole::Review => RoleKind::Review,
        };
        self.roles.role.iter().filter(|r| r.kind == kind).map(|r| r.name.clone()).collect()
    }

    /// D-174: whether `lane` serves review roles only: it serves at least one role, and every role it
    /// serves is of kind `review`. Such a lane's `[[lane.subagent]]` are offered in its review sessions.
    pub fn lane_serves_review_only(&self, lane: &Lane) -> bool {
        let kinds: Vec<RoleKind> = self.lane_roles(lane).iter().filter_map(|r| self.role(r)).map(|r| r.kind).collect();
        !kinds.is_empty() && kinds.iter().all(|k| *k == RoleKind::Review)
    }

    /// Steps a lane serves: steps whose role the lane serves and whose `lane` pin, if any, is
    /// this lane.
    pub fn lane_steps(&self, lane: &Lane) -> Vec<String> {
        let roles = self.lane_roles(lane);
        self.pipeline
            .step
            .iter()
            .filter(|s| roles.contains(&s.role) && (s.lane.is_none() || s.lane.as_deref() == Some(lane.name.as_str())))
            .map(|s| s.name.clone())
            .collect()
    }

    /// Whether `step` is one of [`ConfigSet::lane_steps`], without building the list (D-105: dispatch
    /// asks it for every waiting unit and every lane, each tick).
    pub fn lane_serves_step(&self, lane: &Lane, step: &str) -> bool {
        let kind = match lane.role {
            LaneRole::Fix => RoleKind::Work,
            LaneRole::Review => RoleKind::Review,
        };
        let serves_role = |role: &str| match &lane.roles {
            Some(explicit) => explicit.iter().any(|r| r == role),
            None => self.roles.role.iter().any(|r| r.kind == kind && r.name == role),
        };
        self.pipeline.step.iter().any(|s| {
            s.name == step && serves_role(&s.role) && (s.lane.is_none() || s.lane.as_deref() == Some(lane.name.as_str()))
        })
    }

    /// The pipeline's status map as typed pairs. Entries that do not parse are skipped here;
    /// [`validate::validate`] reports them at load, so a loaded set has none.
    pub fn status_map(&self) -> StatusMap {
        let entries = self
            .pipeline
            .status_map
            .iter()
            .filter_map(|(k, v)| StatusMap::parse_entry(k, v).ok())
            .collect();
        StatusMap::from_entries(entries)
    }

    /// The `(step, state)` a classic unit status sits at, through the pipeline's status map.
    pub fn unit_position(&self, status: UnitStatus) -> Option<(String, StepState)> {
        self.status_map().position(status)
    }
}

/// Read every existing config file in `dir` (absent files are skipped). Any file that exists
/// but cannot be read is reported as a [`ConfigError`] with line 0.
pub(crate) fn read_sources(dir: &Path) -> Result<BTreeMap<String, String>, Vec<ConfigError>> {
    let mut sources = BTreeMap::new();
    let mut read_errors = Vec::new();
    let includes = lane_includes(dir);
    for name in all_files().map(str::to_string).chain(includes) {
        let name = name.as_str();
        match std::fs::read_to_string(dir.join(name)) {
            Ok(text) => {
                sources.insert(name.to_string(), text);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => read_errors.push(ConfigError {
                file: name.to_string(),
                line: 0,
                col: 0,
                message: format!("cannot read: {e}"),
            }),
        }
    }
    if read_errors.is_empty() {
        Ok(sources)
    } else {
        Err(read_errors)
    }
}

/// Parse and validate a config set from in-memory text. Keys of `sources` that are not in
/// [`FILES`] are ignored. Every parse error in every file is returned, not just the first.
pub fn from_sources(dir: &Path, sources: &BTreeMap<String, String>) -> Result<ConfigSet, Vec<ConfigError>> {
    from_sources_with(dir, sources, Strictness::Strict)
}

/// [`from_sources`] with a strictness (D-117). Lenient findings are added to `warnings`.
pub fn from_sources_with(
    dir: &Path,
    sources: &BTreeMap<String, String>,
    mode: Strictness,
) -> Result<ConfigSet, Vec<ConfigError>> {
    let mut lenient = Vec::new();
    let sources: BTreeMap<String, String> = sources
        .iter()
        .filter(|(k, _)| is_config_source(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut errs = Vec::new();

    let repo: RepoFile = if sources.contains_key("repo.toml") {
        take(&sources, "repo.toml", mode, &mut lenient, &mut errs)
    } else {
        errs.push(ConfigError {
            file: "repo.toml".to_string(),
            line: 0,
            col: 0,
            message: "missing (run `kads init`)".to_string(),
        });
        RepoFile::default()
    };
    let mut lanes: LanesFile = take(&sources, "lanes.toml", mode, &mut lenient, &mut errs);
    // D-120: each include parses on its own (its errors carry its own file and line), then its
    // lanes follow those of lanes.toml.
    for name in sources.keys().filter(|k| is_lane_include(k)) {
        let more: LanesFile = take(&sources, name, mode, &mut lenient, &mut errs);
        lanes.lane.extend(more.lane);
    }
    let providers = take(&sources, "providers.toml", mode, &mut lenient, &mut errs);
    let accounts = take(&sources, "accounts.toml", mode, &mut lenient, &mut errs);
    let quotas = take(&sources, "quotas.toml", mode, &mut lenient, &mut errs);
    let pairings = take(&sources, "pairings.toml", mode, &mut lenient, &mut errs);
    let tiers = take(&sources, "tiers.toml", mode, &mut lenient, &mut errs);
    let policy = take(&sources, "policy.toml", mode, &mut lenient, &mut errs);
    let stages = take(&sources, "stages.toml", mode, &mut lenient, &mut errs);
    let schedule = take(&sources, "schedule.toml", mode, &mut lenient, &mut errs);
    let agents = take(&sources, "agents.toml", mode, &mut lenient, &mut errs);
    let sandboxes = take(&sources, "sandboxes.toml", mode, &mut lenient, &mut errs);
    let flows = take(&sources, FLOW_FILE, mode, &mut lenient, &mut errs);

    // roles.toml and pipeline.toml are a pair. Neither present means the classic pipeline.
    let has_roles = sources.contains_key("roles.toml");
    let has_pipeline = sources.contains_key("pipeline.toml");
    let classic_default = !has_roles && !has_pipeline;
    if has_roles != has_pipeline {
        let file = if has_roles { "roles.toml" } else { "pipeline.toml" };
        errs.push(ConfigError {
            file: file.to_string(),
            line: 0,
            col: 0,
            message: "roles.toml and pipeline.toml must be provided together".to_string(),
        });
    }
    let (roles, pipeline) = if classic_default {
        classic_roles_and_pipeline()
    } else {
        (take(&sources, "roles.toml", mode, &mut lenient, &mut errs), take(&sources, "pipeline.toml", mode, &mut lenient, &mut errs))
    };
    if !errs.is_empty() {
        return Err(errs);
    }

    let mut set = ConfigSet {
        dir: dir.to_path_buf(),
        repo,
        lanes,
        providers,
        accounts,
        quotas,
        pairings,
        tiers,
        policy,
        stages,
        schedule,
        agents,
        roles,
        pipeline,
        sandboxes,
        flows,
        classic_default,
        sources,
        warnings: Vec::new(),
    };
    let joined = join_lanes(&set.sources);
    let own_lanes = joined.as_ref().map(|j| set.sources.insert("lanes.toml".to_string(), j.text.clone()));
    let checked = validate::validate(&set);
    match own_lanes {
        Some(Some(text)) => {
            set.sources.insert("lanes.toml".to_string(), text);
        }
        Some(None) => {
            set.sources.remove("lanes.toml");
        }
        None => {}
    }
    set.warnings = match checked {
        Ok(w) => w,
        Err(mut errs) => {
            if let Some(j) = &joined {
                errs.iter_mut().for_each(|e| j.remap(e));
            }
            // A lenient (read-only) reader shows a set that breaks a rule this binary knows,
            // rather than nothing: a config written for a newer kads, where a rule was relaxed,
            // blanked the status window (2026-11-26, D-174's review-lane subagents). The
            // supervisor and `kads config check` load strictly and still refuse it.
            if mode == Strictness::Strict {
                return Err(errs);
            }
            errs.iter()
                .map(|e| format!("{e} (ignored: this reader is lenient; the supervisor and `kads config check` refuse it)"))
                .collect()
        }
    };
    set.warnings.extend(deprecated::warnings(&set));
    set.warnings.extend(lenient);
    Ok(set)
}

/// Parse one optional file. Absent means the type's default; a parse error is recorded and the
/// default is returned so that the remaining files are still checked.
fn take<T: DeserializeOwned + Default>(
    sources: &BTreeMap<String, String>,
    file: &str,
    mode: Strictness,
    warnings: &mut Vec<String>,
    errs: &mut Vec<ConfigError>,
) -> T {
    match sources.get(file) {
        None => T::default(),
        Some(text) => parse_file_with(file, text, mode, warnings).unwrap_or_else(|e| {
            errs.push(e);
            T::default()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LaneKind, LaneRole, OnStale};
    use crate::config::policy::LaneView;

    const REPO: &str = "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n";
    /// One fake provider serving models `m`, `gpt-x` and `deepseek-y`, so lanes validate.
    const FAKE_PROVIDERS: &str = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"

[[model]]
id = \"gpt-x\"
provider = \"fake\"

[[model]]
id = \"deepseek-y\"
provider = \"fake\"
";
    /// A pairing `p` (lead `p-lead`, worker `p-worker`) over model `m`.
    const FAKE_PAIRINGS: &str = "\
[profile.p-lead]
model = \"m\"

[profile.p-worker]
model = \"m\"

[pairing.p]
lead = \"p-lead\"
worker = \"p-worker\"
";

    fn src(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn dir() -> &'static Path {
        Path::new(".")
    }

    #[test]
    fn minimal_repo_loads_and_everything_else_is_default() {
        let set = from_sources(dir(), &src(&[("repo.toml", REPO)])).unwrap();
        assert_eq!(set.repo.repo.name, "x");
        assert_eq!(set.repo.repo.path, "/tmp/x");
        assert_eq!(set.repo.repo.base_branch, "main");
        assert_eq!(set.repo.repo.fix_base, "");
        assert_eq!(set.repo.repo.upstream_base, None);
        assert_eq!(set.repo.branches, repo::Branches::default());
        assert_eq!(set.repo.branches.bug, "bugs/kads-{id}");
        assert_eq!(set.repo.commands, repo::Commands::default());
        assert!(set.repo.gate.is_empty());
        assert_eq!(set.repo.rules, repo::Rules::default());
        assert_eq!(set.repo.product, repo::Product::default());
        assert_eq!(set.repo.negctl, repo::NegctlCfg::default());
        assert_eq!(set.repo.negctl.product_globs, vec!["**/*".to_string()]);
        assert_eq!(set.repo.train, repo::TrainCfg::default());
        assert_eq!(set.repo.train.max_merges, 40);
        assert_eq!(set.repo.resources, repo::Resources::default());
        assert_eq!(set.repo.paths, repo::Paths::default());
        assert_eq!(set.repo.report, repo::ReportCfg::default());
        assert_eq!(set.repo.report.dir, "docs/kads-reports");
        assert_eq!(set.lanes, LanesFile::default());
        assert_eq!(set.providers, ProvidersFile::default());
        assert_eq!(set.accounts, AccountsFile::default());
        assert_eq!(set.quotas, QuotasFile::default());
        assert_eq!(set.pairings, PairingsFile::default());
        assert_eq!(set.tiers, TiersFile::default());
        assert_eq!(set.policy, PolicyFile::default());
        assert_eq!(set.stages, StagesFile::default());
        assert_eq!(set.schedule, ScheduleFile::default());
        assert_eq!(set.policy.global.max_concurrent, 5);
        assert_eq!(set.quotas.defaults.on_stale, OnStale::AssumeLimited);
        assert_eq!(set.sources.len(), 1);
    }

    #[test]
    fn lane_defaults_hold() {
        let lanes = "[[lane]]\nname = \"f1\"\nrunner = { pairing = \"p\" }\nslot_group = \"medium\"\n";
        let set = from_sources(
            dir(),
            &src(&[
                ("repo.toml", REPO),
                ("lanes.toml", lanes),
                ("providers.toml", FAKE_PROVIDERS),
                ("pairings.toml", FAKE_PAIRINGS),
            ]),
        )
        .unwrap();
        let lane = set.lane("f1").unwrap();
        assert!(lane.enabled);
        assert_eq!(lane.max_open, 1);
        assert!(!lane.holds_slot_in_review);
        assert_eq!(lane.needs.ram_gb, 3.0);
        assert_eq!(lane.needs.disk_gb, 0.0);
        assert_eq!(lane.kind, LaneKind::Any);
        assert_eq!(lane.role, LaneRole::Fix);
        assert_eq!(lane.priority, 50);
        assert_eq!(lane.slot_group, "medium");
        let runner = lane.runner.as_ref().expect("lane runner");
        assert_eq!(runner.pairing.as_deref(), Some("p"));
        assert_eq!(runner.model, None);
    }

    #[test]
    fn unknown_key_is_an_error_with_its_line() {
        let lanes = "[[lane]]\nname = \"a\"\nrunner = { model = \"m\" }\nbogus = 1\n";
        let errs = from_sources(dir(), &src(&[("repo.toml", REPO), ("lanes.toml", lanes)])).unwrap_err();
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].file, "lanes.toml");
        assert_eq!(errs[0].line, 4, "{errs:?}");
        assert!(errs[0].message.contains("bogus"), "{errs:?}");
    }

    #[test]
    fn syntax_errors_in_two_files_are_both_reported() {
        let policy = "[[policy]\nname = \"x\"\n";
        let tiers = "[[tier]\nname = \"t\"\n";
        let errs = from_sources(
            dir(),
            &src(&[("repo.toml", REPO), ("policy.toml", policy), ("tiers.toml", tiers)]),
        )
        .unwrap_err();
        assert_eq!(errs.len(), 2, "{errs:?}");
        let files: Vec<&str> = errs.iter().map(|e| e.file.as_str()).collect();
        assert!(files.contains(&"policy.toml"), "{errs:?}");
        assert!(files.contains(&"tiers.toml"), "{errs:?}");
        assert!(errs.iter().all(|e| e.line >= 1), "{errs:?}");
    }

    #[test]
    fn missing_repo_toml_is_reported() {
        let errs = from_sources(dir(), &src(&[])).unwrap_err();
        assert_eq!(
            errs,
            vec![ConfigError {
                file: "repo.toml".into(),
                line: 0,
                col: 0,
                message: "missing (run `kads init`)".into(),
            }]
        );
    }

    #[test]
    fn lane_models_resolves_pairing_and_solo() {
        let pairings = "\
[profile.lead-m]
model = \"gpt-x\"
effort = \"high\"

[profile.worker-m]
model = \"deepseek-y\"

[pairing.p]
lead = \"lead-m\"
worker = \"worker-m\"
";
        let lanes = "\
[[lane]]
name = \"duet\"
runner = { pairing = \"p\" }

[[lane]]
name = \"solo\"
runner = { model = \"m\", effort = \"low\" }
";
        let providers = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"gpt-x\"
provider = \"fake\"

[[model]]
id = \"deepseek-y\"
provider = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"
";
        let mut set = from_sources(
            dir(),
            &src(&[
                ("repo.toml", REPO),
                ("pairings.toml", pairings),
                ("providers.toml", providers),
                ("lanes.toml", lanes),
            ]),
        )
        .unwrap();
        // A lane whose pairing does not exist is rejected by validation, so it is added after
        // loading; lane_models must still return nothing for it.
        set.lanes.lane.push(Lane {
            name: "lost".into(),
            runner: Some(Runner { pairing: Some("nope".into()), ..Runner::default() }),
            ..Lane::default()
        });
        assert_eq!(
            set.lane_models(set.lane("duet").unwrap()),
            vec![
                ("lead".to_string(), "gpt-x".to_string(), Some(Effort::High)),
                ("worker".to_string(), "deepseek-y".to_string(), None),
            ]
        );
        assert_eq!(
            set.lane_models(set.lane("solo").unwrap()),
            vec![("solo".to_string(), "m".to_string(), Some(Effort::Low))]
        );
        assert!(set.lane_models(set.lane("lost").unwrap()).is_empty());
    }

    #[test]
    fn scope_truth_table() {
        let tiers = vec!["medium".to_string()];
        let flags = vec!["x".to_string()];
        let lane = LaneView {
            name: "f1",
            kind: LaneKind::Feature,
            role: LaneRole::Fix,
            tiers: &tiers,
            providers: vec!["claude".to_string()],
            flags: &flags,
            account: Some("work"),
        };
        let scope = |f: &dyn Fn(&mut Scope)| {
            let mut s = Scope::default();
            f(&mut s);
            s
        };
        let empty = Scope::default();
        assert!(empty.is_empty());
        assert!(empty.matches_all(&lane), "empty scope matches every lane");
        assert!(!empty.matches_any(&lane), "empty scope matches nothing with any");

        // (scope, expected matches_all, expected matches_any)
        let cases: Vec<(Scope, bool, bool)> = vec![
            (scope(&|s| s.kinds = vec![LaneKind::Feature]), true, true),
            (scope(&|s| s.kinds = vec![LaneKind::Bug]), false, false),
            (scope(&|s| s.tiers = vec!["medium".into()]), true, true),
            (scope(&|s| s.tiers = vec!["high".into()]), false, false),
            (scope(&|s| s.providers = vec!["claude".into()]), true, true),
            (scope(&|s| s.flags = vec!["x".into()]), true, true),
            (scope(&|s| s.lanes = vec!["zz".into()]), false, false),
            (scope(&|s| s.lanes = vec!["f1".into()]), true, true),
            (scope(&|s| s.accounts = vec!["work".into()]), true, true),
            (scope(&|s| s.accounts = vec!["spare".into()]), false, false),
            // Mixed: one dimension hits, one misses.
            (scope(&|s| { s.kinds = vec![LaneKind::Feature]; s.roles = vec![LaneRole::Review]; }), false, true),
            (scope(&|s| { s.kinds = vec![LaneKind::Bug]; s.tiers = vec!["medium".into()]; }), false, true),
            (scope(&|s| { s.roles = vec![LaneRole::Review]; s.accounts = vec!["spare".into()]; }), false, false),
            (scope(&|s| { s.providers = vec!["claude".into()]; s.flags = vec!["x".into()]; }), true, true),
        ];
        for (i, (s, all, any)) in cases.iter().enumerate() {
            assert_eq!(s.matches_all(&lane), *all, "case {i} matches_all: {s:?}");
            assert_eq!(s.matches_any(&lane), *any, "case {i} matches_any: {s:?}");
        }
    }

    #[test]
    fn fingerprint_changes_when_one_source_changes() {
        let a = from_sources(dir(), &src(&[("repo.toml", REPO), ("providers.toml", FAKE_PROVIDERS)])).unwrap();
        let same = from_sources(dir(), &src(&[("repo.toml", REPO), ("providers.toml", FAKE_PROVIDERS)])).unwrap();
        let changed = from_sources(
            dir(),
            &src(&[
                ("repo.toml", REPO),
                ("providers.toml", FAKE_PROVIDERS),
                ("lanes.toml", "[[lane]]\nname = \"a\"\nrunner = { model = \"m\" }\n"),
            ]),
        )
        .unwrap();
        assert_eq!(a.fingerprint(), same.fingerprint());
        assert_ne!(a.fingerprint(), changed.fingerprint());
        assert_eq!(a.fingerprint().len(), 64);
    }

    #[test]
    fn small_helpers() {
        assert_eq!(line_of("a\nb\nc", "c"), 3);
        assert_eq!(line_of("a\nb", "zzz"), 1);
        assert_eq!(line_col("ab\ncd", 4), (2, 2));
    }

    /// A repo, one fake model and one pairing, enough for the roles model to validate.
    const ROLE_BASE: &[(&str, &str)] = &[("repo.toml", REPO), ("providers.toml", FAKE_PROVIDERS), ("pairings.toml", FAKE_PAIRINGS)];

    fn with(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m = src(ROLE_BASE);
        m.extend(src(extra));
        m
    }

    #[test]
    fn no_role_files_means_the_classic_pipeline() {
        let set = from_sources(dir(), &src(&[("repo.toml", REPO)])).unwrap();
        assert!(set.classic_default);
        let steps: Vec<&str> = set.pipeline.step.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(steps, ["fix", "review", "integrate"]);
        assert_eq!(set.pipeline.pipeline.as_ref().map(|h| h.name.as_str()), Some("classic"));
        assert_eq!(set.pipeline.pipeline.as_ref().map(|h| h.entry.clone()), Some(vec!["fix".to_string()]));
        assert_eq!(set.role("fix").map(|r| r.engine.as_str()), Some("builtin:fix"));
        assert_eq!(set.role("integrate").map(|r| r.engine.as_str()), Some("internal:train"));
        // Role files are not in the fingerprinted FILES list, so the classic set stays sourceless.
        assert!(!set.sources.contains_key("roles.toml"));
        assert!(set.agents.agent.is_empty() && set.sandboxes.sandbox.is_empty());
    }

    #[test]
    fn classic_status_map_matches_d27() {
        let set = from_sources(dir(), &src(&[("repo.toml", REPO)])).unwrap();
        let map = set.status_map();
        assert_eq!(map.position(UnitStatus::InQa), Some(("review".to_string(), StepState::Waiting)));
        assert_eq!(map.position(UnitStatus::Fixing), Some(("fix".to_string(), StepState::Running)));
        assert_eq!(map.position(UnitStatus::Queued), Some(("fix".to_string(), StepState::Waiting)));
        assert_eq!(map.position(UnitStatus::Integrated), Some(("complete".to_string(), StepState::Done)));
        assert_eq!(map.position(UnitStatus::Held), Some(("hold".to_string(), StepState::Held)));
        assert_eq!(map.position(UnitStatus::DriverError), Some(("fail".to_string(), StepState::Failed)));
        assert_eq!(map.position(UnitStatus::Dropped), Some(("drop".to_string(), StepState::Dropped)));
        assert_eq!(map.status_for("review", StepState::Running), Some(UnitStatus::Reviewing));
        assert_eq!(map.entries().len(), UnitStatus::ALL.len(), "every classic status is mapped");
        assert_eq!(set.unit_position(UnitStatus::Accepted), Some(("integrate".to_string(), StepState::Waiting)));
    }

    #[test]
    fn only_one_of_roles_and_pipeline_is_an_error() {
        let roles_only = from_sources(dir(), &src(&[("repo.toml", REPO), ("roles.toml", "")])).unwrap_err();
        assert_eq!(roles_only.len(), 1, "{roles_only:?}");
        assert_eq!(roles_only[0].file, "roles.toml");
        assert_eq!(roles_only[0].message, "roles.toml and pipeline.toml must be provided together");

        let pipeline_only = from_sources(dir(), &src(&[("repo.toml", REPO), ("pipeline.toml", "")])).unwrap_err();
        assert_eq!(pipeline_only.len(), 1, "{pipeline_only:?}");
        assert_eq!(pipeline_only[0].file, "pipeline.toml");
    }

    #[test]
    fn explicit_roles_and_pipeline_replace_the_classic_set() {
        let roles = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nengine = \"command\"\ncommand = [\"scan.sh\"]\n";
        let pipeline = "[pipeline]\nname = \"p\"\nentry = [\"scan\"]\n\n[[step]]\nname = \"scan\"\nrole = \"scan\"\nnext = { done = \"complete\", empty = \"complete\" }\n";
        let set = from_sources(dir(), &src(&[("repo.toml", REPO), ("roles.toml", roles), ("pipeline.toml", pipeline)]))
            .unwrap();
        assert!(!set.classic_default);
        assert!(set.role("fix").is_none());
        assert_eq!(set.pipeline.step.len(), 1);
        assert_eq!(set.sources.get("roles.toml").map(String::as_str), Some(roles));
    }

    #[test]
    fn lane_translation_uses_legacy_role_when_roles_is_absent() {
        let set = from_sources(dir(), &src(&[("repo.toml", REPO)])).unwrap();
        let review = Lane { name: "r".into(), role: LaneRole::Review, ..Lane::default() };
        let fix = Lane { name: "f".into(), role: LaneRole::Fix, ..Lane::default() };
        assert_eq!(set.lane_roles(&review), vec!["review".to_string()]);
        assert_eq!(set.lane_roles(&fix), vec!["fix".to_string()]);
        assert_eq!(set.lane_steps(&review), vec!["review".to_string()]);
        assert_eq!(set.lane_steps(&fix), vec!["fix".to_string()]);
    }

    #[test]
    fn explicit_lane_roles_override_the_legacy_role() {
        let set = from_sources(dir(), &src(&[("repo.toml", REPO)])).unwrap();
        let lane = Lane { name: "x".into(), role: LaneRole::Review, roles: Some(vec!["integrate".into()]), ..Lane::default() };
        assert_eq!(set.lane_roles(&lane), vec!["integrate".to_string()]);
        assert_eq!(set.lane_steps(&lane), vec!["integrate".to_string()]);
    }

    #[test]
    fn lane_steps_respects_a_step_pin() {
        let roles = "[[role]]\nname = \"w\"\nkind = \"work\"\n";
        let pipeline = "\
[pipeline]
name = \"p\"
entry = [\"a\", \"b\"]

[[step]]
name = \"a\"
role = \"w\"
lane = \"pinned\"
next = { pass = \"b\", fail = \"b\", escalate = \"b\", hold = \"b\" }

[[step]]
name = \"b\"
role = \"w\"
next = { pass = \"complete\", fail = \"complete\", escalate = \"complete\", hold = \"complete\" }
";
        let lanes = "[[lane]]\nname = \"pinned\"\nrunner = { model = \"m\" }\n";
        let set = from_sources(
            dir(),
            &with(&[("roles.toml", roles), ("pipeline.toml", pipeline), ("lanes.toml", lanes)]),
        )
        .unwrap();
        let other = Lane { name: "other".into(), ..Lane::default() };
        let pinned = Lane { name: "pinned".into(), ..Lane::default() };
        assert_eq!(set.lane_steps(&other), vec!["b".to_string()]);
        assert_eq!(set.lane_steps(&pinned), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn agent_view_expands_a_pairing_into_a_partner_subagent() {
        let set = from_sources(dir(), &with(&[])).unwrap();
        let agent = set.agent_view("pairing:p").expect("pairing resolves");
        assert_eq!(agent.name, "pairing:p");
        assert_eq!(agent.runner.model.as_deref(), Some("m"));
        assert_eq!(agent.runner.pairing, None);
        assert_eq!(agent.subagent.len(), 1);
        let partner = &agent.subagent[0];
        assert_eq!(partner.name, "partner");
        assert_eq!(partner.runner.model.as_deref(), Some("m"));
        assert_eq!(partner.mode, SubagentMode::Delegate);
        assert_eq!(partner.max_calls, 5);
        assert!(set.agent_view("pairing:missing").is_none());
    }

    #[test]
    fn agent_view_resolves_declared_and_lane_agents() {
        let agents = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\n";
        let lanes = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\", effort = \"low\" }\n";
        let set = from_sources(dir(), &with(&[("agents.toml", agents), ("lanes.toml", lanes)])).unwrap();
        assert_eq!(set.agent_view("lead").unwrap().runner.model.as_deref(), Some("m"));
        let lane_agent = set.agent_view("lane:f1").unwrap();
        assert_eq!(lane_agent.runner.effort, Some(Effort::Low));
        assert!(lane_agent.subagent.is_empty());
        assert!(set.agent_view("lane:nope").is_none());
        assert!(set.agent_view("nobody").is_none());
    }

    // D-117: an unknown key fails the strict load and is a warning for a lenient reader.
    #[test]
    fn unknown_keys_fail_strict_loads_and_warn_lenient_ones() {
        let lanes = "[[lane]]\nname = \"a\"\nrunner = { model = \"m\", future_knob = 1 }\nfuture_key = true\n";
        let files = src(&[("repo.toml", REPO), ("providers.toml", FAKE_PROVIDERS), ("lanes.toml", lanes)]);
        let errs = from_sources(dir(), &files).unwrap_err();
        assert!(errs[0].message.contains("unknown field"), "{errs:?}");
        let set = from_sources_with(dir(), &files, Strictness::Lenient).unwrap();
        assert_eq!(set.lanes.lane[0].name, "a");
        let w: Vec<&String> = set.warnings.iter().filter(|w| w.contains("ignored")).collect();
        assert_eq!(w.len(), 2, "{:?}", set.warnings);
        assert!(w.iter().any(|w| w.starts_with("lanes.toml:3: unknown field `future_knob`")), "{w:?}");
        assert!(w.iter().any(|w| w.starts_with("lanes.toml:4: unknown field `future_key`")), "{w:?}");
    }

    // D-117: a file that needs a newer binary is refused, strict or lenient, with one clear line.
    // A rule violation (here a lane on a model no provider serves) fails a strict load and is a
    // warning for a lenient reader, which still gets the whole set to show.
    #[test]
    fn rule_violations_fail_strict_loads_and_warn_lenient_ones() {
        let lanes = "[[lane]]\nname = \"a\"\nrunner = { model = \"no-such-model\" }\n";
        let files = src(&[("repo.toml", REPO), ("providers.toml", FAKE_PROVIDERS), ("lanes.toml", lanes)]);
        let errs = from_sources(dir(), &files).unwrap_err();
        assert!(!errs.is_empty());
        let set = from_sources_with(dir(), &files, Strictness::Lenient).unwrap();
        assert_eq!(set.lanes.lane[0].name, "a");
        let first = errs[0].to_string();
        assert!(set.warnings.iter().any(|w| w.starts_with(&first) && w.contains("lenient")), "{:?}", set.warnings);
    }

    #[test]
    fn a_newer_min_version_refuses_the_set_in_every_mode() {
        let repo = format!("kads_min_version = \"99.0.0\"\n{REPO}");
        for mode in [Strictness::Strict, Strictness::Lenient] {
            let errs = from_sources_with(dir(), &src(&[("repo.toml", &repo)]), mode).unwrap_err();
            assert_eq!(errs.len(), 1, "{errs:?}");
            assert!(errs[0].to_string().starts_with("repo.toml:1:1: this file needs kads 99.0.0 or newer"), "{}", errs[0]);
        }
        let ok = format!("kads_min_version = \"{KADS_VERSION}\"\n{REPO}");
        from_sources(dir(), &src(&[("repo.toml", &ok)])).unwrap();
    }

}
