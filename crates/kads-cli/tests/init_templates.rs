//! `kads init --template` (DESIGN-ROLES §10.3): each template writes into a fresh home and its
//! config checks; existing files are kept unless --force. Scratch homes live under `target/tmp`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn scratch() -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}

fn kads(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .env("KADS_BIN", env!("CARGO_BIN_EXE_kads"))
        .args(args)
        .output()
        .expect("run kads")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn each_template_inits_into_a_fresh_home_and_its_config_checks() {
    for template in ["classic", "code-review", "minimal"] {
        let dir = scratch();
        let home = dir.path().join("home").display().to_string();
        let init = kads(&["--home", &home, "init", "--template", template]);
        assert_eq!(init.status.code(), Some(0), "{template} init:\n{}", text(&init.stdout));
        let check = kads(&["--home", &home, "config", "check"]);
        assert_eq!(check.status.code(), Some(0), "{template} config check:\n{}", text(&check.stdout));
    }
}

#[test]
fn a_pipeline_template_writes_its_prompts_schemas_and_scenarios() {
    let dir = scratch();
    let home = dir.path().join("home");
    let home_s = home.display().to_string();
    assert_eq!(kads(&["--home", &home_s, "init", "--template", "code-review"]).status.code(), Some(0));
    for rel in ["pipeline.toml", "roles.toml", "prompts/fix.md", "schemas/review.json", "scenarios/happy-path.toml", "scenarios/limits-and-timeouts.toml"] {
        assert!(home.join(rel).is_file(), "missing {rel}");
    }
    assert_eq!(kads(&["--home", &home_s, "init", "--template", "minimal"]).status.code(), Some(0));
    assert!(home.join("scenarios/basic.toml").is_file());
}

#[test]
fn init_keeps_existing_files_unless_forced() {
    let dir = scratch();
    let home = dir.path().join("home");
    let home_s = home.display().to_string();
    assert_eq!(kads(&["--home", &home_s, "init", "--template", "code-review"]).status.code(), Some(0));
    let roles = home.join("roles.toml");
    let marker = "# edited by the test\n";
    fs::write(&roles, format!("{}{marker}", fs::read_to_string(&roles).unwrap())).unwrap();

    let again = kads(&["--home", &home_s, "init", "--template", "code-review"]);
    let out = text(&again.stdout);
    assert_eq!(again.status.code(), Some(0), "{out}");
    assert!(out.contains("skipped roles.toml"), "{out}");
    assert!(fs::read_to_string(&roles).unwrap().contains(marker), "an existing file was overwritten");

    let forced = kads(&["--home", &home_s, "init", "--template", "code-review", "--force"]);
    let out = text(&forced.stdout);
    assert_eq!(forced.status.code(), Some(0), "{out}");
    assert!(out.contains("wrote roles.toml"), "{out}");
    assert!(!fs::read_to_string(&roles).unwrap().contains(marker), "--force did not overwrite");
}

#[test]
fn an_unknown_template_is_refused() {
    let dir = scratch();
    let home = dir.path().join("home").display().to_string();
    let out = kads(&["--home", &home, "init", "--template", "nope"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}
