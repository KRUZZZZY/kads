//! `kads lane test <LANE>`: one trivial read-only prompt through each side of a lane, built exactly as
//! the lane's sessions are built (adapter, command, jail, account, model, effort), so an operator can
//! check a lane before enabling it.
//!
//! A single-model lane has one side; a pairing has its lead and its worker, each run alone; a lane with
//! no runner (D-39) tests the agents of the roles it serves, under the agent's own sandbox profile when
//! it names one. Each side gets a fresh run directory under `<home>/<state_dir>/lane-test/`. The session
//! is read-only: its working directory is the repository checkout, bound read-only by the jail. No unit,
//! no store row and no MCP token is made. A side passes when its session completes with exit 0 and its
//! answer contains the marker.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::Utc;
use kads_adapters::sandbox::{wrap, wrap_read_only_worktree, writes_worktree, SandboxCtx};
use kads_adapters::{AccountSpec, CancelToken, Caps, Outcome, SessionRequest};
use kads_job::run::SessionRunner;
use kads_core::config::{ConfigSet, Lane};
use kads_core::model::LaneRole;
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::runners::{account_spec, build_agent_runner, runner_sides, side_account_name, Side};

/// What a passing session must answer.
pub const MARKER: &str = "KADS-LANE-OK";

/// The prompt every text model gets.
pub const PROMPT: &str = "This is a connectivity check started by the KADS operator. Do not read any file, do not run any \
command and do not use any tool. Reply with exactly this one word and nothing else: KADS-LANE-OK";

/// The prompt a Clef (adapter clef) session gets: one JSON object, as its contract requires.
const CLEF_PROMPT: &str = r#"{"state":{"check":"kads lane test"},"questions":{"ok":{"type":"noul","instructions":"Answer 1."}}}"#;

/// Longest one side may run, unless the lane's own jail sets a shorter wall limit.
pub const DEFAULT_WALL_S: u64 = 300;

/// The verdict on one side.
#[derive(Debug, Clone, PartialEq)]
pub struct SideReport {
    pub side: String,
    pub model: String,
    pub account: Option<String>,
    pub ok: bool,
    /// What happened, in one line: the answer on a pass, the precise failure otherwise.
    pub detail: String,
    pub run_dir: PathBuf,
    pub seconds: f64,
    pub cost_usd: f64,
    pub tokens: u64,
}

impl SideReport {
    fn json(&self) -> Value {
        json!({
            "side": self.side, "model": self.model, "account": self.account, "ok": self.ok,
            "detail": self.detail, "run_dir": self.run_dir.display().to_string(),
            "seconds": self.seconds, "cost_usd": self.cost_usd, "tokens": self.tokens,
        })
    }
}

/// One side to run: its runner and request shape.
struct Probe {
    side: String,
    model: String,
    runner: Box<dyn SessionRunner>,
    caps: Caps,
    account: Option<String>,
    /// An agent's own sandbox prefix (lanes with no runner); empty for runner sides, whose provider jail
    /// is applied by the runner itself.
    prefix: Vec<String>,
    env_allow: Option<Vec<String>>,
    clef: bool,
}

pub fn run(ctx: &Ctx, name: &str, json_out: bool, wall_s: Option<u64>) -> Result<i32> {
    let set = ctx.load_config()?;
    let Some(lane) = set.lane(name) else {
        eprintln!("no lane named {name}");
        return Ok(2);
    };
    let root = test_root(&ctx.home, &set.repo.paths.state_dir, name);
    let reports = test_lane(&set, lane, &root, wall_s.unwrap_or(DEFAULT_WALL_S));
    let ok = !reports.is_empty() && reports.iter().all(|r| r.ok);
    if json_out {
        let out = json!({"lane": name, "ok": ok, "sides": reports.iter().map(SideReport::json).collect::<Vec<_>>()});
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        if reports.is_empty() {
            println!("FAIL  lane {name}: nothing to test (no runner and no role agents)");
        }
        for r in &reports {
            println!(
                "{}  {} {} (account {}) {:.1}s {} tokens ${:.4}: {}",
                if r.ok { "PASS" } else { "FAIL" },
                r.side,
                r.model,
                r.account.as_deref().unwrap_or("-"),
                r.seconds,
                r.tokens,
                r.cost_usd,
                r.detail
            );
            println!("      run dir {}", r.run_dir.display());
        }
        println!("lane test {name}: {}", if ok { "ok" } else { "FAILED" });
    }
    Ok(if ok { 0 } else { 1 })
}

/// `<home>/<state_dir>/lane-test/<lane>-<utc stamp>`.
fn test_root(home: &Path, state_dir: &str, lane: &str) -> PathBuf {
    let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    home.join(state_dir).join("lane-test").join(format!("{lane}-{}", Utc::now().format("%Y%m%dT%H%M%S%.3fZ")))
}

/// Test every side of `lane`, each in its own directory under `root`. A side that cannot even be built
/// is a failed report, not an error, so every side is always reported.
pub fn test_lane(set: &ConfigSet, lane: &Lane, root: &Path, wall_s: u64) -> Vec<SideReport> {
    let repo = kads_job::brief::repo_path(set);
    let probes = match probes(set, lane, &repo, root) {
        Ok(p) => p,
        Err(e) => {
            return vec![SideReport {
                side: "lane".into(),
                model: kads_core_label(lane),
                account: None,
                ok: false,
                detail: format!("cannot build the lane's runner: {e:#}"),
                run_dir: root.to_path_buf(),
                seconds: 0.0,
                cost_usd: 0.0,
                tokens: 0,
            }]
        }
    };
    probes.into_iter().map(|p| run_probe(set, lane, p, &repo, root, wall_s)).collect()
}

fn kads_core_label(lane: &Lane) -> String {
    crate::lane::runner_label(lane)
}

fn probes(set: &ConfigSet, lane: &Lane, repo: &Path, root: &Path) -> Result<Vec<Probe>> {
    let is_clef = |model: &str| set.model_provider(model).is_some_and(|p| p.adapter == "clef");
    if let Some(runner) = &lane.runner {
        let account = set.session_account(lane, None);
        let sides: Vec<Side> = runner_sides(set, runner, &format!("lane '{}'", lane.name))?;
        return Ok(sides
            .into_iter()
            .map(|s| Probe {
                clef: is_clef(&s.model),
                account: side_account_name(set, account.as_deref(), &s.model),
                side: s.side,
                model: s.model,
                runner: s.runner,
                caps: s.caps,
                prefix: Vec::new(),
                env_allow: None,
            })
            .collect());
    }
    // A lane with no runner: the agents of the roles it serves.
    let mut out = Vec::new();
    for role in lane.roles.iter().flatten().filter_map(|r| set.role(r)) {
        for agent_name in &role.agents {
            let Some(agent) = set.agent_view(agent_name) else { continue };
            let (runner, model, caps) = build_agent_runner(set, &agent, &format!("agent '{agent_name}'"))?;
            let account = set.session_account(lane, Some(agent_name));
            let spec = account.as_deref().and_then(|a| account_spec(set, a));
            let (prefix, env_allow) = agent_jail(set, &agent, repo, &root.join(format!("agent-{agent_name}")), spec.as_ref(), &runner.name())?;
            out.push(Probe {
                clef: is_clef(&model),
                side: format!("agent {agent_name}"),
                model,
                runner,
                caps,
                account,
                prefix,
                env_allow,
            });
        }
    }
    Ok(out)
}

/// The prefix an agent's own sandbox profile puts around its session, as the agent engine applies it
/// (the worktree is the checkout, read-only). No profile, or backend `none` on an unsandboxed agent: no
/// prefix, and the provider's jail applies as for any runner.
fn agent_jail(
    set: &ConfigSet,
    agent: &kads_core::config::Agent,
    repo: &Path,
    run_dir: &Path,
    account: Option<&AccountSpec>,
    adapter: &str,
) -> Result<(Vec<String>, Option<Vec<String>>)> {
    let Some(profile) = agent.sandbox.as_deref().and_then(|n| set.sandbox(n)) else {
        return Ok((Vec::new(), None));
    };
    let ctx = SandboxCtx {
        worktree: Some(repo.to_path_buf()),
        run_dir: run_dir.to_path_buf(),
        tmp: run_dir.join("tmp"),
        repo_root: repo.to_path_buf(),
        instance: set.dir.clone(),
        account_dirs: account
            .map(|a| a.config_dir.clone())
            .filter(|d| !d.as_os_str().is_empty() && d.is_dir())
            .into_iter()
            .collect(),
        unit_branch: "kads-lane-test".into(),
        adapter: adapter.to_string(),
        unsandboxed: agent.unsandboxed,
        git_write: Vec::new(),
        extra_ro: Vec::new(),
    };
    let w = if profile.backend == "bwrap" && writes_worktree(profile) {
        wrap_read_only_worktree(profile, &ctx)
    } else {
        wrap(profile, &ctx)
    }
    .map_err(|e| anyhow::anyhow!("agent sandbox {}: {e}", profile.name))?;
    Ok((w.prefix, w.env_allow))
}

fn run_probe(set: &ConfigSet, lane: &Lane, p: Probe, repo: &Path, root: &Path, wall_s: u64) -> SideReport {
    let slug: String = p.side.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    let run_dir = root.join(&slug);
    let fail = |detail: String| SideReport {
        side: p.side.clone(),
        model: p.model.clone(),
        account: p.account.clone(),
        ok: false,
        detail,
        run_dir: run_dir.clone(),
        seconds: 0.0,
        cost_usd: 0.0,
        tokens: 0,
    };
    if let Err(e) = fs::create_dir_all(&run_dir) {
        return fail(format!("cannot create the run directory: {e}"));
    }
    let account = match p.account.as_deref() {
        Some(name) => match account_spec(set, name) {
            Some(spec) => Some(spec),
            None => return fail(format!("account '{name}' is not in accounts.toml")),
        },
        None => None,
    };
    let mut caps = p.caps.clone();
    caps.wall_s = if caps.wall_s == 0 { wall_s } else { caps.wall_s.min(wall_s) };
    let req = SessionRequest {
        unit: "lane-test".into(),
        lane: lane.name.clone(),
        role: LaneRole::Review,
        purpose: "lane-test".into(),
        model: p.model.clone(),
        effort: None,
        prompt: if p.clef { CLEF_PROMPT.to_string() } else { PROMPT.to_string() },
        cwd: if p.clef { run_dir.clone() } else { repo.to_path_buf() },
        run_dir: run_dir.clone(),
        write: false,
        resume: None,
        account,
        caps,
        env: Default::default(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: p.prefix.clone(),
        env_allow: p.env_allow.clone(),
        duet: None,
    };
    let _ = fs::write(run_dir.join("prompt.md"), &req.prompt);
    let t0 = std::time::Instant::now();
    let result = p.runner.run(&req, &CancelToken::default());
    let seconds = t0.elapsed().as_secs_f64();
    let r = match result {
        Ok(r) => r,
        Err(e) => {
            let mut rep = fail(format!("{} adapter error: {e}{}", p.runner.name(), log_hint(&run_dir.join("session.log"))));
            rep.seconds = seconds;
            return rep;
        }
    };
    let _ = fs::write(run_dir.join("answer.txt"), &r.text);
    let (ok, detail) = judge(&r.outcome, &r.text, p.clef);
    SideReport {
        side: p.side,
        model: p.model,
        account: p.account,
        ok,
        detail: if ok { detail } else { format!("{detail}{}", log_hint(&r.log_path)) },
        run_dir,
        seconds,
        cost_usd: r.usage.cost_usd,
        tokens: r.usage.total_tokens(),
    }
}

/// Pass or fail, and the one-line reason, from a finished session.
pub fn judge(outcome: &Outcome, text: &str, clef: bool) -> (bool, String) {
    let answer: String = text.trim().chars().take(160).collect();
    match outcome {
        Outcome::Completed { rc: 0 } if clef && !answer.is_empty() => (true, format!("answered {answer}")),
        Outcome::Completed { rc: 0 } if text.contains(MARKER) => (true, format!("answered {answer}")),
        Outcome::Completed { rc: 0 } if answer.is_empty() => (false, "exit 0 but no answer was captured".into()),
        Outcome::Completed { rc: 0 } => (false, format!("exit 0 but the answer lacks {MARKER}: {answer}")),
        Outcome::Completed { rc } => (false, format!("exit {rc}{}", if answer.is_empty() { String::new() } else { format!(": {answer}") })),
        Outcome::Refused { reason, .. } => (false, format!("refused: {reason}")),
        Outcome::Limit { reason, until, .. } => (
            false,
            format!("usage limit: {reason}{}", until.map(|u| format!(" (until {u})")).unwrap_or_default()),
        ),
        Outcome::Transient { reason } => (false, format!("transient provider error: {reason}")),
        Outcome::Killed { reason } => (false, format!("stopped: {reason:?}")),
        Outcome::Stalled { reason } => (false, format!("stalled: {reason:?}")),
        Outcome::DriverError { reason } => (false, format!("driver error: {reason}")),
    }
}

/// The last lines of a session log, to put the CLI's own words beside a failure.
fn log_hint(log: &Path) -> String {
    let text = kads_adapters::tail(log, 2000);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return String::new();
    }
    let last: Vec<String> = lines[lines.len().saturating_sub(4)..]
        .iter()
        .map(|l| l.chars().take(200).collect::<String>())
        .collect();
    format!(" | log: {}", last.join(" / "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kads_adapters::StopReason;

    #[test]
    fn a_completed_answer_with_the_marker_passes_and_everything_else_fails_with_a_reason() {
        assert!(judge(&Outcome::Completed { rc: 0 }, "KADS-LANE-OK", false).0);
        assert!(judge(&Outcome::Completed { rc: 0 }, "  KADS-LANE-OK\n", false).0);
        let (ok, why) = judge(&Outcome::Completed { rc: 0 }, "", false);
        assert!(!ok && why.contains("no answer"), "{why}");
        let (ok, why) = judge(&Outcome::Completed { rc: 0 }, "hello", false);
        assert!(!ok && why.contains("lacks KADS-LANE-OK"), "{why}");
        let (ok, why) = judge(&Outcome::Completed { rc: 1 }, "There's an issue with the selected model", false);
        assert!(!ok && why.starts_with("exit 1: There's an issue"), "{why}");
        let (ok, why) = judge(&Outcome::Refused { reason: "exited rc=1 with no tokens".into(), until: None }, "", false);
        assert!(!ok && why.starts_with("refused:"), "{why}");
        let (ok, why) = judge(&Outcome::Limit { reason: "weekly limit".into(), until: None, window: None }, "", false);
        assert!(!ok && why.contains("usage limit: weekly limit"), "{why}");
        let (ok, why) = judge(&Outcome::Stalled { reason: StopReason::WallTimeout { secs: 5 } }, "", false);
        assert!(!ok && why.contains("WallTimeout"), "{why}");
        assert!(judge(&Outcome::Completed { rc: 0 }, "{\"ok\":{\"noul\":1}}", true).0, "a Clef answer needs no marker");
    }
}
