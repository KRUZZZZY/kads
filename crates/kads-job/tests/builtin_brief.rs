//! The briefs of the built-in engines (D-55): a `builtin:fix` or `builtin:review` role that declares
//! a prompt renders it; without one the placeholder template is used and the brief is unchanged.
//! No session runs and no model is called.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{UnitKind, Verdict};
use kads_core::records::Unit;
use kads_job::brief::{self, FixBrief, ReviewBrief};
use kads_job::review::{allowed, ReviewKind};
use kads_store::Store;
use tempfile::TempDir;

/// A config directory: repo.toml with a `[prompt_vars]` entry, and the given extra files.
fn config_dir(extra: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "repo.toml", REPO);
    write(dir.path(), "pipeline.toml", PIPELINE);
    write(dir.path(), "prompts/fix-test.md", FIX_PROMPT);
    write(dir.path(), "prompts/review-test.md", REVIEW_PROMPT);
    for (name, text) in extra {
        write(dir.path(), name, text);
    }
    dir
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

const REPO: &str = r#"
[repo]
name = "test"
path = "/nonexistent/test-repo"
base_branch = "main"
fix_base = "main"
worktree_root = "/nonexistent/worktrees"

[report]
dir = "reports"

[product]
description = "a test product"

[prompt_vars]
pipeline_root = "/srv/pipeline"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = "sh tests/t.sh"
timeout_s = 60
"#;

/// roles.toml with a `fix` and a `review` role on the built-in engines; `prompts` adds the
/// `prompt = ...` line to each.
fn roles(with_prompts: bool) -> String {
    let fix_prompt = if with_prompts { "prompt = \"prompts/fix-test.md\"\n" } else { "" };
    let review_prompt = if with_prompts { "prompt = \"prompts/review-test.md\"\n" } else { "" };
    format!(
        r#"
[[role]]
name = "fix"
kind = "work"
engine = "builtin:fix"
{fix_prompt}
[[role]]
name = "review"
kind = "review"
engine = "builtin:review"
evidence = true
{review_prompt}
"#
    )
}

/// One step per built-in role, so the pipeline names both (roles.toml and pipeline.toml load together).
const PIPELINE: &str = "\
[pipeline]
name = \"test\"
entry = [\"fix\"]

[[step]]
name = \"fix\"
role = \"fix\"
max_rounds = 3
next = { pass = \"review\", fail = \"complete\", escalate = \"complete\", hold = \"complete\" }

[[step]]
name = \"review\"
role = \"review\"
next = { accept = \"complete\", reject = \"complete\", rework = \"fix\", escalate = \"complete\" }
";

const FIX_PROMPT: &str = "BRANCH={{ brief.branch }} BASE={{ brief.base }} ID={{ brief.unit_id }} \
UNIT={{ unit.id }} ROUND={{ round }} WT={{ unit.data.worktree | default(\"-\") }} REPORT={{ vars.report_dir }} \
PIPE={{ vars.pipeline_root }} LOGS={{ unit.data.logs | default(\"-\") }}";

const REVIEW_PROMPT: &str = "KIND={{ brief.kind }} BRANCH={{ brief.branch }} VERDICTS={{ brief.verdicts }}";

/// roles.toml as `roles(true)`, with the fix role's Claude prompts (D-61) added.
fn roles_with_adapter_prompts() -> String {
    roles(true).replace(
        "prompt = \"prompts/fix-test.md\"\n",
        "prompt = \"prompts/fix-test.md\"\nprompt_by_adapter = { claude = [\"prompts/trailer-test.md\", \"prompts/note-test.md\"] }\n",
    )
}

const TRAILER_PROMPT: &str = "TRAILER {{ unit.data.model | default(\"-\") }} for {{ brief.unit_id }}";
const NOTE_PROMPT: &str = "NOTE {{ unit.data.branch | default(\"-\") }}";

fn fix_input<'a>(wt: &'a Path, logs: &'a Path, adapter: &'a str, model: &'a str) -> FixBrief<'a> {
    FixBrief { branch: "bugs/u1", base: "main", notes: "", worktree: wt, logs, adapter, model }
}

#[test]
fn a_claude_session_gets_its_adapter_prompts_after_the_role_prompt_and_others_do_not() {
    let dir = config_dir(&[
        ("roles.toml", &roles_with_adapter_prompts()),
        ("prompts/trailer-test.md", TRAILER_PROMPT),
        ("prompts/note-test.md", NOTE_PROMPT),
    ]);
    let cfg = load(dir.path());
    let store = Store::open_in_memory().unwrap();
    let wt = PathBuf::from("/wt/u1");
    let logs = PathBuf::from("/runs/u1.r2/logs");
    let role_only = "BRANCH=bugs/u1 BASE=main ID=u1 UNIT=u1 ROUND=2 WT=/wt/u1 REPORT=reports PIPE=/srv/pipeline LOGS=/runs/u1.r2/logs";

    let claude = brief::fix_brief_for(&cfg, &store, &unit(), &fix_input(&wt, &logs, "claude", "claude-opus-5-5"), 2).unwrap();
    assert_eq!(claude, format!("{role_only}\n\nTRAILER claude-opus-5-5 for u1\n\nNOTE bugs/u1"));

    for adapter in ["opencode", "fake", ""] {
        let other = brief::fix_brief_for(&cfg, &store, &unit(), &fix_input(&wt, &logs, adapter, "m"), 2).unwrap();
        assert_eq!(other, role_only, "adapter {adapter:?}");
    }
}

#[test]
fn the_run_record_lists_the_prompt_files_of_the_session_and_the_placeholder_without_one() {
    let dir = config_dir(&[
        ("roles.toml", &roles_with_adapter_prompts()),
        ("prompts/trailer-test.md", TRAILER_PROMPT),
        ("prompts/note-test.md", NOTE_PROMPT),
    ]);
    let cfg = load(dir.path());
    assert_eq!(
        brief::fix_template_record(&cfg, "u1", "claude"),
        "# Prompt files the brief was composed from (role `fix`)\n\n- prompts/fix-test.md\n- prompts/trailer-test.md\n- prompts/note-test.md\n"
    );
    assert_eq!(
        brief::fix_template_record(&cfg, "u1", "opencode"),
        "# Prompt files the brief was composed from (role `fix`)\n\n- prompts/fix-test.md\n"
    );

    let plain = config_dir(&[("roles.toml", &roles(false))]);
    let cfg = load(plain.path());
    assert_eq!(brief::fix_template_record(&cfg, "u1", "claude"), brief::fix_template(&cfg));
    assert_eq!(brief::fix_template(&cfg), brief::DEFAULT_FIX_TEMPLATE);
}

#[test]
fn a_prompt_by_adapter_file_that_is_missing_is_refused_at_load() {
    let dir = config_dir(&[("roles.toml", &roles_with_adapter_prompts()), ("prompts/trailer-test.md", TRAILER_PROMPT)]);
    let err = ConfigSet::load(dir.path()).expect_err("the missing note file is refused");
    assert!(format!("{err:?}").contains("prompts/note-test.md"), "{err:?}");
}

fn unit() -> Unit {
    let now = Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap();
    Unit::new("u1", UnitKind::Bug, "A bug", now)
}

fn load(dir: &Path) -> ConfigSet {
    ConfigSet::load(dir).unwrap_or_else(|e| panic!("config rejected: {e:#?}"))
}

#[test]
fn a_builtin_fix_role_with_a_prompt_renders_it_with_the_brief_values() {
    let dir = config_dir(&[("roles.toml", &roles(true))]);
    let cfg = load(dir.path());
    let store = Store::open_in_memory().unwrap();
    let wt = PathBuf::from("/wt/u1");
    let logs = PathBuf::from("/runs/u1.r2/logs");
    let input = FixBrief { branch: "bugs/u1", base: "main", notes: "", worktree: &wt, logs: &logs, adapter: "", model: "" };
    let text = brief::fix_brief_for(&cfg, &store, &unit(), &input, 2).unwrap();
    assert_eq!(
        text,
        "BRANCH=bugs/u1 BASE=main ID=u1 UNIT=u1 ROUND=2 WT=/wt/u1 REPORT=reports PIPE=/srv/pipeline LOGS=/runs/u1.r2/logs"
    );
}

#[test]
fn a_builtin_fix_role_without_a_prompt_gives_the_placeholder_brief_unchanged() {
    let dir = config_dir(&[("roles.toml", &roles(false))]);
    let cfg = load(dir.path());
    let store = Store::open_in_memory().unwrap();
    let wt = PathBuf::from("/wt/u1");
    let logs = PathBuf::from("/runs/u1.r1/logs");
    let input = FixBrief { branch: "bugs/u1", base: "main", notes: "", worktree: &wt, logs: &logs, adapter: "", model: "" };
    let built = brief::fix_brief_for(&cfg, &store, &unit(), &input, 1).unwrap();
    let old = brief::fix_brief(&cfg, &unit(), "bugs/u1", "main", "");
    assert_eq!(built, old);
    assert!(built.starts_with("# Fix session: u1\n"), "{built}");
    assert!(built.contains("Work only on branch `bugs/u1`"), "{built}");
}

#[test]
fn a_builtin_review_role_with_a_prompt_renders_it_and_appends_the_answer_format() {
    let dir = config_dir(&[("roles.toml", &roles(true))]);
    let cfg = load(dir.path());
    let store = Store::open_in_memory().unwrap();
    let wt = PathBuf::from("/wt/u1");
    let verdicts: Vec<Verdict> = allowed(ReviewKind::Fix, cfg.policy.review.small_fix.enabled);
    let input = review_input(&wt, &verdicts, &cfg);
    let text = brief::review_brief_for(&cfg, &store, &unit(), &input, 1).unwrap();
    assert!(text.starts_with("KIND=bug BRANCH=bugs/u1 VERDICTS="), "{text}");
    assert!(text.contains("## Required answer"), "{text}");
    assert!(text.contains("End your answer with one fenced JSON block"), "{text}");
}

#[test]
fn a_builtin_review_role_without_a_prompt_gives_the_placeholder_brief_unchanged() {
    let dir = config_dir(&[("roles.toml", &roles(false))]);
    let cfg = load(dir.path());
    let store = Store::open_in_memory().unwrap();
    let wt = PathBuf::from("/wt/u1");
    let verdicts: Vec<Verdict> = allowed(ReviewKind::Fix, cfg.policy.review.small_fix.enabled);
    let input = review_input(&wt, &verdicts, &cfg);
    let built = brief::review_brief_for(&cfg, &store, &unit(), &input, 1).unwrap();
    let old = brief::review_brief(&cfg, &unit(), &input);
    assert_eq!(built, old);
    assert!(built.starts_with("# Review: u1\n"), "{built}");
}

fn review_input<'a>(wt: &'a Path, verdicts: &'a [Verdict], cfg: &'a ConfigSet) -> ReviewBrief<'a> {
    ReviewBrief {
        kind: ReviewKind::Fix,
        branch: "bugs/u1",
        base: "main",
        head: "abc123",
        worktree: wt,
        diffstat: " src/a.cpp | 2 +-",
        verdicts,
        small_fix: &cfg.policy.review.small_fix,
        evidence_regex: &cfg.policy.review.evidence_regex,
        negctl: None,
        reviews: &[],
        unfounded: None,
    }
}
