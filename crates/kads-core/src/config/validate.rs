//! Cross-file checks run after every file parses. Every problem is collected, not just the
//! first, and each error points at a line of its own file. Warnings are returned on success
//! and never fail the load.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, Utc};
use regex::Regex;

use super::lanes::SUBAGENT_WRITE_TOOLS;
use super::pipeline::{Step, StatusMap, PSEUDO_STEPS};
use super::providers::{is_loopback_host, parse_clef_url, CLEF_URL_DEFAULT};
use super::policy::{
    ci_argv_refusal, ci_destination_allowed, ci_fill, placeholders_in, CI_PLACEHOLDERS, NOTIFY_CATEGORIES, PACE_KINDS, RANK_TERMS,
    SWEEP_MODE_ADVISORY, SWEEP_MODE_ENFORCE, QUEUE_MODE_SINGLE, QUEUE_MODE_SPLIT,
};
use super::roles::{RoleKind, Select};
use super::quotas::Probe;
use super::{ConfigError, ConfigSet, FailoverEdge, Lane, Provider, Runner, Scope};
use crate::expr::{Expr, KNOWN_ROOTS};
use crate::jsonschema;
use crate::model::{Effort, LaneKind, UnitKind, WindowKind};
use crate::prompt::PromptContext;
use crate::timeutil::{parse_days, parse_duration, parse_hhmm, parse_zone, TimeWindow};

const REPO: &str = "repo.toml";
const LANES: &str = "lanes.toml";
const PROVIDERS: &str = "providers.toml";
const ACCOUNTS: &str = "accounts.toml";
const QUOTAS: &str = "quotas.toml";
const PAIRINGS: &str = "pairings.toml";
const TIERS: &str = "tiers.toml";
const POLICY: &str = "policy.toml";
const STAGES: &str = "stages.toml";
const SCHEDULE: &str = "schedule.toml";
const AGENTS: &str = "agents.toml";
const ROLES: &str = "roles.toml";
const PIPELINE: &str = "pipeline.toml";
const SANDBOXES: &str = "sandboxes.toml";

const BACKENDS: &[&str] = &["bwrap", "landlock", "haiku-exec", "none"];
const WORKTREE_MODES: &[&str] = &["fresh", "reuse", "detached", "none"];
const WORKTREE_FROM: &[&str] = &["unit-base", "integration-tip", "fix-base"];
const NET_MODES: &[&str] = &["deny", "loopback", "allow"];
const TRIGGER_PREFIXES: &[&str] = &["schedule:", "event:", "git:"];

const ADAPTERS: &[&str] = &["claude", "opencode", "codex", "fake", "command", "clef", "vibe"];
const PROBE_KINDS: &[&str] = &["command", "file", "session_log", "json-file"];
const STAGE_KINDS: &[&str] = &["finder", "triage", "classifier", "check", "metric", "notifier", "other"];
const ON_FAIL: &[&str] = &["log", "hold", "notify"];
const EFFECTS: &[&str] = &["block", "prefer"];
const JOB_TASKS: &[&str] =
    &["dispatch", "review", "quota-probe", "train", "train-watch", "autopilot", "digest", "ci", "backup", "doctor", "import-new", "sweep", "patrol", "clef-pass", "prevention", "worktree-gc"];
/// Terminal rungs that a ladder may name besides a tier.
const LADDER_TERMINALS: &[&str] = &["human", "defer"];

/// Terminal `next` and `else` targets besides a step. `hold` also takes `:<reason>`.
const TERMINALS: &[&str] = &["complete", "drop", "fail", "hold"];

/// `join` values a step may name (DESIGN-ROLES §4.4).
const JOINS: &[&str] = &["", "all-children"];

/// `next` keys the router reads that are not outcomes of the role: `exhausted` (the step's
/// `max_rounds` is exceeded), `diagnose` (the issue ledger's implementation checkpoint is reached,
/// D-44), `children-done` (a joining parent's children have settled) and `*` (every outcome without
/// its own key). Any step may declare them whether or not its role does.
const RESERVED_NEXT_KEYS: &[&str] = &["exhausted", "diagnose", "children-done", "*"];

/// Built-in engines a role may name, besides `internal:<name>` (DESIGN-ROLES §3).
const ENGINES: &[&str] = &["generic", "builtin:fix", "builtin:review", "builtin:diagnose", "command"];

/// Checks a role may name in `checks` (DESIGN-ROLES §3). Any other name is an error.
const KNOWN_CHECKS: &[&str] = &["internal:submit_check", "internal:negctl"];

/// Internal engines a `check` role may run (`engine = "internal:<name>"`, DESIGN-ROLES §5.6).
const CHECK_ENGINES: &[&str] = &["submit_check", "negctl", "score"];

/// Needles that find `key = "value"` in a file, in the spellings a writer might use.
/// Seconds a delegate call must leave before its OpenCode driver's quiet watchdog (D-124).
const DELEGATE_QUIET_MARGIN_S: u64 = 180;
/// Adapters a Claude driver's delegate may run on (D-150): session adapters that edit a worktree.
/// `fake` is the scripted test adapter.
const DELEGATE_ADAPTERS: &[&str] = &["opencode", "vibe", "codex", "fake"];

/// A strength as written in the config: no trailing `.0`.
fn fmt_score(s: f64) -> String {
    if s.fract() == 0.0 {
        format!("{s:.0}")
    } else {
        format!("{s}")
    }
}

/// D-154: the largest start gap a config may set (the dispatch world reads an hour of starts).
pub const MAX_START_GAP_S: u64 = 3600;

fn kv(key: &str, value: &str) -> Vec<String> {
    vec![format!("{key} = \"{value}\""), format!("{key}=\"{value}\""), format!("\"{value}\"")]
}

fn quoted(value: &str) -> Vec<String> {
    vec![format!("\"{value}\"")]
}

fn lit(text: &str) -> Vec<String> {
    vec![text.to_string()]
}

/// Line (1-based) of the `nth` (0-based) line that contains the first needle found in `text`,
/// or 1 when no needle is found. Tries the needles in order, so put the most specific first.
fn locate(text: &str, needles: &[String], nth: usize) -> usize {
    for needle in needles {
        if let Some((i, _)) = text.lines().enumerate().filter(|(_, l)| l.contains(needle.as_str())).nth(nth) {
            return i + 1;
        }
    }
    1
}

/// Whether `s` is a valid account name: `^[a-z0-9][a-z0-9_-]{0,31}$`.
fn valid_account_name(s: &str) -> bool {
    let mut chars = s.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    (1..=32).contains(&s.len())
        && first_ok
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// A schedule spec from a stage: `manual`, `on:<event>`, `every <duration>` or `at HH:MM`.
fn check_schedule_spec(spec: &str) -> Result<(), String> {
    if spec == "manual" {
        return Ok(());
    }
    if let Some(event) = spec.strip_prefix("on:") {
        return if event.trim().is_empty() { Err("'on:' needs an event name".into()) } else { Ok(()) };
    }
    if let Some(d) = spec.strip_prefix("every ") {
        return parse_duration(d).map(|_| ());
    }
    if let Some(t) = spec.strip_prefix("at ") {
        return parse_hhmm(t).map(|_| ());
    }
    Err(format!("'{spec}' is not manual, on:<event>, every <duration> or at HH:MM"))
}

/// Whether `target` can be reached from `start` by following failover edges.
fn reaches(edges: &[FailoverEdge], start: &str, target: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        if node == target {
            return true;
        }
        if !seen.insert(node) {
            continue;
        }
        stack.extend(edges.iter().filter(|e| e.from == node).map(|e| e.to.as_str()));
    }
    false
}

/// Whether a step is a loop bound: it names `max_rounds` or a session budget.
fn bounded(step: &Step) -> bool {
    step.max_rounds.is_some() || step.budget.sessions.is_some()
}

/// The step names a step may move to: every `next` target and `else`, when set. Terminals and
/// names that are not steps are included; callers filter them.
fn step_edges(step: &Step) -> Vec<&str> {
    let else_edge = (!step.r#else.is_empty()).then_some(step.r#else.as_str());
    step.next.values().map(String::as_str).chain(else_edge).collect()
}

/// Depth-first search for cycles among the `free` steps (the ones with no loop bound). Each back
/// edge yields one cycle, so every cycle with no bounded step is reported at least once.
fn free_cycles<'a>(
    node: &'a str,
    by_name: &BTreeMap<&'a str, &'a Step>,
    free: &BTreeSet<&'a str>,
    path: &mut Vec<&'a str>,
    done: &mut BTreeSet<&'a str>,
    out: &mut Vec<Vec<&'a str>>,
) {
    if let Some(i) = path.iter().position(|p| *p == node) {
        out.push(path[i..].to_vec());
        return;
    }
    if done.contains(node) {
        return;
    }
    path.push(node);
    if let Some(&step) = by_name.get(node) {
        for target in step_edges(step) {
            if free.contains(target) {
                free_cycles(target, by_name, free, path, done, out);
            }
        }
    }
    path.pop();
    done.insert(node);
}

/// The model ids a runner resolves to: its own model, or the lead and worker profile models of
/// its pairing. Unknown names are skipped (they are reported by the runner check).
pub fn runner_models(set: &ConfigSet, runner: &Runner) -> Vec<String> {
    let mut out: Vec<String> = runner.model.iter().cloned().collect();
    if let Some(p) = runner.pairing.as_deref().and_then(|p| set.pairing(p)) {
        for profile in [&p.lead, &p.worker] {
            if let Some(pr) = set.profile(profile) {
                out.push(pr.model.clone());
            }
        }
    }
    out
}

pub fn validate(set: &ConfigSet) -> Result<Vec<String>, Vec<ConfigError>> {
    let mut c = Checker { set, errs: Vec::new(), warnings: Vec::new() };
    c.repo();
    c.build_pool();
    c.worktree_gc();
    c.btrfs_floors();
    c.network_probe();
    c.providers();
    c.accounts();
    c.quotas();
    c.pairings();
    c.tiers();
    c.lanes();
    c.solo_lanes();
    c.stages();
    c.policy();
    c.pace();
    c.sweep_gate();
    c.sessions();
    c.admission();
    c.intake_keys();
    c.ranking();
    c.notices();
    c.ci();
    c.schedule();
    c.pause_windows();
    c.agents();
    c.roles();
    c.pipeline();
    c.sandboxes();
    c.cross_warnings();
    c.strength_and_family_warnings();
    c.sandbox_warnings();
    c.flows();
    // The embedded classic (DESIGN-ROLES D-26) is not checked here: a unit test runs the same
    // checks on it, so a load of the default set does not repeat them.
    if !set.classic_default {
        c.check_role_pipeline();
    }
    if c.errs.is_empty() {
        Ok(c.warnings)
    } else {
        Err(c.errs)
    }
}

struct Checker<'a> {
    set: &'a ConfigSet,
    errs: Vec<ConfigError>,
    warnings: Vec<String>,
}

impl Checker<'_> {
    fn text(&self, file: &str) -> &str {
        self.set.sources.get(file).map_or("", String::as_str)
    }

    fn err(&mut self, file: &str, needles: &[String], msg: impl Into<String>) {
        let line = locate(self.text(file), needles, 0);
        self.errs.push(ConfigError { file: file.to_string(), line, col: 1, message: msg.into() });
    }

    fn warn(&mut self, msg: impl Into<String>) {
        self.warnings.push(msg.into());
    }

    /// Report every repeat of a name at the repeat's own line.
    fn unique<'n>(&mut self, file: &str, what: &str, key: &str, names: impl Iterator<Item = &'n str>) {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for name in names {
            let count = counts.entry(name).or_insert(0);
            *count += 1;
            if *count > 1 {
                let line = locate(self.text(file), &kv(key, name), *count - 1);
                self.errs.push(ConfigError {
                    file: file.to_string(),
                    line,
                    col: 1,
                    message: format!("duplicate {what} '{name}'"),
                });
            }
        }
    }

    /// A policy or lane expression: it must parse, and every name it reads must start with a
    /// known root (the text before the first dot).
    fn check_expr(&mut self, file: &str, needles: &[String], what: &str, src: &str) {
        match Expr::parse(src) {
            Err(e) => self.err(file, needles, format!("{what}: {e}")),
            Ok(expr) => {
                let names: BTreeSet<String> = expr.names().into_iter().collect();
                for name in names {
                    let root = name.split('.').next().unwrap_or("");
                    if !KNOWN_ROOTS.contains(&root) {
                        self.err(
                            file,
                            needles,
                            format!("{what}: unknown root '{root}' in '{name}' (known roots: {})", KNOWN_ROOTS.join(", ")),
                        );
                    }
                }
            }
        }
    }

    fn repo(&mut self) {
        let set = self.set;
        let r = &set.repo.repo;
        if r.name.trim().is_empty() {
            self.err(REPO, &lit("[repo]"), "repo.name must not be empty");
        }
        if r.path.trim().is_empty() {
            self.err(REPO, &lit("[repo]"), "repo.path must not be empty");
        }
        for g in &set.repo.gate {
            if let Err(e) = Regex::new(&g.row_regex) {
                let needles = [kv("row_regex", &g.row_regex), kv("name", &g.name)].concat();
                self.err(REPO, &needles, format!("gate '{}': row_regex does not compile: {e}", g.name));
            }
        }
        self.repair_sandbox();
        self.handoff_configure();
        self.after_promote();
    }

    /// `[train] after_promote` (D-166): when set, a non-empty argv whose program is not blank and
    /// whose placeholders are all known; `after_promote_timeout` a duration above zero.
    fn after_promote(&mut self) {
        let set = self.set;
        let t = &set.repo.train;
        if let Some(argv) = &t.after_promote {
            let needles = lit("after_promote");
            if argv.is_empty() {
                self.err(REPO, &needles, "[train] after_promote must not be an empty list (leave it out to run nothing)");
            } else if argv[0].trim().is_empty() {
                self.err(REPO, &needles, "[train] after_promote: the first entry (the program) must not be empty");
            }
            for arg in argv {
                for name in super::repo::placeholders(arg) {
                    if !super::repo::AFTER_PROMOTE_PLACEHOLDERS.contains(&name.as_str()) {
                        let known: Vec<String> = super::repo::AFTER_PROMOTE_PLACEHOLDERS.iter().map(|p| format!("{{{p}}}")).collect();
                        self.err(
                            REPO,
                            &needles,
                            format!("[train] after_promote: unknown placeholder '{{{name}}}' in '{arg}' (known: {})", known.join(", ")),
                        );
                    }
                }
            }
        }
        let needles = kv("after_promote_timeout", &t.after_promote_timeout);
        match parse_duration(&t.after_promote_timeout) {
            Err(e) => self.err(REPO, &needles, format!("[train] after_promote_timeout: {e}")),
            Ok(d) if d <= chrono::Duration::zero() => {
                self.err(REPO, &needles, "[train] after_promote_timeout must be above zero")
            }
            Ok(_) => {}
        }
    }

    /// `[train.handoff]` configure options: `configure_file` or inline `configure_args`, not both. An
    /// inline entry is one `-D...` option, as the file's `-D` lines are (`kads-train` `handoff`).
    fn handoff_configure(&mut self) {
        let set = self.set;
        let h = &set.repo.train.handoff;
        let needles = ["[train.handoff]".to_string()];
        if !h.configure_file.trim().is_empty() && !h.configure_args.is_empty() {
            let msg = "[train.handoff]: set configure_file or configure_args, not both";
            self.err(REPO, &needles, msg);
        }
        for arg in &h.configure_args {
            if !arg.trim().starts_with("-D") {
                let msg = format!("[train.handoff].configure_args entry '{arg}' must be a -D option");
                self.err(REPO, &needles, msg);
            }
        }
    }

    /// `[repair]` (D-58): `enabled = true` needs a sandbox profile, because the checks run model-
    /// written source. A named profile must exist, be a bwrap profile and write the worktree, so the
    /// build directory inside the repair worktree is writable.
    fn repair_sandbox(&mut self) {
        let set = self.set;
        let repair = &set.repo.repair;
        let needles = ["[repair]".to_string()];
        // stream/train: the step a repair is reviewed at must exist.
        if !repair.review_step.trim().is_empty() && set.step(&repair.review_step).is_none() {
            self.err(REPO, &kv("review_step", &repair.review_step), format!("[repair] review_step: no step named '{}' in pipeline.toml", repair.review_step));
        }
        if repair.sandbox.trim().is_empty() {
            if repair.enabled {
                let msg = "[repair] enabled = true needs sandbox = \"<profile>\": repair checks run model-written source and must be jailed";
                self.err(REPO, &needles, msg);
            }
            return;
        }
        let Some(profile) = set.sandboxes.sandbox.iter().find(|s| s.name == repair.sandbox) else {
            let msg = format!("[repair] sandbox '{}' is not a profile in sandboxes.toml", repair.sandbox);
            self.err(REPO, &kv("sandbox", &repair.sandbox), msg);
            return;
        };
        let who = format!("[repair] sandbox '{}'", profile.name);
        if profile.backend != "bwrap" {
            let msg = format!("{who}: backend must be bwrap (the repair checks are wrapped by bubblewrap)");
            self.err(REPO, &kv("sandbox", &repair.sandbox), msg);
        }
        if profile.worktree.readonly || !profile.fs.write.iter().any(|e| e.trim() == "{worktree}") {
            let msg = format!("{who}: must write {{worktree}} (the repair worktree holds the build directory)");
            self.err(REPO, &kv("sandbox", &repair.sandbox), msg);
        }
    }

    fn providers(&mut self) {
        let set = self.set;
        let f = &set.providers;
        self.unique(PROVIDERS, "provider name", "name", f.provider.iter().map(|p| p.name.as_str()));
        self.unique(PROVIDERS, "model id", "id", f.model.iter().map(|m| m.id.as_str()));
        for p in &f.provider {
            let n = kv("name", &p.name);
            if p.stall_rest_after > 1 && p.stall_window_s == 0 {
                self.err(
                    PROVIDERS,
                    &n,
                    format!("provider '{}': stall_window_s must be at least 1 when stall_rest_after is above 1", p.name),
                );
            }
            if p.start_gap_s.is_some_and(|g| g > MAX_START_GAP_S) {
                self.err(PROVIDERS, &n, format!("provider '{}': start_gap_s is above {MAX_START_GAP_S} s", p.name));
            }
            if !ADAPTERS.contains(&p.adapter.as_str()) {
                self.err(
                    PROVIDERS,
                    &n,
                    format!("provider '{}': adapter '{}' is not one of {}", p.name, p.adapter, ADAPTERS.join(", ")),
                );
            }
            if p.adapter == "command" && p.command.is_empty() {
                self.err(PROVIDERS, &n, format!("provider '{}': adapter command needs a non-empty command", p.name));
            }
            if p.adapter == "clef" {
                if !p.command.is_empty() {
                    self.err(PROVIDERS, &n, format!("provider '{}': adapter clef takes no command (its url is the endpoint)", p.name));
                }
                let endpoint = parse_clef_url(p.url.as_deref().unwrap_or(CLEF_URL_DEFAULT));
                if let Err(e) = &endpoint {
                    self.err(PROVIDERS, &n, format!("provider '{}': {e}", p.name));
                }
                let loopback = match &endpoint {
                    Ok(ep) => is_loopback_host(&ep.host),
                    Err(_) => true,
                };
                if !loopback && p.allow_remote != Some(true) {
                    self.err(PROVIDERS, &n, format!("provider '{}': the clef url is not loopback; set allow_remote = true to allow it", p.name));
                }
                if p.retries == Some(0) {
                    self.err(PROVIDERS, &n, format!("provider '{}': retries must be at least 1", p.name));
                }
                if p.retry_backoff_s.is_some_and(|b| !b.is_finite() || b < 0.0) {
                    self.err(PROVIDERS, &n, format!("provider '{}': retry_backoff_s must be a finite number, 0 or more", p.name));
                }
                if p.timeout_s == Some(0) {
                    self.err(PROVIDERS, &n, format!("provider '{}': timeout_s must be at least 1", p.name));
                }
            } else if p.has_clef_keys() {
                self.err(
                    PROVIDERS,
                    &n,
                    format!("provider '{}': url, retries, retry_backoff_s, timeout_s, check_model and allow_remote apply only to adapter clef", p.name),
                );
            }
            if let Some(acc) = &p.default_account {
                if set.account(acc).is_none() {
                    self.err(
                        PROVIDERS,
                        &n,
                        format!("provider '{}': default_account '{acc}' is not defined in accounts.toml", p.name),
                    );
                }
            }
            if let Some(name) = &p.sandbox {
                match set.sandbox(name) {
                    None => self.err(
                        PROVIDERS,
                        &n,
                        format!("provider '{}': sandbox '{name}' is not defined in sandboxes.toml", p.name),
                    ),
                    Some(sb) if sb.backend != "bwrap" => self.err(
                        PROVIDERS,
                        &n,
                        format!(
                            "provider '{}': sandbox '{name}' has backend '{}'; a provider sandbox needs backend bwrap",
                            p.name, sb.backend
                        ),
                    ),
                    Some(_) => {}
                }
            }
        }
        for m in &f.model {
            let n = [kv("id", &m.id), kv("provider", &m.provider)].concat();
            if set.provider(&m.provider).is_none() {
                self.err(PROVIDERS, &n, format!("model '{}': provider '{}' is not defined", m.id, m.provider));
            }
            for b in &m.block {
                if let Err(e) = TimeWindow::parse(&b.days, &b.from, &b.to, &b.tz) {
                    self.err(PROVIDERS, &n, format!("model '{}': block window: {e}", m.id));
                }
            }
            for kind in m.slots_by_kind.keys() {
                if let Err(e) = UnitKind::from_str(kind) {
                    self.err(PROVIDERS, &n, format!("model '{}': slots_by_kind: {e}", m.id));
                }
            }
            for effort in m.strength_by_effort.keys() {
                if let Err(e) = Effort::from_str(effort) {
                    self.err(PROVIDERS, &n, format!("model '{}': strength_by_effort: {e}", m.id));
                }
            }
            for effort in m.coding_index_by_effort.keys() {
                if let Err(e) = Effort::from_str(effort) {
                    self.err(PROVIDERS, &n, format!("model '{}': coding_index_by_effort: {e}", m.id));
                }
            }
            if m.coding_index_by_effort.values().any(|s| !s.is_finite() || *s < 0.0 || *s > 100.0) {
                self.err(PROVIDERS, &n, format!("model '{}': coding_index_by_effort must be a number from 0 to 100", m.id));
            }
            let scores = m.strength.iter().chain(m.strength_by_effort.values());
            if scores.into_iter().any(|s| !s.is_finite() || *s < 0.0) {
                self.err(PROVIDERS, &n, format!("model '{}': strength must be a number of 0 or more", m.id));
            }
        }
    }

    fn accounts(&mut self) {
        let set = self.set;
        let f = &set.accounts;
        self.unique(ACCOUNTS, "account name", "name", f.account.iter().map(|a| a.name.as_str()));
        for a in &f.account {
            let n = kv("name", &a.name);
            let who = format!("account '{}'", a.name);
            if !valid_account_name(&a.name) {
                self.err(
                    ACCOUNTS,
                    &n,
                    format!("{who}: name must be 1-32 characters of a-z, 0-9, '_' or '-', starting with a-z or 0-9"),
                );
            }
            if set.provider(&a.provider).is_none() {
                self.err(ACCOUNTS, &n, format!("{who}: provider '{}' is not defined", a.provider));
            }
            if !(0.0..=100.0).contains(&a.brake_five_hour_pct) {
                self.err(ACCOUNTS, &n, format!("{who}: brake_five_hour_pct must be within 0..=100"));
            }
            for p in &a.period {
                let start = DateTime::parse_from_rfc3339(&p.start);
                let end = DateTime::parse_from_rfc3339(&p.end);
                if let Err(e) = &start {
                    self.err(ACCOUNTS, &kv("start", &p.start), format!("{who}: period start is not RFC 3339: {e}"));
                }
                if let Err(e) = &end {
                    self.err(ACCOUNTS, &kv("end", &p.end), format!("{who}: period end is not RFC 3339: {e}"));
                }
                if let (Ok(s), Ok(e)) = (start, end) {
                    if s >= e {
                        self.err(ACCOUNTS, &kv("start", &p.start), format!("{who}: period start must be before end"));
                    }
                }
            }
            for b in &a.protect {
                match TimeWindow::parse(&b.days, &b.from, &b.to, &b.tz) {
                    Err(e) => self.err(ACCOUNTS, &n, format!("{who}: protect window: {e}")),
                    Ok(w) if w.from == w.to => {
                        self.err(ACCOUNTS, &n, format!("{who}: protect window {}-{} is empty (from equals to)", b.from, b.to))
                    }
                    Ok(_) => {}
                }
            }
            if let Some(r) = &a.weekly_reserve {
                if !(r.per_protected_hour_pct.is_finite() && (0.0..=100.0).contains(&r.per_protected_hour_pct)) {
                    self.err(ACCOUNTS, &n, format!("{who}: weekly_reserve.per_protected_hour_pct must be within 0..=100"));
                }
                if !(r.margin_pct.is_finite() && (0.0..=100.0).contains(&r.margin_pct)) {
                    self.err(ACCOUNTS, &n, format!("{who}: weekly_reserve.margin_pct must be within 0..=100"));
                }
                if r.enabled && a.protect.is_empty() {
                    self.err(
                        ACCOUNTS,
                        &n,
                        format!("{who}: weekly_reserve needs at least one [[account.protect]] window (its hours are the reserve)"),
                    );
                }
            }
        }
        for e in &f.failover {
            let n = [kv("from", &e.from), kv("to", &e.to)].concat();
            let from = set.account(&e.from);
            let to = set.account(&e.to);
            if from.is_none() {
                self.err(ACCOUNTS, &n, format!("failover {} -> {}: '{}' is not defined", e.from, e.to, e.from));
            }
            if to.is_none() {
                self.err(ACCOUNTS, &n, format!("failover {} -> {}: '{}' is not defined", e.from, e.to, e.to));
            }
            if e.from == e.to {
                self.err(ACCOUNTS, &n, format!("failover {} -> {}: from and to must differ", e.from, e.to));
            }
            if let (Some(a), Some(b)) = (from, to) {
                if a.provider != b.provider {
                    self.err(
                        ACCOUNTS,
                        &n,
                        format!(
                            "failover {} -> {}: accounts are on different providers ('{}' and '{}')",
                            e.from, e.to, a.provider, b.provider
                        ),
                    );
                }
            }
        }
        for b in &f.budget {
            let n = kv("account", &b.account);
            if set.account(&b.account).is_none() {
                self.err(ACCOUNTS, &n, format!("budget: account '{}' is not defined", b.account));
            }
            if !(b.usd.is_finite() && b.usd > 0.0) {
                self.err(ACCOUNTS, &n, format!("budget {}: usd must be a positive number", b.account));
            }
            if b.since_utc().is_none() {
                self.err(ACCOUNTS, &n, format!("budget {}: since '{}' is not RFC 3339 or YYYY-MM-DD", b.account, b.since));
            }
            if b.price_input < 0.0 || b.price_output < 0.0 || !(0.0..=100.0).contains(&b.warn_pct) {
                self.err(ACCOUNTS, &n, format!("budget {}: prices must be >= 0 and warn_pct in 0..=100", b.account));
            }
        }
        for e in &f.failover {
            if e.from != e.to && reaches(&f.failover, &e.to, &e.from) {
                let n = [kv("from", &e.from), kv("to", &e.to)].concat();
                self.err(ACCOUNTS, &n, format!("failover {} -> {} closes a cycle", e.from, e.to));
            }
        }
    }

    /// The keys of a `json-file` probe (D-56): a path, an account, a window the sample is for, and
    /// exactly one of `used_pointer` or `remaining_pointer`. Each pointer is empty or a JSON pointer
    /// (starts with `/`).
    fn json_file_probe(&mut self, p: &Probe, n: &[String], who: &str) {
        if p.path.trim().is_empty() {
            self.err(QUOTAS, n, format!("{who}: kind json-file needs a non-empty path"));
        }
        if p.account.is_none() {
            self.err(QUOTAS, n, format!("{who}: kind json-file needs an account"));
        }
        if WindowKind::from_str(&p.window).is_err() {
            self.err(
                QUOTAS,
                &kv("window", &p.window),
                format!("{who}: window '{}' is not one of five_hour, seven_day, rolling, weekly, monthly", p.window),
            );
        }
        match (p.used_pointer.is_empty(), p.remaining_pointer.is_empty()) {
            (true, true) => self.err(QUOTAS, n, format!("{who}: kind json-file needs used_pointer or remaining_pointer")),
            (false, false) => {
                self.err(QUOTAS, n, format!("{who}: set used_pointer or remaining_pointer, not both"))
            }
            _ => {}
        }
        for (key, pointer) in [
            ("used_pointer", &p.used_pointer),
            ("remaining_pointer", &p.remaining_pointer),
            ("resets_at_pointer", &p.resets_at_pointer),
        ] {
            if !pointer.is_empty() && !pointer.starts_with('/') {
                self.err(QUOTAS, &kv(key, pointer), format!("{who}: {key} must be a JSON pointer starting with '/'"));
            }
        }
    }

    fn quotas(&mut self) {
        let set = self.set;
        let f = &set.quotas;
        self.unique(QUOTAS, "probe name", "name", f.probe.iter().map(|p| p.name.as_str()));
        for p in &f.probe {
            let n = kv("name", &p.name);
            let who = format!("probe '{}'", p.name);
            if !PROBE_KINDS.contains(&p.kind.as_str()) {
                self.err(QUOTAS, &n, format!("{who}: kind '{}' is not one of {}", p.kind, PROBE_KINDS.join(", ")));
            }
            if p.kind == "command" && p.command.is_empty() {
                self.err(QUOTAS, &n, format!("{who}: kind command needs a non-empty command"));
            }
            if p.kind == "file" && p.path.trim().is_empty() {
                self.err(QUOTAS, &n, format!("{who}: kind file needs a non-empty path"));
            }
            if p.kind == "json-file" {
                self.json_file_probe(p, &n, &who);
            } else if !(p.window.is_empty()
                && p.used_pointer.is_empty()
                && p.remaining_pointer.is_empty()
                && p.resets_at_pointer.is_empty())
            {
                self.err(
                    QUOTAS,
                    &n,
                    format!("{who}: window and the *_pointer keys are for kind json-file only"),
                );
            }
            if let Err(e) = parse_duration(&p.every) {
                self.err(QUOTAS, &kv("every", &p.every), format!("{who}: every: {e}"));
            }
            if let Some(acc) = &p.account {
                if set.account(acc).is_none() {
                    self.err(QUOTAS, &n, format!("{who}: account '{acc}' is not defined in accounts.toml"));
                }
            }
        }
        for w in &f.window {
            let n = kv("account", &w.account);
            let who = format!("window for account '{}'", w.account);
            if set.account(&w.account).is_none() {
                self.err(QUOTAS, &n, format!("{who}: account is not defined in accounts.toml"));
            }
            if !w.probe.is_empty() && !f.probe.iter().any(|p| p.name == w.probe) {
                self.err(QUOTAS, &kv("probe", &w.probe), format!("{who}: probe '{}' is not defined", w.probe));
            }
            for (key, v) in [("brake_pct", w.brake_pct), ("limit_pct", w.limit_pct)] {
                if v.is_some_and(|v| !(0.0..=100.0).contains(&v)) {
                    self.err(QUOTAS, &n, format!("{who}: {key} must be within 0..=100"));
                }
            }
        }
        let margin = f.defaults.model_limit_margin_pct;
        if !margin.is_finite() || !(0.0..=100.0).contains(&margin) {
            self.err(QUOTAS, &lit("model_limit_margin_pct"), "[defaults] model_limit_margin_pct must be within 0..=100".to_string());
        }
    }

    fn pairings(&mut self) {
        let set = self.set;
        let f = &set.pairings;
        for (name, p) in &f.profile {
            let needles = [lit(&format!("[profile.{name}]")), kv("model", &p.model)].concat();
            if set.model(&p.model).is_none() {
                self.err(
                    PAIRINGS,
                    &needles,
                    format!("profile '{name}': model '{}' is not defined in providers.toml", p.model),
                );
            }
        }
        for (name, p) in &f.pairing {
            let needles = [lit(&format!("[pairing.{name}]")), kv("lead", &p.lead), kv("worker", &p.worker)].concat();
            if set.profile(&p.lead).is_none() {
                self.err(PAIRINGS, &needles, format!("pairing '{name}': lead profile '{}' is not defined", p.lead));
            }
            if set.profile(&p.worker).is_none() {
                self.err(PAIRINGS, &needles, format!("pairing '{name}': worker profile '{}' is not defined", p.worker));
            }
            // D-65: a pairing's duet renders its duet_prompts with every `duet` key set, as an agent's do
            // (D-61). Checked here, not in prompt_templates, so the classic default set is checked too.
            self.prompt_files(PAIRINGS, &format!("pairing '{name}' duet_prompts"), &p.duet_prompts.paths());
            let mut ctx = PromptContext::sample(set, "", None, "");
            ctx.duet = crate::prompt::duet_sample();
            for (key, path) in p.duet_prompts.entries() {
                let Ok(text) = std::fs::read_to_string(set.dir.join(path)) else {
                    continue;
                };
                if let Err(msg) = crate::prompt::render_one(path, &text, &ctx, Some(&set.dir)) {
                    let who = format!("pairing '{name}' duet_prompts.{key}");
                    self.err(PAIRINGS, &quoted(path), format!("template error in {who}: {msg}"));
                }
            }
        }
    }

    fn tiers(&mut self) {
        let set = self.set;
        let f = &set.tiers;
        self.unique(TIERS, "tier name", "name", f.tier.iter().map(|t| t.name.as_str()));
        let rungs = [("feature", &f.ladder.feature), ("bug", &f.ladder.bug), ("doctor", &f.ladder.doctor)];
        for (kind, entries) in rungs {
            for entry in entries {
                if !LADDER_TERMINALS.contains(&entry.as_str()) && set.tier(entry).is_none() {
                    let needles = [quoted(entry), lit("[ladder]")].concat();
                    self.err(TIERS, &needles, format!("ladder {kind}: '{entry}' is not a tier, 'human' or 'defer'"));
                }
            }
        }
        for t in &f.tier {
            let n = kv("name", &t.name);
            for lane in &t.lanes {
                if set.lane(lane).is_none() {
                    let needles = [quoted(lane), n.clone()].concat();
                    self.err(TIERS, &needles, format!("tier '{}': lane '{lane}' is not defined in lanes.toml", t.name));
                }
            }
            if t.below.is_some_and(|b| b <= 0.0) {
                self.err(TIERS, &n, format!("tier '{}': below must be greater than 0", t.name));
            }
        }
    }

    fn lanes(&mut self) {
        let set = self.set;
        self.unique(LANES, "lane name", "name", set.lanes.lane.iter().map(|l| l.name.as_str()));
        for lane in &set.lanes.lane {
            self.check_lane(lane);
        }
    }

    fn check_lane(&mut self, lane: &Lane) {
        let set = self.set;
        let who = format!("lane '{}'", lane.name);
        let n = kv("name", &lane.name);
        match &lane.runner {
            Some(runner) => self.check_lane_runner(runner, &who, &n),
            None => {
                // D-39: a lane without a runner runs the agents of the roles it serves. A classic
                // role's built-in engine reads the lane runner, so such a role needs one.
                let builtin: Vec<String> = set
                    .lane_roles(lane)
                    .iter()
                    .filter_map(|r| set.role(r))
                    .filter(|r| r.engine.starts_with("builtin:"))
                    .map(|r| format!("'{}' ({})", r.name, r.engine))
                    .collect();
                if !builtin.is_empty() {
                    let msg = format!("{who}: serves {} and has no runner; add runner = {{ ... }}", builtin.join(", "));
                    self.err(LANES, &n, msg);
                }
            }
        }

        let models = set.lane_models(lane);
        let providers: Vec<&Provider> = models.iter().filter_map(|(_, m, _)| set.model_provider(m)).collect();
        match &lane.account {
            None => {
                // D-177: a runner-less lane runs its roles' agents, and an agent that names its own
                // account runs there (`resolve_session_account`); only a Claude agent without one needs
                // the lane's account.
                let needs_account = if lane.runner.is_none() {
                    set.lane_roles(lane)
                        .iter()
                        .filter_map(|r| set.role(r))
                        .flat_map(|r| r.agents.iter())
                        .filter_map(|a| set.agent_view(a))
                        .any(|v| {
                            v.account.is_none()
                                && set.runner_model(&v.runner).and_then(|m| set.model_provider(&m)).is_some_and(|p| p.adapter == "claude")
                        })
                } else {
                    providers.iter().any(|p| p.adapter == "claude")
                };
                if needs_account {
                    self.err(LANES, &n, format!("{who}: account is required for claude runners"));
                }
            }
            Some(acc) => match set.account(acc) {
                None => self.err(LANES, &n, format!("{who}: account '{acc}' is not defined in accounts.toml")),
                Some(a) if !providers.is_empty() && !providers.iter().any(|p| p.name == a.provider) => {
                    let served: Vec<&str> = providers.iter().map(|p| p.name.as_str()).collect();
                    self.err(
                        LANES,
                        &n,
                        format!(
                            "{who}: account '{acc}' is on provider '{}', but the lane's models run on {}",
                            a.provider,
                            served.join(", ")
                        ),
                    );
                }
                Some(_) => {}
            },
        }

        if !set.tiers.tier.is_empty() {
            for t in &lane.tiers {
                if set.tier(t).is_none() {
                    let needles = [quoted(t), n.clone()].concat();
                    self.err(LANES, &needles, format!("{who}: tier '{t}' is not defined in tiers.toml"));
                }
            }
        }
        if let Some(roles) = &lane.roles {
            for r in roles {
                if set.role(r).is_none() {
                    let needles = [quoted(r), n.clone()].concat();
                    self.err(LANES, &needles, format!("{who}: role '{r}' is not defined in roles.toml"));
                }
            }
        }
        // max_open 0 means unlimited (D-50); the global caps still apply.
        if lane.max_pct.is_some_and(|p| !(0.0..=1.0).contains(&p)) {
            self.err(LANES, &n, format!("{who}: max_pct must be within 0..=1"));
        }
        let when_needles = [kv("when", &lane.when), n.clone()].concat();
        self.check_expr(LANES, &when_needles, &format!("{who} when"), &lane.when);
        self.review_routing(lane, &who, &n);
    }

    /// D-169 `review_fixers`, D-170 `spot_check` and D-171 `autocompact` on one lane.
    fn review_routing(&mut self, lane: &Lane, who: &str, n: &[String]) {
        let set = self.set;
        let reviews = |l: &Lane| set.lane_roles(l).iter().filter_map(|r| set.role(r)).any(|r| r.kind == RoleKind::Review);
        if let Some(mode) = &lane.review_independence {
            let needles = n.to_vec();
            if !reviews(lane) {
                self.err(LANES, &needles, format!("{who}: review_independence is only for a lane that serves a review role (D-172)"));
            }
            if mode != "all" && mode != "lead" {
                self.err(LANES, &needles, format!("{who}: review_independence must be \"all\" or \"lead\", not \"{mode}\" (D-172)"));
            }
        }
        if let Some(list) = &lane.review_fixers {
            let needles = n.to_vec();
            if !reviews(lane) {
                self.err(LANES, &needles, format!("{who}: review_fixers is only for a lane that serves a review role (D-169)"));
            }
            if list.is_empty() {
                self.err(LANES, &needles, format!("{who}: review_fixers is empty, so the lane would take nothing; remove the key to take every fixer (D-169)"));
            }
            for entry in list {
                if entry.trim().is_empty() {
                    self.err(LANES, &needles, format!("{who}: review_fixers has an empty entry (D-169)"));
                } else if lane.enabled && !set.providers.model.iter().any(|m| set.fixer_entry_matches(entry, &m.id)) {
                    self.warn(format!(
                        "lane {}: review_fixers entry '{entry}' names no model in providers.toml by family or id (D-169)",
                        lane.name
                    ));
                }
            }
        }
        if let Some(spot) = &lane.spot_check {
            let needles = n.to_vec();
            if !reviews(lane) {
                self.err(LANES, &needles, format!("{who}: spot_check is only for a lane that serves a review role (D-170)"));
            }
            if spot.pct > 100 {
                self.err(LANES, &needles, format!("{who}: spot_check pct must be within 0..=100 (D-170)"));
            }
            match set.lane(&spot.by) {
                None => self.err(LANES, &needles, format!("{who}: spot_check by '{}' is not a lane (D-170)", spot.by)),
                Some(by) if by.name == lane.name => {
                    self.err(LANES, &needles, format!("{who}: spot_check by names the lane itself; the second review must be another lane's (D-170)"));
                }
                Some(by) if !reviews(by) => self.err(
                    LANES,
                    &needles,
                    format!("{who}: spot_check by '{}' does not serve a review role (D-170)", spot.by),
                ),
                Some(by) if lane.enabled && spot.pct > 0 && !by.enabled => self.warn(format!(
                    "lane {}: spot_check by {} is disabled, so every sampled accept waits for it (D-170)",
                    lane.name, by.name
                )),
                Some(_) => {}
            }
        }
        if let Some(window) = lane.autocompact {
            let needles = n.to_vec();
            if window < 100_000 {
                self.err(LANES, &needles, format!("{who}: autocompact must be at least 100000 tokens (claude --autocompact) (D-171)"));
            }
            let claude = set
                .lane_models(lane)
                .iter()
                .filter_map(|(_, m, _)| set.model_provider(m))
                .any(|p| p.adapter == "claude");
            let single = lane.runner.as_ref().is_some_and(|r| r.model.is_some());
            if !claude || !single {
                self.err(
                    LANES,
                    &needles,
                    format!("{who}: autocompact is only for a lane whose runner is one model on a claude adapter; a pairing sets it on its profiles (D-171)"),
                );
            }
        }
    }

    /// Solo drivers and their subagents (D-122..D-124). Every lane's subagent entries are checked,
    /// enabled or not; the driver rule (`[[model]] driver = false`) binds enabled work lanes only, so
    /// lanes kept disabled for rollback stay loadable.
    fn solo_lanes(&mut self) {
        let set = self.set;
        self.unique(PROVIDERS, "subagent_exception", "name", set.providers.subagent_exception.iter().map(|e| e.name.as_str()));
        for e in &set.providers.subagent_exception {
            let n = kv("name", &e.name);
            for (key, id) in [("driver", &e.driver), ("subagent", &e.subagent)] {
                if set.model(id).is_none() {
                    self.err(PROVIDERS, &n, format!("subagent_exception '{}': {key} model '{id}' is not defined in providers.toml", e.name));
                }
            }
        }
        for lane in &set.lanes.lane {
            self.solo_lane(lane);
        }
    }

    fn solo_lane(&mut self, lane: &Lane) {
        let set = self.set;
        let who = format!("lane '{}'", lane.name);
        let n = kv("name", &lane.name);
        let serves_work = set.lane_roles(lane).iter().filter_map(|r| set.role(r)).any(|r| r.kind == RoleKind::Work);
        // The driver: a solo model, or a pairing's lead (a duet's lead drives it).
        let driver: Option<(String, Option<Effort>)> = lane.runner.as_ref().and_then(|r| match (&r.model, &r.pairing) {
            (Some(m), _) => Some((m.clone(), r.effort)),
            (None, Some(p)) => set.pairing(p).and_then(|p| set.profile(&p.lead)).map(|pr| (pr.model.clone(), pr.effort)),
            _ => None,
        });
        // A lane with no runner drives through the agents of its roles (D-39): each agent's own model
        // (and a pairing agent's lead) drives; its subagents and a pairing's worker do not.
        if lane.runner.is_none() && lane.enabled && serves_work {
            for (side, model, _) in set.lane_models(lane) {
                if side.contains('/') || side.ends_with(":worker") {
                    continue;
                }
                if set.model(&model).is_some_and(|m| !m.may_drive()) {
                    let agent = side.split(':').next().unwrap_or(&side).to_string();
                    self.err(
                        LANES,
                        &n,
                        format!("{who}: agent '{agent}' runs model '{model}', which has driver = false in providers.toml and may not drive a fix lane (D-122)"),
                    );
                }
            }
        }
        if let Some((model, _)) = &driver {
            let no_drive = set.model(model).is_some_and(|m| !m.may_drive());
            if no_drive && lane.enabled && serves_work {
                self.err(
                    LANES,
                    &n,
                    format!("{who}: model '{model}' has driver = false in providers.toml and may not drive a fix lane; use it as a subagent (D-122)"),
                );
            }
            if no_drive && !lane.subagent.is_empty() {
                self.err(LANES, &n, format!("{who}: model '{model}' has driver = false and cannot start subagents (D-122)"));
            }
        }
        if lane.subagent.is_empty() {
            if lane.driver_prompt.is_some() {
                self.warn(format!("{who}: driver_prompt is set but the lane has no subagents; it is not used"));
            }
            return;
        }
        // D-158: a runner-less lane that serves only supervise roles drives through their one agent
        // model (the train supervisor); its heartbeat is the driver's quiet limit.
        let roles: Vec<&crate::config::Role> = set.lane_roles(lane).iter().filter_map(|r| set.role(r)).collect();
        let supervise_only = !roles.is_empty() && roles.iter().all(|r| r.kind == RoleKind::Supervise);
        let solo = lane.runner.as_ref().filter(|r| r.pairing.is_none()).and_then(|r| r.model.clone().map(|m| (m, r.effort)));
        // D-158: a runner-less lane that serves only supervise roles drives through its roles' agent
        // models. D-177: a failover list (`cheapest-available`) may name several; each is checked as
        // the driver in turn, since any of them may drive a session.
        let drivers: Vec<(String, Option<Effort>)> = match (solo, lane.runner.is_none() && supervise_only) {
            (Some(d), _) => vec![d],
            (None, true) => {
                let mut drivers: Vec<(String, Option<Effort>)> = Vec::new();
                for agent in roles.iter().flat_map(|r| r.agents.iter()).filter_map(|a| set.agent(a)) {
                    match (&agent.runner.model, &agent.runner.pairing) {
                        (Some(m), None) if !drivers.iter().any(|(d, e)| d == m && *e == agent.runner.effort) => {
                            drivers.push((m.clone(), agent.runner.effort));
                        }
                        (Some(_), None) => {}
                        _ => drivers.push((String::new(), None)),
                    }
                }
                if drivers.is_empty() || drivers.iter().any(|(m, _)| m.is_empty()) {
                    self.err(
                        LANES,
                        &n,
                        format!("{who}: [[lane.subagent]] on a lane with no runner needs its supervise roles to run agent models, not a pairing (D-158)"),
                    );
                    return;
                }
                drivers
            }
            (None, false) => Vec::new(),
        };
        if drivers.is_empty() {
            self.err(LANES, &n, format!("{who}: [[lane.subagent]] needs a solo driver (runner = {{ model = ... }}), not a pairing or no runner (D-122)"));
            return;
        }
        for (driver_model, driver_effort) in drivers {
            self.lane_subagents_for_driver(lane, &who, &n, &roles, serves_work, supervise_only, &driver_model, driver_effort);
        }
    }

    /// The subagent checks of one lane for one driver model (D-122..D-174; split out by D-177 so a
    /// supervise lane whose role names several agent models checks each).
    #[allow(clippy::too_many_arguments)]
    fn lane_subagents_for_driver(
        &mut self,
        lane: &Lane,
        who: &str,
        n: &[String],
        roles: &[&crate::config::Role],
        serves_work: bool,
        supervise_only: bool,
        driver_model: &str,
        driver_effort: Option<Effort>,
    ) {
        let set = self.set;
        let driver_model = driver_model.to_string();
        let n = n.to_vec();
        // D-174: a lane that serves only review roles may name Claude subagents for its review sessions.
        let review_only = !serves_work && !supervise_only && set.lane_serves_review_only(lane);
        if !serves_work && !supervise_only && !review_only {
            self.err(
                LANES,
                &n,
                format!("{who}: [[lane.subagent]] is only for lanes that serve a work role (fix sessions), only supervise roles (D-158) or only review roles (D-174)"),
            );
        }
        // The driver's quiet limit: a supervise role's heartbeat (D-47, D-158), else its provider's quiet_s.
        let heartbeat = roles
            .iter()
            .filter_map(|r| r.supervise.as_ref())
            .map(|sup| u64::try_from(sup.heartbeat().num_seconds()).unwrap_or(0))
            .min();
        let driver_adapter = set.model_provider(&driver_model).map(|p| p.adapter.clone()).unwrap_or_default();
        if !driver_adapter.is_empty() && !["claude", "opencode", "codex"].contains(&driver_adapter.as_str()) {
            self.err(
                LANES,
                &n,
                format!("{who}: subagents need a claude, opencode or codex driver; '{driver_model}' runs on adapter '{driver_adapter}' (D-124, D-158)"),
            );
        }
        if review_only && !driver_adapter.is_empty() && driver_adapter != "claude" {
            self.err(
                LANES,
                &n,
                format!("{who}: subagents on a review lane need a Claude driver (one model on a claude adapter); '{driver_model}' runs on adapter '{driver_adapter}' (D-174)"),
            );
        }
        if let Some(path) = &lane.driver_prompt {
            if !set.dir.join(path).is_file() {
                self.err(LANES, &[kv("driver_prompt", path), n.clone()].concat(), format!("{who}: driver_prompt '{path}' does not exist"));
            }
        }
        let mut names = BTreeSet::new();
        for sub in &lane.subagent {
            let sw = format!("{who} subagent '{}'", sub.name);
            let sn = [kv("name", &sub.name), n.clone()].concat();
            if sub.name.is_empty() || !sub.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                self.err(LANES, &sn, format!("{sw}: the name must be letters, digits, '-' or '_'"));
            }
            if !names.insert(sub.name.as_str()) {
                self.err(LANES, &sn, format!("{who}: duplicate subagent '{}'", sub.name));
            }
            if sub.max_calls == 0 {
                self.err(LANES, &sn, format!("{sw}: max_calls must be at least 1"));
            }
            if sub.timeout_s == 0 {
                self.err(LANES, &sn, format!("{sw}: timeout_s must be at least 1"));
            }
            // D-174: a reviewer's subagents gather evidence; they never change the branch under review.
            if review_only {
                let writes: Vec<&str> = sub.tools.iter().map(String::as_str).filter(|t| SUBAGENT_WRITE_TOOLS.contains(t)).collect();
                if !writes.is_empty() {
                    self.err(
                        LANES,
                        &sn,
                        format!("{sw}: a review lane's subagent may not have {} in tools: it gathers evidence and never edits (D-174)", writes.join(", ")),
                    );
                }
            }
            // A Claude driver's subagent on a non-Anthropic provider is a delegate (D-150).
            let sub_adapter = sub.runner.model.as_deref().and_then(|m| set.model_provider(m)).map(|p| p.adapter.clone()).unwrap_or_default();
            let claude_delegate = (driver_adapter == "claude" && !sub_adapter.is_empty() && sub_adapter != "claude") || driver_adapter == "codex";
            // A driver prints nothing while it waits on a delegate: the call must end well before the
            // driver's quiet watchdog stops the session.
            if driver_adapter == "opencode" || claude_delegate {
                let quiet = heartbeat.unwrap_or_else(|| set.model_provider(&driver_model).map_or(0, |p| p.quiet_s));
                if quiet > 0 && sub.timeout_s.saturating_add(DELEGATE_QUIET_MARGIN_S) > quiet {
                    self.err(
                        LANES,
                        &sn,
                        format!(
                            "{sw}: timeout_s {} is too close to the driver provider's quiet_s {quiet}: a delegate call must end at least {DELEGATE_QUIET_MARGIN_S} s before the quiet watchdog stops the silent driver",
                            sub.timeout_s
                        ),
                    );
                }
            }
            for path in &sub.prompt.0 {
                if !set.dir.join(path).is_file() {
                    self.err(LANES, &sn, format!("{sw}: prompt file '{path}' does not exist"));
                }
            }
            if sub.runner.pairing.is_some() {
                self.err(LANES, &sn, format!("{sw}: a subagent runs one model; runner.pairing is not allowed"));
                continue;
            }
            let Some(model) = sub.runner.model.clone() else {
                self.err(LANES, &sn, format!("{sw}: runner.model is required"));
                continue;
            };
            let Some(provider) = set.model_provider(&model) else {
                self.err(LANES, &sn, format!("{sw}: model '{model}' is not defined in providers.toml (or has no provider)"));
                continue;
            };
            if review_only && provider.adapter != "claude" {
                // D-174: no delegates on a review lane (for now): only the driver's own Claude subagents.
                self.err(
                    LANES,
                    &sn,
                    format!("{sw}: model '{model}' runs on adapter '{}'; a review lane's subagents are Claude models only, no delegates (D-174)", provider.adapter),
                );
                continue;
            }
            if (driver_adapter == "claude" && provider.adapter != "claude") || driver_adapter == "codex" {
                // D-150: a delegate tool of the Claude driver, run as its own session by the broker.
                if !DELEGATE_ADAPTERS.contains(&provider.adapter.as_str()) {
                    self.err(
                        LANES,
                        &sn,
                        format!(
                            "{sw}: model '{model}' runs on adapter '{}'; a Claude driver's delegate runs on {} (D-150)",
                            provider.adapter,
                            DELEGATE_ADAPTERS.iter().filter(|a| **a != "fake").copied().collect::<Vec<_>>().join(", ")
                        ),
                    );
                }
            } else if provider.adapter != "claude" {
                self.err(
                    LANES,
                    &sn,
                    format!("{sw}: model '{model}' runs on adapter '{}'; only claude models can be subagents of an OpenCode driver (D-124)", provider.adapter),
                );
            }
            let as_delegate = if claude_delegate { "delegate" } else { driver_adapter.as_str() };
            match (as_delegate, &sub.account) {
                ("claude", Some(acc)) if Some(acc) != lane.account.as_ref() => {
                    self.err(
                        LANES,
                        &sn,
                        format!("{sw}: a Claude driver's subagents run in its own session, under the lane's account; remove account = \"{acc}\""),
                    );
                }
                ("claude", _) => {
                    let same = set.model_provider(&driver_model).is_some_and(|p| p.name == provider.name);
                    if !same {
                        self.err(LANES, &sn, format!("{sw}: model '{model}' is not on the driver's provider; a Claude driver starts only its own provider's models"));
                    }
                }
                (_, Some(acc)) => match set.account(acc) {
                    None => self.err(LANES, &sn, format!("{sw}: account '{acc}' is not defined in accounts.toml")),
                    Some(a) if a.provider != provider.name => self.err(
                        LANES,
                        &sn,
                        format!("{sw}: account '{acc}' is on provider '{}', but '{model}' runs on '{}'", a.provider, provider.name),
                    ),
                    Some(_) => {}
                },
                (_, None) => {
                    let lane_ok = lane.account.as_deref().and_then(|a| set.account(a)).is_some_and(|a| a.provider == provider.name);
                    if !lane_ok && provider.default_account.is_none() {
                        self.err(
                            LANES,
                            &sn,
                            format!("{sw}: no account for the delegate: set account = \"...\" (an account on provider '{}')", provider.name),
                        );
                    }
                }
            }
            // D-123: strictly weaker than the driver, or a named exception for exactly this pair.
            let d = set.model_strength(&driver_model, driver_effort);
            let s = set.model_strength(&model, sub.runner.effort);
            let effort = |e: Option<Effort>| e.map_or_else(|| "default effort".to_string(), |e| e.to_string());
            match (d, s) {
                (Some(d), Some(s)) if s < d => {}
                (Some(d), Some(s)) => {
                    if sub.exception.is_none() {
                        self.err(
                            LANES,
                            &sn,
                            format!(
                                "{sw}: '{model}' at {} has strength {} and the driver '{driver_model}' at {} has {}; a subagent must be strictly weaker \
                                 (or name a [[subagent_exception]] with exception = \"...\", D-123)",
                                effort(sub.runner.effort),
                                fmt_score(s),
                                effort(driver_effort),
                                fmt_score(d)
                            ),
                        );
                    }
                }
                _ => {
                    let missing: Vec<String> = [(d, &driver_model, driver_effort), (s, &model, sub.runner.effort)]
                        .iter()
                        .filter(|(v, _, _)| v.is_none())
                        .map(|(_, m, e)| format!("'{m}' at {}", effort(*e)))
                        .collect();
                    self.err(
                        LANES,
                        &sn,
                        format!(
                            "{sw}: no strength known for {}: cannot check that the subagent is weaker than its driver (set strength in providers.toml, D-123)",
                            missing.join(" and ")
                        ),
                    );
                }
            }
            if let Some(name) = &sub.exception {
                match set.subagent_exception(name) {
                    None => self.err(LANES, &sn, format!("{sw}: exception '{name}' is not a [[subagent_exception]] in providers.toml")),
                    Some(e) if e.driver != driver_model || e.subagent != model => self.err(
                        LANES,
                        &sn,
                        format!(
                            "{sw}: exception '{name}' allows driver '{}' with subagent '{}', not '{driver_model}' with '{model}'",
                            e.driver, e.subagent
                        ),
                    ),
                    Some(_) => {}
                }
            }
        }
    }

    /// The runner of a lane that names one: exactly one of a pairing or a model, both defined.
    fn check_lane_runner(&mut self, runner: &Runner, who: &str, n: &[String]) {
        let set = self.set;
        match (&runner.pairing, &runner.model) {
            (None, None) => self.err(LANES, n, format!("{who}: runner needs either pairing or model")),
            (Some(_), Some(_)) => {
                self.err(LANES, n, format!("{who}: runner sets both pairing and model; choose one"));
            }
            _ => {}
        }
        if let Some(p) = &runner.pairing {
            if set.pairing(p).is_none() {
                self.err(LANES, n, format!("{who}: pairing '{p}' is not defined in pairings.toml"));
            }
        }
        if let Some(m) = &runner.model {
            if set.model(m).is_none() {
                self.err(LANES, n, format!("{who}: model '{m}' is not defined in providers.toml"));
            }
        }
    }

    fn stages(&mut self) {
        let set = self.set;
        self.unique(STAGES, "stage name", "name", set.stages.stage.iter().map(|s| s.name.as_str()));
        for s in &set.stages.stage {
            let n = kv("name", &s.name);
            let who = format!("stage '{}'", s.name);
            if !STAGE_KINDS.contains(&s.kind.as_str()) {
                self.err(STAGES, &n, format!("{who}: kind '{}' is not one of {}", s.kind, STAGE_KINDS.join(", ")));
            }
            if !ON_FAIL.contains(&s.on_fail.as_str()) {
                self.err(STAGES, &n, format!("{who}: on_fail '{}' is not one of {}", s.on_fail, ON_FAIL.join(", ")));
            }
            if s.enabled && !(s.run.starts_with("internal:") || !s.command.is_empty()) {
                self.err(
                    STAGES,
                    &n,
                    format!("{who}: an enabled stage needs run starting with \"internal:\" or a non-empty command"),
                );
            }
            if let Err(e) = check_schedule_spec(&s.schedule) {
                self.err(STAGES, &kv("schedule", &s.schedule), format!("{who}: schedule: {e}"));
            }
        }
    }

    fn policy(&mut self) {
        let set = self.set;
        let f = &set.policy;
        let today = Utc::now().date_naive();
        self.unique(POLICY, "policy name", "name", f.policy.iter().map(|p| p.name.as_str()));
        if let Err(e) = parse_duration(&f.global.tick) {
            self.err(POLICY, &kv("tick", &f.global.tick), format!("global.tick: {e}"));
        }
        // D-154: a start gap is seconds, at most an hour (the world reads an hour of starts).
        if f.global.provider_start_gap_s > MAX_START_GAP_S {
            self.err(
                POLICY,
                &[format!("provider_start_gap_s = {}", f.global.provider_start_gap_s)],
                format!("global.provider_start_gap_s: {} is above {MAX_START_GAP_S} s", f.global.provider_start_gap_s),
            );
        }
        let rel = &f.reliability;
        let durations = [
            ("stall_after", rel.stall_after.as_str()),
            ("session_lost_after", rel.session_lost_after.as_str()),
            ("heartbeat.tick", rel.heartbeat.tick.as_str()),
            ("heartbeat.session", rel.heartbeat.session.as_str()),
            ("heartbeat.accept", rel.heartbeat.accept.as_str()),
            ("heartbeat.train", rel.heartbeat.train.as_str()),
            ("heartbeat.quota", rel.heartbeat.quota.as_str()),
            ("refusal.escalate_window", rel.refusal.escalate_window.as_str()),
        ];
        for (key, text) in durations {
            if let Err(e) = parse_duration(text) {
                self.err(POLICY, &kv(key, text), format!("reliability.{key}: {e}"));
            }
        }
        let rf = &rel.refusal;
        if rf.escalate_lanes == 0 {
            self.err(POLICY, &kv("escalate_lanes", "0"), "reliability.refusal.escalate_lanes must be at least 1".to_string());
        }
        if rf.lane_rest_s == 0 || rf.lane_rest_max_s < rf.lane_rest_s {
            self.err(
                POLICY,
                &kv("lane_rest_max_s", &rf.lane_rest_max_s.to_string()),
                "reliability.refusal.lane_rest_s must be at least 1 and lane_rest_max_s at least lane_rest_s".to_string(),
            );
        }
        let lg = &rel.loop_guard;
        if lg.action != "log" && lg.action != "stop" {
            self.err(
                POLICY,
                &kv("action", &lg.action),
                "reliability.loop_guard.action must be \"log\" or \"stop\"".to_string(),
            );
        }
        for (key, value) in [
            ("window_lines", lg.window_lines),
            ("repeat_single", lg.repeat_single),
            ("repeat_cycle", lg.repeat_cycle),
            ("max_period", lg.max_period),
            ("repeat_error", lg.repeat_error),
            ("tail_bytes", lg.tail_bytes),
        ] {
            if value == 0 {
                self.err(
                    POLICY,
                    &kv(key, "0"),
                    format!("reliability.loop_guard.{key} must be at least 1"),
                );
            }
        }
        if let Err(e) = Regex::new(&f.review.evidence_regex) {
            self.err(
                POLICY,
                &kv("evidence_regex", &f.review.evidence_regex),
                format!("review.evidence_regex does not compile: {e}"),
            );
        }
        for key in f.global.reserved.keys() {
            if let Err(e) = LaneKind::from_str(key) {
                self.err(POLICY, &[quoted(key), lit("[global.reserved]")].concat(), format!("global.reserved: {e}"));
            }
        }
        for p in &f.policy {
            let n = kv("name", &p.name);
            let who = format!("policy '{}'", p.name);
            if !EFFECTS.contains(&p.effect.as_str()) {
                self.err(POLICY, &n, format!("{who}: effect '{}' is not block or prefer", p.effect));
            }
            let when_needles = [kv("when", &p.when), n.clone()].concat();
            self.check_expr(POLICY, &when_needles, &format!("{who} when"), &p.when);
            let filter_needles = [kv("unit_filter", &p.unit_filter), n.clone()].concat();
            self.check_expr(POLICY, &filter_needles, &format!("{who} unit_filter"), &p.unit_filter);
            if let Some(d) = &p.expires {
                match NaiveDate::parse_from_str(d, "%Y-%m-%d") {
                    Err(e) => self.err(POLICY, &kv("expires", d), format!("{who}: expires '{d}' is not YYYY-MM-DD: {e}")),
                    Ok(date) if date < today => self.warn(format!("policy {} expired on {d}", p.name)),
                    Ok(_) => {}
                }
            }
            self.check_scope(&n, &who, "blocks", &p.blocks);
            self.check_scope(&n, &who, "exempt", &p.exempt);
        }
    }

    /// `[[pace]]` (D-54): each table names an account in accounts.toml, once. Its durations parse,
    /// its fractions are in range, its `unpaced` kinds are known, and its `others` are accounts
    /// other than itself. `fix_only_when_others_out` with no `others` pauses nothing, so it warns.
    fn pace(&mut self) {
        let set = self.set;
        self.unique(POLICY, "pace account", "account", set.policy.pace.iter().map(|p| p.account.as_str()));
        for p in &set.policy.pace {
            let n = kv("account", &p.account);
            let who = format!("pace '{}'", p.account);
            if set.account(&p.account).is_none() {
                self.err(POLICY, &n, format!("{who}: account '{}' is not defined in accounts.toml", p.account));
            }
            let durations = [
                ("burn_window", p.burn_window.as_str()),
                ("up_every", p.up_every.as_str()),
                ("down_every", p.down_every.as_str()),
                ("stale", p.stale.as_str()),
            ];
            for (key, text) in durations {
                if let Err(e) = parse_duration(text) {
                    self.err(POLICY, &kv(key, text), format!("{who}: {key}: {e}"));
                }
            }
            if !(0.0..100.0).contains(&p.reserve_pct) {
                self.err(POLICY, &n, format!("{who}: reserve_pct must be within 0..100"));
            }
            if p.up <= 0.0 || p.down < 0.0 {
                self.err(POLICY, &n, format!("{who}: up must be above 0 and down at least 0"));
            }
            for kind in &p.unpaced {
                if !PACE_KINDS.contains(&kind.as_str()) {
                    self.err(POLICY, &n, format!("{who}: unpaced kind '{kind}' is not one of fix, review, scan"));
                }
            }
            for other in &p.others {
                if other == &p.account {
                    self.err(POLICY, &n, format!("{who}: others must not name the paced account itself"));
                } else if set.account(other).is_none() {
                    self.err(POLICY, &n, format!("{who}: others names account '{other}', not defined in accounts.toml"));
                }
            }
            if p.fix_only_when_others_out && p.others.is_empty() {
                self.warn(format!("{who}: fix_only_when_others_out is set but others is empty, so it has no effect"));
            }
        }
    }

    /// `[sweep_gate]` (D-57): when enabled, the item filter must parse and name known roots, the
    /// exemption must parse when given, the kinds must be non-empty plain words (they are kv key
    /// parts), and the activation number must not be negative. A kind is listed once.
    /// `[sessions]` (D-115).
    fn sessions(&mut self) {
        for (key, msg) in self.set.policy.sessions.problems() {
            self.err(POLICY, &[lit("[sessions]"), kv(key, "")].concat(), msg);
        }
    }

    /// `[admission]` (D-135): ranges, and every capped account is a known account.
    fn admission(&mut self) {
        for (key, msg) in self.set.policy.admission.problems() {
            self.err(POLICY, &[lit("[admission]"), kv(key, "")].concat(), msg);
        }
        let unknown: Vec<String> = self
            .set
            .policy
            .admission
            .account_caps
            .keys()
            .filter(|a| !self.set.accounts.account.iter().any(|x| &x.name == *a))
            .cloned()
            .collect();
        for a in unknown {
            self.err(POLICY, &[lit("[admission]"), kv("account_caps", "")].concat(), format!("admission: account_caps names unknown account '{a}'"));
        }
    }

    fn sweep_gate(&mut self) {
        let set = self.set;
        let g = &set.policy.sweep_gate;
        if g.activate_after_train < 0 {
            self.err(POLICY, &kv("activate_after_train", &g.activate_after_train.to_string()),
                format!("sweep_gate: activate_after_train {} is negative", g.activate_after_train));
        }
        let kinds_needle = [lit("[sweep_gate]"), kv("kinds", "")].concat();
        self.unique(POLICY, "sweep_gate kind", "kinds", g.kinds.iter().map(|k| k.as_str()));
        for kind in &g.kinds {
            if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                self.err(POLICY, &kinds_needle, format!("sweep_gate: kind '{kind}' must be letters, digits, '-' or '_'"));
            }
        }
        if g.mode != SWEEP_MODE_ENFORCE && g.mode != SWEEP_MODE_ADVISORY {
            self.err(POLICY, &kv("mode", &g.mode),
                format!("sweep_gate: mode '{}' must be \"enforce\" or \"advisory\"", g.mode));
        }
        // The `sweep` job's commands: each names a listed kind and has a program to run.
        for (kind, argv) in &g.commands {
            let needle = [lit(&format!("{kind} =")), lit(&format!("{kind}=")), lit("[sweep_gate]")].concat();
            if !g.kinds.contains(kind) {
                self.err(POLICY, &needle,
                    format!("sweep_gate: commands names kind '{kind}', which is not one of kinds ({})", g.kinds.join(", ")));
            }
            if !argv.first().is_some_and(|p| !p.trim().is_empty()) {
                self.err(POLICY, &needle, format!("sweep_gate: commands.{kind} must name a program to run"));
            }
        }
        if !g.enabled {
            return;
        }
        if g.kinds.is_empty() {
            self.err(POLICY, &kinds_needle, "sweep_gate: enabled needs at least one kind".to_string());
        }
        if g.item_filter.trim().is_empty() {
            self.err(POLICY, &kinds_needle, "sweep_gate: enabled needs an item_filter".to_string());
        } else {
            self.check_expr(POLICY, &[lit("[sweep_gate]"), kv("item_filter", &g.item_filter)].concat(),
                "sweep_gate item_filter", &g.item_filter);
        }
        if !g.exclusive_exempt.trim().is_empty() {
            self.check_expr(POLICY, &[lit("[sweep_gate]"), kv("exclusive_exempt", &g.exclusive_exempt)].concat(),
                "sweep_gate exclusive_exempt", &g.exclusive_exempt);
        }
    }

    /// `[bands]` and `[[band]]` (D-95), and the lanes that name a band.
    fn band_keys(&mut self) {
        let set = self.set;
        let p = &set.policy;
        let bands = lit("[[band]]");
        if p.band.is_empty() {
            for l in set.lanes.lane.iter().filter(|l| l.band.is_some()) {
                self.err(LANES, &kv("name", &l.name),
                    format!("lane '{}': band is set but policy.toml has no [[band]] table", l.name));
            }
            return;
        }
        self.unique(POLICY, "band name", "name", p.band.iter().map(|b| b.name.as_str()));
        let last = p.band.len() - 1;
        let mut prev = f64::NEG_INFINITY;
        for (i, b) in p.band.iter().enumerate() {
            let n = [bands.clone(), kv("name", &b.name)].concat();
            match b.below {
                None if i != last => self.err(POLICY, &n, format!("band '{}': below is required on every band but the last", b.name)),
                Some(c) if !(c > prev && c.is_finite()) => {
                    self.err(POLICY, &n, format!("band '{}': below {c} must rise from band to band", b.name));
                }
                _ => {}
            }
            if let Some(c) = b.below {
                prev = c;
            }
            for t in &b.tiers {
                if !set.tiers.tier.is_empty() && set.tier(t).is_none() {
                    self.err(POLICY, &n, format!("band '{}': tier '{t}' is not defined in tiers.toml", b.name));
                }
            }
            for l in &b.lend_to {
                if !p.band.iter().any(|x| &x.name == l) || l == &b.name {
                    self.err(POLICY, &n, format!("band '{}': lend_to '{l}' is not another band", b.name));
                }
            }
        }
        let bc = lit("[bands]");
        if !p.bands.default.is_empty() && !p.band.iter().any(|b| b.name == p.bands.default) {
            self.err(POLICY, &[bc.clone(), kv("default", &p.bands.default)].concat(),
                format!("bands: default '{}' is not a band", p.bands.default));
        }
        if !p.bands.takeover_after.is_empty() {
            if let Err(e) = parse_duration(&p.bands.takeover_after) {
                self.err(POLICY, &[bc, kv("takeover_after", &p.bands.takeover_after)].concat(), format!("bands: takeover_after: {e}"));
            }
        }
        for l in &set.lanes.lane {
            if let Some(name) = &l.band {
                if !p.band.iter().any(|b| &b.name == name) {
                    self.err(LANES, &kv("name", &l.name), format!("lane '{}': band '{name}' is not a [[band]] in policy.toml", l.name));
                }
            }
        }
    }

    /// `[sweep_gate]` keys of D-91, `[queue]` (D-88), `[intake]` (D-89) and `[patrol]` (D-90).
    fn intake_keys(&mut self) {
        let set = self.set;
        let p = &set.policy;
        if let Err(e) = parse_duration(&p.sweep_gate.stale_after) {
            self.err(POLICY, &kv("stale_after", &p.sweep_gate.stale_after), format!("sweep_gate: stale_after: {e}"));
        }
        if !p.sweep_gate.preflight.is_empty() && p.sweep_gate.preflight[0].trim().is_empty() {
            self.err(POLICY, &kv("preflight", ""), "sweep_gate: preflight must name a program to run".to_string());
        }
        if p.queue.mode != QUEUE_MODE_SPLIT && p.queue.mode != QUEUE_MODE_SINGLE {
            self.err(POLICY, &[lit("[queue]"), kv("mode", &p.queue.mode)].concat(),
                format!("queue: mode '{}' must be \"split\" or \"single\"", p.queue.mode));
        }
        self.band_keys();
        let i = &p.intake;
        let intake = lit("[intake]");
        if !i.clef_provider.trim().is_empty() {
            match set.provider(&i.clef_provider) {
                None => self.err(POLICY, &[intake.clone(), kv("clef_provider", &i.clef_provider)].concat(),
                    format!("intake: clef_provider '{}' is not a provider in providers.toml", i.clef_provider)),
                Some(pr) if pr.adapter != "clef" => self.err(POLICY, &[intake.clone(), kv("clef_provider", &i.clef_provider)].concat(),
                    format!("intake: clef_provider '{}' has adapter '{}', not \"clef\"", i.clef_provider, pr.adapter)),
                Some(_) => {}
            }
            if i.clef_model.trim().is_empty() {
                self.err(POLICY, &[intake.clone(), kv("clef_model", "")].concat(), "intake: clef_model is empty".to_string());
            }
        }
        if i.clef_timeout_s == 0 {
            self.err(POLICY, &[intake.clone(), kv("clef_timeout_s", "0")].concat(), "intake: clef_timeout_s must be at least 1".to_string());
        }
        for (key, v) in [("same_threshold", i.same_threshold), ("default_rank", i.default_rank)] {
            if !(0.0..=1.0).contains(&v) {
                self.err(POLICY, &[intake.clone(), kv(key, "")].concat(), format!("intake: {key} {v} must be in [0, 1]"));
            }
        }
        let pt = &p.patrol;
        let patrol = lit("[patrol]");
        if let Some(op) = &pt.off_peak {
            if let Err(e) = TimeWindow::parse(&op.days, &op.from, &op.to, &op.tz) {
                self.err(POLICY, &[patrol.clone(), kv("off_peak", "")].concat(), format!("patrol: off_peak: {e}"));
            }
        }
        for area in &pt.areas {
            if area.trim().is_empty() || area.starts_with('/') || area.split('/').any(|s| s == "..") {
                self.err(POLICY, &[patrol.clone(), kv("areas", "")].concat(),
                    format!("patrol: area '{area}' must be a relative directory inside the repository"));
            }
        }
        if pt.enabled {
            let has_trigger = set.pipeline.trigger.iter().any(|t| {
                t.on == "manual" && t.submit.get("kind").and_then(|v| v.as_str()) == Some(pt.kind.as_str())
            });
            if !has_trigger {
                self.err(POLICY, &[patrol.clone(), kv("kind", &pt.kind)].concat(),
                    format!("patrol: no manual trigger in pipeline.toml submits kind '{}'", pt.kind));
            }
            if pt.max_findings_per_run == 0 || pt.runs_per_day == 0 {
                self.err(POLICY, &patrol, "patrol: runs_per_day and max_findings_per_run must be at least 1".to_string());
            }
        }
        // D-181: [telegram].
        let tg = &p.telegram;
        let tgl = lit("[telegram]");
        if !(1..=100).contains(&tg.poll_timeout_s) {
            self.err(POLICY, &[tgl.clone(), kv("poll_timeout_s", "")].concat(), "telegram: poll_timeout_s must be 1..=100".to_string());
        }
        if let Err(e) = parse_duration(&tg.reply_timeout) {
            self.err(POLICY, &[tgl.clone(), kv("reply_timeout", &tg.reply_timeout)].concat(), format!("telegram: reply_timeout: {e}"));
        }
        if tg.max_open == 0 {
            self.err(POLICY, &[tgl.clone(), kv("max_open", "0")].concat(), "telegram: max_open must be at least 1".to_string());
        }
        if tg.enabled {
            if tg.env_file.trim().is_empty() {
                self.err(POLICY, &[tgl.clone(), kv("env_file", "")].concat(), "telegram: env_file is empty".to_string());
            }
            let has_trigger = set.pipeline.trigger.iter().any(|t| {
                t.on == "manual" && t.submit.get("kind").and_then(|v| v.as_str()) == Some(tg.submit_kind.as_str())
            });
            if !has_trigger {
                self.err(POLICY, &[tgl.clone(), kv("submit_kind", &tg.submit_kind)].concat(),
                    format!("telegram: no manual trigger in pipeline.toml submits kind '{}'", tg.submit_kind));
            }
        }
    }

    /// `[ranking]` (D-48) and `[any_tier]` (D-49): the terms must be known and ordered, and the
    /// `any_tier` tiers must exist when tiers.toml defines tiers.
    fn ranking(&mut self) {
        let set = self.set;
        if let Some(r) = &set.policy.ranking {
            if r.terms.is_empty() {
                self.err(
                    POLICY,
                    &["[ranking]".to_string()],
                    "ranking: terms is empty; delete the [ranking] table to use the default order",
                );
            }
            for t in &r.terms {
                let needles = kv("term", &t.term);
                if !RANK_TERMS.contains(&t.term.as_str()) {
                    self.err(
                        POLICY,
                        &needles,
                        format!("ranking: term '{}' is not one of {}", t.term, RANK_TERMS.join(", ")),
                    );
                }
                if t.order != "asc" && t.order != "desc" {
                    self.err(
                        POLICY,
                        &kv("order", &t.order),
                        format!("ranking: order for '{}' is '{}', not asc or desc", t.term, t.order),
                    );
                }
            }
            for k in &r.kind_order {
                if UnitKind::from_str(k).is_err() {
                    self.err(
                        POLICY,
                        &quoted(k),
                        format!("ranking: kind_order entry '{k}' is not a unit kind"),
                    );
                }
            }
        }
        if let Some(tiers) = set.policy.any_tier.as_ref().and_then(|a| a.tiers.as_ref()) {
            if !set.tiers.tier.is_empty() {
                for t in tiers {
                    if set.tier(t).is_none() {
                        self.err(POLICY, &quoted(t), format!("any_tier: tier '{t}' is not defined in tiers.toml"));
                    }
                }
            }
        }
    }

    fn check_scope(&mut self, needles: &[String], who: &str, label: &str, scope: &Scope) {
        let set = self.set;
        for lane in &scope.lanes {
            if set.lane(lane).is_none() {
                self.err(POLICY, needles, format!("{who} {label}: lane '{lane}' is not defined in lanes.toml"));
            }
        }
        for prov in &scope.providers {
            if set.provider(prov).is_none() {
                self.err(POLICY, needles, format!("{who} {label}: provider '{prov}' is not defined"));
            }
        }
        if !set.tiers.tier.is_empty() {
            for t in &scope.tiers {
                if set.tier(t).is_none() {
                    self.err(POLICY, needles, format!("{who} {label}: tier '{t}' is not defined in tiers.toml"));
                }
            }
        }
    }

    /// `[ci]` (kads-train/src/ci.rs): every placeholder in a command or `ref_template` is one of
    /// [`CI_PLACEHOLDERS`], and a named push or watch policy that no `[[policy]]` defines warns.
    fn ci(&mut self) {
        let set = self.set;
        let ci = &set.policy.ci;
        let argvs: [(&str, &Vec<String>); 6] = [
            ("command", &ci.command),
            ("secret_scan", &ci.secret_scan),
            ("runs_command", &ci.runs_command),
            ("failed_log_command", &ci.failed_log_command),
            ("run_log_command", &ci.run_log_command),
            ("rerun_command", &ci.rerun_command),
        ];
        for (key, argv) in argvs {
            for arg in argv.iter() {
                for name in placeholders_in(arg) {
                    if !CI_PLACEHOLDERS.contains(&name.as_str()) {
                        self.err(POLICY, &kv(key, arg), format!("[ci].{key}: unknown placeholder {{{name}}}"));
                    }
                }
            }
        }
        for name in placeholders_in(&ci.ref_template) {
            if !["train", "train_short", "sha", "sha12"].contains(&name.as_str()) {
                self.err(POLICY, &kv("ref_template", &ci.ref_template), format!("[ci].ref_template: unknown placeholder {{{name}}}"));
            }
        }
        for (key, name) in [("push_policy", &ci.push_policy), ("watch_policy", &ci.watch_policy)] {
            if !name.trim().is_empty() && !set.policy.policy.iter().any(|p| &p.name == name) {
                self.warn(format!("[ci].{key} names policy {name}, which no [[policy]] defines"));
            }
        }
        // stream/train: a CI triage step must exist, and a CI fix tier must be a defined tier.
        if !ci.triage_step.trim().is_empty() && set.step(&ci.triage_step).is_none() {
            self.err(POLICY, &kv("triage_step", &ci.triage_step), format!("[ci].triage_step: no step named '{}' in pipeline.toml", ci.triage_step));
        }
        if !ci.fix_tier.trim().is_empty() && !set.tiers.tier.is_empty() && set.tier(&ci.fix_tier).is_none() {
            self.err(POLICY, &kv("fix_tier", &ci.fix_tier), format!("[ci].fix_tier: tier '{}' is not defined in tiers.toml", ci.fix_tier));
        }
        // A rerun is a GitHub write: it must never be a push.
        if ci.rerun_command.iter().any(|a| a == "push") {
            self.err(POLICY, &kv("rerun_command", &ci.rerun_command.join(" ")), "[ci].rerun_command must not push".to_string());
        }
        for w in &ci.push_on {
            if w != "promoted" && w != "candidate" {
                self.err(POLICY, &kv("push_on", w), format!("[ci].push_on: {w:?} is not \"promoted\" or \"candidate\""));
            }
        }
        // D-152: the wait past which open CI fixes no longer hold a submit back must be a duration
        // above zero (checked whether or not the gate is on, so turning it on cannot break the file).
        match parse_duration(&ci.submit_after_fixes_max_wait) {
            Ok(d) if d > chrono::Duration::zero() => {}
            Ok(_) => self.err(
                POLICY,
                &kv("submit_after_fixes_max_wait", &ci.submit_after_fixes_max_wait),
                "[ci].submit_after_fixes_max_wait must be above zero".to_string(),
            ),
            Err(e) => self.err(
                POLICY,
                &kv("submit_after_fixes_max_wait", &ci.submit_after_fixes_max_wait),
                format!("[ci].submit_after_fixes_max_wait: {e}"),
            ),
        }
        // D-153: the gate's mode.
        if !["all", "any"].contains(&ci.submit_after_fixes_mode.as_str()) {
            self.err(
                POLICY,
                &kv("submit_after_fixes_mode", &ci.submit_after_fixes_mode),
                format!("[ci].submit_after_fixes_mode: {:?} is not \"all\" or \"any\"", ci.submit_after_fixes_mode),
            );
        }
        // The push guard (D-82), checked with sample values: the ref_template rendered for a sample
        // train and sha, and the command with the same values. A refused push cannot run at all.
        let sample_sha = "0123456789abcdef0123456789abcdef01234567";
        let base_vals = [
            ("train", "train/sample".to_string()),
            ("train_short", "sample".to_string()),
            ("sha", sample_sha.to_string()),
            ("sha12", sample_sha[..12].to_string()),
            ("base", sample_sha.to_string()),
            ("run_id", "1".to_string()),
        ];
        let reference = ci_fill(&ci.ref_template, &base_vals);
        if !ci.ref_template.trim().is_empty() && !ci_destination_allowed(&reference) {
            self.err(
                POLICY,
                &kv("ref_template", &ci.ref_template),
                format!("[ci].ref_template renders {reference:?}, not a ci/ branch or a v*-test* tag"),
            );
        }
        if ci.remote.trim() == "origin" {
            self.err(POLICY, &kv("remote", &ci.remote), "[ci].remote is origin; pushes must go to a non-origin remote".to_string());
        }
        if !ci.command.is_empty() {
            let mut vals = base_vals.to_vec();
            vals.push(("remote_ref", reference.clone()));
            let argv: Vec<String> = ci.command.iter().map(|a| ci_fill(a, &vals)).collect();
            if let Some(why) = ci_argv_refusal(ci, &argv, &reference) {
                self.err(POLICY, &kv("command", &ci.command.join(" ")), format!("[ci].command refused: {why}"));
            }
        }
    }

    /// `[notify.targets]`, `[actions]` (DESIGN-ROLES §10.5, §10.9).
    fn notices(&mut self) {
        let set = self.set;
        let f = &set.policy;
        let today = Utc::now().date_naive();
        self.unique(POLICY, "notify target name", "name", f.notify.targets.iter().map(|t| t.name.as_str()));
        for t in &f.notify.targets {
            let n = kv("name", &t.name);
            let who = format!("notify target '{}'", t.name);
            if t.command.is_empty() {
                self.err(POLICY, &n, format!("{who}: command is empty"));
            }
            if t.events.is_empty() {
                self.err(POLICY, &n, format!("{who}: events is empty"));
            }
            for e in &t.events {
                if !NOTIFY_CATEGORIES.contains(&e.as_str()) {
                    self.err(POLICY, &kv("events", e), format!("{who}: event '{e}' is not one of {}", NOTIFY_CATEGORIES.join(", ")));
                }
            }
        }
        const TRAIN_ACTIONS: &[&str] = &["rerun-gate", "drop-member", "promote-request", "bisect", "repair-queue"];
        let actions = &f.actions;
        for a in &actions.train {
            if !TRAIN_ACTIONS.contains(&a.as_str()) {
                self.err(POLICY, &kv("train", a), format!("actions.train: '{a}' is not one of {}", TRAIN_ACTIONS.join(", ")));
            }
        }
        if !actions.train.is_empty() {
            if actions.owner_note.trim().is_empty() {
                self.err(POLICY, &["[actions]".to_string()], "actions: train actions need an owner_note");
            }
            match &actions.expires {
                None => self.err(POLICY, &["[actions]".to_string()], "actions: train actions need an expires date"),
                Some(d) => match NaiveDate::parse_from_str(d, "%Y-%m-%d") {
                    Err(e) => self.err(POLICY, &kv("expires", d), format!("actions.expires '{d}' is not YYYY-MM-DD: {e}")),
                    Ok(date) if date < today => self.warn(format!("train actions expired on {d}; they are refused")),
                    Ok(_) => {}
                },
            }
        }
    }

    fn schedule(&mut self) {
        let set = self.set;
        let f = &set.schedule;
        if let Some(q) = &f.quiet_hours {
            if let Err(e) = parse_hhmm(&q.from) {
                self.err(SCHEDULE, &kv("from", &q.from), format!("quiet_hours.from: {e}"));
            }
            if let Err(e) = parse_hhmm(&q.to) {
                self.err(SCHEDULE, &kv("to", &q.to), format!("quiet_hours.to: {e}"));
            }
            if let Err(e) = parse_zone(&q.tz) {
                self.err(SCHEDULE, &kv("tz", &q.tz), format!("quiet_hours.tz: {e}"));
            }
            for u in &q.urgent {
                if !NOTIFY_CATEGORIES.contains(&u.as_str()) {
                    self.err(SCHEDULE, &kv("urgent", u), format!("quiet_hours.urgent: '{u}' is not one of {}", NOTIFY_CATEGORIES.join(", ")));
                }
            }
        }
        self.unique(SCHEDULE, "job name", "name", f.job.iter().map(|j| j.name.as_str()));
        for j in &f.job {
            let n = kv("name", &j.name);
            let who = format!("job '{}'", j.name);
            match (&j.every, &j.at) {
                (None, None) => self.err(SCHEDULE, &n, format!("{who}: needs exactly one of every or at")),
                (Some(_), Some(_)) => self.err(SCHEDULE, &n, format!("{who}: sets both every and at; choose one")),
                _ => {}
            }
            if let Some(every) = &j.every {
                if let Err(e) = parse_duration(every) {
                    self.err(SCHEDULE, &kv("every", every), format!("{who}: every: {e}"));
                }
            }
            if let Some(at) = &j.at {
                if let Err(e) = parse_hhmm(at) {
                    self.err(SCHEDULE, &kv("at", at), format!("{who}: at: {e}"));
                }
            }
            if let Err(e) = parse_days(&j.days) {
                self.err(SCHEDULE, &kv("days", &j.days), format!("{who}: days: {e}"));
            }
            if let Some(stage) = j.task.strip_prefix("stage:") {
                if set.stages.stage.iter().all(|s| s.name != stage) {
                    self.err(
                        SCHEDULE,
                        &n,
                        format!("{who}: task names stage '{stage}', which is not defined in stages.toml"),
                    );
                }
            } else if !JOB_TASKS.contains(&j.task.as_str()) {
                self.err(
                    SCHEDULE,
                    &n,
                    format!("{who}: task '{}' is not one of {} or stage:<name>", j.task, JOB_TASKS.join(", ")),
                );
            }
        }
    }

    /// `[resources]` btrfs floors (D-163): finite and not negative (0 turns one off).
    fn btrfs_floors(&mut self) {
        let r = &self.set.repo.resources;
        let n = lit("[resources]");
        for (key, v) in [("btrfs_metadata_floor_gb", r.btrfs_metadata_floor_gb), ("btrfs_unallocated_floor_gb", r.btrfs_unallocated_floor_gb)] {
            if !(v.is_finite() && v >= 0.0) {
                self.err(REPO, &n, format!("resources.{key} must be a finite number of 0 or more (0 turns it off)"));
            }
        }
    }

    /// `[resources]` network probe (D-176): with the gate on, at least one host, each `host:port`
    /// with a port of 1..=65535, and a probe interval of at least 10 s.
    fn network_probe(&mut self) {
        let r = &self.set.repo.resources;
        if !r.network_gate {
            return;
        }
        let n = lit("[resources]");
        if r.network_probe_hosts.is_empty() {
            self.err(REPO, &n, "resources.network_probe_hosts is empty while network_gate is on (set network_gate = false to turn the gate off)");
        }
        let bad: Vec<String> = r
            .network_probe_hosts
            .iter()
            .filter(|h| {
                !h.rsplit_once(':').is_some_and(|(name, port)| !name.trim().is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0))
            })
            .cloned()
            .collect();
        for h in bad {
            self.err(REPO, &n, format!("resources.network_probe_hosts: '{h}' is not host:port"));
        }
        if r.network_probe_every_s < 10 {
            self.err(REPO, &n, "resources.network_probe_every_s must be at least 10");
        }
    }

    /// `[worktree_gc]` (D-104): the ages, margin and build directory.
    fn worktree_gc(&mut self) {
        let g = &self.set.repo.worktree_gc;
        let n = lit("[worktree_gc]");
        if !(g.idle_hours.is_finite() && g.idle_hours >= 0.0) {
            self.err(REPO, &n, "worktree_gc.idle_hours must be a finite number of 0 or more");
        }
        if !(g.pressure_margin_gb.is_finite() && g.pressure_margin_gb >= 0.0) {
            self.err(REPO, &n, "worktree_gc.pressure_margin_gb must be a finite number of 0 or more");
        }
        if !(g.runs_keep_days.is_finite() && g.runs_keep_days >= 0.0) {
            self.err(REPO, &n, "worktree_gc.runs_keep_days must be a finite number of 0 or more");
        }
        if !(g.repair_trees_keep_hours.is_finite() && g.repair_trees_keep_hours >= 0.0) {
            self.err(REPO, &n, "worktree_gc.repair_trees_keep_hours must be a finite number of 0 or more");
        }
        if let Err(e) = parse_duration(&g.pressure_every) {
            self.err(REPO, &n, format!("worktree_gc.pressure_every: {e}"));
        }
        let b = std::path::Path::new(g.build_dir.trim());
        let plain = !g.build_dir.trim().is_empty()
            && b.is_relative()
            && b.components().all(|c| matches!(c, std::path::Component::Normal(_)));
        if !plain {
            self.err(REPO, &n, format!("worktree_gc.build_dir '{}' must be a relative path inside the worktree (no '..')", g.build_dir));
        }
    }

    /// `[build_pool]` (D-66): the pool's bounds. Absent table: nothing to check.
    fn build_pool(&mut self) {
        let Some(b) = &self.set.repo.build_pool else {
            return;
        };
        let n = lit("[build_pool]");
        if b.max_builds == 0 {
            self.err(REPO, &n, "build_pool.max_builds must be at least 1");
        }
        if b.max_jobs < b.max_builds {
            self.err(REPO, &n, format!("build_pool.max_jobs ({}) must be at least max_builds ({})", b.max_jobs, b.max_builds));
        }
        let room = b.max_jobs.saturating_sub(b.max_builds);
        if b.tokens > room {
            self.err(REPO, &n, format!("build_pool.tokens ({}) must not exceed max_jobs - max_builds ({room})", b.tokens));
        }
        if !(b.min_free_gb.is_finite() && b.min_free_gb >= 0.0) {
            self.err(REPO, &n, "build_pool.min_free_gb must be a finite number of 0 or more");
        }
        if !(b.reserve_gb_per_token.is_finite() && b.reserve_gb_per_token > 0.0) {
            self.err(REPO, &n, "build_pool.reserve_gb_per_token must be above zero");
        }
        if b.nice > 19 {
            self.err(REPO, &n, format!("build_pool.nice ({}) must be 0 to 19", b.nice));
        }
    }

    /// `[[pause_window]]` (D-66): names unique, times and zone parse, one of `date` or `days`, and
    /// every stop names something that exists. An enabled window whose date has passed is a warning.
    fn pause_windows(&mut self) {
        let set = self.set;
        let f = &set.schedule;
        self.unique(SCHEDULE, "pause_window name", "name", f.pause_window.iter().map(|p| p.name.as_str()));
        let today = Utc::now().date_naive();
        for p in &f.pause_window {
            let n = kv("name", &p.name);
            let who = format!("pause_window '{}'", p.name);
            if p.name.trim().is_empty() {
                self.err(SCHEDULE, &n, "pause_window: name must not be empty");
            }
            let from = parse_hhmm(&p.start);
            if let Err(e) = &from {
                self.err(SCHEDULE, &kv("start", &p.start), format!("{who}: start: {e}"));
            }
            let to = parse_hhmm(&p.end);
            if let Err(e) = &to {
                self.err(SCHEDULE, &kv("end", &p.end), format!("{who}: end: {e}"));
            }
            if let (Ok(a), Ok(b)) = (&from, &to) {
                if a == b {
                    self.err(SCHEDULE, &n, format!("{who}: start and end are equal"));
                }
            }
            if let Err(e) = parse_zone(&p.tz) {
                self.err(SCHEDULE, &kv("tz", &p.tz), format!("{who}: tz: {e}"));
            }
            match &p.date {
                Some(d) => {
                    if !p.days.trim().is_empty() {
                        self.err(SCHEDULE, &n, format!("{who}: sets both date and days; choose one"));
                    }
                    match NaiveDate::parse_from_str(d, "%Y-%m-%d") {
                        Err(e) => self.err(SCHEDULE, &kv("date", d), format!("{who}: date '{d}' is not YYYY-MM-DD: {e}")),
                        Ok(date) if p.enabled && date < today => self.warn(format!("pause_window {} expired on {d}", p.name)),
                        Ok(_) => {}
                    }
                }
                None => {
                    if let Err(e) = parse_days(&p.days) {
                        self.err(SCHEDULE, &kv("days", &p.days), format!("{who}: days: {e}"));
                    }
                }
            }
            if p.stops.is_empty() {
                self.err(SCHEDULE, &n, format!("{who}: stops must name at least one of dispatch, train, ci, schedule:<job>"));
            }
            for s in &p.stops {
                let known = match s.as_str() {
                    "dispatch" | "train" | "ci" => true,
                    other => other.strip_prefix("schedule:").is_some_and(|job| f.job.iter().any(|j| j.name == job)),
                };
                if !known {
                    self.err(
                        SCHEDULE,
                        &kv("stops", s),
                        format!("{who}: stop '{s}' is not dispatch, train, ci or schedule:<name of a [[job]]>"),
                    );
                }
            }
        }
    }

    /// A runner names exactly one of a pairing or a model, and both must exist.
    fn check_runner(&mut self, file: &str, needles: &[String], who: &str, runner: &Runner) {
        let set = self.set;
        match (&runner.pairing, &runner.model) {
            (None, None) => self.err(file, needles, format!("{who}: runner needs either pairing or model")),
            (Some(_), Some(_)) => {
                self.err(file, needles, format!("{who}: runner sets both pairing and model; choose one"));
            }
            _ => {}
        }
        if let Some(p) = &runner.pairing {
            if set.pairing(p).is_none() {
                self.err(file, needles, format!("{who}: pairing '{p}' is not defined in pairings.toml"));
            }
        }
        if let Some(m) = &runner.model {
            if set.model(m).is_none() {
                self.err(file, needles, format!("{who}: model '{m}' is not defined in providers.toml"));
            }
        }
    }

    fn agents(&mut self) {
        let set = self.set;
        self.unique(AGENTS, "agent name", "name", set.agents.agent.iter().map(|a| a.name.as_str()));
        for a in &set.agents.agent {
            let n = kv("name", &a.name);
            let who = format!("agent '{}'", a.name);
            self.check_runner(AGENTS, &n, &who, &a.runner);
            match &a.account {
                Some(acc) if set.account(acc).is_none() => {
                    self.err(AGENTS, &kv("account", acc), format!("{who}: account '{acc}' is not defined in accounts.toml"));
                }
                None if runner_models(set, &a.runner)
                    .iter()
                    .filter_map(|m| set.model_provider(m))
                    .any(|p| p.adapter == "claude") =>
                {
                    self.err(AGENTS, &n, format!("{who}: account is required for claude runners"));
                }
                _ => {}
            }
            if let Some(sb) = &a.sandbox {
                if set.sandbox(sb).is_none() {
                    self.err(AGENTS, &kv("sandbox", sb), format!("{who}: sandbox '{sb}' is not defined in sandboxes.toml"));
                }
            }
            self.unique(AGENTS, "subagent name", "name", a.subagent.iter().map(|s| s.name.as_str()));
            for s in &a.subagent {
                let sn = kv("name", &s.name);
                let swho = format!("{who} subagent '{}'", s.name);
                self.check_runner(AGENTS, &sn, &swho, &s.runner);
                if s.max_calls == 0 {
                    self.err(AGENTS, &sn, format!("{swho}: max_calls must be at least 1"));
                }
            }
        }
    }

    fn roles(&mut self) {
        let set = self.set;
        self.unique(ROLES, "role name", "name", set.roles.role.iter().map(|r| r.name.as_str()));
        for r in &set.roles.role {
            let n = kv("name", &r.name);
            let who = format!("role '{}'", r.name);
            for agent in &r.agents {
                if let Some(p) = agent.strip_prefix("pairing:") {
                    if set.pairing(p).is_none() {
                        let msg = format!("{who}: agent '{agent}' names pairing '{p}', which is not defined in pairings.toml");
                        self.err(ROLES, &quoted(agent), msg);
                    }
                } else if let Some(l) = agent.strip_prefix("lane:") {
                    if set.lane(l).is_none() {
                        let msg = format!("{who}: agent '{agent}' names lane '{l}', which is not defined in lanes.toml");
                        self.err(ROLES, &quoted(agent), msg);
                    }
                } else if set.agent(agent).is_none() {
                    self.err(ROLES, &quoted(agent), format!("{who}: agent '{agent}' is not defined in agents.toml"));
                }
            }
            if r.select == Select::Expr && r.select_expr.trim().is_empty() {
                self.err(ROLES, &n, format!("{who}: select = \"expr\" needs select_expr"));
            }
            if let Err(e) = parse_duration(&r.timeout) {
                self.err(ROLES, &kv("timeout", &r.timeout), format!("{who}: timeout: {e}"));
            }
            if r.max_rounds == Some(0) {
                self.err(ROLES, &n, format!("{who}: max_rounds must be at least 1"));
            }
            for tool in &r.read_tools {
                if !crate::config::roles::READ_GRANTABLE_TOOLS.contains(&tool.as_str()) {
                    let msg = format!(
                        "{who}: read_tools: '{tool}' cannot be granted (read-only tools only: {})",
                        crate::config::roles::READ_GRANTABLE_TOOLS.join(", ")
                    );
                    self.err(ROLES, &quoted(tool), msg);
                }
            }
            if let Some(sup) = &r.supervise {
                let key = n.clone();
                if r.kind != RoleKind::Supervise {
                    self.err(ROLES, &n, format!("{who}: [role.supervise] needs kind = \"supervise\""));
                }
                if let Err(e) = parse_duration(&sup.heartbeat) {
                    self.err(ROLES, &kv("heartbeat", &sup.heartbeat), format!("{who}: supervise.heartbeat: {e}"));
                }
                if sup.max_sessions == 0 {
                    self.err(ROLES, &key, format!("{who}: supervise.max_sessions must be at least 1"));
                }
                if sup.max_session_tokens == 0 {
                    self.err(ROLES, &key, format!("{who}: supervise.max_session_tokens must be at least 1"));
                }
                if sup.cost_ceiling_usd_per_day.is_nan() || sup.cost_ceiling_usd_per_day < 0.0 {
                    self.err(ROLES, &key, format!("{who}: supervise.cost_ceiling_usd_per_day must not be negative"));
                }
            }
        }
    }

    fn pipeline(&mut self) {
        let set = self.set;
        if set.sources.contains_key(PIPELINE) && set.pipeline.pipeline.is_none() {
            self.err(PIPELINE, &[], "pipeline.toml needs a [pipeline] table");
        }
        let steps: Vec<&str> = set.pipeline.step.iter().map(|s| s.name.as_str()).collect();
        if let Some(head) = &set.pipeline.pipeline {
            if head.name.trim().is_empty() {
                self.err(PIPELINE, &lit("[pipeline]"), "pipeline.name must not be empty");
            }
            for e in &head.entry {
                if !steps.contains(&e.as_str()) {
                    self.err(PIPELINE, &quoted(e), format!("pipeline entry '{e}' is not a declared step"));
                }
            }
        }
        self.unique(PIPELINE, "step name", "name", steps.iter().copied());
        for s in &set.pipeline.step {
            let who = format!("step '{}'", s.name);
            if set.role(&s.role).is_none() {
                let msg = format!("{who}: role '{}' is not defined in roles.toml", s.role);
                self.err(PIPELINE, &kv("role", &s.role), msg);
            }
            if let Some(l) = &s.lane {
                if set.lane(l).is_none() {
                    self.err(PIPELINE, &kv("lane", l), format!("{who}: lane '{l}' is not defined in lanes.toml"));
                }
            }
        }
        for t in &set.pipeline.trigger {
            let ok = t.on == "manual" || TRIGGER_PREFIXES.iter().any(|p| t.on.starts_with(p));
            if !ok {
                let msg = format!("trigger '{}' must be manual, schedule:<spec>, event:<name> or git:<pattern>", t.on);
                self.err(PIPELINE, &kv("on", &t.on), msg);
            }
            if let Some(step) = &t.step {
                let entry: &[String] = set.pipeline.pipeline.as_ref().map_or(&[], |h| h.entry.as_slice());
                let who = match t.submit.get("kind").and_then(toml::Value::as_str) {
                    Some(kind) => format!("trigger '{}' (kind '{kind}')", t.on),
                    None => format!("trigger '{}'", t.on),
                };
                if !steps.contains(&step.as_str()) {
                    let msg = format!("{who}: step '{step}' is not a declared step");
                    self.err(PIPELINE, &kv("step", step), msg);
                } else if !entry.iter().any(|e| e == step) {
                    let msg = format!("{who}: step '{step}' is not listed in [pipeline].entry");
                    self.err(PIPELINE, &kv("step", step), msg);
                }
            }
        }
        for (status, value) in &set.pipeline.status_map {
            let needles = kv(status, value);
            match StatusMap::parse_entry(status, value) {
                Err(e) => self.err(PIPELINE, &needles, e),
                Ok((_, step, _)) => {
                    if !steps.contains(&step.as_str()) && !PSEUDO_STEPS.contains(&step.as_str()) {
                        let msg = format!(
                            "status_map '{status}': step '{step}' is not a declared step or pseudo-step ({})",
                            PSEUDO_STEPS.join(", ")
                        );
                        self.err(PIPELINE, &needles, msg);
                    }
                }
            }
        }
    }

    fn sandboxes(&mut self) {
        let set = self.set;
        self.unique(SANDBOXES, "sandbox name", "name", set.sandboxes.sandbox.iter().map(|s| s.name.as_str()));
        for s in &set.sandboxes.sandbox {
            let who = format!("sandbox '{}'", s.name);
            if !BACKENDS.contains(&s.backend.as_str()) {
                let msg = format!("{who}: backend '{}' is not one of {}", s.backend, BACKENDS.join(", "));
                self.err(SANDBOXES, &kv("backend", &s.backend), msg);
            }
            if !WORKTREE_MODES.contains(&s.worktree.mode.as_str()) {
                let msg = format!("{who}: worktree.mode '{}' is not one of {}", s.worktree.mode, WORKTREE_MODES.join(", "));
                self.err(SANDBOXES, &kv("mode", &s.worktree.mode), msg);
            }
            if !WORKTREE_FROM.contains(&s.worktree.from.as_str()) {
                let msg = format!("{who}: worktree.from '{}' is not one of {}", s.worktree.from, WORKTREE_FROM.join(", "));
                self.err(SANDBOXES, &kv("from", &s.worktree.from), msg);
            }
            let net_ok = NET_MODES.contains(&s.net.as_str()) || s.net.starts_with("allowlist:");
            if !net_ok {
                let msg = format!("{who}: net '{}' is not deny, loopback, allow or allowlist:[...]", s.net);
                self.err(SANDBOXES, &kv("net", &s.net), msg);
            }
        }
    }

    /// Roles-model checks: the step graph, the role and agent files, the engines and the lanes.
    /// Not run for the classic default (see [`validate`]); a unit test runs them on the embedded
    /// classic.
    fn check_role_pipeline(&mut self) {
        self.pipeline_graph();
        self.role_checks();
        self.agent_checks();
        self.prompt_templates();
        self.served_warnings();
    }

    /// Prompt templates (D-31): every prompt file a role, agent or subagent names, and every
    /// step's `prompt_extra`, is rendered in strict mode against the synthetic context of each
    /// role that uses it. A syntax error or an unknown variable is reported in the file that names
    /// the prompt, with the prompt's path and line in the message. A prompt file that cannot be
    /// read is left to [`Checker::prompt_files`], which already reports it.
    fn prompt_templates(&mut self) {
        let set = self.set;
        // (role, agent) pairs to render against. An agent no role names is rendered once, against
        // the first role, so its files are still checked.
        let mut pairs: Vec<(String, String)> = Vec::new();
        for r in &set.roles.role {
            if r.agents.is_empty() {
                pairs.push((r.name.clone(), String::new()));
            }
            for a in &r.agents {
                pairs.push((r.name.clone(), a.clone()));
            }
        }
        if let Some(first) = set.roles.role.first() {
            for a in &set.agents.agent {
                if !set.roles.role.iter().any(|r| r.agents.contains(&a.name)) {
                    pairs.push((first.name.clone(), a.name.clone()));
                }
            }
        }

        let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
        for (role, agent) in &pairs {
            let ctx = PromptContext::sample(set, role, None, agent);
            let mut files: Vec<(&str, String)> = Vec::new();
            if let Some(r) = set.role(role) {
                files.extend(r.prompt.0.iter().map(|p| (ROLES, p.clone())));
                for paths in r.prompt_by_adapter.values() {
                    files.extend(paths.0.iter().map(|p| (ROLES, p.clone())));
                }
            }
            if let Some(a) = set.agent_view(agent) {
                files.extend(a.prompt.0.iter().map(|p| (AGENTS, p.clone())));
                for s in &a.subagent {
                    files.extend(s.prompt.0.iter().map(|p| (AGENTS, p.clone())));
                }
            }
            for (file, path) in files {
                let Ok(text) = std::fs::read_to_string(set.dir.join(&path)) else {
                    continue;
                };
                if let Err(msg) = crate::prompt::render_one(&path, &text, &ctx, Some(&set.dir)) {
                    if seen.insert((file.to_string(), path.clone(), msg.clone())) {
                        self.err(file, &quoted(&path), format!("template error in {path}: {msg}"));
                    }
                }
            }
        }

        // A duet prompt is rendered with the `duet` object of a duet turn (D-61), set to every key.
        for a in &set.agents.agent {
            let mut ctx = PromptContext::sample(set, "", None, &a.name);
            ctx.duet = crate::prompt::duet_sample();
            for (key, path) in a.duet_prompts.entries() {
                let Ok(text) = std::fs::read_to_string(set.dir.join(path)) else {
                    continue;
                };
                if let Err(msg) = crate::prompt::render_one(path, &text, &ctx, Some(&set.dir)) {
                    let who = format!("agent `{}` duet_prompts.{key}", a.name);
                    self.err(AGENTS, &quoted(path), format!("template error in {who}: {msg}"));
                }
            }
        }

        for step in &set.pipeline.step {
            if step.prompt_extra.trim().is_empty() {
                continue;
            }
            let agent = set.role(&step.role).and_then(|r| r.agents.first().cloned()).unwrap_or_default();
            let ctx = PromptContext::sample(set, &step.role, Some(&step.name), &agent);
            if let Err(msg) = crate::prompt::render_one("step:prompt_extra", &step.prompt_extra, &ctx, Some(&set.dir)) {
                let who = format!("step '{}' prompt_extra", step.name);
                self.err(PIPELINE, &kv("name", &step.name), format!("template error in {who}: {msg}"));
            }
        }
    }

    /// Whether a `next` or `else` target is a step or a terminal (`complete`, `drop`, `fail`,
    /// `hold` or `hold:<reason>`).
    fn is_target(&self, target: &str) -> bool {
        self.set.pipeline.step.iter().any(|s| s.name == target)
            || TERMINALS.contains(&target)
            || target.strip_prefix("hold:").is_some_and(|reason| !reason.trim().is_empty())
    }

    /// The step graph (DESIGN-ROLES §4.1 to §4.4): targets, gates, outcome coverage, reachability
    /// from the entry, and loops that have a bound.
    fn pipeline_graph(&mut self) {
        let set = self.set;
        let steps = &set.pipeline.step;
        if let Some(head) = &set.pipeline.pipeline {
            if head.entry.is_empty() {
                let msg = "pipeline entry is empty: name at least one step a unit may start at";
                self.err(PIPELINE, &lit("[pipeline]"), msg);
            }
        }
        for s in steps {
            let who = format!("step `{}`", s.name);
            for (outcome, target) in &s.next {
                if !self.is_target(target) {
                    let msg = format!(
                        "{who}: next target `{target}` for outcome `{outcome}` is not a step, complete, drop, fail, hold or hold:<reason>"
                    );
                    self.err(PIPELINE, &kv(outcome, target), msg);
                }
            }
            if !s.r#else.is_empty() && !self.is_target(&s.r#else) {
                let msg = format!("{who}: else target `{}` is not a step, complete, drop, fail, hold or hold:<reason>", s.r#else);
                self.err(PIPELINE, &kv("else", &s.r#else), msg);
            }
            if !s.when.trim().is_empty() {
                if s.r#else.trim().is_empty() {
                    let msg = format!("{who}: when needs else, because a gate needs a false branch");
                    self.err(PIPELINE, &kv("when", &s.when), msg);
                }
                self.check_expr(PIPELINE, &kv("when", &s.when), &format!("{who}: when"), &s.when);
            }
            if !JOINS.contains(&s.join.as_str()) {
                let msg = format!("{who}: join `{}` is not one of \"\" or all-children", s.join);
                self.err(PIPELINE, &kv("join", &s.join), msg);
            }
            let Some(role) = set.role(&s.role) else { continue };
            let outcomes = set.role_outcomes(role);
            if !s.next.contains_key("*") {
                for o in outcomes.iter().filter(|o| !s.next.contains_key(o.as_str())) {
                    let msg = format!("{who}: outcome `{o}` of role `{}` has no route in next (add it, or use \"*\")", role.name);
                    self.err(PIPELINE, &kv("name", &s.name), msg);
                }
            }
            for (key, target) in &s.next {
                // Targets of reserved keys were checked by `is_target` above; only the key is exempt.
                if RESERVED_NEXT_KEYS.contains(&key.as_str()) || outcomes.iter().any(|o| o == key) {
                    continue;
                }
                let msg = format!(
                    "{who}: outcome `{key}` is not declared by role `{}` (declares: {})",
                    role.name,
                    outcomes.join(", ")
                );
                self.err(PIPELINE, &kv(key, target), msg);
            }
        }

        if let Some(head) = &set.pipeline.pipeline {
            if !head.entry.is_empty() {
                let by_name: BTreeMap<&str, &Step> = steps.iter().map(|s| (s.name.as_str(), s)).collect();
                let mut seen: BTreeSet<&str> = BTreeSet::new();
                let mut stack: Vec<&str> =
                    head.entry.iter().map(String::as_str).filter(|e| by_name.contains_key(e)).collect();
                while let Some(node) = stack.pop() {
                    if !seen.insert(node) {
                        continue;
                    }
                    if let Some(&step) = by_name.get(node) {
                        stack.extend(step_edges(step).into_iter().filter(|t| by_name.contains_key(t)));
                    }
                }
                for s in steps.iter().filter(|s| !seen.contains(s.name.as_str())) {
                    let msg = format!("step `{}` is unreachable from entry", s.name);
                    self.err(PIPELINE, &kv("name", &s.name), msg);
                }
            }
        }

        // A cycle with no bounded step lies wholly among the unbounded steps, so search only those.
        let by_name: BTreeMap<&str, &Step> = steps.iter().map(|s| (s.name.as_str(), s)).collect();
        let free: BTreeSet<&str> = steps.iter().filter(|s| !bounded(s)).map(|s| s.name.as_str()).collect();
        let mut done: BTreeSet<&str> = BTreeSet::new();
        let mut cycles: Vec<Vec<&str>> = Vec::new();
        for &name in &free {
            free_cycles(name, &by_name, &free, &mut Vec::new(), &mut done, &mut cycles);
        }
        for cycle in cycles {
            let first = cycle[0];
            let msg = format!("loop {} -> {first} has no max_rounds or budget", cycle.join(" -> "));
            self.err(PIPELINE, &kv("name", first), msg);
        }
    }

    /// Per-role checks: the engine, a command, a human role with no agents, a generic role with
    /// an agent, the `input` and `select_expr` expressions, prompt files and the output schema.
    fn role_checks(&mut self) {
        let set = self.set;
        for r in &set.roles.role {
            let who = format!("role `{}`", r.name);
            // A human role has no engine: `engine = ""` says so (the default engine is generic).
            let no_engine = r.kind == RoleKind::Human && r.engine.is_empty();
            if !(no_engine || ENGINES.contains(&r.engine.as_str()) || r.engine.starts_with("internal:")) {
                let msg = format!(
                    "{who}: engine `{}` is not generic, builtin:fix, builtin:review, builtin:diagnose, command or internal:<name>",
                    r.engine
                );
                self.err(ROLES, &kv("engine", &r.engine), msg);
            }
            if r.engine == "command" && r.command.iter().all(|a| a.trim().is_empty()) {
                let msg = format!("{who}: engine `command` needs a non-empty command");
                self.err(ROLES, &kv("engine", "command"), msg);
            }
            if r.kind == RoleKind::Human && !r.agents.is_empty() {
                let msg = format!("{who}: kind human must have no agents (a person resolves it)");
                self.err(ROLES, &kv("kind", "human"), msg);
            }
            if r.kind == RoleKind::Human && !r.engine.is_empty() {
                let msg = format!("{who}: kind human needs no engine; set engine = \"\"");
                self.err(ROLES, &kv("kind", "human"), msg);
            }
            if r.kind == RoleKind::Check && !(r.engine == "command" || r.engine.starts_with("internal:")) {
                let msg = format!("{who}: kind check needs engine internal:<name> or command");
                self.err(ROLES, &kv("kind", "check"), msg);
            }
            if r.kind == RoleKind::Check {
                if let Some(name) = r.engine.strip_prefix("internal:") {
                    if !CHECK_ENGINES.contains(&name) {
                        let msg = format!(
                            "{who}: kind check runs internal:submit_check, internal:negctl or internal:score (not internal:{name})"
                        );
                        self.err(ROLES, &kv("engine", &r.engine), msg);
                    }
                }
            }
            if r.kind == RoleKind::Human && r.declared_outcomes().iter().any(|o| o.trim().is_empty()) {
                let msg = format!("{who}: kind human needs outcome names (the default is resolved)");
                self.err(ROLES, &kv("kind", "human"), msg);
            }
            for check in &r.checks {
                if !KNOWN_CHECKS.contains(&check.as_str()) {
                    let msg = format!("{who}: unknown check `{check}` (known: {})", KNOWN_CHECKS.join(", "));
                    self.err(ROLES, &quoted(check), msg);
                }
            }
            if r.engine == "generic" && r.agents.is_empty() {
                let serving: Vec<&Lane> = set.lanes.lane.iter().filter(|l| set.lane_roles(l).contains(&r.name)).collect();
                let has_runner = |l: &Lane| l.runner.as_ref().is_some_and(|r| r.pairing.is_some() || r.model.is_some());
                if serving.is_empty() || !serving.iter().all(|&l| has_runner(l)) {
                    let msg = format!("{who}: engine generic needs at least one agent");
                    self.err(ROLES, &kv("name", &r.name), msg);
                } else {
                    self.warn(format!("role {} gets its agent from lane runners", r.name));
                }
            }
            if !r.input.trim().is_empty() {
                self.check_expr(ROLES, &kv("input", &r.input), &format!("{who}: input"), &r.input);
            }
            if !r.select_expr.trim().is_empty() {
                let needles = kv("select_expr", &r.select_expr);
                self.check_expr(ROLES, &needles, &format!("{who}: select_expr"), &r.select_expr);
            }
            self.prompt_files(ROLES, &who, &r.prompt.0);
            for paths in r.prompt_by_adapter.values() {
                self.prompt_files(ROLES, &who, &paths.0);
            }
            if !r.output.trim().is_empty() {
                for msg in self.schema_problems(&who, &r.output) {
                    self.err(ROLES, &kv("output", &r.output), msg);
                }
            }
        }
    }

    /// Per-agent checks: the prompt files of each agent and subagent, and each subagent's `when`.
    fn agent_checks(&mut self) {
        let set = self.set;
        for a in &set.agents.agent {
            let who = format!("agent `{}`", a.name);
            self.prompt_files(AGENTS, &who, &a.prompt.0);
            self.prompt_files(AGENTS, &format!("{who} duet_prompts"), &a.duet_prompts.paths());
            for s in &a.subagent {
                let swho = format!("{who} subagent `{}`", s.name);
                self.prompt_files(AGENTS, &swho, &s.prompt.0);
                if !s.when.trim().is_empty() {
                    self.check_expr(AGENTS, &kv("when", &s.when), &format!("{swho}: when"), &s.when);
                }
            }
        }
    }

    /// Each listed prompt path, relative to the config directory, must be an existing file.
    fn prompt_files(&mut self, file: &str, who: &str, paths: &[String]) {
        for p in paths {
            if !self.set.dir.join(p).is_file() {
                self.err(file, &quoted(p), format!("{who}: prompt file `{p}` not found"));
            }
        }
    }

    /// Problems with a role's output schema: missing, not JSON, or using a keyword or `$ref` the
    /// in-house validator does not support (`jsonschema::check_schema`). Each message carries the
    /// schema path.
    fn schema_problems(&self, who: &str, rel: &str) -> Vec<String> {
        let path = self.set.dir.join(rel);
        if !path.is_file() {
            return vec![format!("{who}: output schema `{rel}` not found")];
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => return vec![format!("{who}: output schema `{rel}` cannot be read: {e}")],
        };
        let schema: serde_json::Value = match serde_json::from_str(&text) {
            Ok(schema) => schema,
            Err(e) => return vec![format!("{who}: output schema `{rel}` is not JSON: {e}")],
        };
        match jsonschema::check_schema(&schema) {
            Ok(()) => Vec::new(),
            Err(errs) => errs.into_iter().map(|e| format!("{who}: output schema `{rel}`: {e}")).collect(),
        }
    }

    /// Warnings: a work, review, scan, decide or integrate role that no enabled lane serves.
    fn served_warnings(&mut self) {
        let set = self.set;
        let kinds = [RoleKind::Work, RoleKind::Review, RoleKind::Scan, RoleKind::Decide, RoleKind::Integrate];
        for r in set.roles.role.iter().filter(|r| kinds.contains(&r.kind)) {
            let served = set.lanes.lane.iter().any(|l| l.enabled && set.lane_roles(l).contains(&r.name));
            if !served {
                self.warn(format!("role {} is not served by any enabled lane", r.name));
            }
        }
    }

    /// Warnings about isolation: an agent with no sandbox and not `unsandboxed`, and a sandbox
    /// whose backend is `none`.
    /// flows.toml (D-86): the flow must compile and every law must hold. A broken law is an error
    /// and carries the shortest run that breaks it, so a config with contradictory rules does not load.
    fn flows(&mut self) {
        const FLOWS: &str = crate::config::FLOW_FILE;
        let file = &self.set.flows;
        if file.is_empty() {
            return;
        }
        let model = match crate::prove::Model::compile(file) {
            Ok(m) => m,
            Err(errs) => {
                for e in errs {
                    self.err(FLOWS, &[], e);
                }
                return;
            }
        };
        let model = match crate::prove::drive::Drive::compile(file, model) {
            Ok(drive) => {
                let set = self.set;
                let expect = drive.expectations(&|step| {
                    let role = set.role(&set.step(step)?.role)?;
                    Some(role.declared_outcomes())
                });
                if drive.mode == crate::prove::drive::Mode::On {
                    let routes: Vec<(String, String, String)> = set
                        .pipeline
                        .step
                        .iter()
                        .flat_map(|st| st.next.iter().filter(|(o, _)| !matches!(o.as_str(), "*" | "exhausted")).map(|(o, t)| (st.name.clone(), o.clone(), t.clone())))
                        .collect();
                    for msg in drive.agreement(&routes) {
                        self.err(FLOWS, &[], msg);
                    }
                }
                drive.model.with_expect(expect)
            }
            Err(errs) => {
                for e in errs {
                    self.err(FLOWS, &[], e);
                }
                return;
            }
        };
        let report = crate::prove::check(&model);
        for f in &report.findings {
            let mut msg = format!("{} [{}]: {}", f.law, f.check, f.message);
            for (i, s) in f.trace.iter().enumerate() {
                let who = if s.who.is_empty() { String::new() } else { format!(" ({})", s.who) };
                msg.push_str(&format!("\n    {}. {}{who}: {}", i + 1, s.rule, s.changes.join("; ")));
            }
            if !f.then.is_empty() {
                msg.push_str(&format!("\n    then: {}", f.then));
            }
            self.err(FLOWS, &kv("name", &f.law), msg);
        }
    }

    fn sandbox_warnings(&mut self) {
        let set = self.set;
        // An agent with no profile of its own runs in its model's provider jail (`[[provider]].sandbox`,
        // D-73), so only an agent whose provider has none is unisolated.
        let provider_jailed = |a: &crate::config::Agent| {
            let model = a.runner.model.clone().or_else(|| {
                let pairing = set.pairing(a.runner.pairing.as_deref()?)?;
                Some(set.profile(&pairing.lead)?.model.clone())
            });
            model.and_then(|m| set.model_provider(&m)).is_some_and(|p| p.sandbox.is_some())
        };
        for a in set.agents.agent.iter().filter(|a| a.sandbox.is_none() && !a.unsandboxed && !provider_jailed(a)) {
            self.warn(format!("agent {} has no sandbox profile", a.name));
        }
        for s in set.sandboxes.sandbox.iter().filter(|s| s.backend == "none") {
            self.warn(format!("sandbox {} has backend none, so it isolates nothing", s.name));
        }
    }

    /// Warnings that need the whole set: tiers no enabled lane uses, lanes naming tiers when
    /// none are defined, and CI jobs while CI is off.
    /// D-106 and D-107 warnings. An enabled work lane with no strength takes only un-promoted units;
    /// an enabled work lane whose model families every enabled review lane shares could never get an
    /// independent review.
    fn strength_and_family_warnings(&mut self) {
        let set = self.set;
        let serves = |lane: &Lane, kind: RoleKind| {
            set.lane_roles(lane).iter().filter_map(|r| set.role(r)).any(|r| r.kind == kind)
        };
        let work: Vec<&Lane> = set.lanes.lane.iter().filter(|l| l.enabled && serves(l, RoleKind::Work)).collect();
        let review: Vec<&Lane> = set
            .lanes
            .lane
            .iter()
            .filter(|l| l.enabled && serves(l, RoleKind::Review) && !serves(l, RoleKind::Work))
            .collect();
        for lane in &work {
            if set.lane_strength(lane).is_none() {
                self.warn(format!(
                    "lane {} has no strength (set `strength` on its models in providers.toml, or on its pairing): \
                     it takes only units that were never promoted (D-106)",
                    lane.name
                ));
            }
        }
        if review.is_empty() {
            return;
        }
        for lane in &work {
            let fams = set.lane_families(lane);
            if fams.is_empty() {
                continue;
            }
            // D-169: a review lane with review_fixers counts only when it lists this lane's fixer.
            let fixer = set.lane_fixer_model(lane);
            let admits = |r: &Lane| fixer.as_deref().is_none_or(|m| set.lane_admits_fixer(r, m));
            if review.iter().all(|r| !set.lane_review_families(r).is_disjoint(&fams) || !admits(r)) {
                let names: Vec<&str> = review.iter().map(|r| r.name.as_str()).collect();
                let fams: Vec<String> = fams.into_iter().collect();
                self.warn(format!(
                    "lane {}'s work could never be reviewed: every enabled review lane ({}) shares a model family \
                     with it ({}) or does not list its fixer in review_fixers; a reviewer is never the fixer's family (D-107, D-169)",
                    lane.name,
                    names.join(", "),
                    fams.join(", ")
                ));
            }
        }
    }

    fn cross_warnings(&mut self) {
        let set = self.set;
        // A supervise role's sessions are gated by the max_open of the lanes that serve it (D-47).
        for r in set.roles.role.iter().filter(|r| r.supervise.is_some()) {
            let max = r.supervise.as_ref().map_or(0, |s| s.max_sessions);
            for lane in set.lanes.lane.iter().filter(|l| l.enabled && l.roles.as_ref().is_some_and(|rs| rs.contains(&r.name))) {
                match lane.open_cap() {
                    None => self.warn(format!(
                        "lane {} has max_open 0 (unlimited), but supervise role {} allows max_sessions {max}",
                        lane.name, r.name
                    )),
                    Some(open) if open > max => self.warn(format!(
                        "lane {} may open {open} sessions, but supervise role {} allows max_sessions {max}",
                        lane.name, r.name
                    )),
                    Some(_) => {}
                }
            }
        }
        let tiers_defined = !set.tiers.tier.is_empty();
        if !tiers_defined {
            for lane in set.lanes.lane.iter().filter(|l| l.enabled) {
                for t in &lane.tiers {
                    self.warn(format!("lane {} lists tier {t} but tiers.toml defines no tiers", lane.name));
                }
            }
        }
        for t in &set.tiers.tier {
            let used = set.lanes.lane.iter().any(|l| l.enabled && l.tiers.contains(&t.name));
            if !used {
                self.warn(format!("tier {} has no enabled lane", t.name));
            }
        }
        if !set.policy.ci.enabled {
            for j in set.schedule.job.iter().filter(|j| j.enabled && j.task == "ci") {
                self.warn(format!("job {} runs ci but policy.ci.enabled is false", j.name));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use crate::config::{from_sources, ConfigError, ConfigSet};

    const REPO: &str = "[repo]\nname = \"zene\"\npath = \"/work/zene\"\n";

    const PROVIDERS: &str = "\
[[provider]]
name = \"claude\"
adapter = \"claude\"
default_account = \"personal\"

[[provider]]
name = \"opencode\"
adapter = \"opencode\"

[[model]]
id = \"opus\"
provider = \"claude\"
strength = 60.0

[[model]]
id = \"kimi\"
provider = \"opencode\"
strength = 40.0
slots_by_kind = { feature = 2, bug = 1 }

[[model.block]]
days = \"Mon-Fri\"
from = \"09:00\"
to = \"17:00\"
tz = \"UTC\"
";

    const ACCOUNTS: &str = "\
[[account]]
name = \"personal\"
provider = \"claude\"

[[account]]
name = \"work\"
provider = \"claude\"

[[failover]]
from = \"personal\"
to = \"work\"
";

    const PAIRINGS: &str = "\
[profile.lead-opus]
model = \"opus\"
effort = \"high\"

[profile.worker-kimi]
model = \"kimi\"

[pairing.duet]
lead = \"lead-opus\"
worker = \"worker-kimi\"
";

    const LANES: &str = "\
[[lane]]
name = \"f-duet\"
runner = { pairing = \"duet\" }
account = \"personal\"
tiers = [\"medium\"]

[[lane]]
name = \"b-kimi\"
kind = \"bug\"
runner = { model = \"kimi\" }
tiers = [\"medium\"]
";

    const TIERS: &str = "\
[[tier]]
name = \"medium\"
lanes = [\"f-duet\", \"b-kimi\"]

[ladder]
feature = [\"medium\", \"human\"]
bug = [\"medium\", \"defer\"]
doctor = [\"human\"]
";

    const POLICY: &str = r#"[global]
max_concurrent = 3
tick = "15s"
reserved = { feature = 1 }

[review]
evidence_regex = '(?i)exit \d+'

[[policy]]
name = "kimi-off-at-night"
effect = "block"
when = 'time.hour >= 22'
blocks = { lanes = ["b-kimi"] }
"#;

    const SCHEDULE: &str = "\
[[job]]
name = \"dispatch\"
task = \"dispatch\"
every = \"5m\"

[[job]]
name = \"digest\"
task = \"digest\"
at = \"09:00\"
days = \"Mon-Fri\"
";

    /// The valid base set, with `overrides` replacing or adding whole files.
    fn sources(overrides: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut s: BTreeMap<String, String> = [
            ("repo.toml", REPO),
            ("providers.toml", PROVIDERS),
            ("accounts.toml", ACCOUNTS),
            ("pairings.toml", PAIRINGS),
            ("lanes.toml", LANES),
            ("tiers.toml", TIERS),
            ("policy.toml", POLICY),
            ("schedule.toml", SCHEDULE),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        for (k, v) in overrides {
            s.insert(k.to_string(), v.to_string());
        }
        s
    }

    fn load(overrides: &[(&str, &str)]) -> Result<ConfigSet, Vec<ConfigError>> {
        from_sources(Path::new("."), &sources(overrides))
    }

    fn errors(overrides: &[(&str, &str)]) -> Vec<ConfigError> {
        load(overrides).expect_err("expected validation errors")
    }

    /// Asserts that one error in `file` mentions `needle` and has a line, and returns that line.
    fn assert_error(errs: &[ConfigError], file: &str, needle: &str) -> usize {
        let hit = errs
            .iter()
            .find(|e| e.file == file && e.message.contains(needle))
            .unwrap_or_else(|| panic!("no {file} error mentioning {needle:?} in {errs:#?}"));
        assert!(hit.line > 0, "{hit:?}");
        hit.line
    }

    #[test]
    fn valid_set_loads_with_no_errors_or_warnings() {
        let set = load(&[]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.warnings.is_empty(), "{:?}", set.warnings);
        assert_eq!(set.lanes.lane.len(), 2);
    }

    /// The providers.toml messages for `providers` (other files' errors are not this test's concern).
    fn provider_messages(providers: &str) -> Vec<String> {
        match load(&[("providers.toml", providers)]) {
            Ok(_) => Vec::new(),
            Err(errs) => errs.into_iter().filter(|e| e.file == "providers.toml").map(|e| e.message).collect(),
        }
    }

    #[test]
    fn clef_provider_keys_are_validated() {
        let clef = |extra: &str| format!("[[provider]]\nname = \"ollama-local\"\nadapter = \"clef\"\n{extra}\n");
        let has = |msgs: &[String], needle: &str| msgs.iter().any(|m| m.contains(needle));

        assert!(provider_messages(&clef("url = \"http://127.0.0.1:11434/v1/systemone\"\nretries = 4\nretry_backoff_s = 3\ntimeout_s = 300")).is_empty());
        let remote = clef("url = \"http://10.0.0.5:11434/v1/systemone\"");
        assert!(has(&provider_messages(&remote), "is not loopback"));
        let allowed = clef("url = \"http://10.0.0.5:11434/v1/systemone\"\nallow_remote = true");
        assert!(provider_messages(&allowed).is_empty());
        assert!(has(&provider_messages(&clef("url = \"https://127.0.0.1/v1\"")), "https is not supported"));
        assert!(has(&provider_messages(&clef("retries = 0")), "retries must be at least 1"));
        assert!(has(&provider_messages(&clef("timeout_s = 0")), "timeout_s must be at least 1"));
        assert!(has(&provider_messages(&clef("retry_backoff_s = -1.0")), "retry_backoff_s must be"));
        assert!(has(&provider_messages(&clef("command = [\"clef-run\"]")), "takes no command"));
        let other = "[[provider]]\nname = \"zen\"\nadapter = \"opencode\"\ncommand = [\"opencode\", \"run\"]\nurl = \"http://127.0.0.1:1/\"\n";
        assert!(has(&provider_messages(other), "apply only to adapter clef"));
    }

    const WORKTREE_RW: &str = "\
[[sandbox]]
name = \"worktree-rw\"
backend = \"bwrap\"
fs.write = [\"{worktree}\", \"{run_dir}\", \"{tmp}\"]
net = \"deny\"
";

    #[test]
    fn after_promote_is_validated() {
        let ok = format!("{REPO}\n[train]\nafter_promote = [\"pin\", \"--train\", \"{{base}}\", \"{{sha}}\", \"{{worktree}}\"]\nafter_promote_timeout = \"10m\"\n");
        assert!(load(&[("repo.toml", &ok)]).is_ok(), "{:?}", errors(&[("repo.toml", &ok)]));
        let empty = format!("{REPO}\n[train]\nafter_promote = []\n");
        assert_error(&errors(&[("repo.toml", &empty)]), "repo.toml", "must not be an empty list");
        let blank = format!("{REPO}\n[train]\nafter_promote = [\" \", \"x\"]\n");
        assert_error(&errors(&[("repo.toml", &blank)]), "repo.toml", "the program");
        let unknown = format!("{REPO}\n[train]\nafter_promote = [\"pin\", \"{{train}}\"]\n");
        assert_error(&errors(&[("repo.toml", &unknown)]), "repo.toml", "unknown placeholder '{train}'");
        let zero = format!("{REPO}\n[train]\nafter_promote_timeout = \"0s\"\n");
        assert_error(&errors(&[("repo.toml", &zero)]), "repo.toml", "must be above zero");
        let bad = format!("{REPO}\n[train]\nafter_promote_timeout = \"soon\"\n");
        assert_error(&errors(&[("repo.toml", &bad)]), "repo.toml", "after_promote_timeout");
    }

    #[test]
    fn repair_enabled_without_a_sandbox_is_an_error() {
        let repo = format!("{REPO}\n[repair]\nenabled = true\n");
        let errs = errors(&[("repo.toml", &repo)]);
        assert_error(&errs, "repo.toml", "needs sandbox");
    }

    #[test]
    fn repair_sandbox_must_name_a_profile() {
        let repo = format!("{REPO}\n[repair]\nenabled = false\nsandbox = \"nope\"\n");
        let errs = errors(&[("repo.toml", &repo), ("sandboxes.toml", WORKTREE_RW)]);
        assert_error(&errs, "repo.toml", "is not a profile in sandboxes.toml");
    }

    #[test]
    fn repair_sandbox_must_write_the_worktree_under_bwrap() {
        let repo = format!("{REPO}\n[repair]\nenabled = true\nsandbox = \"worktree-rw\"\n");
        let no_worktree = WORKTREE_RW.replace("\"{worktree}\", ", "");
        let errs = errors(&[("repo.toml", &repo), ("sandboxes.toml", &no_worktree)]);
        assert_error(&errs, "repo.toml", "must write {worktree}");
        let no_jail = WORKTREE_RW.replace("backend = \"bwrap\"", "backend = \"none\"");
        let errs = errors(&[("repo.toml", &repo), ("sandboxes.toml", &no_jail)]);
        assert_error(&errs, "repo.toml", "backend must be bwrap");
    }

    #[test]
    fn repair_enabled_under_a_writable_profile_loads() {
        let repo = format!("{REPO}\n[repair]\nenabled = true\nsandbox = \"worktree-rw\"\n");
        assert!(load(&[("repo.toml", &repo), ("sandboxes.toml", WORKTREE_RW)]).is_ok());
    }

    #[test]
    fn repair_queue_is_a_declared_train_action() {
        let policy = format!("{POLICY}\n[actions]\ntrain = [\"repair-queue\"]\nowner_note = \"test\"\nexpires = \"2099-01-01\"\n");
        assert!(load(&[("policy.toml", &policy)]).is_ok(), "{:?}", errors(&[("policy.toml", &policy)]));
        let unknown = policy.replace("repair-queue", "repair-drop");
        let errs = errors(&[("policy.toml", &unknown)]);
        assert_error(&errs, "policy.toml", "is not one of");
    }

    #[test]
    fn lane_referencing_unknown_pairing_is_an_error() {
        let lanes = LANES.replace("pairing = \"duet\"", "pairing = \"nope\"");
        let errs = errors(&[("lanes.toml", &lanes)]);
        assert_error(&errs, "lanes.toml", "pairing 'nope'");
    }

    /// D-65: a pairing's `duet_prompts` names files that must exist, and each must render with every
    /// `duet` key set. A good template passes.
    #[test]
    fn pairing_duet_prompts_must_exist_and_render() {
        let dir = tempfile::tempdir().expect("config dir");
        std::fs::create_dir_all(dir.path().join("prompts")).expect("prompts dir");
        std::fs::write(dir.path().join("prompts/ok.md"), "PLAN {{ duet.brief }}").expect("good template");
        std::fs::write(dir.path().join("prompts/bad.md"), "REVIEW {{ nonexistent }}").expect("bad template");

        let with = |duet: &str| format!("{PAIRINGS}duet_prompts = {{ {duet} }}\n");
        let good = with("plan = \"prompts/ok.md\"");
        let set = from_sources(dir.path(), &sources(&[("pairings.toml", &good)])).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.pairing("duet").expect("pairing").duet_prompts.paths(), vec!["prompts/ok.md".to_string()]);

        let missing = with("plan = \"prompts/none.md\"");
        let errs = from_sources(dir.path(), &sources(&[("pairings.toml", &missing)])).expect_err("missing file");
        assert_error(&errs, "pairings.toml", "pairing 'duet' duet_prompts: prompt file `prompts/none.md` not found");

        let bad = with("review = \"prompts/bad.md\"");
        let errs = from_sources(dir.path(), &sources(&[("pairings.toml", &bad)])).expect_err("template error");
        assert_error(&errs, "pairings.toml", "template error in pairing 'duet' duet_prompts.review");
    }

    #[test]
    fn claude_lane_without_account_is_an_error() {
        let lanes = LANES.replace("account = \"personal\"\n", "");
        let errs = errors(&[("lanes.toml", &lanes)]);
        assert_error(&errs, "lanes.toml", "account is required for claude runners");
    }

    #[test]
    fn account_on_the_wrong_provider_is_an_error() {
        // b-kimi runs on opencode only, so a claude account cannot serve it.
        let lanes = LANES.replace(
            "runner = { model = \"kimi\" }",
            "runner = { model = \"kimi\" }\naccount = \"personal\"",
        );
        let errs = errors(&[("lanes.toml", &lanes)]);
        assert_error(&errs, "lanes.toml", "account 'personal' is on provider 'claude'");
    }

    #[test]
    fn failover_cycle_is_an_error() {
        let accounts = format!("{ACCOUNTS}\n[[failover]]\nfrom = \"work\"\nto = \"personal\"\n");
        let errs = errors(&[("accounts.toml", &accounts)]);
        assert_error(&errs, "accounts.toml", "closes a cycle");
    }

    #[test]
    fn ci_placeholders_outside_the_list_are_errors() {
        let policy = "[ci]\nenabled = false\nruns_command = [\"gh\", \"api\", \"x/{shah}\"]\nref_template = \"ci/{train}-{run_id}\"\n".to_string();
        let errs = errors(&[("policy.toml", &policy)]);
        assert_error(&errs, "policy.toml", "unknown placeholder {shah}");
        assert_error(&errs, "policy.toml", "ref_template: unknown placeholder {run_id}");
    }

    #[test]
    fn ci_with_known_placeholders_loads() {
        let policy = "[ci]\nenabled = false\ncommand = [\"git\", \"push\", \"product\", \"HEAD:refs/heads/{remote_ref}\"]\n".to_string();
        let set = load(&[("policy.toml", &policy)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.ci.command.len(), 4);
    }

    #[test]
    fn ci_push_guard_refuses_bad_commands_and_refs_at_config_check() {
        let push = "[ci]\nenabled = false\ncommand = [\"git\", \"push\", \"product\", \"HEAD:refs/heads/{remote_ref}\"]\nref_template = \"main\"\n";
        let errs = errors(&[("policy.toml", push)]);
        assert_error(&errs, "policy.toml", "ref_template renders \"main\"");
        assert_error(&errs, "policy.toml", "[ci].command refused");
        let force = "[ci]\nenabled = false\ncommand = [\"git\", \"push\", \"--force\", \"product\", \"HEAD:refs/heads/{remote_ref}\"]\n";
        assert_error(&errors(&[("policy.toml", force)]), "policy.toml", "forced push");
        let origin = "[ci]\nenabled = false\nremote = \"origin\"\ncommand = [\"git\", \"push\", \"origin\", \"HEAD:refs/heads/{remote_ref}\"]\n";
        assert_error(&errors(&[("policy.toml", origin)]), "policy.toml", "origin");
    }

    #[test]
    fn ci_push_on_takes_only_promoted_and_candidate() {
        let bad = "[ci]\nenabled = false\npush_on = [\"always\"]\n".to_string();
        assert_error(&errors(&[("policy.toml", &bad)]), "policy.toml", "push_on");
        let good = "[ci]\nenabled = false\npush_on = [\"promoted\", \"candidate\"]\nremote = \"product\"\n".to_string();
        let set = load(&[("policy.toml", &good)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.ci.push_on, vec!["promoted", "candidate"]);
    }

    #[test]
    fn ci_submit_after_fixes_parses_and_its_max_wait_must_be_a_positive_duration() {
        let set = load(&[("policy.toml", "[ci]\nenabled = false\n")]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(!set.policy.ci.submit_after_fixes, "off by default");
        assert_eq!(set.policy.ci.submit_after_fixes_max_wait, "24h");
        let good = "[ci]\nenabled = false\nsubmit_after_fixes = true\nsubmit_after_fixes_max_wait = \"2d\"\n";
        let set = load(&[("policy.toml", good)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.policy.ci.submit_after_fixes);
        assert_eq!(set.policy.ci.submit_after_fixes_max_wait, "2d");
        let bad = "[ci]\nenabled = false\nsubmit_after_fixes = true\nsubmit_after_fixes_max_wait = \"soon\"\n";
        assert_error(&errors(&[("policy.toml", bad)]), "policy.toml", "submit_after_fixes_max_wait");
        let zero = "[ci]\nenabled = false\nsubmit_after_fixes_max_wait = \"0h\"\n";
        assert_error(&errors(&[("policy.toml", zero)]), "policy.toml", "submit_after_fixes_max_wait must be above zero");
    }

    #[test]
    fn ci_submit_after_fixes_mode_is_all_or_any() {
        let set = load(&[("policy.toml", "[ci]\nenabled = false\n")]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.ci.submit_after_fixes_mode, "all", "all by default");
        let any = "[ci]\nenabled = false\nsubmit_after_fixes = true\nsubmit_after_fixes_mode = \"any\"\n";
        let set = load(&[("policy.toml", any)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.ci.submit_after_fixes_mode, "any");
        let bad = "[ci]\nenabled = false\nsubmit_after_fixes_mode = \"some\"\n";
        assert_error(&errors(&[("policy.toml", bad)]), "policy.toml", "submit_after_fixes_mode");
    }

    #[test]
    fn provider_start_gap_is_off_by_default_has_a_per_provider_override_and_a_ceiling() {
        let set = load(&[("policy.toml", "[global]\n")]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.global.provider_start_gap_s, 0, "off by default");
        let set = load(&[("policy.toml", "[global]\nprovider_start_gap_s = 30\n")]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.global.provider_start_gap_s, 30);
        assert_eq!(set.provider_start_gap("no-such-provider").0, 30, "the global value without an override");
        let errs = errors(&[("policy.toml", "[global]\nprovider_start_gap_s = 7200\n")]);
        assert_error(&errs, "policy.toml", "provider_start_gap_s");
    }

    #[test]
    fn reliability_durations_must_parse() {
        let policy = "[reliability]\nstall_after = \"soon\"\n[reliability.heartbeat]\ntick = \"5 parsecs\"\n".to_string();
        let errs = errors(&[("policy.toml", &policy)]);
        assert_error(&errs, "policy.toml", "reliability.stall_after");
        assert_error(&errs, "policy.toml", "reliability.heartbeat.tick");
    }

    #[test]
    fn loop_guard_action_and_counts_must_be_sane() {
        let policy = "[reliability.loop_guard]\naction = \"kill\"\nrepeat_cycle = 0\n".to_string();
        let errs = errors(&[("policy.toml", &policy)]);
        assert_error(&errs, "policy.toml", "reliability.loop_guard.action");
        assert_error(&errs, "policy.toml", "reliability.loop_guard.repeat_cycle");
    }

    #[test]
    fn policy_with_unknown_root_is_an_error() {
        let policy = POLICY.replace("'time.hour >= 22'", "'foo.bar'");
        let errs = errors(&[("policy.toml", &policy)]);
        assert_error(&errs, "policy.toml", "unknown root 'foo'");
    }

    #[test]
    fn train_and_flag_roots_are_refused() {
        // Both roots used to read as missing everywhere; validation now says so.
        for root in ["train", "flag"] {
            let policy = POLICY.replace("'time.hour >= 22'", &format!("'{root}.running'"));
            let errs = errors(&[("policy.toml", &policy)]);
            assert_error(&errs, "policy.toml", &format!("unknown root '{root}'"));
        }
    }

    #[test]
    fn bad_schedule_duration_is_an_error_at_its_line() {
        let schedule = "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"3x\"\n";
        let errs = errors(&[("schedule.toml", schedule)]);
        assert_eq!(assert_error(&errs, "schedule.toml", "every: "), 4, "{errs:#?}");
    }

    #[test]
    fn duplicate_lane_name_is_an_error_at_the_repeat() {
        let lanes = format!("{LANES}\n[[lane]]\nname = \"f-duet\"\nrunner = {{ model = \"kimi\" }}\n");
        let repeat_line = lanes
            .lines()
            .enumerate()
            .filter(|(_, l)| *l == "name = \"f-duet\"")
            .nth(1)
            .map(|(i, _)| i + 1)
            .expect("fixture has two f-duet lines");
        let errs = errors(&[("lanes.toml", &lanes)]);
        assert_eq!(assert_error(&errs, "lanes.toml", "duplicate lane name 'f-duet'"), repeat_line, "{errs:#?}");
    }

    #[test]
    fn quota_window_for_unknown_account_is_an_error() {
        let quotas = "[[window]]\naccount = \"ghost\"\nwindow = \"five_hour\"\n";
        let errs = errors(&[("quotas.toml", quotas)]);
        assert_error(&errs, "quotas.toml", "account is not defined");
    }

    #[test]
    fn all_problems_are_collected_not_just_the_first() {
        let lanes = LANES.replace("pairing = \"duet\"", "pairing = \"nope\"");
        let schedule = SCHEDULE.replace("every = \"5m\"", "every = \"3x\"");
        let errs = errors(&[("lanes.toml", &lanes), ("schedule.toml", &schedule)]);
        assert_error(&errs, "lanes.toml", "pairing 'nope'");
        assert_error(&errs, "schedule.toml", "every: ");
    }

    /// A one-step pipeline that runs `role`, so a roles.toml can load (roles and pipeline load together).
    fn pipeline_for(role: &str) -> String {
        format!("[pipeline]\nname = \"p\"\nversion = 1\nentry = [\"s\"]\n\n[[step]]\nname = \"s\"\nrole = \"{role}\"\nnext = {{ \"*\" = \"complete\" }}\n")
    }

    /// A two-step pipeline with one manual trigger for kind `bug`, entering at `trigger_step`.
    fn trigger_pipeline(entry: &str, trigger_step: &str) -> String {
        format!(
            "[pipeline]\nname = \"p\"\nversion = 1\nentry = [{entry}]\n\n\
             [[trigger]]\non = \"manual\"\nstep = \"{trigger_step}\"\nsubmit = {{ kind = \"bug\", target = \"{{arg}}\" }}\n\n\
             [[step]]\nname = \"s\"\nrole = \"fix\"\nnext = {{ \"*\" = \"complete\" }}\n\n\
             [[step]]\nname = \"t\"\nrole = \"fix\"\nnext = {{ \"*\" = \"complete\" }}\n"
        )
    }

    const FIX_ROLE: &str = "[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"internal:fix\"\n";

    #[test]
    fn trigger_step_must_be_declared_and_listed_in_entry() {
        let unknown = trigger_pipeline("\"s\"", "nope");
        let errs = errors(&[("roles.toml", FIX_ROLE), ("pipeline.toml", &unknown)]);
        assert_error(&errs, "pipeline.toml", "trigger 'manual' (kind 'bug'): step 'nope' is not a declared step");

        let not_entry = trigger_pipeline("\"s\"", "t");
        let errs = errors(&[("roles.toml", FIX_ROLE), ("pipeline.toml", &not_entry)]);
        assert_error(&errs, "pipeline.toml", "step 't' is not listed in [pipeline].entry");

        let ok = trigger_pipeline("\"s\", \"t\"", "t");
        load(&[("roles.toml", FIX_ROLE), ("pipeline.toml", &ok)]).unwrap_or_else(|e| panic!("{e:#?}"));

        let unset = trigger_pipeline("\"s\", \"t\"", "t");
        let ok_unset = unset.replace("step = \"t\"\n", "");
        load(&[("roles.toml", FIX_ROLE), ("pipeline.toml", &ok_unset)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn check_role_needs_an_internal_or_command_engine() {
        let roles = "[[role]]\nname = \"gate\"\nkind = \"check\"\n";
        let pipeline = pipeline_for("gate");
        let errs = errors(&[("roles.toml", roles), ("pipeline.toml", &pipeline)]);
        assert_error(&errs, "roles.toml", "kind check needs engine internal:<name> or command");

        let ok = "[[role]]\nname = \"gate\"\nkind = \"check\"\nengine = \"internal:negctl\"\n";
        load(&[("roles.toml", ok), ("pipeline.toml", &pipeline)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn check_internal_engines_are_the_known_ones() {
        let pipeline = pipeline_for("gate");
        let unknown = "[[role]]\nname = \"gate\"\nkind = \"check\"\nengine = \"internal:gate\"\n";
        let errs = errors(&[("roles.toml", unknown), ("pipeline.toml", &pipeline)]);
        assert_error(&errs, "roles.toml", "kind check runs internal:submit_check, internal:negctl or internal:score");

        for engine in ["internal:submit_check", "internal:negctl", "internal:score"] {
            let ok = format!("[[role]]\nname = \"gate\"\nkind = \"check\"\nengine = \"{engine}\"\n");
            load(&[("roles.toml", &ok), ("pipeline.toml", &pipeline)]).unwrap_or_else(|e| panic!("{engine}: {e:#?}"));
        }
        let command = "[[role]]\nname = \"gate\"\nkind = \"check\"\nengine = \"command\"\ncommand = [\"gate.sh\"]\n";
        load(&[("roles.toml", command), ("pipeline.toml", &pipeline)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn human_outcomes_must_have_names() {
        let pipeline = pipeline_for("ask");
        let blank = "[[role]]\nname = \"ask\"\nkind = \"human\"\nengine = \"\"\noutcomes = [\" \"]\n";
        let errs = errors(&[("roles.toml", blank), ("pipeline.toml", &pipeline)]);
        assert_error(&errs, "roles.toml", "kind human needs outcome names");

        let default = "[[role]]\nname = \"ask\"\nkind = \"human\"\nengine = \"\"\n";
        load(&[("roles.toml", default), ("pipeline.toml", &pipeline)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn human_role_has_no_engine() {
        let pipeline = pipeline_for("ask");
        let generic = "[[role]]\nname = \"ask\"\nkind = \"human\"\n";
        let errs = errors(&[("roles.toml", generic), ("pipeline.toml", &pipeline)]);
        assert_error(&errs, "roles.toml", "kind human needs no engine");

        let none = "[[role]]\nname = \"ask\"\nkind = \"human\"\nengine = \"\"\n";
        load(&[("roles.toml", none), ("pipeline.toml", &pipeline)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn unknown_role_checks_are_errors() {
        let pipeline = pipeline_for("fix");
        let roles = "[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"internal:fix\"\n\
                     checks = [\"internal:submit_check\", \"internal:frobnicate\"]\n";
        let errs = errors(&[("roles.toml", roles), ("pipeline.toml", &pipeline)]);
        assert_error(&errs, "roles.toml", "unknown check `internal:frobnicate`");
        assert!(!errs.iter().any(|e| e.message.contains("unknown check `internal:submit_check`")), "{errs:#?}");

        let known = roles.replace("\"internal:frobnicate\"", "\"internal:negctl\"");
        load(&[("roles.toml", &known), ("pipeline.toml", &pipeline)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn tier_with_no_enabled_lane_is_a_warning() {
        let tiers = format!("{TIERS}\n[[tier]]\nname = \"high\"\n");
        let set = load(&[("tiers.toml", &tiers)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.warnings.iter().any(|w| w == "tier high has no enabled lane"), "{:?}", set.warnings);
    }

    #[test]
    fn max_open_zero_is_unlimited_and_loads() {
        // D-50: 0 is unlimited, not an error.
        let lanes = LANES.replace("name = \"b-kimi\"", "name = \"b-kimi\"\nmax_open = 0");
        let set = load(&[("lanes.toml", &lanes)]).unwrap_or_else(|e| panic!("{e:#?}"));
        let b = set.lanes.lane.iter().find(|l| l.name == "b-kimi").unwrap();
        assert_eq!(b.open_cap(), None);
        assert!(b.has_open_slot(999));
    }

    #[test]
    fn ranking_terms_and_orders_are_checked() {
        let ranked = format!("{POLICY}\n[ranking]\nterms = [ {{ term = \"urgent\", order = \"desc\" }} ]\n");
        load(&[("policy.toml", &ranked)]).unwrap_or_else(|e| panic!("{e:#?}"));

        let unknown = format!("{POLICY}\n[ranking]\nterms = [ {{ term = \"speed\" }} ]\n");
        assert_error(&errors(&[("policy.toml", &unknown)]), "policy.toml", "term 'speed' is not one of");

        let order = format!("{POLICY}\n[ranking]\nterms = [ {{ term = \"pct\", order = \"up\" }} ]\n");
        assert_error(&errors(&[("policy.toml", &order)]), "policy.toml", "not asc or desc");

        let empty = format!("{POLICY}\n[ranking]\nterms = []\n");
        assert_error(&errors(&[("policy.toml", &empty)]), "policy.toml", "terms is empty");

        let kind = format!("{POLICY}\n[ranking]\nterms = [ {{ term = \"kind\" }} ]\nkind_order = [\"novel\"]\n");
        assert_error(&errors(&[("policy.toml", &kind)]), "policy.toml", "kind_order entry 'novel'");
    }

    #[test]
    fn any_tier_names_must_be_defined_tiers() {
        let ok = format!("{POLICY}\n[any_tier]\ntiers = [\"medium\"]\n");
        let set = load(&[("policy.toml", &ok)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.any_tier_set(), vec!["medium".to_string()]);

        let bad = format!("{POLICY}\n[any_tier]\ntiers = [\"nosuch\"]\n");
        assert_error(&errors(&[("policy.toml", &bad)]), "policy.toml", "tier 'nosuch' is not defined");
    }

    #[test]
    fn sweep_gate_checks_its_expressions_kinds_and_activation() {
        let ok = format!(
            "{POLICY}\n[sweep_gate]\nenabled = true\nkinds = [\"buttons\", \"session\"]\nitem_filter = 'unit.terra or unit.angle == \"gui-sweep\"'\nexclusive_exempt = 'unit.kind == \"feature\" and lane.account == \"work\"'\n"
        );
        let set = load(&[("policy.toml", &ok)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.policy.sweep_gate.enabled);
        assert_eq!(set.policy.sweep_gate.activate_after_train, 26);

        let bad_filter = format!("{POLICY}\n[sweep_gate]\nenabled = true\nitem_filter = \"unit.terra or\"\n");
        assert_error(&errors(&[("policy.toml", &bad_filter)]), "policy.toml", "sweep_gate item_filter");

        let no_filter = format!("{POLICY}\n[sweep_gate]\nenabled = true\nitem_filter = \"\"\n");
        assert_error(&errors(&[("policy.toml", &no_filter)]), "policy.toml", "needs an item_filter");

        let bad_kind = format!("{POLICY}\n[sweep_gate]\nkinds = [\"but.tons\"]\n");
        assert_error(&errors(&[("policy.toml", &bad_kind)]), "policy.toml", "kind 'but.tons'");

        let bad_exempt = format!("{POLICY}\n[sweep_gate]\nenabled = true\nitem_filter = \"unit.terra\"\nexclusive_exempt = \"nosuch.root == 1\"\n");
        assert_error(&errors(&[("policy.toml", &bad_exempt)]), "policy.toml", "unknown root 'nosuch'");
    }

    #[test]
    fn sweep_gate_mode_is_enforce_or_advisory() {
        // D-81: the default is enforce; advisory is accepted with the gate on or off; anything else is refused.
        let set = load(&[("policy.toml", POLICY)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.sweep_gate.mode, "enforce");
        assert!(!set.policy.sweep_gate.advisory());

        let advisory = format!("{POLICY}\n[sweep_gate]\nenabled = true\nitem_filter = \"unit.terra\"\nmode = \"advisory\"\n");
        let set = load(&[("policy.toml", &advisory)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.policy.sweep_gate.advisory());

        let bad_mode = format!("{POLICY}\n[sweep_gate]\nmode = \"strict\"\n");
        assert_error(&errors(&[("policy.toml", &bad_mode)]), "policy.toml", "mode 'strict' must be");
    }

    #[test]
    fn sweep_gate_commands_name_listed_kinds_and_a_program() {
        // Default: no commands; KADS only records sweeps.
        let set = load(&[("policy.toml", POLICY)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.policy.sweep_gate.commands.is_empty());

        let ok = format!(
            "{POLICY}\n[sweep_gate]\nenabled = true\nitem_filter = \"unit.terra\"\ncommands = {{ buttons = [\"python3\", \"sweep.py\", \"{{train}}\"], session = [\"true\"] }}\n"
        );
        let set = load(&[("policy.toml", &ok)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.sweep_gate.commands["buttons"], vec!["python3", "sweep.py", "{train}"]);

        let bad_key = format!("{POLICY}\n[sweep_gate]\ncommands = {{ clicks = [\"true\"] }}\n");
        assert_error(&errors(&[("policy.toml", &bad_key)]), "policy.toml", "commands names kind 'clicks'");

        let empty = format!("{POLICY}\n[sweep_gate]\ncommands = {{ buttons = [] }}\n");
        assert_error(&errors(&[("policy.toml", &empty)]), "policy.toml", "commands.buttons must name a program");

        let blank = format!("{POLICY}\n[sweep_gate]\ncommands = {{ session = [\" \", \"x\"] }}\n");
        assert_error(&errors(&[("policy.toml", &blank)]), "policy.toml", "commands.session must name a program");
    }

    #[test]
    fn sweep_is_a_job_task() {
        let schedule = format!("{SCHEDULE}\n[[job]]\nname = \"terra-sweep\"\ntask = \"sweep\"\nevery = \"10m\"\nenabled = false\n");
        load(&[("schedule.toml", &schedule)]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

    #[test]
    fn pace_names_a_defined_account_and_known_kinds() {
        let ok = format!(
            "{POLICY}\n[[pace]]\naccount = \"work\"\nunpaced = [\"review\"]\nfix_only_when_others_out = true\nothers = [\"personal\"]\n"
        );
        let set = load(&[("policy.toml", &ok)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.policy.pace.len(), 1);
        assert_eq!(set.policy.pace[0].burn_window, "2h");
        assert!(set.policy.pace[0].enabled);

        let unknown = format!("{POLICY}\n[[pace]]\naccount = \"nobody\"\n");
        assert_error(&errors(&[("policy.toml", &unknown)]), "policy.toml", "account 'nobody' is not defined");

        let kind = format!("{POLICY}\n[[pace]]\naccount = \"work\"\nunpaced = [\"deploy\"]\n");
        assert_error(&errors(&[("policy.toml", &kind)]), "policy.toml", "unpaced kind 'deploy'");

        let other = format!("{POLICY}\n[[pace]]\naccount = \"work\"\nothers = [\"nobody\"]\n");
        assert_error(&errors(&[("policy.toml", &other)]), "policy.toml", "others names account 'nobody'");

        let itself = format!("{POLICY}\n[[pace]]\naccount = \"work\"\nothers = [\"work\"]\n");
        assert_error(&errors(&[("policy.toml", &itself)]), "policy.toml", "must not name the paced account");

        let stale = format!("{POLICY}\n[[pace]]\naccount = \"work\"\nstale = \"soon\"\n");
        assert_error(&errors(&[("policy.toml", &stale)]), "policy.toml", "stale");

        let twice = format!("{POLICY}\n[[pace]]\naccount = \"work\"\n[[pace]]\naccount = \"work\"\n");
        assert_error(&errors(&[("policy.toml", &twice)]), "policy.toml", "duplicate pace account 'work'");
    }

    #[test]
    fn default_any_tier_set_is_the_feature_tiers_plus_the_claude_bug_tiers() {
        let tiers = format!("{TIERS}\n[[tier]]\nname = \"bug-hard\"\nkind = \"bug\"\n");
        let set = load(&[("tiers.toml", &tiers)]).unwrap_or_else(|e| panic!("{e:#?}"));
        let got = set.any_tier_set();
        assert!(got.contains(&"medium".to_string()), "{got:?}");
        assert_eq!(got.iter().filter(|t| *t == "bug-hard").count(), 1, "no duplicate: {got:?}");
        for bug in ["bug", "bug-hard", "bug-easy", "bug-urgent"] {
            assert!(got.contains(&bug.to_string()), "{bug} in {got:?}");
        }
    }

    /// A door that can open, close and lock (D-86 flows.toml). Locking is for ever.
    const FLOW: &str = r#"[flow]
name = "door"

[[process]]
name = "door"
states = ["closed", "open", "locked"]
rest = ["closed", "open", "locked"]

[[rule]]
name = "open"
process = "door"
from = "closed"
to = "open"

[[rule]]
name = "close"
process = "door"
from = "open"
to = "closed"

[[rule]]
name = "lock"
process = "door"
from = "closed"
to = "locked"
"#;

    #[test]
    fn a_flow_whose_laws_hold_loads() {
        let flows = format!("{FLOW}\n[[law]]\nname = \"never open and locked\"\nnever = 'door.state == \"open\" and door.state == \"locked\"'\n");
        let set = load(&[("flows.toml", &flows)]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert_eq!(set.flows.process.len(), 1);
        assert_eq!(set.flows.law.len(), 1);
    }

    #[test]
    fn a_broken_law_in_flows_toml_is_a_config_error_with_its_run() {
        let flows = format!("{FLOW}\n[[law]]\nname = \"the door can always open\"\nalways_possible = 'door.state == \"open\"'\n");
        let errs = errors(&[("flows.toml", &flows)]);
        let line = assert_error(&errs, "flows.toml", "the door can always open [always-possible]");
        assert_eq!(line, flows.lines().position(|l| l == "name = \"the door can always open\"").map_or(0, |i| i + 1));
        // The message carries the shortest run, starting with its first step.
        assert_error(&errs, "flows.toml", "1. lock (door): door: closed -> locked");
        assert!(errs.iter().all(|e| e.file == "flows.toml"), "{errs:#?}");
    }

    #[test]
    fn a_flow_that_does_not_compile_is_a_config_error() {
        let flows = FLOW.replacen("process = \"door\"", "process = \"gate\"", 1);
        let errs = errors(&[("flows.toml", &flows)]);
        assert!(errs.iter().any(|e| e.file == "flows.toml" && e.message.contains("rule `open`: no process `gate`")), "{errs:#?}");
        // An unknown key is refused when the file is read.
        let errs = errors(&[("flows.toml", &format!("{FLOW}\n[[law]]\nname = \"x\"\nsometimes = 'door.state == \"open\"'\n"))]);
        assert!(errs.iter().any(|e| e.file == "flows.toml" && e.message.contains("sometimes")), "{errs:#?}");
    }

    #[test]
    fn no_flows_toml_loads_as_before() {
        let set = load(&[]).unwrap_or_else(|e| panic!("{e:#?}"));
        assert!(set.flows.is_empty());
        assert!(set.warnings.is_empty(), "{:?}", set.warnings);
    }

    // ---- D-122..D-124: solo drivers and their subagents --------------------------------------

    fn solo_providers() -> String {
        format!(
            "{PROVIDERS}
[[model]]
id = \"sonnet\"
provider = \"claude\"
strength = 50.0
strength_by_effort = {{ medium = 31.0, high = 42.0 }}

[[model]]
id = \"haiku\"
provider = \"claude\"
strength = 36.0
strength_by_effort = {{ high = 30.0 }}
driver = false

[[model]]
id = \"ds\"
provider = \"opencode\"
strength = 33.0
strength_by_effort = {{ high = 29.0 }}

[[subagent_exception]]
name = \"ds-haiku\"
driver = \"ds\"
subagent = \"haiku\"
why = \"owner 2026-11-22\"
"
        )
    }

    fn solo_lanes(extra: &str) -> String {
        format!("{LANES}\n{extra}")
    }

    fn solo_errors(extra: &str) -> Vec<String> {
        let providers = solo_providers();
        let lanes = solo_lanes(extra);
        match load(&[("providers.toml", providers.as_str()), ("lanes.toml", lanes.as_str())]) {
            Ok(_) => Vec::new(),
            Err(errs) => errs.into_iter().map(|e| e.message).collect(),
        }
    }

    fn has(msgs: &[String], needle: &str) -> bool {
        msgs.iter().any(|m| m.contains(needle))
    }

    #[test]
    fn coding_index_by_effort_is_checked_and_does_not_change_strength() {
        let base = solo_providers();
        let ok = base.replace("strength_by_effort = {{ medium = 31.0, high = 42.0 }}".replace("{{", "{").replace("}}", "}").as_str(),
            "strength_by_effort = { medium = 31.0, high = 42.0 }\ncoding_index_by_effort = { max = 56.3 }");
        assert_ne!(ok, base, "the fixture line was not found");
        let msgs = provider_messages(&ok);
        assert!(!has(&msgs, "coding_index_by_effort"), "{msgs:?}");
        let bad_effort = ok.replace("coding_index_by_effort = { max = 56.3 }", "coding_index_by_effort = { maxx = 56.3 }");
        assert!(has(&provider_messages(&bad_effort), "coding_index_by_effort"));
        let bad_range = ok.replace("coding_index_by_effort = { max = 56.3 }", "coding_index_by_effort = { max = 563.0 }");
        assert!(has(&provider_messages(&bad_range), "from 0 to 100"));
    }

    #[test]
    fn a_solo_driver_may_start_strictly_weaker_subagents() {
        let ok = "[[lane]]\nname = \"solo-opus\"\nrunner = { model = \"opus\", effort = \"high\" }\naccount = \"personal\"\n\n\
                  [[lane.subagent]]\nname = \"sonnet\"\nrunner = { model = \"sonnet\", effort = \"high\" }\n\n\
                  [[lane.subagent]]\nname = \"haiku\"\nrunner = { model = \"haiku\", effort = \"high\" }\n\n\
                  [[lane]]\nname = \"solo-sonnet\"\nrunner = { model = \"sonnet\", effort = \"high\" }\naccount = \"personal\"\n\n\
                  [[lane.subagent]]\nname = \"haiku\"\nrunner = { model = \"haiku\", effort = \"high\" }\n";
        assert!(solo_errors(ok).is_empty(), "{:?}", solo_errors(ok));
        let providers = solo_providers();
        let lanes = solo_lanes(ok);
        let set = load(&[("providers.toml", providers.as_str()), ("lanes.toml", lanes.as_str())]).unwrap();
        // The lane's strength is its driver's: subagents are weaker by construction (D-125).
        assert_eq!(set.lane_strength(set.lane("solo-opus").unwrap()), Some(60.0));
        assert_eq!(set.lane_strength(set.lane("solo-sonnet").unwrap()), Some(42.0));
        // Gating models: the driver only; families: the subagents too (D-107).
        assert_eq!(set.lane_models(set.lane("solo-sonnet").unwrap()).len(), 1);
        assert_eq!(set.lane_subagent_models(set.lane("solo-opus").unwrap()).len(), 2);
    }

    #[test]
    fn a_subagent_as_strong_as_its_driver_is_refused_unless_a_named_exception_allows_it() {
        // Sonnet at medium (31) is weaker than Haiku at its default (36).
        let lane = "[[lane]]\nname = \"solo-sonnet\"\nrunner = { model = \"sonnet\", effort = \"medium\" }\naccount = \"personal\"\n\n\
                    [[lane.subagent]]\nname = \"haiku\"\nrunner = { model = \"haiku\" }\n";
        let msgs = solo_errors(lane);
        assert!(has(&msgs, "has strength 36 and the driver 'sonnet' at medium has 31"), "{msgs:?}");
        // DeepSeek (33) with Haiku at high (30) is weaker anyway; at its default (36) it needs the exception.
        let ds = |extra: &str| {
            format!(
                "[[lane]]\nname = \"solo-ds\"\nrunner = {{ model = \"ds\" }}\n\n\
                 [[lane.subagent]]\nname = \"haiku\"\nrunner = {{ model = \"haiku\" }}\n{extra}"
            )
        };
        assert!(has(&solo_errors(&ds("")), "a subagent must be strictly weaker"));
        assert!(solo_errors(&ds("exception = \"ds-haiku\"\n")).is_empty(), "{:?}", solo_errors(&ds("exception = \"ds-haiku\"\n")));
        assert!(has(&solo_errors(&ds("exception = \"nope\"\n")), "exception 'nope' is not a [[subagent_exception]]"));
        // An exception is for exactly its pair: Sonnet may not borrow DeepSeek's.
        let msgs = solo_errors(&format!("{lane}exception = \"ds-haiku\"\n"));
        assert!(has(&msgs, "allows driver 'ds' with subagent 'haiku', not 'sonnet' with 'haiku'"), "{msgs:?}");
    }

    #[test]
    fn driver_false_models_never_drive_an_enabled_fix_lane() {
        let msgs = solo_errors("[[lane]]\nname = \"haiku-bugs\"\nrunner = { model = \"haiku\" }\naccount = \"personal\"\n");
        assert!(has(&msgs, "has driver = false"), "{msgs:?}");
        // A lane kept disabled for rollback stays loadable.
        let off = "[[lane]]\nname = \"haiku-bugs\"\nenabled = false\nrunner = { model = \"haiku\" }\naccount = \"personal\"\n";
        assert!(solo_errors(off).is_empty(), "{:?}", solo_errors(off));
        // A duet's lead drives it.
        let pairings = format!("{PAIRINGS}\n[profile.h]\nmodel = \"haiku\"\n\n[pairing.hh]\nlead = \"h\"\nworker = \"h\"\n");
        let providers = solo_providers();
        let lanes = solo_lanes("[[lane]]\nname = \"duet-hh\"\nrunner = { pairing = \"hh\" }\naccount = \"personal\"\n");
        let errs = load(&[("providers.toml", providers.as_str()), ("lanes.toml", lanes.as_str()), ("pairings.toml", pairings.as_str())])
            .expect_err("haiku lead");
        assert!(errs.iter().any(|e| e.message.contains("driver = false")), "{errs:?}");
    }

    #[test]
    fn subagents_need_a_solo_claude_or_opencode_driver_and_claude_subagents() {
        let msgs = solo_errors("[[lane]]\nname = \"d\"\nrunner = { pairing = \"duet\" }\naccount = \"personal\"\n\n[[lane.subagent]]\nname = \"h\"\nrunner = { model = \"haiku\" }\n");
        assert!(has(&msgs, "needs a solo driver"), "{msgs:?}");
        let msgs = solo_errors("[[lane]]\nname = \"o\"\nrunner = { model = \"ds\" }\n\n[[lane.subagent]]\nname = \"k\"\nrunner = { model = \"kimi\" }\n");
        assert!(has(&msgs, "only claude models can be subagents of an OpenCode driver"), "{msgs:?}");
        let msgs = solo_errors("[[lane]]\nname = \"o\"\nrunner = { model = \"opus\" }\naccount = \"personal\"\n\n[[lane.subagent]]\nname = \"bad name\"\nrunner = { model = \"haiku\" }\naccount = \"work\"\nmax_calls = 0\n");
        assert!(has(&msgs, "letters, digits"), "{msgs:?}");
        assert!(has(&msgs, "max_calls must be at least 1"), "{msgs:?}");
        assert!(has(&msgs, "run in its own session, under the lane's account"), "{msgs:?}");
        // D-174 made a review-only lane allowed (see `a_claude_review_lane_may_have_read_only_claude_subagents`);
        // a lane that serves neither work, supervise nor only review roles still may not have subagents.
        let msgs = solo_errors("[[lane]]\nname = \"q\"\nroles = [\"integrate\"]\nrunner = { model = \"opus\" }\naccount = \"personal\"\n\n[[lane.subagent]]\nname = \"h\"\nrunner = { model = \"haiku\" }\n");
        assert!(has(&msgs, "only for lanes that serve a work role"), "{msgs:?}");
    }

    fn review_lane(driver: &str, sub: &str) -> String {
        format!(
            "[[lane]]\nname = \"sonnet-qa\"\nrole = \"review\"\nrunner = {{ {driver} }}\naccount = \"personal\"\n\n\
             [[lane.subagent]]\nname = \"haiku\"\n{sub}"
        )
    }

    /// D-174: a review lane whose runner is one Claude model may hand evidence gathering to weaker
    /// Claude subagents; their tools may read and run, never edit.
    #[test]
    fn a_claude_review_lane_may_have_read_only_claude_subagents() {
        let driver = "model = \"sonnet\", effort = \"high\"";
        let ok = review_lane(driver, "runner = { model = \"haiku\", effort = \"high\" }\n");
        assert!(solo_errors(&ok).is_empty(), "{:?}", solo_errors(&ok));
        let providers = solo_providers();
        let lanes = solo_lanes(&ok);
        let set = load(&[("providers.toml", providers.as_str()), ("lanes.toml", lanes.as_str())]).unwrap();
        assert!(set.lane_serves_review_only(set.lane("sonnet-qa").unwrap()));
        assert!(!set.lane_serves_review_only(set.lane("b-kimi").unwrap()), "a fix lane is not a review lane");
        // Read-only tools named explicitly are fine.
        let named = review_lane(driver, "runner = { model = \"haiku\", effort = \"high\" }\ntools = [\"Read\", \"Bash\"]\n");
        assert!(solo_errors(&named).is_empty(), "{:?}", solo_errors(&named));
        // The D-123 strength rule still holds: Haiku at its default (36) is not weaker than Sonnet at medium (31).
        let msgs = solo_errors(&review_lane("model = \"sonnet\", effort = \"medium\"", "runner = { model = \"haiku\" }\n"));
        assert!(has(&msgs, "a subagent must be strictly weaker"), "{msgs:?}");
    }

    #[test]
    fn a_review_lane_subagent_may_not_be_a_delegate() {
        let accounts = format!("{ACCOUNTS}\n[[account]]\nname = \"og\"\nprovider = \"opencode\"\n");
        let providers = solo_providers();
        let lanes = solo_lanes(&review_lane("model = \"opus\", effort = \"high\"", "runner = { model = \"ds\", effort = \"high\" }\naccount = \"og\"\n"));
        let errs = load(&[("providers.toml", providers.as_str()), ("accounts.toml", accounts.as_str()), ("lanes.toml", lanes.as_str())])
            .expect_err("a delegate on a review lane");
        assert!(
            errs.iter().any(|e| e.message.contains("model 'ds' runs on adapter 'opencode'; a review lane's subagents are Claude models only, no delegates (D-174)")),
            "{errs:?}"
        );
        // A review lane's driver must be a Claude model too (an OpenCode driver's subagents are delegates).
        let msgs = solo_errors(
            "[[lane]]\nname = \"ds-qa\"\nrole = \"review\"\nrunner = { model = \"ds\" }\n\n\
             [[lane.subagent]]\nname = \"haiku\"\nrunner = { model = \"haiku\", effort = \"high\" }\naccount = \"personal\"\n",
        );
        assert!(has(&msgs, "subagents on a review lane need a Claude driver"), "{msgs:?}");
    }

    #[test]
    fn a_review_lane_subagent_may_not_have_edit_or_write() {
        let driver = "model = \"sonnet\", effort = \"high\"";
        for tools in ["[\"Read\", \"Edit\"]", "[\"Write\", \"Bash\"]", "[\"Read\", \"Edit\", \"Write\"]"] {
            let lane = review_lane(driver, &format!("runner = {{ model = \"haiku\", effort = \"high\" }}\ntools = {tools}\n"));
            let msgs = solo_errors(&lane);
            assert!(has(&msgs, "a review lane's subagent may not have"), "{tools}: {msgs:?}");
            assert!(has(&msgs, "never edits (D-174)"), "{tools}: {msgs:?}");
        }
        // The same tools stay allowed on a fix lane (unchanged rule).
        let fix = "[[lane]]\nname = \"solo-sonnet\"\nrunner = { model = \"sonnet\", effort = \"high\" }\naccount = \"personal\"\n\n\
                   [[lane.subagent]]\nname = \"haiku\"\nrunner = { model = \"haiku\", effort = \"high\" }\ntools = [\"Read\", \"Edit\", \"Write\"]\n";
        assert!(solo_errors(fix).is_empty(), "{:?}", solo_errors(fix));
    }

    /// D-150: a Claude driver's non-Anthropic subagent is a delegate: it needs an account on its own
    /// provider (or the provider's default), a delegate adapter, a timeout inside the driver's quiet
    /// limit, and stays strictly weaker than the driver.
    #[test]
    fn a_claude_driver_may_have_a_non_anthropic_delegate_with_its_own_account() {
        let accounts = format!("{ACCOUNTS}\n[[account]]\nname = \"og\"\nprovider = \"opencode\"\n");
        let run = |providers: &str, sub_extra: &str| -> Vec<String> {
            let lanes = solo_lanes(&format!(
                "[[lane]]\nname = \"solo-opus\"\nrunner = {{ model = \"opus\", effort = \"high\" }}\naccount = \"personal\"\n\n\
                 [[lane.subagent]]\nname = \"deepseek\"\nrunner = {{ model = \"ds\", effort = \"high\" }}\n{sub_extra}"
            ));
            match load(&[("providers.toml", providers), ("accounts.toml", accounts.as_str()), ("lanes.toml", lanes.as_str())]) {
                Ok(_) => Vec::new(),
                Err(errs) => errs.into_iter().map(|e| e.message).collect(),
            }
        };
        let providers = solo_providers();
        let ok = run(&providers, "account = \"og\"\n");
        assert!(ok.is_empty(), "{ok:?}");
        // The lane's Claude account is not on the delegate's provider; opencode names no default.
        assert!(has(&run(&providers, ""), "no account for the delegate"));
        assert!(has(&run(&providers, "account = \"personal\"\n"), "account 'personal' is on provider 'claude', but 'ds' runs on 'opencode'"));
        // The strength rule still holds (ds at high 29 < opus 60, so make the delegate stronger).
        let strong = providers.replace("id = \"ds\"\nprovider = \"opencode\"\nstrength = 33.0\nstrength_by_effort = { high = 29.0 }", "id = \"ds\"\nprovider = \"opencode\"\nstrength = 70.0");
        assert!(has(&run(&strong, "account = \"og\"\n"), "a subagent must be strictly weaker"));
        // A delegate keeps clear of the Claude driver's quiet watchdog.
        let quiet = providers.replacen("adapter = \"claude\"\n", "adapter = \"claude\"\nquiet_s = 1500\n", 1);
        assert!(run(&quiet, "account = \"og\"\ntimeout_s = 1200\n").is_empty());
        assert!(has(&run(&quiet, "account = \"og\"\ntimeout_s = 1400\n"), "too close to the driver provider's quiet_s 1500"));
        // Only session adapters that edit a worktree.
        let command = providers.replace("name = \"opencode\"\nadapter = \"opencode\"", "name = \"opencode\"\nadapter = \"command\"");
        assert!(has(&run(&command, "account = \"og\"\n"), "a Claude driver's delegate runs on opencode, vibe, codex (D-150)"));
    }

    /// D-158: a runner-less lane that serves only a supervise role may name delegates; its driver is
    /// the role's one agent model (Sol on codex), and a call must end before the role's heartbeat.
    #[test]
    fn a_supervise_lane_with_a_codex_agent_may_have_codex_delegates_inside_its_heartbeat() {
        let providers = format!(
            "{}\n[[provider]]\nname = \"openai-codex\"\nadapter = \"codex\"\ndefault_account = \"codex\"\nquiet_s = 1500\n\n\
             [[model]]\nid = \"sol\"\nprovider = \"openai-codex\"\nstrength = 57.0\n\n\
             [[model]]\nid = \"terra\"\nprovider = \"openai-codex\"\nstrength = 51.0\nstrength_by_effort = {{ high = 42.0 }}\n",
            solo_providers()
        );
        let accounts = format!("{ACCOUNTS}\n[[account]]\nname = \"codex\"\nprovider = \"openai-codex\"\n");
        let agents = "[[agent]]\nname = \"sol-train\"\nrunner = { model = \"sol\", effort = \"low\" }\naccount = \"codex\"\n";
        let roles = |beat: &str| {
            format!("[[role]]\nname = \"train-supervise\"\nkind = \"supervise\"\nagents = [\"sol-train\"]\noutcomes = [\"done\", \"continue\"]\n\n[role.supervise]\nheartbeat = \"{beat}\"\n")
        };
        let run = |beat: &str, sub: &str| -> Vec<String> {
            let lanes = solo_lanes(&format!(
                "[[lane]]\nname = \"train-sol\"\nkind = \"any\"\nroles = [\"train-supervise\"]\nmax_open = 1\n\n\
                 [[lane.subagent]]\nname = \"terra\"\nrunner = {{ model = \"terra\", effort = \"medium\" }}\n{sub}"
            ));
            let roles = roles(beat);
            match load(&[
                ("providers.toml", providers.as_str()),
                ("accounts.toml", accounts.as_str()),
                ("agents.toml", agents),
                ("roles.toml", roles.as_str()),
                ("pipeline.toml", pipeline_for("train-supervise").as_str()),
                ("lanes.toml", lanes.as_str()),
            ]) {
                Ok(_) => Vec::new(),
                Err(errs) => errs.into_iter().map(|e| e.message).collect(),
            }
        };
        let ok = run("30m", "timeout_s = 1200\n");
        assert!(ok.is_empty(), "{ok:?}");
        // The heartbeat, not the provider's 1500 s, bounds a call: 1200 + 180 > 10m.
        assert!(has(&run("10m", "timeout_s = 1200\n"), "too close to the driver provider's quiet_s 600"), "{:?}", run("10m", "timeout_s = 1200\n"));
        // Still strictly weaker than the driver.
        assert!(has(&run("30m", "timeout_s = 600\nexception = \"nope\"\n"), "exception 'nope' is not a [[subagent_exception]]"));
        // A delegate as strong as Sol is refused (the D-123 rule holds for a codex driver too).
        let as_strong = providers.replace("strength = 51.0\nstrength_by_effort = { high = 42.0 }", "strength = 57.0");
        let lanes = solo_lanes("[[lane]]\nname = \"train-sol\"\nkind = \"any\"\nroles = [\"train-supervise\"]\nmax_open = 1\n\n[[lane.subagent]]\nname = \"terra\"\nrunner = { model = \"terra\" }\ntimeout_s = 600\n");
        let errs = load(&[
            ("providers.toml", as_strong.as_str()),
            ("accounts.toml", accounts.as_str()),
            ("agents.toml", agents),
            ("roles.toml", roles("30m").as_str()),
            ("pipeline.toml", pipeline_for("train-supervise").as_str()),
            ("lanes.toml", lanes.as_str()),
        ])
        .expect_err("as strong as the driver");
        assert!(errs.iter().any(|e| e.message.contains("strictly weaker")), "{errs:?}");
    }

    /// D-177: a supervise role may name a failover list of agents on different models and accounts.
    /// The runner-less lane needs no account when every Claude agent names its own, and each agent
    /// model is checked as the driver of the lane's delegates.
    #[test]
    fn a_supervise_lane_may_fail_over_between_agent_models_each_checked_as_driver() {
        let providers = format!(
            "{}\n[[provider]]\nname = \"openai-codex\"\nadapter = \"codex\"\ndefault_account = \"codex\"\nquiet_s = 1500\n\n\
             [[model]]\nid = \"sol\"\nprovider = \"openai-codex\"\nstrength = 57.0\n\n\
             [[model]]\nid = \"terra\"\nprovider = \"openai-codex\"\nstrength = 51.0\n",
            solo_providers()
        );
        let accounts = format!("{ACCOUNTS}\n[[account]]\nname = \"codex\"\nprovider = \"openai-codex\"\n");
        let run = |claude_agent: &str| -> Vec<String> {
            let agents = format!(
                "[[agent]]\nname = \"sol-train\"\nrunner = {{ model = \"sol\", effort = \"low\" }}\naccount = \"codex\"\n\n[[agent]]\nname = \"claude-train\"\n{claude_agent}"
            );
            let roles = "[[role]]\nname = \"train-supervise\"\nkind = \"supervise\"\nagents = [\"sol-train\", \"claude-train\"]\nselect = \"cheapest-available\"\noutcomes = [\"done\", \"continue\"]\n\n[role.supervise]\nheartbeat = \"45m\"\n";
            let lanes = solo_lanes(
                "[[lane]]\nname = \"train-sol\"\nkind = \"any\"\nroles = [\"train-supervise\"]\nmax_open = 1\n\n\
                 [[lane.subagent]]\nname = \"terra\"\nrunner = { model = \"terra\", effort = \"medium\" }\ntimeout_s = 1800\n",
            );
            match load(&[
                ("providers.toml", providers.as_str()),
                ("accounts.toml", accounts.as_str()),
                ("agents.toml", agents.as_str()),
                ("roles.toml", roles),
                ("pipeline.toml", pipeline_for("train-supervise").as_str()),
                ("lanes.toml", lanes.as_str()),
            ]) {
                Ok(_) => Vec::new(),
                Err(errs) => errs.into_iter().map(|e| e.message).collect(),
            }
        };
        let ok = run("runner = { model = \"opus\" }\naccount = \"personal\"\n");
        assert!(ok.is_empty(), "{ok:?}");
        // A Claude agent with no account of its own still needs the lane's.
        assert!(has(&run("runner = { model = \"opus\" }\n"), "account is required for claude runners"));
        // Every agent model drives the delegates, so each must be stronger than them (D-123).
        let weak = run("runner = { model = \"sonnet\", effort = \"medium\" }\naccount = \"personal\"\n");
        assert!(weak.iter().any(|m| m.contains("strictly weaker") && m.contains("'sonnet'")), "{weak:?}");
    }

    #[test]
    fn a_subagent_without_a_known_strength_cannot_be_checked() {
        let msgs = solo_errors("[[lane]]\nname = \"o\"\nrunner = { model = \"opus\" }\naccount = \"personal\"\n\n[[lane.subagent]]\nname = \"k\"\nrunner = { model = \"nostrength\" }\n");
        assert!(has(&msgs, "is not defined in providers.toml"), "{msgs:?}");
        let providers = format!("{}\n[[model]]\nid = \"blank\"\nprovider = \"claude\"\n", solo_providers());
        let lanes = solo_lanes("[[lane]]\nname = \"o\"\nrunner = { model = \"opus\" }\naccount = \"personal\"\n\n[[lane.subagent]]\nname = \"b\"\nrunner = { model = \"blank\" }\n");
        let errs = load(&[("providers.toml", providers.as_str()), ("lanes.toml", lanes.as_str())]).expect_err("no strength");
        assert!(errs.iter().any(|e| e.message.contains("no strength known for 'blank' at default effort")), "{errs:?}");
    }


    #[test]
    fn a_delegate_call_must_end_well_before_the_silent_driver_is_called_quiet() {
        let providers = solo_providers().replacen("adapter = \"opencode\"\n", "adapter = \"opencode\"\nquiet_s = 1500\n", 1);
        let lane = |t: u64| {
            solo_lanes(&format!(
                "[[lane]]\nname = \"solo-ds\"\nrunner = {{ model = \"ds\" }}\n\n[[lane.subagent]]\nname = \"haiku\"\nrunner = {{ model = \"haiku\", effort = \"high\" }}\ntimeout_s = {t}\n"
            ))
        };
        let too_long = lane(1400);
        let errs = load(&[("providers.toml", providers.as_str()), ("lanes.toml", too_long.as_str())]).expect_err("1400 + 180 > 1500");
        assert!(errs.iter().any(|e| e.message.contains("timeout_s 1400 is too close to the driver provider's quiet_s 1500")), "{errs:#?}");
        let fits = lane(1200);
        load(&[("providers.toml", providers.as_str()), ("lanes.toml", fits.as_str())]).unwrap_or_else(|e| panic!("{e:#?}"));
    }

}
