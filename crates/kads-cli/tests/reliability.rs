//! Stall detection, recovery notices, heartbeats and the reliability doctor rules (D-45), and the
//! self-recovery sweep and outside-usage flags (REL-b, D-46). Each test builds a temporary git
//! repository and a temporary home, and runs the built `kads` binary at fixed `--now` clocks. The
//! fake provider stands in for the model; no model is called and no network is used. Notices go to
//! a temporary script that appends its text to a file, never to the real `notify-me`. Processes
//! the tests start are the only ones they signal, and liveness is read from /proc.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use kads_core::model::{BlockKind, LaneRole, UnitStatus, WindowKind};
use kads_core::records::{AccountBlock, Rest, SessionRecord};
use kads_job::ledger::{self, LedgerKind};
use kads_store::Store;
use serde_json::{json, Value};

const T0: &str = "2026-11-16T12:00:00Z";

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    worktrees: PathBuf,
    fake: PathBuf,
    notify_log: PathBuf,
}

/// The clock `minutes` after T0, RFC 3339.
fn at(minutes: i64) -> String {
    let t0: DateTime<Utc> = DateTime::parse_from_rfc3339(T0).unwrap().with_timezone(&Utc);
    (t0 + Duration::minutes(minutes)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// A temporary repository with one commit, and a home whose config points at it. `policy_extra` is
/// appended to policy.toml after `[notify]`, which always sends to the temporary notify script.
fn fixture(policy_extra: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let worktrees = root.join("worktrees");
    let home = root.join("home");
    let fake = root.join("fake.json");
    let notify_log = root.join("notify.log");
    let notify_script = root.join("notify.sh");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["config", "user.name", "fixture"]);
    git(&repo, &["config", "user.email", "fixture@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    write(&repo.join("README.md"), "fixture\n");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    write(&notify_script, &format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", notify_log.display()));
    fs::set_permissions(&notify_script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let fx = Fixture { _tmp: tmp, home, repo, worktrees, fake, notify_log };
    fs::create_dir_all(&fx.home).unwrap();
    fs::create_dir_all(&fx.worktrees).unwrap();
    write_config(&fx, &notify_script, policy_extra);
    fx
}

fn write_config(fx: &Fixture, notify_script: &Path, policy_extra: &str) {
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

# The reviewer runs another family than the fixer: a reviewer never shares a fixer's family (D-107).
[[model]]
id = "fake-r"
provider = "fakep"
family = "fake-review"
slots = 2
"#,
            fx.fake.display()
        ),
    );
    write(
        &fx.home.join("accounts.toml"),
        "[[account]]\nname = \"work\"\nprovider = \"fakep\"\nbrake_five_hour_pct = 40.0\ncheck_config_dir = false\n",
    );
    // The brake is read from a configured window, so the five-hour window is declared here.
    write(
        &fx.home.join("quotas.toml"),
        "[[window]]\naccount = \"work\"\nwindow = \"five_hour\"\n",
    );
    write(&fx.home.join("lanes.toml"), LANES);
    write(
        &fx.home.join("schedule.toml"),
        "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n",
    );
    write(
        &fx.home.join("policy.toml"),
        &format!(
            "[global]\ntick = \"1s\"\n\n[notify]\ncommand = [\"{}\"]\n\n{policy_extra}",
            notify_script.display()
        ),
    );
}

/// The fixer draws on the `work` account, so a brake on that account blocks it.
const LANES: &str = r#"[[lane]]
name = "fixer"
kind = "bug"
role = "fix"
runner = { model = "fake-m" }
max_pct = 1.0
account = "work"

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

fn usage() -> Value {
    json!({
        "requests": 1, "input": 0, "output": 0, "cache_read": 0,
        "cache_write": 0, "peak_ctx": 0, "cost_usd": 0.0
    })
}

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

/// A fix session on B1 that passes its own check.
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

fn write_fake(fx: &Fixture, steps: Vec<Value>) {
    write(&fx.fake, &serde_json::to_string_pretty(&steps).unwrap());
}

fn add_b1(fx: &Fixture, now: &str) {
    let out = kads(&fx.home, Some(now), &["unit", "add", "B1", "--kind", "bug", "--title", "t"]);
    assert_eq!(code(&out), 0, "unit add: {}{}", text(&out.stdout), text(&out.stderr));
}

fn run_once(fx: &Fixture, now: &str) -> Output {
    kads(&fx.home, Some(now), &["run", "--once"])
}

/// Record a `work` five-hour sample at `now`.
fn sample(fx: &Fixture, now: &str, pct: &str) {
    let out = kads(&fx.home, Some(now), &["quota", "sample", "work", "five_hour", pct]);
    assert_eq!(code(&out), 0, "quota sample: {}{}", text(&out.stdout), text(&out.stderr));
}

/// Events of one kind, as `log --json` lines.
fn events_of(home: &Path, kind: &str) -> Vec<Value> {
    let out = kads(home, Some(&at(0)), &["log", "--kind", kind, "--json", "--limit", "0"]);
    assert_eq!(code(&out), 0, "log: {}", text(&out.stderr));
    text(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect()
}

/// The lines the notify script has received, in order.
fn notices(fx: &Fixture) -> Vec<String> {
    fs::read_to_string(&fx.notify_log).unwrap_or_default().lines().map(str::to_string).collect()
}

#[test]
fn a_brake_stall_is_recorded_once_notified_once_and_recovers() {
    let fx = fixture("");
    sample(&fx, &at(0), "41");
    add_b1(&fx, &at(0));

    // The clock starts here: work waits, a lane is free, and the brake holds the fixer.
    let out = run_once(&fx, &at(0));
    assert_eq!(code(&out), 0, "run t0: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(events_of(&fx.home, "stall").is_empty(), "no stall before stall_after");

    sample(&fx, &at(25), "41");
    let out = run_once(&fx, &at(25));
    assert_eq!(code(&out), 0, "run t25: {}{}", text(&out.stdout), text(&out.stderr));
    let stalls = events_of(&fx.home, "stall");
    assert_eq!(stalls.len(), 1, "one stall event: {stalls:?}");
    let reasons = stalls[0]["data"]["reasons"].as_array().expect("reasons");
    assert!(
        reasons.iter().any(|r| r.as_str().is_some_and(|s| s.contains("account_brake") && s.contains("brake"))),
        "a brake reason: {reasons:?}"
    );
    let why = stalls[0]["data"]["why"].as_str().expect("why");
    assert!(why.contains("kads why"), "full why text: {why}");
    assert!(why.contains("fixer"), "why names the lane: {why}");
    assert_eq!(stalls[0]["data"]["ready"].as_u64(), Some(1));
    let sent = notices(&fx);
    assert_eq!(sent.len(), 1, "one notice: {sent:?}");
    assert!(sent[0].starts_with("KADS stalled 25m: 1 ready, 2 free lanes"), "summary: {}", sent[0]);
    assert!(sent[0].contains("account_brake"), "summary names the gate: {}", sent[0]);

    // Same reasons later: no new event and no new notice.
    sample(&fx, &at(30), "41");
    let out = run_once(&fx, &at(30));
    assert_eq!(code(&out), 0, "run t30: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(events_of(&fx.home, "stall").len(), 1, "no second stall event");
    assert_eq!(notices(&fx).len(), 1, "no second notice");

    // The brake lifts: a session starts, the stall clears, one recovery notice follows.
    sample(&fx, &at(40), "10");
    write_fake(&fx, vec![fix_step()]);
    let out = run_once(&fx, &at(40));
    assert_eq!(code(&out), 0, "run t40: {}{}", text(&out.stdout), text(&out.stderr));
    let recovered = events_of(&fx.home, "recovered");
    assert_eq!(recovered.len(), 1, "one recovered event: {recovered:?}");
    assert_eq!(recovered[0]["data"]["stalled_for"].as_i64(), Some(40 * 60));
    let sent = notices(&fx);
    assert_eq!(sent.len(), 2, "stall then recovery: {sent:?}");
    assert_eq!(sent[1], "KADS recovered after 40m");
    assert_eq!(events_of(&fx.home, "stall").len(), 1, "still one stall event");
    assert!(store(&fx.home).kv_get("stall.state").unwrap().is_none(), "stall state cleared");
}

#[test]
fn a_stall_with_a_policy_blocked_lane_carries_the_full_why_text() {
    // The policy holds the fixer, so its gate (policy_hold) is the reason; the reviewer is free too.
    let fx = fixture(
        "[[policy]]\nname = \"hold-fixer\"\neffect = \"block\"\nblocks = { lanes = [\"fixer\"] }\nnote = \"test hold\"\n",
    );
    add_b1(&fx, &at(0));
    assert_eq!(code(&run_once(&fx, &at(0))), 0);
    let out = run_once(&fx, &at(25));
    assert_eq!(code(&out), 0, "run t25: {}{}", text(&out.stdout), text(&out.stderr));

    let stalls = events_of(&fx.home, "stall");
    assert_eq!(stalls.len(), 1, "one stall event: {stalls:?}");
    let reasons = stalls[0]["data"]["reasons"].as_array().expect("reasons");
    assert!(
        reasons.iter().any(|r| r.as_str().is_some_and(|s| s.starts_with("policy_hold: "))),
        "a policy_hold reason: {reasons:?}"
    );
    let why = stalls[0]["data"]["why"].as_str().unwrap_or_default();
    assert!(!why.is_empty() && why.contains("kads why"), "non-empty why text: {why:?}");
    assert!(why.contains("fixer") && why.contains("BLOCKED at policy_hold"), "why: {why}");
    assert_eq!(notices(&fx).len(), 1, "one notice");
}

#[test]
fn status_shows_heartbeat_and_doctor_fails_a_stale_tick_with_a_pid_file() {
    let fx = fixture("");
    add_b1(&fx, &at(0));
    assert_eq!(code(&run_once(&fx, &at(0))), 0, "run once writes the tick");

    // An hour later the tick is stale (limit 5m).
    let out = kads(&fx.home, Some(&at(60)), &["status"]);
    assert_eq!(code(&out), 0, "status: {}{}", text(&out.stdout), text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("== heartbeat =="), "heartbeat block: {shown}");
    let tick_line = shown.lines().find(|l| l.starts_with("  tick ")).expect("tick line");
    assert!(tick_line.contains("ago") && tick_line.contains("STALE"), "tick line: {tick_line}");
    let session_line = shown.lines().find(|l| l.starts_with("  session ")).expect("session line");
    assert!(session_line.contains("never") && !session_line.contains("STALE"), "session line: {session_line}");

    let out = kads(&fx.home, Some(&at(60)), &["status", "--view-model"]);
    let vm: Value = serde_json::from_str(&text(&out.stdout)).expect("view model json");
    assert_eq!(vm["kads"]["heartbeat"]["tick"]["stale"], json!(true));
    assert_eq!(vm["kads"]["heartbeat"]["session"]["at"], Value::Null);
    let attention: Vec<&str> = vm["attention"].as_array().unwrap().iter().filter_map(|a| a["text"].as_str()).collect();
    assert!(attention.iter().any(|t| t.starts_with("heartbeat tick is stale")), "attention: {attention:?}");

    // Without a pid file a stale tick is a warning only.
    let out = kads(&fx.home, Some(&at(60)), &["doctor"]);
    assert!(!text(&out.stdout).contains("supervisor not ticking"), "{}", text(&out.stdout));
    assert!(text(&out.stdout).contains("[warn] heartbeat: heartbeat tick is stale"), "{}", text(&out.stdout));

    // A pid file naming a dead process is stale (REL-b): a warning, and the stale tick stays a
    // warning too, because no supervisor is running.
    let pid_file = fx.home.join("state").join("kads.pid");
    fs::write(&pid_file, format!("{}\n", dead_pid())).unwrap();
    let out = kads(&fx.home, Some(&at(60)), &["doctor"]);
    assert_eq!(code(&out), 0, "doctor: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("[warn] pid-file: stale pid file"), "{}", text(&out.stdout));
    assert!(!text(&out.stdout).contains("supervisor not ticking"), "{}", text(&out.stdout));

    // A pid file naming a live kads run: the same stale tick is bad and doctor exits 1.
    let mut supervisor = live_supervisor(&fx.worktrees);
    fs::write(&pid_file, format!("{}\n", supervisor.id())).unwrap();
    let out = kads(&fx.home, Some(&at(60)), &["doctor"]);
    stop(&mut supervisor);
    assert_eq!(code(&out), 1, "doctor: {}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("[bad] heartbeat: supervisor not ticking"), "{}", text(&out.stdout));
}

/// A process whose command line reads `sh <dir>/kads run`, which is what `is_kads_run` looks for.
/// It sleeps until the test stops it.
fn live_supervisor(dir: &Path) -> std::process::Child {
    let script = dir.join("kads");
    write(&script, "sleep 300\n");
    Command::new("sh").arg(&script).arg("run").spawn().expect("spawn live supervisor stand-in")
}

fn stop(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The pid of a process that has exited and been reaped: no process has it now.
fn dead_pid() -> u32 {
    let mut child = Command::new("sh").args(["-c", "exit 0"]).spawn().expect("spawn");
    let pid = child.id();
    child.wait().expect("wait");
    pid
}

#[test]
fn doctor_flags_expired_blocks_rests_held_units_and_idle_lanes() {
    let fx = fixture("");
    // A session on the fixer at t0 leaves the reviewer with no session on record.
    write_fake(&fx, vec![fix_step()]);
    add_b1(&fx, &at(0));
    sample(&fx, &at(0), "10");
    assert_eq!(code(&run_once(&fx, &at(0))), 0, "run once starts the fixer");

    // Five days on: the fixer has started nothing; the reviewer never has.
    let later = at(5 * 24 * 60);
    let past = at(-60);
    let s = store(&fx.home);
    s.set_block(&AccountBlock {
        account: "work".into(),
        kind: BlockKind::Manual,
        window: None,
        until: Some(DateTime::parse_from_rfc3339(&past).unwrap().with_timezone(&Utc)),
        reason: "old manual block".into(),
        source: "test".into(),
        set_at: DateTime::parse_from_rfc3339(T0).unwrap().with_timezone(&Utc),
    })
    .unwrap();
    s.set_rest(&Rest {
        target: "fake-m".into(),
        until: DateTime::parse_from_rfc3339(&past).unwrap().with_timezone(&Utc),
        reason: "old rest".into(),
    })
    .unwrap();
    add_held_row(&s, "B2", &past);

    let out = kads(&fx.home, Some(&later), &["doctor"]);
    let shown = text(&out.stdout);
    assert!(shown.contains("[warn] expired: expired block still present: work manual until"), "{shown}");
    assert!(shown.contains("[warn] expired: expired rest still present: fake-m"), "{shown}");
    assert!(shown.contains("[warn] expired: unit B2 is held past its hold_until"), "{shown}");
    assert!(shown.contains("[info] lane-idle: lane fixer has started nothing for 5 days"), "{shown}");
    assert!(shown.contains("[info] lane-idle: lane reviewer has no session on record"), "{shown}");
}

/// A held unit whose `data.hold_until` is `hold_until`, written straight into the store.
fn add_held_row(s: &Store, id: &str, hold_until: &str) {
    let now = DateTime::parse_from_rfc3339(T0).unwrap().with_timezone(&Utc);
    let mut unit = kads_core::records::Unit::new(id, kads_core::model::UnitKind::Bug, "held", now);
    unit.status = UnitStatus::Held;
    unit.data = json!({ "hold_until": hold_until });
    s.upsert_unit(&unit).unwrap();
}

#[test]
fn notify_stalls_false_writes_the_events_and_sends_nothing() {
    let fx = fixture("[reliability]\nnotify_stalls = false\n");
    sample(&fx, &at(0), "41");
    add_b1(&fx, &at(0));
    assert_eq!(code(&run_once(&fx, &at(0))), 0);

    sample(&fx, &at(25), "41");
    assert_eq!(code(&run_once(&fx, &at(25))), 0);
    assert_eq!(events_of(&fx.home, "stall").len(), 1, "the stall event is still written");
    assert!(notices(&fx).is_empty(), "no notice: {:?}", notices(&fx));

    sample(&fx, &at(40), "10");
    write_fake(&fx, vec![fix_step()]);
    assert_eq!(code(&run_once(&fx, &at(40))), 0);
    assert_eq!(events_of(&fx.home, "recovered").len(), 1, "the recovery event is still written");
    assert!(notices(&fx).is_empty(), "still no notice: {:?}", notices(&fx));
}

// ----- self-recovery (REL-b, D-46) ---------------------------------------------------------------

/// The clock `minutes` after T0, as a value.
fn utc(minutes: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&at(minutes)).unwrap().with_timezone(&Utc)
}

/// The summaries of events of one kind.
fn summaries(home: &Path, kind: &str) -> Vec<String> {
    events_of(home, kind)
        .iter()
        .filter_map(|e| e["summary"].as_str().map(str::to_string))
        .collect()
}

/// A session row on `unit` whose owner process has already exited, with its ledger row, as a
/// claim would leave them. The unit is set to Fixing. Returns the run directory both rows share.
fn orphan_session(fx: &Fixture, unit: &str, minutes: i64) -> String {
    let now = utc(minutes);
    let run_dir = fx.home.join("state").join("runs").join(format!("{unit}-{minutes}")).display().to_string();
    fs::create_dir_all(&run_dir).unwrap();
    let mut s = store(&fx.home);
    ledger::start(&s, unit, LedgerKind::Implementation, "fake-m", &run_dir, "fix:test", now).unwrap();
    s.start_session(&SessionRecord {
        id: 0,
        unit: unit.into(),
        lane: "fixer".into(),
        role: LaneRole::Fix,
        purpose: "implementation".into(),
        account: Some("work".into()),
        model: "fake-m".into(),
        adapter: "fake".into(),
        started: now,
        finished: None,
        state: "running".into(),
        rc: None,
        run_dir: Some(run_dir.clone()),
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: Some(dead_pid()),
        detail: String::new(),
    })
    .unwrap();
    s.set_status(unit, UnitStatus::Fixing, "test: claimed by fixer", "fixer", now).unwrap();
    run_dir
}

/// The `cancelled` flag of the ledger row with this run directory.
fn ledger_cancelled(home: &Path, run_dir: &str) -> i64 {
    store(home)
        .conn()
        .query_row("SELECT cancelled FROM ledger_events WHERE run_dir = ?1", [run_dir], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_brake_after_an_outside_jump_says_so_in_the_stall_and_recovers() {
    let fx = fixture("");
    sample(&fx, &at(0), "10");
    add_b1(&fx, &at(0));
    assert_eq!(code(&run_once(&fx, &at(0))), 0);

    // Thirty-one points in twenty minutes with no KADS session: the usage is outside KADS, and the
    // brake trips on it.
    sample(&fx, &at(20), "41");
    let external = events_of(&fx.home, "external_usage");
    assert_eq!(external.len(), 1, "one external_usage event: {external:?}");
    assert_eq!(external[0]["data"]["kads_sessions"].as_u64(), Some(0));

    sample(&fx, &at(25), "41");
    assert_eq!(code(&run_once(&fx, &at(25))), 0);
    let stalls = events_of(&fx.home, "stall");
    assert_eq!(stalls.len(), 1, "one stall event: {stalls:?}");
    let reasons = stalls[0]["data"]["reasons"].as_array().expect("reasons");
    assert!(
        reasons.iter().any(|r| r.as_str().is_some_and(|s| {
            s.contains("not attributed to kads sessions") && s.contains("+31.0% since 12:00, 0 kads sessions")
        })),
        "the brake names the outside usage: {reasons:?}"
    );
    assert_eq!(notices(&fx).len(), 1, "one notice: {:?}", notices(&fx));

    // A fresh sample below the brake: the session starts, the stall clears, one recovery notice.
    sample(&fx, &at(40), "10");
    write_fake(&fx, vec![fix_step()]);
    assert_eq!(code(&run_once(&fx, &at(40))), 0);
    assert_eq!(events_of(&fx.home, "recovered").len(), 1, "one recovered event");
    assert_eq!(store(&fx.home).sessions_for_unit("B1").unwrap().len(), 1, "the lane started");
    assert_eq!(notices(&fx).len(), 2, "stall, then recovery: {:?}", notices(&fx));
}

#[test]
fn an_expired_limit_and_an_expired_rest_are_removed_with_events_and_the_lane_starts() {
    let fx = fixture("");
    write_fake(&fx, vec![fix_step()]);
    sample(&fx, &at(0), "10");
    add_b1(&fx, &at(0));
    let s = store(&fx.home);
    s.set_block(&AccountBlock {
        account: "work".into(),
        kind: BlockKind::Limit,
        window: Some(WindowKind::FiveHour),
        until: Some(utc(-30)),
        reason: "sample at 100%".into(),
        source: "sample".into(),
        set_at: utc(-60),
    })
    .unwrap();
    s.set_rest(&Rest { target: "fake-m".into(), until: utc(-30), reason: "old rest".into() }).unwrap();

    assert_eq!(code(&run_once(&fx, &at(0))), 0);
    let limits = summaries(&fx.home, "limit");
    assert!(limits.contains(&"limit on work expired (was: sample at 100%)".to_string()), "{limits:?}");
    let supervisor = summaries(&fx.home, "supervisor");
    assert!(supervisor.contains(&"rest on fake-m expired (was: old rest)".to_string()), "{supervisor:?}");
    let s = store(&fx.home);
    assert!(s.blocks().unwrap().is_empty(), "the expired block is gone");
    assert!(s.rests().unwrap().is_empty(), "the expired rest is gone");
    assert_eq!(s.sessions_for_unit("B1").unwrap().len(), 1, "the lane started without a hand edit");
}

#[test]
fn a_lost_session_is_not_an_attempt_and_the_second_loss_holds_the_unit() {
    // The policy holds the fixer, so nothing restarts the unit between the two losses.
    let fx = fixture(
        "[[policy]]\nname = \"hold-fixer\"\neffect = \"block\"\nblocks = { lanes = [\"fixer\"] }\nnote = \"test hold\"\n",
    );
    add_b1(&fx, &at(0));
    assert_eq!(code(&run_once(&fx, &at(0))), 0);

    let first = orphan_session(&fx, "B1", 5);
    assert_eq!(code(&run_once(&fx, &at(10))), 0, "first loss");
    let unit = store(&fx.home).get_unit("B1").unwrap().unwrap();
    assert_eq!(unit.status, UnitStatus::Queued, "back to where it waited: {}", unit.status_reason);
    let sessions = store(&fx.home).sessions_for_unit("B1").unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].state, "lost");
    assert_eq!(ledger_cancelled(&fx.home, &first), 1, "the lost session's ledger row is cancelled");
    let s = store(&fx.home);
    assert_eq!(ledger::counts(&s, "B1").unwrap().new_sessions, 0, "a lost session is not an attempt");
    assert!(summaries(&fx.home, "supervisor").iter().any(|t| t.contains("lost (owner pid")), "a lost event");
    assert!(notices(&fx).is_empty(), "one loss is not noticed: {:?}", notices(&fx));

    let second = orphan_session(&fx, "B1", 20);
    assert_eq!(code(&run_once(&fx, &at(25))), 0, "second loss");
    let unit = store(&fx.home).get_unit("B1").unwrap().unwrap();
    assert_eq!(unit.status, UnitStatus::Held, "held after the second loss: {}", unit.status_reason);
    assert!(unit.status_reason.contains("session lost twice (crash or kill?)"), "{}", unit.status_reason);
    assert_eq!(ledger_cancelled(&fx.home, &second), 1);
    let sent = notices(&fx);
    assert!(
        sent.iter().any(|n| n.contains("session lost twice (crash or kill?)") && n.contains(&second)),
        "the hold is noticed with its run directory: {sent:?}"
    );
}

#[test]
fn an_identity_block_is_checked_every_fifteen_minutes_and_clears_when_the_account_verifies() {
    let fx = fixture("");
    let config_dir = fx.worktrees.join("work-config");
    write(
        &fx.home.join("accounts.toml"),
        &format!(
            "[[account]]\nname = \"work\"\nprovider = \"fakep\"\nbrake_five_hour_pct = 40.0\nconfig_dir = \"{}\"\n",
            config_dir.display()
        ),
    );
    store(&fx.home)
        .set_block(&AccountBlock {
            account: "work".into(),
            kind: BlockKind::Identity,
            window: None,
            until: None,
            reason: "identity check failed earlier".into(),
            source: "test".into(),
            set_at: utc(-60),
        })
        .unwrap();
    let still_failing = || {
        summaries(&fx.home, "supervisor")
            .iter()
            .filter(|t| t.starts_with("identity still failing on work"))
            .count()
    };

    // The config dir does not exist yet: the first check fails and is reported.
    assert_eq!(code(&run_once(&fx, &at(0))), 0);
    assert_eq!(still_failing(), 1, "first failure reported");
    // Five minutes later the check is not due yet.
    assert_eq!(code(&run_once(&fx, &at(5))), 0);
    assert_eq!(still_failing(), 1, "no check inside 15 minutes");
    // Twenty minutes: checked again, but a failure is reported at most once an hour.
    assert_eq!(code(&run_once(&fx, &at(20))), 0);
    assert_eq!(still_failing(), 1, "no second report inside an hour");
    // Eighty minutes: checked again, and the hour has passed.
    assert_eq!(code(&run_once(&fx, &at(80))), 0);
    assert_eq!(still_failing(), 2, "a second report after an hour");

    // The directory appears: the next due check passes and clears the block.
    fs::create_dir_all(&config_dir).unwrap();
    assert_eq!(code(&run_once(&fx, &at(100))), 0);
    let verified = summaries(&fx.home, "supervisor")
        .iter()
        .filter(|t| t.as_str() == "identity verified again on work: block cleared")
        .count();
    assert_eq!(verified, 1, "one verified event");
    assert!(
        store(&fx.home).blocks().unwrap().iter().all(|b| b.kind != BlockKind::Identity),
        "the identity block is cleared"
    );
}

#[test]
fn doctor_warns_when_a_brake_has_no_five_hour_window() {
    let fx = fixture("");
    let out = kads(&fx.home, Some(&at(0)), &["doctor"]);
    assert!(!text(&out.stdout).contains("can never fire"), "a configured window: {}", text(&out.stdout));

    // Brake 40 on work and no [[window]] at all: the brake can never fire.
    write(&fx.home.join("quotas.toml"), "");
    let out = kads(&fx.home, Some(&at(0)), &["doctor"]);
    assert!(
        text(&out.stdout)
            .contains("[warn] brake: brake on account work can never fire: no five_hour window is configured"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn a_stale_session_heartbeat_is_amber_and_only_a_stale_tick_is_bad() {
    let fx = fixture("");
    write_fake(&fx, vec![fix_step()]);
    sample(&fx, &at(0), "10");
    add_b1(&fx, &at(0));
    assert_eq!(code(&run_once(&fx, &at(0))), 0, "a session starts at t0");

    // Three hours on: the tick (limit 5m) and the session beat (limit 2h) are both stale.
    let out = kads(&fx.home, Some(&at(180)), &["status", "--view-model"]);
    let vm: Value = serde_json::from_str(&text(&out.stdout)).expect("view model json");
    assert_eq!(vm["kads"]["heartbeat"]["session"]["stale"], json!(true));
    let attention = vm["attention"].as_array().expect("attention");
    let level_of = |prefix: &str| {
        attention
            .iter()
            .find(|a| a["text"].as_str().is_some_and(|t| t.starts_with(prefix)))
            .and_then(|a| a["level"].as_str())
            .map(str::to_string)
    };
    assert_eq!(level_of("heartbeat tick is stale").as_deref(), Some("bad"));
    assert_eq!(level_of("heartbeat session is stale").as_deref(), Some("warn"));
}

#[test]
fn a_live_session_that_has_gone_silent_is_warned_once_and_left_to_the_watchdog() {
    let fx = fixture("");
    // The owner is alive (a stand-in supervisor), the session row is old, and no session.log exists.
    let mut owner = live_supervisor(&fx.worktrees);
    let run_dir = fx.home.join("state").join("runs").join("B1-silent");
    fs::create_dir_all(&run_dir).unwrap();
    let started = DateTime::parse_from_rfc3339("2020-01-01T00:00:00Z").unwrap().with_timezone(&Utc);
    store(&fx.home)
        .start_session(&SessionRecord {
            id: 0,
            unit: "B1".into(),
            lane: "fixer".into(),
            role: LaneRole::Fix,
            purpose: "implementation".into(),
            account: Some("work".into()),
            model: "fake-m".into(),
            adapter: "fake".into(),
            started,
            finished: None,
            state: "running".into(),
            rc: None,
            run_dir: Some(run_dir.display().to_string()),
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            pid: Some(owner.id()),
            detail: String::new(),
        })
        .unwrap();

    let hung = |home: &Path| summaries(home, "supervisor").iter().filter(|t| t.contains("looks hung")).count();
    assert_eq!(code(&run_once(&fx, &at(0))), 0);
    assert_eq!(hung(&fx.home), 1, "one hung warning");
    assert_eq!(code(&run_once(&fx, &at(5))), 0);
    assert_eq!(hung(&fx.home), 1, "still one warning");

    let s = store(&fx.home);
    let running = s.running_sessions().unwrap();
    stop(&mut owner);
    assert_eq!(running.len(), 1, "a live session is not lost");
    assert_eq!(running[0].state, "running");
}
