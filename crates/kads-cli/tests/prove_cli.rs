//! `kads prove FILE` (D-86) on the worked example: exit 0 when every law holds, 1 when one is broken
//! or the flow does not compile, and `--json` for scripts.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads")).arg("--home").arg(home).args(args).output().expect("run kads")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn show(out: &Output) -> String {
    format!("{}{}", stdout(out), String::from_utf8_lossy(&out.stderr))
}

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/flows/terra-train.toml")
}

/// A copy of the example with `old` replaced by `new`, written into `dir`.
fn broken_copy(dir: &Path, old: &str, new: &str) -> PathBuf {
    let text = std::fs::read_to_string(example()).expect("example flow");
    assert!(text.contains(old), "the example no longer contains `{old}`");
    let path = dir.join("broken.toml");
    std::fs::write(&path, text.replacen(old, new, 1)).expect("write flow");
    path
}

/// Without "findings go first", ordinary bugs can keep both lanes busy for ever.
const PRIORITY: &str = "when = \"fixing < 2 and count.finding.open == 0\"";

#[test]
fn the_example_proves_and_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let out = kads(tmp.path(), &["prove", example().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", show(&out));
    let text = stdout(&out);
    assert!(text.contains("all 10 checks hold"), "{text}");
    assert!(!text.contains("BROKEN"), "{text}");
}

#[test]
fn a_broken_copy_exits_one_and_prints_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let path = broken_copy(tmp.path(), PRIORITY, "when = \"fixing < 2\"");
    let out = kads(tmp.path(), &["prove", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", show(&out));
    let text = stdout(&out);
    assert!(text.contains("BROKEN  an open finding is always picked up [leads-to]"), "{text}");
    assert!(text.contains("then: the run can go round for ever"), "{text}");
}

#[test]
fn a_flow_that_does_not_compile_exits_one() {
    let tmp = tempfile::tempdir().unwrap();
    let path = broken_copy(tmp.path(), PRIORITY, "when = \"fixing < 2 and count.findings.open == 0\"");
    let out = kads(tmp.path(), &["prove", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", show(&out));
    assert!(stdout(&out).contains("does not make sense yet"), "{}", show(&out));
    assert!(stdout(&out).contains("unknown name `count.findings.open`"), "{}", show(&out));
}

#[test]
fn json_output_parses() {
    let tmp = tempfile::tempdir().unwrap();
    let out = kads(tmp.path(), &["prove", example().to_str().unwrap(), "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", show(&out));
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap_or_else(|e| panic!("{e}: {}", show(&out)));
    let report = &v[0]["report"];
    assert_eq!(report["name"], "terra-train");
    assert_eq!(report["proved"].as_array().map(Vec::len), Some(10));
    assert_eq!(report["findings"].as_array().map(Vec::len), Some(0));

    let path = broken_copy(tmp.path(), PRIORITY, "when = \"fixing < 2\"");
    let out = kads(tmp.path(), &["prove", path.to_str().unwrap(), "--json"]);
    assert_eq!(out.status.code(), Some(1), "{}", show(&out));
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap_or_else(|e| panic!("{e}: {}", show(&out)));
    let findings = v[0]["report"]["findings"].as_array().cloned().unwrap_or_default();
    assert!(findings.iter().any(|f| f["check"] == "leads-to" && f["law"] == "an open finding is always picked up"), "{v:#}");
}
