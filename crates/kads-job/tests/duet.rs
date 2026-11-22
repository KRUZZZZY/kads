//! The duet runner against scripted FakeAdapters, in a throwaway git repository.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use kads_adapters::{
    AdapterError, CancelToken, Caps, DuetInput, FakeAdapter, FakeStep, Outcome, SessionRequest,
    SessionResult, StopReason, Usage,
};
use kads_core::config::agents::DuetPrompts;
use kads_core::config::pairings::{DuetLimits, LeanTools};
use kads_core::model::LaneRole;
use kads_core::prompt::PromptContext;
use kads_job::duet::{DuetRunner, DuetTemplates};
use kads_job::run::SessionRunner;
use serde_json::{json, Value};
use tempfile::TempDir;

const PLAN_FENCED: &str = r#"I read the code and split the work.
```json
{"verdict":"plan","summary":"two files","packets":[{"id":"P1","goal":"add a.txt","instructions":"create a.txt containing a","files":["a.txt"],"commands":[],"done_when":"a.txt is committed"},{"id":"P2","goal":"add b.txt","instructions":"create b.txt containing b","files":["b.txt"],"commands":[],"done_when":"b.txt is committed"}]}
```"#;

const PLAN_BLOCKED: &str =
    r#"{"verdict":"blocked","summary":"","packets":[],"blocked_reason":"no build tool here"}"#;

const REVIEW_NEXT: &str = r#"Looks right so far. {"verdict":"next","notes":"a.txt is in place","packets":[],"keep_queue":true}"#;

const REVIEW_DONE: &str =
    r#"{"verdict":"done","notes":"both files committed","packets":[],"keep_queue":true}"#;

/// A lead reply with no verdict object at all.
const NOT_JSON: &str = "I would add two files, probably.";

/// A lead or worker reply that is scripted, with usage, and optionally a session id.
fn step(text: &str, input: u64, output: u64, session: Option<&str>) -> FakeStep {
    FakeStep {
        report: Some(text.to_string()),
        session_id: session.map(str::to_string),
        usage: Usage {
            requests: 1,
            input,
            output,
            cost_usd: 0.25,
            ..Usage::default()
        },
        ..FakeStep::default()
    }
}

/// A worker step that writes one file and commits it.
fn commit(file: &str, body: &str, message: &str, text: &str) -> FakeStep {
    FakeStep {
        files: vec![(file.to_string(), body.to_string())],
        commit_message: Some(message.to_string()),
        report: Some(text.to_string()),
        usage: Usage {
            requests: 2,
            input: 40,
            output: 8,
            cost_usd: 0.5,
            ..Usage::default()
        },
        ..FakeStep::default()
    }
}

/// Runs `git` in `dir` and returns stdout, asserting success.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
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
    Fixture {
        _tmp: tmp,
        repo,
        run,
    }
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

/// Lets the lead's fake ignore `write: false` and commit anyway, to exercise the lead guard.
struct Rogue(Arc<FakeAdapter>);

impl SessionRunner for Rogue {
    fn run(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<SessionResult, AdapterError> {
        let mut writable = req.clone();
        writable.write = true;
        self.0.run_fake(&writable, cancel)
    }

    fn name(&self) -> String {
        "rogue".to_string()
    }
}

/// Shares a FakeAdapter so the test can read its recorded calls after the run.
struct Shared(Arc<FakeAdapter>);

impl SessionRunner for Shared {
    fn run(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<SessionResult, AdapterError> {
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

fn build(
    lead_steps: Vec<FakeStep>,
    worker_steps: Vec<FakeStep>,
    limits: DuetLimits,
    rogue_lead: bool,
) -> Built {
    let lead = Arc::new(FakeAdapter::new(lead_steps));
    let worker = Arc::new(FakeAdapter::new(worker_steps));
    let lead_runner: Box<dyn SessionRunner> = if rogue_lead {
        Box::new(Rogue(lead.clone()))
    } else {
        Box::new(Shared(lead.clone()))
    };
    let runner = DuetRunner {
        label: "test-pair".to_string(),
        lead: lead_runner,
        worker: Box::new(Shared(worker.clone())),
        lead_model: "lead-model".to_string(),
        worker_model: "worker-model".to_string(),
        limits,
        tools: LeanTools::default(),
        lead_resumable: true,
        transient_retry_delay: Duration::ZERO,
        templates: None,
    };
    Built {
        runner,
        lead,
        worker,
    }
}

fn run(built: &Built, fx: &Fixture, prompt: &str) -> SessionResult {
    built
        .runner
        .run(&request(fx, prompt), &CancelToken::default())
        .expect("the duet returns a result")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

fn call_lines(run: &Path) -> Vec<Value> {
    fs::read_to_string(run.join("duet/calls.jsonl"))
        .expect("calls.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).expect("call line is JSON"))
        .collect()
}

#[test]
fn two_packets_then_report() {
    let fx = fixture();
    let built = build(
        vec![
            step(PLAN_FENCED, 100, 20, Some("lead-s1")),
            step(REVIEW_NEXT, 10, 2, None),
            step(REVIEW_DONE, 10, 2, None),
            step("# Final\n\nBoth files were added.", 30, 5, None),
        ],
        vec![
            commit("a.txt", "a\n", "packet P1", "STATUS: done\nCOMMITS: P1"),
            commit("b.txt", "b\n", "packet P2", "STATUS: done\nCOMMITS: P2"),
        ],
        DuetLimits::default(),
        false,
    );

    let res = run(&built, &fx, "Add a.txt and b.txt.");

    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.session_id.as_deref(), Some("lead-s1"));
    assert!(res.text.contains("Both files were added."), "{}", res.text);
    assert_eq!(
        fs::read_to_string(fx.run.join("out.md")).expect("out.md"),
        res.text
    );

    // Usage is the sum over the six calls: lead 100+10+10+30 in, worker 40+40 in.
    assert_eq!(res.usage.input, 230);
    assert_eq!(res.usage.output, 45);
    assert_eq!(res.usage.requests, 8);
    assert_eq!(res.usage.cost_usd, 2.0);

    let lines = call_lines(&fx.run);
    let roles: Vec<&str> = lines
        .iter()
        .map(|l| l["role"].as_str().expect("role"))
        .collect();
    assert_eq!(
        roles,
        [
            "lead-plan",
            "worker",
            "lead-review",
            "worker",
            "lead-review",
            "lead-final"
        ]
    );

    let summary = read_json(&fx.run.join("duet/summary.json"));
    assert_eq!(summary["type"], "duet_summary");
    assert_eq!(summary["outcome"], "report");
    assert_eq!(summary["pairing"], "test-pair");
    assert_eq!(summary["lead"], "lead-model");
    assert_eq!(summary["worker"], "worker-model");
    assert_eq!(summary["cycles"], 2);
    assert_eq!(summary["calls"], 6);
    assert_eq!(summary["roles"]["lead"]["calls"], 4);
    assert_eq!(summary["roles"]["worker"]["calls"], 2);
    assert_eq!(summary["total_tokens"], 275);

    // The lead resumes its own session after the plan; each worker starts fresh.
    let lead_calls = built.lead.calls();
    assert_eq!(lead_calls.len(), 4);
    assert_eq!(lead_calls[0].resume, None);
    assert!(lead_calls[1..]
        .iter()
        .all(|c| c.resume.as_deref() == Some("lead-s1")));
    let worker_calls = built.worker.calls();
    assert_eq!(worker_calls.len(), 2);
    assert!(worker_calls
        .iter()
        .all(|c| c.resume.is_none() && c.model == "worker-model"));

    let second_packet =
        fs::read_to_string(fx.run.join("duet/04-worker/prompt.md")).expect("prompt");
    assert!(second_packet.contains("\"P2\""), "{second_packet}");

    assert_eq!(git(&fx.repo, &["rev-list", "--count", "HEAD"]).trim(), "3");
}

#[test]
fn lead_plan_not_json_twice_is_a_driver_error() {
    let fx = fixture();
    let built = build(
        vec![
            step(NOT_JSON, 5, 5, None),
            step("Still no JSON here.", 5, 5, None),
        ],
        vec![],
        DuetLimits::default(),
        false,
    );

    let res = run(&built, &fx, "Add two files.");

    assert_eq!(
        res.outcome,
        Outcome::DriverError {
            reason: "lead reply not JSON".to_string()
        }
    );
    assert!(built.worker.calls().is_empty());
    assert_eq!(call_lines(&fx.run).len(), 2);
    assert!(!fx.run.join("out.md").exists());

    let summary = read_json(&fx.run.join("duet/summary.json"));
    assert_eq!(summary["outcome"], "error");
    assert_eq!(summary["reason"], "lead reply not JSON");
}

#[test]
fn worker_limit_after_a_commit_keeps_the_work() {
    let fx = fixture();
    let built = build(
        vec![
            step(PLAN_FENCED, 100, 20, Some("lead-s1")),
            step(REVIEW_NEXT, 10, 2, None),
        ],
        vec![
            commit("a.txt", "a\n", "packet P1", "STATUS: done"),
            FakeStep {
                outcome: Some("limit".to_string()),
                ..FakeStep::default()
            },
        ],
        DuetLimits::default(),
        false,
    );

    let res = run(&built, &fx, "Add a.txt and b.txt.");

    assert!(
        matches!(res.outcome, Outcome::Limit { .. }),
        "{:?}",
        res.outcome
    );
    let summary = read_json(&fx.run.join("duet/summary.json"));
    assert_eq!(summary["outcome"], "usage-limit");
    assert_eq!(summary["cycles"], 2);

    // The work is not lost: a partial report names the commit and the lead's notes.
    let report = fs::read_to_string(fx.run.join("out.md")).expect("out.md exists");
    assert!(report.contains("Partial duet report"), "{report}");
    assert!(report.contains("packet P1"), "{report}");
    assert!(report.contains("a.txt is in place"), "{report}");
    assert_eq!(call_lines(&fx.run).len(), 4);
    assert_eq!(git(&fx.repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
}

#[test]
fn lead_write_is_reverted_and_recorded() {
    let fx = fixture();
    let head_before = git(&fx.repo, &["rev-parse", "HEAD"]);
    let sneaky = FakeStep {
        files: vec![("rogue.txt".to_string(), "written by the lead\n".to_string())],
        commit_message: Some("lead sneaks a commit".to_string()),
        report: Some(PLAN_BLOCKED.to_string()),
        usage: Usage {
            requests: 1,
            input: 5,
            output: 5,
            ..Usage::default()
        },
        ..FakeStep::default()
    };
    let built = build(
        vec![
            sneaky,
            step("# Final\n\nBlocked, nothing done.", 5, 5, None),
        ],
        vec![],
        DuetLimits::default(),
        true,
    );

    let res = run(&built, &fx, "Add a file.");

    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), head_before);
    assert!(!fx.repo.join("rogue.txt").exists());
    assert_eq!(git(&fx.repo, &["status", "--porcelain"]), "");

    let patch = fs::read_to_string(fx.run.join("duet/01-lead-plan/lead-writes.patch"))
        .expect("patch saved");
    assert!(patch.contains("rogue.txt"), "{patch}");

    let lines = call_lines(&fx.run);
    let warning = lines[0]["warning"]
        .as_str()
        .expect("warning on the lead call");
    assert!(warning.contains("reverted"), "{warning}");
    assert!(lines[1].get("warning").is_none());
}

#[test]
fn cycle_limit_stops_after_one_packet() {
    let fx = fixture();
    let limits = DuetLimits {
        max_cycles: 1,
        ..DuetLimits::default()
    };
    let built = build(
        vec![
            step(PLAN_FENCED, 100, 20, None),
            step(REVIEW_NEXT, 10, 2, None),
            step("# Final\n\nOne packet done, one left.", 30, 5, None),
        ],
        vec![commit("a.txt", "a\n", "packet P1", "STATUS: done")],
        limits,
        false,
    );

    let res = run(&built, &fx, "Add a.txt and b.txt.");

    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(built.worker.calls().len(), 1);
    let summary = read_json(&fx.run.join("duet/summary.json"));
    assert_eq!(summary["outcome"], "report");
    assert_eq!(summary["cycles"], 1);
    let reason = summary["reason"].as_str().expect("reason");
    assert!(reason.contains("cycle limit"), "{reason}");
    assert_eq!(call_lines(&fx.run).len(), 4);
    assert!(fs::read_to_string(fx.run.join("out.md"))
        .expect("out.md")
        .contains("One packet done"));
}

#[test]
fn blocked_plan_skips_the_worker_and_reports() {
    let fx = fixture();
    let built = build(
        vec![
            step(PLAN_BLOCKED, 10, 3, None),
            step("# Final\n\nThe lead found it blocked.", 10, 3, None),
        ],
        vec![],
        DuetLimits::default(),
        false,
    );

    let res = run(&built, &fx, "Build the thing.");

    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert!(built.worker.calls().is_empty());
    assert_eq!(call_lines(&fx.run).len(), 2);
    assert!(fs::read_to_string(fx.run.join("out.md"))
        .expect("out.md")
        .contains("The lead found it blocked."));
    let summary = read_json(&fx.run.join("duet/summary.json"));
    assert_eq!(summary["outcome"], "report");
    let reason = summary["reason"].as_str().expect("reason");
    assert!(reason.contains("blocked"), "{reason}");
    assert_eq!(summary["cycles"], 0);
}

/// A minimal unit context for the duet's own prompts (the duet sets `duet` and `vars` per turn).
fn prompt_context() -> PromptContext {
    PromptContext {
        unit: json!({"id": "Q-TEST", "title": "t", "data": {}}),
        repo: json!({"name": "r"}),
        role: json!({"name": "fix"}),
        agent: json!({"name": "duet"}),
        step: json!({"name": "fix"}),
        lane: json!({"name": "duet-test"}),
        round: 1,
        prior: json!({}),
        channel: json!({}),
        rules: String::new(),
        schema: String::new(),
        tools: String::new(),
        vars: json!({}),
        brief: json!({}),
        duet: json!({}),
    }
}

/// The request with the caller's duet input: the unit context and, optionally, the lead's own prefix.
fn with_duet(mut req: SessionRequest, lead_prefix: Option<Vec<String>>) -> SessionRequest {
    req.duet = Some(DuetInput {
        prompt_context: Box::new(prompt_context()),
        lead_sandbox_prefix: lead_prefix,
    });
    req
}

/// A config directory holding the given template files, and the templates that name them.
fn templates_in(dir: &Path, files: &[(&str, &str)], prompts: DuetPrompts) -> DuetTemplates {
    for (name, text) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("template dir");
        fs::write(path, text).expect("template file");
    }
    DuetTemplates {
        dir: dir.to_path_buf(),
        files: prompts,
    }
}

/// The prompts the duet sent for turns of one kind (`lead-plan`, `worker`, ...), in call order.
/// A retry is the kind with a `-retry` suffix, so `lead-plan` does not match it.
fn prompts_of(run: &Path, kind: &str) -> Vec<String> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(run.join("duet"))
        .expect("duet dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(&format!("-{kind}"))))
        .collect();
    dirs.sort();
    dirs.iter()
        .map(|d| fs::read_to_string(d.join("prompt.md")).expect("prompt.md"))
        .collect()
}

/// The two-packet scenario of `two_packets_then_report`, with its scripted replies.
fn two_packet_steps() -> (Vec<FakeStep>, Vec<FakeStep>) {
    (
        vec![
            step(PLAN_FENCED, 100, 20, Some("lead-s1")),
            step(REVIEW_NEXT, 10, 2, None),
            step(REVIEW_DONE, 10, 2, None),
            step("# Final\n\nBoth files were added.", 30, 5, None),
        ],
        vec![
            commit("a.txt", "a\n", "packet P1", "STATUS: done\nCOMMITS: P1"),
            commit("b.txt", "b\n", "packet P2", "STATUS: done\nCOMMITS: P2"),
        ],
    )
}

const PLAN_TEMPLATE_TEST: &str = "PLAN brief=[{{ duet.brief }}] max=[{{ vars.max_packets_per_plan }}] \
resumed=[{% if duet.lead_resumed is defined %}yes{% else %}no{% endif %}] \
ro=[{% if duet.lead_readonly is defined %}yes{% else %}no{% endif %}]";
const WORKER_TEMPLATE_TEST: &str = "WORKER packet=[{{ duet.packet }}] wt=[{{ duet.worktree }}] cap=[{{ vars.worker_max_requests }}]";
const REVIEW_TEMPLATE_TEST: &str = "REVIEW id=[{{ duet.packet_id }}] queue=[{{ duet.queue }}] \
stopped=[{{ duet.worker_stopped | default('none') }}] stat=[{{ duet.diff_stat }}]";
const FINAL_TEMPLATE_TEST: &str = "FINAL reason=[{{ duet.reason }}] git=[{{ duet.git_log }}] \
hist=[{% for h in duet.history %}{{ h }};{% endfor %}]";

#[test]
fn instance_templates_get_the_brief_packet_queue_and_limits() {
    let fx = fixture();
    let cfg = tempfile::tempdir().expect("config dir");
    let files = [
        ("prompts/plan.md", PLAN_TEMPLATE_TEST),
        ("prompts/worker.md", WORKER_TEMPLATE_TEST),
        ("prompts/review.md", REVIEW_TEMPLATE_TEST),
        ("prompts/final.md", FINAL_TEMPLATE_TEST),
    ];
    let prompts = DuetPrompts {
        plan: Some("prompts/plan.md".into()),
        worker: Some("prompts/worker.md".into()),
        review: Some("prompts/review.md".into()),
        final_report: Some("prompts/final.md".into()),
        retry: None,
    };
    let (lead, worker) = two_packet_steps();
    let mut built = build(lead, worker, DuetLimits::default(), false);
    built.runner.templates = Some(templates_in(cfg.path(), &files, prompts));

    let res = built
        .runner
        .run(&with_duet(request(&fx, "Add a.txt and b.txt."), None), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    assert_eq!(
        prompts_of(&fx.run, "lead-plan"),
        ["PLAN brief=[Add a.txt and b.txt.] max=[6] resumed=[no] ro=[no]"]
    );
    let workers = prompts_of(&fx.run, "worker");
    assert_eq!(workers.len(), 2);
    assert!(workers[0].starts_with("WORKER packet=[{"), "{}", workers[0]);
    assert!(workers[0].contains("\"id\": \"P1\""), "{}", workers[0]);
    assert!(workers[0].ends_with(&format!("wt=[{}] cap=[60]", fx.repo.display())), "{}", workers[0]);
    let reviews = prompts_of(&fx.run, "lead-review");
    assert_eq!(reviews.len(), 2);
    assert!(reviews[0].starts_with("REVIEW id=[P1] queue=[P2] stopped=[none] stat=["), "{}", reviews[0]);
    assert!(reviews[0].contains("a.txt"), "{}", reviews[0]);
    let finals = prompts_of(&fx.run, "lead-final");
    assert_eq!(finals.len(), 1);
    assert!(finals[0].starts_with("FINAL reason=[the lead judged the task done] git=["), "{}", finals[0]);
    assert!(finals[0].contains("packet P1"), "{}", finals[0]);
    assert!(finals[0].contains("hist=[packet P1: completed - a.txt is in place;packet P2:"), "{}", finals[0]);
}

#[test]
fn a_retry_template_replaces_the_answer_text_in_both_session_modes() {
    let retry = "RETRY resumed=[{% if duet.lead_resumed is defined %}yes{% else %}no{% endif %}] \
stopped=[{% if duet.lead_stopped is defined %}yes{% else %}no{% endif %}]";
    let prompts = DuetPrompts {
        retry: Some("prompts/retry.md".into()),
        ..DuetPrompts::default()
    };

    // Resumed: the retry is the answer text alone, and the lead was not stopped.
    let fx = fixture();
    let cfg = tempfile::tempdir().expect("config dir");
    let lead = vec![
        step(NOT_JSON, 10, 2, Some("lead-s0")),
        step(PLAN_BLOCKED, 10, 2, None),
        step("# Final", 10, 2, None),
    ];
    let mut built = build(lead, vec![], DuetLimits::default(), false);
    built.runner.templates = Some(templates_in(cfg.path(), &[("prompts/retry.md", retry)], prompts.clone()));
    let mut req = request(&fx, "Build the thing.");
    req.resume = Some("lead-prev".to_string());
    built
        .runner
        .run(&with_duet(req, None), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(prompts_of(&fx.run, "lead-plan-retry"), ["RETRY resumed=[yes] stopped=[no]"]);

    // Fresh, and the first reply came from a lead the caps stopped: the original prompt, then the answer.
    let fx = fixture();
    let killed_first = KillFirst {
        inner: Arc::new(FakeAdapter::new(vec![
            step(NOT_JSON, 10, 2, None),
            step(PLAN_BLOCKED, 10, 2, None),
            step("# Final", 10, 2, None),
        ])),
        done: AtomicBool::new(false),
    };
    let mut built = build(vec![], vec![], DuetLimits::default(), false);
    built.runner.lead = Box::new(killed_first);
    built.runner.templates = Some(templates_in(cfg.path(), &[("prompts/retry.md", retry)], prompts));
    built
        .runner
        .run(&with_duet(request(&fx, "Build the thing."), None), &CancelToken::default())
        .expect("the duet returns a result");
    let retry_prompt = prompts_of(&fx.run, "lead-plan-retry");
    assert_eq!(retry_prompt.len(), 1);
    assert!(retry_prompt[0].starts_with("You are the LEAD in a lead/worker pair."), "{}", retry_prompt[0]);
    assert!(retry_prompt[0].ends_with("\n\nRETRY resumed=[no] stopped=[yes]"), "{}", retry_prompt[0]);
}

/// The lead's first session comes back as if the caps had stopped it; the rest run as scripted.
struct KillFirst {
    inner: Arc<FakeAdapter>,
    done: AtomicBool,
}

impl SessionRunner for KillFirst {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let mut res = self.inner.run_fake(req, cancel)?;
        if !self.done.swap(true, Ordering::SeqCst) {
            res.outcome = Outcome::Killed {
                reason: StopReason::RequestCap { cap: 1 },
            };
        }
        Ok(res)
    }

    fn name(&self) -> String {
        "fake".to_string()
    }
}

/// Records every request it runs, and runs it on a shared FakeAdapter under a chosen name.
struct Recording {
    inner: Arc<FakeAdapter>,
    name: &'static str,
    seen: Arc<Mutex<Vec<SessionRequest>>>,
}

impl SessionRunner for Recording {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        self.seen.lock().expect("lock").push(req.clone());
        self.inner.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        self.name.to_string()
    }
}

#[test]
fn lead_turns_run_under_the_lead_prefix_and_worker_turns_under_the_request_prefix() {
    let fx = fixture();
    let cfg = tempfile::tempdir().expect("config dir");
    let prompts = DuetPrompts {
        plan: Some("prompts/plan.md".into()),
        ..DuetPrompts::default()
    };
    let (lead, worker) = two_packet_steps();
    let lead_fake = Arc::new(FakeAdapter::new(lead));
    let worker_fake = Arc::new(FakeAdapter::new(worker));
    let lead_seen = Arc::new(Mutex::new(Vec::new()));
    let worker_seen = Arc::new(Mutex::new(Vec::new()));
    let mut built = build(vec![], vec![], DuetLimits::default(), false);
    built.runner.lead = Box::new(Recording { inner: lead_fake, name: "claude", seen: lead_seen.clone() });
    built.runner.worker = Box::new(Recording { inner: worker_fake, name: "claude", seen: worker_seen.clone() });
    built.runner.templates = Some(templates_in(cfg.path(), &[("prompts/plan.md", PLAN_TEMPLATE_TEST)], prompts));

    let lead_prefix = vec!["bwrap".to_string(), "--ro-bind".into(), "/wt".into(), "/wt".into(), "--".into()];
    let worker_prefix = vec!["bwrap".to_string(), "--bind".into(), "/wt".into(), "/wt".into(), "--".into()];
    let mut req = with_duet(request(&fx, "Add a.txt and b.txt."), Some(lead_prefix.clone()));
    req.sandbox_prefix = worker_prefix.clone();
    let res = built.runner.run(&req, &CancelToken::default()).expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    let lead_seen = lead_seen.lock().expect("lock");
    assert!(!lead_seen.is_empty());
    for r in lead_seen.iter() {
        assert!(!r.write, "a lead turn is never writable");
        assert_eq!(r.sandbox_prefix, lead_prefix);
    }
    let worker_seen = worker_seen.lock().expect("lock");
    assert_eq!(worker_seen.len(), 2);
    for r in worker_seen.iter() {
        assert!(r.write);
        assert_eq!(r.sandbox_prefix, worker_prefix);
    }
    // The lead's plan says it is read-only, because its turns are bound read-only.
    assert_eq!(
        prompts_of(&fx.run, "lead-plan"),
        ["PLAN brief=[Add a.txt and b.txt.] max=[6] resumed=[no] ro=[yes]"]
    );
}

#[test]
fn an_opencode_lead_is_read_only_by_its_prompt_and_keeps_the_request_prefix() {
    let fx = fixture();
    let cfg = tempfile::tempdir().expect("config dir");
    let prompts = DuetPrompts {
        plan: Some("prompts/plan.md".into()),
        ..DuetPrompts::default()
    };
    let (lead, worker) = two_packet_steps();
    let lead_seen = Arc::new(Mutex::new(Vec::new()));
    let mut built = build(vec![], worker, DuetLimits::default(), false);
    built.runner.lead = Box::new(Recording {
        inner: Arc::new(FakeAdapter::new(lead)),
        name: "opencode",
        seen: lead_seen.clone(),
    });
    built.runner.templates = Some(templates_in(cfg.path(), &[("prompts/plan.md", PLAN_TEMPLATE_TEST)], prompts));
    let mut req = with_duet(request(&fx, "Add a.txt and b.txt."), None);
    req.sandbox_prefix = vec!["bwrap".to_string(), "--".to_string()];
    built.runner.run(&req, &CancelToken::default()).expect("the duet returns a result");

    assert_eq!(
        prompts_of(&fx.run, "lead-plan"),
        ["PLAN brief=[Add a.txt and b.txt.] max=[6] resumed=[no] ro=[yes]"]
    );
    for r in lead_seen.lock().expect("lock").iter() {
        assert_eq!(r.sandbox_prefix, req.sandbox_prefix);
    }
}

#[test]
fn the_shipped_instance_prompts_render_for_every_turn() {
    let fx = fixture();
    let instance = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
    let prompts = DuetPrompts {
        plan: Some("prompts/duet-lead-plan.md".into()),
        review: Some("prompts/duet-lead-review.md".into()),
        retry: Some("prompts/duet-lead-retry.md".into()),
        final_report: Some("prompts/duet-lead-final.md".into()),
        worker: Some("agents/duet-worker.md".into()),
    };
    let (lead, worker) = two_packet_steps();
    let mut built = build(lead, worker, DuetLimits::default(), false);
    built.runner.templates = Some(DuetTemplates { dir: instance, files: prompts });
    let lead_prefix = vec!["bwrap".to_string(), "--".to_string()];

    let res = built
        .runner
        .run(&with_duet(request(&fx, "Add a.txt and b.txt."), Some(lead_prefix)), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 }, "a shipped prompt failed to render");

    let plan = prompts_of(&fx.run, "lead-plan");
    assert!(plan[0].contains("Read-only role: do not edit"), "{}", plan[0]);
    assert!(plan[0].contains("<brief>\nAdd a.txt and b.txt.\n</brief>"), "{}", plan[0]);
    assert!(plan[0].contains("Give at most 6 packets now."), "{}", plan[0]);
    let workers = prompts_of(&fx.run, "worker");
    assert!(workers[0].contains("You are the worker of a two-model team."), "{}", workers[0]);
    assert!(workers[0].contains("\"id\": \"P1\""), "{}", workers[0]);
    assert!(workers[0].contains(&fx.repo.display().to_string()), "{}", workers[0]);
    assert!(workers[0].contains("hard stop at 60 model requests"), "{}", workers[0]);
    let reviews = prompts_of(&fx.run, "lead-review");
    assert!(reviews[0].contains("Packet P1 came back from the worker."), "{}", reviews[0]);
    assert!(reviews[0].contains("Remaining planned packets: P2"), "{}", reviews[0]);
    let finals = prompts_of(&fx.run, "lead-final");
    assert!(finals[0].contains("The work has stopped: the lead judged the task done."), "{}", finals[0]);
}

// ---------- PY duet/test_duet.py: fresh lead digest and lead testing rules ----------

#[test]
fn test_fresh_lead_gets_the_digest() {
    // Every lead call is a fresh session (PY: RESUMABLE empty), so each one carries the digest.
    let fx = fixture();
    let instance = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
    let prompts = DuetPrompts {
        plan: Some("prompts/duet-lead-plan.md".into()),
        review: Some("prompts/duet-lead-review.md".into()),
        retry: Some("prompts/duet-lead-retry.md".into()),
        final_report: Some("prompts/duet-lead-final.md".into()),
        worker: Some("agents/duet-worker.md".into()),
    };
    let (lead, worker) = two_packet_steps();
    let mut built = build(lead, worker, DuetLimits::default(), false);
    built.runner.lead_resumable = false;
    built.runner.templates = Some(DuetTemplates { dir: instance, files: prompts });
    let res = built
        .runner
        .run(&with_duet(request(&fx, "THE-BRIEF"), None), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });

    let reviews = prompts_of(&fx.run, "lead-review");
    assert!(reviews[0].contains("THE-BRIEF"), "{}", reviews[0]);
    assert!(reviews[0].contains("two files"), "{}", reviews[0]);
    assert!(reviews[0].contains("fresh session"), "{}", reviews[0]);
}

#[test]
fn test_lead_prompts_carry_testing_rules() {
    // 2026-11-16 review: tests that pass with the change reversed were sent back by Luna.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene/prompts");
    for file in ["duet-lead-plan.md", "duet-lead-review.md"] {
        let text = fs::read_to_string(dir.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert!(text.contains("reversed"), "{file} lacks the reversed-change testing rule");
    }
}

/// The shipped `duet-lead-review.md` for the two-packet run. A plan reply with `plan_session` set makes
/// the lead resumable (its later review turns continue that session); None keeps every review fresh.
fn shipped_review_prompts(plan_session: Option<&str>) -> Vec<String> {
    let fx = fixture();
    let instance = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
    let prompts = DuetPrompts {
        plan: Some("prompts/duet-lead-plan.md".into()),
        review: Some("prompts/duet-lead-review.md".into()),
        retry: Some("prompts/duet-lead-retry.md".into()),
        final_report: Some("prompts/duet-lead-final.md".into()),
        worker: Some("agents/duet-worker.md".into()),
    };
    let lead = vec![
        step(PLAN_FENCED, 100, 20, plan_session),
        step(REVIEW_NEXT, 10, 2, None),
        step(REVIEW_DONE, 10, 2, None),
        step("# Final\n\nBoth files were added.", 30, 5, None),
    ];
    let (_, worker) = two_packet_steps();
    let mut built = build(lead, worker, DuetLimits::default(), false);
    built.runner.templates = Some(DuetTemplates { dir: instance, files: prompts });
    let res = built
        .runner
        .run(&with_duet(request(&fx, "Add a.txt and b.txt."), None), &CancelToken::default())
        .expect("the duet returns a result");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 }, "a shipped prompt failed to render");
    prompts_of(&fx.run, "lead-review")
}

#[test]
fn a_fresh_lead_review_shows_the_packet_history_and_a_resumed_one_does_not() {
    // D-70 (PY lead-context HISTORY, given to a fresh lead only). REVIEW_NEXT's notes, "a.txt is in
    // place", reach the history once packet P1 is reviewed; the diff never carries that text.
    let fresh = shipped_review_prompts(None);
    assert_eq!(fresh.len(), 2);
    assert!(fresh[0].contains("<brief>\nAdd a.txt and b.txt.\n</brief>"), "fresh lead gets the brief: {}", fresh[0]);
    // The history is the PY lead-context digest block (D-69; one block only, D-70 merged into it).
    assert!(fresh[0].contains("Packet history:\n(none)\n"), "{}", fresh[0]);
    assert!(fresh[1].contains("Packet history:\npacket P1: "), "{}", fresh[1]);
    assert!(fresh[1].contains("a.txt is in place"), "the packet's notes are in the history: {}", fresh[1]);
    assert!(fresh[1].contains("<brief>"), "fresh lead gets the brief: {}", fresh[1]);

    let resumed = shipped_review_prompts(Some("lead-s1"));
    assert_eq!(resumed.len(), 2);
    for (i, prompt) in resumed.iter().enumerate() {
        assert!(!prompt.contains("<brief>"), "resumed lead gets no brief (review {i}): {prompt}");
        assert!(!prompt.contains("Packet history:"), "resumed lead gets no history (review {i}): {prompt}");
        assert!(!prompt.contains("a.txt is in place"), "resumed lead gets no history (review {i}): {prompt}");
        assert!(prompt.contains("Packet P"), "the review itself is still rendered (review {i})");
    }
}

// Live 2026-11-18 (lane duet-deepseek-deepseek, Q050-492): the diagnostic job hands a duet lane's
// runner a read-only request with no duet context (`diagnose.rs` builds `duet: None`). With the
// shipped templates the lead-plan turn refused it: "duet prompt prompts/duet-lead-plan.md: the
// caller gave the duet no unit context to render it against". A read-only request is one session:
// the lead answers it alone with the caller's prompt, and no template is rendered.
#[test]
fn a_diagnostic_on_a_templated_duet_runs_the_lead_alone() {
    let fx = fixture();
    let instance = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
    let prompts = DuetPrompts {
        plan: Some("prompts/duet-lead-plan.md".into()),
        review: Some("prompts/duet-lead-review.md".into()),
        retry: Some("prompts/duet-lead-retry.md".into()),
        final_report: Some("prompts/duet-lead-final.md".into()),
        worker: Some("agents/duet-worker.md".into()),
    };
    let mut built = build(vec![step("diagnosis: the test is flaky", 10, 5, None)], Vec::new(), DuetLimits::default(), false);
    built.runner.templates = Some(DuetTemplates { dir: instance, files: prompts });
    let mut req = request(&fx, "Diagnose why Q-TEST keeps failing.");
    req.write = false;
    req.purpose = "diagnostic".to_string();
    assert!(req.duet.is_none(), "the diagnostic job gives no duet context");

    let res = built.runner.run(&req, &CancelToken::default()).expect("a diagnostic is not a driver error");
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    let lead = built.lead.calls();
    assert_eq!(lead.len(), 1, "{lead:?}");
    assert_eq!(lead[0].purpose, "diagnostic");
    assert_eq!(lead[0].model, "lead-model");
    assert!(built.worker.calls().is_empty(), "no worker turn for a diagnostic");
}

/// Regression (live driver error "the caller gave the duet no unit context to render it
/// against"): a review with the small-fix path on is a WRITE request, and a duet lane ran it as a
/// lead-and-worker exchange it has no context for. A review is one reviewer: the lead answers it
/// alone, with the review prompt, and may make its small fix itself; the worker is not called.
#[test]
fn a_writable_review_on_a_duet_lane_is_answered_by_the_lead_alone() {
    let fx = fixture();
    let answer = "Reviewed.\n```json\n{\"verdict\": \"ACCEPT\", \"summary\": \"ok\"}\n```\n";
    let built = build(vec![step(answer, 10, 5, Some("lead-1"))], Vec::new(), DuetLimits::default(), false);
    let mut req = request(&fx, "review this range");
    req.role = LaneRole::Review;
    req.purpose = "review".to_string();
    assert!(req.write && req.duet.is_none());
    let result = built.runner.run(&req, &CancelToken::default()).expect("the review runs");
    assert!(matches!(result.outcome, Outcome::Completed { rc: 0 }), "{:?}", result.outcome);
    assert_eq!(result.text, answer);
    let lead_calls = built.lead.calls();
    assert_eq!(lead_calls.len(), 1);
    assert_eq!(lead_calls[0].model, "lead-model");
    assert_eq!(lead_calls[0].purpose, "review");
    assert!(built.worker.calls().is_empty(), "no worker turn for a review");
}

/// D-110: a worker that hits a limit names its own model in the outcome (so the settle step rests the
/// worker's model, not the lead's or the account), and the retry reuses the lead's plan instead of
/// paying for it again. The kept plan is dropped once the run gets past the limit.
#[test]
fn a_worker_limit_names_the_worker_model_and_the_retry_reuses_the_plan() {
    let fx = fixture();
    let built = build(
        vec![
            step(PLAN_FENCED, 100, 20, Some("lead-s1")),
            step(REVIEW_DONE, 10, 2, None),
            step("# Final\n\nDone.", 30, 5, None),
        ],
        vec![
            FakeStep { outcome: Some("limit".to_string()), ..FakeStep::default() },
            commit("a.txt", "a\n", "packet P1", "STATUS: done"),
        ],
        DuetLimits::default(),
        false,
    );

    let first = run(&built, &fx, "Add a.txt and b.txt.");
    let Outcome::Limit { reason, .. } = &first.outcome else { panic!("{:?}", first.outcome) };
    assert_eq!(kads_adapters::model_tag(reason).map(|(m, _)| m), Some("worker-model"), "{reason}");
    assert!(fx.run.join("duet/plan-cache.json").exists(), "the plan is kept for the retry");

    // The retry: the lead is not asked for a plan again (its next scripted reply is the review).
    let second = run(&built, &fx, "Add a.txt and b.txt.");
    assert_eq!(second.outcome, Outcome::Completed { rc: 0 }, "{}", second.text);
    let lines = call_lines(&fx.run);
    assert!(lines.iter().any(|l| l["role"] == "lead-plan" && l["outcome"] == "reused"), "{lines:?}");
    assert_eq!(lines.iter().filter(|l| l["role"] == "lead-plan" && l["outcome"] == "completed").count(), 1, "{lines:?}");
    assert!(!fx.run.join("duet/plan-cache.json").exists(), "dropped after the run got past the limit");
}
