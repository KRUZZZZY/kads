//! Diagnostic checkpoints (F-126) on throwaway git repositories, driven by the scripted
//! `FakeAdapter`. A diagnostic is read-only and counted; no model is called.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{Caps, CancelToken, FakeAdapter, FakeStep};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_job::diagnose::{run_diagnostic, DiagnoseJob, DiagnoseOutcome};
use kads_job::ledger::{self, Gate, LedgerKind};
use kads_job::run::{run_fix, FixJob, FixOutcome};
use kads_store::{EventFilter, Store};
use serde_json::json;
use tempfile::TempDir;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

/// Runs git with a fixed identity; panics on failure.
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
    worktrees: PathBuf,
    cfg: ConfigSet,
}

impl Fixture {
    fn worktree(&self, unit: &str) -> PathBuf {
        self.worktrees.join(format!("kads-{unit}"))
    }
}

/// A repository with one commit on `main`, and a config whose fix base is `main`.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("remote");
    let worktrees = dir.path().join("worktrees");
    let cfg_dir = dir.path().join("config");
    for d in [&repo, &worktrees, &cfg_dir] {
        fs::create_dir_all(d).unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/lib.txt"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);

    let mut sources = BTreeMap::new();
    sources.insert(
        "repo.toml".to_string(),
        format!(
            r#"
[repo]
name = "test"
path = "{}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[report]
dir = "reports"

[product]
description = "a test product"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = "sh tests/t.sh"
timeout_s = 60
"#,
            repo.display(),
            worktrees.display()
        ),
    );
    sources.insert(
        "tiers.toml".to_string(),
        r#"
[[tier]]
name = "bug-easy"
kind = "bug"

[[tier]]
name = "bug"
kind = "bug"

[[tier]]
name = "bug-hard"
kind = "bug"

[ladder]
feature = ["bug-easy", "bug", "bug-hard", "defer", "human"]
bug = ["bug-easy", "bug", "bug-hard", "defer"]
"#
        .to_string(),
    );
    let cfg = from_sources(&cfg_dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    Fixture { dir, repo, worktrees, cfg }
}

fn unit_of(id: &str, kind: UnitKind, round: u32) -> Unit {
    let mut u = Unit::new(id, kind, format!("Unit {id}"), t0());
    u.tier = Some("bug-easy".to_string());
    u.round = round;
    u.data = json!({
        "text": "src/lib.txt still says base",
        "acceptance": "src/lib.txt reads fixed and tests/t.sh passes",
    });
    u
}

fn store_with(units: &[Unit]) -> Store {
    let store = Store::open_in_memory().unwrap();
    for u in units {
        store.upsert_unit(u).unwrap();
    }
    store
}



const REPORT_FIXED: &str = "FIXED\n\n## Self-check\n\nRan `sh tests/t.sh`: rc 0.\n";

fn good_step(id: &str) -> FakeStep {
    FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
            (format!("reports/cluster-{id}.md"), REPORT_FIXED.to_string()),
        ],
        commit_message: Some("fix lib.txt".to_string()),
        ..Default::default()
    }
}

fn fix(fx: &Fixture, store: &mut Store, runner: &FakeAdapter, unit: &str) -> FixOutcome {
    run_fix(FixJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: "fix-1".to_string(),
        unit: unit.to_string(),
        model: "claude-a".to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_fix failed: {e:#}"))
}

fn diagnose(fx: &Fixture, store: &mut Store, runner: &FakeAdapter, unit: &str) -> DiagnoseOutcome {
    run_diagnostic(DiagnoseJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: "fix-1".to_string(),
        unit: unit.to_string(),
        model: "claude-d".to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_diagnostic failed: {e:#}"))
}

/// A diagnostic's answer, as a fenced JSON block after one line of prose.
fn plan_text(decision: &str, changed_plan: &str) -> String {
    let body = json!({
        "decision": decision,
        "root_cause": "the test never reads the fixed file",
        "changed_plan": changed_plan,
        "why_different": "earlier sessions only changed the source",
        "tests": ["sh tests/t.sh"],
        "blockers": if decision == "retry" { json!([]) } else { json!(["needs a human decision"]) },
    });
    format!("Read the code.\n\n```json\n{body}\n```\n")
}

fn diagnostic_step(text: String) -> FakeStep {
    FakeStep {
        report: Some(text),
        ..Default::default()
    }
}

/// Marks the unit as waiting for a diagnostic, queued for the fix lane.
fn mark_needs_diagnostic(store: &mut Store, unit: &str) {
    let mut u = store.get_unit(unit).unwrap().unwrap();
    u.data["needs_diagnostic"] = json!(true);
    store.upsert_unit(&u).unwrap();
    store.set_status(unit, UnitStatus::Queued, "test: needs a diagnostic", "test", t0()).unwrap();
}

/// A unit with one committed fix session, then two more implementation sessions that did not
/// fix it: the implementation counter is at the trigger, so the gate asks for a diagnostic.
fn stalled_unit() -> (Fixture, Store) {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    for _ in 0..2 {
        let id = ledger::start(&store, "608", LedgerKind::Implementation, "claude-a", "seed", "seed", t0()).unwrap();
        ledger::finish(&store, id, Some(1.0), false, json!({})).unwrap();
    }
    assert_eq!(
        ledger::gate(&store, "608", &fx.cfg.policy.budgets, false, false).unwrap(),
        Gate::Diagnostic { reason: "3 implementation attempts since the last checkpoint; a diagnostic plan is required".to_string() }
    );
    mark_needs_diagnostic(&mut store, "608");
    (fx, store)
}

#[test]
fn a_new_retry_plan_is_approved_and_the_gate_runs_again() {
    let (fx, mut store) = stalled_unit();
    let runner = FakeAdapter::new(vec![diagnostic_step(plan_text(
        "retry",
        "rewrite the test to compare the whole file contents",
    ))]);

    let out = diagnose(&fx, &mut store, &runner, "608");
    assert!(matches!(out, DiagnoseOutcome::Approved { .. }), "{out:?}");

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.lane.as_deref(), Some("fix-1"), "the lane is kept");
    assert_eq!(u.data["needs_diagnostic"], false);
    assert!(
        u.data["notes"].as_str().unwrap().contains("DIAGNOSTIC CHECKPOINT: rewrite the test to compare the whole file contents"),
        "{}",
        u.data["notes"]
    );
    assert_eq!(
        ledger::gate(&store, "608", &fx.cfg.policy.budgets, false, false).unwrap(),
        Gate::Run
    );
    let counts = ledger::counts(&store, "608").unwrap();
    assert_eq!(counts.diagnostics, 1);
    assert_eq!(counts.impl_since_checkpoint, 0);
    let checkpoints: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM checkpoints WHERE issue='608'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(checkpoints, 1);
    assert!(store.sessions_for_unit("608").unwrap().iter().any(|s| s.purpose == "diagnostic" && s.state == "done"));
}

#[test]
fn a_repeated_plan_holds_the_unit_as_blocked_diagnostic() {
    let (fx, mut store) = stalled_unit();
    let plan = "rewrite the test to compare the whole file contents";
    let runner = FakeAdapter::new(vec![
        diagnostic_step(plan_text("retry", plan)),
        diagnostic_step(plan_text("retry", "  Rewrite the test to compare the\nwhole file contents ")),
    ]);
    assert!(matches!(diagnose(&fx, &mut store, &runner, "608"), DiagnoseOutcome::Approved { .. }));

    // The fix lane fails again and the gate asks for a second diagnostic with the same plan.
    for _ in 0..2 {
        let id = ledger::start(&store, "608", LedgerKind::Implementation, "claude-a", "seed", "seed", t0()).unwrap();
        ledger::finish(&store, id, Some(1.0), false, json!({})).unwrap();
    }
    mark_needs_diagnostic(&mut store, "608");

    let out = diagnose(&fx, &mut store, &runner, "608");
    match out {
        DiagnoseOutcome::Held { reason } => assert!(reason.contains("same plan as checkpoint"), "{reason}"),
        other => panic!("expected Held, got {other:?}"),
    }
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::BlockedDiagnostic);
    assert!(u.status_reason.contains("same plan"), "{}", u.status_reason);
    assert_eq!(
        ledger::gate(&store, "608", &fx.cfg.policy.budgets, false, false).unwrap(),
        Gate::Blocked { reason: u.status_reason.clone() }
    );
    let holds = store
        .events(&EventFilter { kind: Some(EventKind::Ledger), unit: Some("608".into()), ..Default::default() })
        .unwrap();
    assert!(holds.iter().any(|e| e.summary.starts_with("held: blocked-diagnostic")), "{holds:?}");

    // The second diagnostic's brief shows the first checkpoint.
    let brief = fs::read_to_string(fx.dir.path().join("runs/608.diag.r1.2/brief.md")).unwrap();
    assert!(brief.contains("Earlier diagnostic checkpoints"), "{brief}");
    assert!(brief.contains("rewrite the test to compare the whole file contents"), "{brief}");
}

#[test]
fn a_blocked_or_split_decision_holds_the_unit() {
    for decision in ["blocked", "split"] {
        let (fx, mut store) = stalled_unit();
        let runner = FakeAdapter::new(vec![diagnostic_step(plan_text(decision, "anything at all here"))]);
        match diagnose(&fx, &mut store, &runner, "608") {
            DiagnoseOutcome::Held { reason } => {
                assert!(reason.starts_with(&format!("diagnostic {decision}")), "{reason}");
                assert!(reason.contains("needs a human decision"), "{reason}");
            }
            other => panic!("{decision}: expected Held, got {other:?}"),
        }
        let u = store.get_unit("608").unwrap().unwrap();
        assert_eq!(u.status, UnitStatus::BlockedDiagnostic, "{decision}");
        assert_eq!(u.data["needs_diagnostic"], true, "the flag stays until a checkpoint is approved");
        assert_eq!(ledger::counts(&store, "608").unwrap().diagnostics, 1, "{decision}: counted");
    }
}

#[test]
fn an_unusable_answer_holds_the_unit() {
    let (fx, mut store) = stalled_unit();
    let runner = FakeAdapter::new(vec![diagnostic_step("I could not decide.".to_string())]);
    match diagnose(&fx, &mut store, &runner, "608") {
        DiagnoseOutcome::Held { reason } => assert!(reason.contains("no fenced JSON"), "{reason}"),
        other => panic!("expected Held, got {other:?}"),
    }
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::BlockedDiagnostic);
}

#[test]
fn a_limited_diagnostic_is_not_an_attempt_and_leaves_the_unit_unchanged() {
    let (fx, mut store) = stalled_unit();
    let before = ledger::counts(&store, "608").unwrap();
    let runner = FakeAdapter::new(vec![FakeStep {
        outcome: Some("limit".to_string()),
        until: Some(t0() + chrono::Duration::hours(1)),
        ..Default::default()
    }]);
    assert_eq!(
        diagnose(&fx, &mut store, &runner, "608"),
        DiagnoseOutcome::NotAnAttempt { outcome: "limit".to_string() }
    );
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.data["needs_diagnostic"], true);
    assert_eq!(ledger::counts(&store, "608").unwrap(), before);
}

#[test]
fn a_unit_without_the_flag_needs_no_diagnostic() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let runner = FakeAdapter::new(vec![]);
    assert_eq!(diagnose(&fx, &mut store, &runner, "608"), DiagnoseOutcome::NotNeeded);
    assert!(runner.calls().is_empty());
}

#[test]
fn the_diagnostic_session_is_read_only() {
    let (fx, mut store) = stalled_unit();
    // The scripted step would commit if the session were allowed to write.
    let runner = FakeAdapter::new(vec![FakeStep {
        files: vec![("src/lib.txt".to_string(), "changed by the diagnostic\n".to_string())],
        commit_message: Some("should not happen".to_string()),
        report: Some(plan_text("retry", "rewrite the test to compare the whole file contents")),
        ..Default::default()
    }]);
    assert!(matches!(diagnose(&fx, &mut store, &runner, "608"), DiagnoseOutcome::Approved { .. }));
    let head = git(&fx.worktree("608"), &["rev-parse", "HEAD"]);
    assert_eq!(git(&fx.repo, &["rev-parse", "bugs/kads-608"]), head);
    assert_eq!(git(&fx.worktree("608"), &["rev-list", "--count", "main..HEAD"]), "1");
}

/// D-143: a removed worktree is checked out again from the unit's branch and the diagnostic runs.
#[test]
fn a_removed_worktree_is_checked_out_again_from_the_branch() {
    let (fx, mut store) = stalled_unit();
    let wt = fx.worktree("608");
    git(&fx.repo, &["worktree", "remove", "--force", wt.to_str().unwrap()]);
    assert!(!wt.exists());
    let runner = FakeAdapter::new(vec![diagnostic_step(plan_text(
        "retry",
        "rewrite the test to compare the whole file contents",
    ))]);
    let out = diagnose(&fx, &mut store, &runner, "608");
    assert!(matches!(out, DiagnoseOutcome::Approved { .. }), "{out:?}");
    assert!(wt.exists(), "the worktree is back");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), git(&fx.repo, &["rev-parse", "bugs/kads-608"]));
}

/// D-143: with neither worktree nor branch there is nothing to diagnose; the unit is held instead of
/// going back to the queue (which re-picked it every tick).
#[test]
fn a_missing_worktree_without_a_branch_holds_the_unit() {
    let (fx, mut store) = stalled_unit();
    let wt = fx.worktree("608");
    git(&fx.repo, &["worktree", "remove", "--force", wt.to_str().unwrap()]);
    git(&fx.repo, &["branch", "-D", "bugs/kads-608"]);
    let runner = FakeAdapter::new(vec![]);
    match diagnose(&fx, &mut store, &runner, "608") {
        DiagnoseOutcome::Held { reason } => assert!(reason.contains("does not exist"), "{reason}"),
        other => panic!("expected Held, got {other:?}"),
    }
    assert!(runner.calls().is_empty());
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::BlockedDiagnostic);
}
