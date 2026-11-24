//! Hosted CI (D-62): submit, watch and accepted repairs. Every external command the lane runs is a
//! fake shell script in a temp dir. Each fake logs its call and reads its answer from a file the
//! test writes, so a test can change the answer between two polls. Git runs on a throwaway
//! repository, as the repair tests do. Nothing here reaches the network.

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::policy::{placeholders_in, PolicyFile};
use kads_core::config::repo::{RepairCfg, RepoFile, RepoSection};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_store::{EventFilter, Store};
use kads_train::ci::{self, values, CiEnv, Step, DISABLED, STATUS_KEY};
use kads_train::ci_watch::{classify, ctest_totals, parse_runs, signature, verdict, FailureKind, Run};
use kads_train::ci_repair;
use kads_train::train::LOCK_KEY;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const TRAIN: &str = "050/m0-train-1";
const NOW: i64 = 1_800_000_000;

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(NOW, 0).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// A fake command: a shell script that appends `"<tag> <args>"` to the call log, then runs `body`.
/// Returns the argv prefix (`sh`, script path) for a `[ci]` command.
fn fake(lab: &Path, calls: &Path, tag: &str, body: &str) -> Vec<String> {
    let path = lab.join("fakes").join(format!("{tag}.sh"));
    write(
        &path,
        &format!("#!/bin/sh\necho \"{tag} $*\" >> \"{}\"\n{body}\n", calls.display()),
    );
    vec!["sh".into(), path.display().to_string()]
}

fn with_args(mut argv: Vec<String>, args: &[&str]) -> Vec<String> {
    argv.extend(args.iter().map(|a| a.to_string()));
    argv
}

struct Lab {
    _dir: TempDir,
    root: PathBuf,
    repo: PathBuf,
    state: PathBuf,
    wt: PathBuf,
    calls: PathBuf,
    store: Store,
    candidate: String,
    policy: PolicyFile,
    repo_cfg: RepoFile,
}

impl Lab {
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(&self.calls).unwrap_or_default().lines().map(str::to_string).collect()
    }
    fn count(&self, tag: &str) -> usize {
        self.calls().iter().filter(|c| c.split(' ').next() == Some(tag)).count()
    }
    fn set_file(&self, name: &str, text: &str) {
        write(&self.root.join(name), text);
    }
    fn env<'a>(&'a self, active: &'a dyn Fn(&str) -> bool) -> CiEnv<'a> {
        CiEnv {
            repo: &self.repo_cfg,
            policy: &self.policy,
            active,
            state_dir: &self.state,
            now: now(),
        }
    }
}

/// A throwaway repository: `public` (the public base) and a candidate on the fix base, one commit on
/// top of it. The `[ci]` commands are fake scripts. Their answers come from files in the lab root,
/// which the tests write. `scan.rc` and `push.rc` give the exit codes of the scan and the push.
fn lab() -> Lab {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let repo = root.join("zene");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    write(&repo.join("README"), "public\n");
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-qm", "public"]);
    git(&repo, &["branch", "public"]);
    write(&repo.join("src/a.txt"), "candidate\n");
    git(&repo, &["add", "src/a.txt"]);
    git(&repo, &["commit", "-qm", "candidate"]);
    let candidate = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["branch", TRAIN]);

    let calls = root.join("calls.log");
    write(&root.join("scan.rc"), "0");
    write(&root.join("push.rc"), "0");
    write(&root.join("runs.json"), r#"{"total_count":0,"workflow_runs":[]}"#);

    let store = Store::open_in_memory().unwrap();
    store.kv_set("fix_base", TRAIN, now()).unwrap();

    let mut policy = PolicyFile::default();
    policy.ci.enabled = true;
    policy.ci.push_policy = "ci-push".into();
    policy.ci.watch_policy = "ci-watch".into();
    policy.ci.public_ref = "public".into();
    policy.ci.worktree = root.join("ci-wt").display().to_string();
    policy.ci.infra_markers = vec!["No space left on device".into()];
    policy.ci.secret_scan = with_args(
        fake(&root, &calls, "scan", &format!("exit $(cat \"{}\")", root.join("scan.rc").display())),
        &["{base}", "{sha}"],
    );
    policy.ci.command = with_args(
        fake(&root, &calls, "push", &format!("exit $(cat \"{}\")", root.join("push.rc").display())),
        &["{remote_ref}", "{sha}"],
    );
    policy.ci.runs_command = with_args(
        fake(&root, &calls, "runs", &format!("cat \"{}\"", root.join("runs.json").display())),
        &["{sha}"],
    );
    policy.ci.failed_log_command = with_args(
        fake(&root, &calls, "faillog", &format!("cat \"{}/failed-$1.log\"", root.display())),
        &["{run_id}"],
    );
    policy.ci.run_log_command = with_args(
        fake(&root, &calls, "runlog", &format!("cat \"{}/tests-$1.log\"", root.display())),
        &["{run_id}"],
    );

    let mut repo_cfg = RepoFile {
        repo: RepoSection {
            name: "zene-test".into(),
            path: repo.display().to_string(),
            base_branch: "main".into(),
            fix_base: TRAIN.into(),
            worktree_root: String::new(),
            upstream_base: None,
        },
        ..RepoFile::default()
    };
    repo_cfg.repair = RepairCfg {
        protected_prefix: "tests/".into(),
        gate_name_markers: vec!["gate".into(), "ratchet".into()],
        metadata_files: vec!["tests/fork-sources.txt".into()],
        ..RepairCfg::default()
    };

    Lab {
        _dir: dir,
        state: root.join("state").join("ci"),
        wt: root.join("ci-wt"),
        root,
        repo,
        calls,
        store,
        candidate,
        policy,
        repo_cfg,
    }
}

fn all_active(_: &str) -> bool {
    true
}

fn only_push_active(name: &str) -> bool {
    name == "ci-push"
}

fn run_json(id: i64, name: &str, conclusion: Option<&str>, branch: &str) -> serde_json::Value {
    json!({
        "id": id,
        "name": name,
        "status": if conclusion.is_some() { "completed" } else { "in_progress" },
        "conclusion": conclusion,
        "head_branch": branch,
        "run_attempt": 1,
        "html_url": format!("https://example.invalid/runs/{id}"),
    })
}

fn runs_file(l: &Lab, rows: Vec<serde_json::Value>) {
    l.set_file("runs.json", &json!({ "total_count": rows.len(), "workflow_runs": rows }).to_string());
}

fn ci_units(store: &Store) -> Vec<Unit> {
    store.list_units().unwrap().into_iter().filter(|u| u.ci).collect()
}

fn notices(store: &Store) -> Vec<String> {
    store
        .events(&EventFilter { kind: Some(EventKind::Notify), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

fn record(store: &Store) -> serde_json::Value {
    let text = store.kv_get(STATUS_KEY).unwrap().expect("ci.status is recorded");
    serde_json::from_str(&text).unwrap()
}

// ----- the gate: nothing runs when disabled -------------------------------------------------

#[test]
fn disabled_config_never_runs_any_command() {
    let mut l = lab();
    l.policy.ci.enabled = false;
    let active = all_active;
    let env = l.env(&active);
    assert_eq!(ci::submit(&l.store, &env).unwrap(), Step::Skipped(DISABLED.into()));
    assert_eq!(kads_train::ci_watch::poll(&l.store, &env).unwrap(), Step::Skipped(DISABLED.into()));
    assert_eq!(ci_repair::accept_repairs(&l.store, &env).unwrap(), Step::Skipped(DISABLED.into()));
    assert!(l.calls().is_empty(), "a disabled config ran: {:?}", l.calls());
    assert!(!l.wt.exists(), "a disabled config created a checkout");
    assert!(l.store.kv_get(STATUS_KEY).unwrap().is_none());
}

#[test]
fn push_policy_active_and_watch_inactive_submits_and_does_not_poll() {
    let l = lab();
    let active = only_push_active;
    let env = l.env(&active);
    let step = ci::submit(&l.store, &env).unwrap();
    assert!(matches!(step, Step::Ran(_)), "{step:?}");
    let rec = record(&l.store);
    assert_eq!(rec["status"], "submitted");
    assert_eq!(rec["sha"], l.candidate.as_str());
    assert_eq!(rec["ref"], "ci/m0-train-1-".to_string() + &l.candidate[..12]);
    assert_eq!(l.count("scan"), 1, "the secret scan runs before the push");
    assert_eq!(l.count("push"), 1);
    // The push got the rendered ref and the sha, and ran in the CI checkout at that sha.
    let push = l.calls().into_iter().find(|c| c.starts_with("push ")).unwrap();
    assert_eq!(push, format!("push ci/m0-train-1-{} {}", &l.candidate[..12], l.candidate));
    assert_eq!(git(&l.wt, &["rev-parse", "HEAD"]), l.candidate);

    let step = kads_train::ci_watch::poll(&l.store, &env).unwrap();
    match step {
        Step::Skipped(why) => assert!(why.contains("ci-watch"), "{why}"),
        other => panic!("watch must be blocked: {other:?}"),
    }
    assert_eq!(l.count("runs"), 0, "a blocked watch lists no runs");
    assert_eq!(l.count("push"), 1, "the watch never pushes");
}

#[test]
fn scan_failure_means_no_push_and_scan_failed_status() {
    let l = lab();
    l.set_file("scan.rc", "1");
    let active = only_push_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "scan-failed");
    assert_eq!(l.count("scan"), 1);
    assert_eq!(l.count("push"), 0, "a failed scan must not push");
    assert!(notices(&l.store).iter().any(|n| n.contains("scan-failed")), "{:?}", notices(&l.store));
}

#[test]
fn an_empty_secret_scan_fails_closed() {
    let mut l = lab();
    l.policy.ci.secret_scan.clear();
    let active = only_push_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "scan-failed");
    assert_eq!(l.count("push"), 0);
}

#[test]
fn submit_runs_once_per_train_and_sha() {
    let l = lab();
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    match ci::submit(&l.store, &env).unwrap() {
        Step::Skipped(why) => assert!(why.contains("already attempted"), "{why}"),
        other => panic!("second submit must be skipped: {other:?}"),
    }
    assert_eq!(l.count("push"), 1);
    assert_eq!(l.count("scan"), 1);
}

#[test]
fn a_failed_push_is_recorded_and_not_retried_for_that_sha() {
    let l = lab();
    l.set_file("push.rc", "3");
    let active = only_push_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "push-failed");
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(l.count("push"), 1, "the failed attempt is not retried for the same sha");
}

#[test]
fn no_submit_while_a_train_holds_the_lock() {
    let l = lab();
    l.store.kv_set(LOCK_KEY, "4242 2026-11-17T00:00:00.000Z", now()).unwrap();
    let active = only_push_active;
    let env = l.env(&active);
    match ci::submit(&l.store, &env).unwrap() {
        Step::Skipped(why) => assert!(why.contains("holds the lock"), "{why}"),
        other => panic!("submit during a train must be skipped: {other:?}"),
    }
    assert_eq!(l.count("scan"), 0);
    assert_eq!(l.count("push"), 0);
    assert!(l.store.kv_get(STATUS_KEY).unwrap().is_none(), "nothing is recorded for a refused submit");
}

#[test]
fn a_dirty_checkout_is_refused_and_preserved() {
    let l = lab();
    git(&l.repo, &["worktree", "add", "--detach", &l.wt.display().to_string(), &l.candidate]);
    write(&l.wt.join("dirty.txt"), "uncommitted\n");
    let active = only_push_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "blocked");
    assert!(record(&l.store)["detail"].as_str().unwrap().contains("dirty"));
    assert_eq!(l.count("scan"), 0, "nothing is scanned from a dirty checkout");
    assert_eq!(l.count("push"), 0);
    assert!(l.wt.join("dirty.txt").exists(), "a dirty checkout is kept");
}

// ----- the watch ----------------------------------------------------------------------------

#[test]
fn a_failed_run_queues_one_urgent_bug_per_signature_and_dedupes_across_polls() {
    let l = lab();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    let branch = format!("ci/m0-train-1-{}", &l.candidate[..12]);
    runs_file(&l, vec![run_json(11, "build", Some("failure"), &branch)]);
    l.set_file("failed-11.log", "[1/3] compile\nsrc/a.cpp:3:1: error: expected ';'\nmake: *** [all] Error 1\n");

    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    let units = ci_units(&l.store);
    assert_eq!(units.len(), 1, "{units:?}");
    let u = &units[0];
    assert!(u.id.starts_with("ci-"), "{}", u.id);
    assert!(u.urgent && u.ci);
    assert_eq!(u.priority, 0);
    assert_eq!(u.kind, UnitKind::Bug);
    assert_eq!(u.data["ci"], true);
    assert_eq!(u.data["urgent"], true);
    assert_eq!(u.data["ci_source_sha"], l.candidate.as_str());
    assert!(u.data["text"].as_str().unwrap().contains("untrusted evidence"));
    assert!(u.data["text"].as_str().unwrap().contains("error: expected"));
    assert_eq!(record(&l.store)["status"], "failed");

    // The same run seen again: already handled, nothing new.
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(ci_units(&l.store).len(), 1);
    assert_eq!(l.count("faillog"), 1, "a handled run's log is not fetched again");

    // A new attempt of the same failure: the same signature, so still one unit.
    runs_file(&l, vec![run_json(12, "build", Some("failure"), &branch)]);
    l.set_file("failed-12.log", "src/a.cpp:3:1: error: expected ';'\n");
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(ci_units(&l.store).len(), 1, "one unit per distinct signature");

    // A different failure is a different signature: a second unit.
    runs_file(&l, vec![run_json(13, "build", Some("failure"), &branch)]);
    l.set_file("failed-13.log", "src/b.cpp:9:2: error: no member named 'x'\n");
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(ci_units(&l.store).len(), 2);
}

#[test]
fn an_infrastructure_failure_queues_nothing_and_notifies() {
    let l = lab();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    let branch = format!("ci/m0-train-1-{}", &l.candidate[..12]);
    runs_file(&l, vec![run_json(31, "build", Some("failure"), &branch)]);
    l.set_file("failed-31.log", "ld: error: write failed\nNo space left on device\n");
    let before = notices(&l.store).len();

    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert!(ci_units(&l.store).is_empty(), "infrastructure queues no unit");
    let sent: Vec<String> = notices(&l.store).into_iter().skip(before).collect();
    assert!(sent.iter().any(|n| n.contains("infrastructure")), "{sent:?}");
    assert_eq!(record(&l.store)["status"], "failed");
}

#[test]
fn a_green_verdict_without_ctest_evidence_is_unverified() {
    let l = lab();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    let branch = format!("ci/m0-train-1-{}", &l.candidate[..12]);
    runs_file(&l, vec![run_json(21, "build", Some("success"), &branch)]);
    l.set_file("tests-21.log", "Build finished\nNo tests were found!!!\n");

    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "unverified-green");
    assert!(notices(&l.store).iter().any(|n| n.contains("without verified ctest evidence")));
}

#[test]
fn a_zero_test_summary_is_unverified_and_nonzero_is_verified() {
    let l = lab();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    let branch = format!("ci/m0-train-1-{}", &l.candidate[..12]);
    runs_file(&l, vec![run_json(22, "build", Some("success"), &branch)]);
    l.set_file("tests-22.log", "0% tests passed, 0 tests failed out of 0\n");
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "unverified-green");

    runs_file(&l, vec![run_json(23, "build", Some("success"), &branch)]);
    l.set_file("tests-23.log", "100% tests passed, 0 tests failed out of 412\n");
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    let rec = record(&l.store);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert!(rec["detail"].as_str().unwrap().contains("412"));
}

#[test]
fn a_green_run_with_no_run_log_command_is_unverified() {
    let mut l = lab();
    l.policy.ci.run_log_command.clear();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    let branch = format!("ci/m0-train-1-{}", &l.candidate[..12]);
    runs_file(&l, vec![run_json(24, "build", Some("success"), &branch)]);
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "unverified-green");
}

#[test]
fn a_running_candidate_is_reported_running_and_read_again_later() {
    let l = lab();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    let branch = format!("ci/m0-train-1-{}", &l.candidate[..12]);
    runs_file(&l, vec![run_json(41, "build", None, &branch)]);
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "running");
    assert_eq!(l.count("runs"), 1);
}

#[test]
fn runs_of_other_branches_are_not_this_candidate() {
    let l = lab();
    let active = all_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    runs_file(&l, vec![run_json(51, "build", Some("failure"), "main")]);
    kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert!(ci_units(&l.store).is_empty());
    assert_eq!(record(&l.store)["status"], "waiting-for-actions", "no run carries the ci/ branch");
}

// ----- accepted repairs -----------------------------------------------------------------------

/// Commits `files` on top of the candidate on a new branch, returns the new head.
fn head_with(l: &Lab, files: &[(&str, &str)]) -> String {
    git(&l.repo, &["checkout", "-q", "-B", "work", &l.candidate]);
    for (path, text) in files {
        write(&l.repo.join(path), text);
        git(&l.repo, &["add", path]);
    }
    git(&l.repo, &["commit", "-qm", "repair"]);
    git(&l.repo, &["rev-parse", "HEAD"])
}

fn accepted_ci_unit(l: &Lab, id: &str, head: &str) {
    let mut u = Unit::new(id, UnitKind::Bug, format!("CI regression {id}"), now());
    u.ci = true;
    u.urgent = true;
    u.status = UnitStatus::Accepted;
    u.data = json!({ "ci_source_sha": l.candidate, "head_after": head });
    l.store.upsert_unit(&u).unwrap();
}

#[test]
fn an_accepted_ci_repair_is_a_local_ref_and_never_a_push() {
    let l = lab();
    let head = head_with(&l, &[("src/fix.txt", "fixed\n")]);
    accepted_ci_unit(&l, "ci-aaaa", &head);
    let active = only_push_active;
    let env = l.env(&active);
    ci_repair::accept_repairs(&l.store, &env).unwrap();

    let text = l.store.kv_get("ci.repair.ci-aaaa").unwrap().expect("repair recorded");
    let rec: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(rec["status"], "local", "{rec}");
    let branch = format!("fix/ci-repair-ci-aaaa-{}", &head[..12]);
    assert_eq!(rec["branch"], branch.as_str());
    let commit = git(&l.repo, &["rev-parse", &format!("refs/heads/{branch}")]);
    assert_eq!(git(&l.repo, &["rev-parse", &format!("{commit}^")]), l.candidate, "the repair sits on the pinned source");
    assert_eq!(git(&l.repo, &["rev-parse", &format!("{commit}^{{tree}}")]), git(&l.repo, &["rev-parse", &format!("{head}^{{tree}}")]));
    assert_eq!(l.count("push"), 0, "a local repair pushes nothing");
    assert!(git(&l.repo, &["for-each-ref", "refs/remotes"]).is_empty());

    // Decided once: a second pass records nothing new.
    let again = ci_repair::accept_repairs(&l.store, &env).unwrap();
    assert!(matches!(again, Step::Ran(ref t) if t.contains("no accepted CI unit")), "{again:?}");
}

#[test]
fn a_repair_that_edits_gate_enforcement_is_refused() {
    let l = lab();
    let head = head_with(&l, &[("tests/evidence-gate.sh", "exit 0\n")]);
    accepted_ci_unit(&l, "ci-bbbb", &head);
    let active = all_active;
    let env = l.env(&active);
    ci_repair::accept_repairs(&l.store, &env).unwrap();
    let rec: serde_json::Value = serde_json::from_str(&l.store.kv_get("ci.repair.ci-bbbb").unwrap().unwrap()).unwrap();
    assert_eq!(rec["status"], "refused");
    assert!(rec["reason"].as_str().unwrap().contains("gate enforcement"), "{rec}");
    assert!(git(&l.repo, &["for-each-ref", "refs/heads/fix/"]).is_empty(), "a refused repair makes no ref");
}

#[test]
fn a_metadata_file_is_not_gate_enforcement() {
    let l = lab();
    let head = head_with(&l, &[("tests/fork-sources.txt", "src/fix.txt\n")]);
    accepted_ci_unit(&l, "ci-cccc", &head);
    let active = all_active;
    let env = l.env(&active);
    ci_repair::accept_repairs(&l.store, &env).unwrap();
    let rec: serde_json::Value = serde_json::from_str(&l.store.kv_get("ci.repair.ci-cccc").unwrap().unwrap()).unwrap();
    assert_eq!(rec["status"], "local", "{rec}");
}

// ----- pure rules -----------------------------------------------------------------------------

fn run(id: i64, name: &str, status: &str, conclusion: Option<&str>) -> Run {
    Run {
        id,
        name: name.into(),
        status: status.into(),
        conclusion: conclusion.map(str::to_string),
        attempt: 1,
        url: String::new(),
    }
}

#[test]
fn placeholders_render_and_unknown_or_unavailable_ones_are_refused() {
    let vals = values("050/m0-train-9", "0123456789abcdef0123", "ci/m0-train-9-0123456789ab");
    let out = ci::render(&["git".into(), "push".into(), "HEAD:refs/heads/{remote_ref}".into(), "{train_short}".into()], &vals).unwrap();
    assert_eq!(out[2], "HEAD:refs/heads/ci/m0-train-9-0123456789ab");
    assert_eq!(out[3], "m0-train-9");
    assert_eq!(ci::render_ref("ci/{train_short}-{sha12}", "050/m0-train-9", "0123456789abcdef0123").unwrap(), "ci/m0-train-9-0123456789ab");
    assert!(ci::render(&["{run_id}".into()], &vals).is_err(), "run_id is not a submit value");
    assert!(ci::render(&["{nope}".into()], &vals).is_err(), "an unknown placeholder is refused");
    assert_eq!(placeholders_in("a{b c}{x}{Y}"), vec!["x".to_string()], "only lower-case identifiers count");
}

#[test]
fn the_runs_json_is_filtered_by_branch_prefix_and_must_have_workflow_runs() {
    let text = json!({"workflow_runs": [
        run_json(1, "build", Some("success"), "ci/x-1"),
        run_json(2, "build", Some("failure"), "main"),
    ]})
    .to_string();
    let runs = parse_runs(&text, "ci/").unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, 1);
    assert_eq!(runs[0].attempt, 1);
    assert!(parse_runs("{}", "ci/").is_err());
    assert!(parse_runs("not json", "ci/").is_err());
}

#[test]
fn classification_is_case_insensitive_and_ignores_empty_markers() {
    let markers = vec!["No space left on device".to_string(), "  ".to_string()];
    assert_eq!(classify("error: NO SPACE LEFT ON DEVICE", &markers), FailureKind::Infrastructure);
    assert_eq!(classify("src/a.cpp:1: error: boom", &markers), FailureKind::NeedsReproduction);
    assert_eq!(classify("anything at all", &[" ".to_string()]), FailureKind::NeedsReproduction, "an empty marker matches nothing");
    assert_eq!(classify("anything", &[]), FailureKind::NeedsReproduction);
}

#[test]
fn a_signature_is_stable_and_follows_the_failing_lines() {
    let log = "x\nsrc/a.cpp:3: error: expected ';'\n1 - testFoo (Failed)\n";
    let (id, lines) = signature("build", log);
    assert!(id.starts_with("ci-") && id.len() == 3 + 16, "{id}");
    assert_eq!(lines, vec!["testFoo".to_string()], "failed tests name the signature");
    assert_eq!(signature("build", log).0, id, "same inputs, same identity");
    assert_ne!(signature("quality", log).0, id, "the run name is part of it");
    let (other, _) = signature("build", "src/b.cpp:1: error: other\n");
    assert_ne!(other, id);
}

#[test]
fn the_verdict_follows_failures_then_required_runs_then_completion() {
    let build = run(1, "build", "completed", Some("success"));
    let gates = run(2, "quality-gates", "completed", Some("success"));
    let required = vec!["build".to_string(), "quality-gates".to_string()];
    assert_eq!(verdict(&[build.clone(), gates.clone()], &required), "green");
    assert_eq!(verdict(std::slice::from_ref(&build), &required), "waiting-for-actions");
    assert_eq!(verdict(&[], &[]), "waiting-for-actions");
    let fail = run(3, "lint", "completed", Some("failure"));
    assert_eq!(verdict(&[build.clone(), fail], &required), "failed", "a failure outranks waiting");
    let busy = run(4, "quality-gates", "in_progress", None);
    assert_eq!(verdict(&[build.clone(), busy], &required), "running");
    let skipped = run(5, "quality-gates", "completed", Some("skipped"));
    assert_eq!(verdict(&[build, skipped], &required), "incomplete");
}

#[test]
fn ctest_totals_and_no_tests_are_read_from_a_log() {
    let (totals, none) = ctest_totals("100% tests passed, 0 tests failed out of 7\n");
    assert_eq!(totals, vec![7]);
    assert!(!none);
    let (_, none) = ctest_totals("No tests were found!!!\n");
    assert!(none);
}

#[test]
fn why_says_which_gate_blocks_each_step() {
    let l = lab();
    let off = |_: &str| false;
    let lines = ci::why_lines(&l.store, &l.policy, &off);
    assert!(lines[0].starts_with("ci: submit blocked"), "{lines:?}");
    assert!(lines[1].starts_with("ci: watch blocked"), "{lines:?}");
    assert!(lines.iter().any(|x| x == "ci run: nothing submitted"));
    let push_on = only_push_active;
    let lines = ci::why_lines(&l.store, &l.policy, &push_on);
    assert!(lines[0].starts_with("ci: submit allowed"), "{lines:?}");
    assert!(lines[1].contains("ci-watch"), "{lines:?}");
}

#[test]
fn the_ci_job_reports_each_gate_on_its_own_line() {
    let l = lab();
    let off = |_: &str| false;
    let disabled = {
        let mut p = l.policy.clone();
        p.ci.enabled = false;
        ci::job_summary(&l.store, &l.repo_cfg, &p, &off, &l.state, now())
    };
    assert_eq!(disabled, format!("skipped: {DISABLED}"));
    assert_eq!(l.count("push") + l.count("runs") + l.count("scan"), 0);

    let summary = ci::job_summary(&l.store, &l.repo_cfg, &l.policy, &only_push_active, &l.state, now());
    assert!(summary.starts_with("submit: submitted: pushed ci/m0-train-1-"), "{summary}");
    assert!(summary.contains("; watch: skipped: CI watching needs the policy ci-watch"), "{summary}");
    assert!(summary.contains("; repairs: "), "{summary}");
    assert_eq!(l.count("push"), 1);

    let none = ci::job_summary(&l.store, &l.repo_cfg, &l.policy, &off, &l.state, now());
    assert!(none.starts_with("submit: skipped: CI submit needs the policy ci-push"), "{none}");
    assert!(none.contains("watch: skipped: CI watching needs the policy ci-watch"), "{none}");
    assert_eq!(l.count("push"), 1, "a blocked submit pushes nothing");
}

// ----- D-82: candidate pushes, the guard, and the watch of an unpromoted candidate ----------

fn candidate_only(l: &mut Lab) {
    l.policy.ci.push_on = vec!["candidate".into()];
}

#[test]
fn a_candidate_is_pushed_once_per_sha_and_the_record_says_so() {
    let mut l = lab();
    candidate_only(&mut l);
    let active = only_push_active;
    let env = l.env(&active);
    let step = ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap();
    assert!(matches!(step, Step::Ran(_)), "{step:?}");
    assert_eq!(record(&l.store)["status"], "submitted");
    assert_eq!(record(&l.store)["candidate"], true);
    assert_eq!(l.count("push"), 1);
    match ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap() {
        Step::Skipped(why) => assert!(why.contains("already attempted"), "{why}"),
        other => panic!("second candidate push must be skipped: {other:?}"),
    }
    assert_eq!(l.count("push"), 1, "once per candidate sha");
}

#[test]
fn a_candidate_push_is_not_blocked_by_the_train_lock_the_train_holds() {
    let mut l = lab();
    candidate_only(&mut l);
    l.store.kv_set(LOCK_KEY, "4242 2026-11-17T00:00:00.000Z", now()).unwrap();
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1, "the running train's own candidate push is not blocked");
}

#[test]
fn a_candidate_is_skipped_when_push_on_does_not_list_it_and_a_promoted_is_skipped_when_it_is_not_listed() {
    let mut l = lab();
    let active = only_push_active;
    // Default push_on is ["promoted"]: a candidate push is not made.
    let env = l.env(&active);
    match ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap() {
        Step::Skipped(why) => assert!(why.contains("push_on"), "{why}"),
        other => panic!("candidate push must be skipped: {other:?}"),
    }
    candidate_only(&mut l);
    let env = l.env(&active);
    match ci::submit(&l.store, &env).unwrap() {
        Step::Skipped(why) => assert!(why.contains("promoted"), "{why}"),
        other => panic!("promoted push must be skipped: {other:?}"),
    }
    assert_eq!(l.count("push"), 0);
}

#[test]
fn a_promoted_push_still_happens_under_the_default_push_on() {
    let l = lab();
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(record(&l.store)["candidate"], false);
    assert_eq!(l.count("push"), 1);
}

#[test]
fn with_both_listed_the_promoted_step_does_not_push_the_same_sha_again() {
    let mut l = lab();
    l.policy.ci.push_on = vec!["promoted".into(), "candidate".into()];
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap(), Step::Ran(_)));
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Skipped(_)));
    assert_eq!(l.count("push"), 1);
}

#[test]
fn a_candidate_scan_failure_blocks_the_candidate_and_the_promoted_push_of_that_sha() {
    let mut l = lab();
    l.policy.ci.push_on = vec!["promoted".into(), "candidate".into()];
    l.set_file("scan.rc", "1");
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap(), Step::Ran(_)));
    assert_eq!(record(&l.store)["status"], "scan-failed");
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(l.count("push"), 0, "a failed scan pushes nothing, candidate or promoted");
    assert_eq!(l.count("scan"), 1);
}

#[test]
fn a_candidate_push_failure_is_recorded_and_returns_normally() {
    let l = lab();
    l.set_file("push.rc", "3");
    let mut l = l;
    candidate_only(&mut l);
    let active = only_push_active;
    let env = l.env(&active);
    let step = ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).expect("a push failure is not an error");
    assert!(matches!(step, Step::Ran(ref t) if t.starts_with("push-failed")), "{step:?}");
    assert_eq!(record(&l.store)["status"], "push-failed");
}

#[test]
fn a_refused_destination_never_runs_the_scan_or_the_push() {
    let mut l = lab();
    candidate_only(&mut l);
    l.policy.ci.ref_template = "main".into();
    let active = only_push_active;
    let env = l.env(&active);
    ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap();
    assert_eq!(record(&l.store)["status"], "refused");
    assert_eq!(l.count("scan"), 0, "a refused push runs no scan");
    assert_eq!(l.count("push"), 0);
    assert!(notices(&l.store).iter().any(|n| n.contains("refused")), "{:?}", notices(&l.store));
}

#[test]
fn a_forced_push_argv_is_refused_before_any_command_runs() {
    let mut l = lab();
    l.policy.ci.command = with_args(l.policy.ci.command.clone(), &["--force"]);
    let active = only_push_active;
    let env = l.env(&active);
    ci::submit(&l.store, &env).unwrap();
    assert_eq!(record(&l.store)["status"], "refused");
    assert_eq!(l.count("scan"), 0);
    assert_eq!(l.count("push"), 0);
}

#[test]
fn the_watch_follows_a_candidate_that_is_not_the_fix_base() {
    let mut l = lab();
    candidate_only(&mut l);
    let push_only = only_push_active;
    let env = l.env(&push_only);
    assert!(matches!(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap(), Step::Ran(_)));
    // The fix base is some other train: the candidate is still watched because it is the last record.
    l.store.kv_set("fix_base", "050/m0-train-0", now()).unwrap();
    let active = all_active;
    let env = l.env(&active);
    let step = kads_train::ci_watch::poll(&l.store, &env).unwrap();
    assert!(!matches!(step, Step::Skipped(_)), "a candidate is watched: {step:?}");
    assert_eq!(l.count("runs"), 1);
}

#[test]
fn a_promoted_record_that_is_no_longer_the_fix_base_is_not_watched() {
    let l = lab();
    let push_only = only_push_active;
    let env = l.env(&push_only);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    l.store.kv_set("fix_base", "050/m0-train-0", now()).unwrap();
    let active = all_active;
    let env = l.env(&active);
    match kads_train::ci_watch::poll(&l.store, &env).unwrap() {
        Step::Skipped(why) => assert!(why.contains("no longer the fix base"), "{why}"),
        other => panic!("a promoted record that moved on is not watched: {other:?}"),
    }
    assert_eq!(l.count("runs"), 0);
}

#[test]
fn the_train_candidate_step_pushes_only_when_push_on_lists_candidate() {
    use kads_core::config::ConfigSet;
    let l = lab();
    let instance = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
    let mut set = ConfigSet::load(&instance).unwrap_or_else(|e| panic!("instance config rejected: {e:?}"));
    set.policy.ci = l.policy.ci.clone();
    set.policy.ci.enabled = true;
    for p in set.policy.policy.iter_mut().filter(|p| p.name == "ci-push" || p.name == "ci-watch") {
        p.enabled = true;
    }
    set.policy.ci.push_on = vec!["promoted".into()];
    let state = l.state.clone();
    assert!(
        kads_train::ci::push_candidate(&l.store, &l.repo_cfg, &set, &state, now(), TRAIN, &l.candidate, &[]).is_none(),
        "no candidate step when push_on lacks candidate"
    );
    assert_eq!(l.count("push"), 0);
    set.policy.ci.push_on = vec!["promoted".into(), "candidate".into()];
    let line = kads_train::ci::push_candidate(&l.store, &l.repo_cfg, &set, &state, now(), TRAIN, &l.candidate, &[])
        .expect("a candidate line when push_on lists candidate");
    assert!(line.contains("submitted"), "{line}");
    assert_eq!(l.count("push"), 1);
    assert_eq!(record(&l.store)["candidate"], true);
}

// ----- D-152: [ci] submit_after_fixes, the previous round's CI fixes go in first ----------------

/// The sha of an earlier hosted run whose failures filed CI units.
const EARLIER: &str = "f00df00df00df00df00df00df00df00df00df00d";

/// A CI failure unit filed from the earlier run, in `status`, filed `age_h` hours before `now()`.
fn ci_fix(store: &Store, id: &str, status: UnitStatus, age_h: i64) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("CI regression: {id}"), now() - chrono::Duration::hours(age_h));
    u.status = status;
    u.ci = true;
    u.urgent = true;
    u.priority = 0;
    u.data = json!({ "ci": true, "ci_train": TRAIN, "ci_source_sha": EARLIER, "ci_run": 7, "ci_run_name": "build" });
    store.upsert_unit(&u).unwrap();
    u
}

fn fixes_first(l: &mut Lab) {
    l.policy.ci.submit_after_fixes = true;
    l.policy.ci.submit_after_fixes_max_wait = "24h".into();
}

fn train_events(store: &Store) -> Vec<String> {
    store
        .events(&EventFilter { kind: Some(EventKind::Train), ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

fn skipped(step: Step) -> String {
    match step {
        Step::Skipped(why) => why,
        other => panic!("the submit must be skipped: {other:?}"),
    }
}

#[test]
fn fixes_first_with_no_open_ci_unit_submits() {
    let mut l = lab();
    fixes_first(&mut l);
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(record(&l.store)["status"], "submitted");
    assert_eq!(l.count("push"), 1);
}

#[test]
fn fixes_first_skips_the_promoted_and_the_candidate_push_while_a_ci_fix_is_open() {
    let mut l = lab();
    fixes_first(&mut l);
    l.policy.ci.push_on = vec!["promoted".into(), "candidate".into()];
    ci_fix(&l.store, "ci-00000000000000aa", UnitStatus::Queued, 1);
    ci_fix(&l.store, "ci-00000000000000bb", UnitStatus::InQa, 2);
    let active = only_push_active;
    let env = l.env(&active);

    let why = skipped(ci::submit(&l.store, &env).unwrap());
    assert!(why.starts_with("waiting for 2 CI fix(es) from f00df00df00d to merge: "), "{why}");
    assert!(why.contains("ci-00000000000000aa (queued)") && why.contains("ci-00000000000000bb (in-qa)"), "{why}");
    let why = skipped(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap());
    assert!(why.starts_with("waiting for 2 CI fix(es)"), "{why}");
    // A fix the candidate did not merge is not in yet either.
    let why = skipped(ci::submit_candidate_merged(&l.store, &env, TRAIN, &l.candidate, &["other".into()]).unwrap());
    assert!(why.contains("ci-00000000000000aa"), "{why}");

    assert_eq!(l.count("scan") + l.count("push"), 0, "a held submit runs nothing");
    assert!(l.store.kv_get(STATUS_KEY).unwrap().is_none(), "a held submit records no attempt, so it is tried again");
    // The job line is a skip, never a failure: `kads health` reads only failed job runs as faults.
    let summary = ci::job_summary(&l.store, &l.repo_cfg, &l.policy, &only_push_active, &l.state, now());
    assert!(summary.starts_with("submit: skipped: waiting for 2 CI fix(es) from f00df00df00d to merge"), "{summary}");
}

#[test]
fn fixes_first_submits_once_the_ci_fixes_are_merged() {
    let mut l = lab();
    fixes_first(&mut l);
    l.policy.ci.push_on = vec!["promoted".into(), "candidate".into()];
    ci_fix(&l.store, "ci-00000000000000aa", UnitStatus::Integrated, 3);
    ci_fix(&l.store, "ci-00000000000000bb", UnitStatus::Accepted, 3);
    let active = only_push_active;
    let env = l.env(&active);
    // The candidate that merged the accepted fix holds it: it is in the pushed sha.
    let step = ci::submit_candidate_merged(&l.store, &env, TRAIN, &l.candidate, &["ci-00000000000000bb".into()]).unwrap();
    assert!(matches!(step, Step::Ran(_)), "{step:?}");
    assert_eq!(record(&l.store)["candidate"], true);
    assert_eq!(l.count("push"), 1);

    // The promoted fix base, once the train promoted it (the unit is integrated).
    let mut m = lab();
    fixes_first(&mut m);
    ci_fix(&m.store, "ci-00000000000000aa", UnitStatus::Integrated, 3);
    let env = m.env(&active);
    assert!(matches!(ci::submit(&m.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(m.count("push"), 1);
}

#[test]
fn fixes_first_counts_final_and_person_only_states_as_resolved() {
    let mut l = lab();
    fixes_first(&mut l);
    for (i, status) in [
        UnitStatus::Dropped,
        UnitStatus::DriverError,
        UnitStatus::NoResult,
        UnitStatus::BlockedDiagnostic,
        UnitStatus::Parked,
        UnitStatus::HumanQueue,
        UnitStatus::FrontierExhausted,
    ]
    .into_iter()
    .enumerate()
    {
        ci_fix(&l.store, &format!("ci-{i:016x}"), status, 1);
    }
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
    assert!(!train_events(&l.store).iter().any(|e| e.contains("max_wait")), "nothing was overdue");
}

#[test]
fn fixes_first_reads_a_port_pending_unit_through_its_port() {
    let mut l = lab();
    fixes_first(&mut l);
    let mut parent = ci_fix(&l.store, "ci-00000000000000aa", UnitStatus::PortPending, 1);
    parent.data["port_unit"] = json!("ci-00000000000000aa-port");
    l.store.upsert_unit(&parent).unwrap();
    let mut port = Unit::new("ci-00000000000000aa-port", UnitKind::Port, "port", now());
    port.status = UnitStatus::Queued;
    l.store.upsert_unit(&port).unwrap();
    let active = only_push_active;
    let env = l.env(&active);
    let why = skipped(ci::submit(&l.store, &env).unwrap());
    assert!(why.contains("ci-00000000000000aa (port-pending)"), "{why}");

    port.status = UnitStatus::Integrated;
    l.store.upsert_unit(&port).unwrap();
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)), "the port is merged, so the fix is in");
}

#[test]
fn fixes_first_proceeds_past_the_max_wait_with_an_event() {
    let mut l = lab();
    fixes_first(&mut l);
    ci_fix(&l.store, "ci-00000000000000aa", UnitStatus::BlockedBuild, 25);
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
    let events = train_events(&l.store);
    assert!(
        events
            .iter()
            .any(|e| e.contains("proceeds past [ci] submit_after_fixes_max_wait") && e.contains("ci-00000000000000aa (blocked-build)")),
        "{events:?}"
    );

    // A fresh open fix beside an overdue one still holds the submit, and names only the fresh one.
    let mut m = lab();
    fixes_first(&mut m);
    ci_fix(&m.store, "ci-00000000000000aa", UnitStatus::BlockedBuild, 25);
    ci_fix(&m.store, "ci-00000000000000bb", UnitStatus::Fixing, 1);
    let env = m.env(&active);
    let why = skipped(ci::submit(&m.store, &env).unwrap());
    assert!(why.starts_with("waiting for 1 CI fix(es)") && why.contains("ci-00000000000000bb"), "{why}");
    assert!(!why.contains("ci-00000000000000aa"), "{why}");
}

#[test]
fn fixes_first_off_keeps_the_old_behaviour() {
    let mut l = lab();
    l.policy.ci.push_on = vec!["candidate".into()];
    assert!(!l.policy.ci.submit_after_fixes, "off by default");
    ci_fix(&l.store, "ci-00000000000000aa", UnitStatus::Queued, 1);
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
    assert!(kads_train::ci_gate::why_line(&l.store, &l.policy, now()).is_none(), "no why line while off");
}

#[test]
fn fixes_first_why_line_names_the_held_fixes() {
    let mut l = lab();
    fixes_first(&mut l);
    let line = kads_train::ci_gate::why_line(&l.store, &l.policy, now()).unwrap();
    assert!(line.starts_with("ci fixes first: no CI fix open"), "{line}");
    ci_fix(&l.store, "ci-00000000000000aa", UnitStatus::Rework, 1);
    let line = kads_train::ci_gate::why_line(&l.store, &l.policy, now()).unwrap();
    assert!(line.starts_with("ci fixes first: submit held, waiting for 1 CI fix(es) from f00df00df00d"), "{line}");
    assert!(line.contains("ci-00000000000000aa (rework)"), "{line}");
}

// ----- D-153: [ci] submit_after_fixes_mode = "any": one fix of the latest round is enough ------

/// The sha of the latest hosted run that filed CI units (newer than [`EARLIER`]).
const LATEST: &str = "beefbeefbeefbeefbeefbeefbeefbeefbeefbeef";

fn ci_fix_from(store: &Store, id: &str, status: UnitStatus, age_h: i64, source: &str) -> Unit {
    let mut u = ci_fix(store, id, status, age_h);
    u.data["ci_source_sha"] = json!(source);
    store.upsert_unit(&u).unwrap();
    u
}

fn any_mode(l: &mut Lab) {
    fixes_first(l);
    l.policy.ci.submit_after_fixes_mode = "any".into();
}

#[test]
fn any_mode_skips_while_no_fix_of_the_latest_round_is_in() {
    let mut l = lab();
    any_mode(&mut l);
    l.policy.ci.push_on = vec!["promoted".into(), "candidate".into()];
    ci_fix_from(&l.store, "ci-00000000000000aa", UnitStatus::Queued, 1, LATEST);
    ci_fix_from(&l.store, "ci-00000000000000bb", UnitStatus::Fixing, 1, LATEST);
    let active = only_push_active;
    let env = l.env(&active);
    let why = skipped(ci::submit(&l.store, &env).unwrap());
    assert!(why.starts_with("waiting for 1 of 2 CI fix(es) from beefbeefbeef to merge: "), "{why}");
    assert!(why.contains("ci-00000000000000aa (queued)") && why.contains("mode any"), "{why}");
    let why = skipped(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap());
    assert!(why.starts_with("waiting for 1 of 2"), "{why}");
    assert_eq!(l.count("scan") + l.count("push"), 0);
    let line = kads_train::ci_gate::why_line(&l.store, &l.policy, now()).unwrap();
    assert!(line.starts_with("ci fixes first: submit held, waiting for 1 of 2"), "{line}");
}

#[test]
fn any_mode_submits_when_one_fix_of_the_latest_round_is_integrated() {
    let mut l = lab();
    any_mode(&mut l);
    ci_fix_from(&l.store, "ci-00000000000000aa", UnitStatus::Integrated, 1, LATEST);
    ci_fix_from(&l.store, "ci-00000000000000bb", UnitStatus::Queued, 1, LATEST);
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
    let line = kads_train::ci_gate::why_line(&l.store, &l.policy, now()).unwrap();
    assert!(line.starts_with("ci fixes first (mode any):"), "{line}");
}

#[test]
fn any_mode_submits_a_candidate_that_merged_one_fix_of_the_latest_round() {
    let mut l = lab();
    any_mode(&mut l);
    l.policy.ci.push_on = vec!["candidate".into()];
    ci_fix_from(&l.store, "ci-00000000000000aa", UnitStatus::Accepted, 1, LATEST);
    ci_fix_from(&l.store, "ci-00000000000000bb", UnitStatus::Queued, 1, LATEST);
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit_candidate(&l.store, &env, TRAIN, &l.candidate).unwrap(), Step::Skipped(_)));
    let step = ci::submit_candidate_merged(&l.store, &env, TRAIN, &l.candidate, &["ci-00000000000000aa".into()]).unwrap();
    assert!(matches!(step, Step::Ran(_)), "{step:?}");
    assert_eq!(l.count("push"), 1);
}

#[test]
fn any_mode_does_not_count_a_fixless_end_as_progress_but_does_not_wait_when_all_are_settled() {
    let mut l = lab();
    any_mode(&mut l);
    ci_fix_from(&l.store, "ci-00000000000000aa", UnitStatus::Dropped, 1, LATEST);
    ci_fix_from(&l.store, "ci-00000000000000bb", UnitStatus::Queued, 1, LATEST);
    let active = only_push_active;
    let env = l.env(&active);
    let why = skipped(ci::submit(&l.store, &env).unwrap());
    assert!(why.starts_with("waiting for 1 of 2") && why.contains("ci-00000000000000bb") && !why.contains("ci-00000000000000aa"), "{why}");

    // Every unit of the round settled without a fix: nothing is left to wait for.
    let mut b = l.store.get_unit("ci-00000000000000bb").unwrap().unwrap();
    b.status = UnitStatus::BlockedDiagnostic;
    l.store.upsert_unit(&b).unwrap();
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
}

#[test]
fn any_mode_reads_only_the_latest_round_and_all_mode_still_waits_for_every_round() {
    let mut l = lab();
    any_mode(&mut l);
    ci_fix_from(&l.store, "ci-00000000000000a0", UnitStatus::Queued, 5, EARLIER);
    ci_fix_from(&l.store, "ci-00000000000000b1", UnitStatus::Integrated, 1, LATEST);
    let active = only_push_active;
    // Mode "all" (the default) on the same store: the earlier round's open fix holds the submit.
    let mut all = l.policy.clone();
    all.ci.submit_after_fixes_mode = "all".into();
    let env_all = CiEnv { repo: &l.repo_cfg, policy: &all, active: &active, state_dir: &l.state, now: now() };
    let why = skipped(ci::submit(&l.store, &env_all).unwrap());
    assert!(why.starts_with("waiting for 1 CI fix(es) from f00df00df00d"), "{why}");
    // Mode "any": the latest round has a fix in; the older round is not read.
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
}

#[test]
fn any_mode_proceeds_past_the_max_wait_with_an_event() {
    let mut l = lab();
    any_mode(&mut l);
    ci_fix_from(&l.store, "ci-00000000000000aa", UnitStatus::BlockedBuild, 25, LATEST);
    let active = only_push_active;
    let env = l.env(&active);
    assert!(matches!(ci::submit(&l.store, &env).unwrap(), Step::Ran(_)));
    assert_eq!(l.count("push"), 1);
    assert!(
        train_events(&l.store)
            .iter()
            .any(|e| e.contains("proceeds past [ci] submit_after_fixes_max_wait") && e.contains("ci-00000000000000aa")),
        "{:?}",
        train_events(&l.store)
    );
}
