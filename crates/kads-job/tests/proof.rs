//! The proof manifest check (STRUCTURE.md item a) on a throwaway git repository: a result whose proof
//! does not fit its claim fails the check, a fitting one passes, and the honest exits need no proof.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use kads_core::config::repo::ProofCfg;
use kads_job::checks::Level;
use kads_job::proof::{check, needed_kinds, port_needed_kinds, PortProof, ProofInput};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fx {
    _dir: TempDir,
    wt: PathBuf,
    run: PathBuf,
    cfg_dir: PathBuf,
    base: String,
    commit: String,
    cfg: ProofCfg,
}

fn globs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// A repo with a base commit, then one commit changing a product file and a test file.
fn fixture(extra_gui: bool) -> Fx {
    let dir = TempDir::new().unwrap();
    let wt = dir.path().join("wt");
    let run = dir.path().join("run");
    let cfg_dir = dir.path().join("cfg");
    for d in [&wt, &run, &cfg_dir, &cfg_dir.join("schemas"), &run.join("logs")] {
        fs::create_dir_all(d).unwrap();
    }
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene/schemas/proof.json");
    fs::copy(schema, cfg_dir.join("schemas/proof.json")).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(wt.join("src/core")).unwrap();
    fs::create_dir_all(wt.join("src/gui")).unwrap();
    fs::create_dir_all(wt.join("tests")).unwrap();
    fs::write(wt.join("src/core/a.cpp"), "int a(){return 1;}\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "base"]);
    let base = git(&wt, &["rev-parse", "HEAD"]);
    fs::write(wt.join("src/core/a.cpp"), "int a(){return 2;}\n").unwrap();
    fs::write(wt.join("tests/a_test.cpp"), "// test\n").unwrap();
    if extra_gui {
        fs::write(wt.join("src/gui/w.cpp"), "// ui\n").unwrap();
    }
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "fix"]);
    let commit = git(&wt, &["rev-parse", "HEAD"]);
    let cfg = ProofCfg {
        enabled: true,
        ui_globs: globs(&["src/gui/**"]),
        state_globs: globs(&["src/core/Song*"]),
        ..ProofCfg::default()
    };
    Fx { _dir: dir, wt, run, cfg_dir, base, commit, cfg }
}

fn regression(_fx: &Fx) -> Value {
    json!({"kind": "regression-test", "test_file": "tests/a_test.cpp", "red_exit": 1, "green_exit": 0})
}

fn manifest(fx: &Fx, artifacts: Vec<Value>) -> Value {
    json!({"unit": "U1", "worktree": fx.wt, "commit": fx.commit, "claim": "a returns 2", "artifacts": artifacts})
}

fn write(fx: &Fx, m: &Value) {
    fs::write(fx.run.join("logs/proof.json"), serde_json::to_string_pretty(m).unwrap()).unwrap();
}

fn run_check(fx: &Fx, verdict: Option<&str>) -> (Level, String) {
    let tests = globs(&["tests/**"]);
    let product = globs(&["src/**"]);
    let not_product = globs(&["tests/**"]);
    let r = check(&ProofInput {
        cfg: &fx.cfg,
        cfg_dir: &fx.cfg_dir,
        wt: &fx.wt,
        base: &fx.base,
        unit_id: "U1",
        verdict,
        run_dir: &fx.run,
        test_globs: &tests,
        product_globs: &product,
        not_product_globs: &not_product,
        port: None,
    });
    (r.item.level, r.item.detail)
}

#[test]
fn a_regression_test_red_then_green_passes() {
    let fx = fixture(false);
    write(&fx, &manifest(&fx, vec![regression(&fx)]));
    let (level, detail) = run_check(&fx, Some("FIXED"));
    assert_ne!(level, Level::Fail, "{detail}");
}

#[test]
fn a_missing_manifest_fails_and_names_what_the_claim_needs() {
    let fx = fixture(false);
    let (level, detail) = run_check(&fx, Some("FIXED"));
    assert_eq!(level, Level::Fail);
    assert!(detail.contains("missing") && detail.contains("regression-test"), "{detail}");
}

#[test]
fn a_test_that_never_failed_is_not_regression_proof() {
    let fx = fixture(false);
    let mut a = regression(&fx);
    a["red_exit"] = json!(0);
    write(&fx, &manifest(&fx, vec![a]));
    let (level, detail) = run_check(&fx, Some("FIXED"));
    assert_eq!(level, Level::Fail);
    assert!(detail.contains("regression-test"), "{detail}");
}

#[test]
fn a_test_file_the_branch_did_not_change_is_refused() {
    let fx = fixture(false);
    let mut a = regression(&fx);
    a["test_file"] = json!("tests/other.cpp");
    write(&fx, &manifest(&fx, vec![a]));
    assert_eq!(run_check(&fx, Some("FIXED")).0, Level::Fail);
}

#[test]
fn a_manifest_of_another_unit_or_commit_fails_on_provenance() {
    let fx = fixture(false);
    let mut m = manifest(&fx, vec![regression(&fx)]);
    m["unit"] = json!("OTHER");
    write(&fx, &m);
    assert!(run_check(&fx, Some("FIXED")).1.contains("is not U1"));
    let mut m = manifest(&fx, vec![regression(&fx)]);
    m["commit"] = json!(fx.base);
    write(&fx, &m);
    assert!(run_check(&fx, Some("FIXED")).1.contains("not a commit of this branch"));
}

#[test]
fn product_code_changed_after_the_proof_commit_fails() {
    let fx = fixture(false);
    write(&fx, &manifest(&fx, vec![regression(&fx)]));
    fs::write(fx.wt.join("src/core/a.cpp"), "int a(){return 3;}\n").unwrap();
    git(&fx.wt, &["commit", "-q", "-am", "later"]);
    let (level, detail) = run_check(&fx, Some("FIXED"));
    assert_eq!(level, Level::Fail);
    assert!(detail.contains("changed after the proof commit"), "{detail}");
}

#[test]
fn a_ui_change_needs_a_screenshot_with_a_matching_hash() {
    let fx = fixture(true);
    let shot = fx.run.join("logs/shot.png");
    fs::write(&shot, b"png-bytes").unwrap();
    write(&fx, &manifest(&fx, vec![regression(&fx)]));
    let (level, detail) = run_check(&fx, Some("FIXED"));
    assert_eq!(level, Level::Fail);
    assert!(detail.contains("screenshot-or-recording"), "{detail}");

    let sha = format!("{:x}", Sha256::digest(b"png-bytes"));
    let good = json!({"kind": "screenshot", "path": "logs/shot.png", "sha256": sha});
    write(&fx, &manifest(&fx, vec![regression(&fx), good]));
    assert_ne!(run_check(&fx, Some("FIXED")).0, Level::Fail);

    let bad = json!({"kind": "screenshot", "path": "logs/shot.png", "sha256": "00ff"});
    write(&fx, &manifest(&fx, vec![regression(&fx), bad]));
    assert!(run_check(&fx, Some("FIXED")).1.contains("does not match the file"));
}

#[test]
fn an_artifact_outside_the_run_and_the_worktree_is_refused() {
    let fx = fixture(false);
    let a = json!({"kind": "log", "path": "/etc/hostname"});
    write(&fx, &manifest(&fx, vec![regression(&fx), a]));
    assert!(run_check(&fx, Some("FIXED")).1.contains("outside this run"));
}

#[test]
fn the_honest_exits_need_no_proof_and_a_false_positive_needs_a_code_reference() {
    let fx = fixture(false);
    assert_eq!(run_check(&fx, Some("BLOCKED")).0, Level::Pass);
    assert_eq!(run_check(&fx, Some("NEEDS-CONTEXT")).0, Level::Pass);
    // The needs come from the verdict and the changed files, never from the manifest.
    let cfg = ProofCfg::default();
    assert_eq!(needed_kinds(&cfg, Some("FALSE-POSITIVE"), &[], false), vec!["code-reference-or-test"]);
    assert_eq!(needed_kinds(&cfg, Some("IMPLEMENTED"), &[], true), vec!["test"]);
    let cfg = ProofCfg { ui_globs: globs(&["src/gui/**"]), state_globs: globs(&["src/core/Song*"]), ..ProofCfg::default() };
    let both = needed_kinds(&cfg, Some("FIXED"), &["src/gui/w.cpp".into(), "src/core/Song.cpp".into()], true);
    assert_eq!(both, vec!["regression-test", "screenshot-or-recording", "state-sequence"]);
}

#[test]
fn a_state_sequence_names_two_states_and_the_test_that_drove_them() {
    let fx = fixture(false);
    let mut cfg = fx.cfg.clone();
    cfg.state_globs = globs(&["src/core/a*"]);
    let fx = Fx { cfg, ..fx };
    write(&fx, &manifest(&fx, vec![regression(&fx)]));
    assert!(run_check(&fx, Some("FIXED")).1.contains("state-sequence"));
    let seq = json!({"kind": "state-sequence", "states": ["stopped", "recording", "stopped"], "test": "RecordTest"});
    write(&fx, &manifest(&fx, vec![regression(&fx), seq]));
    assert_ne!(run_check(&fx, Some("FIXED")).0, Level::Fail);
}

/// Live 2026-11-22 (new-p14-257 r2): the fix base moved to a train the branch had not merged, and
/// the base's own GUI and state changes were counted as the branch's, demanding a screenshot and a
/// state sequence for a fix that touched neither.
#[test]
fn a_moved_fix_base_the_branch_has_not_merged_adds_no_needs_of_its_own() {
    let fx = fixture(false);
    let fix = git(&fx.wt, &["rev-parse", "HEAD"]);
    git(&fx.wt, &["checkout", "-q", "-b", "train", &fx.base]);
    fs::write(fx.wt.join("src/gui/train.cpp"), "// ui from the train\n").unwrap();
    fs::write(fx.wt.join("src/core/Song.cpp"), "// state from the train\n").unwrap();
    git(&fx.wt, &["add", "-A"]);
    git(&fx.wt, &["commit", "-q", "-m", "train"]);
    let moved = git(&fx.wt, &["rev-parse", "HEAD"]);
    git(&fx.wt, &["checkout", "-q", &fix]);
    let fx = Fx { base: moved, ..fx };
    write(&fx, &manifest(&fx, vec![regression(&fx)]));
    let (level, detail) = run_check(&fx, Some("FIXED"));
    assert_ne!(level, Level::Fail, "{detail}");
}

fn run_port_check(fx: &Fx, port: PortProof) -> (Level, String) {
    let tests = globs(&["tests/**"]);
    let product = globs(&["src/**"]);
    let not_product = globs(&["tests/**"]);
    let r = check(&ProofInput {
        cfg: &fx.cfg,
        cfg_dir: &fx.cfg_dir,
        wt: &fx.wt,
        base: &fx.base,
        unit_id: "U1",
        verdict: Some("FIXED"),
        run_dir: &fx.run,
        test_globs: &tests,
        product_globs: &product,
        not_product_globs: &not_product,
        port: Some(port),
    });
    (r.item.level, r.item.detail)
}

/// The original's accepted manifest, in its own run directory.
fn accepted_manifest(fx: &Fx) -> (PathBuf, PathBuf) {
    let run = fx._dir.path().join("orig-run");
    fs::create_dir_all(run.join("logs")).unwrap();
    let path = run.join("logs/proof.json");
    fs::write(&path, serde_json::to_string(&manifest(fx, vec![regression(fx)])).unwrap()).unwrap();
    (path, run)
}

/// D-108 (live: ports failing "no artifact shows `screenshot-or-recording`"): a rebase that did not
/// change the GUI change re-proves nothing; the accepted proof carries forward.
#[test]
fn a_port_whose_rebase_left_the_gui_change_alone_carries_the_accepted_proof_forward() {
    let fx = fixture(true);
    // The GUI file changed on the branch, so a fresh fix would need a screenshot.
    assert_eq!(run_check(&fx, Some("FIXED")).0, Level::Fail);
    let port = PortProof { accepted_head: fx.commit.clone(), carried: vec![accepted_manifest(&fx)] };
    let (level, detail) = run_port_check(&fx, port);
    assert_eq!(level, Level::Pass, "{detail}");
    assert!(detail.contains("carried forward"), "{detail}");
}

#[test]
fn a_port_needs_its_tests_and_fresh_gui_proof_only_for_what_the_rebase_changed() {
    let fx = fixture(true);
    // No accepted proof to carry: the tests must be shown again.
    let (level, detail) = run_port_check(&fx, PortProof { accepted_head: fx.commit.clone(), carried: vec![] });
    assert_eq!(level, Level::Fail);
    assert!(detail.contains("needs: test") && !detail.contains("screenshot"), "{detail}");

    // The rebase changes the GUI line itself: now a screenshot is needed.
    fs::write(fx.wt.join("src/gui/w.cpp"), "// ui, resolved differently\n").unwrap();
    git(&fx.wt, &["commit", "-qam", "resolve conflict"]);
    let port = PortProof { accepted_head: fx.commit.clone(), carried: vec![accepted_manifest(&fx)] };
    let (level, detail) = run_port_check(&fx, port);
    assert_eq!(level, Level::Fail);
    assert!(detail.contains("screenshot-or-recording"), "{detail}");
    assert!(!detail.contains("state-sequence"), "{detail}");
}

#[test]
fn port_needed_kinds_are_tests_plus_rebase_touched_globs() {
    let cfg = ProofCfg { ui_globs: globs(&["src/gui/**"]), state_globs: globs(&["src/core/Song*"]), ..ProofCfg::default() };
    assert_eq!(port_needed_kinds(&cfg, Some("FIXED"), &[]), vec!["test"]);
    assert_eq!(port_needed_kinds(&cfg, Some("FIXED"), &["src/gui/a.cpp".into()]), vec!["test", "screenshot-or-recording"]);
    assert!(port_needed_kinds(&cfg, Some("BLOCKED"), &["src/gui/a.cpp".into()]).is_empty());
}
