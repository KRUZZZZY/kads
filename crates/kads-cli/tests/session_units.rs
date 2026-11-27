//! D-115: sessions as transient systemd units, driven through stub `systemd-run` / `systemctl`
//! scripts (no real user manager is touched): the stub starts `kads session-run <id>` in the
//! background and reports the unit active while that process lives. A real `systemd-run --user`
//! run is `real_systemd_unit_runs_a_stub_session`, opt-in with `KADS_TEST_SYSTEMD=1`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use kads_core::model::{EventKind, UnitStatus};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

const T0: &str = "2026-11-16T12:00:00Z";

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    fake: PathBuf,
    stubs: PathBuf,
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

fn exec(path: &Path, text: &str) {
    write(path, text);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// systemd-run stand-in: applies `--setenv`, `--working-directory` and the output file, starts the
/// command after `--` in the background and records its pid and arguments under the unit's name.
const STUB_RUN: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
name=""; wd="."; log=/dev/null
args="$*"
while [ $# -gt 0 ]; do
  case "$1" in
    --unit=*) name="${1#--unit=}" ;;
    --setenv=*) export "${1#--setenv=}" ;;
    --working-directory=*) wd="${1#--working-directory=}" ;;
    --property=StandardOutput=append:*) log="${1#--property=StandardOutput=append:}" ;;
    --) shift; break ;;
  esac
  shift
done
printf '%s\n' "$args" > "$dir/$name.args"
cd "$wd" || exit 1
nohup "$@" >> "$log" 2>&1 < /dev/null &
echo $! > "$dir/$name.pid"
"#;

/// systemctl stand-in: `show` prints one block per `<name>.service`, active while its pid lives.
const STUB_CTL: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
first=1
for a in "$@"; do
  case "$a" in
    *.service)
      name="${a%.service}"
      state=inactive; sub=dead
      if [ -f "$dir/$name.pid" ] && kill -0 "$(cat "$dir/$name.pid")" 2>/dev/null; then
        # A zombie (exited, not yet reaped by its parent) is not running.
        if ! grep -q '^State:.*Z' "/proc/$(cat "$dir/$name.pid")/status" 2>/dev/null; then state=active; sub=running; fi
      fi
      [ $first -eq 1 ] || printf '\n'
      first=0
      printf 'Id=%s\nActiveState=%s\nSubState=%s\nResult=success\n' "$a" "$state" "$sub"
      ;;
  esac
done
"#;

fn fixture(delay_ms: u64) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let home = root.join("home");
    let fake = root.join("fake.json");
    let stubs = root.join("stubs");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["config", "user.name", "fixture"]);
    git(&repo, &["config", "user.email", "fixture@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    write(&repo.join("README.md"), "fixture\n");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    exec(&stubs.join("systemd-run"), STUB_RUN);
    exec(&stubs.join("systemctl"), STUB_CTL);
    let fx = Fixture { _tmp: tmp, home, repo, fake, stubs };
    write_config(&fx);
    write_fake(&fx, delay_ms);
    let out = kads(&fx, Some(T0), &["unit", "add", "B1", "--kind", "bug", "--title", "t"]);
    assert_eq!(code(&out), 0, "unit add: {}", text(&out.stderr));
    fx
}

fn write_config(fx: &Fixture) {
    write(
        &fx.home.join("repo.toml"),
        &format!(
            "[repo]\nname = \"fixture\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"main\"\nworktree_root = \"{}\"\n\n\
             [report]\ndir = \"reports\"\n\n[negctl]\nproduct_globs = [\"src/**\"]\nnot_product_globs = [\"tests/**\", \"reports/**\"]\n\
             test_globs = [\"tests/**\"]\ntest_command = \"sh tests/t.sh\"\n\n[resources]\nnetwork_gate = false\nram_floor_gb = 0.0\ndisk_floor_gb = 0.0\nbtrfs_metadata_floor_gb = 0.0\nbtrfs_unallocated_floor_gb = 0.0\n",
            fx.repo.display(),
            fx.home.parent().unwrap().join("worktrees").display()
        ),
    );
    write(
        &fx.home.join("providers.toml"),
        &format!(
            "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n[[model]]\nid = \"fake-m\"\nprovider = \"fakep\"\nslots = 2\n",
            fx.fake.display()
        ),
    );
    write(
        &fx.home.join("lanes.toml"),
        "[[lane]]\nname = \"fixer\"\nkind = \"bug\"\nrole = \"fix\"\nrunner = { model = \"fake-m\" }\nmax_pct = 1.0\n",
    );
    write(&fx.home.join("schedule.toml"), "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n");
    write(
        &fx.home.join("policy.toml"),
        &format!(
            "[global]\ntick = \"1s\"\n\n[sessions]\nmemory_max_gb = 2\nsystemd_run = \"{}\"\nsystemctl = \"{}\"\n",
            fx.stubs.join("systemd-run").display(),
            fx.stubs.join("systemctl").display()
        ),
    );
}

/// One fix session on B1 that takes `delay_ms`.
fn write_fake(fx: &Fixture, delay_ms: u64) {
    let step = json!({
        "lines": ["fake session"], "rc": 0, "delay_ms": delay_ms, "outcome": null, "until": null,
        "files": [
            ["src/lib.txt", "FIXED\n"],
            ["tests/t.sh", "grep -q FIXED src/lib.txt\n"],
            ["reports/cluster-B1.md", "# B1\n\nFIXED\n\nSelf-check: sh tests/t.sh fails without the change and passes with it.\n"]
        ],
        "commit_message": "fix B1", "report": null, "identity": null,
        "usage": {"requests": 1, "input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "peak_ctx": 0, "cost_usd": 0.0},
        "session_id": null
    });
    write(&fx.fake, &serde_json::to_string_pretty(&vec![step]).unwrap());
}

fn command(fx: &Fixture, now: Option<&str>, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
    cmd.env("KADS_SESSIONS_MODE", "unit").arg("--home").arg(&fx.home);
    if let Some(now) = now {
        cmd.arg("--now").arg(now);
    }
    cmd.args(args);
    cmd
}

fn kads(fx: &Fixture, now: Option<&str>, args: &[&str]) -> Output {
    command(fx, now, args).output().expect("run kads")
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn store(fx: &Fixture) -> Store {
    Store::open(&fx.home.join("state").join("kads.db")).expect("open store")
}

fn summaries(fx: &Fixture, kind: EventKind) -> Vec<String> {
    store(fx)
        .events(&EventFilter { kind: Some(kind), ..EventFilter::default() })
        .unwrap()
        .into_iter()
        .map(|e| e.summary)
        .collect()
}

/// The one launch directory, and its spec.
fn launch(fx: &Fixture) -> (PathBuf, Value) {
    let root = fx.home.join("state").join("sessions");
    let dirs: Vec<PathBuf> = fs::read_dir(&root).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(dirs.len(), 1, "one launch: {dirs:?}");
    let spec: Value = serde_json::from_str(&fs::read_to_string(dirs[0].join("launch.json")).unwrap()).unwrap();
    (dirs[0].clone(), spec)
}

fn wait_for(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(secs);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pid_of(fx: &Fixture, unit_name: &str) -> Option<i32> {
    fs::read_to_string(fx.stubs.join(format!("{unit_name}.pid"))).ok()?.trim().parse().ok()
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn a_session_runs_in_its_unit_and_is_collected() {
    let fx = fixture(0);
    let out = kads(&fx, Some(T0), &["run", "--once"]);
    assert_eq!(code(&out), 0, "run: {}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(store(&fx).get_unit("B1").unwrap().unwrap().status, UnitStatus::InQa);

    let (dir, spec) = launch(&fx);
    let name = spec["unit_name"].as_str().unwrap().to_string();
    assert!(name.starts_with("kads-s-"), "{name}");
    assert_eq!(spec["lane"], "fixer");
    assert_eq!(spec["memory_max"], json!(2u64 << 30), "[sessions] memory_max_gb with no sandbox limit");
    let args = fs::read_to_string(fx.stubs.join(format!("{name}.args"))).unwrap();
    for want in [
        "--user",
        "--slice=kads-sessions.slice",
        "--collect",
        "--property=Type=exec",
        "--property=MemoryMax=2147483648",
        "--property=MemoryHigh=1825361100",
        "session-run",
    ] {
        assert!(args.contains(want), "systemd-run args lack {want}: {args}");
    }
    assert!(!args.contains("--setenv=INVOCATION_ID"), "systemd's own variables are not passed: {args}");

    let outcome: Value = serde_json::from_str(&fs::read_to_string(dir.join("outcome.json")).unwrap()).unwrap();
    assert_eq!(outcome["ok"], true, "{outcome}");
    assert!(dir.join("collected").is_file(), "collected marker written");
    let sessions = outcome["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{outcome}");
    if let Some(peak) = outcome["memory_peak"].as_u64() {
        let id = sessions[0].as_i64().unwrap();
        assert_eq!(store(&fx).session_memory_peak(id).unwrap(), Some(peak), "the peak is on the session row");
    }
    let sup = summaries(&fx, EventKind::Supervisor);
    assert!(sup.iter().any(|s| s.starts_with("fixer on B1: ")), "the session's own end event: {sup:?}");
    assert!(!sup.iter().any(|s| s.contains("without an outcome")), "{sup:?}");
}

#[test]
fn a_restarted_supervisor_adopts_a_running_unit_and_collects_it() {
    let fx = fixture(4000);
    // Supervisor 1 dispatches, then is stopped by a signal while the session runs.
    let mut sup1 = command(&fx, None, &["run"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_for("the session unit", 30, || fs::read_dir(fx.stubs.as_path()).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "pid")));
    let (_, spec) = launch(&fx);
    let name = spec["unit_name"].as_str().unwrap().to_string();
    let pid = pid_of(&fx, &name).unwrap();
    unsafe { libc::kill(sup1.id() as i32, libc::SIGTERM) };
    let stopped = Instant::now();
    let status = sup1.wait().unwrap();
    assert!(status.success(), "supervisor 1 exits cleanly");
    assert!(stopped.elapsed() < Duration::from_secs(3), "the stop does not wait for the session unit");
    assert!(alive(pid), "the session outlives its supervisor");
    let sup = summaries(&fx, EventKind::Supervisor);
    assert!(sup.iter().any(|s| s.contains("keep running for the next supervisor")), "{sup:?}");

    // Supervisor 2 adopts it, waits (--once) and collects its outcome; nothing is released as lost.
    let out = kads(&fx, None, &["run", "--once"]);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));
    let sup = summaries(&fx, EventKind::Supervisor);
    assert!(sup.iter().any(|s| s.contains(&format!("adopted running session unit {name}"))), "{sup:?}");
    assert!(!sup.iter().any(|s| s.contains("was preparing") || s.contains("was dispatched") || s.contains("without an outcome")), "{sup:?}");
    assert_eq!(store(&fx).get_unit("B1").unwrap().unwrap().status, UnitStatus::InQa);
    let (dir, _) = launch(&fx);
    assert!(dir.join("outcome.json").is_file() && dir.join("collected").is_file());
    assert_eq!(summaries(&fx, EventKind::Dispatch).len(), 1, "one dispatch, no second start");
}

#[test]
fn a_unit_that_dies_without_an_outcome_is_released_as_lost() {
    let fx = fixture(30_000);
    let mut sup1 = command(&fx, None, &["run"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_for("the session to write its row", 30, || !store(&fx).running_sessions().unwrap().is_empty());
    let (_, spec) = launch(&fx);
    let name = spec["unit_name"].as_str().unwrap().to_string();
    unsafe { libc::kill(sup1.id() as i32, libc::SIGTERM) };
    sup1.wait().unwrap();
    // The unit is killed (as an out-of-memory kill would) while no supervisor runs.
    let pid = pid_of(&fx, &name).unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL) };
    wait_for("the killed session", 10, || !alive(pid) || fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|s| s.contains("State:\tZ")));

    let out = kads(&fx, None, &["run", "--once"]);
    assert_eq!(code(&out), 0, "run 2: {}{}", text(&out.stdout), text(&out.stderr));
    let sup = summaries(&fx, EventKind::Supervisor);
    assert!(
        sup.iter().any(|s| s.contains(&format!("session unit {name} ended without an outcome"))),
        "{sup:?}"
    );
    assert!(store(&fx).running_sessions().unwrap().is_empty(), "the lost row is finished");
    let (dir, _) = launch(&fx);
    assert!(fs::read_to_string(dir.join("collected")).unwrap().starts_with("lost"));
}

#[test]
fn stop_drain_is_a_drain_request() {
    let fx = fixture(0);
    let out = kads(&fx, Some(T0), &["stop", "--queue", "--drain"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    let pending: Vec<String> = store(&fx).pending_control().unwrap().into_iter().map(|(_, r)| r).collect();
    assert_eq!(pending, vec!["stop-drain".to_string()]);
}

/// A real `systemd-run --user` unit, opt-in: `KADS_TEST_SYSTEMD=1 cargo test -p kads-cli --test
/// session_units real_systemd`. Units are named `kads-wpc-test-*` and collected when they end.
#[test]
fn real_systemd_unit_runs_a_stub_session() {
    if std::env::var("KADS_TEST_SYSTEMD").ok().as_deref() != Some("1") {
        eprintln!("skipped: set KADS_TEST_SYSTEMD=1 to run a real systemd-run --user unit");
        return;
    }
    let fx = fixture(500);
    let policy = fs::read_to_string(fx.home.join("policy.toml")).unwrap();
    let policy = policy
        .lines()
        .filter(|l| !l.starts_with("systemd_run") && !l.starts_with("systemctl"))
        .collect::<Vec<_>>()
        .join("\n");
    write(&fx.home.join("policy.toml"), &format!("{policy}\nunit_prefix = \"kads-wpc-test-\"\n"));
    let out = kads(&fx, Some(T0), &["run", "--once"]);
    assert_eq!(code(&out), 0, "run: {}{}", text(&out.stdout), text(&out.stderr));
    let (dir, spec) = launch(&fx);
    assert!(spec["unit_name"].as_str().unwrap().starts_with("kads-wpc-test-"));
    let outcome: Value = serde_json::from_str(&fs::read_to_string(dir.join("outcome.json")).unwrap()).unwrap();
    assert_eq!(outcome["ok"], true, "{outcome}");
    assert!(outcome["memory_peak"].as_u64().is_some_and(|b| b > 0), "the unit's cgroup peak: {outcome}");
    let id = outcome["sessions"][0].as_i64().unwrap();
    assert!(store(&fx).session_memory_peak(id).unwrap().is_some());
    assert_eq!(store(&fx).get_unit("B1").unwrap().unwrap().status, UnitStatus::InQa);
    let log = fs::read_to_string(dir.join("session-run.log")).unwrap_or_default();
    eprintln!("unit {} log: {log}", spec["unit_name"]);
}
