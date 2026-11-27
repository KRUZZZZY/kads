//! stream/observe: the agents view across processes, the health verdict, and the supervisor's
//! fail-safes: a supervisor killed mid-session, mid-prepare and while holding a train lock or a
//! sweep is recovered by the next one; two supervisors cannot share a home; a schedule job that
//! outlives its wait does not hold the loop. Every session is the fake adapter; the prepare step is
//! `sleep`. No model is called and no network is used.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kads_core::model::{EventKind, UnitStatus};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

const T0: &str = "2026-11-16T12:00:00Z";
const T1: &str = "2026-11-16T12:00:05Z";

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    worktrees: PathBuf,
    fake: PathBuf,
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

/// A repository on `main`, and a home with one fix lane on the fake provider. `prepare` is the
/// `[commands] prepare` line (empty: none); `schedule_extra` is appended to schedule.toml.
fn fixture(prepare: &str, schedule_extra: &str) -> Fixture {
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
    fs::create_dir_all(&worktrees).unwrap();
    let commands = if prepare.is_empty() { String::new() } else { format!("\n[commands]\nprepare = \"{prepare}\"\n") };
    write(
        &home.join("repo.toml"),
        &format!(
            "[repo]\nname = \"fixture\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"main\"\nworktree_root = \"{}\"\n\n\
[report]\ndir = \"reports\"\n\n[negctl]\nproduct_globs = [\"src/**\"]\nnot_product_globs = [\"tests/**\", \"reports/**\"]\n\
test_globs = [\"tests/**\"]\ntest_command = \"sh tests/t.sh\"\n\n[resources]\nnetwork_gate = false\nram_floor_gb = 0.0\ndisk_floor_gb = 0.0\nbtrfs_metadata_floor_gb = 0.0\nbtrfs_unallocated_floor_gb = 0.0\n{commands}",
            repo.display(),
            worktrees.display()
        ),
    );
    write(
        &home.join("providers.toml"),
        &format!(
            "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n[[model]]\nid = \"fake-m\"\nprovider = \"fakep\"\nslots = 2\n",
            fake.display()
        ),
    );
    write(
        &home.join("lanes.toml"),
        "[[lane]]\nname = \"fixer\"\nkind = \"bug\"\nrole = \"fix\"\nrunner = { model = \"fake-m\" }\nmax_pct = 1.0\n",
    );
    write(
        &home.join("schedule.toml"),
        &format!("[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n{schedule_extra}"),
    );
    write(&home.join("policy.toml"), "[global]\ntick = \"1s\"\n");
    Fixture { _tmp: tmp, home, repo, worktrees, fake }
}

fn kads(home: &Path, now: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
    cmd.arg("--home").arg(home);
    if let Some(now) = now {
        cmd.arg("--now").arg(now);
    }
    cmd.args(args).output().expect("run kads")
}

/// `kads run` (the loop) in the background, at the fixed clock T0.
fn spawn_loop(home: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .args(["--now", T0, "run"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn kads run")
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).expect("open store")
}

fn unit_status(home: &Path, id: &str) -> UnitStatus {
    store(home).get_unit(id).unwrap().expect("unit exists").status
}

fn fake_step(delay_ms: u64) -> Value {
    json!({
        "lines": ["fake session"], "rc": 0, "delay_ms": delay_ms, "outcome": null, "until": null,
        "files": [["src/lib.txt", "FIXED\n"], ["tests/t.sh", "grep -q FIXED src/lib.txt\n"],
                  ["reports/cluster-B1.md", "# B1\n\nFIXED\n\nSelf-check: sh tests/t.sh fails without the change and passes with it.\n"]],
        "commit_message": "fix B1", "report": null, "identity": null,
        "usage": {"requests": 1, "input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "peak_ctx": 0, "cost_usd": 0.0},
        "session_id": null
    })
}

fn add_b1(fx: &Fixture) {
    let out = kads(&fx.home, Some(T0), &["unit", "add", "B1", "--kind", "bug", "--title", "t"]);
    assert_eq!(code(&out), 0, "unit add: {}{}", text(&out.stdout), text(&out.stderr));
}

/// Poll `cond` every 100 ms for up to `secs`.
fn wait_for(secs: u64, what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn agents_json(home: &Path) -> Value {
    let out = kads(home, Some(T0), &["agents", "--json"]);
    assert_eq!(code(&out), 0, "agents: {}", text(&out.stderr));
    serde_json::from_str(&text(&out.stdout)).expect("agents json")
}

fn phase_of(home: &Path, unit: &str) -> Option<String> {
    agents_json(home)["working"]
        .as_array()?
        .iter()
        .find(|a| a["unit"] == unit)
        .and_then(|a| a["phase"].as_str().map(str::to_string))
}

fn supervisor_summaries(home: &Path) -> Vec<String> {
    store(home)
        .events(&EventFilter { kind: Some(EventKind::Supervisor), ..EventFilter::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

/// Kill the background supervisor (a child this test started) and reap it.
fn kill(mut child: Child) {
    child.kill().expect("kill the test's own child");
    let _ = child.wait();
}

/// Queue a stop and run once: the start-up recovery runs, then the stop ends the cycle before
/// any dispatch, so what the test sees is the recovery alone.
fn restart_without_dispatch(home: &Path) {
    let out = kads(home, Some(T1), &["stop", "--queue"]);
    assert_eq!(code(&out), 0, "stop --queue: {}", text(&out.stderr));
    let out = kads(home, Some(T1), &["run", "--once"]);
    assert_eq!(code(&out), 0, "run --once: {}{}", text(&out.stdout), text(&out.stderr));
}

#[test]
fn killed_mid_session_the_next_supervisor_returns_the_unit_and_says_so() {
    let fx = fixture("", "");
    write(&fx.fake, &serde_json::to_string(&vec![fake_step(60_000)]).unwrap());
    add_b1(&fx);
    let child = spawn_loop(&fx.home);
    wait_for(30, "a running session row", || {
        fx.home.join("state").join("kads.db").exists() && !store(&fx.home).running_sessions().unwrap().is_empty()
    });
    // Another process sees the agent and its phase.
    assert_eq!(phase_of(&fx.home, "B1").as_deref(), Some("running"));
    let pid = child.id();
    kill(child);

    restart_without_dispatch(&fx.home);
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::Queued, "back to the queue");
    let lost: Vec<String> = supervisor_summaries(&fx.home).into_iter().filter(|s| s.contains("lost (owner pid")).collect();
    assert_eq!(lost.len(), 1, "one lost-session event: {lost:?}");
    assert!(lost[0].contains(&pid.to_string()) && lost[0].contains("back to queued"), "{lost:?}");
    assert!(store(&fx.home).running_sessions().unwrap().is_empty(), "no running row is left");
    let _ = (&fx.repo, &fx.worktrees);
}

#[test]
fn killed_mid_prepare_the_next_supervisor_releases_the_claim_at_once() {
    let fx = fixture("sleep 20", "");
    write(&fx.fake, &serde_json::to_string(&vec![fake_step(0)]).unwrap());
    add_b1(&fx);
    let child = spawn_loop(&fx.home);
    wait_for(30, "B1 preparing", || fx.home.join("state").join("kads.db").exists() && phase_of(&fx.home, "B1").as_deref() == Some("preparing"));

    // (a) The in-flight session counts in every other process: no session row exists, yet `why`,
    // `slots` and the status JSON all see the lane as busy.
    assert!(store(&fx.home).running_sessions().unwrap().is_empty(), "no session row while preparing");
    let out = kads(&fx.home, Some(T0), &["slots", "--json"]);
    let slots: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    let fixer = slots["lanes"].as_array().unwrap().iter().find(|l| l["lane"] == "fixer").expect("fixer slot row").clone();
    assert_eq!(fixer["running"], json!(1), "slots counts the preparing session: {fixer}");
    let out = kads(&fx.home, None, &["status", "--json"]);
    let status: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(status["agents"]["counts"]["preparing"], json!(1), "{}", status["agents"]);
    let out = kads(&fx.home, Some(T0), &["status"]);
    assert!(text(&out.stdout).contains("preparing"), "{}", text(&out.stdout));

    let pid = child.id();
    kill(child);
    restart_without_dispatch(&fx.home);
    assert_eq!(unit_status(&fx.home, "B1"), UnitStatus::Queued, "the claim is released without waiting");
    let events = supervisor_summaries(&fx.home);
    assert!(
        events.iter().any(|s| s.starts_with("B1 on fixer was preparing when supervisor pid") && s.contains(&pid.to_string())),
        "{events:?}"
    );
    // The dead supervisor's published set is gone.
    assert!(store(&fx.home).live_in_flight(&|_| true).unwrap().is_empty());
}

#[test]
fn a_dead_owners_train_lock_and_running_sweep_are_released_on_start() {
    let fx = fixture("", "");
    // A process that is gone: the test's own child, already reaped.
    let mut gone = Command::new("true").spawn().unwrap();
    let _ = gone.wait();
    let dead = gone.id();
    let out = kads(&fx.home, Some(T0), &["config", "check"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stdout));
    {
        let s = store(&fx.home);
        let now = chrono::DateTime::parse_from_rfc3339(T0).unwrap().with_timezone(&chrono::Utc);
        s.kv_set("train.lock", &format!("{dead} {T0}"), now).unwrap();
        let rec = kads_train::sweep::SweepRecord {
            train: "m0-train-9".into(),
            kind: "buttons".into(),
            status: "running".into(),
            started: T0.into(),
            at: T0.into(),
            summary: String::new(),
        };
        kads_train::sweep::write_record(&s, &rec, now).unwrap();
        s.kv_set(&kads_train::sweep::owner_key("m0-train-9", "buttons"), &dead.to_string(), now).unwrap();
    }
    restart_without_dispatch(&fx.home);
    let s = store(&fx.home);
    assert_eq!(s.kv_get("train.lock").unwrap(), None, "the lock is released");
    let rec = kads_train::sweep::running_records(&s).unwrap();
    assert!(rec.is_empty(), "no sweep left running: {rec:?}");
    let events = supervisor_summaries(&fx.home);
    assert!(events.iter().any(|e| e.starts_with("train lock") && e.contains("released")), "{events:?}");
    assert!(events.iter().any(|e| e.starts_with("sweep buttons for m0-train-9 was running")), "{events:?}");
}

#[test]
fn a_second_supervisor_on_the_same_home_refuses_and_the_lock_dies_with_the_first() {
    let fx = fixture("", "");
    let child = spawn_loop(&fx.home);
    wait_for(30, "the first supervisor's pid file", || fx.home.join("state").join("kads.pid").exists());
    let out = kads(&fx.home, Some(T1), &["run", "--once"]);
    assert_ne!(code(&out), 0, "a second supervisor must not run");
    assert!(text(&out.stderr).contains("another supervisor"), "{}", text(&out.stderr));
    kill(child);
    // SIGKILL left the pid file behind; the kernel dropped the lock, so the next one starts.
    let out = kads(&fx.home, Some(T1), &["run", "--once"]);
    assert_eq!(code(&out), 0, "after the first died: {}{}", text(&out.stdout), text(&out.stderr));
}

#[test]
fn health_is_green_after_a_cycle_and_red_when_the_tick_is_old() {
    let fx = fixture("", "");
    let out = kads(&fx.home, Some(T0), &["run", "--once"]);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    let out = kads(&fx.home, Some(T1), &["health"]);
    assert_eq!(code(&out), 0, "green: {}", text(&out.stdout));
    assert!(text(&out.stdout).starts_with("health: GREEN"), "{}", text(&out.stdout));

    let later = "2026-11-16T13:00:00Z";
    let out = kads(&fx.home, Some(later), &["health", "--json"]);
    assert_eq!(code(&out), 1, "red: {}", text(&out.stdout));
    let v: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(v["green"], json!(false));
    let checks = v["checks"].as_array().unwrap();
    assert!(checks.iter().any(|c| c["name"] == "supervisor" && c["level"] == "bad"), "{v}");
    assert!(checks.iter().any(|c| c["name"] == "job dispatch" && c["level"] == "bad"), "a late job is named: {v}");
}

/// D-163: a btrfs reading under its floors turns health red with the balance command, keeps the
/// changing numbers out of the notice text, and `kads why` names the `btrfs_floor` gate.
#[test]
fn btrfs_floors_turn_health_red_and_hold_starts() {
    let fx = fixture("", "");
    let repo_toml = fx.home.join("repo.toml");
    let toml = fs::read_to_string(&repo_toml).unwrap();
    write(&repo_toml, &toml.replace("btrfs_metadata_floor_gb = 0.0", "btrfs_metadata_floor_gb = 2.0").replace("btrfs_unallocated_floor_gb = 0.0", "btrfs_unallocated_floor_gb = 5.0"));
    let run = |args: &[&str], pins: &str| {
        Command::new(env!("CARGO_BIN_EXE_kads")).arg("--home").arg(&fx.home).args(["--now", T0]).args(args).env("KADS_RESOURCES", pins).output().unwrap()
    };
    let low = "ram=64,disk=500,gaming=0,btrfs_meta=0.5,btrfs_unalloc=0";
    add_b1(&fx);
    let out = run(&["run", "--once"], low);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    let out = run(&["health", "--json"], low);
    let v: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    let c = v["checks"].as_array().unwrap().iter().find(|c| c["name"] == "btrfs").cloned().unwrap_or_else(|| panic!("no btrfs check: {v}"));
    assert_eq!(c["level"], json!("bad"), "{c}");
    assert_eq!(c["notify"], json!(true), "{c}");
    assert!(c["fix"].as_str().unwrap().contains("sudo btrfs balance start -dusage=50 -dlimit=10 /"), "{c}");
    assert!(c["text"].as_str().unwrap().contains("metadata headroom under 2 GB, unallocated under 5 GB"), "{c}");
    assert!(!c["text"].as_str().unwrap().contains("0.5"), "numbers stay out of the notice text: {c}");
    assert!(c["detail"].as_str().unwrap().contains("metadata headroom 0.5 GB"), "{c}");
    let out = run(&["why", "fixer"], low);
    let why = text(&out.stdout);
    assert!(why.contains("BLOCKED at btrfs_floor") && why.contains("sudo btrfs balance start -dusage=50 -dlimit=10"), "{why}");
    let store = Store::open(&fx.home.join("state/kads.db")).unwrap();
    assert!(store.running_sessions().unwrap().is_empty(), "nothing started under the btrfs floor");

    let ok = "ram=64,disk=500,gaming=0,btrfs_meta=30,btrfs_unalloc=100";
    let out = run(&["health", "--json"], ok);
    let v: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert!(v["checks"].as_array().unwrap().iter().any(|c| c["name"] == "btrfs" && c["level"] == "ok"), "{v}");
}

#[test]
fn a_job_that_outlives_its_wait_does_not_hold_the_loop() {
    let stage_job = "\n[[job]]\nname = \"slow\"\ntask = \"stage:slow\"\nevery = \"1h\"\n";
    let fx = fixture("", stage_job);
    write(
        &fx.home.join("stages.toml"),
        "[[stage]]\nname = \"slow\"\nkind = \"check\"\nenabled = true\ncommand = [\"sleep\", \"3\"]\nschedule = \"manual\"\n",
    );
    let started = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&fx.home)
        .args(["--now", T0, "run", "--once"])
        .env("KADS_JOB_WAIT_S", "1")
        .output()
        .unwrap();
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    let events = supervisor_summaries(&fx.home);
    assert!(
        events.iter().any(|e| e.starts_with("job 'slow': still running after 1 s")),
        "the loop went on after a second: {events:?}"
    );
    assert!(events.iter().any(|e| e.starts_with("job 'slow'") && e.contains("(finished late)")), "{events:?}");
    assert!(started.elapsed() >= Duration::from_secs(3), "--once still waits for its threads before exiting");
}

// ----- draining (a restart or stop in progress) -----------------------------------------------

/// Write the supervisor's drain marker naming `pid`, as a draining supervisor does.
fn set_drain_marker(home: &Path, pid: u32, since: &str) {
    let at = chrono::DateTime::parse_from_rfc3339(since).unwrap().with_timezone(&chrono::Utc);
    store(home)
        .kv_set(kads_ui::health::DRAINING_KEY, &kads_ui::health::drain_marker(pid, at, "signal"), at)
        .unwrap();
}

/// `kads health --json` at `now`: the exit code and the verdict.
fn health_json(home: &Path, now: &str) -> (i32, Value) {
    let out = kads(home, Some(now), &["health", "--json"]);
    let v: Value = serde_json::from_str(&text(&out.stdout)).unwrap_or_else(|e| panic!("{e}: {}", text(&out.stdout)));
    (code(&out), v)
}

fn checks_named<'a>(v: &'a Value, name: &str) -> Vec<&'a Value> {
    v["checks"].as_array().unwrap().iter().filter(|c| c["name"] == name).collect()
}

fn bad_checks(v: &Value) -> Vec<String> {
    v["checks"].as_array().unwrap().iter().filter(|c| c["level"] == "bad").map(|c| c["name"].as_str().unwrap().to_string()).collect()
}

/// A home that ran one cycle at T0 and then stopped: an hour later its tick and dispatch job are late.
fn ran_once() -> Fixture {
    let fx = fixture("", "");
    let out = kads(&fx.home, Some(T0), &["run", "--once"]);
    assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    fx
}

/// A pid that names no process: the test's own child, already reaped.
fn dead_pid() -> u32 {
    let mut gone = Command::new("true").spawn().unwrap();
    let _ = gone.wait();
    gone.id()
}

#[test]
fn a_live_drain_reads_draining_not_red_with_one_draining_check() {
    let fx = ran_once();
    set_drain_marker(&fx.home, std::process::id(), T0);
    let later = "2026-11-16T13:00:00Z";
    let (rc, v) = health_json(&fx.home, later);
    assert_eq!(rc, 3, "draining exits 3: {v}");
    assert_eq!(v["state"], json!("draining"), "{v}");
    assert_eq!(v["green"], json!(false), "draining is not green: {v}");
    assert!(bad_checks(&v).is_empty(), "the late tick and job are held by the drain: {v}");
    let drain = checks_named(&v, "draining");
    assert_eq!(drain.len(), 1, "one draining check: {v}");
    assert_eq!(drain[0]["level"], json!("warn"));
    let t = drain[0]["text"].as_str().unwrap();
    assert!(t.starts_with("draining since ") && t.contains("0 session(s) left, starting nothing new"), "{t}");
    assert!(v["line"].as_str().unwrap().starts_with("DRAINING: restart or stop in progress, 0 sessions left (since "), "{v}");
    assert!(checks_named(&v, "job dispatch").is_empty(), "{v}");

    let out = kads(&fx.home, Some(later), &["health"]);
    assert_eq!(code(&out), 3);
    assert!(text(&out.stdout).starts_with("health: DRAINING: "), "{}", text(&out.stdout));
    // `kads status` heads with the same line.
    let out = kads(&fx.home, Some(later), &["status"]);
    assert!(text(&out.stdout).contains("health: DRAINING: "), "{}", text(&out.stdout));
}

#[test]
fn a_drain_marker_whose_process_is_gone_is_ignored() {
    let fx = ran_once();
    set_drain_marker(&fx.home, dead_pid(), T0);
    let (rc, v) = health_json(&fx.home, "2026-11-16T13:00:00Z");
    assert_eq!(rc, 1, "red as without a marker: {v}");
    assert_eq!(v["state"], json!("red"));
    assert!(checks_named(&v, "draining").is_empty(), "{v}");
    let bad = bad_checks(&v);
    assert!(bad.contains(&"supervisor".to_string()) && bad.contains(&"job dispatch".to_string()), "{v}");
}

#[test]
fn another_bad_check_while_draining_is_still_red() {
    let fx = ran_once();
    set_drain_marker(&fx.home, std::process::id(), T0);
    let at = chrono::DateTime::parse_from_rfc3339(T0).unwrap().with_timezone(&chrono::Utc);
    store(&fx.home).kv_set(kads_ui::health::CONFIG_REJECTED_KEY, "lanes.toml: bad key", at).unwrap();
    let (rc, v) = health_json(&fx.home, "2026-11-16T13:00:00Z");
    assert_eq!(rc, 1, "{v}");
    assert_eq!(v["state"], json!("red"));
    assert_eq!(bad_checks(&v), vec!["config".to_string()], "only the real fault is bad: {v}");
    assert_eq!(checks_named(&v, "draining")[0]["level"], json!("warn"), "{v}");
}

#[test]
fn a_drain_past_two_hours_is_red() {
    let fx = ran_once();
    set_drain_marker(&fx.home, std::process::id(), T0);
    let (rc, v) = health_json(&fx.home, "2026-11-16T14:10:00Z");
    assert_eq!(rc, 1, "{v}");
    assert_eq!(v["state"], json!("red"));
    assert_eq!(bad_checks(&v), vec!["draining".to_string()], "{v}");
    let t = checks_named(&v, "draining")[0]["text"].as_str().unwrap().to_string();
    assert!(t.starts_with("draining for 2h10m; a session may be stuck: kads agents"), "{t}");
    assert!(v["line"].as_str().unwrap().starts_with("RED (1 bad): draining for 2h10m"), "{v}");
}

#[test]
fn a_stale_drain_marker_is_cleared_when_a_supervisor_starts() {
    let fx = fixture("", "");
    let out = kads(&fx.home, Some(T0), &["config", "check"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stdout));
    set_drain_marker(&fx.home, std::process::id(), T0);
    let child = spawn_loop(&fx.home);
    wait_for(30, "the marker cleared by the running supervisor", || {
        fx.home.join("state").join("kads.pid").exists()
            && store(&fx.home).kv_get(kads_ui::health::DRAINING_KEY).unwrap().is_none()
    });
    kill(child);
}

/// A supervisor with one session running is asked to stop (`kads stop`, or SIGTERM as a systemd
/// restart sends): it writes the drain marker once, the health reads DRAINING with the session
/// counted, and the marker goes when the supervisor exits.
fn drain_end_to_end(by_signal: bool) {
    let fx = fixture("", "");
    write(&fx.fake, &serde_json::to_string(&vec![fake_step(10_000)]).unwrap());
    add_b1(&fx);
    let mut child = spawn_loop(&fx.home);
    wait_for(30, "a running session row", || {
        fx.home.join("state").join("kads.db").exists() && !store(&fx.home).running_sessions().unwrap().is_empty()
    });
    if by_signal {
        let term = Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap();
        assert!(term.success());
    } else {
        let out = kads(&fx.home, Some(T0), &["stop"]);
        assert_eq!(code(&out), 0, "{}{}", text(&out.stdout), text(&out.stderr));
    }
    wait_for(10, "the drain marker", || store(&fx.home).kv_get(kads_ui::health::DRAINING_KEY).unwrap().is_some());
    let marker: Value = serde_json::from_str(&store(&fx.home).kv_get(kads_ui::health::DRAINING_KEY).unwrap().unwrap()).unwrap();
    assert_eq!(marker["pid"], json!(child.id()));
    assert_eq!(marker["reason"], json!(if by_signal { "signal" } else { "kads stop" }));
    assert_eq!(marker["since"], json!("2026-11-16T12:00:00+00:00"), "the loop's clock");
    // The loop's clock is fixed at T0; an hour later its tick and dispatch job would be late.
    let (rc, v) = health_json(&fx.home, "2026-11-16T13:00:00Z");
    assert_eq!(rc, 3, "{v}");
    assert!(checks_named(&v, "draining")[0]["text"].as_str().unwrap().contains("1 session(s) left"), "{v}");
    let status = child.wait().unwrap();
    assert!(status.success(), "the supervisor exits after its session: {status:?}");
    assert!(store(&fx.home).kv_get(kads_ui::health::DRAINING_KEY).unwrap().is_none(), "finish deletes the marker");
}

#[test]
fn sigterm_drains_reads_draining_and_the_marker_goes_when_the_supervisor_exits() {
    drain_end_to_end(true);
}

#[test]
fn kads_stop_drains_reads_draining_and_the_marker_goes_when_the_supervisor_exits() {
    drain_end_to_end(false);
}
