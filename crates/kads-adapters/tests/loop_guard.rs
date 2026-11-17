//! Log-content loop detector (D-68). Test names and inputs follow PY `qwen/test_stuck_detector.py`.
//! Pure cases use fake log lines; the last case runs a real session through `adapter::run`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, Instant};

use kads_adapters::loop_guard::{check_log, detect, Watch};
use kads_adapters::{run, Caps, CancelToken, Outcome, ScriptAdapter, SessionRequest, StopReason};
use kads_core::config::policy::LoopGuardCfg;
use kads_core::model::LaneRole;
use tempfile::TempDir;

fn lines(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn on(action: &str, check_every_s: u64) -> LoopGuardCfg {
    LoopGuardCfg { enabled: true, action: action.into(), check_every_s, ..LoopGuardCfg::default() }
}

#[test]
fn test_progress_is_not_stuck() {
    let v: Vec<String> = (0..100).map(|i| format!("[{i:3}%] Building CXX object src/core/File{i}.cpp.o")).collect();
    assert!(detect(&v, &LoopGuardCfg::default()).is_none());
}

#[test]
fn test_same_line_repeated_is_flagged() {
    let mut v = vec!["thinking about the crossfader undo step".to_string()];
    v.extend(vec!["exec: cmake --build build --target zene -j2 (rc=2)".to_string(); 15]);
    let verdict = detect(&v, &LoopGuardCfg::default()).expect("a loop");
    assert_eq!(verdict.kind, "repeat");
}

#[test]
fn test_timestamps_and_hashes_do_not_hide_a_loop() {
    let v: Vec<String> = (0..14)
        .map(|i| format!("2026-10-25T10:{i:02}:07Z fetching deadbeef{i:02}1234 failed to connect to host"))
        .collect();
    assert_eq!(detect(&v, &LoopGuardCfg::default()).expect("a loop").kind, "repeat");
}

#[test]
fn test_two_step_ping_pong() {
    let v = lines(&["exec: sed -n 1,80p src/core/Mixer.cpp", "output: the file is unchanged since the last read"].repeat(7));
    let verdict = detect(&v, &LoopGuardCfg::default()).expect("a loop");
    assert_eq!(verdict.kind, "cycle");
    assert!(verdict.detail.contains("2-line"), "{}", verdict.detail);
}

#[test]
fn test_repeated_error_between_other_work() {
    let mut v = Vec::new();
    for i in 0..10 {
        v.push(format!("editing file number {i} with a new approach"));
        v.push("error: No Q_OBJECT in the class passed to findChild".to_string());
    }
    assert_eq!(detect(&v, &LoopGuardCfg::default()).expect("a loop").kind, "error-loop");
}

#[test]
fn test_short_lines_are_ignored() {
    let mut v = vec!["}"; 100];
    v.extend(vec!["ok"; 100]);
    assert!(detect(&lines(&v), &LoopGuardCfg::default()).is_none());
}

#[test]
fn test_short_loop_below_threshold_is_fine() {
    let v = lines(&["ctest -R MixerTest passed with the new test"; 5]);
    assert!(detect(&v, &LoopGuardCfg::default()).is_none());
}

#[test]
fn test_check_log_reads_only_the_tail() {
    let dir = TempDir::new().unwrap();
    let p = dir.path().join("session.log");
    fs::write(&p, format!("{}\n{}", "x".repeat(5000), "retrying the same failing command line now\n".repeat(30))).unwrap();
    let cfg = LoopGuardCfg { tail_bytes: 2000, ..LoopGuardCfg::default() };
    assert_eq!(check_log(&p, &cfg).expect("a loop").kind, "repeat");
    assert!(check_log(&dir.path().join("missing.log"), &cfg).is_none());
}

fn looping_log(dir: &TempDir) -> PathBuf {
    let p = dir.path().join("session.log");
    fs::write(&p, "the same failing command line again\n".repeat(40)).unwrap();
    p
}

#[test]
fn test_off_without_knob() {
    let dir = TempDir::new().unwrap();
    let log = looping_log(&dir);
    let mut w = Watch::default();
    assert!(w.poll(&log, &LoopGuardCfg::default(), Instant::now()).is_none());
}

#[test]
fn test_watch_reports_once_and_respects_interval() {
    let dir = TempDir::new().unwrap();
    let log = looping_log(&dir);
    let cfg = on("stop", 60);
    let base = Instant::now();
    let mut w = Watch::default();
    assert_eq!(w.poll(&log, &cfg, base).expect("a verdict").kind, "repeat");
    assert_eq!(w.action, "stop");
    assert!(w.stops());
    assert!(w.poll(&log, &cfg, base + Duration::from_secs(120)).is_none(), "already reported for this session");
}

fn fast_kill() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::env::set_var("KADS_TEST_FAST_KILL", "1"));
}

/// A session that prints the same line 40 times and then sleeps for `linger` seconds.
fn looping_session(dir: &TempDir, action: &str, linger: u64) -> Outcome {
    fast_kill();
    let body = format!(
        "i=0\nwhile [ $i -lt 40 ]; do echo 'retrying the same failing command line now'; i=$((i+1)); done\nsleep {linger}\n"
    );
    let path = dir.path().join("loop.sh");
    fs::write(&path, body).unwrap();
    let caps = Caps {
        loop_guard: on(action, 0),
        ..Caps::default()
    };
    let req = SessionRequest {
        unit: "unit-1".into(),
        lane: "lane-1".into(),
        role: LaneRole::Fix,
        purpose: "test".into(),
        model: "test-model".into(),
        effort: None,
        prompt: "hello".into(),
        cwd: dir.path().to_path_buf(),
        run_dir: dir.path().join("run"),
        write: false,
        resume: None,
        account: None,
        caps,
        env: BTreeMap::new(),
        command: vec!["/bin/sh".into(), path.display().to_string()],
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    };
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    let log = fs::read_to_string(&res.log_path).unwrap();
    assert!(log.contains("[kads] looks stuck: repeat"), "log: {log}");
    res.outcome
}

#[test]
fn test_run_session_stops_a_looping_session_only_when_action_is_stop() {
    let dir = TempDir::new().unwrap();
    let stopped = looping_session(&dir, "stop", 60);
    assert!(
        matches!(&stopped, Outcome::Killed { reason: StopReason::LoopDetected { kind, .. } } if kind == "repeat"),
        "{stopped:?}"
    );
    assert!(stopped.counts_as_attempt());

    let dir2 = TempDir::new().unwrap();
    let observed = looping_session(&dir2, "log", 2);
    assert_eq!(observed, Outcome::Completed { rc: 0 });
}
