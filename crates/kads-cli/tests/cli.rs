//! End-to-end tests: run the built `kads` binary against a temporary home directory.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .expect("run kads")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

/// A fresh home with the example config written by `kads init`.
fn home() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let out = kads(&home, &["init"]);
    assert_eq!(
        code(&out),
        0,
        "init failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    (tmp, home)
}

fn read(home: &Path, file: &str) -> String {
    std::fs::read_to_string(home.join(file)).unwrap()
}

#[test]
fn init_writes_ten_files_and_config_check_passes() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("fresh");
    let out = kads(&home, &["init"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out).matches("wrote ").count(), 10);
    for file in kads_core::config::FILES {
        assert!(home.join(file).is_file(), "{file} missing");
    }
    let check = kads(&home, &["config", "check"]);
    assert_eq!(code(&check), 0, "{}{}", stdout(&check), stderr(&check));
    assert!(
        stdout(&check).starts_with("config ok ("),
        "{}",
        stdout(&check)
    );
}

#[test]
fn second_init_skips_every_file_and_keeps_edits() {
    let (_tmp, home) = home();
    let marker = "# local edit that must survive\n";
    std::fs::write(
        home.join("lanes.toml"),
        format!("{}{marker}", read(&home, "lanes.toml")),
    )
    .unwrap();
    let out = kads(&home, &["init"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(
        stdout(&out).matches("skipped ").count(),
        10,
        "{}",
        stdout(&out)
    );
    assert!(!stdout(&out).contains("wrote "), "{}", stdout(&out));
    assert!(read(&home, "lanes.toml").ends_with(marker));
}

#[test]
fn init_force_overwrites_and_never_deletes_extra_files() {
    let (_tmp, home) = home();
    std::fs::write(home.join("lanes.toml"), "# replaced\n").unwrap();
    std::fs::write(home.join("notes.txt"), "keep me").unwrap();
    let out = kads(&home, &["init", "--force"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(read(&home, "lanes.toml").contains("[[lane]]"));
    assert_eq!(read(&home, "notes.txt"), "keep me");
}

#[test]
fn lane_disable_updates_list_keeps_comments_and_logs_one_event() {
    let (_tmp, home) = home();
    let before = read(&home, "lanes.toml");
    let out = kads(&home, &["lane", "disable", "duet-features"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));

    let after = read(&home, "lanes.toml");
    for line in before.lines().filter(|l| l.starts_with('#')) {
        assert!(after.contains(line), "lost comment line {line:?}");
    }
    assert_ne!(before, after);

    let list = kads(&home, &["lane", "list", "--json"]);
    assert_eq!(code(&list), 0, "{}", stderr(&list));
    let lanes: Value = serde_json::from_str(&stdout(&list)).unwrap();
    let lane = lanes
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "duet-features")
        .unwrap();
    assert_eq!(lane["enabled"], Value::Bool(false));

    let log = kads(&home, &["log", "--kind", "config_change", "--json"]);
    assert_eq!(code(&log), 0, "{}", stderr(&log));
    let events: Vec<Value> = stdout(&log)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "config_change");
    assert_eq!(events[0]["actor"], "operator");
    assert_eq!(events[0]["lane"], "duet-features");
    let diff = events[0]["data"]["diff"].as_str().unwrap();
    assert!(diff.contains("enabled = false"), "{diff}");
    assert_eq!(events[0]["data"]["file"], "lanes.toml");
}

#[test]
fn lane_set_with_an_invalid_value_exits_1_and_leaves_the_file_identical() {
    let (_tmp, home) = home();
    let before = std::fs::read(home.join("lanes.toml")).unwrap();
    let out = kads(&home, &["lane", "set", "duet-features", "max_open=\"x\""]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("lanes.toml"), "{}", stderr(&out));
    assert_eq!(std::fs::read(home.join("lanes.toml")).unwrap(), before);
    let log = kads(&home, &["log", "--json"]);
    assert!(
        stdout(&log).trim().is_empty(),
        "rejected edit must not log: {}",
        stdout(&log)
    );
}

#[test]
fn lane_set_accepts_a_bare_word_as_a_string_and_a_literal_as_is() {
    let (_tmp, home) = home();
    // `slot_group=medium` is not a TOML literal, so it is written as a string.
    let out = kads(
        &home,
        &[
            "lane",
            "set",
            "duet-features",
            "slot_group=medium",
            "max_open=2",
        ],
    );
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let list = kads(&home, &["lane", "list", "--json"]);
    let lanes: Value = serde_json::from_str(&stdout(&list)).unwrap();
    let lane = lanes
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "duet-features")
        .unwrap();
    assert_eq!(lane["slot_group"], "medium");
    assert_eq!(lane["max_open"], 2);
}

#[test]
fn lane_clone_keeps_slot_group_and_is_disabled() {
    let (_tmp, home) = home();
    let out = kads(&home, &["lane", "clone", "duet-sonnet-haiku", "dup"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let list = kads(&home, &["lane", "list", "--json"]);
    let lanes: Value = serde_json::from_str(&stdout(&list)).unwrap();
    let dup = lanes
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "dup")
        .unwrap();
    assert_eq!(dup["slot_group"], "medium");
    assert_eq!(dup["enabled"], Value::Bool(false));
}

#[test]
fn lane_add_and_remove_round_trip() {
    let (_tmp, home) = home();
    let add = kads(
        &home,
        &[
            "lane",
            "add",
            "tmp-lane",
            "--pairing",
            "sonnet-haiku",
            "--account",
            "personal",
        ],
    );
    assert_eq!(code(&add), 0, "{}{}", stdout(&add), stderr(&add));
    let show = kads(&home, &["lane", "show", "tmp-lane"]);
    assert_eq!(code(&show), 0, "{}", stderr(&show));
    let value: Value = serde_json::from_str(&stdout(&show)).unwrap();
    assert_eq!(value["enabled"], Value::Bool(false));
    assert_eq!(value["runner"]["pairing"], "sonnet-haiku");
    assert_eq!(value["account"], "personal");
    assert!(value["models"].as_array().unwrap().len() >= 2, "{value}");

    let remove = kads(&home, &["lane", "remove", "tmp-lane"]);
    assert_eq!(code(&remove), 0, "{}{}", stdout(&remove), stderr(&remove));
    let gone = kads(&home, &["lane", "show", "tmp-lane"]);
    assert_eq!(code(&gone), 1);
}

#[test]
fn policy_disable_terra_priority_works() {
    let (_tmp, home) = home();
    let out = kads(&home, &["policy", "disable", "terra-priority"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let list = kads(&home, &["policy", "list", "--json"]);
    assert_eq!(code(&list), 0, "{}", stderr(&list));
    let policies: Value = serde_json::from_str(&stdout(&list)).unwrap();
    let terra = policies
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "terra-priority")
        .unwrap();
    assert_eq!(terra["enabled"], Value::Bool(false));
    let log = kads(&home, &["log", "--kind", "config_change", "--json"]);
    let event: Value = serde_json::from_str(stdout(&log).lines().next().unwrap()).unwrap();
    assert_eq!(event["data"]["file"], "policy.toml");
}

#[test]
fn policy_explain_lists_blocked_lanes_and_flags_runtime_conditions() {
    let (_tmp, home) = home();
    let out = kads(&home, &["policy", "explain", "terra-priority"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("depends on runtime state"), "{text}");
    // terra-priority is a prefer policy: it lists its scope but blocks nothing.
    assert!(
        text.contains("lanes in its scope (effect = prefer, so they are not blocked):"),
        "{text}"
    );
    // Lanes carrying the exempt flag must not be listed.
    assert!(!text.contains("duet-features ("), "{text}");
}

#[test]
fn status_json_parses_with_every_section() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let value: Value = serde_json::from_str(&stdout(&out)).expect("status --json must be JSON");
    for key in [
        "at",
        "units_by_status",
        "running",
        "lanes",
        "accounts",
        "recent_events",
    ] {
        assert!(value.get(key).is_some(), "missing {key}");
    }
    assert!(value["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["explain"].is_string()));
}

#[test]
fn status_text_runs() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(
        stdout(&out).contains("running sessions (0):"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn broken_lanes_toml_fails_config_check_with_its_position() {
    let (_tmp, home) = home();
    let text = read(&home, "lanes.toml");
    let edited = text.replacen(
        "name = \"sonnet-1\"\n",
        "name = \"sonnet-1\"\nbogus = 1\n",
        1,
    );
    assert_ne!(edited, text, "anchor line not found");
    std::fs::write(home.join("lanes.toml"), &edited).unwrap();
    let bogus_line = edited.lines().position(|l| l == "bogus = 1").unwrap() + 1;

    let out = kads(&home, &["config", "check"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let err = stderr(&out);
    assert!(err.contains(&format!("lanes.toml:{bogus_line}:")), "{err}");
    assert!(err.contains("bogus"), "{err}");
}

#[test]
fn log_rejects_a_bad_since_value() {
    let (_tmp, home) = home();
    let out = kads(&home, &["log", "--since", "yesterday-ish"]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("bad time"), "{}", stderr(&out));
}

#[test]
fn missing_home_reports_repo_toml_and_exits_1() {
    let tmp = tempfile::tempdir().unwrap();
    let out = kads(&tmp.path().join("nothing-here"), &["lane", "list"]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("repo.toml"), "{}", stderr(&out));
}

/// D-99: a train list file that is set but missing fails `kads config check`, with the key and
/// the path it resolved to; an absolute path to an existing file passes.
#[test]
fn config_check_errors_on_a_missing_train_list_file() {
    let (tmp, home) = home();
    let text = read(&home, "repo.toml");
    let edited = text.replacen("[train]\n", "[train]\nbaseline_file = \"merge/baseline-failures.txt\"\n", 1);
    assert_ne!(edited, text, "[train] not found");
    std::fs::write(home.join("repo.toml"), &edited).unwrap();
    let out = kads(&home, &["config", "check"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("baseline_file") && err.contains("merge/baseline-failures.txt") && err.contains("does not exist"), "{err}");

    let list = tmp.path().join("baseline-failures.txt");
    std::fs::write(&list, "test_a\n").unwrap();
    let fixed = text.replacen("[train]\n", &format!("[train]\nbaseline_file = \"{}\"\n", list.display()), 1);
    std::fs::write(home.join("repo.toml"), &fixed).unwrap();
    let out = kads(&home, &["config", "check"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
}
