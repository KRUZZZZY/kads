//! The duet (area 06 section 1): a lead model plans and reviews with read-only calls while a
//! worker model edits, builds, tests and commits, one fresh session per packet. "Opus guides,
//! Haiku does the rest."
//!
//! Layout under the run directory: `duet/NN-<role>[-retry]/` holds `prompt.md` and the child's
//! own run files; `duet/calls.jsonl` has one line per call; `duet/summary.json` is written on
//! every exit path. A report's text goes to `out.md` in the run directory.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use kads_adapters::{
    AdapterError, CancelToken, Caps, Outcome, SessionRequest, SessionResult, StopReason, Usage,
};
use kads_core::config::agents::DuetPrompts;
use kads_core::config::pairings::{DuetLimits, LeanTools};
use kads_core::config::{ConfigSet, Profile};
use kads_core::prompt::{render_in, PromptContext};
use serde_json::{json, Map, Value};

use crate::checks::git;
use crate::run::SessionRunner;

/// Adapters whose sessions can be resumed between calls (area 06: `RESUMABLE`).
const RESUMABLE_ADAPTERS: [&str; 2] = ["claude", "opencode"];
/// Pause before the one retry of a transient failure (area 06: 60 s).
const TRANSIENT_RETRY_DELAY: Duration = Duration::from_secs(60);
const ANSWER_NOW: &str = "Answer now with the JSON object only.";

const PLAN_TEMPLATE: &str = r#"You are the LEAD in a lead/worker pair. You plan and review. Do not edit files, build, test or commit: a worker model does that, one packet at a time, each packet in a fresh session that sees only its own packet. Read whatever code you need (read-only) before planning.

TASK BRIEF:
<<brief>>

Reply with ONE JSON object and nothing after it:

{"verdict": "plan" | "blocked", "summary": "<one or two sentences>", "packets": [{"id": "P1", "goal": "<one line>", "instructions": "<what to do, precisely>", "files": ["<paths>"], "commands": ["<build or test commands>"], "done_when": "<an observable condition>"}], "blocked_reason": "<why, only when blocked>"}

At most <<max>> packets, in the order they should run. Each packet must stand alone. Use "blocked" only when the task cannot be done in this repository as briefed."#;

const WORKER_TEMPLATE: &str = r#"You are the WORKER in a lead/worker pair. Carry out exactly this packet in the repository in the current directory, then stop. The lead reviews the result afterwards. Do not start other work.

PACKET:
<<packet>>

Rules:
- Make the change the packet describes, build and run the checks it names, and fix what your change breaks.
- When done_when holds, commit with a clear message. If the packet cannot be finished, commit only sound work and say so.
- Do not push. Do not rewrite history.

End your reply with exactly this block, with these labels, at most 40 lines:

STATUS: done|partial|blocked
CHANGED: <files>
COMMITS: <short hashes and subjects, or none>
CHECKS: <commands run and their results>
ERRORS: <errors seen, or none>
NOTES: <anything the lead should know>"#;

const REVIEW_TEMPLATE: &str = r#"You are the LEAD reviewing one packet the worker has just run. Read-only: do not edit, build or commit.

PACKET:
<<packet>>

WORKER SESSION: <<worker_status>>

WORKER HANDOFF (its final block, clipped):
<<handoff>>

COMMITS MADE:
<<commits>>

DIFF STAT:
<<stat>>

UNCOMMITTED CHANGES LEFT IN THE TREE:
<<dirty>>

DIFF (clipped):
<<diff>>

PACKETS STILL QUEUED: <<queued>>

Reply with ONE JSON object and nothing after it:

{"verdict": "next" | "done" | "blocked", "notes": "<at most two sentences>", "packets": [<new packets, same shape as the plan's>], "keep_queue": true | false}

"next": run the new packets first, then the queued ones (unless keep_queue is false). "done": the whole task is complete. "blocked": it cannot proceed; say why in notes."#;

const FINAL_TEMPLATE: &str = r#"You are the LEAD. Write the final report for this duet run from the evidence below. Read-only: do not edit, build or commit. Plain markdown, no preamble. Cover what was asked, what changed (the commits), what was verified and how, what is still open, and anything that went wrong.

TASK BRIEF:
<<brief>>

HOW THE RUN ENDED: <<reason>>

PLAN SUMMARY: <<plan>>

LEAD NOTES ON EACH PACKET:
<<notes>>

COMMITS:
<<commits>>"#;

/// The prompt files a duet renders in place of its built-in templates (D-61), with the directory the
/// files and their `{% include %}`s resolve against (the config directory).
#[derive(Debug, Clone)]
pub struct DuetTemplates {
    pub dir: PathBuf,
    pub files: DuetPrompts,
}

/// One turn of the duet, for the template that may replace its built-in text.
#[derive(Clone, Copy, Debug)]
enum Phase {
    Plan,
    Review,
    Retry,
    Final,
    Worker,
}

fn template_path(files: &DuetPrompts, phase: Phase) -> Option<&str> {
    match phase {
        Phase::Plan => files.plan.as_deref(),
        Phase::Review => files.review.as_deref(),
        Phase::Retry => files.retry.as_deref(),
        Phase::Final => files.final_report.as_deref(),
        Phase::Worker => files.worker.as_deref(),
    }
}

/// The lead's own sandbox prefix, when the caller gave one (D-61).
fn lead_prefix(req: &SessionRequest) -> Option<&[String]> {
    req.duet.as_ref().and_then(|d| d.lead_sandbox_prefix.as_deref())
}

/// A duet: a lead and a worker, each a runner already bound to its profile by the caller.
pub struct DuetRunner {
    pub label: String,
    pub lead: Box<dyn SessionRunner>,
    pub worker: Box<dyn SessionRunner>,
    pub lead_model: String,
    pub worker_model: String,
    pub limits: DuetLimits,
    pub tools: LeanTools,
    /// Whether the lead's session can be resumed between calls (claude and opencode).
    pub lead_resumable: bool,
    /// Wait before the one retry of a transient failure.
    pub transient_retry_delay: Duration,
    /// The prompt files that replace the built-in text of some turns (D-61). `None` keeps every turn's
    /// built-in text.
    pub templates: Option<DuetTemplates>,
}

/// Builds a duet from `pairings.toml`. `make` turns each profile into a runner (the supervisor
/// decides the adapter, account and any effort or context cap from the profile).
pub fn duet_from_config(
    cfg: &ConfigSet,
    pairing: &str,
    make: &dyn Fn(&Profile) -> Result<Box<dyn SessionRunner>>,
) -> Result<DuetRunner> {
    let pair = cfg
        .pairing(pairing)
        .ok_or_else(|| anyhow!("no pairing '{pairing}' in pairings.toml"))?;
    let lead_profile = cfg.profile(&pair.lead).ok_or_else(|| {
        anyhow!(
            "pairing '{pairing}': no profile '{}' for the lead",
            pair.lead
        )
    })?;
    let worker_profile = cfg.profile(&pair.worker).ok_or_else(|| {
        anyhow!(
            "pairing '{pairing}': no profile '{}' for the worker",
            pair.worker
        )
    })?;
    let lead = make(lead_profile).with_context(|| format!("lead profile '{}'", pair.lead))?;
    let worker =
        make(worker_profile).with_context(|| format!("worker profile '{}'", pair.worker))?;
    let mut limits = cfg.pairings.limits.clone();
    if let Some(n) = pair.max_cycles {
        limits.max_cycles = n;
    }
    let lead_resumable = RESUMABLE_ADAPTERS.contains(&lead.name().as_str());
    Ok(DuetRunner {
        label: pairing.to_string(),
        lead,
        worker,
        lead_model: lead_profile.model.clone(),
        worker_model: worker_profile.model.clone(),
        limits,
        tools: cfg.pairings.lean_tools.clone(),
        lead_resumable,
        transient_retry_delay: TRANSIENT_RETRY_DELAY,
        templates: None,
    })
}

impl SessionRunner for DuetRunner {
    fn run(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<SessionResult, AdapterError> {
        // A read-only request (a diagnostic) is one session that plans and writes nothing, so there is
        // no lead-and-worker exchange to run: the lead answers it alone, with the caller's own prompt.
        // A review is one reviewer too, even when the small-fix path makes it writable: the lead
        // answers it and makes any small fix itself (the review never carries duet unit context).
        if !req.write || req.role == kads_core::model::LaneRole::Review {
            let mut solo = req.clone();
            solo.model.clone_from(&self.lead_model);
            solo.duet = None;
            return self.lead.run(&solo, cancel);
        }
        self.execute(req, cancel)
    }

    fn name(&self) -> String {
        format!("duet:{}", self.label)
    }
}

/// Why a call chain stopped: a non-report outcome to return, or an infrastructure failure.
enum Halt {
    Stop(Outcome),
    Fail(AdapterError),
}

impl From<anyhow::Error> for Halt {
    fn from(e: anyhow::Error) -> Self {
        Halt::Fail(AdapterError::Other(format!("{e:#}")))
    }
}

impl From<std::io::Error> for Halt {
    fn from(e: std::io::Error) -> Self {
        Halt::Fail(AdapterError::Other(e.to_string()))
    }
}

impl From<AdapterError> for Halt {
    fn from(e: AdapterError) -> Self {
        Halt::Fail(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Lead,
    Worker,
}

#[derive(Clone)]
struct CallSpec<'a> {
    side: Side,
    /// `lead-plan`, `worker`, `lead-review` or `lead-final`.
    kind: &'a str,
    prompt: &'a str,
    resume: Option<String>,
    /// A JSON or transient retry: the directory gets a `-retry` suffix.
    retry: bool,
}

/// One lead call that must answer with a verdict.
struct LeadAsk<'a> {
    kind: &'a str,
    prompt: &'a str,
    resume: Option<String>,
    verdicts: &'a [&'a str],
}

#[derive(Default)]
struct Totals {
    calls: u64,
    requests: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    cost: f64,
}

impl Totals {
    fn add(&mut self, u: &Usage) {
        self.calls += 1;
        self.requests += u64::from(u.requests);
        self.input += u.input;
        self.output += u.output;
        self.cache_read += u.cache_read;
        self.cache_write += u.cache_write;
        self.cost += u.cost_usd;
    }

    fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    fn json(&self) -> Value {
        json!({
            "calls": self.calls,
            "requests": self.requests,
            "input": self.input,
            "output": self.output,
            "cost": round(self.cost, 4),
        })
    }
}

/// Mutable state of one duet run.
struct State {
    duet_dir: PathBuf,
    /// Calls made so far, retries included. Names the call directories.
    n: u32,
    /// Worker packets run so far.
    cycles: u32,
    /// The lead's most recent session id (starts as the id the run was resumed with).
    lead_session: Option<String>,
    lead: Totals,
    worker: Totals,
    peak_ctx: u64,
    commit_lines: Vec<String>,
    plan_summary: String,
    notes: Vec<String>,
    reason: String,
}

impl State {
    fn new(duet_dir: PathBuf, lead_session: Option<String>) -> Self {
        State {
            duet_dir,
            n: 0,
            cycles: 0,
            lead_session,
            lead: Totals::default(),
            worker: Totals::default(),
            peak_ctx: 0,
            commit_lines: Vec::new(),
            plan_summary: String::new(),
            notes: Vec::new(),
            reason: String::new(),
        }
    }

    fn usage(&self) -> Usage {
        Usage {
            requests: u32::try_from(self.lead.requests + self.worker.requests).unwrap_or(u32::MAX),
            input: self.lead.input + self.worker.input,
            output: self.lead.output + self.worker.output,
            cache_read: self.lead.cache_read + self.worker.cache_read,
            cache_write: self.lead.cache_write + self.worker.cache_write,
            peak_ctx: self.peak_ctx,
            cost_usd: self.lead.cost + self.worker.cost,
        }
    }
}

/// What a worker packet left behind, for the lead's review.
struct Work {
    label: &'static str,
    worker_status: String,
    /// The cap that stopped the worker, when one did.
    stopped: Option<String>,
    before: String,
    after: String,
    handoff: String,
    commits: Vec<String>,
}

impl DuetRunner {
    fn execute(
        &self,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<SessionResult, AdapterError> {
        let started = Utc::now();
        let clock = Instant::now();
        let made = req.run_dir.join("duet");
        fs::create_dir_all(&made).map_err(|e| io_error(&made, &e))?;
        let duet_dir = fs::canonicalize(&made).map_err(|e| io_error(&made, &e))?;
        let mut st = State::new(duet_dir.clone(), req.resume.clone());

        let driven = self.drive(&mut st, req, cancel);
        let minutes = clock.elapsed().as_secs_f64() / 60.0;
        let (outcome, text, reason, failure) = match driven {
            Ok(text) => (Outcome::Completed { rc: 0 }, text, st.reason.clone(), None),
            Err(Halt::Stop(outcome)) => {
                let reason = stop_reason(&outcome);
                (outcome, String::new(), reason, None)
            }
            Err(Halt::Fail(e)) => {
                let reason = e.to_string();
                (
                    Outcome::DriverError {
                        reason: reason.clone(),
                    },
                    String::new(),
                    reason,
                    Some(e),
                )
            }
        };
        let retryable = matches!(outcome, Outcome::Limit { .. } | Outcome::Transient { .. } | Outcome::Refused { .. });
        if !retryable || !st.commit_lines.is_empty() {
            PlanCache::remove(&duet_dir);
        }
        let completed = matches!(outcome, Outcome::Completed { .. });
        // A stop after committed work still leaves a report, so the work is not lost.
        let keep = completed || !st.commit_lines.is_empty();
        let text = if completed {
            text
        } else if keep {
            partial_report(&st, &reason)
        } else {
            String::new()
        };
        let label = match &outcome {
            Outcome::Completed { .. } => "report",
            Outcome::Limit { .. } => "usage-limit",
            _ => "error",
        };
        let summary = self.summary(&st, label, &reason, Local::now(), minutes);
        let summary_written = fs::write(
            duet_dir.join("summary.json"),
            serde_json::to_string_pretty(&summary).unwrap_or_default(),
        );
        let report_written = if keep {
            fs::write(req.run_dir.join("out.md"), &text)
        } else {
            Ok(())
        };
        if let Some(e) = failure {
            return Err(e);
        }
        summary_written
            .and(report_written)
            .map_err(|e| io_error(&duet_dir, &e))?;
        Ok(SessionResult {
            outcome,
            usage: st.usage(),
            session_id: st.lead_session.clone(),
            text,
            log_path: duet_dir.join("calls.jsonl"),
            started,
            finished: Utc::now(),
            account_proof: None,
        })
    }

    /// The plan, the packet loop, and the final report. `Ok` is the report text.
    fn drive(
        &self,
        st: &mut State,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<String, Halt> {
        let max_packets = self.limits.max_packets_per_plan as usize;
        let max_cycles = self.limits.max_cycles;
        let max_text = max_packets.to_string();
        let plan_builtin = fill(
            PLAN_TEMPLATE,
            &[("brief", req.prompt.as_str()), ("max", max_text.as_str())],
        );
        let plan_duet = self.duet_object(req, Side::Lead, req.resume.is_some(), vec![("max", max_text.clone())]);
        let plan_prompt = self.prompt_text(req, Phase::Plan, plan_builtin, plan_duet)?;
        // D-110: a run that stopped on a limit before any commit left its plan; the retry reuses it
        // (same brief, same HEAD, under a day old) instead of paying for the lead's plan again.
        let head = head_of(&req.cwd)?;
        let plan = match PlanCache::load(&st.duet_dir, &plan_prompt, &head, Utc::now()) {
            Some(cached) => {
                if cached.lead_session.is_some() {
                    st.lead_session = cached.lead_session.clone();
                }
                append_line(
                    &st.duet_dir.join("calls.jsonl"),
                    &json!({"n": st.n, "role": "lead-plan", "outcome": "reused", "planned_at": cached.at, "session": cached.lead_session}),
                )?;
                cached.plan
            }
            None => {
                let plan = self.lead_json(
                    st,
                    req,
                    cancel,
                    LeadAsk {
                        kind: "lead-plan",
                        prompt: &plan_prompt,
                        resume: req.resume.clone(),
                        verdicts: &["plan", "blocked"],
                    },
                )?;
                PlanCache { prompt: plan_prompt.clone(), head, plan: plan.clone(), lead_session: st.lead_session.clone(), at: Utc::now() }
                    .save(&st.duet_dir);
                plan
            }
        };
        st.plan_summary = text_of(&plan, "summary");
        if text_of(&plan, "verdict") == "blocked" {
            st.reason = format!(
                "the lead's plan is blocked: {}",
                text_of(&plan, "blocked_reason")
            );
            return self.finish(st, req, cancel);
        }

        let mut queue: VecDeque<Value> = packets_of(&plan, max_packets).into();
        loop {
            if queue.is_empty() {
                st.reason = "the packet queue ran out".to_string();
                break;
            }
            if st.cycles >= max_cycles {
                st.reason = format!(
                    "cycle limit ({max_cycles}) reached with {} packet(s) still queued",
                    queue.len()
                );
                break;
            }
            let Some(packet) = queue.pop_front() else {
                break;
            };
            st.cycles += 1;
            let work = self.worker_step(st, req, cancel, &packet)?;
            let review = self.review(st, req, cancel, &packet, &work, &queue)?;
            let notes = text_of(&review, "notes");
            st.notes.push(format!(
                "packet {}: {} - {}",
                packet_id(&packet),
                work.label,
                notes
            ));
            match text_of(&review, "verdict").as_str() {
                "next" => {
                    if review.get("keep_queue").and_then(Value::as_bool) == Some(false) {
                        queue.clear();
                    }
                    for p in packets_of(&review, max_packets).into_iter().rev() {
                        queue.push_front(p);
                    }
                }
                "done" => {
                    st.reason = "the lead judged the task done".to_string();
                    break;
                }
                // The reply was validated to be next, done or blocked.
                _ => {
                    st.reason = format!("the lead found it blocked: {notes}");
                    break;
                }
            }
        }
        self.finish(st, req, cancel)
    }

    fn worker_step(
        &self,
        st: &mut State,
        req: &SessionRequest,
        cancel: &CancelToken,
        packet: &Value,
    ) -> Result<Work, Halt> {
        let before = head_of(&req.cwd)?;
        let packet_text = pretty(packet);
        let builtin = fill(WORKER_TEMPLATE, &[("packet", packet_text.as_str())]);
        let duet = self.duet_object(
            req,
            Side::Worker,
            false,
            vec![
                ("packet", packet_text.clone()),
                ("worktree", req.cwd.display().to_string()),
            ],
        );
        let prompt = self.prompt_text(req, Phase::Worker, builtin, duet)?;
        let spec = CallSpec {
            side: Side::Worker,
            kind: "worker",
            prompt: &prompt,
            resume: None,
            retry: false,
        };
        let ran = self.call(st, cancel, req, &spec)?;
        let after = head_of(&req.cwd)?;
        let range = format!("{before}..{after}");
        let commits: Vec<String> = git(&req.cwd, &["log", "--oneline", &range])?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
        st.commit_lines.extend(commits.iter().cloned());
        accept(&ran.outcome)?;
        // Anything left after `accept` is a session stopped by a cap: its work counts as partial.
        let capped = matches!(ran.outcome, Outcome::Killed { .. });
        let stopped = capped.then(|| outcome_detail(&ran.outcome));
        Ok(Work {
            label: if capped { "partial" } else { "completed" },
            worker_status: match &stopped {
                Some(detail) => format!("stopped by a cap ({detail}); treat the packet as partial"),
                None => "ran to the end of its session".to_string(),
            },
            stopped,
            before,
            after,
            handoff: clip(&ran.text, self.limits.handoff_chars as usize),
            commits,
        })
    }

    fn review(
        &self,
        st: &mut State,
        req: &SessionRequest,
        cancel: &CancelToken,
        packet: &Value,
        work: &Work,
        queue: &VecDeque<Value>,
    ) -> Result<Value, Halt> {
        let range = format!("{}..{}", work.before, work.after);
        let stat = git(&req.cwd, &["diff", "--stat", &range])?;
        let diff = clip(
            &git(&req.cwd, &["diff", &range])?,
            self.limits.review_diff_chars as usize,
        );
        let dirty = git(&req.cwd, &["status", "--porcelain"])?;
        let packet_text = pretty(packet);
        let commits = work.commits.join("\n");
        let queued: Vec<String> = queue.iter().map(packet_id).collect();
        let queued_text = or_none(&queued.join(", "));
        let builtin = fill(
            REVIEW_TEMPLATE,
            &[
                ("packet", packet_text.as_str()),
                ("worker_status", work.worker_status.as_str()),
                ("handoff", or_none(&work.handoff).as_str()),
                ("commits", or_none(&commits).as_str()),
                ("stat", or_none(&stat).as_str()),
                ("dirty", or_none(&dirty).as_str()),
                ("diff", or_none(&diff).as_str()),
                ("queued", queued_text.as_str()),
            ],
        );
        let resume = self.lead_resume(st);
        let mut values = vec![
            ("packet", packet_text.clone()),
            ("packet_id", packet_id(packet)),
            ("worker_status", work.worker_status.clone()),
            ("handoff", or_none(&work.handoff)),
            ("commits", or_none(&commits)),
            ("diff_stat", or_none(&stat)),
            ("dirty", or_none(&dirty)),
            ("diff", or_none(&diff)),
            ("queue", queued_text.clone()),
        ];
        if let Some(detail) = &work.stopped {
            values.push(("worker_stopped", detail.clone()));
        }
        if resume.is_none() {
            // PY duet lead-context: a fresh lead session starts from a digest, the plan summary and the
            // packet history (the brief is already in the shipped review template for a fresh lead).
            values.push(("plan", or_none(&st.plan_summary)));
            values.push(("digest", or_none(&st.notes.join("\n"))));
        }
        let mut duet = self.duet_object(req, Side::Lead, resume.is_some(), values);
        // The packet history before this packet (its own line is added after the review). A resumed
        // lead already has it, so the template shows it only when `duet.lead_resumed` is not set (D-70).
        duet.insert("history".to_string(), json!(st.notes));
        let prompt = self.prompt_text(req, Phase::Review, builtin, duet)?;
        let ask = LeadAsk {
            kind: "lead-review",
            prompt: &prompt,
            resume,
            verdicts: &["next", "done", "blocked"],
        };
        self.lead_json(st, req, cancel, ask)
    }

    fn finish(
        &self,
        st: &mut State,
        req: &SessionRequest,
        cancel: &CancelToken,
    ) -> Result<String, Halt> {
        let notes = st.notes.join("\n");
        let commits = st.commit_lines.join("\n");
        let builtin = fill(
            FINAL_TEMPLATE,
            &[
                ("brief", req.prompt.as_str()),
                ("reason", st.reason.as_str()),
                ("plan", or_none(&st.plan_summary).as_str()),
                ("notes", or_none(&notes).as_str()),
                ("commits", or_none(&commits).as_str()),
            ],
        );
        let resume = self.lead_resume(st);
        // The working tree is read only for a template: the built-in report does not show it.
        let status = match self.templates {
            Some(_) => git(&req.cwd, &["status", "--short"]).unwrap_or_default(),
            None => String::new(),
        };
        let mut duet = self.duet_object(
            req,
            Side::Lead,
            resume.is_some(),
            vec![
                ("reason", st.reason.clone()),
                ("plan", or_none(&st.plan_summary)),
                ("notes", or_none(&notes)),
                ("commits", or_none(&commits)),
                ("git_log", or_none(&commits)),
                ("git_status", or_none(&status)),
            ],
        );
        duet.insert("history".to_string(), json!(st.notes));
        let prompt = self.prompt_text(req, Phase::Final, builtin, duet)?;
        let spec = CallSpec {
            side: Side::Lead,
            kind: "lead-final",
            prompt: &prompt,
            resume,
            retry: false,
        };
        let ran = self.call(st, cancel, req, &spec)?;
        accept(&ran.outcome)?;
        Ok(ran.text)
    }

    /// A lead call whose reply must be a JSON object with one of the ask's verdicts. Retried
    /// `json_retries` times; a reply that is still bad is a driver error.
    fn lead_json(
        &self,
        st: &mut State,
        req: &SessionRequest,
        cancel: &CancelToken,
        ask: LeadAsk,
    ) -> Result<Value, Halt> {
        let first = CallSpec {
            side: Side::Lead,
            kind: ask.kind,
            prompt: ask.prompt,
            resume: ask.resume,
            retry: false,
        };
        let mut ran = self.call(st, cancel, req, &first)?;
        for _ in 0..self.limits.json_retries {
            accept(&ran.outcome)?;
            if let Some(v) = verdict_reply(&ran.text, ask.verdicts) {
                return Ok(v);
            }
            let resume = self.lead_resume(st);
            let resumed = resume.is_some();
            let mut duet = self.duet_object(req, Side::Lead, resumed, Vec::new());
            if matches!(ran.outcome, Outcome::Killed { .. }) {
                duet.insert("lead_stopped".to_string(), json!(true));
            }
            let answer = self.prompt_text(req, Phase::Retry, ANSWER_NOW.to_string(), duet)?;
            let retry_prompt = if resumed {
                answer
            } else {
                format!("{}\n\n{answer}", ask.prompt)
            };
            let retry = CallSpec {
                side: Side::Lead,
                kind: ask.kind,
                prompt: &retry_prompt,
                resume,
                retry: true,
            };
            ran = self.call(st, cancel, req, &retry)?;
        }
        accept(&ran.outcome)?;
        verdict_reply(&ran.text, ask.verdicts).ok_or_else(|| {
            Halt::Stop(Outcome::DriverError {
                reason: "lead reply not JSON".to_string(),
            })
        })
    }

    /// The text of one turn. A turn whose phase names a file in the duet's templates (D-61) is that
    /// file, rendered against the unit's context with `duet` as the `duet` object and the duet's limits
    /// as `vars`. Any other turn keeps its built-in text, `builtin`.
    fn prompt_text(
        &self,
        req: &SessionRequest,
        phase: Phase,
        builtin: String,
        duet: Map<String, Value>,
    ) -> Result<String, Halt> {
        let Some(templates) = &self.templates else {
            return Ok(builtin);
        };
        let Some(path) = template_path(&templates.files, phase) else {
            return Ok(builtin);
        };
        let Some(input) = &req.duet else {
            return Err(Halt::Fail(AdapterError::Other(format!(
                "duet prompt {path}: the caller gave the duet no unit context to render it against"
            ))));
        };
        let file = templates.dir.join(path);
        let text = fs::read_to_string(&file).map_err(|e| Halt::Fail(io_error(&file, &e)))?;
        let mut ctx: PromptContext = (*input.prompt_context).clone();
        ctx.duet = Value::Object(duet);
        if let Value::Object(vars) = &mut ctx.vars {
            vars.insert("max_packets_per_plan".to_string(), json!(self.limits.max_packets_per_plan));
            if self.limits.worker_max_requests > 0 {
                vars.insert("worker_max_requests".to_string(), json!(self.limits.worker_max_requests));
            }
        }
        let rendered = render_in(&[(path.to_string(), text)], &ctx, Some(&templates.dir))
            .map_err(|e| Halt::Fail(AdapterError::Other(e)))?;
        Ok(rendered.text)
    }

    /// The `duet` object of one turn (D-61): the run's brief, the turn's own values and the flags that
    /// say how the turn runs. A flag is present only when it holds, so a template tests it with `is
    /// defined`.
    fn duet_object(
        &self,
        req: &SessionRequest,
        side: Side,
        resumed: bool,
        values: Vec<(&str, String)>,
    ) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("brief".to_string(), json!(req.prompt));
        for (key, value) in values {
            map.insert(key.to_string(), json!(value));
        }
        if resumed {
            map.insert("lead_resumed".to_string(), json!(true));
        }
        if side == Side::Lead && self.lead_readonly(req) {
            map.insert("lead_readonly".to_string(), json!(true));
        }
        map
    }

    /// Whether the lead is read-only (D-61): its turns bind the worktree read-only, or its adapter is
    /// OpenCode, which the Python duet ran read-only by a prompt prefix.
    fn lead_readonly(&self, req: &SessionRequest) -> bool {
        lead_prefix(req).is_some() || self.lead.name() == "opencode"
    }

    fn lead_resume(&self, st: &State) -> Option<String> {
        if self.lead_resumable {
            st.lead_session.clone()
        } else {
            None
        }
    }

    /// One call, with one retry after a transient failure.
    fn call(
        &self,
        st: &mut State,
        cancel: &CancelToken,
        req: &SessionRequest,
        spec: &CallSpec,
    ) -> Result<SessionResult, Halt> {
        if cancel.is_cancelled() {
            return Err(Halt::Stop(cancelled()));
        }
        let first = self.attempt(st, cancel, req, spec)?;
        if !matches!(first.outcome, Outcome::Transient { .. }) {
            return Ok(first);
        }
        pause(self.transient_retry_delay, cancel);
        if cancel.is_cancelled() {
            return Err(Halt::Stop(cancelled()));
        }
        self.attempt(
            st,
            cancel,
            req,
            &CallSpec {
                retry: true,
                ..spec.clone()
            },
        )
    }

    /// One session. A lead call is checked afterwards: if it moved HEAD or changed the tree, the
    /// change is saved and reverted, and the call's line carries a warning.
    fn attempt(
        &self,
        st: &mut State,
        cancel: &CancelToken,
        req: &SessionRequest,
        spec: &CallSpec,
    ) -> Result<SessionResult, Halt> {
        st.n += 1;
        let suffix = if spec.retry { "-retry" } else { "" };
        let made = st
            .duet_dir
            .join(format!("{:02}-{}{}", st.n, spec.kind, suffix));
        fs::create_dir_all(&made)?;
        let dir = fs::canonicalize(&made)?;
        fs::write(dir.join("prompt.md"), spec.prompt)?;

        let (runner, model, max_requests, write, tools) = match spec.side {
            Side::Lead => (
                &*self.lead,
                self.lead_model.as_str(),
                self.limits.lead_max_requests,
                false,
                &self.tools.lead,
            ),
            Side::Worker => (
                &*self.worker,
                self.worker_model.as_str(),
                self.limits.worker_max_requests,
                true,
                &self.tools.worker,
            ),
        };
        let child = SessionRequest {
            unit: req.unit.clone(),
            lane: req.lane.clone(),
            role: req.role,
            purpose: format!("duet-{}", spec.kind),
            model: model.to_string(),
            effort: None,
            prompt: spec.prompt.to_string(),
            cwd: req.cwd.clone(),
            run_dir: dir.clone(),
            write,
            resume: spec.resume.clone(),
            account: req.account.clone(),
            caps: Caps {
                max_requests: (max_requests > 0).then_some(max_requests),
                ..req.caps.clone()
            },
            env: req.env.clone(),
            command: req.command.clone(),
            tools: Some(tools.clone()),
            extra_args: req.extra_args.clone(),
            sandbox_prefix: match (spec.side, lead_prefix(req)) {
                (Side::Lead, Some(prefix)) => prefix.to_vec(),
                _ => req.sandbox_prefix.clone(),
            },
            env_allow: req.env_allow.clone(),
            duet: None,
        };

        let guard = match spec.side {
            Side::Lead => Some(Guard::begin(&req.cwd, &dir)?),
            Side::Worker => None,
        };
        let ran = runner.run(&child, cancel);
        let warning = match guard {
            Some(guard) => guard.end(&req.cwd, &dir)?,
            None => None,
        };
        let mut result = ran?;
        // D-110: a limit, transient or refusal names the side's model, so the settle step rests the
        // model that stopped (a worker's Haiku limit must not rest the lead's DeepSeek, or the account).
        result.outcome = kads_adapters::tag_model(result.outcome, model);

        let minutes = (result.finished - result.started).num_milliseconds() as f64 / 60_000.0;
        match spec.side {
            Side::Lead => {
                st.lead.add(&result.usage);
                if let Some(id) = &result.session_id {
                    st.lead_session = Some(id.clone());
                }
            }
            Side::Worker => st.worker.add(&result.usage),
        }
        st.peak_ctx = st.peak_ctx.max(result.usage.peak_ctx);
        let mut line = json!({
            "n": st.n,
            "role": spec.kind,
            "model": model,
            "outcome": outcome_name(&result.outcome),
            "minutes": round(minutes, 2),
            "usage": result.usage,
            "session": result.session_id,
            "dir": dir.display().to_string(),
        });
        if let Some(w) = warning {
            line["warning"] = json!(w);
        }
        append_line(&st.duet_dir.join("calls.jsonl"), &line)?;
        Ok(result)
    }

    fn summary(
        &self,
        st: &State,
        label: &str,
        reason: &str,
        at: DateTime<Local>,
        minutes: f64,
    ) -> Value {
        json!({
            "type": "duet_summary",
            "at": at.to_rfc3339_opts(SecondsFormat::Secs, false),
            "pairing": self.label,
            "lead": self.lead_model,
            "worker": self.worker_model,
            "outcome": label,
            "reason": reason,
            "cycles": st.cycles,
            "calls": st.n,
            "minutes": round(minutes, 1),
            "roles": { "lead": st.lead.json(), "worker": st.worker.json() },
            "output_tokens": st.lead.output + st.worker.output,
            "total_tokens": st.lead.tokens() + st.worker.tokens(),
            "api_cost": round(st.lead.cost + st.worker.cost, 4),
        })
    }
}

/// Read-only check for a lead call: the repository must look as it did before the call.
struct Guard {
    head: String,
    /// The tree relative to `head` before the call (a worker's leftovers, usually empty).
    before: String,
    index: PathBuf,
}

impl Guard {
    fn begin(cwd: &Path, dir: &Path) -> Result<Guard, Halt> {
        let index = dir.join("snapshot.index");
        let head = head_of(cwd)?;
        let before = state_patch(cwd, &head, &index)?;
        Ok(Guard {
            head,
            before,
            index,
        })
    }

    /// `Some(warning)` when the call changed the repository. The change is saved to the call
    /// directory and reverted; leftovers that were there before the call are put back.
    fn end(self, cwd: &Path, dir: &Path) -> Result<Option<String>, Halt> {
        let now = head_of(cwd)?;
        let after = state_patch(cwd, &self.head, &self.index);
        let _ = fs::remove_file(&self.index);
        let after = after?;
        if now == self.head && after == self.before {
            return Ok(None);
        }
        let patch = dir.join("lead-writes.patch");
        fs::write(&patch, &after)?;
        git(cwd, &["reset", "--hard", &self.head])?;
        git(cwd, &["clean", "-fd"])?;
        if !self.before.is_empty() {
            let pre = dir.join("pre-lead-state.patch");
            fs::write(&pre, &self.before)?;
            let pre_arg = pre.display().to_string();
            git(cwd, &["apply", &pre_arg])?;
        }
        Ok(Some(format!(
            "the lead is read-only but changed the repository (HEAD {} -> {}); the change was reverted, patch saved as {}",
            short(&self.head),
            short(&now),
            patch.display()
        )))
    }
}

fn state_patch(cwd: &Path, base: &str, index: &Path) -> Result<String> {
    git_index(cwd, index, &["read-tree", base])?;
    git_index(cwd, index, &["add", "-A"])?;
    git_index(cwd, index, &["diff", "--cached", "--binary", base])
}

/// `git` against a scratch index, so the repository's own index is never touched.
fn git_index(cwd: &Path, index: &Path, args: &[&str]) -> Result<String> {
    kads_adapters::gitsafe::guard(cwd, args).map_err(anyhow::Error::msg)?;
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_INDEX_FILE", index)
        .envs(kads_adapters::no_push_env())
        .envs(kads_adapters::gitsafe::ceiling_env(cwd))
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn head_of(cwd: &Path) -> Result<String> {
    Ok(git(cwd, &["rev-parse", "HEAD"])?.trim().to_string())
}

fn accept(outcome: &Outcome) -> Result<(), Halt> {
    match outcome {
        Outcome::Completed { .. } => Ok(()),
        // A session stopped by its own cap still produced what it did.
        Outcome::Killed {
            reason:
                StopReason::ContextCap { .. }
                | StopReason::RequestCap { .. }
                | StopReason::CostCap { .. }
                | StopReason::LoopDetected { .. },
        } => Ok(()),
        other => Err(Halt::Stop(other.clone())),
    }
}

fn cancelled() -> Outcome {
    Outcome::Killed {
        reason: StopReason::Cancelled,
    }
}

fn stop_reason(o: &Outcome) -> String {
    match o {
        Outcome::Limit { reason, .. } => format!("usage limit: {reason}"),
        Outcome::Refused { reason, .. } => format!("refused: {reason}"),
        other => outcome_detail(other),
    }
}

fn outcome_detail(o: &Outcome) -> String {
    match o {
        Outcome::Completed { rc } => format!("rc {rc}"),
        Outcome::Refused { reason, .. }
        | Outcome::Limit { reason, .. }
        | Outcome::Transient { reason }
        | Outcome::DriverError { reason } => reason.clone(),
        Outcome::Killed { reason } | Outcome::Stalled { reason } => format!("{reason:?}"),
    }
}

fn outcome_name(o: &Outcome) -> &'static str {
    match o {
        Outcome::Completed { .. } => "completed",
        Outcome::Refused { .. } => "refused",
        Outcome::Limit { .. } => "limit",
        Outcome::Transient { .. } => "transient",
        Outcome::Killed {
            reason: StopReason::Cancelled,
        } => "cancelled",
        Outcome::Killed { .. } => "killed",
        Outcome::Stalled { .. } => "stalled",
        Outcome::DriverError { .. } => "driver-error",
    }
}

fn partial_report(st: &State, reason: &str) -> String {
    format!(
        "# Partial duet report\n\nThe run stopped before the lead's final report: {reason}.\n\n\
         ## Plan\n\n{}\n\n## Commits by the worker\n\n{}\n\n## Lead notes\n\n{}\n",
        or_none(&st.plan_summary),
        or_none(&st.commit_lines.join("\n")),
        or_none(&st.notes.join("\n")),
    )
}

/// The last JSON object in `text` (bare or in a fenced block) whose verdict is one of `verdicts`.
fn verdict_reply(text: &str, verdicts: &[&str]) -> Option<Value> {
    let v = last_json_object(text)?;
    let ok = v
        .get("verdict")
        .and_then(Value::as_str)
        .is_some_and(|s| verdicts.contains(&s));
    ok.then_some(v)
}

/// The last top-level JSON object in `text` that parses. Braces inside strings are ignored.
fn last_json_object(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut found = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(end) = matching_brace(bytes, i) {
                if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(&text[i..=end]) {
                    found = Some(v);
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    found
}

fn matching_brace(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (k, &c) in bytes.iter().enumerate().skip(start) {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_str = false;
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// Single-pass `<<name>>` substitution: text inserted for one name is never scanned again.
fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("<<") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find(">>") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match vars.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn packets_of(v: &Value, max: usize) -> Vec<Value> {
    v.get("packets")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(max).cloned().collect())
        .unwrap_or_default()
}

fn packet_id(p: &Value) -> String {
    match p.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "?".to_string(),
    }
}

fn text_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

fn or_none(s: &str) -> String {
    if s.trim().is_empty() {
        "(none)".to_string()
    } else {
        s.to_string()
    }
}

/// The first `max` characters of `text`, with a note of what was cut.
fn clip(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}\n...[clipped: {} more characters]", total - max)
}

fn round(x: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (x * f).round() / f
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}

fn pause(total: Duration, cancel: &CancelToken) {
    let until = Instant::now() + total;
    while !cancel.is_cancelled() {
        let now = Instant::now();
        if now >= until {
            break;
        }
        thread::sleep((until - now).min(Duration::from_millis(50)));
    }
}

/// The lead's plan kept across a run that stopped on a limit (D-110): `duet/plan-cache.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct PlanCache {
    prompt: String,
    head: String,
    plan: Value,
    lead_session: Option<String>,
    at: DateTime<Utc>,
}

/// How long a kept plan stays usable.
const PLAN_CACHE_MAX_AGE_H: i64 = 24;

impl PlanCache {
    fn path(dir: &Path) -> PathBuf {
        dir.join("plan-cache.json")
    }

    /// The kept plan when it was made from the same prompt on the same HEAD, under a day ago.
    fn load(dir: &Path, prompt: &str, head: &str, now: DateTime<Utc>) -> Option<PlanCache> {
        let text = fs::read_to_string(Self::path(dir)).ok()?;
        let c: PlanCache = serde_json::from_str(&text).ok()?;
        let fresh = now - c.at <= chrono::Duration::hours(PLAN_CACHE_MAX_AGE_H) && c.at <= now;
        (fresh && c.prompt == prompt && c.head == head).then_some(c)
    }

    /// Best effort: a plan that cannot be kept is simply made again next time.
    fn save(&self, dir: &Path) {
        if let Ok(text) = serde_json::to_string(self) {
            let _ = fs::write(Self::path(dir), text);
        }
    }

    fn remove(dir: &Path) {
        let _ = fs::remove_file(Self::path(dir));
    }
}

fn append_line(path: &Path, value: &Value) -> Result<(), Halt> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{value}")?;
    Ok(())
}

fn io_error(path: &Path, e: &std::io::Error) -> AdapterError {
    AdapterError::Other(format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    fn sha(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    /// The built-in turn texts are the ones the duet has always sent (D-61): a duet without
    /// `duet_prompts` keeps them byte for byte. The hashes are of the texts before D-61.
    #[test]
    fn built_in_turn_texts_are_byte_identical_to_the_recorded_text() {
        assert_eq!(sha(PLAN_TEMPLATE), "304a406badfd93a75541e3f016d59c4ea17e91a539e1a2f65fcd58f606155d2a");
        assert_eq!(sha(WORKER_TEMPLATE), "f35b4f958c03e5faa0a6ce7b673b137c92db3d7d6e0dff814292c2694ddd93d0");
        assert_eq!(sha(REVIEW_TEMPLATE), "8a132ab51d9e186f428913ca977e50dbc5da0c2c0540070930939a971fc0ba6c");
        assert_eq!(sha(FINAL_TEMPLATE), "a4f32d58c95e44fbdabbbb4bd18e837d447098974a7281ab4dfce983332f74ca");
        assert_eq!(sha(ANSWER_NOW), "dd322cd5ea0e56fb4afae90133fcba1d13f4ab3c3e62a2d1b02f4485ecee2ea9");
    }

    #[test]
    fn fill_leaves_unknown_placeholders_and_inserted_text_alone() {
        assert_eq!(fill("a <<x>> <<y>>", &[("x", "<<y>>")]), "a <<y>> <<y>>");
        assert_eq!(fill("open <<never closed", &[]), "open <<never closed");
    }
}
