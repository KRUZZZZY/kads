//! Scope guard (D-68). Test names and inputs follow PY `qwen/test_scope_guard.py`. The pure cases call
//! the functions; the last case runs `checks::submit_check` on a temporary git repository.

use std::fs;
use std::path::Path;
use std::process::Command;

use kads_core::config::repo::{NegctlCfg, ScopeGuardCfg};
use kads_core::model::UnitKind;
use kads_job::checks::{self, Level, SubmitInput};
use kads_job::scope_guard::{self as G, ScopeInput};
use serde_json::json;
use tempfile::TempDir;

const LABEL: &str = "patch stays inside the finding's scope";

fn on() -> ScopeGuardCfg {
    ScopeGuardCfg { enabled: true, fail: false, max_product_lines: 200 }
}

fn product() -> Vec<String> {
    vec!["src/**".into(), "include/**".into(), "plugins/**".into()]
}

fn not_product() -> Vec<String> {
    NegctlCfg::default().not_product_globs.into_iter().chain(["tests/**".to_string()]).collect()
}

fn item() -> serde_json::Value {
    json!({"cluster": "9", "file": "src/core/Mixer.cpp", "batch": [{"cluster": "10", "file": "src/core/Track.cpp"}]})
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn test_off_or_no_finding_file_says_nothing() {
    let finding = G::finding_files(&item());
    let changed = strings(&["src/gui/X.cpp"]);
    let off = ScopeGuardCfg { enabled: false, ..on() };
    assert!(G::evaluate(&off, &finding, &changed, "", "", &product(), &not_product()).is_none());
    let no_file = G::finding_files(&json!({"cluster": "1"}));
    assert!(G::evaluate(&on(), &no_file, &changed, "", "", &product(), &not_product()).is_none());
    assert!(G::scope_for(&off, UnitKind::Bug, &item()).is_none());
}

#[test]
fn test_neighbourhood_is_in_scope() {
    let changed = strings(&[
        "src/core/Mixer.cpp",
        "src/core/Other.cpp",
        "include/Mixer.h",
        "tests/src/core/MixerTest.cpp",
        "src/core/CMakeLists.txt",
        "docs/qwen-fixes-2026-10/cluster-9.md",
        "include/Track.h",
    ]);
    let finding = G::finding_files(&item());
    assert!(G::out_of_scope(&changed, &finding, "", &product(), &not_product()).is_empty());
}

#[test]
fn test_wandering_patch_is_listed() {
    let changed = strings(&["src/core/Mixer.cpp", "src/gui/MixerView.cpp", "plugins/Wasm/Host.cpp", "tests/src/core/MixerTest.cpp"]);
    let finding = G::finding_files(&item());
    assert_eq!(
        G::out_of_scope(&changed, &finding, "", &product(), &not_product()),
        strings(&["src/gui/MixerView.cpp", "plugins/Wasm/Host.cpp"])
    );
}

#[test]
fn test_files_named_in_the_report_are_allowed() {
    let report = "Also changed `src/gui/MixerView.cpp` because the label caches the old value.";
    let finding = G::finding_files(&item());
    let changed = strings(&["src/gui/MixerView.cpp"]);
    assert!(G::out_of_scope(&changed, &finding, report, &product(), &not_product()).is_empty());
}

#[test]
fn test_large_patch() {
    let numstat = "150\t60\tsrc/core/Mixer.cpp\n300\t0\ttests/src/core/MixerTest.cpp\n-\t-\tdata/x.png\n";
    assert_eq!(G::product_lines(numstat, &product(), &not_product()), 210);
    let finding = G::finding_files(&item());
    let (level, detail) = G::evaluate(&on(), &finding, &strings(&["src/core/Mixer.cpp"]), numstat, "", &product(), &not_product())
        .expect("a verdict");
    assert_eq!(level, Level::Warn);
    assert!(detail.contains("210 product lines"), "{detail}");
}

#[test]
fn test_fail_mode() {
    let finding = G::finding_files(&item());
    let fail = ScopeGuardCfg { fail: true, ..on() };
    let (level, _) = G::evaluate(&fail, &finding, &strings(&["src/gui/MixerView.cpp"]), "", "", &product(), &not_product())
        .expect("a verdict");
    assert_eq!(level, Level::Fail);
}

fn git(wt: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(wt).output().expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_row_appears_in_the_pre_submit_check_only_when_enabled() {
    let dir = TempDir::new().unwrap();
    let wt = dir.path().join("wt");
    fs::create_dir_all(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "base"]);
    git(&wt, &["config", "user.email", "t@example.invalid"]);
    git(&wt, &["config", "user.name", "T"]);
    git(&wt, &["config", "commit.gpgsign", "false"]);
    fs::write(wt.join("README.md"), "x\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "init"]);
    git(&wt, &["switch", "-q", "-c", "fix"]);
    for f in ["src/core/Mixer.cpp", "src/gui/Wandering.cpp"] {
        fs::create_dir_all(wt.join(f).parent().unwrap()).unwrap();
        fs::write(wt.join(f), "int x;\n").unwrap();
    }
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "fix"]);

    let run_dir = dir.path().join("run");
    let product = product();
    let not_product = not_product();
    let test_globs = vec!["tests/**".to_string()];
    let finding = G::finding_files(&item());
    let off = ScopeGuardCfg { enabled: false, ..on() };
    let cfg = on();
    let input = |scope| SubmitInput {
        wt: &wt,
        base: "base",
        unit_id: "9",
        kind: UnitKind::Bug,
        report_dir: "docs/qwen-fixes-2026-10",
        test_globs: &test_globs,
        product_globs: &product,
        not_product_globs: &not_product,
        submit_rules: &[],
        external_command: "",
        run_dir: &run_dir,
        timeout: std::time::Duration::from_secs(30),
        scope,
    };

    let items = checks::submit_check(&input(G::scope_for(&off, UnitKind::Bug, &item())));
    assert!(items.iter().all(|i| i.label != LABEL), "no row when the guard is off");

    let items = checks::submit_check(&input(Some(ScopeInput { cfg: &cfg, finding: finding.clone() })));
    let row = items.iter().find(|i| i.label == LABEL).expect("scope row");
    assert_eq!(row.level, Level::Warn);
    assert!(row.detail.contains("src/gui/Wandering.cpp"), "{}", row.detail);
    assert!(checks::failures(&items).iter().all(|i| i.label != LABEL), "WARN must not block the submit");
}
