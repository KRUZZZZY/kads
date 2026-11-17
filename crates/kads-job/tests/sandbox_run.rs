//! The sandbox profile applied to a generic work step (DESIGN-ROLES §9, D-41): the per-run worktree
//! of mode `fresh` is made, used and removed; its commits stay on the unit branch; a worktree KADS did
//! not make is never removed; the disk floor and an unusable profile hold the unit. No model is called.
//! The bubblewrap test skips, printing "skipped: bwrap unavailable", when the box cannot run it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{AdapterError, CancelToken, Caps, FakeAdapter, FakeStep, ScriptAdapter, SessionRequest, SessionResult};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::UnitKind;
use kads_core::records::Unit;
use kads_job::agent_run::{release_worktree, run_step, StepJob, StepOutcome};
use kads_job::pipeline;
use kads_job::run::SessionRunner;
use kads_store::Store;
use serde_json::Value;
use tempfile::TempDir;

const PIPELINE: &str = r#"
[pipeline]
name = "sandbox-flow"
version = 1
entry = ["fixer"]

[[step]]
name = "fixer"
role = "fixer"
next = { pass = "complete", fail = "fixer", "*" = "hold:fixer-stuck" }
max_rounds = 3
"#;

const PROVIDERS: &str = r#"
[[provider]]
name = "fake"
adapter = "fake"

[[model]]
id = "m"
provider = "fake"
"#;

const ROLES: &str = r#"
[[role]]
name = "fixer"
kind = "work"
agents = ["agent-a"]
prompt = "prompts/fixer.md"
checks = []
"#;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        let env = Env { dir: tempfile::tempdir().unwrap() };
        env.write("prompts/fixer.md", "Fix {{ unit.title }}.\n");
        env
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn runs(&self) -> PathBuf {
        self.path().join("runs")
    }

    fn repo(&self) -> PathBuf {
        self.path().join("repo")
    }

    fn worktrees(&self) -> PathBuf {
        self.path().join("worktrees")
    }

    /// `repo.toml` with the given extra `[resources]` lines.
    fn repo_toml(&self, resources: &str) -> String {
        format!(
            r#"
[repo]
name = "test"
path = "{}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[resources]
{resources}

[report]
dir = "reports"

[product]
description = "a test product"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = ""
timeout_s = 60
"#,
            self.repo().display(),
            self.worktrees().display()
        )
    }

    /// A config whose only agent runs under the sandbox profile `profile` (a `[[sandbox]]` block).
    fn config(&self, profile: &str, resources: &str) -> ConfigSet {
        let agents = r#"
[[agent]]
name = "agent-a"
runner = { model = "m" }
sandbox = "box"
unsandboxed = true
"#;
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), self.repo_toml(resources));
        sources.insert("roles.toml".to_string(), ROLES.to_string());
        sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
        sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
        sources.insert("agents.toml".to_string(), agents.to_string());
        sources.insert("sandboxes.toml".to_string(), profile.to_string());
        from_sources(self.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    fn init_repo(&self) {
        let repo = self.repo();
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "test"]);
        git(&repo, &["config", "user.email", "test@localhost"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(cwd).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn fresh_box() -> &'static str {
    r#"
[[sandbox]]
name = "box"
backend = "none"
worktree = { mode = "fresh", from = "unit-base" }
"#
}

fn place(store: &mut Store, cfg: &ConfigSet, id: &str) {
    let mut unit = Unit::new(id, UnitKind::Bug, format!("unit {id}"), t0());
    unit.pipeline = Some("sandbox-flow".to_string());
    store.upsert_unit(&unit).unwrap();
    pipeline::enter(store, cfg, id, "fixer", t0(), "test").unwrap();
}

fn step(env: &Env, store: &mut Store, cfg: &ConfigSet, runner: &dyn SessionRunner, unit: &str) -> anyhow::Result<StepOutcome> {
    run_step(StepJob {
        cfg,
        store,
        runner,
        runs_root: env.runs(),
        unit: unit.to_string(),
        step: "fixer".to_string(),
        lane: Some("lane-1".to_string()),
        agent: "agent-a".to_string(),
        model: "m".to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
}

fn committing_fixer() -> FakeAdapter {
    FakeAdapter::new(vec![FakeStep {
        files: vec![("src/lib.rs".to_string(), "pub fn fixed() {}\n".to_string())],
        commit_message: Some("fix the thing".to_string()),
        report: Some("fixed".to_string()),
        ..FakeStep::default()
    }])
}

fn record(env: &Env, unit: &str) -> Value {
    let text = fs::read_to_string(env.runs().join(unit).join("01-fixer").join("record.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn worktree_count(env: &Env) -> usize {
    fs::read_dir(env.worktrees()).map(|d| d.count()).unwrap_or(0)
}

#[test]
fn a_fresh_worktree_is_made_for_the_run_removed_after_it_and_its_commits_stay_on_the_branch() {
    let env = Env::new();
    env.init_repo();
    let cfg = env.config(fresh_box(), "");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u");

    let fake = committing_fixer();
    let out = step(&env, &mut store, &cfg, &fake, "u").unwrap();
    assert!(matches!(out, StepOutcome::Routed { ref outcome, .. } if outcome == "pass"), "{out:?}");

    assert_eq!(worktree_count(&env), 0, "the run's worktree is removed after the run");
    let log = git(&env.repo(), &["log", "--format=%s", "bugs/kads-u"]);
    assert!(log.contains("fix the thing"), "the commit stays on the unit branch: {log}");

    let rec = record(&env, "u");
    assert_eq!(rec["sandbox"]["profile"], "box");
    assert_eq!(rec["sandbox"]["backend"], "none");
    assert_eq!(rec["sandbox"]["worktree"]["mode"], "fresh");
    assert_eq!(rec["sandbox"]["notes"], serde_json::json!(["UNSANDBOXED"]));
    assert!(rec["sandbox"]["prefix_hash"].is_string(), "{rec}");
}

#[test]
fn the_disk_floor_holds_the_unit_before_a_worktree_is_made() {
    let env = Env::new();
    env.init_repo();
    let cfg = env.config(fresh_box(), "disk_floor_gb = 1000000000.0");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u");

    let fake = committing_fixer();
    let out = step(&env, &mut store, &cfg, &fake, "u").unwrap();
    match out {
        StepOutcome::Held { reason } => assert!(reason.contains("disk floor"), "{reason}"),
        other => panic!("expected a hold, got {other:?}"),
    }
    assert_eq!(worktree_count(&env), 0, "no worktree is made below the floor");
    assert!(fake.calls().is_empty(), "no session is spent");
}

#[test]
fn a_profile_that_cannot_be_applied_holds_the_unit_with_its_reason() {
    let env = Env::new();
    env.init_repo();
    let landlock = r#"
[[sandbox]]
name = "box"
backend = "landlock"
worktree = { mode = "fresh", from = "unit-base" }
"#;
    let cfg = env.config(landlock, "");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u");

    let fake = committing_fixer();
    let out = step(&env, &mut store, &cfg, &fake, "u").unwrap();
    match out {
        StepOutcome::Held { reason } => assert!(reason.contains("deferred (D-35)"), "{reason}"),
        other => panic!("expected a hold, got {other:?}"),
    }
    assert_eq!(worktree_count(&env), 0, "the worktree made for the attempt is removed");
    assert!(fake.calls().is_empty(), "no session is spent");
}

/// A runner that runs `script` with `sh -c` through the ScriptAdapter, so the sandbox prefix applies.
struct ShScript(String);

impl SessionRunner for ShScript {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut shaped = req.clone();
        shaped.command = vec!["sh".into(), "-c".into(), self.0.clone()];
        kads_adapters::run(&ScriptAdapter, &shaped, cancel)
    }

    fn name(&self) -> String {
        "command".to_string()
    }
}

#[test]
fn a_bwrap_run_records_its_denied_write_and_keeps_a_dirty_worktree() {
    if let Err(e) = kads_adapters::sandbox::bwrap_check() {
        println!("skipped: bwrap unavailable (sandbox run): {e}");
        return;
    }
    let env = Env::new();
    env.init_repo();
    let bwrap = r#"
[[sandbox]]
name = "box"
backend = "bwrap"
worktree = { mode = "fresh", from = "unit-base" }
fs.write = ["{worktree}", "{run_dir}", "{tmp}"]
net = "deny"
"#;
    let cfg = env.config(bwrap, "");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u");

    let outside = env.repo().join("outside.txt");
    let script = format!(
        "printf made > src-probe.txt; printf refused > '{}'; echo done; true",
        outside.display()
    );
    let out = step(&env, &mut store, &cfg, &ShScript(script), "u");
    assert!(out.is_ok(), "the step runs to an outcome: {out:?}");

    let rec = record(&env, "u");
    assert_eq!(rec["sandbox"]["backend"], "bwrap", "{rec}");
    let violations = rec["sandbox"]["violations"].as_array().cloned().unwrap_or_default();
    assert!(
        violations.iter().any(|v| v["path"].as_str().is_some_and(|p| p.ends_with("outside.txt"))),
        "the refused write is recorded: {rec}"
    );
    assert!(!outside.exists(), "the repository was not written");
    // The probe file is uncommitted, so each worktree the run left is kept for inspection, not removed.
    let kept: Vec<PathBuf> = fs::read_dir(env.worktrees()).unwrap().flatten().map(|e| e.path()).collect();
    assert!(!kept.is_empty(), "a dirty worktree is kept");
    for wt in &kept {
        assert!(wt.join("src-probe.txt").exists(), "{}", wt.display());
    }
}

#[test]
fn a_bwrap_fresh_worktree_commit_lands_on_the_unit_branch() {
    // D-42: with a restricted root (fs.read), the commit reaches the repository only through the git binds.
    if let Err(e) = kads_adapters::sandbox::bwrap_check() {
        println!("skipped: bwrap unavailable (sandbox commit): {e}");
        return;
    }
    let env = Env::new();
    env.init_repo();
    let bwrap = r#"
[[sandbox]]
name = "box"
backend = "bwrap"
worktree = { mode = "fresh", from = "unit-base" }
fs.read = ["/usr", "/etc"]
fs.write = ["{worktree}", "{run_dir}", "{tmp}"]
net = "deny"
"#;
    let cfg = env.config(bwrap, "");
    let mut store = Store::open_in_memory().unwrap();
    place(&mut store, &cfg, "u");

    let script = "printf made > jail-commit.txt && git add -A && git -c user.name=t -c user.email=t@t commit -q -m 'jail commit'; echo COMMIT_RC=$?; true";
    let out = step(&env, &mut store, &cfg, &ShScript(script.to_string()), "u");
    assert!(out.is_ok(), "the step runs to an outcome: {out:?}");

    let rec = record(&env, "u");
    assert_eq!(rec["sandbox"]["backend"], "bwrap", "{rec}");
    let log = git(&env.repo(), &["log", "--format=%s", "bugs/kads-u"]);
    assert!(log.lines().next() == Some("jail commit"), "the jailed commit is on the unit branch: {log}");
}

#[test]
fn a_worktree_kads_did_not_make_is_never_removed() {
    let env = Env::new();
    env.init_repo();
    let store = Store::open_in_memory().unwrap();
    let repo = env.repo();
    fs::create_dir_all(env.worktrees()).unwrap();
    let manual = env.worktrees().join("manual-wt");
    git(&repo, &["worktree", "add", "-q", "-b", "manual", manual.to_str().unwrap(), "main"]);

    // No record that KADS made it.
    let kept = release_worktree(&store, &repo, &manual, 7).unwrap();
    assert!(kept.contains("not created by KADS"), "{kept}");
    assert!(manual.exists());

    // A record for another run is not this run's worktree.
    let key = format!("sandbox.worktree.{}", manual.display());
    store.kv_set(&key, "8", t0()).unwrap();
    let kept = release_worktree(&store, &repo, &manual, 7).unwrap();
    assert!(kept.contains("not created by KADS for run 7"), "{kept}");
    assert!(manual.exists());

    // Recorded for this run, but with uncommitted work: kept.
    store.kv_set(&key, "7", t0()).unwrap();
    fs::write(manual.join("unsaved.txt"), "work\n").unwrap();
    let kept = release_worktree(&store, &repo, &manual, 7).unwrap();
    assert!(kept.contains("uncommitted changes"), "{kept}");
    assert!(manual.exists());
    fs::remove_file(manual.join("unsaved.txt")).unwrap();

    // Recorded for this run and clean: removed, and the branch keeps its commits.
    let removed = release_worktree(&store, &repo, &manual, 7).unwrap();
    assert!(removed.contains("removed"), "{removed}");
    assert!(!manual.exists());
    assert!(git(&repo, &["branch", "--list", "manual"]).contains("manual"));
    assert!(store.kv_get(&key).unwrap().is_none(), "the record is cleared with the worktree");
}
