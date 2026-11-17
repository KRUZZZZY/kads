//! Integration tests for the shared runner, the `command` adapter, account
//! checks and the fake adapter. Scripts are tiny `sh` files in a temp dir and are
//! run as `/bin/sh <script>`, so no exec bit is needed and parallel tests cannot
//! hit ETXTBSY on freshly written files.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use kads_adapters::{
    check_account, run, AccountSpec, AdapterError, Caps, CancelToken, FakeAdapter, FakeStep,
    Outcome, ScriptAdapter, SessionRequest, StopReason, Usage,
};
use kads_core::model::{LaneRole, WindowKind};
use tempfile::TempDir;

/// Shrinks the SIGTERM->SIGKILL grace to 2 s for every test that spawns a child.
fn fast_kill() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::env::set_var("KADS_TEST_FAST_KILL", "1"));
}

fn script(dir: &TempDir, name: &str, body: &str) -> String {
    let path = dir.path().join(name);
    fs::write(&path, format!("{body}\n")).unwrap();
    path.display().to_string()
}

fn sh(path: &str) -> Vec<String> {
    vec!["/bin/sh".to_string(), path.to_string()]
}

fn caps(first_event_s: u64, quiet_s: u64) -> Caps {
    Caps {
        first_event_s,
        quiet_s,
        ..Caps::default()
    }
}

fn request(cwd: &Path, run_dir: PathBuf, command: Vec<String>, caps: Caps) -> SessionRequest {
    fast_kill();
    SessionRequest {
        unit: "unit-1".into(),
        lane: "lane-1".into(),
        role: LaneRole::Fix,
        purpose: "test".into(),
        model: "test-model".into(),
        effort: None,
        prompt: "hello".into(),
        cwd: cwd.to_path_buf(),
        run_dir,
        write: false,
        resume: None,
        account: None,
        caps,
        env: BTreeMap::new(),
        command,
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

fn account(name: &str, config_dir: PathBuf, identity_command: Vec<String>, expect: &str) -> AccountSpec {
    AccountSpec {
        name: name.into(),
        config_dir,
        allow_default_dir: false,
        check_config_dir: true,
        identity_command,
        expect_identity: expect.into(),
    }
}

fn pid_gone(target: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes for existence; it sends nothing.
    let rc = unsafe { libc::kill(target, 0) };
    rc == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn wait_group_gone(pgid: libc::pid_t) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if pid_gone(-pgid) {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must be installed");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn normal_run_parses_stream_and_drops_parent_secrets() {
    let dir = TempDir::new().unwrap();
    std::env::set_var("KADS_TEST_SECRET", "leak-me");
    let s = script(
        &dir,
        "normal.sh",
        r#"echo '{"type":"session","id":"sess-42"}'
echo '{"type":"usage","input":100,"output":20,"cache_read":5,"cost_usd":0.25}'
echo "{\"type\":\"text\",\"text\":\"secret=[$KADS_TEST_SECRET]\"}"
exit 0"#,
    );
    let req = request(dir.path(), dir.path().join("run"), sh(&s), caps(0, 0));
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.usage.requests, 1);
    assert_eq!(res.usage.input, 100);
    assert_eq!(res.usage.output, 20);
    assert_eq!(res.usage.cache_read, 5);
    assert_eq!(res.usage.peak_ctx, 105);
    assert!((res.usage.cost_usd - 0.25).abs() < 1e-9);
    assert_eq!(res.session_id.as_deref(), Some("sess-42"));
    assert_eq!(res.text, "secret=[]", "parent-only variable must not reach the child");
    assert!(!res.text.contains("leak-me"));
    assert!(res.outcome.counts_as_attempt());

    let log = fs::read_to_string(&res.log_path).unwrap();
    assert!(log.contains(r#""type":"session""#), "log: {log}");
    assert!(log.contains(r#""type":"usage""#), "log: {log}");
}

#[test]
fn limit_line_yields_limit_outcome_and_is_not_an_attempt() {
    let dir = TempDir::new().unwrap();
    let s = script(
        &dir,
        "limit.sh",
        r#"echo '{"type":"limit","until":"2030-01-01T00:00:00Z","window":"five_hour","reason":"five-hour window full"}'
exit 1"#,
    );
    let req = request(dir.path(), dir.path().join("run"), sh(&s), caps(0, 0));
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    match &res.outcome {
        Outcome::Limit { reason, until, window } => {
            assert_eq!(reason, "five-hour window full");
            assert_eq!(*until, Some(Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap()));
            assert_eq!(*window, Some(WindowKind::FiveHour));
        }
        other => panic!("expected Limit, got {other:?}"),
    }
    assert!(!res.outcome.counts_as_attempt());
}

#[test]
fn silent_nonzero_exit_is_a_refusal_not_an_attempt() {
    let dir = TempDir::new().unwrap();
    let s = script(&dir, "refuse.sh", "exit 1");
    let req = request(dir.path(), dir.path().join("run"), sh(&s), caps(0, 0));
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    assert!(
        matches!(&res.outcome, Outcome::Refused { reason, until: None } if reason.contains("rc=1")),
        "got {:?}",
        res.outcome
    );
    assert!(!res.outcome.counts_as_attempt());
}

#[test]
fn first_event_timeout_stalls_and_kills_quickly() {
    let dir = TempDir::new().unwrap();
    let s = script(&dir, "silent.sh", "sleep 30");
    let req = request(dir.path(), dir.path().join("run"), sh(&s), caps(1, 0));
    let started = Instant::now();
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(
        res.outcome,
        Outcome::Stalled {
            reason: StopReason::FirstEventTimeout { secs: 1 }
        }
    );
    assert!(!res.outcome.counts_as_attempt());
}

#[test]
fn quiet_timeout_stalls_and_leaves_no_process_group_behind() {
    let dir = TempDir::new().unwrap();
    let s = script(&dir, "quiet.sh", "echo \"pid $$\"\nsleep 30");
    let req = request(dir.path(), dir.path().join("run"), sh(&s), caps(5, 1));
    let started = Instant::now();
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(res.outcome, Outcome::Stalled { reason: StopReason::Quiet { secs: 1 } });
    assert!(!res.outcome.counts_as_attempt());

    let log = fs::read_to_string(&res.log_path).unwrap();
    let pid: libc::pid_t = log
        .lines()
        .find_map(|l| l.strip_prefix("pid "))
        .expect("script prints its pid")
        .trim()
        .parse()
        .unwrap();
    assert!(wait_group_gone(pid), "process group {pid} still alive after stall");
}

#[test]
fn request_cap_kills_with_request_cap_and_counts_as_attempt() {
    let dir = TempDir::new().unwrap();
    let s = script(
        &dir,
        "requests.sh",
        r#"echo '{"type":"usage","input":10,"output":1}'
echo '{"type":"usage","input":10,"output":1}'
echo '{"type":"usage","input":10,"output":1}'
sleep 30"#,
    );
    let mut c = caps(0, 0);
    c.max_requests = Some(2);
    let req = request(dir.path(), dir.path().join("run"), sh(&s), c);
    let started = Instant::now();
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(res.outcome, Outcome::Killed { reason: StopReason::RequestCap { cap: 2 } });
    assert!(res.outcome.counts_as_attempt());
}

#[test]
fn cancel_token_kills_and_is_not_an_attempt() {
    let dir = TempDir::new().unwrap();
    let s = script(&dir, "cancel.sh", "sleep 30");
    let req = request(dir.path(), dir.path().join("run"), sh(&s), caps(0, 0));
    let cancel = CancelToken::default();
    let c = cancel.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        c.cancel();
    });
    let started = Instant::now();
    let res = run(&ScriptAdapter, &req, &cancel).unwrap();
    canceller.join().unwrap();

    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(res.outcome, Outcome::Killed { reason: StopReason::Cancelled });
    assert!(!res.outcome.counts_as_attempt());
}

#[test]
fn account_checks_refuse_before_spawn() {
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("spawned");
    let s = script(&dir, "mark.sh", &format!("touch {}", marker.display()));

    // (a) config dir missing.
    let mut req = request(dir.path(), dir.path().join("run"), sh(&s), caps(0, 0));
    req.account = Some(account("missing", dir.path().join("nope"), vec![], ""));
    let err = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap_err();
    assert!(matches!(err, AdapterError::AccountMismatch(_)), "{err:?}");
    assert!(!marker.exists(), "script must not run when the account is refused");

    // (b) identity mismatch.
    let cfg = dir.path().join("cfg");
    fs::create_dir_all(&cfg).unwrap();
    let wrong = account(
        "acme",
        cfg.clone(),
        vec!["/bin/sh".into(), "-c".into(), "echo wrong".into()],
        "right",
    );
    let err = check_account(&wrong).unwrap_err();
    match &err {
        AdapterError::AccountMismatch(m) => {
            assert!(m.contains("wrong") && m.contains("right"), "message: {m}");
        }
        other => panic!("expected AccountMismatch, got {other:?}"),
    }
    req.account = Some(wrong);
    let err = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap_err();
    assert!(matches!(err, AdapterError::AccountMismatch(_)), "{err:?}");
    assert!(!marker.exists(), "script must not run on identity mismatch");

    // (c) identity match: proof is returned and the session runs.
    let right = account(
        "acme",
        cfg.clone(),
        vec!["/bin/sh".into(), "-c".into(), "echo right".into()],
        "right",
    );
    let proof = check_account(&right).unwrap();
    assert_eq!(proof.account, "acme");
    assert_eq!(proof.identity.as_deref(), Some("right"));
    req.account = Some(right);
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.account_proof.unwrap().identity.as_deref(), Some("right"));
    assert!(marker.exists());

    // (d) the default ~/.claude dir is refused unless allowed.
    let old_home = std::env::var_os("HOME");
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    std::env::set_var("HOME", &home);
    let default_dir = account("default", home.join(".claude"), vec![], "");
    let refused = check_account(&default_dir);
    let mut allowed = default_dir.clone();
    allowed.allow_default_dir = true;
    let allowed = check_account(&allowed);
    match old_home {
        Some(h) => std::env::set_var("HOME", h),
        None => std::env::remove_var("HOME"),
    }
    assert!(matches!(refused, Err(AdapterError::AccountMismatch(_))), "{refused:?}");
    assert!(allowed.is_ok(), "{allowed:?}");
}

#[test]
fn fake_adapter_ignores_extra_args() {
    let base = TempDir::new().unwrap();
    let fake = FakeAdapter::new(vec![FakeStep {
        report: Some("with mcp".into()),
        ..FakeStep::default()
    }]);
    let mut req = request(base.path(), base.path().join("run"), vec![], caps(0, 0));
    req.extra_args = vec!["--mcp-config".into(), "x".into()];
    let res = fake.run_fake(&req, &CancelToken::default()).unwrap();
    assert_eq!(res.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(res.text, "with mcp");
    assert_eq!(fake.calls().len(), 1);
}

#[test]
fn fake_adapter_commits_refuses_identity_mismatch_and_exhausts() {
    let base = TempDir::new().unwrap();
    let repo = base.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );

    let fake = FakeAdapter::new(vec![
        FakeStep {
            files: vec![("src/a.txt".into(), "alpha\n".into())],
            commit_message: Some("add alpha".into()),
            report: Some("wrote alpha".into()),
            usage: Usage {
                requests: 1,
                input: 10,
                output: 5,
                ..Usage::default()
            },
            session_id: Some("fake-1".into()),
            ..FakeStep::default()
        },
        FakeStep {
            files: vec![("src/b.txt".into(), "beta\n".into())],
            commit_message: Some("must not land".into()),
            identity: Some("wrong-user".into()),
            ..FakeStep::default()
        },
    ]);
    let cancel = CancelToken::default();
    let cfg = base.path().join("cfg");

    // Step 1: writes a file, commits, reports.
    let mut r1 = request(&repo, base.path().join("run1"), vec![], caps(0, 0));
    r1.write = true;
    let res1 = fake.run_fake(&r1, &cancel).unwrap();
    assert_eq!(res1.outcome, Outcome::Completed { rc: 0 });
    assert!(res1.outcome.counts_as_attempt());
    assert_eq!(res1.text, "wrote alpha");
    assert_eq!(res1.session_id.as_deref(), Some("fake-1"));
    assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    assert_eq!(git(&repo, &["log", "-1", "--format=%s"]).trim(), "add alpha");

    // Step 2: identity mismatch is refused before anything is written or committed.
    let mut r2 = r1.clone();
    r2.run_dir = base.path().join("run2");
    r2.account = Some(account("acme", cfg, vec![], "right"));
    let err = fake.run_fake(&r2, &cancel).unwrap_err();
    assert!(matches!(err, AdapterError::AccountMismatch(_)), "{err:?}");
    assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    assert!(!repo.join("src/b.txt").exists());

    // Step 3: the script has run out.
    let mut r3 = r1.clone();
    r3.run_dir = base.path().join("run3");
    let res3 = fake.run_fake(&r3, &cancel).unwrap();
    assert_eq!(
        res3.outcome,
        Outcome::DriverError {
            reason: "fake script exhausted".into()
        }
    );

    let calls = fake.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].unit, "unit-1");
    assert_eq!(calls[0].purpose, "test");
    assert_eq!(calls[0].account, None);
    assert_eq!(calls[1].account.as_deref(), Some("acme"));
}
