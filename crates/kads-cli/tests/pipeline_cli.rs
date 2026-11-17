//! End-to-end tests for `kads submit`, `kads unit move` and the pipeline section of `kads why
//! --unit`. Each test runs the built `kads` binary against a home under the cargo target tmp
//! directory, with a fixed clock. No model is called.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use kads_core::model::StepState;
use kads_store::Store;

const NOW: &str = "2026-11-16T12:00:00Z";

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .arg("--now")
        .arg(NOW)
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

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pipeline_cli").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_ok(home: &Path, args: &[&str]) -> Output {
    let out = kads(home, args);
    assert_eq!(code(&out), 0, "kads {args:?} failed:\n{}{}", stdout(&out), stderr(&out));
    out
}

/// A home with the example config, plus a two-step flow written by hand. The entry step `scan`
/// has a gate that is true for a bug, so a submitted unit waits there.
fn flow_home(name: &str) -> PathBuf {
    let home = scratch(name).join("home");
    run_ok(&home, &["init"]);
    std::fs::write(
        home.join("roles.toml"),
        "[[role]]\nname = \"scan\"\nkind = \"scan\"\nengine = \"internal:scan\"\noutcomes = [\"done\"]\n\n\
         [[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"internal:fix\"\noutcomes = [\"pass\"]\n",
    )
    .unwrap();
    std::fs::write(
        home.join("pipeline.toml"),
        "[pipeline]\nname = \"cli-flow\"\nversion = 1\nentry = [\"scan\"]\n\n\
         [[trigger]]\non = \"manual\"\nsubmit = { kind = \"code-review\", target = \"{arg}\" }\n\n\
         [[step]]\nname = \"scan\"\nrole = \"scan\"\nwhen = \"unit.kind == \\\"bug\\\"\"\nelse = \"complete\"\n\
         next = { done = \"fix\" }\n\n\
         [[step]]\nname = \"fix\"\nrole = \"fix\"\nnext = { pass = \"complete\" }\n",
    )
    .unwrap();
    run_ok(&home, &["config", "check"]);
    home
}

/// The value of one `key  value` row of the pipeline section of `why --unit`.
fn field(text: &str, key: &str) -> Option<String> {
    let section = text.split_once("\npipeline:\n")?.1;
    section.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?;
        (rest.starts_with(' ')).then(|| rest.trim().to_string())
    })
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).unwrap()
}

#[test]
fn submit_prints_the_unit_id_and_why_unit_shows_the_step_and_gate() {
    let home = flow_home("submit-why");
    let out = run_ok(&home, &["submit", "code-review", "src/lib.rs"]);
    let id = stdout(&out).trim().to_string();
    assert!(id.starts_with("code-review-20261116120000-"), "id {id}");

    let why = run_ok(&home, &["why", "--unit", &id]);
    let text = stdout(&why);
    assert!(text.contains("\npipeline:\n"), "{text}");
    assert_eq!(field(&text, "pipeline").as_deref(), Some("cli-flow"), "{text}");
    assert_eq!(field(&text, "step").as_deref(), Some("scan"), "{text}");
    assert_eq!(field(&text, "state").as_deref(), Some("waiting"), "{text}");
    assert_eq!(field(&text, "role").as_deref(), Some("scan (kind scan)"), "{text}");
    assert_eq!(field(&text, "rounds").as_deref(), Some("scan=1"), "{text}");
    let gate = field(&text, "last gate").unwrap_or_default();
    assert!(gate.starts_with("scan: `unit.kind == \"bug\"` = true (enter)"), "{text}");
}

#[test]
fn a_submitted_unit_carries_the_target_and_the_stdin_fields() {
    let home = flow_home("stdin");
    let mut child = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .arg("--now")
        .arg(NOW)
        .args(["submit", "code-review", "src/x.rs", "--json-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(br#"{"note": "from stdin"}"#).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let id = stdout(&out).trim().to_string();

    let unit = store(&home).get_unit(&id).unwrap().expect("unit stored");
    assert_eq!(unit.data["target"], serde_json::json!("src/x.rs"));
    assert_eq!(unit.data["note"], serde_json::json!("from stdin"));
    assert_eq!(unit.pipeline.as_deref(), Some("cli-flow"));
}

#[test]
fn submit_of_an_unknown_kind_exits_1_and_names_it() {
    let home = flow_home("unknown-kind");
    let out = kads(&home, &["submit", "no-such-kind", "x"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("no-such-kind"), "{}", stderr(&out));
}

#[test]
fn unit_move_places_a_pipeline_unit_and_refuses_a_classic_unit() {
    let home = flow_home("move");
    let id = stdout(&run_ok(&home, &["submit", "code-review", "src/lib.rs"])).trim().to_string();

    let out = run_ok(&home, &["unit", "move", &id, "fix", "--reason", "by hand"]);
    assert!(stdout(&out).contains("now at fix/waiting"), "{}", stdout(&out));
    let unit = store(&home).get_unit(&id).unwrap().unwrap();
    assert_eq!((unit.step.as_deref(), unit.state), (Some("fix"), Some(StepState::Waiting)));
    assert!(unit.status_reason.contains("by hand"), "{}", unit.status_reason);

    let why = stdout(&run_ok(&home, &["why", "--unit", &id]));
    assert_eq!(field(&why, "step").as_deref(), Some("fix"), "{why}");
    assert_eq!(field(&why, "rounds").as_deref(), Some("scan=1"), "{why}");

    // A unit added by hand is classic: the move is refused and nothing changes.
    run_ok(&home, &["unit", "add", "OP-1", "--kind", "bug", "--title", "classic"]);
    let refused = kads(&home, &["unit", "move", "OP-1", "fix", "--reason", "nope"]);
    assert_eq!(code(&refused), 1, "{}{}", stdout(&refused), stderr(&refused));
    assert!(stderr(&refused).contains("not on a pipeline"), "{}", stderr(&refused));
    assert!(store(&home).get_unit("OP-1").unwrap().unwrap().step.is_none());
}
