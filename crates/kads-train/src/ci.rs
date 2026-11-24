//! Hosted CI for the train's fix base (D-62, a port of `qwen/train_ci.py`). CI is off by default.
//!
//! Two named policies gate it. `[ci] push_policy` gates the submit step, the only step that pushes:
//! the secret scan, then `[ci] command` in a CI checkout at the train's sha. `[ci] watch_policy`
//! gates the poll step, which only reads: [`crate::ci_watch`]. `[ci] enabled` gates both, and a
//! disabled config runs no command at all. KADS never runs `git push` itself. The configured
//! `command` is the one place a push happens, and it is an operator's argv with no shell.
//!
//! The submit step is attempted once per (train, sha). Its outcome is stored in kv `ci.status`, and
//! a failed attempt is not retried for that sha. Clear the key to try again.

use crate::repair::resolve_base;
use crate::train::{current_fix_base, LOCK_KEY};
use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::policy::{ci_push_refusal, placeholders_in, PolicyFile, CI_PLACEHOLDERS};
use kads_core::config::repo::RepoFile;
use kads_core::config::ConfigSet;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_job::checks::git;
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// kv key of the last CI attempt (a [`CiRecord`]). One key: the train and sha it names are the
/// "once per (train, sha)" memory.
pub const STATUS_KEY: &str = "ci.status";
/// kv prefix of the accepted CI repairs (one [`crate::ci_repair`] record per unit).
pub const REPAIR_PREFIX: &str = "ci.repair.";
/// kv prefix of the failed runs already handled by the poll (`<run id>:<attempt>`).
pub const HANDLED_PREFIX: &str = "ci.handled.";
/// The reason a disabled `[ci]` gives. Kept as the text the supervisor has always reported.
pub const DISABLED: &str = "CI is disabled (policy.toml [ci] enabled = false)";

/// `Ok` only when CI is enabled and its push policy is active. This is the submit gate.
pub fn ci_allowed(policy: &PolicyFile, active: &dyn Fn(&str) -> bool) -> Result<(), String> {
    named_gate(policy, active, &policy.ci.push_policy, "push_policy", "submit")
}

/// `Ok` only when CI is enabled and its watch policy is active. This is the poll gate.
pub fn watch_allowed(policy: &PolicyFile, active: &dyn Fn(&str) -> bool) -> Result<(), String> {
    named_gate(policy, active, &policy.ci.watch_policy, "watch_policy", "watching")
}

fn named_gate(
    policy: &PolicyFile,
    active: &dyn Fn(&str) -> bool,
    named: &str,
    key: &str,
    what: &str,
) -> Result<(), String> {
    if !policy.ci.enabled {
        return Err(DISABLED.into());
    }
    let name = named.trim();
    if name.is_empty() {
        return Err(format!("CI {what} needs the policy named in [ci] {key} to be active"));
    }
    if !active(name) {
        return Err(format!("CI {what} needs the policy {name} (named in [ci] {key}) to be active"));
    }
    Ok(())
}

/// Whether each named `[[policy]]` is in force at the world's time: the same test dispatch uses.
pub fn policy_active<'a>(set: &'a kads_core::config::ConfigSet, world: &'a kads_dispatch::World) -> impl Fn(&str) -> bool + 'a {
    move |name: &str| kads_dispatch::expr_ctx::policy_active(set, world, name, 0)
}

/// One line for `why`: the submit gate in words.
pub fn ci_status(policy: &PolicyFile, active: &dyn Fn(&str) -> bool) -> String {
    match ci_allowed(policy, active) {
        Ok(()) => format!("ci: submit allowed (push policy {} active)", policy.ci.push_policy.trim()),
        Err(e) => format!("ci: submit blocked: {e}"),
    }
}

/// One line for `why`: the watch gate in words.
pub fn watch_status(policy: &PolicyFile, active: &dyn Fn(&str) -> bool) -> String {
    match watch_allowed(policy, active) {
        Ok(()) => format!("ci: watch allowed (watch policy {} active)", policy.ci.watch_policy.trim()),
        Err(e) => format!("ci: watch blocked: {e}"),
    }
}

/// The last CI attempt, as stored in kv [`STATUS_KEY`].
///
/// `status` is one of: `submitting`, `submitted`, `scan-failed`, `push-failed`, `blocked`,
/// `obsolete`, `running`, `waiting-for-actions`, `incomplete`, `failed`, `passed` (green with
/// verified ctest evidence), `unverified-green`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CiRecord {
    pub train: String,
    pub sha: String,
    pub status: String,
    pub at: String,
    /// The pushed branch name (`[ci] ref_template` rendered).
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default)]
    pub detail: String,
    /// The workflow runs seen by the last poll, as the poll summarised them.
    #[serde(default)]
    pub runs: Vec<Value>,
    /// True for a train candidate (`push_on` "candidate"): its train is not yet the fix base, and the
    /// poll still watches its runs. False for a promoted fix base (and for records written before D-82).
    #[serde(default)]
    pub candidate: bool,
}

/// The candidate push the train makes after its merges and repairs (D-82). `merged` are the units the
/// candidate merged (for `[ci] submit_after_fixes`, D-152). Returns the step as one
/// line for the train's notes, or None when CI is off or `push_on` has no "candidate" (no CI
/// world is read then). It never fails the train: a read or a push error is reported in the line.
#[allow(clippy::too_many_arguments)]
pub fn push_candidate(
    store: &Store,
    repo: &RepoFile,
    set: &ConfigSet,
    state_dir: &Path,
    now: DateTime<Utc>,
    train: &str,
    sha: &str,
    merged: &[String],
) -> Option<String> {
    if !set.policy.ci.enabled || !set.policy.ci.push_on.iter().any(|w| w == "candidate") {
        return None;
    }
    let world = match crate::sweep::dispatch_world(set, store, now, kads_dispatch::Resources::default()) {
        Ok(world) => world,
        Err(e) => return Some(format!("hosted CI candidate push skipped: world unreadable ({e:#})")),
    };
    let active = policy_active(set, &world);
    let env = CiEnv { repo, policy: &set.policy, active: &active, state_dir, now };
    Some(format!("hosted CI candidate: {}", describe(submit_candidate_merged(store, &env, train, sha, merged))))
}

/// The result of one step. `Skipped` names the policy or precondition that stopped it.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Skipped(String),
    Ran(String),
}

/// What a step needs from the instance. Built by the caller (the supervisor or `why`).
pub struct CiEnv<'a> {
    pub repo: &'a RepoFile,
    pub policy: &'a PolicyFile,
    pub active: &'a dyn Fn(&str) -> bool,
    /// Directory for command logs. Each sha gets its own folder below it.
    pub state_dir: &'a Path,
    pub now: DateTime<Utc>,
}

/// Placeholder values for one train and sha. `base` and `run_id` are added only where they apply.
pub fn values(train: &str, sha: &str, reference: &str) -> Vec<(&'static str, String)> {
    vec![
        ("train", train.to_string()),
        ("train_short", train.rsplit('/').next().unwrap_or(train).to_string()),
        ("sha", sha.to_string()),
        ("sha12", sha.chars().take(12).collect()),
        ("remote_ref", reference.to_string()),
    ]
}

/// Fills the placeholders of each argv element. A name with no value here is an error.
pub fn render(argv: &[String], vals: &[(&str, String)]) -> Result<Vec<String>, String> {
    argv.iter()
        .map(|arg| {
            let mut out = arg.clone();
            for name in placeholders_in(arg) {
                if !CI_PLACEHOLDERS.contains(&name.as_str()) {
                    return Err(format!("unknown placeholder {{{name}}} in [ci]"));
                }
                let Some((_, value)) = vals.iter().find(|(k, _)| *k == name) else {
                    return Err(format!("placeholder {{{name}}} is not available for this [ci] command"));
                };
                out = out.replace(&format!("{{{name}}}"), value);
            }
            Ok(out)
        })
        .collect()
}

/// The branch name a train and sha push to, from `[ci] ref_template`.
pub fn render_ref(template: &str, train: &str, sha: &str) -> Result<String, String> {
    let vals = values(train, sha, "");
    let out = render(&[template.to_string()], &vals)?;
    Ok(out.into_iter().next().unwrap_or_default())
}

/// Runs the push command for a train. [`ci_allowed`] is checked first, so a disabled config never
/// runs it. The argv runs without a shell. `KADS_CI_BRANCH` and `KADS_CI_SHA` are set. The push
/// command is deliberately not run under `no_push_env`: pushing is its whole purpose, and the
/// policy gate is what stops it. Returns its stdout on exit 0. The output goes to a log in `log_dir`.
pub fn submit_ci(
    policy: &PolicyFile,
    active: &dyn Fn(&str) -> bool,
    train_branch: &str,
    sha: &str,
    log_dir: &Path,
) -> Result<String, String> {
    ci_allowed(policy, active)?;
    run_push(&policy.ci.command, None, train_branch, sha, log_dir)
}

fn run_push(argv: &[String], cwd: Option<&Path>, branch: &str, sha: &str, log_dir: &Path) -> Result<String, String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("[ci] command is empty".into());
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("KADS_CI_BRANCH", branch)
        .env("KADS_CI_SHA", sha)
        .stdin(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = cmd.output().map_err(|e| format!("running CI command {program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let log_name: String = sha.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let log = log_dir.join(format!("ci-{log_name}.log"));
    write_log(&log, &stdout, &stderr)?;
    if !out.status.success() {
        return Err(format!("CI command exited {} (log {})", out.status.code().unwrap_or(-1), log.display()));
    }
    Ok(stdout)
}

/// Runs a read-only (or scan) argv without a shell and under `no_push_env`. Returns stdout on exit
/// 0. When `log` is given, stdout and stderr are written there in both cases.
pub(crate) fn run_read(argv: &[String], cwd: Option<&Path>, log: Option<&Path>) -> Result<String, String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("empty [ci] command".into());
    };
    let mut cmd = Command::new(program);
    cmd.args(args).envs(kads_adapters::no_push_env()).stdin(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = cmd.output().map_err(|e| format!("running {program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if let Some(log) = log {
        write_log(log, &stdout, &stderr)?;
    }
    if !out.status.success() {
        let at = log.map(|l| format!(" (log {})", l.display())).unwrap_or_default();
        return Err(format!("{program} exited {}{at}", out.status.code().unwrap_or(-1)));
    }
    Ok(stdout)
}

fn write_log(path: &Path, stdout: &str, stderr: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    fs::write(path, format!("{stdout}\n--- stderr ---\n{stderr}")).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// The last attempt, if one was ever made.
pub fn last_record(store: &Store) -> Result<Option<CiRecord>, String> {
    match store.kv_get(STATUS_KEY).map_err(s)? {
        Some(text) => serde_json::from_str(&text).map(Some).map_err(|e| format!("ci.status unreadable: {e}")),
        None => Ok(None),
    }
}

pub(crate) fn save_record(store: &Store, rec: &CiRecord, now: DateTime<Utc>) -> Result<(), String> {
    let text = serde_json::to_string(rec).map_err(s)?;
    store.kv_set(STATUS_KEY, &text, now).map_err(s)
}

/// Records the new status and, for a status that needs a person, sends a pipeline notice.
pub(crate) fn settle(store: &Store, env: &CiEnv, rec: &mut CiRecord, status: &str, detail: String) -> Result<Step, String> {
    rec.status = status.to_string();
    rec.detail = detail.clone();
    rec.at = ts(env.now);
    save_record(store, rec, env.now)?;
    if matches!(status, "scan-failed" | "push-failed" | "blocked" | "refused" | "unverified-green") {
        notify(store, env.now, &format!("hosted CI {status} for {} at {}: {detail}", rec.train, short(&rec.sha)))?;
    }
    Ok(Step::Ran(format!("{status}: {detail}")))
}

/// Submits the fix base once: scan first, then push. Every refusal is recorded or reported, and
/// nothing is pushed unless the scan exited 0 in a checkout at the train's sha.
pub fn submit(store: &Store, env: &CiEnv) -> Result<Step, String> {
    if let Err(why) = ci_allowed(env.policy, env.active) {
        return Ok(Step::Skipped(why));
    }
    if !pushes_on(env, "promoted") {
        return Ok(Step::Skipped("[ci] push_on does not include \"promoted\"".into()));
    }
    let train = current_fix_base(store, env.repo).map_err(s)?;
    if train.trim().is_empty() {
        return Ok(Step::Skipped("no fix base is set".into()));
    }
    let repo = PathBuf::from(&env.repo.repo.path);
    let sha = resolve_base(&repo, &train).map_err(s)?;
    if let Some(prev) = last_record(store)? {
        if prev.train == train && prev.sha == sha {
            return Ok(Step::Skipped(format!("already attempted for this train and sha: {}", prev.status)));
        }
    }
    if store.kv_get(LOCK_KEY).map_err(s)?.is_some() {
        return Ok(Step::Skipped("a train holds the lock; nothing is submitted while a train runs".into()));
    }
    // D-152: with `[ci] submit_after_fixes`, the previous round's CI fixes go in first.
    if let Some(why) = crate::ci_gate::hold(store, env, &sha, &[], "promoted")? {
        return Ok(Step::Skipped(why));
    }
    push_for(store, env, &train, &sha, false)
}

/// Submits a train candidate (`push_on` includes "candidate", D-82): the `ci/` push of the sha the
/// train has just built from its merges and repairs. The train calls this while it holds the lock,
/// so the lock is not checked here. Once per (train, sha), with the same memory as [`submit`].
pub fn submit_candidate(store: &Store, env: &CiEnv, train: &str, sha: &str) -> Result<Step, String> {
    submit_candidate_merged(store, env, train, sha, &[])
}

/// [`submit_candidate`] for a candidate that merged `merged` (unit ids): with `[ci] submit_after_fixes`
/// (D-152) a CI failure unit the candidate merged counts as in, since its fix is in the pushed sha.
/// A skip is a line in the train's notes; the train goes on either way.
pub fn submit_candidate_merged(store: &Store, env: &CiEnv, train: &str, sha: &str, merged: &[String]) -> Result<Step, String> {
    if let Err(why) = ci_allowed(env.policy, env.active) {
        return Ok(Step::Skipped(why));
    }
    if !pushes_on(env, "candidate") {
        return Ok(Step::Skipped("[ci] push_on does not include \"candidate\"".into()));
    }
    if let Some(prev) = last_record(store)? {
        if prev.train == train && prev.sha == sha {
            return Ok(Step::Skipped(format!("already attempted for this train and sha: {}", prev.status)));
        }
    }
    if let Some(why) = crate::ci_gate::hold(store, env, sha, merged, "candidate")? {
        return Ok(Step::Skipped(why));
    }
    push_for(store, env, train, sha, true)
}

fn pushes_on(env: &CiEnv, word: &str) -> bool {
    env.policy.ci.push_on.iter().any(|w| w == word)
}

/// The submit steps after the gates: the push guard, the record, the checkout, the scan, the push.
/// `candidate` is true for a train candidate, whose train is not yet the fix base.
fn push_for(store: &Store, env: &CiEnv, train: &str, sha: &str, candidate: bool) -> Result<Step, String> {
    let train = train.to_string();
    let sha = sha.to_string();
    let repo = PathBuf::from(&env.repo.repo.path);
    let ci = &env.policy.ci;
    let reference = render_ref(&ci.ref_template, &train, &sha)?;
    let mut rec = CiRecord {
        train: train.clone(),
        sha: sha.clone(),
        status: "submitting".into(),
        at: ts(env.now),
        reference: reference.clone(),
        detail: String::new(),
        runs: Vec::new(),
        candidate,
    };
    // The push guard (D-82): a refused destination or argv stops here, before any command runs.
    if !ci.command.is_empty() {
        let refusal = match render(&ci.command, &values(&train, &sha, &reference)) {
            Ok(argv) => ci_push_refusal(ci, &argv, &reference),
            Err(e) => Some(e),
        };
        if let Some(why) = refusal {
            return settle(store, env, &mut rec, "refused", why);
        }
    }
    // Recorded before any command runs, so a crash or a failure is not retried for this sha.
    save_record(store, &rec, env.now)?;

    let worktree = match prepare_checkout(&repo, &ci.worktree, &sha) {
        Ok(path) => path,
        Err(e) => return settle(store, env, &mut rec, "blocked", e),
    };
    let log_dir = env.state_dir.join(&sha);
    let mut vals = values(&train, &sha, &reference);
    let base = match git(&worktree, &["merge-base", &sha, &ci.public_ref]) {
        Ok(out) => out.trim().to_string(),
        Err(e) => return settle(store, env, &mut rec, "scan-failed", format!("no public base to scan from: {e}")),
    };
    vals.push(("base", base));
    if ci.secret_scan.is_empty() {
        return settle(store, env, &mut rec, "scan-failed", "no [ci] secret_scan is configured; nothing is pushed".into());
    }
    let scan = match render(&ci.secret_scan, &vals) {
        Ok(argv) => argv,
        Err(e) => return settle(store, env, &mut rec, "scan-failed", e),
    };
    let scan_log = log_dir.join("secret-scan.log");
    if let Err(e) = run_read(&scan, Some(worktree.as_path()), Some(scan_log.as_path())) {
        return settle(store, env, &mut rec, "scan-failed", format!("secret scan did not pass; no push ({e})"));
    }
    // A newer train may have been promoted during the scan. Its candidate is then the one to submit.
    if !candidate && current_fix_base(store, env.repo).map_err(s)? != train {
        return settle(store, env, &mut rec, "obsolete", "the fix base moved during the scan; nothing pushed".into());
    }
    if ci.command.is_empty() {
        return settle(store, env, &mut rec, "blocked", "no [ci] command is configured; nothing is pushed".into());
    }
    let push = match render(&ci.command, &vals) {
        Ok(argv) => argv,
        Err(e) => return settle(store, env, &mut rec, "blocked", e),
    };
    match run_push(&push, Some(worktree.as_path()), &train, &sha, &log_dir) {
        Ok(_) => settle(store, env, &mut rec, "submitted", format!("pushed {reference}")),
        Err(e) => settle(store, env, &mut rec, "push-failed", e),
    }
}

/// The checkout the candidate is pushed from: created at `sha` when missing, otherwise it must be
/// clean and is moved to `sha`. A dirty checkout is kept as it is and refused.
fn prepare_checkout(repo: &Path, worktree: &str, sha: &str) -> Result<PathBuf, String> {
    let worktree = worktree.trim();
    if worktree.is_empty() {
        return Err("[ci] worktree is not set; nothing is pushed".into());
    }
    let path = PathBuf::from(worktree);
    if !path.exists() {
        git(repo, &["worktree", "add", "--detach", worktree, sha]).map_err(s)?;
        return Ok(path);
    }
    if !git(&path, &["status", "--porcelain"]).map_err(s)?.trim().is_empty() {
        return Err("CI checkout is dirty; preserving it, nothing pushed".into());
    }
    if git(&path, &["rev-parse", "HEAD"]).map_err(s)?.trim() != sha {
        git(&path, &["checkout", "--quiet", "--detach", sha]).map_err(s)?;
    }
    Ok(path)
}

/// Sends a pipeline notice. The supervisor's notify hook delivers it.
pub(crate) fn notify(store: &Store, now: DateTime<Utc>, text: &str) -> Result<(), String> {
    store
        .append_event(
            &EventRecord::new(EventKind::Notify, "ci", text)
                .at(now)
                .data(json!({ "severity": "pipeline", "category": "pipeline" })),
        )
        .map(|_| ())
        .map_err(s)
}

/// The one-line summary of the `ci` schedule job (D-62). Disabled returns the long-standing skip
/// text. Enabled runs the submit step, the watch step and the accepted-repair step, each under its
/// own gate, and reports each step's result or skip reason.
pub fn job_summary(
    store: &Store,
    repo: &RepoFile,
    policy: &PolicyFile,
    active: &dyn Fn(&str) -> bool,
    state_dir: &Path,
    now: DateTime<Utc>,
) -> String {
    if !policy.ci.enabled {
        return format!("skipped: {DISABLED}");
    }
    let env = CiEnv { repo, policy, active, state_dir, now };
    let submit = describe(submit(store, &env));
    let watch = describe(crate::ci_watch::poll(store, &env));
    let repairs = describe(crate::ci_repair::accept_repairs(store, &env));
    format!("submit: {submit}; watch: {watch}; repairs: {repairs}")
}

/// [`job_summary`] with the instance config (stream/train): the watch step routes new CI failures
/// through `[ci] triage_step`, reruns infrastructure failures and reports CI units no lane can take.
pub fn job_summary_cfg(
    store: &mut Store,
    set: &ConfigSet,
    active: &dyn Fn(&str) -> bool,
    state_dir: &Path,
    now: DateTime<Utc>,
) -> String {
    let policy = &set.policy;
    if !policy.ci.enabled {
        return format!("skipped: {DISABLED}");
    }
    let env = CiEnv { repo: &set.repo, policy, active, state_dir, now };
    let submit = describe(submit(store, &env));
    let watch = describe(crate::ci_watch::poll_cfg(store, &env, set));
    let repairs = describe(crate::ci_repair::accept_repairs(store, &env));
    format!("submit: {submit}; watch: {watch}; repairs: {repairs}")
}

/// A step's result as one line: `skipped: <reason>`, its text, or `failed: <error>`.
pub fn describe(result: Result<Step, String>) -> String {
    match result {
        Ok(Step::Skipped(reason)) => format!("skipped: {reason}"),
        Ok(Step::Ran(text)) => text,
        Err(e) => format!("failed: {e}"),
    }
}

/// Lines for `kads why --train`: the submit and watch gates, the last attempt, the local repairs.
pub fn why_lines(store: &Store, policy: &PolicyFile, active: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out = vec![ci_status(policy, active), watch_status(policy, active)];
    match last_record(store) {
        Ok(Some(rec)) => out.push(format!(
            "ci run: {} for {} {} ({}) at {}: {}",
            rec.status,
            rec.train,
            short(&rec.sha),
            rec.reference,
            rec.at,
            rec.detail
        )),
        Ok(None) => out.push("ci run: nothing submitted".into()),
        Err(e) => out.push(format!("ci run: {e}")),
    }
    let local = store
        .kv_prefix(REPAIR_PREFIX)
        .map(|rows| rows.iter().filter(|(_, v)| v.contains("\"status\":\"local\"")).count())
        .unwrap_or(0);
    out.push(format!("ci repairs: {local} accepted locally, none pushed"));
    out
}

pub(crate) fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

pub(crate) fn s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}
