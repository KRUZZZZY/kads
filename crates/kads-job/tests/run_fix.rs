//! Fix sessions on throwaway git repositories, driven by the scripted `FakeAdapter`. No model
//! is called. Every repository, worktree and config lives in a temporary directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_adapters::{
    AccountSpec, AdapterError, Caps, CancelToken, FakeAdapter, FakeStep, Outcome, SessionRequest,
    SessionResult, StopReason, Usage,
};
use kads_core::config::repo::FreshnessCfg;
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, EventKind, UnitKind, UnitStatus, Verdict, WindowKind};
use kads_core::records::{AcceptedRow, QuotaSample, Unit};
use kads_job::ledger::{self, DiagnosticPlan, LedgerKind};
use kads_quota::admit::{choose_account, QuotaView};
use kads_job::run::{run_fix, FixJob, FixOutcome, SessionRunner};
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

/// A repository with one commit on `main`, and a config whose fix base is `main`.
fn fixture() -> Fixture {
    fixture_with(&[])
}

/// One provider and the model the fix lane runs.
const FAILOVER_PROVIDERS: &str = r#"
[[provider]]
name = "anthropic"
adapter = "claude"

[[model]]
id = "claude-a"
provider = "anthropic"
family = "anthropic"
"#;

/// Two logins with one failover edge, personal to work, and a fix lane `fix-1` on personal.
const FAILOVER_ACCOUNTS: &str = r#"
[[account]]
name = "personal"
provider = "anthropic"

[[account]]
name = "work"
provider = "anthropic"

[[failover]]
from = "personal"
to = "work"
"#;

const FAILOVER_LANES: &str = r#"
[[lane]]
name = "fix-1"
kind = "bug"
runner = { model = "claude-a", effort = "medium" }
account = "personal"
tiers = ["bug-easy", "bug", "bug-hard"]
holds_slot_in_review = false
"#;

/// The repository fixture, plus the extra config sources (name, text) given.
fn fixture_with(extra: &[(&str, &str)]) -> Fixture {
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
    for (name, text) in extra {
        if name.ends_with(".toml") {
            sources.insert((*name).to_string(), (*text).to_string());
        } else {
            // A prompt file: the config check reads it from the config directory.
            let path = cfg_dir.join(name);
            fs::create_dir_all(path.parent().expect("parent")).unwrap();
            fs::write(path, text).unwrap();
        }
    }
    let cfg = from_sources(&cfg_dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    Fixture { dir, repo, worktrees, cfg }
}

fn unit_of(id: &str, kind: UnitKind, tier: &str, round: u32) -> Unit {
    let mut u = Unit::new(id, kind, format!("Unit {id}"), t0());
    u.tier = Some(tier.to_string());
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

fn work_account(fx: &Fixture, expect: &str) -> AccountSpec {
    AccountSpec {
        name: "work".to_string(),
        config_dir: fx.dir.path().join("cfg-work"),
        allow_default_dir: false,
        check_config_dir: false,
        identity_command: Vec::new(),
        expect_identity: expect.to_string(),
    }
}

fn fix(
    fx: &Fixture,
    store: &mut Store,
    runner: &FakeAdapter,
    unit: &str,
    account: Option<AccountSpec>,
) -> FixOutcome {
    run_fix(FixJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: "fix-1".to_string(),
        unit: unit.to_string(),
        model: "claude-a".to_string(),
        account,
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_fix failed: {e:#}"))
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

fn diagnostic_plan() -> DiagnosticPlan {
    DiagnosticPlan {
        decision: "retry".to_string(),
        root_cause: "src/lib.txt never changed".to_string(),
        changed_plan: "write the fixed value into src/lib.txt and test it".to_string(),
        why_different: "earlier sessions wrote no commit".to_string(),
        tests: vec!["sh tests/t.sh".to_string()],
        blockers: Vec::new(),
    }
}

#[test]
fn happy_path_reaches_qa_with_a_proven_negctl() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::InQa);

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    assert_eq!(u.round, 1);
    assert_eq!(u.lane.as_deref(), Some("fix-1"));
    assert_eq!(u.branch.as_deref(), Some("bugs/kads-608"));
    assert!(u.data["negctl"]["verdict"]["Proven"].is_object(), "negctl: {}", u.data["negctl"]);
    let resume = u.resume.expect("resume stored");
    assert_eq!(resume.session, "sess-1");
    assert_eq!(resume.model, "claude-a");

    let counts = ledger::counts(&store, "608").unwrap();
    assert_eq!(counts.new_sessions, 1);
    assert_eq!(counts.impl_since_checkpoint, 1);

    let sessions = store.sessions_for_unit("608").unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].state, "done");
    assert!(sessions[0].finished.is_some());
    assert_eq!(runner.calls().len(), 1);
    let starts = store
        .events(&EventFilter { kind: Some(EventKind::SessionStart), ..Default::default() })
        .unwrap();
    assert_eq!(starts.len(), 1);

    let wt = fx.worktrees.join("kads-608");
    assert_eq!(fs::read_to_string(wt.join("src/lib.txt")).unwrap(), "fixed\n");
    assert_eq!(git(&fx.repo, &["rev-list", "--count", "main..bugs/kads-608"]), "1");
}

#[test]
fn limit_is_not_an_attempt_and_leaves_the_unit_unchanged() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let runner = FakeAdapter::new(vec![FakeStep {
        outcome: Some("limit".to_string()),
        until: Some(t0() + Duration::hours(1)),
        ..Default::default()
    }]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "limit".to_string() });

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.round, 0);
    assert_eq!(u.lane, None);
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 0);
    let blocks = store.blocks().unwrap();
    assert!(
        blocks.iter().any(|b| b.account == "work" && b.kind == BlockKind::Limit),
        "limit block for work: {blocks:?}"
    );
}

#[test]
fn no_commit_retries_once_then_climbs_the_ladder_to_defer_and_human() {
    let fx = fixture();
    let mut store = store_with(&[
        unit_of("608", UnitKind::Bug, "bug-easy", 0),
        unit_of("700", UnitKind::Feature, "defer", 1),
    ]);
    // Six bug sessions and one feature session, none of which commits.
    let runner = FakeAdapter::new((0..7).map(|_| FakeStep::default()).collect());

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Retry { round: 1 });
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::Retry);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Escalated { to: "bug".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.tier.as_deref(), Some("bug"));
    assert_eq!(u.escalation_level, 1);
    assert_eq!(u.round, 1, "escalation carries the round count over");

    // Rounds are per rung (D-106): the new rung gets its own retry before it escalates again.
    // Two implementation sessions so far: the diagnostic checkpoint resets the trigger.
    ledger::approve(&store, "608", &diagnostic_plan(), t0()).unwrap().unwrap();
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Retry { round: 2 });
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Escalated { to: "bug-hard".to_string() });

    let second_plan = DiagnosticPlan { changed_plan: "edit src/lib.txt by hand, then run the test".to_string(), ..diagnostic_plan() };
    ledger::approve(&store, "608", &second_plan, t0()).unwrap().unwrap();
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Retry { round: 3 });
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Escalated { to: "defer".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Deferred);
    let history = u.data["escalation_history"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0]["to"], "bug");

    // A feature unit at the top of its ladder goes to the human queue with a Notify event.
    let out = fix(&fx, &mut store, &runner, "700", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Escalated { to: "human".to_string() });
    assert_eq!(store.get_unit("700").unwrap().unwrap().status, UnitStatus::HumanQueue);
    let notes = store
        .events(&EventFilter {
            kind: Some(EventKind::Notify),
            unit: Some("700".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].data["severity"], "pipeline");
}

#[test]
fn missing_report_bounces_at_submit_then_the_next_run_passes_to_qa() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let fix_only = FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
        ],
        commit_message: Some("fix without report".to_string()),
        ..Default::default()
    };
    let report_only = FakeStep {
        files: vec![("reports/cluster-608.md".to_string(), REPORT_FIXED.to_string())],
        commit_message: Some("add report".to_string()),
        ..Default::default()
    };
    let runner = FakeAdapter::new(vec![fix_only, report_only]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Bounced { check: "submit".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Precheck);
    assert_eq!(u.round, 1);
    assert_eq!(u.data["precheck_bounced"], true);
    assert!(u.data["notes"].as_str().unwrap().contains("report"));

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::InQa);
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    assert!(u.data["negctl"]["verdict"]["Proven"].is_object());
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 2);
}

#[test]
fn tests_that_pass_without_the_fix_bounce_at_negctl() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let step = FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), "fixed\n".to_string()),
            ("tests/t.sh".to_string(), "true\n".to_string()),
            ("reports/cluster-608.md".to_string(), REPORT_FIXED.to_string()),
        ],
        commit_message: Some("weak test".to_string()),
        ..Default::default()
    };
    let runner = FakeAdapter::new(vec![step]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Bounced { check: "negctl".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Precheck);
    assert_eq!(u.data["negctl_bounced"], true);
    assert!(u.data["negctl"]["verdict"]["NotProven"].is_object());
}

#[test]
fn account_mismatch_is_not_an_attempt_and_blocks_the_identity() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let step = FakeStep {
        identity: Some("other".to_string()),
        ..good_step("608")
    };
    let runner = FakeAdapter::new(vec![step]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "me")));
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "identity".to_string() });

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.round, 0);
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 0);
    assert_eq!(
        git(&fx.repo, &["rev-parse", "bugs/kads-608"]),
        git(&fx.repo, &["rev-parse", "main"]),
        "no commit was made"
    );
    let blocks = store.blocks().unwrap();
    assert!(
        blocks.iter().any(|b| b.account == "work" && b.kind == BlockKind::Identity),
        "identity block for work: {blocks:?}"
    );
}

#[test]
fn exhausted_budget_holds_the_unit_before_any_session() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    for _ in 0..8 {
        let id = ledger::start(&store, "608", LedgerKind::Implementation, "claude-a", "seed", "seed", t0()).unwrap();
        ledger::finish(&store, id, Some(1.0), false, json!({})).unwrap();
    }
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    match out {
        FixOutcome::Held { status, reason } => {
            assert_eq!(status, UnitStatus::Exhausted);
            assert_eq!(reason, "8 of 8 work sessions used");
        }
        other => panic!("expected Held, got {other:?}"),
    }
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::Exhausted);
    assert!(runner.calls().is_empty(), "no session may start");
}

#[test]
fn a_second_run_reuses_the_worktree_and_keeps_earlier_commits() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let second = FakeStep {
        files: vec![("src/extra.txt".to_string(), "more\n".to_string())],
        commit_message: Some("more work".to_string()),
        ..Default::default()
    };
    let runner = FakeAdapter::new(vec![good_step("608"), second]);

    assert_eq!(fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, ""))), FixOutcome::InQa);
    store
        .set_status("608", UnitStatus::Rework, "reviewer asked for more", "test", t0())
        .unwrap();

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::InQa);

    let wt = fx.worktrees.join("kads-608");
    assert!(wt.join("src/extra.txt").exists());
    assert_eq!(fs::read_to_string(wt.join("src/lib.txt")).unwrap(), "fixed\n");
    assert_eq!(git(&wt, &["rev-list", "--count", "main..HEAD"]), "2");
    assert_eq!(git(&fx.repo, &["rev-list", "--count", "main..bugs/kads-608"]), "2");
    assert_eq!(store.get_unit("608").unwrap().unwrap().round, 2);
}

/// A runner whose only session is stopped by a request cap, after writing nothing.
struct CappedRunner;

impl SessionRunner for CappedRunner {
    fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        Ok(SessionResult {
            outcome: Outcome::Killed {
                reason: StopReason::RequestCap { cap: 3 },
            },
            usage: Usage::default(),
            session_id: None,
            text: String::new(),
            log_path: req.run_dir.join("session.log"),
            started: t0(),
            finished: t0(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "capped".to_string()
    }
}

#[test]
fn a_request_cap_is_a_counted_attempt_and_rests_no_model() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);

    let out = run_fix(FixJob {
        cfg: &fx.cfg,
        store: &mut store,
        runner: &CappedRunner,
        runs_root: fx.dir.path().join("runs"),
        lane: "fix-1".to_string(),
        unit: "608".to_string(),
        model: "claude-a".to_string(),
        account: Some(work_account(&fx, "")),
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap();

    assert_eq!(out, FixOutcome::Retry { round: 1 }, "no commit: a counted retry");
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 1, "the capped session counts");
    assert!(store.rests().unwrap().is_empty(), "a cap is not provider trouble: no rest");
    assert!(store.blocks().unwrap().is_empty(), "and no account block");
}

#[test]
fn pipeline_child_at_fix_waiting_ends_at_review_waiting_after_run_fix() {
    // D-51: a pipeline unit's position follows its status through a builtin engine. The child
    // is at fix:waiting; run_fix claims it (fix:running) and its InQa status is review:waiting.
    use kads_core::model::StepState;
    let fx = fixture();
    let mut child = unit_of("608", UnitKind::Bug, "bug-easy", 0);
    child.pipeline = Some("classic".to_string());
    child.step = Some("fix".to_string());
    child.state = Some(StepState::Waiting);
    let mut store = store_with(&[child, unit_of("609", UnitKind::Bug, "bug-easy", 0)]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::InQa);
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::InQa);
    assert_eq!((u.step.as_deref(), u.state), (Some("review"), Some(StepState::Waiting)));

    // A classic unit (no step) stays classic: no position is written.
    let classic = store.get_unit("609").unwrap().unwrap();
    assert_eq!((classic.step, classic.state), (None, None));
}

/// A run folder file of every run under the runs root, joined.
fn run_files_text(fx: &Fixture, name: &str) -> String {
    let mut out = String::new();
    let Ok(dirs) = fs::read_dir(fx.dir.path().join("runs")) else {
        return out;
    };
    for entry in dirs.flatten() {
        if let Ok(text) = fs::read_to_string(entry.path().join(name)) {
            out.push_str(&text);
        }
    }
    out
}

#[test]
fn a_role_prompt_is_recorded_by_its_files_and_its_adapter_prompt_is_appended() {
    // The fake adapter's name is "fake", so the role's `fake` entry applies to this session (D-61).
    let fx = fixture_with(&[
        (
            "roles.toml",
            "[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"builtin:fix\"\nprompt = \"prompts/fix.md\"\n\
             prompt_by_adapter = { fake = [\"prompts/note.md\"] }\n",
        ),
        ("pipeline.toml", "[pipeline]\nname = \"test\"\nentry = [\"fix\"]\n\n[[step]]\nname = \"fix\"\nrole = \"fix\"\n\
             next = { pass = \"complete\", fail = \"complete\", escalate = \"complete\", hold = \"complete\" }\n"),
        ("prompts/fix.md", "FIX BRIEF for {{ brief.unit_id }}"),
        ("prompts/note.md", "NOTE for the fake adapter"),
    ]);
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::InQa);

    let brief = run_files_text(&fx, "brief.md");
    assert_eq!(brief, "FIX BRIEF for 608\n\nNOTE for the fake adapter");
    let record = run_files_text(&fx, "fix-template.md");
    assert_eq!(
        record,
        "# Prompt files the brief was composed from (role `fix`)\n\n- prompts/fix.md\n- prompts/note.md\n"
    );
}

/// The brief text of every run folder under the runs root, joined.
fn briefs_text(fx: &Fixture) -> String {
    let mut out = String::new();
    let Ok(dirs) = fs::read_dir(fx.dir.path().join("runs")) else {
        return out;
    };
    for entry in dirs.flatten() {
        if let Ok(text) = fs::read_to_string(entry.path().join("brief.md")) {
            out.push_str(&text);
        }
    }
    out
}

fn account(name: &str, fx: &Fixture) -> AccountSpec {
    AccountSpec {
        name: name.to_string(),
        config_dir: fx.dir.path().join(format!("cfg-{name}")),
        allow_default_dir: false,
        check_config_dir: false,
        identity_command: Vec::new(),
        expect_identity: String::new(),
    }
}

/// D-02 / D-130: a start through the personal->work edge records work on the unit
/// (`failover_account`, history). The rework's account is chosen afresh: with personal healthy
/// again it goes back to personal. A start on the lane's own account records nothing.
#[test]
fn a_start_through_a_failover_edge_records_the_target_and_the_rework_returns_to_the_lane_account() {
    let fx = fixture_with(&[("providers.toml", FAILOVER_PROVIDERS), ("accounts.toml", FAILOVER_ACCOUNTS), ("lanes.toml", FAILOVER_LANES)]);
    let mut store = store_with(&[
        unit_of("608", UnitKind::Bug, "bug-easy", 0),
        unit_of("700", UnitKind::Bug, "bug-easy", 0),
    ]);
    let runner = FakeAdapter::new(vec![FakeStep::default(), good_step("608"), good_step("700")]);

    // No commit: a counted retry, the unit goes back to the queue, with work recorded.
    let out = fix(&fx, &mut store, &runner, "608", Some(account("work", &fx)));
    assert_eq!(out, FixOutcome::Retry { round: 1 });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.failover_account.as_deref(), Some("work"));

    // Personal is healthy again, so the rework starts on personal (D-130), not on work.
    for name in ["personal", "work"] {
        store
            .insert_sample(&QuotaSample {
                account: name.to_string(),
                window: WindowKind::FiveHour,
                used_pct: 10.0,
                resets_at: Some(t0() + Duration::hours(5)),
                observed_at: t0(),
                source: "test".to_string(),
            })
            .unwrap();
    }
    let view = QuotaView::load(&store).unwrap();
    let choice = choose_account(&fx.cfg, &view, "personal", false, t0());
    assert_eq!(choice.account, "personal", "the rework goes back to the lane's account");
    assert!(!choice.via_failover);
    assert!(choice.primary_admit.is_ok(), "the lane's account is healthy");

    let out = fix(&fx, &mut store, &runner, "608", Some(account("personal", &fx)));
    assert_eq!(out, FixOutcome::InQa);
    // The record stays as history; nothing consults it.
    assert_eq!(store.get_unit("608").unwrap().unwrap().failover_account.as_deref(), Some("work"));

    // A start on the lane's own account is not a failover: nothing is recorded.
    let out = fix(&fx, &mut store, &runner, "700", Some(account("personal", &fx)));
    assert_eq!(out, FixOutcome::InQa);
    assert_eq!(store.get_unit("700").unwrap().unwrap().failover_account, None);
}

/// Python test_freshen.py, "clean merge OK": a reused fix branch gets the fix base merged in, and
/// no conflict note is written.
#[test]
fn py_freshen_clean_merge_ok() {
    let fx = fixture();
    git(&fx.repo, &["branch", "bugs/kads-608", "main"]);
    fs::write(fx.repo.join("src/other.txt"), "moved on\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "-m", "base moves"]);
    let mut unit = unit_of("608", UnitKind::Bug, "bug-easy", 0);
    unit.branch = Some("bugs/kads-608".to_string());
    let mut store = store_with(&[unit]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::InQa);
    git(&fx.repo, &["merge-base", "--is-ancestor", "main", "bugs/kads-608"]);
    assert!(!briefs_text(&fx).contains("could not be merged"), "no freshen note on a clean merge");
}

/// Python test_freshen.py, "conflict left for session OK": a conflicting fix base is aborted, the
/// branch head and the worktree are left as they were, and the session is told in its brief.
#[test]
fn py_freshen_conflict_left_for_session_ok() {
    let fx = fixture();
    git(&fx.repo, &["branch", "bugs/kads-608", "main"]);
    git(&fx.repo, &["switch", "-q", "bugs/kads-608"]);
    fs::write(fx.repo.join("src/lib.txt"), "fix v2\n").unwrap();
    git(&fx.repo, &["commit", "-qam", "rework"]);
    git(&fx.repo, &["switch", "-q", "main"]);
    fs::write(fx.repo.join("src/lib.txt"), "train edits\n").unwrap();
    git(&fx.repo, &["commit", "-qam", "train edits lib"]);
    let before = git(&fx.repo, &["rev-parse", "bugs/kads-608"]);
    let mut unit = unit_of("608", UnitKind::Bug, "bug-easy", 0);
    unit.branch = Some("bugs/kads-608".to_string());
    let mut store = store_with(&[unit]);
    let runner = FakeAdapter::new(vec![FakeStep::default()]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Retry { round: 1 });
    assert_eq!(git(&fx.repo, &["rev-parse", "bugs/kads-608"]), before, "HEAD unchanged");
    let wt = fx.worktrees.join("kads-608");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "", "tree clean after the aborted merge");
    assert!(
        briefs_text(&fx).contains("fix base could not be merged cleanly"),
        "the session is told in its brief"
    );
}

/// Python test_freshen.py, "integration items skipped": an integration unit on a reused branch is
/// not merged with the moved fix base.
#[test]
fn py_freshen_integration_items_skipped() {
    let fx = fixture();
    git(&fx.repo, &["branch", "bugs/kads-608", "main"]);
    fs::write(fx.repo.join("src/other.txt"), "moved on\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "-m", "base moves"]);
    let mut unit = unit_of("608", UnitKind::Integration, "bug-easy", 0);
    unit.branch = Some("bugs/kads-608".to_string());
    let mut store = store_with(&[unit]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    let base_in_branch = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", "main", "bugs/kads-608"])
        .current_dir(&fx.repo)
        .status()
        .unwrap()
        .success();
    assert!(!base_in_branch, "the fix base must not be merged into an integration branch");
    assert!(!briefs_text(&fx).contains("could not be merged"));
}

/// A fix the train already merged into `main`, and one more commit on the branch after the merge.
/// The accepted row names the merged head. Returns the store with that row and the unit.
fn merged_by_train_fixture(fx: &Fixture) -> Store {
    git(&fx.repo, &["branch", "bugs/kads-608", "main"]);
    git(&fx.repo, &["switch", "-q", "bugs/kads-608"]);
    fs::write(fx.repo.join("src/fix.txt"), "fix\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "-m", "fix"]);
    let merged_head = git(&fx.repo, &["rev-parse", "HEAD"]);
    git(&fx.repo, &["switch", "-q", "main"]);
    git(&fx.repo, &["merge", "-q", "--no-ff", "-m", "train: merge bugs/kads-608", "bugs/kads-608"]);
    git(&fx.repo, &["switch", "-q", "bugs/kads-608"]);
    fs::write(fx.repo.join("src/more.txt"), "more\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "-m", "more"]);
    git(&fx.repo, &["switch", "-q", "main"]);
    let mut unit = unit_of("608", UnitKind::Bug, "bug-easy", 0);
    unit.branch = Some("bugs/kads-608".to_string());
    let store = store_with(&[unit]);
    store
        .add_accepted(&AcceptedRow {
            unit: "608".to_string(),
            branch: "bugs/kads-608".to_string(),
            head: merged_head,
            verdict: Verdict::Accept,
            title: "fix".to_string(),
            reviewer: "luna".to_string(),
            kind: UnitKind::Bug,
            ci: false,
            at: t0(),
            batch_of: None,
        })
        .unwrap();
    store
}

fn is_ancestor(repo: &Path, a: &str, b: &str) -> bool {
    Command::new("git")
        .args(["merge-base", "--is-ancestor", a, b])
        .current_dir(repo)
        .status()
        .unwrap()
        .success()
}

/// Python test_freshen.py, "previously merged branch skipped" (with `[train] freshen_skip_merged` on): a
/// branch a train already merged is not freshened again, so the fix base is not merged into it.
#[test]
fn py_freshen_previously_merged_skipped() {
    let mut fx = fixture();
    fx.cfg.repo.train.freshen_skip_merged = true;
    let mut store = merged_by_train_fixture(&fx);
    let before = git(&fx.repo, &["rev-parse", "bugs/kads-608"]);
    let runner = FakeAdapter::new(vec![FakeStep::default()]);

    fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(git(&fx.repo, &["rev-parse", "bugs/kads-608"]), before, "HEAD unchanged: no freshen merge");
    assert!(!is_ancestor(&fx.repo, "main", "bugs/kads-608"), "the fix base is not merged into the branch");
    assert!(!briefs_text(&fx).contains("could not be merged"));
}

/// The same branch with the knob absent: the fix base is merged in as before (absent = no change).
#[test]
fn py_freshen_previously_merged_needs_the_knob() {
    let fx = fixture();
    let mut store = merged_by_train_fixture(&fx);
    let runner = FakeAdapter::new(vec![FakeStep::default()]);

    fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert!(is_ancestor(&fx.repo, "main", "bugs/kads-608"), "without the knob the base is merged in");
}

/// `freshen_skip_merged` is independent of `[train.freshness]`: the forecast on, the skip off, and the
/// already merged branch is freshened as before (D-70).
#[test]
fn py_freshen_skip_is_independent_of_the_freshness_table() {
    let mut fx = fixture();
    fx.cfg.repo.train.freshness = Some(FreshnessCfg { enabled: true, ..FreshnessCfg::default() });
    let mut store = merged_by_train_fixture(&fx);
    let runner = FakeAdapter::new(vec![FakeStep::default()]);

    fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert!(is_ancestor(&fx.repo, "main", "bugs/kads-608"), "[train.freshness] alone does not skip the merge");
}

// Python: test_outage_requeues_same_identity_and_round_with_dirty_tree_preserved. A transient
// outage is not an attempt: the unit returns to its status with the same round and resume, no
// account is blocked, and the dirty tree the session left is not stashed or reset.
#[test]
fn a_transient_outage_keeps_round_resume_and_the_dirty_tree() {
    let fx = fixture();
    let mut unit = unit_of("608", UnitKind::Bug, "bug-easy", 4);
    unit.account_pin = Some("work".to_string());
    unit.resume = Some(kads_core::records::ResumeRef {
        adapter: "fake".to_string(),
        session: "old-session".to_string(),
        model: "claude-a".to_string(),
        account: Some("work".to_string()),
        context_tokens: None,
    });
    let mut store = store_with(&[unit]);
    let runner = FakeAdapter::new(vec![FakeStep {
        outcome: Some("transient".to_string()),
        files: vec![("src/dirty.txt".to_string(), "uncommitted fix\n".to_string())],
        ..Default::default()
    }]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "transient".to_string() });

    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.round, 4, "the round is kept");
    assert_eq!(u.resume.as_ref().map(|r| r.session.as_str()), Some("old-session"), "the resume is kept");
    assert_eq!(u.account_pin.as_deref(), Some("work"), "the account is kept");
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 0);
    assert!(store.blocks().unwrap().is_empty(), "no account is blocked by provider trouble");
    assert!(
        store.rests().unwrap().iter().any(|r| r.target == "claude-a"),
        "the model rests instead"
    );
    let wt = fx.worktrees.join("kads-608");
    assert_eq!(fs::read_to_string(wt.join("src/dirty.txt")).unwrap(), "uncommitted fix\n");
}

/// A fixture whose fix base is gone, so the worktree for a unit cannot be made.
fn fixture_without_fix_base() -> Fixture {
    let fx = fixture();
    git(&fx.repo, &["update-ref", "-d", "refs/heads/main"]);
    fx
}

// Python: test_workflow.py::test_build_block_preserves_job_and_round. A tree-prep failure holds the
// unit as blocked-build, keeps its round, and records no implementation session.
#[test]
fn a_worktree_failure_holds_blocked_build_keeps_the_round_and_counts_no_session() {
    let fx = fixture_without_fix_base();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 2)]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    match out {
        FixOutcome::Held { status, reason } => {
            assert_eq!(status, UnitStatus::BlockedBuild);
            assert!(reason.starts_with("worktree failed"), "{reason}");
        }
        other => panic!("expected Held, got {other:?}"),
    }
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::BlockedBuild);
    assert_eq!(u.round, 2, "the round is kept");
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 0, "no session is counted");
    assert!(runner.calls().is_empty(), "no session starts");
}

// Python: test_workflow.py::test_controller_setup_failure_does_not_escalate_models. The same
// tree-prep failure never climbs the ladder: tier and escalation stay as they were.
#[test]
fn a_worktree_failure_never_escalates_the_ladder() {
    let fx = fixture_without_fix_base();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 4)]);
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert!(matches!(out, FixOutcome::Held { status: UnitStatus::BlockedBuild, .. }), "{out:?}");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.tier.as_deref(), Some("bug-easy"));
    assert_eq!(u.escalation_level, 0);
    assert!(u.data.get("escalation_history").is_none(), "{:?}", u.data);
    assert_eq!(u.round, 4, "the round is kept");
    assert!(runner.calls().is_empty());
}

// Python: test_workflow.py::test_admission_requires_diagnosis_before_third_implementation. After two
// implementation attempts with no diagnostic, the third run asks for a diagnostic and starts no session.
#[test]
fn a_third_implementation_waits_for_a_diagnostic_and_starts_no_session() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 2)]);
    for _ in 0..2 {
        let id = ledger::start(&store, "608", LedgerKind::Implementation, "claude-a", "seed", "seed", t0()).unwrap();
        ledger::finish(&store, id, Some(1.0), false, json!({})).unwrap();
    }
    let runner = FakeAdapter::new(vec![good_step("608")]);

    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::DiagnosticNeeded);
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.data["needs_diagnostic"], true);
    assert_eq!(u.status, UnitStatus::Queued, "the unit is restored, not fixing");
    assert_eq!(ledger::counts(&store, "608").unwrap().new_sessions, 2, "no new session");
    assert!(runner.calls().is_empty(), "no fix session starts");
}

// ---- stream/harness: fail-safe endings of a harness ------------------------------------------------
// Each ending must leave the unit queued (never lost) and say why: a rested lane or model, or a blocked
// account with the reason `kads why` shows.

/// A runner whose one session ends as scripted: an adapter error, or a finished session with `outcome`.
struct EndingRunner {
    ending: std::sync::Mutex<Option<Result<Outcome, AdapterError>>>,
}

impl EndingRunner {
    fn new(ending: Result<Outcome, AdapterError>) -> Self {
        EndingRunner { ending: std::sync::Mutex::new(Some(ending)) }
    }
}

impl SessionRunner for EndingRunner {
    fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        let ending = self.ending.lock().unwrap().take().expect("one session");
        let outcome = ending?;
        Ok(SessionResult {
            outcome,
            usage: Usage::default(),
            session_id: None,
            text: String::new(),
            log_path: req.run_dir.join("session.log"),
            started: t0(),
            finished: t0(),
            account_proof: None,
        })
    }

    fn name(&self) -> String {
        "ending".to_string()
    }
}

fn fix_with(fx: &Fixture, store: &mut Store, runner: &dyn SessionRunner, unit: &str) -> FixOutcome {
    run_fix(FixJob {
        cfg: &fx.cfg,
        store,
        runner,
        runs_root: fx.dir.path().join("runs"),
        lane: "fix-1".to_string(),
        unit: unit.to_string(),
        model: "claude-a".to_string(),
        account: Some(work_account(fx, "")),
        caps: Caps::default(),
        now: t0(),
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_fix failed: {e:#}"))
}

#[test]
fn a_harness_that_cannot_start_rests_the_lane_and_returns_the_unit() {
    // With the lane `fix-1` defined, so the driver error can rest the lane.
    let fx = fixture_with(&[("providers.toml", FAILOVER_PROVIDERS), ("accounts.toml", FAILOVER_ACCOUNTS), ("lanes.toml", FAILOVER_LANES)]);
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 2)]);
    let runner = EndingRunner::new(Err(AdapterError::Spawn("claude: No such file or directory (os error 2)".into())));
    let out = fix_with(&fx, &mut store, &runner, "608");
    assert!(matches!(&out, FixOutcome::DriverError { reason } if reason.contains("No such file")), "{out:?}");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued, "the unit goes back to the queue");
    assert_eq!(u.round, 2, "not an attempt");
    // stream/rest: a driver error is the lane's own failure, so the lane rests (with the reason)
    // and the model stays free for every other lane.
    let rests = store.rests().unwrap();
    assert!(
        rests.iter().any(|r| r.target == "lane:fix-1" && r.reason.contains("No such file")),
        "the lane rests with the reason: {rests:?}"
    );
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "the model does not rest: {rests:?}");
    assert!(store.blocks().unwrap().is_empty(), "a broken harness blocks no account");
}

#[test]
fn a_refused_login_blocks_the_account_with_its_reason_and_returns_the_unit() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 1)]);
    let runner = EndingRunner::new(Err(AdapterError::AccountMismatch(
        "account work: login refused: OAuth token has expired. Please run /login".into(),
    )));
    let out = fix_with(&fx, &mut store, &runner, "608");
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "identity".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.round, 1);
    let blocks = store.blocks().unwrap();
    assert!(
        blocks.iter().any(|b| b.account == "work" && b.kind == BlockKind::Identity && b.reason.contains("OAuth token has expired")),
        "the account is blocked with the CLI's reason: {blocks:?}"
    );
}

#[test]
fn a_session_past_its_wall_limit_is_not_an_attempt_and_rests_the_model() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let runner = EndingRunner::new(Ok(Outcome::Stalled { reason: StopReason::WallTimeout { secs: 10800 } }));
    let out = fix_with(&fx, &mut store, &runner, "608");
    assert!(matches!(&out, FixOutcome::NotAnAttempt { .. }), "{out:?}");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Queued);
    assert_eq!(u.round, 0);
    assert!(
        store.rests().unwrap().iter().any(|r| r.target == "claude-a" && r.reason.contains("WallTimeout")),
        "the model rests: {:?}",
        store.rests().unwrap()
    );
}

/// D-175: one silent session is killed and does not count, but it rests nothing: the other lanes on
/// the model keep running. Repeated stalls rest the model (`rest_scope::stall`, unit tests in run.rs).
#[test]
fn one_stalled_session_is_not_an_attempt_and_rests_nothing() {
    for reason in [StopReason::Quiet { secs: 1500 }, StopReason::FirstEventTimeout { secs: 240 }] {
        let fx = fixture();
        let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 1)]);
        let runner = EndingRunner::new(Ok(Outcome::Stalled { reason: reason.clone() }));
        let out = fix_with(&fx, &mut store, &runner, "608");
        assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "killed".to_string() }, "{reason:?}");
        let u = store.get_unit("608").unwrap().unwrap();
        assert_eq!((u.status, u.round), (UnitStatus::Queued, 1), "back to the queue, no round spent");
        assert_eq!(store.rests().unwrap(), Vec::new(), "{reason:?}: no model or lane rest");
    }
}

/// D-175: `stall_rest_after` and `stall_window_s` are read from providers.toml; the model rests for
/// the provider's `rest_s` once that many stalls fall within the window.
#[test]
fn repeated_stalls_rest_the_model_for_the_providers_rest_s() {
    let providers = FAILOVER_PROVIDERS.replacen(
        "adapter = \"claude\"\n",
        "adapter = \"claude\"\nrest_s = 1200\nlimited_rest_s = 7200\nstall_rest_after = 2\nstall_window_s = 300\n",
        1,
    );
    let fx = fixture_with(&[("providers.toml", &providers), ("accounts.toml", FAILOVER_ACCOUNTS), ("lanes.toml", TWO_LANES)]);
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0), unit_of("700", UnitKind::Bug, "bug-easy", 0)]);
    let quiet = || Ok(Outcome::Stalled { reason: StopReason::Quiet { secs: 1500 } });
    // EndingRunner's sessions end at t0 whatever the job's start; the window is measured on that.
    fix_on(&fx, &mut store, quiet(), "608", "fix-1", t0() - Duration::minutes(30));
    assert!(store.rests().unwrap().is_empty(), "{:?}", store.rests().unwrap());
    fix_on(&fx, &mut store, quiet(), "700", "fix-2", t0() - Duration::minutes(30));
    let rests = store.rests().unwrap();
    assert_eq!(rests.len(), 1, "{rests:?}");
    assert_eq!(rests[0].target, "claude-a");
    assert_eq!(rests[0].until, t0() + Duration::seconds(1200), "rest_s from the stall, not limited_rest_s: {rests:?}");
}

#[test]
fn an_unknown_model_id_refused_by_the_cli_rests_the_model_with_the_cli_words() {
    let fx = fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let words = "exited rc=1 with no tokens within 1s: There's an issue with the selected model (claude-nope).";
    let runner = EndingRunner::new(Ok(Outcome::Refused { reason: words.into(), until: None }));
    let out = fix_with(&fx, &mut store, &runner, "608");
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "refused".to_string() });
    assert_eq!(store.get_unit("608").unwrap().unwrap().status, UnitStatus::Queued);
    assert!(
        store.rests().unwrap().iter().any(|r| r.target == "claude-a" && r.reason.contains("selected model")),
        "the model rests with the CLI's words: {:?}",
        store.rests().unwrap()
    );
}

// ---- stream/rest: a refused session rests at the scope it is about ----------------------------------

/// Two fix lanes on the same model and account.
const TWO_LANES: &str = r#"
[[lane]]
name = "fix-1"
kind = "bug"
runner = { model = "claude-a", effort = "medium" }
account = "personal"
tiers = ["bug-easy", "bug", "bug-hard"]
holds_slot_in_review = false

[[lane]]
name = "fix-2"
kind = "bug"
runner = { model = "claude-a", effort = "medium" }
account = "personal"
tiers = ["bug-easy", "bug", "bug-hard"]
holds_slot_in_review = false
"#;

fn two_lane_fixture() -> Fixture {
    fixture_with(&[("providers.toml", FAILOVER_PROVIDERS), ("accounts.toml", FAILOVER_ACCOUNTS), ("lanes.toml", TWO_LANES)])
}

/// One session on `lane` at `now`, ending as `ending`.
fn fix_on(fx: &Fixture, store: &mut Store, ending: Result<Outcome, AdapterError>, unit: &str, lane: &str, now: DateTime<Utc>) -> FixOutcome {
    let runner = EndingRunner::new(ending);
    run_fix(FixJob {
        cfg: &fx.cfg,
        store,
        runner: &runner,
        runs_root: fx.dir.path().join("runs"),
        lane: lane.to_string(),
        unit: unit.to_string(),
        model: "claude-a".to_string(),
        account: Some(work_account(fx, "")),
        caps: Caps::default(),
        now,
        cancel: CancelToken::default(),
    })
    .unwrap_or_else(|e| panic!("run_fix failed: {e:#}"))
}

fn refused(words: &str) -> Result<Outcome, AdapterError> {
    Ok(Outcome::Refused { reason: words.to_string(), until: None })
}

/// The dispatcher's plan over the store at `now`, with room on the machine.
fn plan_at(fx: &Fixture, store: &Store, now: DateTime<Utc>) -> kads_dispatch::Plan {
    let res = kads_dispatch::Resources { ram_avail_gb: Some(256.0), disk_free_gb: Some(4096.0), gaming: false, ..Default::default() };
    let w = kads_dispatch::World::load(store, now, res).unwrap();
    kads_dispatch::evaluate(&fx.cfg, &w)
}

fn gate_of(plan: &kads_dispatch::Plan, lane: &str) -> (String, String) {
    let r = plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for {lane}: {plan:?}"));
    (r.gate.clone(), r.reason.clone())
}

#[test]
fn one_lanes_jail_failure_rests_that_lane_only_and_the_other_lane_on_the_model_still_starts() {
    let fx = two_lane_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0), unit_of("700", UnitKind::Bug, "bug-easy", 0)]);
    let jail = "exited rc=1 with no tokens within 0s: bwrap: Can't find source path /home/x/.patrol: No such file or directory";
    let out = fix_on(&fx, &mut store, refused(jail), "608", "fix-1", t0());
    assert_eq!(out, FixOutcome::NotAnAttempt { outcome: "refused".to_string() });

    let rests = store.rests().unwrap();
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "the model does not rest: {rests:?}");
    let lane = rests.iter().find(|r| r.target == "lane:fix-1").unwrap_or_else(|| panic!("the lane rests: {rests:?}"));
    assert!(lane.reason.contains("jail") && lane.reason.contains("bwrap"), "the rest names the cause: {}", lane.reason);

    // `kads why`: fix-1 holds at lane_resting naming the jail; fix-2 on the same model starts.
    let plan = plan_at(&fx, &store, t0() + Duration::minutes(1));
    let (gate, reason) = gate_of(&plan, "fix-1");
    assert_eq!(gate, "lane_resting", "{plan:?}");
    assert!(reason.contains("jail"), "why names the cause: {reason}");
    assert!(plan.starts.iter().any(|s| s.lane == "fix-2"), "fix-2 is dispatchable: {plan:?}");
    assert!(!plan.starts.iter().any(|s| s.lane == "fix-1"), "{plan:?}");
}

#[test]
fn a_plan_limit_still_blocks_the_account_and_a_provider_refusal_still_rests_the_model() {
    let fx = two_lane_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0), unit_of("700", UnitKind::Bug, "bug-easy", 0)]);
    let limit = Ok(Outcome::Limit {
        reason: "You've hit your usage limit".to_string(),
        until: Some(t0() + Duration::hours(3)),
        window: Some(WindowKind::FiveHour),
    });
    fix_on(&fx, &mut store, limit, "608", "fix-1", t0());
    let blocks = store.blocks().unwrap();
    assert!(blocks.iter().any(|b| b.account == "work" && b.kind == BlockKind::Limit), "the account is blocked: {blocks:?}");
    assert!(!store.rests().unwrap().iter().any(|r| r.target.starts_with("lane:")), "a limit is not the lane's fault");

    // A refusal whose words name the provider (a rate limit) rests the model for every lane.
    fix_on(&fx, &mut store, refused("exited rc=1 with no tokens within 0s: API Error: 429 rate limit exceeded"), "700", "fix-2", t0());
    let rests = store.rests().unwrap();
    assert!(rests.iter().any(|r| r.target == "claude-a" && r.reason.contains("429")), "the model rests: {rests:?}");
    assert!(!rests.iter().any(|r| r.target.starts_with("lane:")), "{rests:?}");
}

#[test]
fn an_ambiguous_refusal_rests_the_lane_and_escalates_to_the_model_only_when_enough_lanes_refuse() {
    let fx = two_lane_fixture();
    assert_eq!(fx.cfg.policy.reliability.refusal.escalate_lanes, 2, "default N");
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0), unit_of("700", UnitKind::Bug, "bug-easy", 0)]);
    let silent = "exited rc=1 with no tokens within 0s";

    // One lane: the lane rests, the model does not.
    fix_on(&fx, &mut store, refused(silent), "608", "fix-1", t0());
    let rests = store.rests().unwrap();
    assert!(rests.iter().any(|r| r.target == "lane:fix-1"), "{rests:?}");
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "one lane is not enough: {rests:?}");

    // The same lane again: still one lane, so no model rest; its rest grows (back-off).
    let first = rests.iter().find(|r| r.target == "lane:fix-1").unwrap().until;
    fix_on(&fx, &mut store, refused(silent), "608", "fix-1", t0() + Duration::minutes(11));
    let rests = store.rests().unwrap();
    let second = rests.iter().find(|r| r.target == "lane:fix-1").unwrap().until;
    assert_eq!(first - t0(), Duration::minutes(10), "first rest is lane_rest_s");
    assert_eq!(second - (t0() + Duration::minutes(11)), Duration::minutes(20), "second failure in a row doubles it");
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "the same lane twice is one lane: {rests:?}");

    // A second, different lane within the window: the model rests for every lane, naming both.
    fix_on(&fx, &mut store, refused(silent), "700", "fix-2", t0() + Duration::minutes(30));
    let rests = store.rests().unwrap();
    let model = rests.iter().find(|r| r.target == "claude-a").unwrap_or_else(|| panic!("escalated: {rests:?}"));
    assert!(model.reason.contains("fix-1") && model.reason.contains("fix-2"), "{}", model.reason);
}

#[test]
fn ambiguous_refusals_outside_the_window_do_not_escalate() {
    let fx = two_lane_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0), unit_of("700", UnitKind::Bug, "bug-easy", 0)]);
    let silent = "exited rc=1 with no tokens within 0s";
    fix_on(&fx, &mut store, refused(silent), "608", "fix-1", t0());
    fix_on(&fx, &mut store, refused(silent), "700", "fix-2", t0() + Duration::minutes(61));
    let rests = store.rests().unwrap();
    assert!(!rests.iter().any(|r| r.target == "claude-a"), "an hour apart is not the same failure: {rests:?}");
    assert!(rests.iter().any(|r| r.target == "lane:fix-2"), "{rests:?}");
}

#[test]
fn the_lane_back_off_matches_health_and_is_capped() {
    use kads_job::rest_scope::{classify, lane_rest_secs, Scope};
    let cfg = &two_lane_fixture().cfg;
    // 1, 2, 3 failed starts in a row: 10m, 20m, 40m; health goes red at 3 (FAILED_STARTS).
    assert_eq!(lane_rest_secs(cfg, 1), 600);
    assert_eq!(lane_rest_secs(cfg, 2), 1200);
    assert_eq!(lane_rest_secs(cfg, 3), 2400);
    assert_eq!(lane_rest_secs(cfg, 10), 14_400, "capped at lane_rest_max_s");
    // The words decide the scope.
    assert_eq!(classify("exited rc=1 with no tokens within 1s: There's an issue with the selected model (x)."), Scope::Model);
    assert_eq!(classify("exited rc=1 with no tokens within 1s: OAuth token has expired. Please run /login"), Scope::Model);
    assert!(matches!(classify("exited rc=2 with no tokens within 0s: error: unexpected argument '--foo' found"), Scope::Lane { .. }));
    assert!(matches!(classify("exited rc=1 with no tokens within 0s: prompt file roles/patrol.md not found"), Scope::Lane { .. }));
    assert_eq!(classify("exited rc=1 with no tokens within 0s"), Scope::Ambiguous);
}

// ---- STRUCTURE.md items a and c: proof manifest, and no review for a unit that fails a check ----

#[test]
fn a_result_without_its_proof_manifest_is_bounced_by_the_check_not_sent_to_review() {
    let mut fx = fixture();
    fx.cfg.repo.proof.enabled = true;
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    let runner = FakeAdapter::new(vec![good_step("608")]);
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Bounced { check: "submit".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Precheck);
    assert!(u.data["notes"].as_str().unwrap().contains("proof fits the claim"), "{}", u.data["notes"]);
    assert_eq!(u.data["proof"]["ok"], false);
    assert_eq!(u.data["proof"]["needed"][0], "regression-test");
}

#[test]
fn with_escalate_a_unit_that_keeps_failing_a_check_moves_up_and_never_reaches_review() {
    let mut fx = fixture();
    fx.cfg.policy.checks.on_repeat_failure = "escalate".to_string();
    fx.cfg.policy.checks.max_bounces = 1;
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0)]);
    // Neither attempt writes the report the submit check asks for.
    let no_report = |n: u32| FakeStep {
        files: vec![
            ("src/lib.txt".to_string(), format!("fixed {n}\n")),
            ("tests/t.sh".to_string(), "grep -q fixed src/lib.txt\n".to_string()),
        ],
        commit_message: Some("fix without report".to_string()),
        ..Default::default()
    };
    let runner = FakeAdapter::new(vec![no_report(1), no_report(2)]);
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Bounced { check: "submit".to_string() });
    let out = fix(&fx, &mut store, &runner, "608", Some(work_account(&fx, "")));
    assert_eq!(out, FixOutcome::Escalated { to: "bug".to_string() });
    let u = store.get_unit("608").unwrap().unwrap();
    assert_ne!(u.status, UnitStatus::InQa);
    assert!(u.data["notes"].as_str().unwrap().contains("not sent to review"));
    let gates = store
        .events(&EventFilter { kind: Some(EventKind::Gate), unit: Some("608".to_string()), ..Default::default() })
        .unwrap();
    assert_eq!(gates.iter().filter(|e| e.actor == "check").count(), 2, "one event per failed check, for the prevention job");
}

/// D-111 (superseding D-98's account rest): a 429 from a session is transient. It rests the model, not
/// the account, for a full-jitter draw below 10 minutes, then below 20 on the next 429 within the hour.
#[test]
fn a_rate_limit_rests_the_model_briefly_with_jittered_backoff() {
    let fx = two_lane_fixture();
    let mut store = store_with(&[unit_of("608", UnitKind::Bug, "bug-easy", 0), unit_of("700", UnitKind::Bug, "bug-easy", 0)]);
    let rate = || {
        Ok(Outcome::Limit { reason: "API error 429: rate limited".to_string(), until: None, window: None })
    };
    fix_on(&fx, &mut store, rate(), "608", "fix-1", t0());
    assert!(store.blocks().unwrap().iter().all(|b| b.account != "work"), "no account block");
    let rests = store.rests().unwrap();
    assert_eq!(rests.len(), 1, "{rests:?}");
    let first = rests[0].until - t0();
    assert!(first >= Duration::seconds(60) && first < Duration::minutes(10), "{rests:?}");

    let later = t0() + Duration::minutes(15);
    fix_on(&fx, &mut store, rate(), "700", "fix-2", later);
    let rests = store.rests().unwrap();
    assert_eq!(rests.len(), 1, "{rests:?}");
    assert!(rests[0].reason.contains("rate limit 2 in a row"), "{rests:?}");
    let second = rests[0].until - later;
    assert!(rests[0].until <= later + Duration::minutes(20), "below the doubled ceiling: {second:?}");
}

/// Refuses a resume the way the Claude CLI does when the session is gone; a fresh request runs
/// the wrapped fake. Records every request it was handed.
struct LostSessionRunner {
    fresh: FakeAdapter,
    seen: std::sync::Mutex<Vec<SessionRequest>>,
}

impl SessionRunner for LostSessionRunner {
    fn run(&self, req: &SessionRequest, cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        self.seen.lock().unwrap().push(req.clone());
        if let Some(id) = &req.resume {
            return Ok(SessionResult {
                outcome: Outcome::Refused {
                    reason: format!("exited rc=1 with no tokens within 0s: No conversation found with session ID: {id}"),
                    until: None,
                },
                usage: Usage::default(),
                session_id: None,
                text: String::new(),
                log_path: req.run_dir.join("session.log"),
                started: t0(),
                finished: t0(),
                account_proof: None,
            });
        }
        self.fresh.run_fake(req, cancel)
    }

    fn name(&self) -> String {
        "fake".to_string()
    }
}

/// D-100 (live 2026-11-19, port-deepseek): a resume whose session no longer exists was refused
/// ("No conversation found with session ID: ...") and the lane rested. Now the same brief runs
/// as a fresh session, and a `recovered` event records the lost id.
#[test]
fn a_resume_of_a_missing_session_starts_fresh_with_the_full_brief() {
    let fx = fixture();
    let mut unit = unit_of("608", UnitKind::Bug, "bug-easy", 1);
    unit.resume = Some(kads_core::records::ResumeRef {
        adapter: "fake".to_string(),
        session: "ef7b3233-gone".to_string(),
        model: "claude-a".to_string(),
        account: Some("work".to_string()),
        context_tokens: None,
    });
    let mut store = store_with(&[unit]);
    let runner = LostSessionRunner {
        fresh: FakeAdapter::new(vec![FakeStep {
            files: vec![("src/lib.txt".to_string(), "fixed\n".to_string())],
            commit_message: Some("fix 608".to_string()),
            session_id: Some("new-session".to_string()),
            ..Default::default()
        }]),
        seen: std::sync::Mutex::new(Vec::new()),
    };

    let out = fix_with(&fx, &mut store, &runner, "608");
    assert!(!matches!(out, FixOutcome::NotAnAttempt { .. } | FixOutcome::DriverError { .. }), "{out:?}");
    let seen = runner.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "the resume, then a fresh session");
    assert_eq!(seen[0].resume.as_deref(), Some("ef7b3233-gone"));
    assert_eq!(seen[1].resume, None);
    assert_eq!(seen[1].prompt, seen[0].prompt, "the fresh session gets the full brief");

    let events = store.events(&EventFilter { kind: Some(EventKind::Recovered), ..Default::default() }).unwrap();
    assert!(events.iter().any(|e| e.summary.contains("resume target ef7b3233-gone not found")), "{events:?}");
    let sessions = store.sessions_for_unit("608").unwrap();
    assert!(sessions.iter().all(|s| s.state != "refused"), "{sessions:?}");
    assert!(!store.rests().unwrap().iter().any(|r| r.target.starts_with("lane:")), "the lane does not rest");
    let u = store.get_unit("608").unwrap().unwrap();
    assert_eq!(u.resume.as_ref().map(|r| r.session.as_str()), Some("new-session"));
}
