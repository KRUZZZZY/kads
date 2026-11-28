//! Reviews of units in QA, driven by the scripted `FakeAdapter` on throwaway git repositories.
//! Each test first drives a unit to `in-qa` with `run_fix`, then reviews it. No model is called.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use kads_adapters::{Caps, CancelToken, FakeAdapter, FakeStep};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, UnitKind, UnitStatus, Verdict};
use kads_core::records::Unit;
use kads_job::ledger;
use kads_job::review_job::{run_review, ReviewJob, ReviewOutcome};
use kads_job::run::{run_fix, FixJob, FixOutcome};
use kads_store::{EventFilter, Store};
use regex::Regex;
use serde_json::{json, Value};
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
    fn exports(&self, file: &str) -> PathBuf {
        self.dir.path().join("config/state/exports").join(file)
    }
}

/// A repository with one commit on `main`, and a config whose fix base is `main`.
fn fixture() -> Fixture {
    fixture_with_policy(None)
}

/// [`fixture`], with `policy` as the instance's `policy.toml` when given.
fn fixture_with_policy(policy: Option<&str>) -> Fixture {
    fixture_with(policy, &[])
}

/// [`fixture`], with `policy` and whole extra config files (`providers.toml`, `lanes.toml`, ...).
fn fixture_with(policy: Option<&str>, extra: &[(&str, &str)]) -> Fixture {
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
    if let Some(policy) = policy {
        sources.insert("policy.toml".to_string(), policy.to_string());
    }
    for (file, text) in extra {
        // A prompt file is read from the config directory on disk, not from the sources.
        if file.starts_with("prompts/") {
            let path = cfg_dir.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
            continue;
        }
        sources.insert((*file).to_string(), (*text).to_string());
    }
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

fn review(fx: &Fixture, store: &mut Store, runner: &FakeAdapter, unit: &str) -> ReviewOutcome {
    run_review(ReviewJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: "review-1".to_string(),
        unit: unit.to_string(),
        model: "claude-r".to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_review failed: {e:#}"))
}

const REPORT_FIXED: &str = "FIXED\n\n## Self-check\n\nRan `sh tests/t.sh`: rc 0.\n";

/// The fix itself, a regression test that fails without it, a report, and one commit.
fn good_step(id: &str) -> FakeStep {
    FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
            (format!("reports/cluster-{id}.md"), REPORT_FIXED.to_string()),
        ],
        commit_message: Some("fix lib.txt".to_string()),
        session_id: Some("sess-1".to_string()),
        ..Default::default()
    }
}

/// A review session's answer, as a fenced JSON block after one line of prose.
fn answer(verdict: &str, blocking: Value, extra: Value) -> String {
    let mut body = json!({
        "verdict": verdict,
        "summary": "reviewed the whole range",
        "blocking": blocking,
        "notes": [],
        "rework_instructions": "change the value in src/lib.txt",
    });
    if let (Some(base), Some(more)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in more {
            base.insert(k.clone(), v.clone());
        }
    }
    format!("Reviewed.\n\n```json\n{body}\n```\n")
}

fn review_step(text: String) -> FakeStep {
    FakeStep {
        report: Some(text),
        ..Default::default()
    }
}

fn entry(category: &str, what: &str, evidence: &str) -> Value {
    json!([{"category": category, "what": what, "evidence": evidence}])
}

/// The first file named `name` under `root`, searched recursively.
fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
    }
    None
}

// ---- 1: accept ----

#[test]
fn accept_commits_the_row_and_exports_the_tsv() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let head = git(&fx.worktree("608"), &["rev-parse", "HEAD"]);

    let reviewer = FakeAdapter::new(vec![review_step(answer("ACCEPT", json!([]), json!({})))]);
    let out = review(&fx, &mut store, &reviewer, "608");
    assert_eq!(out, ReviewOutcome::Accepted { verdict: Verdict::Accept });

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Accepted);
    assert_eq!(u.status_reason, "ACCEPT");
    assert_eq!(u.data["reviewer_lane"], "review-1");

    let rows = store.accepted_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].unit, "608");
    assert_eq!(rows[0].head, head);
    assert_eq!(rows[0].reviewer, "claude-r");

    let reviews: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM reviews WHERE unit='608'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reviews, 1);

    let tsv = fs::read_to_string(fx.exports("ACCEPTED.tsv")).unwrap();
    assert_eq!(tsv.lines().count(), 1);
    assert!(tsv.starts_with("608\tbugs/kads-608\t"), "{tsv}");
    assert!(tsv.contains("\tACCEPT\t"), "{tsv}");

    let verdicts = store
        .events(&EventFilter { kind: Some(EventKind::Verdict), unit: Some("608".into()), ..Default::default() })
        .unwrap();
    assert_eq!(verdicts.len(), 1, "one verdict event per decision");
}

// ---- 2: rework with evidence ----

#[test]
fn rework_with_evidence_goes_back_to_the_same_lane() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![review_step(answer(
        "REWORK",
        entry("not-fixed", "src/lib.txt still reads fixed", "src/lib.txt:1"),
        json!({}),
    ))]);
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Rework { round: 2 });

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Rework);
    // One fix session so far: the rework names round 2 but does not spend it; the fix session
    // that answers it does.
    assert_eq!(u.round, 1);
    assert_eq!(u.lane.as_deref(), Some("fix-1"), "the fix lane keeps the unit");
    let notes = u.data["notes"].as_str().unwrap();
    assert!(notes.contains("src/lib.txt:1"), "{notes}");
    assert!(notes.contains("[not-fixed]"), "{notes}");
    assert!(notes.contains("change the value in src/lib.txt"), "{notes}");
    assert!(store.accepted_rows().unwrap().is_empty());
    assert!(!fx.exports("ACCEPTED.tsv").exists());
}

/// A later fix session: a different product line, the same passing test and report, one commit.
fn next_step(id: &str, n: u32) -> FakeStep {
    let mut step = good_step(id);
    step.files[0].1 = format!("fixed {n}\n");
    step.commit_message = Some(format!("fix lib.txt, round {n}"));
    step
}

fn rework_answer() -> FakeStep {
    review_step(answer("REWORK", entry("not-fixed", "src/lib.txt is still wrong", "src/lib.txt:1"), json!({})))
}

/// Drives `rounds` fix sessions, each answered by a REWORK, and returns the last review's outcome.
fn fix_and_rework(fx: &Fixture, store: &mut Store, id: &str, rounds: u32) -> Vec<ReviewOutcome> {
    let mut outs = Vec::new();
    for n in 1..=rounds {
        let fixer = FakeAdapter::new(vec![next_step(id, n)]);
        assert_eq!(fix(fx, store, &fixer, id), FixOutcome::InQa, "fix session {n}");
        assert_eq!(store.get_unit(id).unwrap().unwrap().round, n, "round after fix session {n}");
        let reviewer = FakeAdapter::new(vec![rework_answer()]);
        outs.push(review(fx, store, &reviewer, id));
    }
    outs
}

/// Regression (live events `rounds exhausted (3/2)`): a REWORK counted a round and the fix session
/// answering it counted another, so the round shown at escalation was double the fix sessions run.
#[test]
fn a_rework_spends_no_round_of_its_own_so_the_count_is_the_fix_sessions() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let outs = fix_and_rework(&fx, &mut store, "608", 2);
    assert_eq!(outs[0], ReviewOutcome::Rework { round: 2 });
    assert_eq!(outs[1], ReviewOutcome::Escalated { to: "bug".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.round, 2, "two fix sessions, two rounds");
    let notes = u.data["notes"].as_str().unwrap();
    assert!(notes.contains("rounds exhausted (2/2)"), "{notes}");
}

/// Regression: with `max_rounds_bug = 3` the double count escalated after two fix sessions. The
/// unit escalates when the configured number of fix rounds has been spent, not before or after.
#[test]
fn escalation_happens_when_the_configured_round_limit_is_reached() {
    let fx = fixture_with_policy(Some("[global]\nmax_rounds_bug = 3\n\n[budgets]\nimplementation_attempts_per_checkpoint = 3\n"));
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let outs = fix_and_rework(&fx, &mut store, "608", 3);
    assert_eq!(
        outs,
        vec![
            ReviewOutcome::Rework { round: 2 },
            ReviewOutcome::Rework { round: 3 },
            ReviewOutcome::Escalated { to: "bug".to_string() },
        ]
    );
    let verdicts = store
        .events(&EventFilter { kind: Some(EventKind::Verdict), unit: Some("608".into()), ..Default::default() })
        .unwrap();
    assert!(verdicts.last().unwrap().summary.contains("rounds exhausted (3/3)"), "{:?}", verdicts.last());
}

/// (stage, verdict) of every `reviews` row of `unit`, in id order.
fn review_rows(store: &Store, unit: &str) -> Vec<(String, String)> {
    let mut stmt = store.conn().prepare("SELECT stage, verdict FROM reviews WHERE unit = ?1 ORDER BY id").unwrap();
    stmt.query_map([unit], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

/// Regression (live `reviews` held 30 rows, all ACCEPT-NOTE): a REWORK, a REJECT and an escalation
/// were written only as events, so acceptance rates from `reviews` were 100%.
#[test]
fn every_review_verdict_is_stored_in_reviews() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0), unit_of("609", UnitKind::Bug, 0)]);
    fix_and_rework(&fx, &mut store, "608", 2);
    assert_eq!(review_rows(&store, "608"), vec![("code".into(), "REWORK".into()), ("code".into(), "REWORK".into())]);
    let decision: String = store
        .conn()
        .query_row("SELECT json_extract(json, '$.decision') FROM reviews WHERE unit='608' ORDER BY id DESC", [], |r| r.get(0))
        .unwrap();
    assert_eq!(decision, "escalate", "the second REWORK escalated");

    let fixer = FakeAdapter::new(vec![good_step("609")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "609"), FixOutcome::InQa);
    let reviewer = FakeAdapter::new(vec![review_step(answer(
        "REJECT",
        entry("not-fixed", "the change does not address the report", "src/lib.txt:1"),
        json!({}),
    ))]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "609"), ReviewOutcome::Escalated { .. }));
    assert_eq!(review_rows(&store, "609"), vec![("code".into(), "REJECT".into())]);
}

/// Regression (live: since 2026-11-18 only train-sol and ci-triage had `runs` rows): built-in fix
/// and review sessions write a `runs` row each, with role, lane, agent, prompt sha and outcome, so
/// `kads stats --by lane` sees the fix and review lanes.
#[test]
fn builtin_fix_and_review_sessions_write_runs_rows() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    fix_and_rework(&fx, &mut store, "608", 1);
    let fixer = FakeAdapter::new(vec![next_step("608", 2)]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let reviewer = FakeAdapter::new(vec![
        FakeStep { outcome: Some("limit".to_string()), until: Some(t0() + chrono::Duration::hours(1)), ..Default::default() },
        review_step(answer("ACCEPT", json!([]), json!({}))),
    ]);
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Cancelled);
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Accepted { verdict: Verdict::Accept });

    let runs = store.runs_for_unit("608").unwrap();
    type Row = (String, Option<String>, Option<String>, String, u32);
    let rows: Vec<Row> = runs
        .iter()
        .map(|r| (r.role.clone(), r.lane.clone(), r.outcome.clone(), r.agent.clone(), r.attempt))
        .collect();
    let s = |x: &str| Some(x.to_string());
    assert_eq!(
        rows,
        vec![
            ("fix".into(), s("fix-1"), s("pass"), "claude-a".into(), 1),
            ("review".into(), s("review-1"), s("rework"), "claude-r".into(), 1),
            ("fix".into(), s("fix-1"), s("pass"), "claude-a".into(), 2),
            ("review".into(), s("review-1"), s("limit"), "claude-r".into(), 2),
            ("review".into(), s("review-1"), s("accept"), "claude-r".into(), 2),
        ]
    );
    for run in &runs {
        assert_ne!(run.state, "running", "every run is finished: {run:?}");
        let sha = run.prompt_sha.as_deref().expect("prompt sha recorded");
        assert_eq!(sha.len(), 64);
        assert!(run.record.get("duration_s").is_some());
    }
    // The prompt sha is the sha256 of the brief the session was given.
    let brief = fs::read_to_string(fx.dir.path().join("runs/608.r1/brief.md")).unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(runs[0].prompt_sha.as_deref(), Some(format!("{:x}", Sha256::digest(brief.as_bytes())).as_str()));
}

// ---- 3: unfounded rejection, asked again, then accepted as a note ----

#[test]
fn unfounded_rejection_is_asked_again_then_accepted_as_a_note() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let vague = answer("REWORK", entry("not-fixed", "might be wrong", "might be wrong"), json!({}));
    let reviewer = FakeAdapter::new(vec![review_step(vague.clone()), review_step(vague)]);

    let first = review(&fx, &mut store, &reviewer, "608");
    assert!(matches!(first, ReviewOutcome::Retry { .. }), "{first:?}");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    assert_eq!(u.data["review_attempts"]["unfounded_seen"], true);
    assert!(u.data["last_review_text"].as_str().unwrap().contains("might be wrong"));

    let second = review(&fx, &mut store, &reviewer, "608");
    assert_eq!(second, ReviewOutcome::Accepted { verdict: Verdict::AcceptNote });

    // The second brief quotes the first answer and asks for evidence.
    let brief = fs::read_to_string(fx.dir.path().join("runs/608.review.r1.2/brief.md")).unwrap();
    assert!(brief.contains("had no valid evidence"), "{brief}");
    assert!(brief.contains("might be wrong"), "{brief}");

    let rejections = fs::read_to_string(fx.exports("REJECTIONS.jsonl")).unwrap();
    assert_eq!(rejections.lines().count(), 1, "{rejections}");
    let line: Value = serde_json::from_str(rejections.lines().next().unwrap()).unwrap();
    assert_eq!(line["unfounded"], true);
    assert_eq!(line["unit"], "608");

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Accepted);
    assert_eq!(store.accepted_rows().unwrap()[0].verdict, Verdict::AcceptNote);
}

// ---- 3b (D-182): the retry brief carries the "your previous review named no evidence" warning ----

/// The warning line of the live QA prompts (`qwen-qa-blocking-rule.md`, `qwen-qa-brief.md`), verbatim.
const UNFOUNDED_WARNING_PROMPT: &str = "BRIEF {{ brief.branch }}\n{% if unit.data.qa_unfounded is defined and unit.data.qa_unfounded %}YOUR PREVIOUS REVIEW OF THIS SAME ATTEMPT answered {% if unit.data.qa_unfounded.verdict is defined %}{{ unit.data.qa_unfounded.verdict }}{% endif %} without one evidenced failure in these categories (it said: {% if unit.data.qa_unfounded.summary is defined %}{{ unit.data.qa_unfounded.summary[:400] }}{% endif %}). Name the failure with evidence, or accept. If you again name none, the work is accepted with your notes.\n{% endif %}";

const PROMPTED_ROLES: &str = r#"
[[role]]
name = "fix"
kind = "work"
engine = "builtin:fix"

[[role]]
name = "review"
kind = "review"
engine = "builtin:review"
evidence = true
prompt = "prompts/review-test.md"
"#;

const PROMPTED_PIPELINE: &str = r#"
[pipeline]
name = "test"
entry = ["fix"]

[[step]]
name = "fix"
role = "fix"
max_rounds = 3
next = { pass = "review", fail = "complete", escalate = "complete", hold = "complete" }

[[step]]
name = "review"
role = "review"
next = { accept = "complete", reject = "complete", rework = "fix", escalate = "complete" }
"#;

/// [`fixture`] whose `review` role renders [`UNFOUNDED_WARNING_PROMPT`].
fn prompted_fixture() -> Fixture {
    fixture_with(
        None,
        &[
            ("roles.toml", PROMPTED_ROLES),
            ("pipeline.toml", PROMPTED_PIPELINE),
            ("prompts/review-test.md", UNFOUNDED_WARNING_PROMPT),
        ],
    )
}

fn brief_of(fx: &Fixture, run: &str) -> String {
    fs::read_to_string(fx.dir.path().join("runs").join(run).join("brief.md")).unwrap_or_else(|e| panic!("{run}: {e}"))
}

const WARNING: &str = "YOUR PREVIOUS REVIEW OF THIS SAME ATTEMPT";

#[test]
fn an_unfounded_retry_brief_warns_with_the_first_verdict_and_summary_and_the_accept_note_says_so() {
    let fx = prompted_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let first = answer(
        "REWORK",
        entry("not-fixed", "might be wrong", "might be wrong"),
        json!({"summary": "first review: the value looks suspicious"}),
    );
    let second = answer("REJECT", entry("not-fixed", "still might be", "no evidence"), json!({"summary": "second look"}));
    let reviewer = FakeAdapter::new(vec![review_step(first), review_step(second)]);

    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Retry { .. }));
    let first_brief = brief_of(&fx, "608.review.r1");
    assert!(first_brief.starts_with("BRIEF "), "the prompted role rendered: {first_brief}");
    assert!(!first_brief.contains(WARNING), "a first review has no warning: {first_brief}");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(
        u.data["qa_unfounded"],
        json!({"verdict": "REWORK", "summary": "first review: the value looks suspicious"})
    );

    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Accepted { verdict: Verdict::AcceptNote });
    let retry_brief = brief_of(&fx, "608.review.r1.2");
    assert!(
        retry_brief.contains(
            "YOUR PREVIOUS REVIEW OF THIS SAME ATTEMPT answered REWORK without one evidenced failure in these categories \
             (it said: first review: the value looks suspicious)."
        ),
        "{retry_brief}"
    );

    // Resolved: the note is gone, and the ACCEPT-NOTE names both unfounded verdicts first.
    let u = store.get_unit("608").unwrap().unwrap();
    assert!(u.data.get("qa_unfounded").is_none(), "{}", u.data);
    let reviews = review_json(&store, "608");
    let notes = reviews.last().unwrap()["notes"].as_array().unwrap().clone();
    assert_eq!(
        notes[0],
        "(a REWORK and then a REJECT named no evidenced failure; accepted under the owner's rule)",
        "{notes:?}"
    );
}

#[test]
fn a_founded_retry_answer_clears_the_warning_so_the_next_rounds_review_has_none() {
    let fx = prompted_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let vague = answer("REWORK", entry("not-fixed", "might be wrong", "might be wrong"), json!({}));
    let reviewer = FakeAdapter::new(vec![review_step(vague), rework_answer()]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Retry { .. }));
    assert!(store.get_unit("608").unwrap().unwrap().data.get("qa_unfounded").is_some());
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Rework { round: 2 });
    assert!(brief_of(&fx, "608.review.r1.2").contains(WARNING));
    let u = store.get_unit("608").unwrap().unwrap();
    assert!(u.data.get("qa_unfounded").is_none(), "{}", u.data);

    // The next fix round's first review is a first review again.
    let fixer = FakeAdapter::new(vec![next_step("608", 2)]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let reviewer = FakeAdapter::new(vec![accept_step("fine")]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Accepted { .. }));
    let next = brief_of(&fx, "608.review.r2");
    assert!(!next.contains(WARNING), "{next}");
}

#[test]
fn a_stale_qa_unfounded_never_renders_on_a_first_review() {
    let fx = prompted_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    // A note left by some other path, with no unfounded retry pending in `review_attempts`.
    let mut u = store.get_unit("608").unwrap().unwrap();
    u.data["qa_unfounded"] = json!({"verdict": "REWORK", "summary": "old"});
    store.upsert_unit(&u).unwrap();

    let reviewer = FakeAdapter::new(vec![accept_step("fine")]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Accepted { .. }));
    let brief = brief_of(&fx, "608.review.r1");
    assert!(!brief.contains(WARNING), "{brief}");
    assert!(store.get_unit("608").unwrap().unwrap().data.get("qa_unfounded").is_none());
}

// ---- 4: two unusable answers ----

#[test]
fn two_unparseable_reviews_escalate_as_qa_error() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![
        review_step("no verdict anywhere".to_string()),
        review_step("still no verdict".to_string()),
    ]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Retry { .. }));
    assert_eq!(
        review(&fx, &mut store, &reviewer, "608"),
        ReviewOutcome::Escalated { to: "bug".to_string() }
    );

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.tier.as_deref(), Some("bug"));
    assert!(u.data["notes"].as_str().unwrap().contains("two unusable reviews"));
}

// ---- 5: a limited review does not count ----

#[test]
fn limited_review_is_cancelled_and_not_counted() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let before = ledger::counts(&store, "608").unwrap();

    let reviewer = FakeAdapter::new(vec![FakeStep {
        outcome: Some("limit".to_string()),
        until: Some(t0() + chrono::Duration::hours(1)),
        ..Default::default()
    }]);
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Cancelled);

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    assert_eq!(u.lane.as_deref(), Some("fix-1"));
    assert!(u.data.get("review_attempts").is_none(), "a cancelled review leaves no attempt record");
    assert_eq!(ledger::counts(&store, "608").unwrap(), before, "no counted event was added");
    assert!(store.rests().unwrap().iter().any(|r| r.target == "claude-r"), "the reviewer model rests");
}

// ---- 6: small fixes ----

#[test]
fn accept_fixed_within_limits_is_kept_and_moves_the_head() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![FakeStep {
        files: vec![("src/lib.txt".to_string(), "fixed!\n".to_string())],
        commit_message: Some("review: punctuation".to_string()),
        report: Some(answer("ACCEPT-FIXED", json!([]), json!({"fix_summary": "added punctuation"}))),
        ..Default::default()
    }]);
    let out = review(&fx, &mut store, &reviewer, "608");
    assert_eq!(out, ReviewOutcome::Accepted { verdict: Verdict::AcceptFixed });

    let wt = fx.worktree("608");
    let new_head = git(&wt, &["rev-parse", "HEAD"]);
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.data["head_after"], json!(new_head));
    assert_eq!(store.accepted_rows().unwrap()[0].head, new_head);
    assert_eq!(git(&fx.repo, &["rev-parse", "bugs/kads-608"]), new_head);
    assert_eq!(fs::read_to_string(wt.join("src/lib.txt")).unwrap(), "fixed!\n");
}

#[test]
fn accept_fixed_that_removes_an_assertion_is_dropped_and_reworked() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    // The fixer's test has an assertion-like comment line, which the reviewer will remove.
    let fixer = FakeAdapter::new(vec![FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "# assert: src/lib.txt reads fixed\ngrep -q fixed src/lib.txt\n".to_string()),
            ("reports/cluster-608.md".to_string(), REPORT_FIXED.to_string()),
        ],
        commit_message: Some("fix lib.txt".to_string()),
        ..Default::default()
    }]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let head_after = git(&fx.worktree("608"), &["rev-parse", "HEAD"]);

    let reviewer = FakeAdapter::new(vec![FakeStep {
        files: vec![("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string())],
        commit_message: Some("review: drop the comment".to_string()),
        report: Some(answer("ACCEPT-FIXED", json!([]), json!({"fix_summary": "removed a comment"}))),
        ..Default::default()
    }]);
    let out = review(&fx, &mut store, &reviewer, "608");
    assert_eq!(out, ReviewOutcome::Rework { round: 2 });

    let wt = fx.worktree("608");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head_after, "the reviewer's commit is dropped");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Rework);
    assert_eq!(u.data["head_after"], json!(head_after));
    let notes = u.data["notes"].as_str().unwrap();
    assert!(notes.contains("reviewer fix dropped: weakening found"), "{notes}");
    assert!(notes.contains("fix summary: removed a comment"), "{notes}");
    assert!(store.accepted_rows().unwrap().is_empty());

    let patch = find_file(&fx.dir.path().join("runs"), "dropped-fix.patch").expect("dropped-fix.patch saved");
    let text = fs::read_to_string(patch).unwrap();
    assert!(text.contains("# assert"), "{text}");
    assert!(fx.exports("REJECTIONS.jsonl").exists(), "the dropped fix is an evidenced rejection");
}

#[test]
fn a_commit_without_accept_fixed_is_dropped_and_the_answer_is_unusable() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let head_after = git(&fx.worktree("608"), &["rev-parse", "HEAD"]);

    let reviewer = FakeAdapter::new(vec![FakeStep {
        files: vec![("src/lib.txt".to_string(), "fixed!\n".to_string())],
        commit_message: Some("stray".to_string()),
        report: Some(answer("ACCEPT", json!([]), json!({}))),
        ..Default::default()
    }]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Retry { .. }));
    assert_eq!(git(&fx.worktree("608"), &["rev-parse", "HEAD"]), head_after);
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::InQa);
}

// ---- 6b: what a reviewer leaves in the worktree (D-138) ----

/// Live 2026-11-22: 14 of 18 retried reviews were only the reviewer running ctest from the worktree
/// root, which leaves an untracked `Testing/`. That alone keeps the verdict, and the tree is cleaned.
#[test]
fn untracked_ctest_output_does_not_void_the_verdict_and_is_cleaned() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![FakeStep {
        files: vec![("Testing/Temporary/LastTest.log".to_string(), "ctest ran\n".to_string())],
        report: Some(answer("ACCEPT", json!([]), json!({}))),
        ..Default::default()
    }]);
    let out = review(&fx, &mut store, &reviewer, "608");
    assert_eq!(out, ReviewOutcome::Accepted { verdict: Verdict::Accept });
    let wt = fx.worktree("608");
    assert!(!wt.join("Testing").exists(), "the ctest output is cleaned");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
}

/// Any other untracked file still makes the tree dirty: the review is retried.
#[test]
fn another_untracked_file_still_makes_the_review_a_retry() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![FakeStep {
        files: vec![
            ("Testing/Temporary/LastTest.log".to_string(), "ctest ran\n".to_string()),
            ("scratch.txt".to_string(), "notes\n".to_string()),
        ],
        report: Some(answer("ACCEPT", json!([]), json!({}))),
        ..Default::default()
    }]);
    match review(&fx, &mut store, &reviewer, "608") {
        ReviewOutcome::Retry { reason } => assert!(reason.contains("dirty"), "{reason}"),
        other => panic!("expected a retry, got {other:?}"),
    }
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::InQa);
}

// ---- 7: features: code stage, then feature stage ----

#[test]
fn feature_passes_two_independent_reviews() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("700", UnitKind::Feature, 0)]);
    let feature_report = "IMPLEMENTED\n\n## Self-check\n\nRan `sh tests/t.sh`: rc 0.\n";
    let fixer = FakeAdapter::new(vec![FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
            ("reports/cluster-700.md".to_string(), feature_report.to_string()),
        ],
        commit_message: Some("feature 700".to_string()),
        ..Default::default()
    }]);
    assert_eq!(fix(&fx, &mut store, &fixer, "700"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![
        review_step(answer("ACCEPT", json!([]), json!({}))),
        review_step(answer("ACCEPT", json!([]), json!({}))),
    ]);
    assert_eq!(review(&fx, &mut store, &reviewer, "700"), ReviewOutcome::FeatureStage);
    let u = store.get_unit("700").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::FeatureVerify);
    assert_eq!(u.data["qa_stage"], "feature");
    assert!(store.accepted_rows().unwrap().is_empty(), "nothing is accepted after the code stage");

    assert_eq!(
        review(&fx, &mut store, &reviewer, "700"),
        ReviewOutcome::Accepted { verdict: Verdict::Accept }
    );
    let rows = store.accepted_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, UnitKind::Feature);
    // Both stages are in the unit's review history; the reviews table holds the accepting one.
    let stages: Vec<String> = store.get_unit("700").unwrap().unwrap().data["reviews"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["stage"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(stages, vec!["code", "feature"]);
    // Both verdicts are in the reviews table: the code-stage accept and the accepting one.
    assert_eq!(review_rows(&store, "700"), vec![("code".into(), "ACCEPT".into()), ("feature".into(), "ACCEPT".into())]);
    assert!(fx.exports("FEATURES-ACCEPTED.tsv").exists());
    assert!(!fx.exports("ACCEPTED.tsv").exists());
}

// ---- 8: CONFIRM is not a verdict for a fix ----

#[test]
fn confirm_on_a_fix_review_is_unusable() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);

    let reviewer = FakeAdapter::new(vec![review_step(answer("CONFIRM", json!([]), json!({})))]);
    assert!(matches!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Retry { .. }));
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::InQa);
    assert!(store.accepted_rows().unwrap().is_empty());
}

#[test]
fn a_unit_not_in_qa_is_not_reviewed() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let reviewer = FakeAdapter::new(vec![]);
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::NotAvailable);
    assert!(reviewer.calls().is_empty());
}

#[test]
fn the_brief_names_the_range_and_the_verdict_menu() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let reviewer = FakeAdapter::new(vec![review_step(answer("ACCEPT", json!([]), json!({})))]);
    assert_eq!(review(&fx, &mut store, &reviewer, "608"), ReviewOutcome::Accepted { verdict: Verdict::Accept });

    let brief = fs::read_to_string(fx.dir.path().join("runs/608.review.r1/brief.md")).unwrap();
    assert!(brief.contains("You did not write this code. Verify, do not trust."), "{brief}");
    assert!(brief.contains("main.."), "the range base is the fix base: {brief}");
    assert!(brief.contains("ACCEPT-FIXED"), "small fixes are enabled by default: {brief}");
    assert!(brief.contains("\"blocking\""), "the answer format is in the brief: {brief}");
    assert!(!brief.contains("reviewed the whole range"), "the fixer's report is not in the brief");
}

#[test]
fn pipeline_child_follows_fix_to_review_and_accept_to_integrate() {
    // D-51: fix:waiting -> (run_fix) review:waiting -> (review accept) integrate:waiting.
    use kads_core::model::StepState;
    let fx = fixture();
    let mut child = unit_of("608", UnitKind::Bug, 0);
    child.pipeline = Some("classic".to_string());
    child.step = Some("fix".to_string());
    child.state = Some(StepState::Waiting);
    let mut store = store_with(&[child]);
    let fixer = FakeAdapter::new(vec![good_step("608")]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let mid = store.get_unit("608").unwrap().unwrap();
    assert_eq!((mid.step.as_deref(), mid.state), (Some("review"), Some(StepState::Waiting)));

    let reviewer = FakeAdapter::new(vec![review_step(answer("ACCEPT", json!([]), json!({})))]);
    let out = review(&fx, &mut store, &reviewer, "608");
    assert_eq!(out, ReviewOutcome::Accepted { verdict: Verdict::Accept });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Accepted);
    assert_eq!((u.step.as_deref(), u.state), (Some("integrate"), Some(StepState::Waiting)));
}

/// D-106 regression (live `rounds exhausted (4/2)`, `(8/2)`): a unit that was already escalated
/// once carried its lifetime round into the new rung, so its first REWORK there escalated again at
/// once with a count above the cap. Rounds are per rung: the new rung starts at 0 and the count
/// shown never exceeds the cap.
#[test]
fn rounds_are_per_rung_and_never_shown_above_the_cap() {
    let fx = fixture();
    // Escalated once already: two lifetime rounds, all spent on the previous rung.
    let mut u = unit_of("608", UnitKind::Bug, 2);
    u.round_base = 2;
    u.tier = Some("bug".to_string());
    let mut store = store_with(&[u]);

    let fixer = FakeAdapter::new(vec![next_step("608", 1)]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let first = review(&fx, &mut store, &FakeAdapter::new(vec![rework_answer()]), "608");
    assert!(matches!(first, ReviewOutcome::Rework { .. }), "first rework on a new rung escalated: {first:?}");

    let fixer = FakeAdapter::new(vec![next_step("608", 2)]);
    assert_eq!(fix(&fx, &mut store, &fixer, "608"), FixOutcome::InQa);
    let second = review(&fx, &mut store, &FakeAdapter::new(vec![rework_answer()]), "608");
    assert_eq!(second, ReviewOutcome::Escalated { to: "bug-hard".to_string() });

    let shown = Regex::new(r"rounds exhausted \((\d+)/(\d+)\)").unwrap();
    let events = store.events(&EventFilter { unit: Some("608".into()), ..Default::default() }).unwrap();
    let mut seen = 0;
    for e in &events {
        for c in shown.captures_iter(&e.summary) {
            let (n, max): (u32, u32) = (c[1].parse().unwrap(), c[2].parse().unwrap());
            assert!(n <= max, "round shown above the cap: {}", e.summary);
            seen += 1;
        }
    }
    assert!(seen > 0, "the escalation names its round count");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.round_base, u.round, "the new rung starts at round 0");
}

// ---- D-170: spot checks ----

const SPOT_PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"

[[model]]
id = "claude-a"
provider = "fakep"

[[model]]
id = "claude-r"
provider = "fakep"

[[model]]
id = "gpt-s"
provider = "fakep"
"#;

/// A fix lane, the first reviewer `review-1` with `spot_check = { pct, by }`, and two possible
/// spot checkers: `spot-qa` (another family than the Claude fixer) and `claude-qa` (the fixer's).
fn spot_fixture(pct: u32, by: &str) -> Fixture {
    let lanes = format!(
        r#"
[[lane]]
name = "fix-1"
runner = {{ model = "claude-a" }}

[[lane]]
name = "review-1"
role = "review"
runner = {{ model = "gpt-s" }}
spot_check = {{ pct = {pct}, by = "{by}" }}

[[lane]]
name = "spot-qa"
role = "review"
runner = {{ model = "gpt-s" }}

[[lane]]
name = "claude-qa"
role = "review"
runner = {{ model = "claude-r" }}
"#
    );
    fixture_with(None, &[("providers.toml", SPOT_PROVIDERS), ("lanes.toml", &lanes)])
}

fn review_as(fx: &Fixture, store: &mut Store, runner: &FakeAdapter, unit: &str, lane: &str, model: &str) -> ReviewOutcome {
    run_review(ReviewJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: lane.to_string(),
        unit: unit.to_string(),
        model: model.to_string(),
        account: None,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_review failed: {e:#}"))
}

fn accept_step(summary: &str) -> FakeStep {
    review_step(answer("ACCEPT", json!([]), json!({ "summary": summary })))
}

fn review_json(store: &Store, unit: &str) -> Vec<Value> {
    let mut stmt = store.conn().prepare("SELECT json FROM reviews WHERE unit = ?1 ORDER BY id").unwrap();
    stmt.query_map([unit], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
        .collect()
}

#[test]
fn a_sampled_accept_waits_for_the_spot_checker_whose_accept_is_final() {
    let fx = spot_fixture(100, "spot-qa");
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    assert_eq!(fix(&fx, &mut store, &FakeAdapter::new(vec![good_step("608")]), "608"), FixOutcome::InQa);

    // The first review accepts; the accept is sampled, so the unit is back in QA, not accepted.
    let first = FakeAdapter::new(vec![accept_step("FIRST-REVIEW-SUMMARY")]);
    assert_eq!(review_as(&fx, &mut store, &first, "608", "review-1", "gpt-s"), ReviewOutcome::SpotCheck { by: "spot-qa".into() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    assert_eq!(u.status_reason, "awaiting spot check by spot-qa");
    assert_eq!(u.data["spot_check"]["by"], "spot-qa");
    assert_eq!(u.data["spot_check"]["first_lane"], "review-1");
    assert_eq!(u.data["spot_check"]["first_verdict"], "ACCEPT");
    assert!(store.accepted_rows().unwrap().is_empty(), "no accepted row before the spot check");
    assert!(!fx.exports("ACCEPTED.tsv").exists());
    assert_eq!(review_rows(&store, "608"), vec![("code".into(), "ACCEPT".into())]);
    assert_eq!(review_json(&store, "608")[0]["decision"], "spot-check");
    assert_eq!(review_json(&store, "608")[0]["spot_check"]["sampled_for"], "spot-qa");
    assert_eq!(
        kads_dispatch::strength::spot_check_wait_text(&u).as_deref(),
        Some("awaiting spot check by spot-qa (first review ACCEPT by review-1) (D-170)")
    );

    // No other lane may give the second review, the first reviewer included.
    let other = FakeAdapter::new(vec![accept_step("x")]);
    assert_eq!(review_as(&fx, &mut store, &other, "608", "review-1", "gpt-s"), ReviewOutcome::NotAvailable);
    assert_eq!(review_as(&fx, &mut store, &other, "608", "claude-qa", "claude-r"), ReviewOutcome::NotAvailable);
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::InQa);

    // The spot checker accepts: now the unit is accepted, by the spot checker, once.
    let second = FakeAdapter::new(vec![accept_step("SECOND")]);
    assert_eq!(
        review_as(&fx, &mut store, &second, "608", "spot-qa", "gpt-s"),
        ReviewOutcome::Accepted { verdict: Verdict::Accept }
    );
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Accepted);
    assert!(u.data.get("spot_check").is_none());
    assert_eq!(u.data["spot_check_done"]["overturned"], false);
    assert_eq!(u.data["spot_check_done"]["second_lane"], "spot-qa");
    let rows = store.accepted_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reviewer, "gpt-s");
    assert_eq!(review_rows(&store, "608"), vec![("code".into(), "ACCEPT".into()), ("spot-check".into(), "ACCEPT".into())]);
    let second_json = &review_json(&store, "608")[1];
    assert_eq!(second_json["spot_check"]["first_lane"], "review-1");
    assert_eq!(second_json["spot_check"]["overturned"], false);
    assert_eq!(second_json["of_stage"], "code");

    // The spot checker reviewed blind: its brief does not carry the sampled accept.
    let runs = fx.dir.path().join("runs");
    let second_brief = fs::read_to_string(runs.join("608.review.r1.3").join("brief.md"))
        .or_else(|_| fs::read_to_string(runs.join("608.review.r1.2").join("brief.md")))
        .unwrap();
    assert!(!second_brief.contains("FIRST-REVIEW-SUMMARY"), "{second_brief}");

    let report = kads_stages::analytics::spot_checks(&store, None).unwrap();
    assert_eq!(report.len(), 1, "{report:?}");
    assert_eq!((report[0].lane.as_str(), report[0].sampled, report[0].checked, report[0].upheld, report[0].overturned), ("review-1", 1, 1, 1, 0));
    assert_eq!(report[0].overturn_rate, Some(0.0));
}

#[test]
fn a_spot_checker_rework_overturns_the_accept_and_the_report_counts_it() {
    let fx = spot_fixture(100, "spot-qa");
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    assert_eq!(fix(&fx, &mut store, &FakeAdapter::new(vec![good_step("608")]), "608"), FixOutcome::InQa);
    let first = FakeAdapter::new(vec![accept_step("ok")]);
    assert!(matches!(review_as(&fx, &mut store, &first, "608", "review-1", "gpt-s"), ReviewOutcome::SpotCheck { .. }));

    let pending = kads_stages::analytics::spot_checks(&store, None).unwrap();
    assert_eq!((pending[0].sampled, pending[0].checked, pending[0].pending), (1, 0, 1));
    assert_eq!(pending[0].overturn_rate, None);

    let spot = FakeAdapter::new(vec![rework_answer()]);
    assert_eq!(review_as(&fx, &mut store, &spot, "608", "spot-qa", "gpt-s"), ReviewOutcome::Rework { round: 2 });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Rework);
    assert!(u.data.get("spot_check").is_none());
    assert_eq!(u.data["spot_check_done"]["overturned"], true);
    assert!(store.accepted_rows().unwrap().is_empty());
    assert_eq!(review_rows(&store, "608"), vec![("code".into(), "ACCEPT".into()), ("spot-check".into(), "REWORK".into())]);
    assert_eq!(review_json(&store, "608")[1]["spot_check"]["overturned"], true);

    let report = kads_stages::analytics::spot_checks(&store, None).unwrap();
    assert_eq!(report.len(), 1);
    let r = &report[0];
    assert_eq!((r.lane.as_str(), r.model.as_str()), ("review-1", "gpt-s"));
    assert_eq!((r.sampled, r.checked, r.upheld, r.overturned, r.pending), (1, 1, 0, 1, 0));
    assert_eq!(r.overturn_rate, Some(1.0));
}

#[test]
fn spot_check_sampling_is_deterministic_by_unit_and_round() {
    use kads_core::config::spot_sample;
    // Pinned: SHA-256 of "<unit>#<round>", first eight bytes big-endian, modulo 100.
    assert_eq!(spot_sample("608", 1), 30);
    assert_eq!(spot_sample("609", 1), 13);
    assert_eq!(spot_sample("608", 2), 8);
    assert_eq!(spot_sample("608", 1), spot_sample("608", 1));
    let hits = (0..10_000).filter(|i| spot_sample(&i.to_string(), 1) < 20).count();
    assert!((1_800..2_200).contains(&hits), "about 20% sampled: {hits}");

    // At 20%: 608's round-1 accept (30) is not sampled, 609's (13) is.
    let fx = spot_fixture(20, "spot-qa");
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0), unit_of("609", UnitKind::Bug, 0)]);
    for id in ["608", "609"] {
        assert_eq!(fix(&fx, &mut store, &FakeAdapter::new(vec![good_step(id)]), id), FixOutcome::InQa);
    }
    let r = FakeAdapter::new(vec![accept_step("a"), accept_step("b")]);
    assert_eq!(review_as(&fx, &mut store, &r, "608", "review-1", "gpt-s"), ReviewOutcome::Accepted { verdict: Verdict::Accept });
    assert_eq!(review_as(&fx, &mut store, &r, "609", "review-1", "gpt-s"), ReviewOutcome::SpotCheck { by: "spot-qa".into() });
}

#[test]
fn no_spot_check_is_due_when_the_checker_shares_the_fixers_family() {
    // claude-qa could never review a Claude fix (D-107), so the accept stands at once.
    let fx = spot_fixture(100, "claude-qa");
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, 0)]);
    assert_eq!(fix(&fx, &mut store, &FakeAdapter::new(vec![good_step("608")]), "608"), FixOutcome::InQa);
    let r = FakeAdapter::new(vec![accept_step("a")]);
    assert_eq!(review_as(&fx, &mut store, &r, "608", "review-1", "gpt-s"), ReviewOutcome::Accepted { verdict: Verdict::Accept });
    assert_eq!(store.accepted_rows().unwrap().len(), 1);
}
