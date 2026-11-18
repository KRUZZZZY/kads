//! stream/train: hosted CI failures on the latest train go through a review before a fix lane takes
//! them. A product failure enters the instance's `ci-triage` step with the CI tier and is handed to the
//! supervisor; an infrastructure failure reruns the CI (bounded) instead; a triage verdict of
//! infrastructure reruns it too; and a CI unit no lane can take is reported once. The config is the
//! instance's (`instances/zene`) with its commands replaced by fakes; nothing reaches GitHub.

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::StepState;
use kads_store::{EventFilter, Store};
use kads_train::ci::{self, CiRecord, Step};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000, 0).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Lab {
    _dir: TempDir,
    root: PathBuf,
    set: ConfigSet,
    store: Store,
    sha: String,
}

/// A fake command: logs its argv to calls.log and prints the file `<tag>.out` from the lab.
fn fake(root: &Path, tag: &str) -> Vec<String> {
    let path = root.join(format!("{tag}.sh"));
    fs::write(
        &path,
        format!("#!/bin/sh\necho \"{tag} $*\" >> \"{}\"\ncat \"{}\" 2>/dev/null\nexit 0\n", root.join("calls.log").display(), root.join(format!("{tag}.out")).display()),
    )
    .unwrap();
    vec!["sh".into(), path.display().to_string()]
}

fn lab(failed_log: &str) -> Lab {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "a"]);
    git(&repo, &["branch", "050/m0-train-2"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);

    let mut set = ConfigSet::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene")).expect("instance loads");
    set.policy.sweep_gate.enabled = false;
    set.repo.repo.path = repo.display().to_string();
    set.repo.repair.enabled = false;
    let ci = &mut set.policy.ci;
    ci.runs_command = fake(&root, "runs");
    ci.failed_log_command = fake(&root, "failedlog");
    ci.rerun_command = fake(&root, "rerun");
    ci.run_log_command = fake(&root, "runlog");
    fs::write(root.join("failedlog.out"), failed_log).unwrap();
    let runs = json!({"workflow_runs": [
        {"id": 41, "name": "build", "status": "completed", "conclusion": "failure", "run_attempt": 1, "head_branch": "ci/m0-train-2-x", "html_url": "https://ci.invalid/41"},
        {"id": 42, "name": "quality-gates", "status": "completed", "conclusion": "success", "run_attempt": 1, "head_branch": "ci/m0-train-2-x", "html_url": "https://ci.invalid/42"}
    ]});
    fs::write(root.join("runs.out"), runs.to_string()).unwrap();

    let store = Store::open_in_memory().unwrap();
    store.kv_set("fix_base", "050/m0-train-2", now()).unwrap();
    let rec = CiRecord {
        train: "050/m0-train-2".into(),
        sha: sha.clone(),
        status: "submitted".into(),
        at: now().to_rfc3339(),
        reference: "ci/m0-train-2-x".into(),
        detail: String::new(),
        runs: vec![],
        candidate: false,
    };
    store.kv_set(ci::STATUS_KEY, &serde_json::to_string(&rec).unwrap(), now()).unwrap();
    Lab { _dir: dir, root, set, store, sha }
}

impl Lab {
    fn poll(&mut self) -> String {
        let state = self.root.join("state");
        let active = |_: &str| true;
        let env = ci::CiEnv { repo: &self.set.repo, policy: &self.set.policy, active: &active, state_dir: &state, now: now() };
        match kads_train::ci_watch::poll_cfg(&mut self.store, &env, &self.set).unwrap() {
            Step::Ran(t) | Step::Skipped(t) => t,
        }
    }
    fn calls(&self, tag: &str) -> usize {
        fs::read_to_string(self.root.join("calls.log")).unwrap_or_default().lines().filter(|l| l.starts_with(tag)).count()
    }
    fn notices(&self) -> Vec<String> {
        self.store
            .events(&EventFilter { kind: Some(kads_core::model::EventKind::Notify), ..EventFilter::default() })
            .unwrap()
            .into_iter()
            .map(|e| e.summary)
            .collect()
    }
}

const PRODUCT_LOG: &str = "Build\tFAILED: tests/x.cpp.o\ntests/src/gui/MixerSendsOnFadersTest.cpp:278:81: error: no matching function\n";

#[test]
fn a_product_failure_is_triaged_before_a_fix_lane_and_handed_to_the_supervisor() {
    let mut l = lab(PRODUCT_LOG);
    let text = l.poll();
    let ci_units: Vec<_> = l.store.list_units().unwrap().into_iter().filter(|u| u.ci).collect();
    assert_eq!(ci_units.len(), 1, "{text}");
    let u = &ci_units[0];
    assert_eq!(u.step.as_deref(), Some("ci-triage"), "{text}");
    assert_eq!(u.state, Some(StepState::Waiting));
    assert_eq!(u.tier.as_deref(), Some("ci-urgent"));
    assert_eq!(u.data["ci_source_sha"], l.sha.as_str());
    // The supervisor got the incident once, with the failing evidence.
    let sol: Vec<_> = l.store.list_units().unwrap().into_iter().filter(|x| x.step.as_deref() == Some("train-watch")).collect();
    assert_eq!(sol.len(), 1, "{text}");
    assert_eq!(sol[0].data["job"], "failure");
    assert!(sol[0].data["error_excerpt"].as_str().unwrap().contains("MixerSendsOnFadersTest.cpp:278"));
    assert_eq!(sol[0].data["ci_bugs"][0], u.id.as_str());
    // A second poll queues nothing more.
    l.poll();
    assert_eq!(l.store.list_units().unwrap().iter().filter(|x| x.ci).count(), 1);
    assert_eq!(l.store.list_units().unwrap().iter().filter(|x| x.step.as_deref() == Some("train-watch")).count(), 1);
    assert_eq!(l.calls("rerun"), 0, "a product failure is not rerun");
}

#[test]
fn an_infrastructure_failure_reruns_the_ci_and_needs_a_person_only_when_reruns_are_spent() {
    let mut l = lab("Error: No space left on device\n");
    l.set.policy.ci.max_reruns = 1;
    let text = l.poll();
    assert!(text.contains("build failed on infrastructure; build rerun (1/1)"), "{text}");
    assert_eq!(l.calls("rerun"), 1);
    assert!(l.store.list_units().unwrap().iter().all(|u| !u.ci), "no unit for an infrastructure failure");
    assert!(l.notices().iter().all(|n| !n.contains("infrastructure")), "no notice while a rerun is left: {:?}", l.notices());
    // The rerun's attempt 2 fails the same way: no rerun is left, so a person is told.
    let runs = fs::read_to_string(l.root.join("runs.out")).unwrap().replace("\"run_attempt\": 1", "\"run_attempt\": 2").replace("\"run_attempt\":1", "\"run_attempt\":2");
    fs::write(l.root.join("runs.out"), runs).unwrap();
    l.poll();
    assert_eq!(l.calls("rerun"), 1, "reruns are bounded per sha");
    assert!(l.notices().iter().any(|n| n.contains("failed on infrastructure; no unit queued")), "{:?}", l.notices());
}

#[test]
fn a_triage_verdict_of_infrastructure_reruns_the_run_once() {
    let mut l = lab(PRODUCT_LOG);
    l.poll();
    let mut u = l.store.list_units().unwrap().into_iter().find(|u| u.ci).unwrap();
    // The triage session said infrastructure: the unit completed with that outcome.
    u.data["prev"] = json!({"step": "ci-triage", "outcome": "infrastructure"});
    u.state = Some(StepState::Done);
    l.store.upsert_unit(&u).unwrap();
    let text = l.poll();
    assert!(text.contains("build rerun (1/2)"), "{text}");
    l.poll();
    assert_eq!(l.calls("rerun"), 1, "once per unit");
}

#[test]
fn a_ci_unit_no_lane_can_take_is_reported_once() {
    let mut l = lab(PRODUCT_LOG);
    let serving: Vec<String> = l
        .set
        .lanes
        .lane
        .iter()
        .filter(|lane| l.set.lane_roles(lane).contains(&"ci-triage".to_string()))
        .map(|lane| lane.name.clone())
        .collect();
    for lane in l.set.lanes.lane.iter_mut() {
        if serving.contains(&lane.name) {
            lane.enabled = false;
        }
    }
    l.poll();
    l.poll();
    let told: Vec<String> = l.notices().into_iter().filter(|n| n.contains("no enabled lane can take it")).collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("waits at ci-triage"), "{}", told[0]);
}

#[test]
fn legacy_ci_units_without_a_pinned_source_are_left_to_the_train() {
    let l = lab(PRODUCT_LOG);
    let mut u = kads_core::records::Unit::new("ci-legacy-1", kads_core::model::UnitKind::Bug, "legacy", now());
    u.ci = true;
    u.status = kads_core::model::UnitStatus::Accepted;
    l.store.upsert_unit(&u).unwrap();
    let state = l.root.join("state");
    let active = |_: &str| true;
    let env = ci::CiEnv { repo: &l.set.repo, policy: &l.set.policy, active: &active, state_dir: &state, now: now() };
    let step = kads_train::ci_repair::accept_repairs(&l.store, &env).unwrap();
    assert_eq!(step, Step::Ran("no accepted CI unit awaiting a repair record".into()));
    assert!(l.store.kv_get("ci.repair.ci-legacy-1").unwrap().is_none());
}
