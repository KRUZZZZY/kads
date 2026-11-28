//! End-to-end tests of `kads run`, `kads stop` and the pid file. Each test builds a temporary
//! git repository, a temporary home with a hand-written minimal config, and a fake provider whose
//! scripted sessions write files and commit them. No model is called and no network is used.
//!
//! The fake script is read when a runner is built, so a script holds the steps for the one
//! session the next `run` starts. Tests rewrite it between runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{DateTime, Utc};
use kads_core::model::{EventKind, LaneRole, UnitStatus};
use kads_core::records::{EventRecord, SessionRecord};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

const T0: &str = "2026-11-16T12:00:00Z";
const T1: &str = "2026-11-16T12:00:05Z";
const T2: &str = "2026-11-16T12:00:10Z";

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    worktrees: PathBuf,
    fake: PathBuf,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// A temporary repository on `main` with one commit, and a home whose config points at it.
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let worktrees = root.join("worktrees");
    let home = root.join("home");
    let fake = root.join("fake.json");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["config", "user.name", "fixture"]);
    git(&repo, &["config", "user.email", "fixture@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    write(&repo.join("README.md"), "fixture\n");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);

    let fx = Fixture { _tmp: tmp, home, repo, worktrees, fake };
    fs::create_dir_all(&fx.home).unwrap();
    fs::create_dir_all(&fx.worktrees).unwrap();
    write_config(&fx, "");
    fx
}

/// The config files. `policy_extra` is appended to policy.toml.
fn write_config(fx: &Fixture, policy_extra: &str) {
    let repo = fx.repo.display();
    write(
        &fx.home.join("repo.toml"),
        &format!(
            r#"[repo]
name = "fixture"
path = "{repo}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[report]
dir = "reports"

[negctl]
product_globs = ["src/**"]
not_product_globs = ["tests/**", "reports/**"]
test_globs = ["tests/**"]
test_command = "sh tests/t.sh"

[resources]
network_gate = false
ram_floor_gb = 0.0
disk_floor_gb = 0.0
btrfs_metadata_floor_gb = 0.0
btrfs_unallocated_floor_gb = 0.0
"#,
            fx.worktrees.display()
        ),
    );
    write(
        &fx.home.join("providers.toml"),
        &format!(
            r#"[[provider]]
name = "fakep"
adapter = "fake"
env = {{ KADS_FAKE_SCRIPT = "{}" }}

[[model]]
id = "fake-m"
provider = "fakep"
slots = 2

# D-107: the reviewer is of another family than the fixer.
[[model]]
id = "fake-r"
provider = "fakep"
family = "reviewers"
"#,
            fx.fake.display()
        ),
    );
    write(&fx.home.join("lanes.toml"), LANES);
    write(
        &fx.home.join("schedule.toml"),
        "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n",
    );
    write(
        &fx.home.join("policy.toml"),
        &format!("[global]\ntick = \"1s\"\n{policy_extra}"),
    );
}

const LANES: &str = r#"[[lane]]
name = "fixer"
kind = "bug"
role = "fix"
runner = { model = "fake-m" }
max_pct = 1.0

[[lane]]
name = "reviewer"
role = "review"
runner = { model = "fake-r" }
"#;

fn kads(home: &Path, now: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
    cmd.arg("--home").arg(home);
    if let Some(now) = now {
        cmd.arg("--now").arg(now);
    }
    cmd.args(args).output().expect("run kads")
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn db(home: &Path) -> PathBuf {
    home.join("state").join("kads.db")
}

fn store(home: &Path) -> Store {
    Store::open(&db(home)).expect("open store")
}

fn unit_status(home: &Path, id: &str) -> UnitStatus {
    store(home).get_unit(id).unwrap().expect("unit exists").status
}

fn usage() -> Value {
    json!({
        "requests": 1, "input": 0, "output": 0, "cache_read": 0,
        "cache_write": 0, "peak_ctx": 0, "cost_usd": 0.0
    })
}

/// One scripted session: `files` are written into the worktree, `commit` commits them, and
/// `report` is the reply text.
fn step(files: Value, commit: Option<&str>, report: Option<&str>) -> Value {
    json!({
        "lines": ["fake session"],
        "rc": 0,
        "delay_ms": 0,
        "outcome": null,
        "until": null,
        "files": files,
        "commit_message": commit,
        "report": report,
        "identity": null,
        "usage": usage(),
        "session_id": null
    })
}

/// A fix session on B1: a source change, a test that passes only with it, and the report.
fn fix_step() -> Value {
    step(
        json!([
            ["src/lib.txt", "FIXED\n"],
            ["tests/t.sh", "grep -q FIXED src/lib.txt\n"],
            [
                "reports/cluster-B1.md",
                "# B1\n\nFIXED\n\nSelf-check: sh tests/t.sh fails without the change and passes with it.\n"
            ]
        ]),
        Some("fix B1: write FIXED"),
        None,
    )
}

/// A review that accepts.
fn review_step() -> Value {
    step(
        json!([]),
        None,
        Some("Review of B1.\n\n```json\n{\"verdict\":\"ACCEPT\",\"summary\":\"ok\"}\n```\n"),
    )
}

fn write_fake(fx: &Fixture, steps: Vec<Value>) {
    write(&fx.fake, &serde_json::to_string_pretty(&steps).unwrap());
}

fn add_b1(fx: &Fixture) {
    let out = kads(&fx.home, Some(T0), &["unit", "add", "B1", "--kind", "bug", "--title", "t"]);
    assert_eq!(code(&out), 0, "unit add: {}{}", text(&out.stdout), text(&out.stderr));
}

/// Events of one kind, as the `log --json` lines.
fn events_of(home: &Path, kind: &str) -> Vec<Value> {
    let out = kads(home, Some(T2), &["log", "--kind", kind, "--json", "--limit", "0"]);
    assert_eq!(code(&out), 0, "log: {}", text(&out.stderr));
    text(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect()
}

/// Events of one kind read from the store. Used where `kads log` cannot run (a rejected config).
fn store_events_of(home: &Path, kind: EventKind) -> Vec<Value> {
    let rows = store(home)
        .events(&EventFilter { kind: Some(kind), ..EventFilter::default() })
        .unwrap();
    rows.iter()
        .map(|e| json!({ "summary": e.summary, "data": e.data }))
        .collect()
}

fn run_once(fx: &Fixture, now: &str) -> Output {
    kads(&fx.home, Some(now), &["run", "--once"])
}

#[test]
fn once_runs_fix_then_review_and_accepts() {
    let fx = fixture();
    write_fake(&fx, vec![fix_step()]);
    add_b1(&fx);

    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::InQa);

    write_fake(&fx, vec![review_step()]);
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::Accepted);

    assert_eq!(events_of(&fx.home, "dispatch").len(), 2, "one dispatch event per start");
    let export = fx.home.join("state").join("exports").join("ACCEPTED.tsv");
    assert!(export.is_file(), "accepted export at {}", export.display());
}

#[test]
fn stop_before_run_starts_nothing_and_marks_request_done() {
    let fx = fixture();
    write_fake(&fx, vec![fix_step()]);
    add_b1(&fx);

    let out = kads(&fx.home, Some(T0), &["stop", "--queue"]);
    assert_eq!(code(&out), 0, "stop --queue: {}", text(&out.stderr));

    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::Queued, "no session started");
    assert!(events_of(&fx.home, "dispatch").is_empty());
    assert!(store(&fx.home).pending_control().unwrap().is_empty(), "stop marked done");
}

#[test]
fn stop_without_a_supervisor_refuses_and_queues_nothing() {
    let fx = fixture();

    let out = kads(&fx.home, Some(T0), &["stop"]);
    assert_eq!(code(&out), 1, "stop: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(
        text(&out.stdout).contains(
            "no supervisor is running; nothing to stop (use --queue to stop the next run)"
        ),
        "message: {}",
        text(&out.stdout)
    );
    if db(&fx.home).exists() {
        assert!(store(&fx.home).pending_control().unwrap().is_empty(), "nothing queued");
    }

    // With --queue the old behaviour holds: the request waits for the next run.
    let out = kads(&fx.home, Some(T0), &["stop", "--queue"]);
    assert_eq!(code(&out), 0, "stop --queue: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(store(&fx.home).pending_control().unwrap().len(), 1, "queued");
}

#[test]
fn unbuildable_runner_is_one_failure_then_the_lane_rests() {
    // The fake script is never written, so the fake provider cannot build a runner for `fixer`.
    let fx = fixture();
    add_b1(&fx);

    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));

    let failures: Vec<Value> = store_events_of(&fx.home, EventKind::Supervisor)
        .into_iter()
        .filter(|e| e["summary"].as_str().is_some_and(|s| s.contains("cannot start")))
        .collect();
    assert_eq!(failures.len(), 1, "one failure event across two runs: {failures:?}");
    let summary = failures[0]["summary"].as_str().unwrap();
    assert!(summary.starts_with("lane fixer cannot start: "), "summary: {summary}");
    assert!(events_of(&fx.home, "dispatch").is_empty(), "no dispatch event");
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::Queued, "no claim");

    // The rest is in the store, and `why` explains the hold.
    let out = kads(&fx.home, Some(T2), &["why", "fixer"]);
    assert_eq!(code(&out), 0, "why: {}{}", text(&out.stdout), text(&out.stderr));
    // stream/rest: a runner that cannot be built is the lane's config, so the lane alone rests.
    assert!(text(&out.stdout).contains("lane_resting"), "why: {}", text(&out.stdout));

    // Doctor names the gate, not a missing unit: B1 is ready but the lane cannot start.
    let out = kads(&fx.home, Some(T2), &["doctor", "--json"]);
    let findings: Value = serde_json::from_str(&text(&out.stdout)).expect("doctor json");
    let lane_ready: Vec<&str> = findings
        .as_array()
        .expect("findings array")
        .iter()
        .filter(|f| f["rule"] == "lane-ready" && f["severity"] == "info")
        .filter_map(|f| f["message"].as_str())
        .collect();
    assert!(
        lane_ready.iter().any(|m| m.starts_with("lane fixer cannot start: lane_resting")
            && m.contains("1 ready unit(s) waiting: B1")),
        "lane-ready findings: {lane_ready:?}"
    );
}

#[test]
fn rejected_edit_keeps_previous_config_and_dispatch_continues() {
    let fx = fixture();
    write_fake(&fx, vec![fix_step()]);
    add_b1(&fx);
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::InQa);

    // An unknown key is an error in lanes.toml (deny_unknown_fields).
    write(
        &fx.home.join("lanes.toml"),
        &LANES.replace("max_pct = 1.0", "max_pctt = 1.0"),
    );
    write_fake(&fx, vec![review_step()]);
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));

    let rejected = store_events_of(&fx.home, EventKind::ConfigRejected);
    assert_eq!(rejected.len(), 1, "the bad content is reported once");
    let errors = rejected[0]["data"]["errors"].to_string();
    assert!(errors.contains("lanes.toml"), "error names the file: {errors}");
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::Accepted, "previous config still dispatches");
}

fn notify_fixture(fx: &Fixture) -> PathBuf {
    notify_fixture_with(fx, "")
}

/// As [`notify_fixture`], with `notify_extra` lines added to the `[notify]` table.
fn notify_fixture_with(fx: &Fixture, notify_extra: &str) -> PathBuf {
    let notified = fx.home.join("notified");
    let script = fx.home.join("notify.sh");
    write(
        &script,
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n", notified.display()),
    );
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    write_config(fx, &format!("\n[notify]\ncommand = [\"{}\"]\n{notify_extra}", script.display()));
    notified
}

fn append_notify(fx: &Fixture, summary: &str, severity: &str) {
    let at: DateTime<Utc> = T0.parse().unwrap();
    let event = EventRecord::new(EventKind::Notify, "test", summary)
        .at(at)
        .data(json!({ "severity": severity }));
    store(&fx.home).append_event(&event).unwrap();
}

#[test]
fn pipeline_notice_is_sent_once_across_cycles() {
    let fx = fixture();
    let notified = notify_fixture(&fx);

    // The first start sets the cursor; nothing is sent yet.
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(!notified.exists(), "first start sends no history");

    append_notify(&fx, "pipeline notice A", "pipeline");
    append_notify(&fx, "digest line B", "digest");
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));
    let out = run_once(&fx, T2);
    assert_eq!(code(&out), 0, "run 3: {}{}", text(&out.stdout), text(&out.stderr));

    let sent = fs::read_to_string(&notified).expect("notify script ran");
    assert_eq!(sent, "pipeline notice A\n", "pipeline notice sent exactly once; digest not sent by the hook");
}

#[test]
fn min_severity_info_also_sends_info_notices_never_digest() {
    let fx = fixture();
    let notified = notify_fixture_with(&fx, "min_severity = \"info\"\n");

    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    append_notify(&fx, "info notice C", "info");
    append_notify(&fx, "digest line D", "digest");
    append_notify(&fx, "pipeline notice E", "pipeline");
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));

    let sent = fs::read_to_string(&notified).expect("notify script ran");
    assert_eq!(sent, "info notice C\npipeline notice E\n", "info and pipeline sent; digest never by the hook");
}

#[test]
fn long_running_session_gets_one_notice_and_is_not_killed() {
    let fx = fixture();
    // Started at 05:00; the fake provider's long_notice_h is the default 6 h, and the run is at 12:00.
    let started: DateTime<Utc> = "2026-11-16T05:00:00Z".parse().unwrap();
    let session = SessionRecord {
        id: 0,
        unit: "B1".to_string(),
        lane: "fixer".to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        account: Some("work".to_string()),
        model: "fake-m".to_string(),
        adapter: "fake".to_string(),
        started,
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        // Every session row names its owner process (D-46). The owner here is a live kads process
        // (a stand-in whose command line names kads), so the session is long but not lost.
        pid: None,
        detail: String::new(),
    };
    // `; :` keeps the shell from replacing itself with `sleep`, which would drop `kads` from the
    // command line that the liveness check reads.
    let mut owner = Command::new("sh").args(["-c", "sleep 300; :", "kads"]).spawn().unwrap();
    let session = SessionRecord { pid: Some(owner.id()), ..session };
    store(&fx.home).start_session(&session).unwrap();

    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));
    let _ = owner.kill();
    let _ = owner.wait();

    let notices: Vec<Value> = store_events_of(&fx.home, EventKind::Notify)
        .into_iter()
        .filter(|e| e["summary"].as_str().is_some_and(|s| s.contains("has run")))
        .collect();
    assert_eq!(notices.len(), 1, "one notice per session: {notices:?}");
    let summary = notices[0]["summary"].as_str().unwrap();
    assert_eq!(
        summary,
        "session on B1 (fixer, fake-m) has run 7.0 h \u{2014} nothing was killed",
        "{summary}"
    );
    assert_eq!(notices[0]["data"]["severity"], "pipeline");
    let still = store(&fx.home).running_sessions().unwrap();
    assert_eq!(still.len(), 1, "the session keeps running");
}

#[test]
fn notices_recorded_before_first_start_are_not_replayed() {
    let fx = fixture();
    let notified = notify_fixture(&fx);
    // Recorded before the supervisor ever ran on this home.
    store(&fx.home); // creates the database
    append_notify(&fx, "old pipeline notice", "pipeline");

    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(!notified.exists(), "history is not sent on first start");
}

/// Writes policy.toml with a notify command and, when `ci_bad`, a `[ci]` table with no push_policy.
/// That is the one bad finding the doctor job sees in this fixture. Writes only policy.toml, so the
/// schedule set by the test is kept.
fn doctor_policy(fx: &Fixture, ci_bad: bool) {
    let script = fx.home.join("notify.sh");
    let ci = if ci_bad { "[ci]\nenabled = true\npush_policy = \"\"\n" } else { "" };
    write(
        &fx.home.join("policy.toml"),
        &format!(
            "[global]\ntick = \"1s\"\n\n[notify]\ncommand = [\"{}\"]\n{ci}",
            script.display()
        ),
    );
}

#[test]
fn doctor_bad_findings_are_noticed_once_per_distinct_set() {
    let fx = fixture();
    let notified = notify_fixture(&fx);
    write(
        &fx.home.join("schedule.toml"),
        "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n\n\
         [[job]]\nname = \"doctor\"\ntask = \"doctor\"\nevery = \"1s\"\n",
    );
    const BAD: &str = "CI is enabled without a push_policy";

    // Run 1 sets the notify cursor, and the doctor finds nothing bad.
    doctor_policy(&fx, false);
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));

    // Run 2: the bad finding is new, so one pipeline notice is sent in the same cycle.
    doctor_policy(&fx, true);
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));
    let sent = fs::read_to_string(&notified).expect("notify script ran");
    assert_eq!(sent.lines().count(), 1, "one notice for the new set: {sent}");

    // Run 3: the same set again, so no new notice.
    let out = run_once(&fx, T2);
    assert_eq!(code(&out), 0, "run 3: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(fs::read_to_string(&notified).unwrap(), sent, "unchanged set sends nothing");
    assert_eq!(
        store(&fx.home).kv_get("doctor.last_bad").unwrap().as_deref(),
        Some(BAD),
        "kv holds the set last noticed"
    );

    // A clean run clears the set; the same finding returning is noticed again.
    doctor_policy(&fx, false);
    let out = run_once(&fx, "2026-11-16T12:00:15Z");
    assert_eq!(code(&out), 0, "clean run: {}{}", text(&out.stdout), text(&out.stderr));
    doctor_policy(&fx, true);
    let out = run_once(&fx, "2026-11-16T12:00:20Z");
    assert_eq!(code(&out), 0, "recurrence: {}{}", text(&out.stdout), text(&out.stderr));

    let sent = fs::read_to_string(&notified).expect("notify script ran");
    let lines: Vec<&str> = sent.lines().collect();
    assert_eq!(lines.len(), 2, "one notice per distinct set, and the recurrence: {sent}");
    for line in lines {
        assert_eq!(line, format!("doctor: 1 bad finding(s): {BAD}"), "notice text");
    }
}

#[test]
fn live_loop_stops_on_kads_stop_and_on_sigterm() {
    let fx = fixture();
    write_fake(&fx, vec![]);
    let pid_path = fx.home.join("state").join("kads.pid");

    // `kads stop` ends the loop at its next cycle and removes the pid file.
    let mut live = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .arg("run")
        .spawn()
        .expect("start kads run");
    assert!(wait_until(|| pid_path.exists(), 10), "pid file written");
    let out = kads(&fx.home, None, &["stop"]);
    assert_eq!(code(&out), 0, "stop: {}", text(&out.stderr));
    let status = wait_exit(&mut live, 15).expect("loop exits after stop");
    assert!(status.success(), "clean exit after stop");
    assert!(!pid_path.exists(), "pid file removed after stop");

    // A fresh run is not stopped by the request that was already handled.
    let mut live = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .arg("run")
        .spawn()
        .expect("start kads run again");
    assert!(wait_until(|| pid_path.exists(), 10), "pid file written again");
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert!(live.try_wait().unwrap().is_none(), "the loop keeps running without a request");

    // SIGTERM stops it the same way.
    let killed = Command::new("kill")
        .args(["-TERM", &live.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success());
    let status = wait_exit(&mut live, 15).expect("loop exits after SIGTERM");
    assert!(status.success(), "clean exit after SIGTERM");
    assert!(!pid_path.exists(), "pid file removed after SIGTERM");
}

#[test]
fn live_loop_rejects_a_bad_edit_then_applies_the_fix() {
    let fx = fixture();
    write_fake(&fx, vec![]);
    let pid_path = fx.home.join("state").join("kads.pid");
    let mut live = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .arg("run")
        .spawn()
        .expect("start kads run");
    assert!(wait_until(|| pid_path.exists(), 10), "pid file written");

    let count = |kind: EventKind| store_events_of(&fx.home, kind).len();
    write(&fx.home.join("lanes.toml"), &LANES.replace("max_pct = 1.0", "max_pctt = 1.0"));
    assert!(
        wait_until(|| count(EventKind::ConfigRejected) == 1, 10),
        "the bad edit is rejected in the loop"
    );

    // The same bad content is not reported again on later cycles.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert_eq!(count(EventKind::ConfigRejected), 1, "reported once per distinct content");

    // Identical content to the live config would be no change, so the fix differs from it.
    write(&fx.home.join("lanes.toml"), &LANES.replace("max_pct = 1.0", "max_pct = 0.9"));
    assert!(
        wait_until(|| count(EventKind::ConfigChange) == 1, 10),
        "the fixed file is applied in the loop"
    );

    let out = kads(&fx.home, None, &["stop"]);
    assert_eq!(code(&out), 0, "stop: {}", text(&out.stderr));
    let status = wait_exit(&mut live, 15).expect("loop exits after stop");
    assert!(status.success());
    assert!(!pid_path.exists());
}

/// A live loop with two queued units and a prepare step that outlasts several dispatch ticks.
/// The first unit is dispatched and sits in prepare, with no session record yet; the caps under
/// test allow one fix session, so the second unit must not be dispatched while the first prepares.
/// Returns the dispatch events seen while the first unit was still in prepare.
fn dispatches_during_prepare(policy_extra: &str, max_open: u32) -> Vec<Value> {
    let fx = fixture();
    write_config(&fx, policy_extra);
    let repo_toml = fx.home.join("repo.toml");
    let mut repo = fs::read_to_string(&repo_toml).unwrap();
    repo.push_str("\n[commands]\nprepare = \"sleep 6\"\n");
    write(&repo_toml, &repo);
    let lanes = LANES.replace("max_pct = 1.0", &format!("max_pct = 1.0\nmax_open = {max_open}"));
    write(&fx.home.join("lanes.toml"), &lanes);
    write_fake(&fx, vec![fix_step()]);
    for id in ["B1", "B2"] {
        let out = kads(&fx.home, Some(T0), &["unit", "add", id, "--kind", "bug", "--title", "t"]);
        assert_eq!(code(&out), 0, "unit add {id}: {}{}", text(&out.stdout), text(&out.stderr));
    }

    let mut live = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .arg("run")
        .spawn()
        .expect("start kads run");
    let dispatches = || store_events_of(&fx.home, EventKind::Dispatch);
    assert!(wait_until(|| !dispatches().is_empty(), 10), "the first unit is dispatched");
    // Three more ticks (tick = 1s) while the first unit is still in its 6 s prepare.
    std::thread::sleep(std::time::Duration::from_millis(3000));
    let seen = dispatches();
    let sessions = store(&fx.home).running_sessions().unwrap();
    assert!(sessions.is_empty(), "the first unit is still in prepare: {sessions:?}");

    let out = kads(&fx.home, None, &["stop"]);
    assert_eq!(code(&out), 0, "stop: {}", text(&out.stderr));
    let status = wait_exit(&mut live, 60).expect("loop exits after stop");
    assert!(status.success(), "clean exit after stop");
    seen
}

#[test]
fn a_unit_in_prepare_holds_its_global_max_concurrent_slot() {
    let seen = dispatches_during_prepare("max_concurrent = 1\n", 0);
    assert_eq!(seen.len(), 1, "max_concurrent 1: one dispatch while the first unit prepares: {seen:?}");
}

#[test]
fn a_unit_in_prepare_holds_its_lane_max_open_slot() {
    let seen = dispatches_during_prepare("", 1);
    assert_eq!(seen.len(), 1, "max_open 1: one dispatch while the first unit prepares: {seen:?}");
}

fn wait_until(mut cond: impl FnMut() -> bool, secs: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

fn wait_exit(child: &mut std::process::Child, secs: u64) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

#[test]
fn stale_pid_file_is_replaced_and_removed_on_exit() {
    let fx = fixture();
    let pid_path = fx.home.join("state").join("kads.pid");

    // A live process that is not a kads run: this test process.
    write(&pid_path, &format!("{}\n", std::process::id()));
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "live non-kads pid must not block: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(!pid_path.exists(), "pid file removed on exit");

    // A dead pid.
    let mut child = Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    write(&pid_path, &format!("{dead}\n"));
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "dead pid: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(!pid_path.exists());

    // kads status shows the pid file when one exists.
    write(&pid_path, &format!("{}\n", std::process::id()));
    let out = kads(&fx.home, Some(T0), &["status"]);
    assert!(text(&out.stdout).contains("supervisor: pid file names pid"), "status: {}", text(&out.stdout));
    fs::remove_file(&pid_path).unwrap();
}

#[test]
fn live_kads_run_refuses_a_second_supervisor() {
    // Stand-in for a running `kads run`: a shell whose command line reads `kads run`. A real
    // supervisor is not used, so the test holds no store lock and spends nothing.
    let fx = fixture();
    let mut surrogate = Command::new("sh")
        .args(["-c", "sleep 15; :", "kads", "run"])
        .spawn()
        .expect("start surrogate");
    let pid = surrogate.id();
    let pid_path = fx.home.join("state").join("kads.pid");
    write(&pid_path, &format!("{pid}\n"));

    let out = run_once(&fx, T0);
    let _ = surrogate.kill();
    let _ = surrogate.wait();
    assert_eq!(code(&out), 1, "second supervisor refused: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(
        text(&out.stderr).contains(&format!("already running as pid {pid}")),
        "stderr: {}",
        text(&out.stderr)
    );
    assert_eq!(fs::read_to_string(&pid_path).unwrap().trim(), pid.to_string(), "refused run leaves the file");
    fs::remove_file(&pid_path).unwrap();
}

// Python: test_notify.py, the several-backends, none-backend and failing-command cases. A notice
// goes to every target that takes it: a failed target is noted, the next target still runs, an
// empty command (backend none) sends nothing and is not an error, and a failing command never
// stops the cycle.

/// A notify script that appends its arguments to `<home>/notified`, and the path of that file.
fn recording_script(fx: &Fixture) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let notified = fx.home.join("notified");
    let script = fx.home.join("record.sh");
    write(&script, &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n", notified.display()));
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    (script, notified)
}

fn notify_failures(home: &Path) -> Vec<Value> {
    store_events_of(home, EventKind::Supervisor)
        .into_iter()
        .filter(|e| e["summary"].as_str().is_some_and(|s| s.starts_with("notify failed")))
        .collect()
}

#[test]
fn one_failing_notify_target_does_not_stop_the_other_targets() {
    let fx = fixture();
    let (script, notified) = recording_script(&fx);
    write_config(
        &fx,
        &format!(
            "\n[notify]\n[[notify.targets]]\nname = \"bogus\"\ncommand = [\"/nonexistent/kads-test-notify\"]\n\
             [[notify.targets]]\nname = \"file\"\ncommand = [\"{}\"]\n",
            script.display()
        ),
    );
    assert_eq!(code(&run_once(&fx, T0)), 0, "first start sends no history");

    append_notify(&fx, "first notice", "pipeline");
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    append_notify(&fx, "second notice", "pipeline");
    let out = run_once(&fx, T2);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));

    assert_eq!(fs::read_to_string(&notified).unwrap(), "first notice\nsecond notice\n");
    let failures = notify_failures(&fx.home);
    assert_eq!(failures.len(), 2, "one note per failed send: {failures:?}");
    assert!(failures[0]["summary"].as_str().unwrap().contains("(bogus)"));
}

#[test]
fn an_empty_notify_command_sends_nothing_without_error() {
    let fx = fixture();
    let (_script, notified) = recording_script(&fx);
    // An empty command is the backend none. A target with an empty command is refused by validation,
    // so this is the implicit route with `command = []`.
    write_config(&fx, "\n[notify]\ncommand = []\n");
    assert_eq!(code(&run_once(&fx, T0)), 0);

    append_notify(&fx, "a notice nobody gets", "pipeline");
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(!notified.exists(), "no command ran");
    assert!(notify_failures(&fx.home).is_empty(), "backend none is not a failure");
}

#[test]
fn a_failing_notify_command_is_noted_and_the_cycle_continues() {
    let fx = fixture();
    write_config(&fx, "\n[notify]\ncommand = [\"false\"]\n");
    assert_eq!(code(&run_once(&fx, T0)), 0);

    append_notify(&fx, "first notice", "pipeline");
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "a failing command does not fail the run: {}{}", text(&out.stdout), text(&out.stderr));
    append_notify(&fx, "second notice", "pipeline");
    let out = run_once(&fx, T2);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));

    let failures = notify_failures(&fx.home);
    assert_eq!(failures.len(), 2, "each failed send is noted and the cycle moves on: {failures:?}");
}

// ----- worktree-gc (D-104) -----------------------------------------------------------------

/// A unit worktree `kads-<id>` with a build directory, and its unit (queued, status since T0).
fn gc_unit(fx: &Fixture, id: &str) -> PathBuf {
    let wt = fx.worktrees.join(format!("kads-{id}"));
    git(&fx.repo, &["worktree", "add", "-q", "-b", &format!("bugs/{id}"), wt.to_str().unwrap(), "main"]);
    write(&wt.join("build/obj.o"), "object\n");
    let at = DateTime::parse_from_rfc3339(T0).unwrap().with_timezone(&Utc);
    let mut u = kads_core::records::Unit::new(id, kads_core::model::UnitKind::Bug, id, at);
    u.status = UnitStatus::Queued;
    u.data = json!({ "worktree": wt.display().to_string() });
    store(&fx.home).upsert_unit(&u).unwrap();
    wt
}

fn gc_config(fx: &Fixture, floor: f64) {
    let repo = fs::read_to_string(fx.home.join("repo.toml")).unwrap();
    let repo = repo.replace("disk_floor_gb = 0.0", &format!("disk_floor_gb = {floor:.1}"));
    let repo = if repo.contains("[worktree_gc]") { repo } else { format!("{repo}\n[worktree_gc]\nenabled = true\npressure_every = \"10m\"\n") };
    write(&fx.home.join("repo.toml"), &repo);
    write(
        &fx.home.join("schedule.toml"),
        "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n\n[[job]]\nname = \"worktree-gc\"\ntask = \"worktree-gc\"\nevery = \"1d\"\n",
    );
}

fn gc_last_run(fx: &Fixture) -> Option<String> {
    store(&fx.home).kv_get("job.worktree-gc.last_run").unwrap()
}

#[test]
fn disk_pressure_runs_worktree_gc_before_its_interval_rate_limited() {
    let fx = fixture();
    gc_config(&fx, 0.0);
    let wt = gc_unit(&fx, "q1");
    // The daily job ran an hour ago: not due by its schedule.
    store(&fx.home).kv_set("job.worktree-gc.last_run", "2026-11-16T11:00:00+00:00", Utc::now()).unwrap();

    // No pressure: nothing runs.
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(gc_last_run(&fx).as_deref(), Some("2026-11-16T11:00:00+00:00"));
    assert!(wt.join("build/obj.o").exists());

    // Free disk under the floor: the job runs at once, with the idle age dropped for builds.
    gc_config(&fx, 1.0e9);
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert!(!wt.join("build").exists(), "the young queued unit's build was stripped under pressure");
    assert!(wt.join("README.md").exists(), "the worktree itself stays");
    let gc = events_of(&fx.home, "housekeeping");
    assert!(
        gc.iter().any(|e| e["actor"] == "worktree-gc" && e["data"]["action"] == "strip-build" && e["data"]["pressure"] == true),
        "{gc:#?}"
    );
    let ran = gc_last_run(&fx).unwrap();

    // Still under pressure five seconds later: pressure_every (10m) holds the next run back.
    write(&wt.join("build/obj.o"), "object\n");
    let out = run_once(&fx, T1);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(gc_last_run(&fx).unwrap(), ran);
    assert!(wt.join("build/obj.o").exists());
}

// D-117: a key from a newer kads makes the supervisor run on its last good config; after ten
// minutes of that the owner gets one pipeline notice. Read-only views keep working with a warning;
// `kads config check` still refuses the file.
#[test]
fn a_rejected_config_is_noticed_after_ten_minutes_and_readers_still_read() {
    let fx = fixture();
    let out = run_once(&fx, T0);
    assert_eq!(code(&out), 0, "run 1: {}{}", text(&out.stdout), text(&out.stderr));
    write(&fx.home.join("lanes.toml"), &format!("{LANES}future_knob = 3\n"));

    let notices = |fx: &Fixture| -> Vec<String> {
        store_events_of(&fx.home, EventKind::Notify)
            .iter()
            .map(|e| e["summary"].as_str().unwrap().to_string())
            .filter(|s| s.contains("config on disk rejected for"))
            .collect()
    };
    let out = run_once(&fx, "2026-11-16T12:01:00Z");
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert!(notices(&fx).is_empty(), "not yet: under ten minutes");
    let out = run_once(&fx, "2026-11-16T12:12:00Z");
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    let n = notices(&fx);
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].contains("rejected for 11 min") && n[0].contains("lanes.toml"), "{}", n[0]);
    let out = run_once(&fx, "2026-11-16T12:30:00Z");
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(notices(&fx).len(), 1, "once per rejection spell");

    let status = kads(&fx.home, Some(T2), &["status"]);
    assert_eq!(code(&status), 0, "status reads leniently: {}", text(&status.stderr));
    assert!(text(&status.stderr).contains("unknown field `future_knob`"), "{}", text(&status.stderr));
    let why = kads(&fx.home, Some(T2), &["why"]);
    assert_eq!(code(&why), 0, "why reads leniently: {}", text(&why.stderr));
    let check = kads(&fx.home, Some(T2), &["config", "check"]);
    assert_ne!(code(&check), 0, "config check stays strict");

    // Fixed: the spell ends; a later rejection starts a new one.
    write(&fx.home.join("lanes.toml"), LANES);
    let out = run_once(&fx, "2026-11-16T12:31:00Z");
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(store(&fx.home).kv_get("config.rejected.since").unwrap(), None);
}

/// D-183 (live 2026-11-27/28, nine voided reviews): a fix job outlives its session row while it runs
/// its post-session checks (here a negative control whose test takes 4 s a run). The recovery sweep
/// used to see a unit in `fixing` with no running session row, older than `session_lost_after`, and
/// release it to `queued` under the job (`released: no session for N min`); it was claimed a second
/// time on the same worktree, the first job then set it in-qa, and its review ran beside the second
/// fix session. A unit whose job thread is alive is not stuck, whatever its session row says.
#[test]
fn a_unit_whose_fix_job_is_in_its_post_session_checks_is_not_released_or_claimed_twice() {
    let fx = fixture();
    write_config(&fx, "\n[reliability]\nsession_lost_after = \"1s\"\n");
    let repo_toml = fx.home.join("repo.toml");
    let repo = fs::read_to_string(&repo_toml).unwrap();
    write(&repo_toml, &repo.replace("test_command = \"sh tests/t.sh\"", "test_command = \"sleep 4; sh tests/t.sh\""));
    // Only the fix lane: the review is not under test here.
    write(&fx.home.join("lanes.toml"), &LANES[..LANES.find("[[lane]]\nname = \"reviewer\"").unwrap()]);
    write_fake(&fx, vec![fix_step()]);
    add_b1(&fx);

    let mut live = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .arg("run")
        .spawn()
        .expect("start kads run");
    let reached = wait_until(|| unit_status(&fx.home, "B1") == UnitStatus::InQa, 90);
    // Two more ticks after in-qa, so a second claim made in the window would show.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let out = kads(&fx.home, None, &["stop"]);
    assert_eq!(code(&out), 0, "stop: {}", text(&out.stderr));
    let status = wait_exit(&mut live, 90).expect("loop exits after stop");
    assert!(status.success(), "clean exit after stop");

    let releases: Vec<Value> = store_events_of(&fx.home, EventKind::Supervisor)
        .into_iter()
        .filter(|e| e["summary"].as_str().is_some_and(|s| s.contains("released: no session")))
        .collect();
    assert!(releases.is_empty(), "released under its own job: {releases:?}");
    assert!(reached, "B1 reaches in-qa");
    let dispatches = store_events_of(&fx.home, EventKind::Dispatch);
    assert_eq!(dispatches.len(), 1, "one fix session, never a second claim: {dispatches:?}");
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::InQa);
}
