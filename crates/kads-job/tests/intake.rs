//! Intake (D-89): dedupe and rank of every incoming item, by a judge (Clef) with the rule fallback.
//! The judge is scripted here; no model is called.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::policy::PolicyFile;
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{StepState, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_job::intake::{admit_children, clef_pending, Admission, Intake, Judge, NoJudge, Source};
use kads_job::pipeline;
use kads_store::{EventFilter, Store};
use serde_json::{json, Map, Value};

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 18, 12, 0, 0).unwrap()
}

/// A judge that answers from a script and counts its calls. `same` answers per call in order;
/// rank questions get `rank`. `fail` makes every call an error (Clef down or garbage).
#[derive(Clone, Default)]
struct Scripted {
    same: Rc<RefCell<Vec<f64>>>,
    rank: Option<(f64, f64, f64)>,
    fail: bool,
    calls: Rc<RefCell<usize>>,
}

impl Judge for Scripted {
    fn ask(&mut self, _state: &Value, questions: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        *self.calls.borrow_mut() += 1;
        if self.fail {
            return Err("answer keys {} do not match question keys".into());
        }
        let mut out = Map::new();
        if questions.contains_key("same") {
            let p = if self.same.borrow().is_empty() { 0.0 } else { self.same.borrow_mut().remove(0) };
            out.insert("same".into(), json!({ "noul": p }));
        } else {
            let (u, h, s) = self.rank.unwrap_or((0.5, 0.5, 0.5));
            out.insert("urgent".into(), json!({ "noul": u }));
            out.insert("hard".into(), json!({ "noul": h }));
            out.insert("simple".into(), json!({ "noul": s }));
        }
        Ok(out)
    }
}

fn bug(id: &str, title: &str, file: Option<&str>, line: Option<u64>) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, title, t0());
    u.file = file.map(str::to_string);
    let mut data = json!({ "text": format!("{title}: details") });
    if let Some(l) = line {
        data["line"] = json!(l);
    }
    u.data = data;
    u
}

fn store_with(units: &[Unit]) -> Store {
    let store = Store::open_in_memory().unwrap();
    for u in units {
        store.upsert_unit(u).unwrap();
    }
    store
}

fn intake_events(store: &Store) -> Vec<String> {
    store
        .events(&EventFilter { limit: Some(100), ..Default::default() })
        .unwrap()
        .into_iter()
        .filter(|e| e.actor == "intake")
        .map(|e| e.summary)
        .collect()
}

#[test]
fn rule_dedupes_same_file_title_and_line_window_and_links_both_ways() {
    let policy = PolicyFile::default();
    let store = store_with(&[bug("B1", "Null deref in Mixer::route", Some("src/core/Mixer.cpp"), Some(100))]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let got = intake
        .admit_new(&store, bug("B2", "Null deref in Mixer::route()", Some("/x/tree/src/core/Mixer.cpp"), Some(106)), Source::Patrol, None, t0())
        .unwrap();
    match got {
        Admission::Duplicate { of, by, .. } => assert_eq!((of.as_str(), by), ("B1", "rule")),
        other => panic!("expected a duplicate, got {other:?}"),
    }
    let dup = store.get_unit("B2").unwrap().expect("a duplicate is kept, never lost");
    assert_eq!(dup.status, UnitStatus::Dropped);
    assert_eq!(dup.merged_into.as_deref(), Some("B1"));
    assert!(dup.status_reason.starts_with("duplicate of B1"), "{}", dup.status_reason);
    let original = store.get_unit("B1").unwrap().unwrap();
    assert_eq!(original.data["duplicates"], json!(["B2"]));
    assert!(intake_events(&store).iter().any(|e| e.contains("B2: intake duplicate of B1")));
}

#[test]
fn rule_does_not_dedupe_far_lines_or_other_titles_and_flags_for_clef() {
    let policy = PolicyFile::default();
    let store = store_with(&[bug("B1", "Null deref in Mixer::route", Some("src/core/Mixer.cpp"), Some(100))]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let far = intake.admit_new(&store, bug("B2", "Null deref in Mixer::route", Some("src/core/Mixer.cpp"), Some(400)), Source::Patrol, None, t0()).unwrap();
    assert!(matches!(far, Admission::Queued { by: "rule", clef_pending: true, .. }), "{far:?}");
    let other = intake.admit_new(&store, bug("B3", "Leak in Mixer::route", Some("src/core/Mixer.cpp"), Some(101)), Source::Patrol, None, t0()).unwrap();
    assert!(matches!(other, Admission::Queued { .. }), "{other:?}");
    let b2 = store.get_unit("B2").unwrap().unwrap();
    assert_eq!(b2.status, UnitStatus::Queued);
    assert!(clef_pending(&b2));
    assert!(b2.data.get("clef_rank").is_none());
}

#[test]
fn only_open_accepted_or_merged_units_are_dedupe_targets() {
    let policy = PolicyFile::default();
    let mut gone = bug("B1", "Crash on load", Some("src/a.cpp"), Some(10));
    gone.status = UnitStatus::DriverError;
    let mut merged = bug("B2", "Crash on save", Some("src/b.cpp"), Some(10));
    merged.status = UnitStatus::Integrated;
    let store = store_with(&[gone, merged]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let a = intake.admit_new(&store, bug("N1", "Crash on load", Some("src/a.cpp"), Some(12)), Source::Sweep, None, t0()).unwrap();
    assert!(matches!(a, Admission::Queued { .. }), "a failed unit is not the open defect: {a:?}");
    let b = intake.admit_new(&store, bug("N2", "Crash on save", Some("src/b.cpp"), Some(12)), Source::Sweep, None, t0()).unwrap();
    assert!(matches!(b, Admission::Duplicate { ref of, .. } if of == "B2"), "a merged fix covers it: {b:?}");
}

#[test]
fn clef_decides_same_defect_and_ranks() {
    let policy = PolicyFile::default();
    let store = store_with(&[bug("B1", "Mixer route uses a freed channel", Some("src/core/Mixer.cpp"), Some(100))]);
    let judge = Scripted { same: Rc::new(RefCell::new(vec![0.92])), ..Scripted::default() };
    let mut intake = Intake::with_judge(&policy, Box::new(judge.clone()));
    let got = intake
        .admit_new(&store, bug("B2", "Use after free when a channel is removed", Some("src/core/Mixer.cpp"), Some(140)), Source::Patrol, None, t0())
        .unwrap();
    assert!(matches!(got, Admission::Duplicate { ref of, by: "clef", .. } if of == "B1"), "{got:?}");
    assert_eq!(store.get_unit("B2").unwrap().unwrap().data["intake"]["same"], json!(0.92));

    // Clef says "different" to the only candidate: its word stands over the rule, and it ranks.
    let judge = Scripted { same: Rc::new(RefCell::new(vec![0.1])), rank: Some((0.8, 0.2, 0.9)), ..Scripted::default() };
    let store = store_with(&[bug("B1", "Crash", Some("src/a.cpp"), Some(10))]);
    let mut intake = Intake::with_judge(&policy, Box::new(judge.clone()));
    let got = intake.admit_new(&store, bug("B3", "Crash", Some("src/a.cpp"), Some(11)), Source::Patrol, None, t0()).unwrap();
    assert!(matches!(got, Admission::Queued { by: "clef", rank: Some(r), clef_pending: false, .. } if (r - 0.8).abs() < 1e-9), "{got:?}");
    let u = store.get_unit("B3").unwrap().unwrap();
    assert_eq!(u.data["clef_rank"], json!(0.8));
    assert!((u.pct.unwrap() - 0.15).abs() < 1e-9, "difficulty = (hard + 1 - simple) / 2");
    assert_eq!(*judge.calls.borrow(), 2, "one same question and one rank request");
}

#[test]
fn a_clef_failure_falls_back_to_the_rule_and_stops_asking_for_the_pass() {
    let policy = PolicyFile::default();
    let store = store_with(&[bug("B1", "Crash on load", Some("src/a.cpp"), Some(10))]);
    let judge = Scripted { fail: true, ..Scripted::default() };
    let mut intake = Intake::with_judge(&policy, Box::new(judge.clone()));
    let dup = intake.admit_new(&store, bug("N1", "Crash on load", Some("src/a.cpp"), Some(12)), Source::Patrol, None, t0()).unwrap();
    assert!(matches!(dup, Admission::Duplicate { by: "rule", .. }), "{dup:?}");
    let q = intake.admit_new(&store, bug("N2", "Hang on export", Some("src/b.cpp"), Some(5)), Source::Patrol, None, t0()).unwrap();
    assert!(matches!(q, Admission::Queued { by: "rule", clef_pending: true, .. }), "{q:?}");
    assert_eq!(*judge.calls.borrow(), 1, "the first failure makes the rest of the pass rule-only");
    let n2 = store.get_unit("N2").unwrap().unwrap();
    assert!(n2.data["intake"]["clef_error"].as_str().unwrap().contains("Clef unavailable earlier"));
}

#[test]
fn the_clef_budget_per_pass_bounds_requests() {
    let mut policy = PolicyFile::default();
    policy.intake.clef_calls_per_pass = 1;
    let store = store_with(&[]);
    let judge = Scripted::default();
    let mut intake = Intake::with_judge(&policy, Box::new(judge.clone()));
    for id in ["A", "B", "C"] {
        intake.admit_new(&store, bug(id, &format!("defect {id}"), None, None), Source::Import, None, t0()).unwrap();
    }
    assert_eq!(*judge.calls.borrow(), 1);
    assert!(!clef_pending(&store.get_unit("A").unwrap().unwrap()));
    assert!(clef_pending(&store.get_unit("C").unwrap().unwrap()));
}

#[test]
fn the_same_item_again_is_known_and_writes_nothing() {
    let policy = PolicyFile::default();
    let store = store_with(&[]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let first = intake.admit_new(&store, bug("S1", "Button does nothing", None, None), Source::Sweep, Some("sweep:S1"), t0()).unwrap();
    assert!(matches!(first, Admission::Queued { .. }));
    let events = intake_events(&store).len();
    let again = intake.admit_new(&store, bug("S1", "Button does nothing", None, None), Source::Sweep, Some("sweep:S1"), t0()).unwrap();
    assert!(matches!(again, Admission::Known { .. }), "{again:?}");
    let renamed = intake.admit_new(&store, bug("S1b", "Button does nothing", None, None), Source::Sweep, Some("sweep:S1"), t0()).unwrap();
    assert!(matches!(renamed, Admission::Known { ref existing, .. } if existing == "S1"), "{renamed:?}");
    assert_eq!(intake_events(&store).len(), events, "a known item records nothing");
    assert!(store.get_unit("S1b").unwrap().is_none());
}

#[test]
fn an_empty_item_is_refused_visibly_never_dropped_silently() {
    let policy = PolicyFile::default();
    let store = store_with(&[]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let mut empty = Unit::new("E1", UnitKind::Bug, "  ", t0());
    empty.data = json!({});
    let got = intake.admit_new(&store, empty, Source::Patrol, None, t0()).unwrap();
    assert!(matches!(got, Admission::Rejected { .. }), "{got:?}");
    let kept = store.get_unit("E1").unwrap().unwrap();
    assert_eq!(kept.status, UnitStatus::Dropped);
    assert_eq!(kept.data["intake"]["decision"], json!("rejected"));
    assert!(intake_events(&store).iter().any(|e| e.contains("E1: intake rejected")));
}

#[test]
fn intake_off_still_records_each_item() {
    let mut policy = PolicyFile::default();
    policy.intake.enabled = false;
    let store = store_with(&[bug("B1", "Crash", Some("src/a.cpp"), Some(1))]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let got = intake.admit_new(&store, bug("B2", "Crash", Some("src/a.cpp"), Some(1)), Source::Submit, None, t0()).unwrap();
    assert!(matches!(got, Admission::Queued { by: "off", .. }), "{got:?}");
    assert_eq!(store.get_unit("B2").unwrap().unwrap().data["intake"]["by"], json!("off"));
}

#[test]
fn ports_split_parts_and_scan_parents_are_never_duplicates() {
    let policy = PolicyFile::default();
    let mut feat = Unit::new("Q-1.1", UnitKind::Feature, "Clip launcher", t0());
    feat.data = json!({});
    let store = store_with(&[feat, bug("608", "Crash", Some("src/a.cpp"), Some(1))]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    let mut part = Unit::new("Q-1.2", UnitKind::Feature, "Clip launcher", t0());
    part.data = json!({});
    assert!(matches!(intake.admit_new(&store, part, Source::Import, None, t0()).unwrap(), Admission::Queued { .. }));
    let mut port = bug("608-port", "Crash", Some("src/a.cpp"), Some(1));
    port.kind = UnitKind::Port;
    assert!(matches!(intake.admit_new(&store, port, Source::Import, None, t0()).unwrap(), Admission::Queued { .. }));
}

#[test]
fn the_clef_pass_ranks_flagged_units() {
    let policy = PolicyFile::default();
    let store = store_with(&[]);
    let mut intake = Intake::with_judge(&policy, Box::new(NoJudge));
    intake.admit_new(&store, bug("P1", "Hang", None, None), Source::Patrol, None, t0()).unwrap();
    assert!(clef_pending(&store.get_unit("P1").unwrap().unwrap()));
    let judge = Scripted { rank: Some((0.7, 0.4, 0.6)), ..Scripted::default() };
    let mut pass = Intake::with_judge(&policy, Box::new(judge));
    let (ranked, left) = pass.clef_pass(&store, t0()).unwrap();
    assert_eq!((ranked, left), (1, 0));
    let u = store.get_unit("P1").unwrap().unwrap();
    assert!(!clef_pending(&u));
    assert_eq!(u.data["clef_rank"], json!(0.7));
}

// ---- scan children (a patrol's findings) ---------------------------------------------------

const PIPELINE: &str = r#"
[pipeline]
name = "p"
version = 1
entry = ["patrol", "fix"]

[[trigger]]
on = "manual"
step = "patrol"
submit = { kind = "patrol", target = "{arg}" }

[[trigger]]
on = "manual"
step = "fix"
submit = { kind = "fix", unit_kind = "bug", target = "{arg}" }

[[step]]
name = "patrol"
role = "scan"
next = { done = "fix", empty = "complete" }

[[step]]
name = "fix"
role = "fixer"
next = { pass = "complete", fail = "fix", "*" = "hold:held" }
max_rounds = 2
"#;

const ROLES: &str = r#"
[[role]]
name = "scan"
kind = "scan"
agents = ["a"]
output_to = "findings"

[[role]]
name = "fixer"
kind = "work"
agents = ["a"]
"#;

const PROVIDERS: &str = "[[provider]]\nname = \"fake\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m\"\nprovider = \"fake\"\n";
const AGENTS: &str = "[[agent]]\nname = \"a\"\nrunner = { model = \"m\" }\nunsandboxed = true\n";

fn config(policy: &str) -> (tempfile::TempDir, ConfigSet) {
    let dir = tempfile::tempdir().unwrap();
    let mut sources = BTreeMap::new();
    sources.insert("pipeline.toml".to_string(), PIPELINE.to_string());
    sources.insert("roles.toml".to_string(), ROLES.to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("agents.toml".to_string(), AGENTS.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    let repo = dir.path().join("repo");
    sources.insert(
        "repo.toml".to_string(),
        format!("[repo]\nname = \"t\"\npath = \"{}\"\nbase_branch = \"main\"\nworktree_root = \"{}\"\n", repo.display(), dir.path().join("wt").display()),
    );
    let set = from_sources(dir.path(), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"));
    (dir, set)
}

#[test]
fn a_patrol_scan_keeps_at_most_max_findings_and_refuses_the_rest_with_a_reason() {
    let (_d, cfg) = config("[patrol]\nmax_findings_per_run = 2\n");
    let mut store = Store::open_in_memory().unwrap();
    let id = pipeline::submit(&mut store, &cfg, "patrol", "src/core", t0(), Value::Null).unwrap();
    let records: Vec<Value> = (1..=3)
        .map(|n| json!({ "title": format!("defect {n}"), "file": format!("src/core/f{n}.cpp"), "line": n * 10 }))
        .collect();
    let children = pipeline::emit_children(&mut store, &cfg, &id, "findings", &records, t0()).unwrap();
    assert_eq!(children.len(), 3);
    let queued = admit_children(&store, &cfg, &id, &children, t0()).unwrap();
    assert_eq!(queued, 2);
    let third = store.get_unit(&children[2]).unwrap().unwrap();
    assert_eq!(third.state, Some(StepState::Dropped));
    assert!(third.status_reason.contains("max_findings_per_run 2"), "{}", third.status_reason);
    let first = store.get_unit(&children[0]).unwrap().unwrap();
    assert_eq!(first.state, Some(StepState::Pending), "an admitted finding waits for the scan's advance");
    assert_eq!(first.file.as_deref(), Some("src/core/f1.cpp"));
    // The scan's advance moves the admitted findings on to fix; the refused one stays behind.
    pipeline::advance(&mut store, &cfg, &id, "done", t0()).unwrap();
    assert_eq!(store.get_unit(&children[0]).unwrap().unwrap().step.as_deref(), Some("fix"));
    assert_eq!(store.get_unit(&children[2]).unwrap().unwrap().state, Some(StepState::Dropped));
}

#[test]
fn a_submitted_duplicate_is_kept_dropped_and_linked() {
    let (_d, cfg) = config("");
    let mut store = Store::open_in_memory().unwrap();
    let mut first = bug("B1", "fix: Crash on load", Some("src/a.cpp"), Some(10));
    first.pipeline = Some("p".into());
    store.upsert_unit(&first).unwrap();
    // `kads submit` builds its own title ("<kind>: <target>"), so the same target is the same title.
    let id = pipeline::submit(&mut store, &cfg, "fix", "Crash on load", t0(), json!({ "file": "src/a.cpp", "line": 12 })).unwrap();
    let u = store.get_unit(&id).unwrap().unwrap();
    assert_eq!(u.data["intake"]["decision"], json!("duplicate"), "{:?}", u.data);
    assert_eq!(u.merged_into.as_deref(), Some("B1"));
    assert_eq!(u.state, Some(StepState::Dropped));
}

// ---- stream/rest: the re-rank sweep over the whole open pool ---------------------------------------

use kads_job::intake::{rank_progress, request_rerank, rerank_request, CLEF_SCALE, IMPORTANCE_QUESTION, RERANK_PROGRESS_KEY};

/// A judge that records the `urgent` instructions of every rank question it is asked.
#[derive(Clone, Default)]
struct Recording {
    inner: Scripted,
    asked: Rc<RefCell<Vec<String>>>,
}

impl Judge for Recording {
    fn ask(&mut self, state: &Value, questions: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        if let Some(text) = questions.get("urgent").and_then(|q| q.get("instructions")).and_then(Value::as_str) {
            let item = state.get("item").and_then(Value::as_str).unwrap_or("");
            self.asked.borrow_mut().push(format!("{item} || {text}"));
        }
        self.inner.ask(state, questions)
    }
}

fn single_queue(batch: u32) -> PolicyFile {
    let mut p = PolicyFile::default();
    p.queue.mode = "single".into();
    p.intake.rerank_batch = batch;
    p
}

fn aged(mut u: Unit, minutes: i64) -> Unit {
    u.created_at = t0() + chrono::Duration::minutes(minutes);
    u
}

fn feature(id: &str, title: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, title, t0());
    u.data = json!({ "text": format!("{title}: details") });
    u
}

#[test]
fn the_sweep_ranks_the_whole_open_pool_in_bounded_resumable_batches() {
    let mut running = aged(bug("R", "Running", None, None), 0);
    running.status = UnitStatus::Fixing;
    let mut parked = aged(bug("K", "Parked one", None, None), 1);
    parked.status = UnitStatus::Parked;
    parked.priority = 3;
    parked.pct = Some(0.2);
    let mut accepted = aged(bug("D", "Done", None, None), 2);
    accepted.status = UnitStatus::Accepted;
    let store = store_with(&[
        running,
        parked,
        accepted,
        aged(bug("B1", "Old bug", None, None), 3),
        aged(feature("F1", "New feature"), 4),
        aged(bug("B2", "Newer bug", None, None), 5),
    ]);
    let policy = single_queue(2);
    let judge = Scripted { rank: Some((0.9, 0.3, 0.7)), ..Scripted::default() };

    // Pass 1: two units, ready ones first (B1 then F1), the parked one waits.
    let mut pass = Intake::with_judge(&policy, Box::new(judge.clone()));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert!(r.sweep);
    assert_eq!((r.swept, r.pool_ranked, r.pool_total), (2, 2, 4), "{r:?}");
    for id in ["B1", "F1"] {
        let u = store.get_unit(id).unwrap().unwrap();
        assert_eq!(u.data["clef_rank"], json!(0.9), "{id}");
        assert_eq!(u.data["clef"]["scale"], json!(CLEF_SCALE));
        assert_eq!(u.status, UnitStatus::Queued, "the rank never moves a unit");
    }
    assert!(store.get_unit("B2").unwrap().unwrap().data.get("clef_rank").is_none());
    let progress: Value = serde_json::from_str(&store.kv_get(RERANK_PROGRESS_KEY).unwrap().unwrap()).unwrap();
    assert_eq!((progress["ranked"].clone(), progress["total"].clone()), (json!(2), json!(4)));

    // Pass 2 resumes where pass 1 stopped; pass 3 has nothing left; running and accepted are never touched.
    let mut pass = Intake::with_judge(&policy, Box::new(judge.clone()));
    assert_eq!(pass.clef_pass_report(&store, t0()).unwrap().swept, 2);
    let mut pass = Intake::with_judge(&policy, Box::new(judge.clone()));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert_eq!((r.swept, r.pool_ranked, r.pool_total), (0, 4, 4));
    let k = store.get_unit("K").unwrap().unwrap();
    assert_eq!((k.status, k.priority, k.pct), (UnitStatus::Parked, 3, Some(0.2)), "position data kept");
    assert!(store.get_unit("R").unwrap().unwrap().data.get("clef_rank").is_none(), "a running unit is left alone");
    assert!(store.get_unit("D").unwrap().unwrap().data.get("clef_rank").is_none(), "an accepted unit is not in the pool");
}

#[test]
fn the_sweep_is_off_in_a_split_queue_until_a_rerank_is_requested() {
    let store = store_with(&[bug("B1", "Old bug", None, None)]);
    let policy = PolicyFile::default();
    let judge = Scripted { rank: Some((0.6, 0.5, 0.5)), ..Scripted::default() };
    let mut pass = Intake::with_judge(&policy, Box::new(judge.clone()));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert!(!r.sweep && r.ranked == 0, "{r:?}");

    request_rerank(&store, false, t0()).unwrap();
    assert!(rerank_request(&store).unwrap().is_some());
    let mut pass = Intake::with_judge(&policy, Box::new(judge));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert!(r.sweep && r.swept == 1, "{r:?}");
}

#[test]
fn with_clef_down_the_sweep_writes_nothing_and_waits() {
    let store = store_with(&[bug("B1", "Old bug", None, None), bug("B2", "Other", None, None)]);
    let policy = single_queue(10);
    let down = Scripted { fail: true, ..Scripted::default() };
    let calls = down.calls.clone();
    let mut pass = Intake::with_judge(&policy, Box::new(down));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert_eq!(r.ranked, 0);
    assert_eq!(*calls.borrow(), 1, "one failure stops the pass");
    assert!(r.stopped.as_deref().is_some_and(|s| s.contains("Clef unavailable")), "{r:?}");
    for id in ["B1", "B2"] {
        let u = store.get_unit(id).unwrap().unwrap();
        assert!(u.data.get("clef_rank").is_none() && u.status == UnitStatus::Queued);
    }
    // Clef back: the next pass ranks both.
    let mut pass = Intake::with_judge(&policy, Box::new(Scripted { rank: Some((0.5, 0.5, 0.5)), ..Scripted::default() }));
    assert_eq!(pass.clef_pass_report(&store, t0()).unwrap().swept, 2);
}

#[test]
fn bugs_and_features_are_ranked_on_one_importance_scale() {
    let store = store_with(&[aged(bug("B1", "Crash on save", None, None), 0), aged(feature("F1", "MIDI learn"), 1)]);
    let policy = single_queue(10);
    let judge = Recording { inner: Scripted { rank: Some((0.5, 0.5, 0.5)), ..Scripted::default() }, ..Recording::default() };
    let asked = judge.asked.clone();
    let mut pass = Intake::with_judge(&policy, Box::new(judge));
    pass.clef_pass_report(&store, t0()).unwrap();
    let asked = asked.borrow();
    assert_eq!(asked.len(), 2);
    let question = |s: &str| s.split(" || ").nth(1).unwrap().to_string();
    assert_eq!(question(&asked[0]), question(&asked[1]), "the same question for both kinds");
    assert_eq!(question(&asked[0]), IMPORTANCE_QUESTION);
    for words in ["crashes", "loss or corruption", "wrong or broken audio", "normal everyday use", "cosmetic"] {
        assert!(IMPORTANCE_QUESTION.contains(words), "{words}");
    }
    assert!(asked[0].starts_with("Kind: bug.") && asked[1].starts_with("Kind: feature."), "{asked:?}");
}

#[test]
fn ranked_twins_in_one_file_are_linked_as_duplicates_and_busy_ones_are_only_marked() {
    let a = aged(bug("A", "Crash when deleting a track", Some("src/core/Song.cpp"), Some(40)), 0);
    let b = aged(bug("B", "Crash when deleting a track during playback", Some("src/core/Song.cpp"), Some(44)), 1);
    let c = aged(bug("C", "Unrelated title words here", Some("src/core/Song.cpp"), Some(400)), 2);
    let store = store_with(&[a, b, c]);
    let policy = single_queue(10);
    let judge = Scripted { rank: Some((0.8, 0.5, 0.5)), same: Rc::new(RefCell::new(vec![0.95])), ..Scripted::default() };
    let mut pass = Intake::with_judge(&policy, Box::new(judge));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert_eq!(r.duplicates, vec!["B -> A".to_string()], "{r:?}");
    let b = store.get_unit("B").unwrap().unwrap();
    assert_eq!(b.status, UnitStatus::Dropped);
    assert_eq!(b.merged_into.as_deref(), Some("A"));
    assert_eq!(b.data["intake"]["decision"], json!("duplicate"));
    assert!(b.status_reason.contains("duplicate of A"), "{}", b.status_reason);
    assert_eq!(store.get_unit("A").unwrap().unwrap().data["duplicates"], json!(["B"]));
    assert_eq!(store.get_unit("C").unwrap().unwrap().status, UnitStatus::Queued, "a different title is not compared");
    assert!(store.events(&EventFilter::default()).unwrap().iter().any(|e| e.summary.contains("B: intake duplicate of A")));

    // Both busy (rounds spent, a branch): nothing is dropped, the newer is only marked.
    let mut x = aged(bug("X", "Glitch in the mixer meter", Some("src/gui/Meter.cpp"), Some(10)), 0);
    let mut y = aged(bug("Y", "Glitch in the mixer meter view", Some("src/gui/Meter.cpp"), Some(12)), 1);
    for u in [&mut x, &mut y] {
        u.round = 1;
        u.branch = Some(format!("bugs/{}", u.id));
        u.status = UnitStatus::Rework;
    }
    let store = store_with(&[x, y]);
    let judge = Scripted { rank: Some((0.8, 0.5, 0.5)), same: Rc::new(RefCell::new(vec![0.95])), ..Scripted::default() };
    let mut pass = Intake::with_judge(&policy, Box::new(judge));
    let r = pass.clef_pass_report(&store, t0()).unwrap();
    assert_eq!(r.duplicates, vec!["Y ~ X (both busy)".to_string()]);
    let y = store.get_unit("Y").unwrap().unwrap();
    assert_eq!(y.status, UnitStatus::Rework, "nothing dropped");
    assert_eq!(y.data["possible_duplicate_of"]["of"], json!("X"));
}

#[test]
fn rerank_all_re_ranks_ranked_units_and_keeps_the_previous_rank() {
    let store = store_with(&[bug("B1", "Old bug", None, None)]);
    let policy = single_queue(10);
    let mut pass = Intake::with_judge(&policy, Box::new(Scripted { rank: Some((0.2, 0.5, 0.5)), ..Scripted::default() }));
    pass.clef_pass_report(&store, t0()).unwrap();
    // Without --all a ranked unit stays as it is.
    let later = t0() + chrono::Duration::hours(1);
    let mut pass = Intake::with_judge(&policy, Box::new(Scripted { rank: Some((0.9, 0.5, 0.5)), ..Scripted::default() }));
    assert_eq!(pass.clef_pass_report(&store, later).unwrap().swept, 0);

    request_rerank(&store, true, later).unwrap();
    let units = store.list_units().unwrap();
    assert_eq!(rank_progress(&units, rerank_request(&store).unwrap().as_ref()), (0, 1), "ranked before the request");
    let mut pass = Intake::with_judge(&policy, Box::new(Scripted { rank: Some((0.9, 0.5, 0.5)), ..Scripted::default() }));
    assert_eq!(pass.clef_pass_report(&store, later + chrono::Duration::minutes(1)).unwrap().swept, 1);
    let u = store.get_unit("B1").unwrap().unwrap();
    assert_eq!(u.data["clef_rank"], json!(0.9));
    assert_eq!(u.data["clef_prev"]["urgency"], json!(0.2), "the earlier rank is kept");
}
