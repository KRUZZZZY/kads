//! `kads lane test <LANE>` on the fake adapter: a lane passes only when every side answers the marker,
//! and every other ending is reported as a failure with its reason. No model is called.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    fake: PathBuf,
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository, and a home with a fake provider, a single-model lane, a pairing lane and a lane
/// whose model the provider does not serve.
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let home = root.join("home");
    let fake = root.join("fake.json");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["-c", "user.name=f", "-c", "user.email=f@localhost", "commit", "-q", "--allow-empty", "-m", "base"]);
    write(
        &home.join("repo.toml"),
        &format!(
            "[repo]\nname = \"fixture\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"main\"\nworktree_root = \"{}\"\n\n[resources]\nnetwork_gate = false\nram_floor_gb = 0.0\ndisk_floor_gb = 0.0\nbtrfs_metadata_floor_gb = 0.0\nbtrfs_unallocated_floor_gb = 0.0\n",
            repo.display(),
            root.join("worktrees").display()
        ),
    );
    write(
        &home.join("providers.toml"),
        &format!(
            "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n\
             [[model]]\nid = \"fake-lead\"\nprovider = \"fakep\"\n\n[[model]]\nid = \"fake-worker\"\nprovider = \"fakep\"\n",
            fake.display()
        ),
    );
    write(
        &home.join("pairings.toml"),
        "[profile.lead]\nmodel = \"fake-lead\"\n\n[profile.worker]\nmodel = \"fake-worker\"\n\n\
         [pairing.duo]\nlead = \"lead\"\nworker = \"worker\"\n",
    );
    write(
        &home.join("lanes.toml"),
        "[[lane]]\nname = \"solo\"\nkind = \"any\"\nenabled = false\nrunner = { model = \"fake-worker\" }\n\n\
         [[lane]]\nname = \"pair\"\nkind = \"any\"\nenabled = false\nrunner = { pairing = \"duo\" }\n",
    );
    write(&home.join("policy.toml"), "[global]\ntick = \"1s\"\n");
    Fixture { _tmp: tmp, home, fake }
}

fn step(report: &str, outcome: Option<&str>, rc: i32) -> Value {
    json!({
        "lines": ["fake session"], "rc": rc, "delay_ms": 0, "outcome": outcome, "until": null,
        "files": [], "commit_message": null, "report": report, "identity": null,
        "usage": {"requests": 1, "input": 10, "output": 2, "cache_read": 0, "cache_write": 0, "peak_ctx": 10, "cost_usd": 0.0},
        "session_id": null
    })
}

fn script(fx: &Fixture, steps: Vec<Value>) {
    fs::write(&fx.fake, serde_json::to_string(&Value::Array(steps)).unwrap()).unwrap();
}

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads")).arg("--home").arg(home).args(args).output().expect("run kads")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_lane_whose_model_answers_the_marker_passes() {
    let fx = fixture();
    script(&fx, vec![step("KADS-LANE-OK", None, 0)]);
    let out = kads(&fx.home, &["lane", "test", "solo"]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("PASS  model fake-worker"), "{text}");
    assert!(text.contains("lane test solo: ok"), "{text}");
    // The run directory is kept under the home's state, with the prompt the session was given.
    let runs = fx.home.join("state").join("lane-test");
    let dirs: Vec<_> = fs::read_dir(&runs).unwrap().collect();
    assert_eq!(dirs.len(), 1, "one test root per run");
}

#[test]
fn every_other_ending_fails_with_its_reason_and_exit_one() {
    let fx = fixture();
    for (s, expect) in [
        (step("hello", None, 0), "lacks KADS-LANE-OK"),
        (step("", Some("limit"), 0), "usage limit"),
        (step("", Some("refused"), 1), "refused"),
        (step("", Some("stall"), 0), "stalled"),
    ] {
        script(&fx, vec![s]);
        let out = kads(&fx.home, &["lane", "test", "solo", "--json"]);
        let text = stdout(&out);
        assert_eq!(out.status.code(), Some(1), "{expect}: {text}");
        let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
        assert_eq!(v["ok"], json!(false), "{text}");
        let detail = v["sides"][0]["detail"].as_str().unwrap();
        assert!(detail.contains(expect), "expected {expect:?} in {detail:?}");
    }
}

#[test]
fn a_pairing_lane_tests_its_lead_and_its_worker_alone() {
    let fx = fixture();
    script(&fx, vec![step("KADS-LANE-OK", None, 0)]);
    let out = kads(&fx.home, &["lane", "test", "pair", "--json"]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let sides: Vec<(&str, &str)> = v["sides"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["side"].as_str().unwrap(), s["model"].as_str().unwrap()))
        .collect();
    assert_eq!(sides, vec![("lead", "fake-lead"), ("worker", "fake-worker")]);
}

#[test]
fn an_unknown_lane_is_exit_two_and_a_lane_that_cannot_be_built_fails_with_the_reason() {
    let fx = fixture();
    script(&fx, vec![step("KADS-LANE-OK", None, 0)]);
    let out = kads(&fx.home, &["lane", "test", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    // The fake provider's script is unreadable: the runner cannot be built, and the lane test says why.
    fs::remove_file(&fx.fake).unwrap();
    let out = kads(&fx.home, &["lane", "test", "solo"]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("FAIL") && text.contains("cannot build the lane's runner"), "{text}");
}
