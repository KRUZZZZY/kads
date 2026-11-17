//! Duet behaviour ported from the Python duet tests (duet/test_duet.py): review packets run first
//! and `keep_queue: false` drops the queue; a non-JSON plan is retried once; a lead limit stops
//! before any retry; a resume id reaches the lead's plan call. Scripted FakeAdapters, throwaway git
//! repository. Helpers are copied from duet.rs, which other lanes edit.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use kads_adapters::{
    AdapterError, CancelToken, Caps, FakeAdapter, FakeStep, Outcome, SessionRequest, SessionResult,
    Usage,
};
use kads_core::config::pairings::{DuetLimits, LeanTools};
use kads_core::model::LaneRole;
use kads_job::duet::DuetRunner;
use kads_job::run::SessionRunner;
use serde_json::Value;
use tempfile::TempDir;

const PLAN_TWO_PACKETS: &str = r#"{"verdict":"plan","summary":"two files","packets":[{"id":"P1","goal":"add a.txt","instructions":"create a.txt containing a","files":["a.txt"],"commands":[],"done_when":"a.txt is committed"},{"id":"P2","goal":"add b.txt","instructions":"create b.txt containing b","files":["b.txt"],"commands":[],"done_when":"b.txt is committed"}]}"#;

/// After P1, the lead replaces the queue with one new packet, fix1, and drops P2.
const REVIEW_NEXT_REPLACES_QUEUE: &str = r#"{"verdict":"next","notes":"a.txt in place; fix1 replaces the rest","packets":[{"id":"fix1","goal":"add c.txt","instructions":"create c.txt containing c","files":["c.txt"],"commands":[],"done_when":"c.txt is committed"}],"keep_queue":false}"#;

const REVIEW_DONE: &str = r#"{"verdict":"done","notes":"both files committed","packets":[],"keep_queue":true}"#;

const PLAN_BLOCKED: &str =
    r#"{"verdict":"blocked","summary":"","packets":[],"blocked_reason":"no build tool here"}"#;

const PLAN_EMPTY: &str = r#"{"verdict":"plan","summary":"nothing to do","packets":[]}"#;

/// A lead reply with no verdict object at all.
const NOT_JSON: &str = "I would add two files, probably.";

fn step(text: &str) -> FakeStep {
    FakeStep {
        report: Some(text.to_string()),
        usage: Usage { requests: 1, input: 5, output: 5, cost_usd: 0.25, ..Usage::default() },
        ..FakeStep::default()
    }
}

fn commit(file: &str, message: &str) -> FakeStep {
    FakeStep {
        files: vec![(file.to_string(), format!("{file}\n"))],
        commit_message: Some(message.to_string()),
        report: Some("STATUS: done".to_string()),
        usage: Usage { requests: 2, input: 40, output: 8, cost_usd: 0.5, ..Usage::default() },
        ..FakeStep::default()
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Fixture {
    _tmp: TempDir,
    repo: PathBuf,
    run: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("seed.txt"), "seed\n").expect("seed file");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "seed"]);
    let run = tmp.path().join("run");
    Fixture { _tmp: tmp, repo, run }
}

fn request(fx: &Fixture, prompt: &str) -> SessionRequest {
    SessionRequest {
        unit: "Q-TEST".to_string(),
        lane: "duet-test".to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        model: "duet:test-pair".to_string(),
        effort: None,
        prompt: prompt.to_string(),
        cwd: fx.repo.clone(),
        run_dir: fx.run.clone(),
        write: true,
        resume: None,
        account: None,
        caps: Caps::default(),
        env: Default::default(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

/// Shares a FakeAdapter so the test can read its recorded calls after the run.
struct Shared(Arc<FakeAdapter>);

impl SessionRunner for Shared {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        self.0.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        "fake".to_string()
    }
}

struct Built {
    runner: DuetRunner,
    lead: Arc<FakeAdapter>,
    worker: Arc<FakeAdapter>,
}

fn build(lead_steps: Vec<FakeStep>, worker_steps: Vec<FakeStep>, limits: DuetLimits) -> Built {
    let lead = Arc::new(FakeAdapter::new(lead_steps));
    let worker = Arc::new(FakeAdapter::new(worker_steps));
    let runner = DuetRunner {
        label: "test-pair".to_string(),
        lead: Box::new(Shared(lead.clone())),
        worker: Box::new(Shared(worker.clone())),
        lead_model: "lead-model".to_string(),
        worker_model: "worker-model".to_string(),
        limits,
        tools: LeanTools::default(),
        lead_resumable: true,
        transient_retry_delay: Duration::ZERO,
        templates: None,
    };
    Built { runner, lead, worker }
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

// Python: test_review_packets_go_first_and_keep_queue_false_drops_the_plan. The packets a review
// returns run before the rest of the plan, and keep_queue false drops the queued packets (P2).
#[test]
fn review_packets_run_first_and_keep_queue_false_drops_the_queue() {
    let fx = fixture();
    let built = build(
        vec![
            step(PLAN_TWO_PACKETS),
            step(REVIEW_NEXT_REPLACES_QUEUE),
            step(REVIEW_DONE),
            step("# Final\n\nDone."),
        ],
        vec![commit("a.txt", "packet P1"), commit("c.txt", "packet fix1")],
        DuetLimits::default(),
    );

    let res = built
        .runner
        .run(&request(&fx, "Add a.txt and b.txt."), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    let worker_calls = built.worker.calls();
    assert_eq!(worker_calls.len(), 2, "P2 was dropped: only P1 and fix1 ran");
    let second = fs::read_to_string(fx.run.join("duet/04-worker/prompt.md")).expect("worker prompt");
    assert!(second.contains("fix1"), "the second worker turn is the review's packet: {second}");
    assert!(!second.contains("\"P2\""), "{second}");
    assert_eq!(built.lead.calls().len(), 4, "plan, review of P1, review of fix1, final");
}

// Python: test_bad_json_is_retried_once. A plan reply that is not JSON is retried once, and the
// valid retry is the plan that runs.
#[test]
fn a_bad_plan_reply_is_retried_once_and_the_valid_retry_is_used() {
    let fx = fixture();
    let built = build(
        vec![step(NOT_JSON), step(PLAN_BLOCKED), step("# Final\n\nBlocked, as the lead said.")],
        vec![],
        DuetLimits::default(),
    );

    let res = built
        .runner
        .run(&request(&fx, "Add two files."), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    let lead_calls = built.lead.calls();
    assert_eq!(lead_calls.len(), 3, "plan, its retry, then the final report");
    let summary = read_json(&fx.run.join("duet/summary.json"));
    assert!(
        summary["reason"].as_str().is_some_and(|r| r.starts_with("the lead's plan is blocked")),
        "{summary}"
    );
    assert_eq!(summary["cycles"], 0);
    assert!(built.worker.calls().is_empty());
}

// Python: test_lead_quota_stops_before_json_retry. A limit on the lead's first call stops the duet
// before any JSON retry: one lead call, no worker call, outcome usage-limit.
#[test]
fn a_lead_limit_stops_before_the_json_retry() {
    let fx = fixture();
    let built = build(
        vec![FakeStep { outcome: Some("limit".to_string()), ..FakeStep::default() }],
        vec![],
        DuetLimits::default(),
    );

    let res = built
        .runner
        .run(&request(&fx, "Add two files."), &CancelToken::default())
        .expect("the duet returns a result");
    assert!(matches!(res.outcome, Outcome::Limit { .. }), "{:?}", res.outcome);
    assert_eq!(built.lead.calls().len(), 1, "no retry after a limit");
    assert!(built.worker.calls().is_empty());
    assert_eq!(read_json(&fx.run.join("duet/summary.json"))["outcome"], "usage-limit");
}

// Python: test_exec_interface_reads_pairing_and_resume (the resume part). A resume id given to the
// duet resumes the lead's plan call, and the lead's session id comes back on the result.
#[test]
fn a_resume_id_goes_to_the_lead_plan_call() {
    let fx = fixture();
    let built = build(vec![step(PLAN_EMPTY), step("# Final\n\nNothing to do.")], vec![], DuetLimits::default());

    let mut req = request(&fx, "Carry on.");
    req.resume = Some("old-lead".to_string());
    let res = built.runner.run(&req, &CancelToken::default()).expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    let lead_calls = built.lead.calls();
    assert_eq!(lead_calls[0].resume.as_deref(), Some("old-lead"));
    assert!(built.worker.calls().is_empty());
}
