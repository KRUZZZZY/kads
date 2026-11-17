use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use kads_core::config::repo::NegctlCfg;
use kads_core::model::UnitKind;
use kads_core::config::repo::SubmitRule;
use kads_core::config::ConfigSet;
use kads_job::checks::{added_by_file, failures, git, negctl, rule_hits, sh, submit_check, AddedLines, Level, Negctl, SubmitInput};
use tempfile::TempDir;

// ---------- fixtures ----------

fn run(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

fn read(dir: &Path, rel: &str) -> String {
    fs::read_to_string(dir.join(rel)).unwrap()
}

fn commit(dir: &Path, msg: &str) -> String {
    run(dir, &["add", "-A"]);
    run(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"]).unwrap().trim().to_string()
}

fn init() -> TempDir {
    let t = TempDir::new().unwrap();
    run(t.path(), &["init", "-q"]);
    t
}

fn porcelain(dir: &Path) -> String {
    git(dir, &["status", "--porcelain"]).unwrap()
}

fn cfg(test_command: &str, build_command: &str, timeout_s: u64) -> NegctlCfg {
    NegctlCfg {
        product_globs: vec!["src/**".into()],
        not_product_globs: vec!["tests/**".into()],
        test_globs: vec!["tests/**".into()],
        build_command: build_command.into(),
        test_command: test_command.into(),
        timeout_s,
        submit_rules: Vec::new(),
    }
}

/// Base: src/lib.txt = "bug". Branch: src/lib.txt = "fixed" and tests/check_lib.sh, which
/// greps for "fixed" and exits 1 otherwise.
fn fixed_repo() -> (TempDir, String) {
    let repo = init();
    let d = repo.path();
    write(d, "src/lib.txt", "bug\n");
    let base = commit(d, "base");
    write(d, "src/lib.txt", "fixed\n");
    write(d, "tests/check_lib.sh", "grep -q fixed src/lib.txt\n");
    commit(d, "fix");
    (repo, base)
}

fn logs() -> TempDir {
    TempDir::new().unwrap()
}

// ---------- shell helper ----------

#[test]
fn sh_reports_rc_and_appends_output() {
    let t = TempDir::new().unwrap();
    let log = t.path().join("out.log");
    let c = sh("echo hi; echo err >&2; exit 3", t.path(), Duration::from_secs(10), &log);
    assert_eq!(c.rc, 3);
    assert!(!c.timed_out);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("hi") && text.contains("err"), "{text}");
}

// ---------- negative control ----------

// 1
#[test]
fn proven_when_tests_fail_without_the_change_and_pass_with_it() {
    let (repo, base) = fixed_repo();
    let logs = logs();
    let r = negctl(repo.path(), &base, &cfg("sh tests/check_lib.sh", "", 30), logs.path());
    assert!(matches!(r.verdict, Negctl::Proven { .. }), "{:?}", r.verdict);
    assert_eq!(r.product_files, vec!["src/lib.txt".to_string()]);
    assert_eq!(r.test_files, vec!["tests/check_lib.sh".to_string()]);
    assert_eq!(r.reverted_test_rc, Some(1));
    assert_eq!(r.restored_test_rc, Some(0));
    assert!(r.tree_clean);
    assert_eq!(read(repo.path(), "src/lib.txt"), "fixed\n");
    assert_eq!(porcelain(repo.path()), "");
    assert!(logs.path().join("negctl/result.json").exists());
    assert!(logs.path().join("negctl/product.patch").exists());
}

// 2
#[test]
fn not_proven_when_tests_pass_without_the_change() {
    let (repo, base) = fixed_repo();
    write(repo.path(), "tests/check_lib.sh", "exit 0\n");
    commit(repo.path(), "weak test");
    let logs = logs();
    let r = negctl(repo.path(), &base, &cfg("sh tests/check_lib.sh", "", 30), logs.path());
    assert!(matches!(r.verdict, Negctl::NotProven { .. }), "{:?}", r.verdict);
    assert_eq!(r.reverted_test_rc, Some(0));
    assert_eq!(read(repo.path(), "src/lib.txt"), "fixed\n");
    assert_eq!(porcelain(repo.path()), "");
}

// 3
#[test]
fn build_failure_without_the_change_is_not_red() {
    let (repo, base) = fixed_repo();
    let logs = logs();
    let r = negctl(
        repo.path(),
        &base,
        &cfg("sh tests/check_lib.sh", "grep -q fixed src/lib.txt", 30),
        logs.path(),
    );
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("D-06"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
    assert_eq!(r.reverted_build_rc, Some(1));
    assert_eq!(r.reverted_test_rc, None, "tests must not run after a failed build");
    assert_eq!(r.restored_build_rc, Some(0));
    assert_eq!(r.restored_test_rc, Some(0));
    assert_eq!(read(repo.path(), "src/lib.txt"), "fixed\n");
    assert!(r.tree_clean);
    assert_eq!(porcelain(repo.path()), "");
}

// 4
#[test]
fn not_judged_without_product_change() {
    let repo = init();
    let d = repo.path();
    write(d, "src/lib.txt", "bug\n");
    let base = commit(d, "base");
    write(d, "tests/check_lib.sh", "exit 0\n");
    commit(d, "test only");
    let r = negctl(d, &base, &cfg("sh tests/check_lib.sh", "", 30), logs().path());
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("no product change"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
    assert_eq!(r.reverted_test_rc, None);
}

#[test]
fn not_judged_without_test_change() {
    let repo = init();
    let d = repo.path();
    write(d, "src/lib.txt", "bug\n");
    let base = commit(d, "base");
    write(d, "src/lib.txt", "fixed\n");
    commit(d, "product only");
    let r = negctl(d, &base, &cfg("sh tests/check_lib.sh", "", 30), logs().path());
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("no changed test"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
    assert_eq!(read(d, "src/lib.txt"), "fixed\n");
    assert_eq!(porcelain(d), "");
}

#[test]
fn not_judged_when_tree_is_dirty() {
    let (repo, base) = fixed_repo();
    write(repo.path(), "scratch.txt", "left over\n");
    let r = negctl(repo.path(), &base, &cfg("sh tests/check_lib.sh", "", 30), logs().path());
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("dirty"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
    assert_eq!(r.reverted_test_rc, None);
    assert_eq!(read(repo.path(), "src/lib.txt"), "fixed\n");
}

#[test]
fn not_judged_without_test_command() {
    let (repo, base) = fixed_repo();
    let r = negctl(repo.path(), &base, &cfg("  ", "", 30), logs().path());
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("test_command"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
}

// 5
#[test]
fn not_judged_when_tests_also_fail_with_the_change_restored() {
    let (repo, base) = fixed_repo();
    // Passes on "bug" and fails on "fixed": the restored run is red.
    write(repo.path(), "tests/check_lib.sh", "! grep -q fixed src/lib.txt\n");
    commit(repo.path(), "inverted test");
    let r = negctl(repo.path(), &base, &cfg("sh tests/check_lib.sh", "", 30), logs().path());
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("also fail"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
    assert_eq!(r.reverted_test_rc, Some(0));
    assert_eq!(r.restored_test_rc, Some(1));
    assert_eq!(read(repo.path(), "src/lib.txt"), "fixed\n");
    assert_eq!(porcelain(repo.path()), "");
}

// 6
#[test]
fn timeout_is_not_red() {
    let (repo, base) = fixed_repo();
    let r = negctl(repo.path(), &base, &cfg("sleep 5", "", 1), logs().path());
    match &r.verdict {
        Negctl::NotJudged { reason } => assert!(reason.contains("timed out"), "{reason}"),
        other => panic!("expected NotJudged, got {other:?}"),
    }
    assert_eq!(r.reverted_test_rc, Some(124));
    assert_eq!(read(repo.path(), "src/lib.txt"), "fixed\n");
    assert_eq!(porcelain(repo.path()), "");
}

// 7
#[test]
fn product_file_added_by_branch_is_removed_during_red_and_restored_after() {
    let repo = init();
    let d = repo.path();
    write(d, "src/lib.txt", "bug\n");
    let base = commit(d, "base");
    write(d, "src/new.txt", "fixed\n");
    write(
        d,
        "tests/check_lib.sh",
        "if [ -e src/new.txt ]; then echo PRESENT; grep -q fixed src/new.txt; else echo ABSENT; exit 1; fi\n",
    );
    commit(d, "add product file and test");

    let logs = logs();
    let r = negctl(d, &base, &cfg("sh tests/check_lib.sh", "", 30), logs.path());
    assert!(matches!(r.verdict, Negctl::Proven { .. }), "{:?}", r.verdict);
    assert_eq!(r.product_files, vec!["src/new.txt".to_string()]);
    assert_eq!(r.reverted_test_rc, Some(1));
    assert_eq!(r.restored_test_rc, Some(0));
    let red = fs::read_to_string(logs.path().join("negctl/test-reverted.log")).unwrap();
    assert!(red.contains("ABSENT"), "{red}");
    let green = fs::read_to_string(logs.path().join("negctl/test-restored.log")).unwrap();
    assert!(green.contains("PRESENT"), "{green}");
    assert_eq!(read(d, "src/new.txt"), "fixed\n");
    assert!(r.tree_clean);
    assert_eq!(porcelain(d), "");
}

// ---------- submit check ----------

/// Base: src/lib.txt = "bug". Branch: optionally changes the product, adds a report and a
/// test, then commits.
fn branch(report: Option<&str>, product_change: bool, test: Option<&str>) -> (TempDir, String) {
    let repo = init();
    let d = repo.path();
    write(d, "src/lib.txt", "bug\n");
    let base = commit(d, "base");
    if product_change {
        write(d, "src/lib.txt", "fixed\n");
    }
    if let Some(text) = report {
        write(d, "docs/kads-reports/cluster-U1.md", text);
    }
    if let Some(text) = test {
        write(d, "tests/check_lib.sh", text);
    }
    commit(d, "unit U1");
    (repo, base)
}

const GOOD_REPORT: &str = "# cluster U1\n\nVerdict: FIXED\n\n## Self-check\nran the test\n";
const GOOD_TEST: &str = "grep -q fixed src/lib.txt\n";

fn submit<'a>(
    wt: &'a Path,
    base: &'a str,
    kind: UnitKind,
    test_globs: &'a [String],
    product_globs: &'a [String],
    external: &'a str,
    run_dir: &'a Path,
) -> SubmitInput<'a> {
    SubmitInput {
        wt,
        base,
        unit_id: "U1",
        kind,
        report_dir: "docs/kads-reports",
        test_globs,
        product_globs,
        not_product_globs: &[],
        submit_rules: &[],
        external_command: external,
        run_dir,
        timeout: Duration::from_secs(30),
        scope: None,
    }
}

fn globs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn fails_with_label(items: &[kads_job::checks::CheckItem], label: &str) -> bool {
    failures(items).iter().any(|i| i.label == label)
}

// 8
#[test]
fn submit_fails_on_missing_report() {
    let (repo, base) = branch(None, true, Some(GOOD_TEST));
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Bug, &tg, &pg, "", run.path()));
    assert!(fails_with_label(&items, "report"), "{items:?}");
}

#[test]
fn submit_fails_without_self_check() {
    let (repo, base) = branch(Some("# U1\n\nVerdict: FIXED\n"), true, Some(GOOD_TEST));
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Bug, &tg, &pg, "", run.path()));
    assert!(fails_with_label(&items, "self-check"), "{items:?}");
}

#[test]
fn submit_fails_without_a_test() {
    let (repo, base) = branch(Some(GOOD_REPORT), true, None);
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Bug, &tg, &pg, "", run.path()));
    assert!(fails_with_label(&items, "tests"), "{items:?}");
}

#[test]
fn claim_closure_needs_no_test() {
    let report = "# U1\n\nVerdict: ALREADY-FIXED\n\n## Self-check\nchecked the code\n";
    let (repo, base) = branch(Some(report), false, None);
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Claim, &tg, &pg, "", run.path()));
    let tests = items.iter().find(|i| i.label == "tests").expect("tests item");
    assert_eq!(tests.level, Level::Pass);
    assert!(tests.detail.contains("F-131"), "{}", tests.detail);
    assert!(failures(&items).is_empty(), "{items:?}");
}

#[test]
fn claim_closure_with_a_product_change_still_needs_a_test() {
    let report = "# U1\n\nVerdict: ALREADY-FIXED\n\n## Self-check\nok\n";
    let (repo, base) = branch(Some(report), true, None);
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Claim, &tg, &pg, "", run.path()));
    assert!(fails_with_label(&items, "tests"), "{items:?}");
}

#[test]
fn submit_fails_when_external_command_fails() {
    let (repo, base) = branch(Some(GOOD_REPORT), true, Some(GOOD_TEST));
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(
        repo.path(),
        &base,
        UnitKind::Bug,
        &tg,
        &pg,
        "echo oops; exit 3",
        run.path(),
    ));
    let f = failures(&items);
    let ext = f.iter().find(|i| i.label == "external check").expect("external failure");
    assert!(ext.detail.contains("oops"), "{}", ext.detail);
}

#[test]
fn submit_passes_when_everything_is_in_order() {
    let (repo, base) = branch(Some(GOOD_REPORT), true, Some(GOOD_TEST));
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Bug, &tg, &pg, "true", run.path()));
    assert!(failures(&items).is_empty(), "{items:?}");
}

#[test]
fn feature_verdict_must_be_implemented_or_blocked() {
    let (repo, base) = branch(Some(GOOD_REPORT), true, Some(GOOD_TEST));
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(repo.path(), &base, UnitKind::Feature, &tg, &pg, "", run.path()));
    assert!(fails_with_label(&items, "verdict"), "{items:?}");
}

#[test]
fn submit_fails_with_no_commits() {
    let repo = init();
    let d = repo.path();
    write(d, "src/lib.txt", "bug\n");
    let base = commit(d, "base");
    let (tg, pg) = (globs(&["tests/**"]), globs(&["src/**"]));
    let run = logs();
    let items = submit_check(&submit(d, &base, UnitKind::Bug, &tg, &pg, "", run.path()));
    assert!(fails_with_label(&items, "commits"), "{items:?}");
}

// ---------- submit pattern rules (PY qwen/test_submit_check.py) ----------
// The rules are the Zene instance's [[negctl.submit_rule]] entries, so these tests also prove the
// instance carries them.

const DIFF: &str = "diff --git a/src/core/Foo.cpp b/src/core/Foo.cpp
+++ b/src/core/Foo.cpp
@@ -10,0 +11,4 @@ void Foo::processImpl(SampleFrame* buf)
+\tQMutexLocker l(&m_lock);
+\t// new thing here
+\tm_model.setValue(1); emit changed();
@@ -50,0 +60,2 @@ void Foo::setLabel(const QString& s)
+\tm_label = QString(s);
+++ b/src/gui/Bar.cpp
@@ -1,0 +2,1 @@ void Bar::open(const QString& p)
+\tif (p.startsWith('/')) return true;
";

fn zene_rule(name: &str) -> SubmitRule {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
    let cfg = ConfigSet::load(&dir).expect("the zene instance loads");
    cfg.repo
        .negctl
        .submit_rules
        .into_iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("zene instance has no submit rule {name}"))
}

/// True when the rule flags one added line of `file` under hunk context `ctx`.
fn flags(name: &str, file: &str, ctx: &str, line: &str) -> bool {
    let mut added = AddedLines::new();
    added.insert(file.to_string(), vec![(ctx.to_string(), line.to_string())]);
    !rule_hits(&zene_rule(name), &added).expect("pattern compiles").is_empty()
}

#[test]
fn test_hunk_context_and_added_lines() {
    let d = added_by_file(DIFF);
    let mut keys: Vec<&str> = d.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, vec!["src/core/Foo.cpp", "src/gui/Bar.cpp"]);
    assert!(d["src/core/Foo.cpp"]
        .iter()
        .take(3)
        .all(|(c, _)| c.starts_with("void Foo::processImpl")));
}

#[test]
fn test_realtime_flags_only_audio_context() {
    let hits = rule_hits(&zene_rule("realtime-audio-path"), &added_by_file(DIFF)).expect("pattern compiles");
    // The mutex and the emit; setLabel is not audio-path, and the comment line is skipped.
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert!(hits.iter().all(|h| h.starts_with("src/core/Foo.cpp")));
}

#[test]
fn test_posix_absolute() {
    let rule = "posix-absolute-path";
    assert!(flags(rule, "src/gui/Bar.cpp", "", "if (p.startsWith('/')) return"));
    assert!(flags(rule, "src/gui/Bar.cpp", "", "p.startsWith(QLatin1Char('/'))"));
    assert!(!flags(rule, "src/gui/Bar.cpp", "", "QFileInfo(p).isAbsolute()"));
}

#[test]
fn test_gui_drive() {
    let rule = "gui-drive";
    assert!(flags(rule, "tests/src/gui/T.cpp", "", "QTest::mouseClick(btn, Qt::LeftButton);"));
    assert!(flags(rule, "tests/src/gui/T.cpp", "", "action->trigger();"));
    assert!(!flags(rule, "tests/src/gui/T.cpp", "", "dialog.runAction(\"marker.set\");"));
}
