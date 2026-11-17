//! Review verdicts: parsing a reviewer's answer, deciding what it means for a unit, and the
//! small-fix verification rules. This is the Python QA loop (area 02 §3.3-3.5) with its holes
//! closed: a verdict its review kind does not allow is unusable, a rejection must cite evidence,
//! an unverified fix cannot pass, and QA-ERROR is produced only after two recorded failures.

use std::sync::OnceLock;

use kads_core::config::policy::SmallFix;
use kads_core::model::{BlockCategory, Verdict};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// One blocking finding as the reviewer wrote it. Validity is decided by [`founded`], not here.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct BlockingEntry {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub what: String,
    #[serde(default)]
    pub evidence: String,
}

fn de_verdict<'de, D>(d: D) -> Result<Verdict, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = String::deserialize(d)?;
    match Verdict::parse_loose(&s) {
        Some(Verdict::QaError) | None => {
            Err(serde::de::Error::custom(format!("unusable verdict {s:?}")))
        }
        Some(v) => Ok(v),
    }
}

/// A reviewer's JSON answer. Only `verdict` is required.
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ReviewAnswer {
    #[serde(deserialize_with = "de_verdict")]
    pub verdict: Verdict,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub blocking: Vec<BlockingEntry>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub rework_instructions: String,
    #[serde(default)]
    pub fix_commit: Option<String>,
    #[serde(default)]
    pub focused_tests: Vec<String>,
    #[serde(default)]
    pub fix_summary: Option<String>,
}

/// Takes the LAST fenced ```json block that mentions "verdict". An earlier valid block is never
/// used as a fallback: if the last one is malformed, the answer is unusable.
pub fn parse_answer(text: &str) -> Option<ReviewAnswer> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?s)```json\s*(\{.*?\})\s*```").expect("static regex is valid")
    });
    let block = re
        .captures_iter(text)
        .map(|c| c[1].to_string())
        .filter(|b| b.contains("\"verdict\""))
        .last()?;
    serde_json::from_str(&block).ok()
}

/// Which review is being answered. Decides which verdicts are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    Fix,
    Claim,
    FeatureCode,
    FeatureVerify,
}

/// Verdicts a reviewer may give for this kind of review.
pub fn allowed(kind: ReviewKind, accept_fixed: bool) -> Vec<Verdict> {
    match kind {
        ReviewKind::Claim => {
            let mut v = vec![Verdict::Confirm];
            if accept_fixed {
                v.push(Verdict::AcceptFixed);
            }
            v.push(Verdict::Dispute);
            v
        }
        ReviewKind::Fix | ReviewKind::FeatureCode | ReviewKind::FeatureVerify => {
            let mut v = vec![Verdict::Accept, Verdict::AcceptNote];
            if accept_fixed {
                v.push(Verdict::AcceptFixed);
            }
            v.push(Verdict::Rework);
            v.push(Verdict::Reject);
            v
        }
    }
}

/// The rejection form a kind uses when an accept is converted or a fix is dropped.
fn rework_form(kind: ReviewKind) -> Verdict {
    if kind == ReviewKind::Claim {
        Verdict::Dispute
    } else {
        Verdict::Rework
    }
}

/// Blocking entries split by whether they are founded.
#[derive(Debug, Clone)]
pub struct Founded {
    pub valid: Vec<(BlockCategory, BlockingEntry)>,
    pub invalid: Vec<(BlockingEntry, String)>,
}

/// An entry is valid iff its category is in the closed list, its `what` is non-empty, and its
/// evidence matches the configured evidence rule. The string names the first rule that failed.
pub fn founded(entries: &[BlockingEntry], evidence: &Regex) -> Founded {
    let mut out = Founded { valid: Vec::new(), invalid: Vec::new() };
    for e in entries {
        let cat = match e.category.parse::<BlockCategory>() {
            Ok(c) => c,
            Err(_) => {
                let why = format!("category '{}' is not in the closed list", e.category);
                out.invalid.push((e.clone(), why));
                continue;
            }
        };
        if e.what.trim().is_empty() {
            out.invalid.push((e.clone(), "empty 'what'".to_string()));
            continue;
        }
        if !evidence.is_match(&e.evidence) {
            let why = "evidence does not match the evidence rule".to_string();
            out.invalid.push((e.clone(), why));
            continue;
        }
        out.valid.push((cat, e.clone()));
    }
    out
}

/// Counters carried between review passes for one unit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReviewAttempts {
    pub failures: u8,
    pub unfounded_seen: bool,
}

/// Everything [`decide`] needs about one review.
#[derive(Debug, Clone)]
pub struct ReviewInput<'a> {
    pub kind: ReviewKind,
    pub answer: Option<&'a ReviewAnswer>,
    pub rc: i32,
    /// Usage limit hit: the review does not count (F-024).
    pub limited: bool,
    pub moved_head: bool,
    pub dirty: bool,
    pub attempts: ReviewAttempts,
    pub round: u32,
    pub max_rounds: u32,
    pub accept_fixed_enabled: bool,
    /// `[review].two_stage_features`. When false, a feature's code-stage accept is final.
    pub two_stage_features: bool,
    /// `Some(Ok(()))` when the small-fix limits and weakening checks passed.
    pub small_fix_verified: Option<Result<(), String>>,
    pub evidence: &'a Regex,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ReviewDecision {
    /// Usage limit: not counted (F-024).
    Cancelled,
    Retry {
        attempts: ReviewAttempts,
        reason: String,
        reask_with_own_answer: bool,
    },
    Accept {
        verdict: Verdict,
        notes: Vec<String>,
        small_fix: bool,
        unfounded_rejection: bool,
    },
    AdvanceToFeatureStage {
        verdict: Verdict,
    },
    Rework {
        verdict: Verdict,
        blocking: Vec<(BlockCategory, BlockingEntry)>,
        notes: Vec<String>,
        instructions: String,
    },
    Escalate {
        verdict: Verdict,
        reason: String,
        blocking: Vec<(BlockCategory, BlockingEntry)>,
    },
}

/// Returned next to a decision that rejected the unit, for the ledger.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RejectionRecord {
    pub verdict: Verdict,
    pub blocking: Vec<(BlockCategory, BlockingEntry)>,
    pub dropped: Vec<(BlockingEntry, String)>,
    pub unfounded: bool,
}

fn invalid_notes(invalid: &[(BlockingEntry, String)]) -> Vec<String> {
    invalid
        .iter()
        .map(|(e, why)| format!("unfounded [{}] {}: {}", e.category, e.what.trim(), why))
        .collect()
}

fn with_summary(summary: &str, mut notes: Vec<String>) -> Vec<String> {
    if !summary.trim().is_empty() {
        notes.insert(0, summary.to_string());
    }
    notes
}

fn unusable(attempts: ReviewAttempts, reason: String) -> (ReviewDecision, Option<RejectionRecord>) {
    let failures = attempts.failures.saturating_add(1);
    if failures < 2 {
        let attempts = ReviewAttempts { failures, ..attempts };
        (ReviewDecision::Retry { attempts, reason, reask_with_own_answer: false }, None)
    } else {
        let reason = format!("two unusable reviews: {reason}");
        (ReviewDecision::Escalate { verdict: Verdict::QaError, reason, blocking: Vec::new() }, None)
    }
}

/// Turns one review into what the pipeline does next. Rules are applied in order.
pub fn decide(inp: &ReviewInput<'_>) -> (ReviewDecision, Option<RejectionRecord>) {
    // 1. A usage limit cancels the review without counting it.
    if inp.limited {
        return (ReviewDecision::Cancelled, None);
    }

    // 2. Unusable answers. Two in a row escalate as QA-ERROR.
    let Some(answer) = inp.answer else {
        return unusable(inp.attempts.clone(), "no parsable review verdict".to_string());
    };
    let kind = inp.kind;
    let mut verdict = answer.verdict;
    let unusable_reason = if !allowed(kind, inp.accept_fixed_enabled).contains(&verdict) {
        Some(format!("verdict {verdict} is not allowed for a {kind:?} review"))
    } else if inp.rc != 0 && verdict.is_accept() {
        Some(format!("exit code {} with an accept verdict", inp.rc))
    } else if inp.dirty {
        Some("worktree left dirty".to_string())
    } else if inp.moved_head && verdict != Verdict::AcceptFixed {
        Some(format!("HEAD moved with verdict {verdict}"))
    } else {
        None
    };
    if let Some(reason) = unusable_reason {
        return unusable(inp.attempts.clone(), reason);
    }

    let f = founded(&answer.blocking, inp.evidence);
    let mut notes: Vec<String> = answer.notes.clone();
    let mut small_fix = false;

    // 3. An ACCEPT-FIXED counts only when the small-fix checks passed. A dropped fix is a
    // rejection in its own right: the dropped commit is the evidence, so it goes straight to
    // rework (or escalation at the last round) and never through the unfounded-evidence path.
    if verdict == Verdict::AcceptFixed {
        match &inp.small_fix_verified {
            Some(Ok(())) => small_fix = true,
            other => {
                let why = match other {
                    Some(Err(e)) => e.clone(),
                    _ => "not verified".to_string(),
                };
                let form = rework_form(kind);
                let mut n = vec![format!("reviewer fix dropped: {why}")];
                if let Some(fs) = answer.fix_summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    n.push(format!("fix summary: {}", fs.trim()));
                }
                n.extend(notes);
                n.extend(invalid_notes(&f.invalid));
                let record = RejectionRecord {
                    verdict: form,
                    blocking: f.valid.clone(),
                    dropped: f.invalid.clone(),
                    unfounded: false,
                };
                let decision = if inp.round < inp.max_rounds {
                    ReviewDecision::Rework {
                        verdict: form,
                        blocking: f.valid.clone(),
                        notes: with_summary(&answer.summary, n),
                        instructions: answer.rework_instructions.clone(),
                    }
                } else {
                    ReviewDecision::Escalate {
                        verdict: form,
                        reason: format!(
                            "rounds exhausted ({}/{}); reviewer fix dropped: {why}",
                            inp.round, inp.max_rounds
                        ),
                        blocking: f.valid.clone(),
                    }
                };
                return (decision, Some(record));
            }
        }
    }

    // 4. An accept that lists founded blocking entries is a rejection.
    if verdict.is_accept() && !f.valid.is_empty() {
        notes.push("accept verdict listed founded blocking entries; treated as a rejection".into());
        verdict = rework_form(kind);
        small_fix = false;
    }

    // 5. Rejections need founded evidence.
    if verdict.is_rejection() {
        if f.valid.is_empty() {
            if !inp.attempts.unfounded_seen {
                let attempts = ReviewAttempts { unfounded_seen: true, ..inp.attempts.clone() };
                let reason = "rejection without valid evidence; asking the reviewer once more";
                let decision = ReviewDecision::Retry {
                    attempts,
                    reason: reason.to_string(),
                    reask_with_own_answer: true,
                };
                return (decision, None);
            }
            let record = RejectionRecord {
                verdict,
                blocking: Vec::new(),
                dropped: f.invalid.clone(),
                unfounded: true,
            };
            let mut n = notes;
            n.extend(invalid_notes(&f.invalid));
            let decision = ReviewDecision::Accept {
                verdict: Verdict::AcceptNote,
                notes: with_summary(&answer.summary, n),
                small_fix: false,
                unfounded_rejection: true,
            };
            return (decision, Some(record));
        }

        let record = RejectionRecord {
            verdict,
            blocking: f.valid.clone(),
            dropped: f.invalid.clone(),
            unfounded: false,
        };
        if verdict == Verdict::Reject {
            let decision = ReviewDecision::Escalate {
                verdict,
                reason: "REJECT with founded evidence; never reworked".to_string(),
                blocking: f.valid.clone(),
            };
            return (decision, Some(record));
        }
        if inp.round < inp.max_rounds {
            let mut n = notes;
            n.extend(invalid_notes(&f.invalid));
            let decision = ReviewDecision::Rework {
                verdict,
                blocking: f.valid.clone(),
                notes: with_summary(&answer.summary, n),
                instructions: answer.rework_instructions.clone(),
            };
            return (decision, Some(record));
        }
        let decision = ReviewDecision::Escalate {
            verdict,
            reason: format!("rounds exhausted ({}/{})", inp.round, inp.max_rounds),
            blocking: f.valid.clone(),
        };
        return (decision, Some(record));
    }

    // 6. Accepts. Unfounded blocking entries on an accept are only notes.
    if kind == ReviewKind::FeatureCode && inp.two_stage_features {
        return (ReviewDecision::AdvanceToFeatureStage { verdict }, None);
    }
    let mut n = notes;
    n.extend(invalid_notes(&f.invalid));
    let decision = ReviewDecision::Accept {
        verdict,
        notes: n,
        small_fix,
        unfounded_rejection: false,
    };
    (decision, None)
}

/// One changed file in a small-fix diff.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub is_test: bool,
    pub protected: bool,
}

/// Checks a small-fix diff against the configured limits (F-162..F-165).
pub fn verify_small_fix(
    changes: &[FileChange],
    commits: u32,
    weakening: &[String],
    limits: &SmallFix,
) -> Result<(), String> {
    if !limits.enabled {
        return Err("small-fix path is disabled".to_string());
    }
    if commits > limits.commits {
        return Err(format!("{commits} commits exceeds the limit of {}", limits.commits));
    }
    let (mut pl, mut pf, mut tl, mut tf) = (0u64, 0u64, 0u64, 0u64);
    let mut protected = Vec::new();
    for c in changes {
        let lines = u64::from(c.added) + u64::from(c.removed);
        if c.is_test {
            tl += lines;
            tf += 1;
        } else {
            pl += lines;
            pf += 1;
        }
        if c.protected {
            protected.push(c.path.as_str());
        }
    }
    if pl > u64::from(limits.product_lines) {
        return Err(format!("{pl} product lines exceeds the limit of {}", limits.product_lines));
    }
    if pf > u64::from(limits.product_files) {
        return Err(format!("{pf} product files exceeds the limit of {}", limits.product_files));
    }
    if tl > u64::from(limits.test_lines) {
        return Err(format!("{tl} test lines exceeds the limit of {}", limits.test_lines));
    }
    if tf > u64::from(limits.test_files) {
        return Err(format!("{tf} test files exceeds the limit of {}", limits.test_files));
    }
    if !protected.is_empty() {
        return Err(format!("protected file touched: {}", protected.join(", ")));
    }
    if !weakening.is_empty() {
        return Err(format!("weakening found: {}", weakening.join("; ")));
    }
    Ok(())
}

/// Scans a unified diff for weakened checks: removed assertions and added skips.
pub fn weakening(diff_text: &str) -> Vec<String> {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (assert_re, skip_re) = RE.get_or_init(|| {
        (
            Regex::new(
                r"\b(assert\w*|EXPECT_\w+|ASSERT_\w+|QVERIFY\w*|QCOMPARE|REQUIRE\w*|CHECK\w*)\b",
            )
            .expect("static regex is valid"),
            Regex::new(
                r"GTEST_SKIP|QSKIP|#\[ignore\]|@pytest\.mark\.skip|pytest\.skip|\bDISABLED_|\bxfail\b|\.skip\(",
            )
            .expect("static regex is valid"),
        )
    });
    let mut out = Vec::new();
    for line in diff_text.lines() {
        if let Some(body) = line.strip_prefix('-') {
            if !line.starts_with("---") && assert_re.is_match(body) {
                out.push(format!("removed assertion: {}", body.trim()));
            }
        } else if let Some(body) = line.strip_prefix('+') {
            if !line.starts_with("+++") && skip_re.is_match(body) {
                out.push(format!("added skip: {}", body.trim()));
            }
        }
    }
    out
}
