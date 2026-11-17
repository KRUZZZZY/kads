//! Tests for the benchmark and digest (F-215..F-219, F-223, F-226, F-032..F-034). Each test
//! seeds a file-backed store in a temp dir; nothing touches the network or the real queue.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::model::{EventKind, LaneRole, UnitKind, Verdict};
use kads_core::records::{AcceptedRow, EventRecord, SessionRecord, Unit};
use kads_stages::{
    compute_benchmark, default_registry, digest, fit_logit, benchmark_markdown, rejection_breakdown,
    StageInput,
};
use kads_store::{EventFilter, Store};
use serde_json::json;
use tempfile::TempDir;

fn base() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 0, 0, 0).unwrap()
}

/// `h` hours and `m` minutes after the base day.
fn at(h: i64, m: i64) -> DateTime<Utc> {
    base() + Duration::hours(h) + Duration::minutes(m)
}

fn open() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(&dir.path().join("kads.db")).unwrap();
    (dir, store)
}

fn seed_unit(store: &Store, id: &str, kind: UnitKind, pct: Option<f64>) {
    let mut u = Unit::new(id, kind, format!("unit {id}"), base());
    u.pct = pct;
    store.upsert_unit(&u).unwrap();
}

/// One fix implementation session with the given state and finish time.
fn session(store: &Store, unit: &str, model: &str, started: DateTime<Utc>, finished: DateTime<Utc>, state: &str) -> i64 {
    store
        .start_session(&SessionRecord {
            id: 0,
            unit: unit.into(),
            lane: "fix-a".into(),
            role: LaneRole::Fix,
            purpose: "implementation".into(),
            account: Some("acct".into()),
            model: model.into(),
            adapter: "test".into(),
            started,
            finished: Some(finished),
            state: state.into(),
            rc: Some(0),
            run_dir: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            pid: None,
            detail: String::new(),
        })
        .unwrap()
}

fn verdict(store: &Store, unit: &str, when: DateTime<Utc>, decision: &str, model: &str) {
    store
        .append_event(
            &EventRecord::new(EventKind::Verdict, "review", format!("{decision} {unit}"))
                .at(when)
                .unit(unit)
                .data(json!({"decision": decision, "model": model})),
        )
        .unwrap();
}

fn accepted_row(store: &Store, unit: &str, kind: UnitKind, when: DateTime<Utc>) {
    store
        .add_accepted(&AcceptedRow {
            unit: unit.into(),
            branch: format!("bugs/{unit}"),
            head: "0123456789abcdef".into(),
            verdict: Verdict::Accept,
            title: format!("fix {unit}"),
            reviewer: "luna".into(),
            kind,
            ci: false,
            at: when,
            batch_of: None,
        })
        .unwrap();
}

/// A single-attempt unit: one session finishing at `fin`, then an accept or a rework 1 min later.
fn one_attempt(store: &Store, unit: &str, kind: UnitKind, pct: f64, model: &str, fin: DateTime<Utc>, accepted: bool) {
    seed_unit(store, unit, kind, Some(pct));
    session(store, unit, model, fin - Duration::minutes(10), fin, "done");
    let when = fin + Duration::minutes(1);
    if accepted {
        verdict(store, unit, when, "accept", model);
        accepted_row(store, unit, kind, when);
    } else {
        verdict(store, unit, when, "rework", model);
    }
}

fn row<'a>(b: &'a kads_stages::Benchmark, model: &str, kind: &str) -> &'a kads_stages::ModelRow {
    b.rows
        .iter()
        .find(|r| r.model == model && r.kind == kind)
        .unwrap_or_else(|| panic!("no row for {model} / {kind}"))
}

#[test]
fn non_attempt_states_are_not_counted() {
    let (_dir, store) = open();
    seed_unit(&store, "b-1", UnitKind::Bug, Some(0.3));
    seed_unit(&store, "b-2", UnitKind::Bug, Some(0.3));
    seed_unit(&store, "b-3", UnitKind::Bug, Some(0.3));
    session(&store, "b-1", "m-x", at(1, 0), at(1, 10), "done");
    session(&store, "b-2", "m-x", at(2, 0), at(2, 10), "killed");
    // Limit, refused, transient and cancelled sessions are not attempts (F-024, P-05).
    session(&store, "b-3", "m-x", at(3, 0), at(3, 10), "limit");
    session(&store, "b-3", "m-x", at(3, 20), at(3, 30), "refused");
    session(&store, "b-3", "m-x", at(3, 40), at(3, 50), "transient");
    session(&store, "b-3", "m-x", at(4, 0), at(4, 10), "cancelled");

    let b = compute_benchmark(&store, None).unwrap();
    assert_eq!(row(&b, "m-x", "bug").attempts, 2, "done and killed count, the rest do not");
}

#[test]
fn per_model_accepted_and_first_pass_counts() {
    let (_dir, store) = open();
    // b-1: model A is reworked, then accepted on its second attempt (not a first pass).
    seed_unit(&store, "b-1", UnitKind::Bug, Some(0.4));
    session(&store, "b-1", "model-a", at(1, 0), at(1, 10), "done");
    verdict(&store, "b-1", at(1, 11), "rework", "model-a");
    session(&store, "b-1", "model-a", at(2, 0), at(2, 10), "done");
    accepted_row(&store, "b-1", UnitKind::Bug, at(2, 11));
    verdict(&store, "b-1", at(2, 11), "accept", "model-a");
    // b-2: model A accepted first time (first pass).
    one_attempt(&store, "b-2", UnitKind::Bug, 0.4, "model-a", at(3, 10), true);
    // b-3: model B reworked and never accepted.
    one_attempt(&store, "b-3", UnitKind::Bug, 0.4, "model-b", at(4, 10), false);

    let b = compute_benchmark(&store, None).unwrap();
    let a = row(&b, "model-a", "bug");
    assert_eq!((a.attempts, a.decided, a.accepted, a.first_pass), (3, 3, 2, 1));
    let bb = row(&b, "model-b", "bug");
    assert_eq!((bb.attempts, bb.decided, bb.accepted, bb.first_pass), (1, 1, 0, 0));
}

#[test]
fn token_coverage_is_reported_and_partial_totals_are_withheld() {
    let (_dir, store) = open();
    seed_unit(&store, "f-1", UnitKind::Feature, Some(0.5));
    seed_unit(&store, "f-2", UnitKind::Feature, Some(0.5));
    let s1 = session(&store, "f-1", "model-c", at(1, 0), at(1, 10), "done");
    session(&store, "f-2", "model-c", at(2, 0), at(2, 10), "done");
    store
        .finish_session(s1, "done", Some(0), at(1, 10), Some(0.5), Some(10), Some(100), "")
        .unwrap();
    verdict(&store, "f-1", at(1, 11), "accept", "model-c");
    accepted_row(&store, "f-1", UnitKind::Feature, at(1, 11));

    let b = compute_benchmark(&store, None).unwrap();
    let c = row(&b, "model-c", "feature");
    assert!((c.token_coverage - 0.5).abs() < 1e-9, "one of two attempts has tokens");
    assert_eq!(c.output_tokens_per_attempt, Some(100.0), "mean over the covered attempt");
    assert_eq!(c.output_tokens_per_accept, None, "a partial total is never shown as complete");
    assert_eq!(c.cost_per_accept, None, "no cost recorded: no per-accept cost");
}

#[test]
fn logistic_fit_rewards_solving_hard_units() {
    let (_dir, store) = open();
    // Easy units are mostly accepted and hard ones mostly rejected, so the curve slopes down.
    for i in 0..4 {
        one_attempt(&store, &format!("z-easy-{i}"), UnitKind::Bug, 0.1, "zed", at(1, i * 20), true);
        one_attempt(&store, &format!("z-hard-{i}"), UnitKind::Bug, 0.9, "zed", at(5, i * 20), false);
    }
    // Both models accept 1 of 2 (the same raw rate). One only attempts hard units, one easy units.
    one_attempt(&store, "h-1", UnitKind::Bug, 0.9, "hardy", at(9, 0), true);
    one_attempt(&store, "h-2", UnitKind::Bug, 0.9, "hardy", at(10, 0), false);
    one_attempt(&store, "e-1", UnitKind::Bug, 0.1, "easy", at(11, 0), true);
    one_attempt(&store, "e-2", UnitKind::Bug, 0.1, "easy", at(12, 0), false);

    let b = compute_benchmark(&store, None).unwrap();
    assert!(b.fit.b < 0.0, "accepted rate falls as difficulty rises: b = {}", b.fit.b);
    let hardy = row(&b, "hardy", "bug");
    let easy = row(&b, "easy", "bug");
    assert_eq!(hardy.accepted as f64 / hardy.decided as f64, easy.accepted as f64 / easy.decided as f64);
    let (dh, de) = (hardy.diff_from_expected.unwrap(), easy.diff_from_expected.unwrap());
    assert!(dh > de, "hard-only model must beat its raw rate more than the easy-only one: {dh} vs {de}");
    assert!(hardy.expected_rate.unwrap() < easy.expected_rate.unwrap());
}

#[test]
fn logistic_fit_handles_degenerate_input() {
    let empty = fit_logit(&[]);
    assert!((empty.p(0.3) - 0.5).abs() < 1e-9);
    // All accepted at the same difficulty: must stay finite.
    let same = fit_logit(&[(0.5, true), (0.5, true), (0.5, true)]);
    assert!(same.a.is_finite() && same.b.is_finite());
    assert!(same.p(0.5) > 0.5);
}

#[test]
fn markdown_carries_sample_sizes_and_the_model_table() {
    let (_dir, store) = open();
    one_attempt(&store, "b-1", UnitKind::Bug, 0.4, "model-a", at(1, 10), true);
    let b = compute_benchmark(&store, None).unwrap();
    let md = benchmark_markdown(&b);
    assert!(md.contains("| Model | n decided | Accepted % |"), "{md}");
    assert!(md.contains("model-a"));
    assert!(md.contains("(n=1)"), "every figure carries its n: {md}");
}

#[test]
fn rejection_breakdown_counts_categories_and_tolerates_missing_fields() {
    let (_dir, store) = open();
    let when = at(1, 0);
    store
        .append_event(
            &EventRecord::new(EventKind::Verdict, "review", "rework b-1")
                .at(when)
                .unit("b-1")
                .data(json!({
                    "decision": "rework",
                    "model": "alpha",
                    "rejection": {"blocking": [
                        ["not-fixed", {"category": "not-fixed", "what": "x", "evidence": "y"}],
                        ["regression", {"category": "regression", "what": "x", "evidence": "y"}]
                    ]}
                })),
        )
        .unwrap();
    store
        .append_event(
            &EventRecord::new(EventKind::Verdict, "review", "rework b-2")
                .at(when)
                .unit("b-2")
                .data(json!({"decision": "rework", "model": "beta", "blocking": [{"category": "realtime"}]})),
        )
        .unwrap();
    // No model and an entry without a category: counted under "unknown".
    store
        .append_event(
            &EventRecord::new(EventKind::Verdict, "review", "rework b-3")
                .at(when)
                .unit("b-3")
                .data(json!({"rejection": {"blocking": [["crash-or-data-loss", {}], {"what": "no category"}]}})),
        )
        .unwrap();
    // Nothing to count.
    store
        .append_event(&EventRecord::new(EventKind::Verdict, "review", "accepted b-4").at(when).unit("b-4"))
        .unwrap();

    let got = rejection_breakdown(&store, None).unwrap();
    let mut want: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    want.entry("alpha".into()).or_default().insert("not-fixed".into(), 1);
    want.entry("alpha".into()).or_default().insert("regression".into(), 1);
    want.entry("beta".into()).or_default().insert("realtime".into(), 1);
    want.entry("unknown".into()).or_default().insert("crash-or-data-loss".into(), 1);
    want.entry("unknown".into()).or_default().insert("unknown".into(), 1);
    assert_eq!(got, want);

    // The window filter applies: nothing is at or after a later since.
    assert!(rejection_breakdown(&store, Some(at(2, 0))).unwrap().is_empty());
}

#[test]
fn digest_lists_held_units_and_flags_a_fix_stall() {
    let (_dir, store) = open();
    let now = at(12, 0);
    // Queued work, and the last fix session started 4 hours ago: a stall.
    seed_unit(&store, "q-1", UnitKind::Bug, Some(0.2));
    session(&store, "q-1", "model-a", at(8, 0), at(8, 30), "done");
    store
        .conn()
        .execute(
            "INSERT INTO holds (issue, at, status, reason) VALUES ('Q050-777', '2026-11-16T10:00:00.000Z', 'held', 'build red')",
            [],
        )
        .unwrap();

    let text = digest(&store, now - Duration::hours(24), now, false).unwrap();
    assert!(text.contains("Q050-777"), "held issue is listed: {text}");
    assert!(text.contains("build red"));
    assert!(text.contains("Attention"));
    assert!(
        text.contains("no fix session started in the last 2 h while 1 unit(s) are queued"),
        "stall line: {text}"
    );
    assert!(!text.contains("Scorecard"), "no scorecard unless weekly");

    // A fix session started 30 minutes ago clears the fix-stall line.
    session(&store, "q-1", "model-a", at(11, 30), at(11, 45), "done");
    let text = digest(&store, now - Duration::hours(24), now, false).unwrap();
    assert!(!text.contains("no fix session started"), "no stall when a session is recent: {text}");
}

#[test]
fn digest_weekly_adds_the_scorecard() {
    let (_dir, store) = open();
    let now = at(12, 0);
    let since = now - Duration::hours(24);
    let weekly = digest(&store, since, now, true).unwrap();
    assert!(weekly.contains("Scorecard"), "{weekly}");
    assert!(weekly.contains("units integrated: 0"));
    let daily = digest(&store, since, now, false).unwrap();
    assert!(!daily.contains("Scorecard"));
}

#[test]
fn digest_reports_accepted_sent_back_and_escalated_work() {
    let (_dir, store) = open();
    let now = at(12, 0);
    seed_unit(&store, "f-9", UnitKind::Feature, Some(0.5));
    accepted_row(&store, "f-9", UnitKind::Feature, at(10, 0));
    verdict(&store, "b-7", at(10, 30), "rework", "model-r");
    store
        .append_event(
            &EventRecord::new(EventKind::UnitStatus, "review", "in-qa -> escalated: no verdict")
                .at(at(10, 45))
                .unit("b-8"),
        )
        .unwrap();
    let text = digest(&store, at(0, 0), now, false).unwrap();
    assert!(text.contains("Accepted: 0 fix(es), 1 feature(s), 0 claim(s)"), "{text}");
    assert!(text.contains("Sent back: 1"), "{text}");
    assert!(text.contains("b-7 (model-r)"), "{text}");
    assert!(text.contains("Escalations: 1"), "{text}");
    assert!(text.contains("b-8: in-qa -> escalated: no verdict"), "{text}");
}

#[test]
fn default_registry_has_both_stages_and_they_run() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("kads.db");
    {
        let store = Store::open(&path).unwrap();
        one_attempt(&store, "b-1", UnitKind::Bug, 0.4, "model-a", at(1, 10), true);
    }
    let reg = default_registry(&path);
    assert!(reg.get("benchmark").is_some());
    assert!(reg.get("digest").is_some());
    assert!(reg.get("nope").is_none());

    let input = StageInput {
        stage: "benchmark".into(),
        kind: "internal".into(),
        inputs: BTreeMap::new(),
        now: at(12, 0),
        params: BTreeMap::new(),
    };
    let out = reg.get("benchmark").unwrap().run(&input).unwrap();
    assert!(out.ok);
    assert!(out.outputs.contains_key("benchmark"));
    let md = out.outputs.get("benchmark_md").and_then(|v| v.as_str()).unwrap();
    assert!(md.contains("model-a"));

    let digest_out = reg.get("digest").unwrap().run(&input).unwrap();
    assert!(digest_out.ok);
    assert!(digest_out.outputs.get("digest").and_then(|v| v.as_str()).unwrap().contains("KADS digest"));
    // The digest stage also appends a Notify event with severity "digest" (F-031).
    let store = Store::open(&path).unwrap();
    let notes = store
        .events(&EventFilter { kind: Some(EventKind::Notify), ..Default::default() })
        .unwrap();
    assert!(notes.iter().any(|e| e.data.get("severity").and_then(|v| v.as_str()) == Some("digest")));
}
