use kads_core::config::policy::{ReviewCfg, SmallFix};
use kads_core::model::{BlockCategory, Verdict};
use kads_job::review::{
    allowed, decide, founded, is_test_source, parse_answer, verify_small_fix, weakening, BlockingEntry, FileChange,
    ReviewAnswer, ReviewAttempts, ReviewDecision, ReviewInput, ReviewKind,
};
use regex::Regex;
use serde_json::{json, Value};

fn evidence() -> Regex {
    Regex::new(&ReviewCfg::default().evidence_regex).unwrap()
}

fn answer(verdict: &str, blocking: Value) -> ReviewAnswer {
    let body = json!({
        "verdict": verdict,
        "summary": "summary text",
        "blocking": blocking,
        "rework_instructions": "fix it",
    });
    parse_answer(&format!("```json\n{body}\n```")).expect("answer parses")
}

fn entry(category: &str, what: &str, evidence: &str) -> Value {
    json!({"category": category, "what": what, "evidence": evidence})
}

fn input<'a>(kind: ReviewKind, a: Option<&'a ReviewAnswer>, ev: &'a Regex) -> ReviewInput<'a> {
    ReviewInput {
        kind,
        answer: a,
        rc: 0,
        limited: false,
        moved_head: false,
        dirty: false,
        attempts: ReviewAttempts::default(),
        round: 1,
        max_rounds: 2,
        accept_fixed_enabled: true,
        two_stage_features: true,
        small_fix_verified: None,
        evidence: ev,
    }
}

// ---- parse_answer ----

#[test]
fn parse_takes_last_json_block() {
    let text = "```json\n{\"verdict\":\"REWORK\"}\n```\nnotes\n```json\n{\"verdict\":\"ACCEPT\"}\n```";
    let a = parse_answer(text).unwrap();
    assert_eq!(a.verdict, Verdict::Accept);
}

#[test]
fn parse_trailing_malformed_block_is_none_with_no_fallback() {
    let text = "```json\n{\"verdict\":\"REWORK\",\"blocking\":[]}\n```\n\
                ```json\n{\"verdict\": ACCEPT, }\n```";
    assert!(parse_answer(text).is_none());
}

#[test]
fn parse_lower_case_verdict() {
    let a = parse_answer("```json\n{\"verdict\":\"accept-note\"}\n```").unwrap();
    assert_eq!(a.verdict, Verdict::AcceptNote);
    let b = parse_answer("```json\n{\"verdict\":\"accept_fixed\"}\n```").unwrap();
    assert_eq!(b.verdict, Verdict::AcceptFixed);
}

#[test]
fn parse_rejects_qa_error_blank_and_unknown() {
    assert!(parse_answer("```json\n{\"verdict\":\"QA-ERROR\"}\n```").is_none());
    assert!(parse_answer("```json\n{\"verdict\":\"\"}\n```").is_none());
    assert!(parse_answer("```json\n{\"verdict\":\"ACCEPT-SOMETIMES\"}\n```").is_none());
    assert!(parse_answer("no fenced block at all, verdict: ACCEPT").is_none());
}

// ---- allowed ----

#[test]
fn allowed_verdicts_per_kind() {
    assert_eq!(
        allowed(ReviewKind::Fix, true),
        vec![Verdict::Accept, Verdict::AcceptNote, Verdict::AcceptFixed, Verdict::Rework, Verdict::Reject]
    );
    assert_eq!(
        allowed(ReviewKind::Claim, false),
        vec![Verdict::Confirm, Verdict::Dispute]
    );
    assert!(!allowed(ReviewKind::Fix, true).contains(&Verdict::Confirm));
}

// ---- decide: usage limit and unusable answers ----

#[test]
fn limited_review_is_cancelled() {
    let ev = evidence();
    let a = answer("ACCEPT", json!([]));
    let mut inp = input(ReviewKind::Fix, Some(&a), &ev);
    inp.limited = true;
    let (d, rec) = decide(&inp);
    assert_eq!(d, ReviewDecision::Cancelled);
    assert!(rec.is_none());
}

#[test]
fn first_unusable_retries_second_escalates_qa_error() {
    let ev = evidence();
    let (first, _) = decide(&input(ReviewKind::Fix, None, &ev));
    match first {
        ReviewDecision::Retry { attempts, reask_with_own_answer, .. } => {
            assert_eq!(attempts.failures, 1);
            assert!(!reask_with_own_answer);
        }
        other => panic!("expected Retry, got {other:?}"),
    }

    let mut inp = input(ReviewKind::Fix, None, &ev);
    inp.attempts = ReviewAttempts { failures: 1, unfounded_seen: false };
    let (second, rec) = decide(&inp);
    assert!(rec.is_none());
    match second {
        ReviewDecision::Escalate { verdict, .. } => assert_eq!(verdict, Verdict::QaError),
        other => panic!("expected Escalate, got {other:?}"),
    }
}

#[test]
fn confirm_on_fix_review_is_unusable() {
    let ev = evidence();
    let a = answer("CONFIRM", json!([]));
    let (d, _) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    assert!(matches!(d, ReviewDecision::Retry { .. }), "got {d:?}");
}

#[test]
fn nonzero_rc_with_accept_is_unusable() {
    let ev = evidence();
    let a = answer("ACCEPT", json!([]));
    let mut inp = input(ReviewKind::Fix, Some(&a), &ev);
    inp.rc = 1;
    let (d, _) = decide(&inp);
    assert!(matches!(d, ReviewDecision::Retry { .. }), "got {d:?}");
}

// ---- decide: rejections need evidence ----

#[test]
fn rework_with_might_evidence_is_asked_again_then_accepted_as_note() {
    let ev = evidence();
    let a = answer("REWORK", json!([entry("not-fixed", "the lock may be missing", "it might fail")]));

    let (first, rec) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    assert!(rec.is_none());
    match first {
        ReviewDecision::Retry { attempts, reask_with_own_answer, .. } => {
            assert!(attempts.unfounded_seen);
            assert!(reask_with_own_answer);
        }
        other => panic!("expected Retry, got {other:?}"),
    }

    let mut inp = input(ReviewKind::Fix, Some(&a), &ev);
    inp.attempts = ReviewAttempts { failures: 0, unfounded_seen: true };
    let (second, rec) = decide(&inp);
    match second {
        ReviewDecision::Accept { verdict, unfounded_rejection, notes, .. } => {
            assert_eq!(verdict, Verdict::AcceptNote);
            assert!(unfounded_rejection);
            assert!(notes.iter().any(|n| n.contains("summary text")));
        }
        other => panic!("expected Accept, got {other:?}"),
    }
    let rec = rec.expect("rejection record");
    assert!(rec.unfounded);
    assert!(rec.blocking.is_empty());
    assert_eq!(rec.dropped.len(), 1);
}

#[test]
fn rework_with_founded_evidence_reworks_then_escalates_at_max_rounds() {
    let ev = evidence();
    let a = answer("REWORK", json!([entry("regression", "the test now fails", "src/a.cpp:12")]));

    let (d, rec) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    match d {
        ReviewDecision::Rework { verdict, blocking, instructions, .. } => {
            assert_eq!(verdict, Verdict::Rework);
            assert_eq!(blocking.len(), 1);
            assert_eq!(blocking[0].0, BlockCategory::Regression);
            assert_eq!(instructions, "fix it");
        }
        other => panic!("expected Rework, got {other:?}"),
    }
    let rec = rec.unwrap();
    assert!(!rec.unfounded);

    let mut inp = input(ReviewKind::Fix, Some(&a), &ev);
    inp.round = 2;
    let (d2, _) = decide(&inp);
    match d2 {
        ReviewDecision::Escalate { reason, blocking, .. } => {
            assert!(reason.contains("rounds exhausted (2/2)"), "{reason}");
            assert_eq!(blocking.len(), 1);
        }
        other => panic!("expected Escalate, got {other:?}"),
    }
}

#[test]
fn reject_with_evidence_escalates() {
    let ev = evidence();
    let a = answer("REJECT", json!([entry("wrong-approach", "the design is wrong", "src/a.cpp:3")]));
    let (d, rec) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    assert!(matches!(d, ReviewDecision::Escalate { verdict: Verdict::Reject, .. }), "got {d:?}");
    assert!(!rec.expect("rejection record").unfounded);
}

#[test]
fn accept_listing_founded_entry_becomes_rework() {
    let ev = evidence();
    let a = answer("ACCEPT", json!([entry("regression", "breaks the save path", "src/a.cpp:12")]));
    let (d, rec) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    assert!(matches!(d, ReviewDecision::Rework { verdict: Verdict::Rework, .. }), "got {d:?}");
    assert!(rec.is_some());
}

#[test]
fn accept_with_unfounded_entry_is_only_a_note() {
    let ev = evidence();
    let a = answer("ACCEPT", json!([entry("regression", "maybe slow", "might be slow")]));
    let (d, rec) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    match d {
        ReviewDecision::Accept { verdict, notes, unfounded_rejection, .. } => {
            assert_eq!(verdict, Verdict::Accept);
            assert!(!unfounded_rejection);
            assert!(notes.iter().any(|n| n.contains("maybe slow")));
        }
        other => panic!("expected Accept, got {other:?}"),
    }
    assert!(rec.is_none());
}

// ---- decide: fixes and claims ----

#[test]
fn accept_fixed_verified_is_small_fix_accept() {
    let ev = evidence();
    let a = answer("ACCEPT-FIXED", json!([]));
    let mut inp = input(ReviewKind::Fix, Some(&a), &ev);
    inp.small_fix_verified = Some(Ok(()));
    let (d, _) = decide(&inp);
    match d {
        ReviewDecision::Accept { verdict, small_fix, .. } => {
            assert_eq!(verdict, Verdict::AcceptFixed);
            assert!(small_fix);
        }
        other => panic!("expected Accept, got {other:?}"),
    }
}

#[test]
fn accept_fixed_not_verified_with_evidence_is_rework() {
    let ev = evidence();
    let a = answer("ACCEPT-FIXED", json!([entry("not-fixed", "still crashes", "exit code 1")]));
    let (d, _) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    match d {
        ReviewDecision::Rework { verdict, notes, .. } => {
            assert_eq!(verdict, Verdict::Rework);
            assert!(notes.iter().any(|n| n == "reviewer fix dropped: not verified"), "{notes:?}");
        }
        other => panic!("expected Rework, got {other:?}"),
    }
}

#[test]
fn accept_fixed_not_verified_without_evidence_is_rework_not_retry() {
    // The dropped commit is the evidence: no blocking entry is needed and the unfounded
    // Retry/ACCEPT-NOTE path must not apply.
    let ev = evidence();
    let mut a = answer("ACCEPT-FIXED", json!([]));
    a.fix_summary = Some("changed the parser".to_string());
    let (d, rec) = decide(&input(ReviewKind::Fix, Some(&a), &ev));
    match d {
        ReviewDecision::Rework { verdict, notes, .. } => {
            assert_eq!(verdict, Verdict::Rework);
            assert!(notes.iter().any(|n| n == "reviewer fix dropped: not verified"), "{notes:?}");
            assert!(notes.iter().any(|n| n == "fix summary: changed the parser"), "{notes:?}");
        }
        other => panic!("expected Rework, got {other:?}"),
    }
    assert!(!rec.expect("dropped fix is a recorded rejection").unfounded);
}

#[test]
fn accept_fixed_dropped_at_last_round_escalates() {
    let ev = evidence();
    let a = answer("ACCEPT-FIXED", json!([]));
    let mut inp = input(ReviewKind::Fix, Some(&a), &ev);
    inp.round = 2;
    inp.max_rounds = 2;
    inp.small_fix_verified = Some(Err("product lines exceed the limit".to_string()));
    let (d, _) = decide(&inp);
    match d {
        ReviewDecision::Escalate { verdict, reason, .. } => {
            assert_eq!(verdict, Verdict::Rework);
            assert!(reason.contains("product lines exceed the limit"), "{reason}");
        }
        other => panic!("expected Escalate, got {other:?}"),
    }
}

#[test]
fn accept_fixed_dropped_on_a_claim_is_a_dispute() {
    let ev = evidence();
    let a = answer("ACCEPT-FIXED", json!([]));
    let mut inp = input(ReviewKind::Claim, Some(&a), &ev);
    inp.small_fix_verified = Some(Err("weakening found".to_string()));
    let (d, _) = decide(&inp);
    match d {
        ReviewDecision::Rework { verdict, notes, .. } => {
            assert_eq!(verdict, Verdict::Dispute);
            assert!(notes.iter().any(|n| n == "reviewer fix dropped: weakening found"), "{notes:?}");
        }
        other => panic!("expected Rework, got {other:?}"),
    }
}

#[test]
fn claim_dispute_with_evidence_takes_rework_path() {
    let ev = evidence();
    let a = answer("DISPUTE", json!([entry("bug-exists", "the bug is real", "src/b.rs:3")]));
    let (d, rec) = decide(&input(ReviewKind::Claim, Some(&a), &ev));
    match d {
        ReviewDecision::Rework { verdict, blocking, .. } => {
            assert_eq!(verdict, Verdict::Dispute);
            assert_eq!(blocking[0].0, BlockCategory::BugExists);
        }
        other => panic!("expected Rework, got {other:?}"),
    }
    assert!(!rec.expect("rejection record").unfounded);
}

#[test]
fn feature_code_accept_advances_to_feature_stage() {
    let ev = evidence();
    let a = answer("ACCEPT", json!([]));
    let (d, _) = decide(&input(ReviewKind::FeatureCode, Some(&a), &ev));
    assert_eq!(d, ReviewDecision::AdvanceToFeatureStage { verdict: Verdict::Accept });
}

#[test]
fn feature_code_accept_is_final_without_two_stage() {
    let ev = evidence();
    let a = answer("ACCEPT", json!([]));
    let mut inp = input(ReviewKind::FeatureCode, Some(&a), &ev);
    inp.two_stage_features = false;
    let (d, _) = decide(&inp);
    assert!(matches!(d, ReviewDecision::Accept { verdict: Verdict::Accept, .. }), "{d:?}");
}

// ---- founded and evidence rule ----

#[test]
fn founded_names_the_failed_rule() {
    let ev = evidence();
    let entries = vec![
        BlockingEntry { category: "not-fixed".into(), what: "x".into(), evidence: "src/a.rs:1".into() },
        BlockingEntry { category: "made-up".into(), what: "x".into(), evidence: "src/a.rs:1".into() },
        BlockingEntry { category: "not-fixed".into(), what: "  ".into(), evidence: "src/a.rs:1".into() },
        BlockingEntry { category: "not-fixed".into(), what: "x".into(), evidence: "vague".into() },
    ];
    let f = founded(&entries, &ev);
    assert_eq!(f.valid.len(), 1);
    assert_eq!(f.invalid.len(), 3);
    assert!(f.invalid[0].1.contains("closed list"));
    assert!(f.invalid[1].1.contains("empty"));
    assert!(f.invalid[2].1.contains("evidence"));
}

#[test]
fn default_evidence_regex_matches_expected_forms() {
    let ev = evidence();
    assert!(ev.is_match("exit code 1"));
    assert!(ev.is_match("ctest 3"));
    assert!(ev.is_match("src/a.cpp:12"));
    assert!(!ev.is_match("it might fail"));
}

// ---- weakening ----

#[test]
fn weakening_flags_removed_assertion_and_added_skip() {
    let diff = "--- a/tests/assert.cpp\n+++ b/tests/assert.cpp\n@@ -1,2 +1,2 @@\n\
                -    ASSERT_EQ(a, b);\n\
                +    GTEST_SKIP();\n\
                 unchanged ASSERT_TRUE(x);\n";
    let found = weakening(diff, &globs());
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with("removed assertion:"));
    assert!(found[0].contains("ASSERT_EQ"));
    assert!(found[1].starts_with("added skip:"));
}

fn globs() -> Vec<String> {
    vec!["tests/**".to_string()]
}

/// D-149, live 2026-11-24 (unit new-p15-193): the reviewer edited a Markdown report, removing
/// prose lines with the word "asserted"; the check reported "removed assertion" and dropped the fix.
#[test]
fn removed_prose_lines_in_a_markdown_report_are_not_weakening() {
    let diff = "diff --git a/docs/qwen-fixes-2026-10/cluster-new-p15-193.md b/docs/qwen-fixes-2026-10/cluster-new-p15-193.md\n\
                index 1111111..2222222 100644\n\
                --- a/docs/qwen-fixes-2026-10/cluster-new-p15-193.md\n\
                +++ b/docs/qwen-fixes-2026-10/cluster-new-p15-193.md\n\
                @@ -3,4 +3,2 @@\n\
                -The reviewer asserted that the clip gain is clamped.\n\
                -- asserted: no allocation on the audio path\n\
                +The clip gain is clamped.\n\
                 unchanged\n";
    assert!(weakening(diff, &globs()).is_empty(), "{:?}", weakening(diff, &globs()));
    // Prose under tests/ is still prose.
    let notes = diff.replace("docs/qwen-fixes-2026-10/", "tests/notes/");
    assert!(weakening(&notes, &globs()).is_empty(), "{:?}", weakening(&notes, &globs()));
}

#[test]
fn a_real_test_assertion_removed_beside_a_markdown_edit_is_still_flagged() {
    let diff = "diff --git a/docs/report.md b/docs/report.md\n\
                --- a/docs/report.md\n\
                +++ b/docs/report.md\n\
                @@ -1,1 +1,0 @@\n\
                -We asserted ASSERT_EQ is fine.\n\
                diff --git a/tests/src/core/ClipTest.cpp b/tests/src/core/ClipTest.cpp\n\
                --- a/tests/src/core/ClipTest.cpp\n\
                +++ b/tests/src/core/ClipTest.cpp\n\
                @@ -10,3 +10,2 @@\n\
                -    QCOMPARE(clip.gain(), 1.0f);\n\
                     clip.reset();\n\
                diff --git a/plugins/x/test_render.py b/plugins/x/test_render.py\n\
                --- a/plugins/x/test_render.py\n\
                +++ b/plugins/x/test_render.py\n\
                @@ -1,2 +1,2 @@\n\
                -    assert out == ref\n\
                +    pytest.skip(\"flaky\")\n\
                diff --git a/src/core/Clip.cpp b/src/core/Clip.cpp\n\
                --- a/src/core/Clip.cpp\n\
                +++ b/src/core/Clip.cpp\n\
                @@ -1,1 +1,1 @@\n\
                -    assert(gain >= 0);\n";
    let found = weakening(diff, &globs());
    assert_eq!(
        found,
        vec![
            "removed assertion: QCOMPARE(clip.gain(), 1.0f);".to_string(),
            "removed assertion: assert out == ref".to_string(),
            "added skip: pytest.skip(\"flaky\")".to_string(),
        ],
        "only test sources: not the report, not product code"
    );
}

#[test]
fn a_deleted_test_file_is_still_read() {
    let diff = "diff --git a/tests/a_test.cpp b/tests/a_test.cpp\n\
                deleted file mode 100644\n\
                --- a/tests/a_test.cpp\n\
                +++ /dev/null\n\
                @@ -1,1 +0,0 @@\n\
                -    EXPECT_TRUE(ok);\n";
    assert_eq!(weakening(diff, &globs()), vec!["removed assertion: EXPECT_TRUE(ok);".to_string()]);
}

#[test]
fn test_sources_are_test_globs_and_test_file_names_never_prose() {
    let g = globs();
    for p in [
        "tests/src/core/ClipTest.cpp",
        "tests/CMakeLists.txt",
        "tests/control_socket_harness.py",
        "src/tests/CMakeLists.txt",
        "plugins/x/test_render.py",
        "plugins/x/render_test.py",
        "plugins/x/conftest.py",
        "src/core/MixerTest.cpp",
        "src/core/tst_mixer.cpp",
        "crates/x/src/thing_test.rs",
    ] {
        assert!(is_test_source(p, &g), "{p}");
    }
    for p in [
        "docs/qwen-fixes-2026-10/cluster-new-p15-193.md",
        "tests/README.md",
        "tests/notes.txt",
        "tests/fixtures/data.json",
        "src/core/Clip.cpp",
        "CMakeLists.txt",
        "src/CMakeLists.txt",
        "src/core/Contest.cpp",
    ] {
        assert!(!is_test_source(p, &g), "{p}");
    }
}

// ---- verify_small_fix ----

fn change(path: &str, added: u32, removed: u32, is_test: bool, protected: bool) -> FileChange {
    FileChange { path: path.into(), added, removed, is_test, protected }
}

#[test]
fn small_fix_within_limits_is_ok() {
    let limits = SmallFix::default();
    let changes = vec![change("src/a.cpp", 20, 20, false, false), change("tests/a.cpp", 10, 0, true, false)];
    assert!(verify_small_fix(&changes, 1, &[], &limits).is_ok());
}

#[test]
fn small_fix_41_product_lines_is_err() {
    let limits = SmallFix::default();
    let changes = vec![change("src/a.cpp", 30, 11, false, false)];
    assert!(verify_small_fix(&changes, 1, &[], &limits).is_err());
}

#[test]
fn small_fix_protected_file_is_err() {
    let limits = SmallFix::default();
    let changes = vec![change("src/a.cpp", 5, 0, false, true)];
    let err = verify_small_fix(&changes, 1, &[], &limits).unwrap_err();
    assert!(err.contains("protected"), "{err}");
}

#[test]
fn small_fix_weakening_is_err() {
    let limits = SmallFix::default();
    let changes = vec![change("src/a.cpp", 5, 0, false, false)];
    let w = vec!["removed assertion: ASSERT_EQ(a, b);".to_string()];
    assert!(verify_small_fix(&changes, 1, &w, &limits).is_err());
}

#[test]
fn small_fix_too_many_commits_or_disabled_is_err() {
    let limits = SmallFix::default();
    let changes = vec![change("src/a.cpp", 5, 0, false, false)];
    assert!(verify_small_fix(&changes, 3, &[], &limits).is_err());

    let off = SmallFix { enabled: false, ..SmallFix::default() };
    assert!(verify_small_fix(&changes, 1, &[], &off).is_err());
}
