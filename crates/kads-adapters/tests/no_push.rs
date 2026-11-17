//! F-010 / F-050: a child started by an adapter cannot `git push`.
//! Every repository is a temp dir: a bare repo R (the push target) and a clone C of it.
//! Nothing is pushed to a real remote.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kads_adapters::{no_push_env, run, CancelToken, Caps, Outcome, ScriptAdapter, SessionRequest};
use kads_core::model::LaneRole;
use tempfile::TempDir;

const PUSH_ARGS: [&str; 3] = ["push", "origin", "HEAD:refs/heads/x"];

struct Pair {
    _tmp: TempDir,
    bare: PathBuf,
    clone: PathBuf,
}

/// A bare repo R and a clone C with one commit. The `origin` remote points at R.
fn pair() -> Pair {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("R");
    let clone = tmp.path().join("C");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&clone).unwrap();
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    git(&clone, &["init", "-q", "-b", "main"]);
    git(
        &clone,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    git(&clone, &["remote", "add", "origin", &bare.display().to_string()]);
    Pair {
        _tmp: tmp,
        bare,
        clone,
    }
}

fn git(dir: &Path, args: &[&str]) {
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
}

fn push(clone: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(clone).args(PUSH_ARGS);
    cmd
}

/// True when R has a ref `refs/heads/x`.
fn has_ref_x(bare: &Path) -> bool {
    Command::new("git")
        .current_dir(bare)
        .args(["rev-parse", "--verify", "--quiet", "refs/heads/x"])
        .output()
        .expect("git must be installed")
        .status
        .success()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn no_push_env_blocks_push_and_without_it_the_push_succeeds() {
    // Blocked: the same push fails and R stays empty.
    let blocked = pair();
    let before = fs::read(blocked.clone.join(".git/config")).unwrap();
    let out = push(&blocked.clone).envs(no_push_env()).output().unwrap();
    let after = fs::read(blocked.clone.join(".git/config")).unwrap();
    eprintln!("blocked push rc={:?} stderr: {}", out.status.code(), stderr_of(&out).trim());
    assert!(!out.status.success(), "push must fail with no_push_env");
    assert!(
        stderr_of(&out).contains("kads-push-blocked"),
        "failure must come from the rewritten URL: {}",
        stderr_of(&out)
    );
    assert!(!has_ref_x(&blocked.bare), "R must have no ref x after a blocked push");
    assert_eq!(before, after, "C/.git/config must be byte-identical");

    // Control: without the variables the same push succeeds, so the test is real.
    let open = pair();
    let out = push(&open.clone).output().unwrap();
    eprintln!("control push rc={:?} stderr: {}", out.status.code(), stderr_of(&out).trim());
    assert!(out.status.success(), "control push must succeed: {}", stderr_of(&out));
    assert!(has_ref_x(&open.bare), "control push must create ref x in R");
}

#[test]
fn script_adapter_child_cannot_push_and_the_failure_is_logged() {
    let p = pair();
    let scripts = TempDir::new().unwrap();
    let script = scripts.path().join("push.sh");
    fs::write(
        &script,
        "git push origin HEAD:refs/heads/x\necho \"push_rc=$?\"\n",
    )
    .unwrap();
    let config_before = fs::read(p.clone.join(".git/config")).unwrap();
    let run_dir = scripts.path().join("run");

    let req = request(
        &p.clone,
        run_dir,
        vec!["/bin/sh".to_string(), script.display().to_string()],
        BTreeMap::new(),
    );
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    assert_eq!(res.outcome, Outcome::Completed { rc: 0 }, "the script itself exits 0");
    let log = fs::read_to_string(&res.log_path).unwrap();
    eprintln!("session.log:\n{log}");
    assert!(log.contains("push_rc="), "script output must reach session.log");
    assert!(
        !log.contains("push_rc=0"),
        "the push inside the session must fail, log was:\n{log}"
    );
    assert!(
        log.contains("kads-push-blocked"),
        "session.log must show the rewritten-URL failure, log was:\n{log}"
    );
    assert!(!has_ref_x(&p.bare), "R must have no ref x after the session");
    assert_eq!(
        config_before,
        fs::read(p.clone.join(".git/config")).unwrap(),
        "C/.git/config must be byte-identical"
    );
}

#[test]
fn caller_env_cannot_switch_pushing_back_on() {
    let p = pair();
    let scripts = TempDir::new().unwrap();
    let script = scripts.path().join("push.sh");
    fs::write(&script, "git push origin HEAD:refs/heads/x\necho \"push_rc=$?\"\n").unwrap();

    // The request tries to clear the guard: a zero count and an override of the rewrite.
    let mut env = BTreeMap::new();
    env.insert("GIT_CONFIG_COUNT".to_string(), "0".to_string());
    env.insert("GIT_CONFIG_KEY_0".to_string(), "push.default".to_string());
    env.insert("GIT_CONFIG_VALUE_0".to_string(), "simple".to_string());
    let req = request(
        &p.clone,
        scripts.path().join("run"),
        vec!["/bin/sh".to_string(), script.display().to_string()],
        env,
    );
    let res = run(&ScriptAdapter, &req, &CancelToken::default()).unwrap();

    let log = fs::read_to_string(&res.log_path).unwrap();
    assert!(!log.contains("push_rc=0"), "push must still fail, log was:\n{log}");
    assert!(!has_ref_x(&p.bare), "R must have no ref x");
}

fn request(
    cwd: &Path,
    run_dir: PathBuf,
    command: Vec<String>,
    env: BTreeMap<String, String>,
) -> SessionRequest {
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
        caps: Caps {
            first_event_s: 0,
            quiet_s: 0,
            ..Caps::default()
        },
        env,
        command,
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}
