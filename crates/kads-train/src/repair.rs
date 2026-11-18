//! Verified train repairs (D-58), ported from `qwen/train_sol.py` (queue_repair, verify_repair,
//! check_command, pending_repairs, apply_repairs, promoted_repairs, checkout).
//!
//! A repair is a commit made on top of a failed train's head, in its own worktree. It is queued
//! only after structured checks pass. A check is data, never shell text: `gate` names a script
//! from the `[repair]` allow-list, and `ctest` names a regex plus the build targets that must be
//! rebuilt first. The train applies pending repairs for its current base only; promotion marks
//! the applied ones `promoted`. Nothing here relaxes the train's own bar or gates.
//!
//! Checks run through a [`Runner`] so tests can answer from a table. Production uses
//! [`ShellRunner`], which runs the argv through `sh` with each argument single-quoted.

use crate::sweep::{Containment, GitContainment};
use crate::train::{ensure_clean, git_rc};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_adapters::sandbox::{git_config_path, git_write_paths, wrap, SandboxCtx};
use kads_adapters::{filter_env, no_push_env};
use kads_core::config::repo::RepairCfg;
use kads_core::config::sandboxes::Sandbox;
use kads_job::checks::{git, sh};
use kads_store::{RepairRecord, Store, REPAIR_PENDING, REPAIR_REVIEW};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Commit identity for repair commits (the Python used a Sol identity).
const IDENT: [&str; 4] = ["-c", "user.name=KADS train repair", "-c", "user.email=noreply@kads.invalid"];
/// Refusal for a model check that is not a registered gate or a targeted ctest.
const REFUSED_CHECK: &str = "expected a registered gate check or a nonempty targeted ctest regex";
/// Build target names: the same shape the Python accepted.
const TARGET_RE: &str = r"^[A-Za-z0-9_][A-Za-z0-9_.+-]*$";

/// One structured verification. Built only by [`parse_check`], from the model's JSON or from the
/// config's always-run gates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// A registered gate script, run with `bash` in the repair worktree.
    Gate { script: String },
    /// A targeted ctest. `targets` are rebuilt with cmake before the test runs.
    Ctest { regex: String, targets: Vec<String> },
}

/// A repair as the model describes it, after parsing.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub summary: String,
    pub checks: Vec<Check>,
    pub supersedes: Vec<String>,
}

/// One verification command that ran, as stored on the repair row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Proof {
    pub argv: Vec<String>,
    pub cwd: String,
    pub exit: i32,
    pub log: String,
}

/// The fix base a repair is queued under, and the failed train it repairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// Fix base name, e.g. `050/m0-train-26`.
    pub base: String,
    /// The failed train's name.
    pub train: String,
}

/// Where one repair attempt happens: the job, the repair worktree, the failed head the repair
/// commit sits on, and the directory the verification logs go to.
#[derive(Debug, Clone, Copy)]
pub struct Attempt<'a> {
    pub job: &'a Job,
    pub wt: &'a Path,
    pub source_head: &'a str,
    pub logs: &'a Path,
}

/// Runs one verification argv in `cwd`, appending its output to `log`. Returns the exit code
/// (124 on timeout, 127 when it cannot start).
pub trait Runner {
    fn run(&self, argv: &[String], cwd: &Path, log: &Path) -> i32;
}

/// Production runner: `sh -c` over the argv, each argument single-quoted, with the repo's
/// timeout. The argv comes from config and from parsed checks, never from model text.
pub struct ShellRunner {
    pub timeout: Duration,
}

impl Runner for ShellRunner {
    fn run(&self, argv: &[String], cwd: &Path, log: &Path) -> i32 {
        sh(&shell_join(argv), cwd, self.timeout, log).rc
    }
}

/// Where a repair's checks run: `wt` is the repair worktree, the jail's writable worktree; `repo`
/// is the repository it was checked out from; `instance` is the instance home (`{instance}`);
/// `logs` holds the check logs and the jail's run directory, and `logs/tmp` its temp directory.
#[derive(Debug, Clone, Copy)]
pub struct CheckSite<'a> {
    pub wt: &'a Path,
    pub repo: &'a Path,
    pub instance: &'a Path,
    pub logs: &'a Path,
}

/// Runs each check inside a sandbox profile (D-58 jail). The argv is wrapped by the bwrap `prefix`,
/// and the command runs under `env -i` with `env`: the profile's environment allowlist taken from
/// the host, `[repair.env]`, the temp directory, and the no-push variables. Nothing from the host is
/// inherited beyond that.
#[derive(Debug, Clone, PartialEq)]
pub struct JailedRunner {
    pub timeout: Duration,
    /// The bwrap argv prefix, ending in `--`.
    pub prefix: Vec<String>,
    /// The environment the wrapped command receives.
    pub env: BTreeMap<String, String>,
}

impl JailedRunner {
    /// The shell line for one check, built and not run: `env -i K=V... <prefix> sh -c 'cd <cwd> &&
    /// <argv>'`. The `cd` runs inside the jail, because bwrap's own chdir is the worktree.
    pub fn command_line(&self, argv: &[String], cwd: &Path) -> String {
        let mut words: Vec<String> = vec!["env".into(), "-i".into()];
        words.extend(self.env.iter().map(|(k, v)| format!("{k}={v}")));
        words.extend(self.prefix.iter().cloned());
        words.push("sh".into());
        words.push("-c".into());
        words.push(format!("cd {} && {}", shell_join(&[cwd.display().to_string()]), shell_join(argv)));
        shell_join(&words)
    }
}

impl Runner for JailedRunner {
    fn run(&self, argv: &[String], cwd: &Path, log: &Path) -> i32 {
        sh(&self.command_line(argv, cwd), cwd, self.timeout, log).rc
    }
}

/// The jailed runner for one check site under `profile`, with the worktree writable. Creates the
/// jail's run and temp directories (under `site.logs`), as the session wrapper does.
pub fn jailed_runner(cfg: &RepairCfg, profile: &Sandbox, site: CheckSite<'_>) -> Result<JailedRunner> {
    let ctx = SandboxCtx {
        worktree: Some(site.wt.to_path_buf()),
        run_dir: site.logs.to_path_buf(),
        tmp: site.logs.join("tmp"),
        repo_root: site.repo.to_path_buf(),
        instance: site.instance.to_path_buf(),
        account_dirs: Vec::new(),
        unit_branch: String::new(),
        adapter: "repair".into(),
        unsandboxed: false,
        git_write: git_write_paths(site.wt),
        extra_ro: git_config_path(site.wt).into_iter().collect(),
    };
    let wrapper = wrap(profile, &ctx).map_err(|e| anyhow!("repair checks: {e}"))?;
    let mut env: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    filter_env(&mut env, &wrapper.env_allow.clone().unwrap_or_default());
    env.extend(cfg.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    env.insert("TMPDIR".into(), ctx.tmp.display().to_string());
    // Re-applied last, as the adapters do: no configured variable switches pushing back on.
    env.extend(no_push_env());
    Ok(JailedRunner { timeout: Duration::from_secs(cfg.check_timeout_s), prefix: wrapper.prefix, env })
}

/// The runner for a repair's checks: unjailed ([`ShellRunner`]) when `[repair] sandbox` is empty,
/// otherwise [`JailedRunner`] under the named profile from `profiles`.
pub fn check_runner(cfg: &RepairCfg, profiles: &[Sandbox], site: CheckSite<'_>) -> Result<Box<dyn Runner>> {
    if cfg.sandbox.trim().is_empty() {
        return Ok(Box::new(ShellRunner { timeout: Duration::from_secs(cfg.check_timeout_s) }));
    }
    let profile = profiles
        .iter()
        .find(|p| p.name == cfg.sandbox)
        .ok_or_else(|| anyhow!("[repair] sandbox '{}' is not a profile in sandboxes.toml", cfg.sandbox))?;
    Ok(Box::new(jailed_runner(cfg, profile, site)?))
}

/// POSIX single-quoting of each argument, joined with spaces.
pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn stamp() -> i64 {
    Utc::now().timestamp_nanos_opt().unwrap_or_default()
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).filter(|l| !l.trim().is_empty()).collect()
}

/// Parses one model-supplied check. Only `gate` (script in `allowed_gates`) and `ctest` (non-empty
/// regex and valid targets) are accepted; other kinds and unexpected fields are refused.
pub fn parse_check(value: &Value, cfg: &RepairCfg) -> Result<Check> {
    let obj = value.as_object().ok_or_else(|| anyhow!("repair checks must be objects"))?;
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
    let allowed: &[&str] = match kind {
        "gate" => &["kind", "script"],
        "ctest" => &["kind", "regex", "targets"],
        _ => bail!(REFUSED_CHECK),
    };
    if let Some(extra) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        bail!("repair check field '{extra}' is not part of a {kind} check");
    }
    match kind {
        "gate" => {
            let script = obj.get("script").and_then(Value::as_str).unwrap_or("");
            if !cfg.allowed_gates.iter().any(|g| g == script) {
                bail!(REFUSED_CHECK);
            }
            Ok(Check::Gate { script: script.to_string() })
        }
        _ => {
            let regex = obj.get("regex").and_then(Value::as_str).unwrap_or("");
            if regex.trim().is_empty() {
                bail!(REFUSED_CHECK);
            }
            let target_re = Regex::new(TARGET_RE)?;
            let targets: Vec<String> = match obj.get("targets") {
                None => Vec::new(),
                Some(v) => v
                    .as_array()
                    .ok_or_else(|| anyhow!("ctest repair checks must name the affected build targets, including the test binary"))?
                    .iter()
                    .map(|t| t.as_str().map(str::to_string).ok_or_else(|| anyhow!("build targets must be strings")))
                    .collect::<Result<_>>()?,
            };
            if targets.is_empty() || targets.iter().any(|t| !target_re.is_match(t)) {
                bail!("ctest repair checks must name the affected build targets, including the test binary");
            }
            Ok(Check::Ctest { regex: regex.to_string(), targets })
        }
    }
}

/// Parses a repair JSON object: `summary` (required), `checks` (a list, default empty) and
/// `supersedes` (a list of repair ids, default empty).
pub fn parse_spec(value: &Value, cfg: &RepairCfg) -> Result<Spec> {
    const NEEDS: &str = "repair needs a summary and verification checks";
    let obj = value.as_object().ok_or_else(|| anyhow!(NEEDS))?;
    let summary = obj.get("summary").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if summary.is_empty() {
        bail!(NEEDS);
    }
    let checks = match obj.get("checks") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or_else(|| anyhow!("repair.checks must be a list"))?
            .iter()
            .map(|c| parse_check(c, cfg))
            .collect::<Result<Vec<_>>>()?,
    };
    let supersedes = match obj.get("supersedes") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or_else(|| anyhow!("repair.supersedes must list pending repair IDs replaced by this correction"))?
            .iter()
            .map(|s| {
                s.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow!("repair.supersedes must list pending repair IDs replaced by this correction"))
            })
            .collect::<Result<_>>()?,
    };
    Ok(Spec { summary, checks, supersedes })
}

/// The ctest argv for a regex, and the directory it runs in (under the repair worktree).
pub fn ctest_command(cfg: &RepairCfg, wt: &Path, regex: &str) -> (Vec<String>, PathBuf) {
    let argv = [
        "ctest",
        "-R",
        regex,
        &format!("-j{}", cfg.ctest_jobs),
        "--timeout",
        &cfg.ctest_timeout_s.to_string(),
        "--no-tests=error",
        "--output-on-failure",
    ];
    (argv.iter().map(|s| s.to_string()).collect(), wt.join(&cfg.tests_dir))
}

/// The argv and directory a check runs in.
pub fn check_command(cfg: &RepairCfg, wt: &Path, check: &Check) -> (Vec<String>, PathBuf) {
    match check {
        Check::Gate { script } => (vec!["bash".into(), script.clone()], wt.to_path_buf()),
        Check::Ctest { regex, .. } => ctest_command(cfg, wt, regex),
    }
}

/// Runs the always-run gates, then each model check (a ctest is rebuilt first). A source change
/// needs at least one ctest. The first failing command stops the run with an error that names
/// its log. Returns every command that ran, in order.
pub fn verify(
    cfg: &RepairCfg,
    runner: &dyn Runner,
    wt: &Path,
    spec: &Spec,
    paths: &[String],
    logs: &Path,
) -> Result<Vec<Proof>> {
    let behavior = paths.iter().any(|p| !cfg.metadata_files.contains(p) && !p.starts_with(&cfg.docs_prefix));
    let has_ctest = spec.checks.iter().any(|c| matches!(c, Check::Ctest { .. }));
    if behavior && !has_ctest {
        bail!("source repairs require a rebuilt targeted ctest, including a regression for changed behavior");
    }
    let mut checks: Vec<Check> = cfg.gate_checks.iter().map(|s| Check::Gate { script: s.clone() }).collect();
    checks.extend(spec.checks.iter().cloned());

    let mut proof = Vec::new();
    let mut seen: BTreeSet<(Vec<String>, PathBuf)> = BTreeSet::new();
    for check in &checks {
        let (argv, cwd) = check_command(cfg, wt, check);
        if !seen.insert((argv.clone(), cwd.clone())) {
            continue;
        }
        if let Check::Ctest { targets, .. } = check {
            for prep in &cfg.prep {
                run_checked(runner, prep, wt, logs, &mut proof)?;
            }
            let mut build = vec![
                "cmake".to_string(),
                "--build".into(),
                wt.join(&cfg.build_dir).display().to_string(),
                "--target".into(),
            ];
            build.extend(targets.iter().cloned());
            build.push(format!("-j{}", cfg.build_jobs));
            run_checked(runner, &build, wt, logs, &mut proof)?;
        }
        run_checked(runner, &argv, &cwd, logs, &mut proof)?;
    }
    Ok(proof)
}

fn run_checked(
    runner: &dyn Runner,
    argv: &[String],
    cwd: &Path,
    logs: &Path,
    proof: &mut Vec<Proof>,
) -> Result<()> {
    fs::create_dir_all(logs).with_context(|| format!("creating {}", logs.display()))?;
    let log = logs.join(format!("repair-check-{}.log", stamp()));
    let rc = runner.run(argv, cwd, &log);
    proof.push(Proof {
        argv: argv.to_vec(),
        cwd: cwd.display().to_string(),
        exit: rc,
        log: log.display().to_string(),
    });
    if rc != 0 {
        let text = fs::read_to_string(&log).unwrap_or_default();
        let tail: String = text.chars().rev().take(6000).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("repair verification failed: {argv:?}, exit {rc}; {}\n{tail}", log.display());
    }
    Ok(())
}

/// The changed paths that are gate enforcement rather than declared inputs: under `protected_prefix`,
/// not a metadata file, and named with a gate marker. A repair that touches one is refused. The
/// train repairs (`queue`) and the CI repairs (`ci::accept_repairs`) share this rule.
pub fn gate_enforcement_paths<'a>(cfg: &RepairCfg, paths: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    paths
        .into_iter()
        .filter(|p| {
            p.starts_with(&cfg.protected_prefix)
                && !cfg.metadata_files.contains(p)
                && {
                    let name = Path::new(p.as_str()).file_name().and_then(|n| n.to_str()).unwrap_or("");
                    cfg.gate_name_markers.iter().any(|m| name.contains(m.as_str()))
                }
        })
        .cloned()
        .collect()
}

/// The commit a fix base name resolves to in `wt`, or an error.
pub fn resolve_base(wt: &Path, base: &str) -> Result<String> {
    let commit = GitContainment { repo: wt.to_path_buf() }.resolve(base);
    if commit.is_empty() {
        bail!("fix base '{base}' does not resolve in {}", wt.display());
    }
    Ok(commit)
}

/// Pending repairs pinned to this base commit (never other bases, never promoted or superseded).
pub fn pending_for(store: &Store, base_commit: &str) -> Result<Vec<RepairRecord>> {
    Ok(store
        .repairs(Some(base_commit))?
        .into_iter()
        .filter(|r| r.status == REPAIR_PENDING)
        .collect())
}

/// Refuses a supersession that names an unknown, non-pending or other-base repair. Writes nothing.
fn check_supersedes(store: &Store, base_commit: &str, ids: &[String]) -> Result<()> {
    for id in ids {
        match store.repair(id)? {
            Some(r) if r.status == REPAIR_PENDING && r.base == base_commit => {}
            _ => bail!("supersedes names a repair that is not pending on this base"),
        }
    }
    Ok(())
}

/// Commits the worktree's edits on top of `source_head`, verifies them, and records the result as
/// a pending repair for the job's base. A failed check queues nothing and leaves the commit and
/// the tree in place, so a corrected repair built on the same worktree includes every change.
/// Refusals (no summary, bad checks, gate enforcement, bad supersession) change nothing.
pub fn queue(
    store: &mut Store,
    cfg: &RepairCfg,
    runner: &dyn Runner,
    at: Attempt<'_>,
    repair: &Value,
    now: DateTime<Utc>,
) -> Result<RepairRecord> {
    let Attempt { job, wt, source_head, logs } = at;
    if !cfg.enabled {
        bail!("train repairs are off: set [repair] enabled = true in repo.toml first");
    }
    let spec = parse_spec(repair, cfg)?;
    let base_commit = resolve_base(wt, &job.base)?;
    check_supersedes(store, &base_commit, &spec.supersedes)?;

    git(wt, &["diff", "--check"])?;
    let mut paths: BTreeSet<String> = lines(&git(wt, &["diff", "--name-only", source_head])?).into_iter().collect();
    paths.extend(lines(&git(wt, &["ls-files", "--others", "--exclude-standard"])?));
    if paths.is_empty() {
        bail!("repair requested but no changed files were produced");
    }
    let forbidden = gate_enforcement_paths(cfg, paths.iter());
    if !forbidden.is_empty() {
        bail!("repair changes gate enforcement rather than its declared inputs: {forbidden:?}");
    }
    let paths: Vec<String> = paths.into_iter().collect();
    let summary: String = spec.summary.chars().take(180).collect();
    let subject = format!("fix(train-repair): {summary}");

    if !git(wt, &["status", "--porcelain"])?.trim().is_empty() {
        let mut add: Vec<&str> = vec!["add", "--"];
        add.extend(paths.iter().map(String::as_str));
        git(wt, &add)?;
        git(wt, &["diff", "--check", source_head])?;
        let mut commit: Vec<&str> = IDENT.to_vec();
        commit.extend(["commit", "-m", subject.as_str()]);
        git(wt, &commit)?;
    }

    let proof = verify(cfg, runner, wt, &spec, &paths, logs)?;

    // One commit holding only the repair delta: parent is the failed head, tree is the worktree's.
    let id = format!("repair-{}", stamp());
    let tree = git(wt, &["rev-parse", "HEAD^{tree}"])?.trim().to_string();
    let message = format!("{subject}\n\nRepair-Id: {id}");
    let mut ct: Vec<&str> = IDENT.to_vec();
    ct.extend(["commit-tree", tree.as_str(), "-p", source_head, "-m", message.as_str()]);
    let commit = git(wt, &ct)?.trim().to_string();
    let branch = format!("fix/{id}");
    git(wt, &["branch", branch.as_str(), commit.as_str()])?;

    let record = RepairRecord {
        id,
        base: base_commit,
        base_name: job.base.clone(),
        train: job.train.clone(),
        source_head: source_head.to_string(),
        commit,
        branch,
        worktree: wt.display().to_string(),
        summary: spec.summary,
        paths,
        checks: json!(proof),
        // stream/train: with a review step, a verified repair waits for its review before any train
        // may apply it (`crate::review`).
        status: if cfg.review_step.trim().is_empty() { REPAIR_PENDING.into() } else { REPAIR_REVIEW.into() },
        supersedes: spec.supersedes,
        superseded_by: None,
        promoted_train: None,
        created: now,
        updated: now,
    };
    store.insert_repair(&record)?;
    Ok(record)
}

/// Applies each pending repair, in order, onto the train worktree (`cherry-pick`). A repair that
/// conflicts is aborted: the tree is left clean, the repair stays pending, and the error says so.
/// Returns the ids applied.
pub fn apply(wt: &Path, train: &str, pending: &[RepairRecord]) -> Result<Vec<String>> {
    for row in pending {
        let r = git_rc(
            wt,
            &["cherry-pick", "--keep-redundant-commits", "-x", row.commit.as_str()],
        )?;
        if r.rc != 0 {
            let _ = git_rc(wt, &["cherry-pick", "--abort"]);
            ensure_clean(wt)?;
            let why = if r.stderr.trim().is_empty() { r.stdout.trim() } else { r.stderr.trim() };
            bail!(
                "Sol repair {} could not apply to {train}: {}; repair checkout and commit preserved",
                row.id,
                tail(why, 1500)
            );
        }
    }
    Ok(pending.iter().map(|r| r.id.clone()).collect())
}

/// [`apply`] that never stops the train (stream/train): a pending repair that does not apply (it
/// conflicts with the merges, or another repair took its place) is aborted, set aside (status
/// `set-aside`, once) and reported with a notice, and the next one is tried. Returns the repairs
/// applied, in order. Imported repairs that overlap each other would otherwise abort every train.
pub fn apply_or_set_aside(
    store: &mut Store,
    wt: &Path,
    train: &str,
    pending: &[RepairRecord],
    now: DateTime<Utc>,
    notes: &mut Vec<String>,
) -> Result<Vec<RepairRecord>> {
    use kads_core::model::EventKind;
    use kads_core::records::EventRecord;
    let mut applied = Vec::new();
    for row in pending {
        let r = git_rc(wt, &["cherry-pick", "--keep-redundant-commits", "-x", row.commit.as_str()])?;
        if r.rc == 0 {
            applied.push(row.clone());
            continue;
        }
        let files = git(wt, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
        let _ = git_rc(wt, &["cherry-pick", "--abort"]);
        ensure_clean(wt)?;
        let files: Vec<String> = lines(&files);
        let why = if files.is_empty() { tail(r.stderr.trim(), 300) } else { files.join(", ") };
        if store.set_repair_status(&row.id, REPAIR_PENDING, kads_store::REPAIR_SET_ASIDE, now)? {
            let text = format!("Train repair {} ({}) does not apply to {train} and was set aside: {why}", row.id, row.summary);
            store.append_event(&EventRecord::new(EventKind::Train, "train", text.clone()).at(now).data(json!({ "repair": row.id })))?;
            store.append_event(
                &EventRecord::new(EventKind::Notify, "train", text)
                    .at(now)
                    .data(json!({ "severity": "pipeline", "category": "train" })),
            )?;
        }
        notes.push(format!("repair {} set aside: does not apply ({why})", row.id));
    }
    Ok(applied)
}

/// Marks the applied repairs promoted by `train`. Only pending rows on `base_commit` change.
pub fn mark_promoted(store: &mut Store, base_commit: &str, train: &str, applied: &[String], now: DateTime<Utc>) -> Result<usize> {
    if applied.is_empty() {
        return Ok(0);
    }
    Ok(store.mark_repairs_promoted(base_commit, train, applied, now)?)
}

/// A new repair worktree at `rev`, under `trees_dir`. Existing trees are never touched.
pub fn checkout(cfg: &RepairCfg, repo: &Path, rev: &str) -> Result<PathBuf> {
    if !cfg.enabled {
        bail!("train repairs are off: set [repair] enabled = true in repo.toml first");
    }
    if cfg.trees_dir.trim().is_empty() {
        bail!("[repair] trees_dir is not set");
    }
    let trees = PathBuf::from(&cfg.trees_dir);
    fs::create_dir_all(&trees).with_context(|| format!("creating {}", trees.display()))?;
    let name = rev.rsplit('/').next().unwrap_or(rev);
    let path = trees.join(format!("{name}-{}", stamp()));
    git(repo, &["worktree", "add", "--detach", path.display().to_string().as_str(), rev])?;
    Ok(path)
}

fn tail(text: &str, max: usize) -> String {
    let rev: String = text.chars().rev().take(max).collect();
    rev.chars().rev().collect()
}
