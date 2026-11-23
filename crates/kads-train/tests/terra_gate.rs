//! The Terra sweep gate (D-57), ported from `qwen/test_terra_priority.py`. Test names are the Python
//! names in snake_case. Git is answered by a table (`Landed`), as the Python tests mock `git` and
//! `contained`: a commit named `landed` is contained in the base, any other commit is not.
//! The train-level tests run the real train on a throwaway repository.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::policy::SweepGateCfg;
use kads_core::config::repo::{RepoFile, RepoSection};
use kads_core::model::{UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, Unit};
use kads_store::Store;
use kads_train::sweep::{self, Containment, Snapshot, SweepRecord};
use kads_train::{run_train, TrainCtx, TrainVerdict};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const BASE: &str = "050/m0-train-26";
const EPOCH: &str = "1970-01-01T00:00:00.000Z";

/// `git` mock: every base resolves, and only a commit named `landed` is contained.
struct Landed;

impl Containment for Landed {
    fn resolve(&self, _rev: &str) -> String {
        "published-base".into()
    }
    fn is_ancestor(&self, ancestor: &str, _descendant: &str) -> bool {
        ancestor == "landed"
    }
}

struct Env {
    _dir: TempDir,
    pilot: PathBuf,
    store: Store,
    cfg: SweepGateCfg,
    excludes: BTreeSet<String>,
    now: DateTime<Utc>,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let pilot = dir.path().join("pilot");
    let cfg = SweepGateCfg {
        enabled: true,
        activate_after_train: 26,
        item_filter: r#"unit.terra or unit.angle == "gui-sweep""#.into(),
        summary: format!("{}/{{kind}}/runs/{{train}}/SUMMARY.md", pilot.display()),
        ..SweepGateCfg::default()
    };
    let mut e = Env {
        _dir: dir,
        pilot,
        store: Store::open_in_memory().unwrap(),
        cfg,
        excludes: BTreeSet::new(),
        now: Utc::now(),
    };
    // setUp: both sweeps completed for m0-train-26 (summary written, complete recorded).
    e.completed(BASE);
    e
}

impl Env {
    fn suffix(base: &str) -> &str {
        base.rsplit('/').next().unwrap()
    }

    fn summary(&self, base: &str, kind: &str) -> PathBuf {
        self.pilot.join(kind).join("runs").join(Self::suffix(base)).join("SUMMARY.md")
    }

    fn completed(&mut self, base: &str) {
        for kind in ["buttons", "session"] {
            let p = self.summary(base, kind);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "done\n").unwrap();
            sweep::record_manual(&self.store, &self.cfg, base, kind, "complete", self.now).unwrap();
        }
    }

    /// `failed_sweep` of the Python tests: a marker with no start time, so any summary already on disk
    /// counts as fresh.
    fn failed_sweep(&self, kind: &str, status: &str) {
        let rec = SweepRecord {
            train: Self::suffix(BASE).into(),
            kind: kind.into(),
            status: status.into(),
            started: EPOCH.into(),
            at: EPOCH.into(),
            summary: self.summary(BASE, kind).display().to_string(),
        };
        sweep::write_record(&self.store, &rec, self.now).unwrap();
    }

    fn add(&self, id: &str) {
        self.add_row(id, &format!("title {id}"), "src/x.cpp", json!(1));
    }

    fn add_row(&self, id: &str, title: &str, file: &str, line: serde_json::Value) {
        let mut u = Unit::new(id, UnitKind::Bug, title, self.now);
        u.data = json!({ "angle": "gui-sweep", "file": file, "line": line });
        self.store.upsert_unit(&u).unwrap();
    }

    fn accept(&self, id: &str, branch: &str, sha: &str, verdict: &str) {
        self.store
            .add_accepted(&AcceptedRow {
                unit: id.into(),
                branch: branch.into(),
                head: sha.into(),
                verdict: Verdict::parse_loose(verdict).unwrap(),
                title: format!("fix {id}"),
                reviewer: "luna".into(),
                kind: UnitKind::Bug,
                ci: false,
                at: self.now,
                batch_of: None,
            })
            .unwrap();
    }

    fn snap(&self, base: &str) -> Snapshot {
        sweep::snapshot(&self.store, &self.cfg, base, &self.excludes, &Landed).unwrap()
    }

    fn gate(&self) -> Option<String> {
        sweep::gate_reason(&self.snap(BASE))
    }

    fn exclusive(&self) -> bool {
        self.snap(BASE).exclusive
    }
}

fn argv(script: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script.into()]
}

// ----- TerraSweepDeadlockCases ----------------------------------------------------------------

#[test]
fn test_failed_sweep_with_accepted_fixes_lets_the_fixing_train_run() {
    let e = env();
    e.add("gui-a");
    e.failed_sweep("buttons", "failed");
    assert!(e.gate().unwrap().contains("accepted fixes")); // the finding is still open: blocked
    e.accept("gui-a", "fix/a", "pending", "ACCEPT");
    assert_eq!(e.gate(), None); // accepted, not yet on a train: the train may run
    let state = e.snap(BASE);
    let branches: Vec<&str> = state.required.iter().map(|r| r.branch.as_str()).collect();
    assert_eq!(branches, vec!["fix/a"]);
    assert!(state.exclusive); // Terra priority holds until a clean sweep
}

#[test]
fn test_duplicate_finding_is_covered_by_an_accepted_sibling() {
    let e = env();
    e.add_row("gui-undo", "Spurious undo", "src/core/Song.cpp", json!(1837));
    e.add_row("gui-undo-history", "Spurious undo", "src/core/Song.cpp", json!(1837));
    e.accept("gui-undo-history", "fix/history", "pending", "ACCEPT");
    assert_eq!(e.gate(), None); // the duplicate no longer holds the train
    let branches: Vec<String> = e.snap(BASE).required.iter().map(|r| r.branch.clone()).collect();
    assert_eq!(branches, vec!["fix/history"]); // the sibling must still land
}

#[test]
fn test_different_defect_is_not_a_sibling() {
    let e = env();
    e.add_row("gui-a", "Spurious undo", "src/core/Song.cpp", json!(1837));
    e.add_row("gui-b", "Spurious undo", "src/core/Song.cpp", json!(2000));
    e.accept("gui-b", "fix/b", "pending", "ACCEPT");
    assert!(e.gate().unwrap().contains("accepted fixes"));
}

#[test]
fn test_failed_sweep_without_findings_keeps_priority_but_not_the_train() {
    let e = env();
    e.failed_sweep("session", "failed");
    assert_eq!(e.gate(), None);
    assert!(e.exclusive());
    assert_eq!(e.snap(BASE).swept_failed, vec!["session".to_string()]);
}

#[test]
fn test_a_sweep_that_never_wrote_its_summary_still_waits() {
    let e = env();
    fs::remove_file(e.summary(BASE, "buttons")).unwrap();
    e.failed_sweep("buttons", "failed");
    assert!(e.gate().unwrap().contains("waiting for completed buttons"));
}

#[test]
fn test_a_sweep_that_reports_failures_with_a_fresh_summary_has_done_its_job() {
    let e = env();
    let summary = e.summary(BASE, "buttons");
    let script = format!("echo '2 fail, 0 bugs queued' > '{}'; exit 1", summary.display());
    assert_eq!(sweep::sweep_run(&e.store, &e.cfg, BASE, "buttons", &argv(&script), Utc::now()).unwrap(), 1);
    assert_eq!(e.gate(), None);
    assert_eq!(e.snap(BASE).swept_failed, vec!["buttons".to_string()]);
}

#[test]
fn test_clean_sweeps_end_priority() {
    let e = env();
    e.failed_sweep("buttons", "complete");
    e.failed_sweep("session", "complete");
    assert_eq!(e.gate(), None);
    assert!(!e.exclusive());
}

// ----- waiting rule of terra_priority.snapshot() (D-60) -----------------------------------------
// The summaries that env() writes stay on disk; only the kv records are dropped.

fn without_records() -> Env {
    let mut e = env();
    e.store = Store::open_in_memory().unwrap();
    e
}

/// A record for `kind` on BASE with a start time far in the future, so any SUMMARY on disk predates it.
fn record_started_later(e: &Env, kind: &str, status: &str) {
    sweep::write_record(
        &e.store,
        &SweepRecord {
            train: "m0-train-26".into(),
            kind: kind.into(),
            status: status.into(),
            started: "2999-01-01T00:00:00.000Z".into(),
            at: "2999-01-01T00:00:00.000Z".into(),
            summary: e.summary(BASE, kind).display().to_string(),
        },
        e.now,
    )
    .unwrap();
}

#[test]
fn test_no_marker_with_a_summary_is_not_waiting() {
    let e = without_records();
    assert!(sweep::sweep_record(&e.store, BASE, "buttons").unwrap().is_none());
    let state = e.snap(BASE);
    assert!(state.waiting.is_empty(), "{:?}", state.waiting);
    assert!(state.swept_failed.is_empty());
    assert!(!state.exclusive);
    assert_eq!(e.gate(), None);
}

#[test]
fn test_no_marker_and_no_summary_is_waiting() {
    let e = without_records();
    fs::remove_file(e.summary(BASE, "session")).unwrap();
    let state = e.snap(BASE);
    assert_eq!(state.waiting, vec!["session".to_string()]);
    assert!(state.exclusive);
    assert!(e.gate().unwrap().contains("waiting for completed session"));
}

#[test]
fn test_running_marker_with_an_old_summary_is_waiting() {
    let e = env();
    record_started_later(&e, "buttons", "running");
    let state = e.snap(BASE);
    assert_eq!(state.waiting, vec!["buttons".to_string()]);
    assert!(state.swept_failed.is_empty());
    assert!(e.gate().unwrap().contains("buttons"));
}

#[test]
fn test_failed_marker_with_an_old_summary_is_waiting_not_done() {
    // Only a SUMMARY written after the run started makes a failed sweep "has done its job".
    let e = env();
    record_started_later(&e, "session", "failed");
    let state = e.snap(BASE);
    assert_eq!(state.waiting, vec!["session".to_string()]);
    assert!(state.swept_failed.is_empty());
}

#[test]
fn test_complete_marker_with_a_summary_is_not_waiting() {
    let e = env();
    let state = e.snap(BASE);
    assert!(state.waiting.is_empty(), "{:?}", state.waiting);
    assert!(state.swept_failed.is_empty());
    assert!(!state.exclusive);
}

// ----- TerraPolicyTests -----------------------------------------------------------------------

#[test]
fn test_not_active_until_train26_is_promoted() {
    let e = env();
    e.add("gui-a");
    let state = e.snap("050/m0-train-25");
    assert!(!state.enabled);
    assert!(!state.exclusive);
    assert_eq!(sweep::gate_reason(&state), None);
}

#[test]
fn test_activates_at26_and_persists_for_future_trains() {
    let e = env();
    assert!(sweep::active(&e.cfg, "050/m0-train-26"));
    assert!(sweep::active(&e.cfg, "050/m0-train-99"));
}

#[test]
fn test_any_terra_finding_blocks_next_train_without_reviewed_fix() {
    let e = env();
    e.add("gui-a");
    // The Python state file ('outcome: accepted' with no ledger row) has no counterpart: a fix counts
    // only once it is in the accepted ledger, so the gate stays closed without one.
    assert!(e.gate().unwrap().contains("accepted fixes"));
}

#[test]
fn test_blocked_or_exhausted_bug_still_blocks_train() {
    // The dispatch half (next_job refusing an unrunnable bug) is the engine's sweep_gate, see
    // kads-dispatch/tests/sweep_gate.rs. This is the gate half: an open Terra finding blocks the train.
    let e = env();
    e.add("gui-a");
    assert!(e.gate().is_some());
}

#[test]
fn test_accepted_fix_can_start_validation_before_it_is_published() {
    let e = env();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "pending", "ACCEPT");
    assert_eq!(e.gate(), None);
    assert!(e.exclusive());
    assert_eq!(e.snap(BASE).required[0].branch, "fix/a");
}

#[test]
fn test_qa_confirmed_nonbug_is_resolved_but_model_claim_is_not() {
    let e = env();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "landed", "CONFIRM");
    assert!(!e.exclusive());
}

#[test]
fn test_reviewed_published_fixes_release_ordinary_work() {
    let e = env();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "landed", "ACCEPT");
    assert!(!e.exclusive());
    assert_eq!(e.gate(), None);
}

#[test]
fn test_missing_sweep_blocks_even_with_no_bugs_yet() {
    let e = env();
    fs::remove_file(e.summary(BASE, "session")).unwrap();
    assert!(e.exclusive());
    assert!(e.gate().unwrap().contains("session"));
}

#[test]
fn test_new_running_sweep_invalidates_old_summary() {
    let e = env();
    sweep::write_record(
        &e.store,
        &SweepRecord {
            train: "m0-train-26".into(),
            kind: "buttons".into(),
            status: "running".into(),
            started: EPOCH.into(),
            at: EPOCH.into(),
            summary: String::new(),
        },
        e.now,
    )
    .unwrap();
    assert!(e.gate().unwrap().contains("buttons"));
}

#[test]
fn test_failed_sweep_does_not_satisfy_gate() {
    let e = env();
    // The SUMMARY from setUp is an hour older than this run, set explicitly: whether it counts as
    // fresh must not depend on the clock resolution of the same millisecond.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options().write(true).open(e.summary(BASE, "buttons")).unwrap().set_modified(old).unwrap();
    let rc = sweep::sweep_run(&e.store, &e.cfg, BASE, "buttons", &argv("exit 1"), Utc::now()).unwrap();
    assert_eq!(rc, 1);
    assert!(e.gate().unwrap().contains("buttons"));
}

#[test]
fn test_completed_sweep_releases_gate_when_no_findings() {
    let e = env();
    let rc = sweep::sweep_run(&e.store, &e.cfg, BASE, "buttons", &argv("exit 0"), Utc::now()).unwrap();
    assert_eq!(rc, 0);
    assert_eq!(e.gate(), None);
}

#[test]
fn test_gate_includes_all_required_fixes_past_old_batch_limit() {
    let e = env();
    for i in 0..3 {
        e.add(&format!("gui-{i}"));
        e.accept(&format!("gui-{i}"), &format!("fix/{i}"), &format!("sha{i}"), "ACCEPT");
    }
    let state = e.snap(BASE);
    let cands: Vec<AcceptedRow> = std::iter::once(row("feature", "other"))
        .chain((0..3).map(|i| row(&format!("fix/{i}"), &format!("sha{i}"))))
        .collect();
    assert_eq!(sweep::select_candidates(&state, &cands, 2, &Landed).unwrap().len(), 3);
}

#[test]
fn test_priority_fixes_cannot_be_cut_behind_features() {
    let e = env();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "pending", "ACCEPT");
    let cands = vec![row("feature", "other"), row("fix/a", "pending")];
    let picked = sweep::select_candidates(&e.snap(BASE), &cands, 1, &Landed).unwrap();
    assert_eq!(picked, vec![cands[1].clone()]);
}

#[test]
fn test_missing_or_old_accepted_candidate_is_refused() {
    let e = env();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "pending", "ACCEPT");
    let state = e.snap(BASE);
    assert!(sweep::select_candidates(&state, &[], 40, &Landed).is_err());
    assert!(sweep::select_candidates(&state, &[row("fix/a", "old")], 40, &Landed).is_err());
}

#[test]
fn test_reverted_or_excluded_fix_cannot_be_promoted() {
    let mut e = env();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "pending", "ACCEPT");
    assert!(sweep::merged_gate(&e.snap(BASE), &[]).is_some());
    assert_eq!(sweep::merged_gate(&e.snap(BASE), &["fix/a".to_string()]), None);
    e.excludes.insert("fix/a".into()); // MERGE-EXCLUDE.txt names the branch
    assert!(sweep::merged_gate(&e.snap(BASE), &["fix/a".to_string()]).is_some());
}

#[test]
fn test_new_finding_before_promotion_blocks_the_train() {
    let e = env();
    assert_eq!(e.gate(), None);
    e.add("gui-new");
    assert!(sweep::merged_gate(&e.snap(BASE), &[]).is_some());
}

#[test]
fn test_sweep_exception_records_failure() {
    let e = env();
    let broken = vec!["/nonexistent/zene-sweep-binary".to_string()];
    assert!(sweep::sweep_run(&e.store, &e.cfg, BASE, "session", &broken, Utc::now()).is_err());
    assert!(e.gate().unwrap().contains("session"));
    assert_eq!(sweep::sweep_record(&e.store, BASE, "session").unwrap().unwrap().status, "error");
}

#[test]
fn test_terra_gate_still_blocks_pending_repairs() {
    // Area 2 has no repair queue in KADS. What this port checks: an accepted ordinary candidate waiting
    // to merge does not bypass an open Terra finding, which is the train-level gate.
    let e = env();
    e.add("gui-a");
    assert!(e.gate().unwrap().contains("accepted fixes"));
    assert!(e.gate().unwrap().contains("1 findings"));
}

// ----- train-level -----------------------------------------------------------------------------

struct Fixture {
    _dir: TempDir,
    repo_dir: PathBuf,
    runs: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, file: &str, text: &str) {
    let p = dir.join(file);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn commit(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    git(&repo_dir, &["config", "user.name", "train-test"]);
    git(&repo_dir, &["config", "user.email", "train-test@example.invalid"]);
    write(&repo_dir, "base.txt", "base\n");
    commit(&repo_dir, "init");
    git(&repo_dir, &["branch", "fix", "main"]);
    git(&repo_dir, &["checkout", "-q", "fix"]);
    let runs = dir.path().join("runs");
    Fixture { _dir: dir, repo_dir, runs }
}

fn feature(repo: &Path, branch: &str, file: &str) -> String {
    git(repo, &["checkout", "-q", "-b", branch, "main"]);
    write(repo, file, "x\n");
    let head = commit(repo, branch);
    git(repo, &["checkout", "-q", "fix"]);
    head
}

fn repo_cfg(f: &Fixture) -> RepoFile {
    let mut r = RepoFile {
        repo: RepoSection {
            name: "train-test".into(),
            path: f.repo_dir.display().to_string(),
            base_branch: "main".into(),
            fix_base: BASE.into(),
            worktree_root: String::new(),
            upstream_base: None,
        },
        ..RepoFile::default()
    };
    r.paths.runs_dir = f.runs.display().to_string();
    r.commands.build = "true".into();
    r.train.min_candidates = 1;
    r.train.bar_command = "echo '100% tests passed, 0 tests failed out of 2'".into();
    r
}

fn row(branch: &str, commit: &str) -> AcceptedRow {
    AcceptedRow {
        unit: branch.into(),
        branch: branch.into(),
        head: commit.into(),
        verdict: Verdict::Accept,
        title: String::new(),
        reviewer: "luna".into(),
        kind: UnitKind::Feature,
        ci: false,
        at: Utc::now() - Duration::hours(1),
        batch_of: None,
    }
}

/// The base the train starts from is the Terra base, so the gate is active and the train's own
/// containment answers from the fixture repository.
/// A train store for the fixture: the fix base is the Terra base and both sweeps are complete.
fn train_store(e: &Env) -> Store {
    let store = Store::open_in_memory().unwrap();
    store.kv_set("fix_base", BASE, Utc::now()).unwrap();
    for kind in ["buttons", "session"] {
        sweep::record_manual(&store, &e.cfg, BASE, kind, "complete", Utc::now()).unwrap();
    }
    store
}

fn run_on(repo: &RepoFile, store: &mut Store, cfg: &SweepGateCfg, force: bool) -> TrainVerdict {
    run_train(TrainCtx {
        repo,
        store,
        now: Utc::now(),
        force,
        dry_run: false,
        disk_free_gb: None,
        cfg: None,
        sweep: Some(cfg),
    })
    .unwrap()
}

#[test]
fn test_force_and_no_cohort_wait_cannot_bypass_terra_gate() {
    let f = fixture();
    let repo = repo_cfg(&f);
    let e = env();
    let mut store = train_store(&e);
    let mut u = Unit::new("gui-a", UnitKind::Bug, "title gui-a", Utc::now());
    u.data = json!({ "angle": "gui-sweep", "file": "src/x.cpp", "line": 1 });
    store.upsert_unit(&u).unwrap();
    let before = git(&f.repo_dir, &["branch", "--list"]);
    match run_on(&repo, &mut store, &e.cfg, true) {
        TrainVerdict::Postponed { reason, .. } => assert!(reason.contains("Terra priority"), "{reason}"),
        other => panic!("expected Postponed, got {other:?}"),
    }
    assert_eq!(git(&f.repo_dir, &["branch", "--list"]), before, "no train branch may be created");
    assert_eq!(store.kv_get("fix_base").unwrap().as_deref(), Some(BASE));
}

#[test]
fn test_accepted_terra_fix_is_merged_before_the_base_moves() {
    // An open-but-accepted Terra fix is required: the train merges it, then promotes with it in.
    let f = fixture();
    // The fix base is the Terra base name, so it must be a real branch for the train's own git checks.
    git(&f.repo_dir, &["branch", BASE, "fix"]);
    let repo = repo_cfg(&f);
    let head = feature(&f.repo_dir, "fix-a", "a.txt");
    let e = env();
    let mut store = train_store(&e);
    let now = Utc::now();
    let mut u = Unit::new("gui-a", UnitKind::Bug, "title gui-a", now);
    u.data = json!({ "angle": "gui-sweep", "file": "src/x.cpp", "line": 1 });
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
    store
        .add_accepted(&AcceptedRow {
            unit: "gui-a".into(),
            branch: "fix-a".into(),
            head,
            verdict: Verdict::Accept,
            title: "fix gui-a".into(),
            reviewer: "luna".into(),
            kind: UnitKind::Bug,
            ci: false,
            at: now,
            batch_of: None,
        })
        .unwrap();
    match run_on(&repo, &mut store, &e.cfg, false) {
        TrainVerdict::Promoted { merged, .. } => assert_eq!(merged, vec!["gui-a".to_string()]),
        other => panic!("expected Promoted, got {other:?}"),
    }
    assert_eq!(store.get_unit("gui-a").unwrap().unwrap().status, UnitStatus::Integrated);
}

// ----- D-81: [sweep_gate].mode = "advisory" -----

#[test]
fn test_advisory_select_puts_required_terra_fix_first_and_notes_a_missing_one() {
    let mut e = env();
    e.cfg.mode = "advisory".into();
    e.add("gui-a");
    e.accept("gui-a", "fix/a", "pending", "ACCEPT");
    let state = e.snap(BASE);
    assert!(state.advisory);
    let cands = vec![row("feature", "other"), row("fix/a", "pending")];
    let mut notes = Vec::new();
    let picked = sweep::select_candidates_advisory(&state, &cands, 1, &Landed, &mut notes);
    assert_eq!(picked, vec![cands[1].clone()], "the required fix still goes first");
    assert!(notes.is_empty(), "{notes:?}");
    // The required fix is not offered: enforce refuses the train, advisory notes it and goes on.
    let picked = sweep::select_candidates_advisory(&state, &[row("feature", "other")], 40, &Landed, &mut notes);
    let branches: Vec<&str> = picked.iter().map(|r| r.branch.as_str()).collect();
    assert_eq!(branches, vec!["feature"]);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("enforce would refuse this train") && notes[0].contains("fix/a"), "{notes:?}");
}

#[test]
fn test_advisory_gate_reports_its_state_but_is_not_a_hold_for_the_train() {
    let mut e = env();
    e.cfg.mode = "advisory".into();
    e.add("gui-a");
    let state = e.snap(BASE);
    assert!(state.advisory && state.enabled);
    // The reason is still computed (for the train log and `kads why --train`); the train decides not to hold.
    assert!(sweep::gate_reason(&state).is_some_and(|r| r.contains("findings still need accepted fixes")));
}

#[test]
fn test_advisory_train_is_not_postponed_for_an_open_terra_finding() {
    let f = fixture();
    let repo = repo_cfg(&f);
    // The fix base must be a real branch for the train's own git checks.
    git(&f.repo_dir, &["branch", BASE, "fix"]);
    let head = feature(&f.repo_dir, "fix-a", "a.txt");
    let mut e = env();
    e.cfg.mode = "advisory".into();
    let mut store = train_store(&e);
    let now = Utc::now();
    // A Terra finding with no accepted fix: enforce mode postpones the train for it.
    let mut open = Unit::new("gui-open", UnitKind::Bug, "title gui-open", now);
    open.data = json!({ "angle": "gui-sweep", "file": "src/y.cpp", "line": 2 });
    store.upsert_unit(&open).unwrap();
    // An accepted, mergeable feature candidate.
    let mut feat = Unit::new("feat-a", UnitKind::Feature, "title feat-a", now);
    feat.status = UnitStatus::Accepted;
    store.upsert_unit(&feat).unwrap();
    store
        .add_accepted(&AcceptedRow {
            unit: "feat-a".into(),
            branch: "fix-a".into(),
            head,
            verdict: Verdict::Accept,
            title: "feat a".into(),
            reviewer: "luna".into(),
            kind: UnitKind::Feature,
            ci: false,
            at: now,
            batch_of: None,
        })
        .unwrap();
    match run_on(&repo, &mut store, &e.cfg, false) {
        TrainVerdict::Promoted { merged, .. } => assert_eq!(merged, vec!["feat-a".to_string()]),
        other => panic!("advisory must not postpone the train: {other:?}"),
    }
}
