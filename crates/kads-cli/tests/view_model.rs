//! End-to-end: `kads status --view-model`, the text status and the `kads tui` flag checks, run
//! against a temporary home written by `kads init`.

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

fn home() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let out = kads(&home, &["init"]);
    assert_eq!(code(&out), 0, "init failed: {}{}", stdout(&out), stderr(&out));
    (tmp, home)
}

#[test]
fn status_view_model_parses_and_has_the_lanes_key() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--view-model"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let vm: Value = serde_json::from_str(&stdout(&out)).expect("--view-model must print JSON");
    assert!(vm.get("lanes").is_some_and(Value::is_array), "missing lanes");
    assert!(vm.get("kads").is_some_and(Value::is_object), "missing kads");
    // The example config enables duet lanes that wait for a quota sample nobody has written yet, so
    // the headline is not idle; the sub-line still counts the open units and running sessions.
    assert!(vm["headline"]["sub"].as_str().unwrap().contains("0 open units; 0 running"));
    assert!(vm["attention"].as_array().unwrap().iter().all(|a| a["level"] != "bad"));
}

#[test]
fn status_view_model_keeps_the_old_key_order() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--view-model"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let vm: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let keys: Vec<&str> = vm.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.first(), Some(&"at"));
    assert_eq!(keys.last(), Some(&"kads"));
    assert_eq!(keys.len(), 30);
}

#[test]
fn status_text_uses_the_four_sections() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    for title in ["== Overview ==", "== Work ==", "== Resources ==", "== Activity =="] {
        assert!(text.contains(title), "missing {title}: {text}");
    }
    assert!(text.contains("running sessions (0):"), "{text}");
}

#[test]
fn status_json_is_unchanged_in_shape() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let value: Value = serde_json::from_str(&stdout(&out)).expect("status --json must be JSON");
    assert!(value.get("units_by_status").is_some());
    assert!(value.get("lanes").is_some());
    assert!(value.get("headline").is_none(), "--json must not switch to the view model");
}

#[test]
fn status_view_model_and_json_together_are_refused() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--json", "--view-model"]);
    assert_ne!(code(&out), 0);
}

#[test]
fn tui_rejects_a_bad_refresh_before_touching_the_terminal() {
    let (_tmp, home) = home();
    let zero = kads(&home, &["tui", "--refresh", "0s"]);
    assert_eq!(code(&zero), 1, "{}{}", stdout(&zero), stderr(&zero));
    assert!(stderr(&zero).contains("--refresh"), "{}", stderr(&zero));

    let word = kads(&home, &["tui", "--refresh", "soon"]);
    assert_eq!(code(&word), 1, "{}{}", stdout(&word), stderr(&word));
}

#[test]
fn status_panel_prints_one_json_line_and_says_stopped_without_a_supervisor() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--panel"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert_eq!(text.trim_end().lines().count(), 1, "one line: {text}");
    let p: Value = serde_json::from_str(&text).expect("--panel must print JSON");
    assert_eq!(p["headline"]["text"], "KADS · stopped");
    assert_eq!(p["headline"]["level"], "bad");
    assert_eq!(p["panel"]["supervisor"], "stopped");
    assert!(p["epoch"].is_f64());
    assert!(p["attention"].as_array().unwrap().iter().any(|a| a["level"] == "bad"));
    assert!(p["panel"]["tooltip"].as_str().unwrap().starts_with("Needs you:"));
}

#[test]
fn status_panel_conflicts_with_json() {
    let (_tmp, home) = home();
    let out = kads(&home, &["status", "--panel", "--json"]);
    assert_ne!(code(&out), 0);
}
