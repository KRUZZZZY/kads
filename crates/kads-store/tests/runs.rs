use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::model::{StepState, UnitKind, UnitStatus};
use kads_core::records::{
    ChannelRecord, DecisionRecord, RunChild, RunRecord, SessionToken, Unit,
};
use kads_store::{DecisionFilter, Store};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn at(min: i64) -> DateTime<Utc> {
    t0() + Duration::minutes(min)
}

fn run(unit: &str, step: &str, role: &str, min: i64) -> RunRecord {
    RunRecord {
        id: 0,
        unit: unit.into(),
        pipeline: "classic".into(),
        step: step.into(),
        role: role.into(),
        agent: "haiku-light".into(),
        lane: Some("fix-1".into()),
        attempt: 1,
        started: at(min),
        finished: None,
        state: "running".into(),
        outcome: None,
        prompt_sha: Some("abc123".into()),
        variant: None,
        config_snapshot: Some("cfg-1".into()),
        parent_run: None,
        run_dir: Some("/runs/x".into()),
        record: json!({"schema": 1, "unit": unit}),
    }
}

fn decision(unit: &str, role: &str, run: Option<i64>, min: i64) -> DecisionRecord {
    DecisionRecord {
        id: 0,
        unit: unit.into(),
        run,
        role: role.into(),
        model: "luna".into(),
        prompt_sha: None,
        input_ids: vec!["q1".into(), "q2".into()],
        raw_output: "{\"ok\":true}".into(),
        applied: json!({"dedupe": "keep"}),
        valid: true,
        fallback: false,
        rationale: "no duplicate".into(),
        latency_ms: Some(1200),
        cost_usd: Some(0.0042),
        at: at(min),
    }
}

fn unit_at(id: &str, step: &str, state: Option<StepState>, parent: Option<&str>) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("Bug {id}"), at(0));
    u.status = UnitStatus::Queued;
    u.pipeline = Some("classic".into());
    u.step = Some(step.into());
    u.state = state;
    u.parent = parent.map(str::to_string);
    u
}

#[test]
fn fresh_store_is_schema_two_with_empty_run_tables() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.schema_version(), 3);
    assert_eq!(store.runs_for_unit("u1").unwrap(), vec![]);
    assert_eq!(store.decisions(&DecisionFilter::default()).unwrap(), vec![]);
}

#[test]
fn run_round_trip_start_finish_and_order() {
    let store = Store::open_in_memory().unwrap();
    let first = store.start_run(&run("608", "fix", "fixer", 0)).unwrap();
    let second = store.start_run(&run("608", "review", "reviewer", 5)).unwrap();
    let other = store.start_run(&run("609", "fix", "fixer", 6)).unwrap();
    assert!(first < second && second < other);

    let got = store.get_run(first).unwrap().expect("run exists");
    assert_eq!(got.id, first);
    assert_eq!(got.unit, "608");
    assert_eq!(got.attempt, 1);
    assert_eq!(got.lane.as_deref(), Some("fix-1"));
    assert_eq!(got.started, at(0));
    assert_eq!(got.finished, None);
    assert_eq!(got.record, json!({"schema": 1, "unit": "608"}));

    let finished = at(9);
    store
        .finish_run(first, "done", Some("accept"), finished, &json!({"schema": 1, "verdict": "ACCEPT"}))
        .unwrap();
    let got = store.get_run(first).unwrap().unwrap();
    assert_eq!(got.state, "done");
    assert_eq!(got.outcome.as_deref(), Some("accept"));
    assert_eq!(got.finished, Some(finished));
    assert_eq!(got.record, json!({"schema": 1, "verdict": "ACCEPT"}));

    let ids: Vec<i64> = store.runs_for_unit("608").unwrap().iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![first, second]);
    assert_eq!(store.get_run(9999).unwrap(), None);
}

#[test]
fn finish_run_on_missing_id_is_an_error() {
    let store = Store::open_in_memory().unwrap();
    let err = store.finish_run(42, "failed", None, at(1), &json!(null));
    assert!(err.is_err());
}

#[test]
fn run_children_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let parent = store.start_run(&run("608", "fix", "fixer", 0)).unwrap();
    let a = store.start_run(&run("608", "check", "checker", 1)).unwrap();
    let b = store.start_run(&run("608", "check", "checker", 2)).unwrap();
    store
        .add_run_child(&RunChild {
            parent_run: parent,
            child_run: b,
            name: "build".into(),
            mode: "sequential".into(),
            source: "kads".into(),
        })
        .unwrap();
    store
        .add_run_child(&RunChild {
            parent_run: parent,
            child_run: a,
            name: "test".into(),
            mode: "parallel".into(),
            source: "native".into(),
        })
        .unwrap();
    let kids = store.run_children(parent).unwrap();
    assert_eq!(kids.len(), 2);
    assert_eq!(kids[0].child_run, a);
    assert_eq!(kids[0].source, "native");
    assert_eq!(kids[1].name, "build");
    assert!(store.run_children(b).unwrap().is_empty());
    // The pair is unique.
    let dup = RunChild {
        parent_run: parent,
        child_run: a,
        name: "again".into(),
        mode: "parallel".into(),
        source: "native".into(),
    };
    assert!(store.add_run_child(&dup).is_err());
}

#[test]
fn decision_round_trip_and_filters() {
    let store = Store::open_in_memory().unwrap();
    let r = store.start_run(&run("608", "review", "reviewer", 0)).unwrap();
    let id = store.add_decision(&decision("608", "reviewer", Some(r), 1)).unwrap();
    store.add_decision(&decision("608", "dedupe", None, 2)).unwrap();
    store.add_decision(&decision("609", "reviewer", None, 3)).unwrap();

    let all = store.decisions(&DecisionFilter::default()).unwrap();
    assert_eq!(all.len(), 3);
    let first = &all[0];
    assert_eq!(first.id, id);
    assert_eq!(first.run, Some(r));
    assert_eq!(first.input_ids, vec!["q1".to_string(), "q2".to_string()]);
    assert_eq!(first.applied, json!({"dedupe": "keep"}));
    assert!(first.valid && !first.fallback);
    assert_eq!(first.latency_ms, Some(1200));
    assert_eq!(first.cost_usd, Some(0.0042));
    assert_eq!(first.at, at(1));

    let by_unit = store
        .decisions(&DecisionFilter { unit: Some("608".into()), ..Default::default() })
        .unwrap();
    assert_eq!(by_unit.len(), 2);

    let by_role = store
        .decisions(&DecisionFilter { role: Some("reviewer".into()), ..Default::default() })
        .unwrap();
    assert_eq!(by_role.iter().map(|d| d.unit.as_str()).collect::<Vec<_>>(), ["608", "609"]);

    let since = store
        .decisions(&DecisionFilter { since: Some(at(2)), ..Default::default() })
        .unwrap();
    assert_eq!(since.len(), 2);

    // With a limit the newest rows are kept, still in ascending order.
    let newest = store.decisions(&DecisionFilter { limit: Some(2), ..Default::default() }).unwrap();
    assert_eq!(newest.iter().map(|d| d.at).collect::<Vec<_>>(), vec![at(2), at(3)]);
}

#[test]
fn decision_without_latency_or_cost_round_trips_as_none() {
    let store = Store::open_in_memory().unwrap();
    let mut d = decision("608", "reviewer", None, 0);
    d.latency_ms = None;
    d.cost_usd = None;
    d.valid = false;
    d.fallback = true;
    store.add_decision(&d).unwrap();
    let got = &store.decisions(&DecisionFilter::default()).unwrap()[0];
    assert_eq!(got.latency_ms, None);
    assert_eq!(got.cost_usd, None);
    assert!(!got.valid && got.fallback);
}

#[test]
fn channel_records_round_trip_and_link_child() {
    let store = Store::open_in_memory().unwrap();
    let rec = ChannelRecord {
        id: 0,
        channel: "findings".into(),
        producer_unit: "scan-1".into(),
        producer_run: None,
        record: json!({"title": "leak", "file": "a.rs"}),
        child_unit: None,
        at: at(4),
    };
    let id = store.add_channel_record(&rec).unwrap();
    store
        .add_channel_record(&ChannelRecord { channel: "other".into(), ..rec.clone() })
        .unwrap();

    let got = store.channel_records("findings", "scan-1").unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, id);
    assert_eq!(got[0].record, json!({"title": "leak", "file": "a.rs"}));
    assert_eq!(got[0].child_unit, None);
    assert_eq!(got[0].at, at(4));

    store.set_channel_child(id, "scan-1-child-1").unwrap();
    let got = store.channel_records("findings", "scan-1").unwrap();
    assert_eq!(got[0].child_unit.as_deref(), Some("scan-1-child-1"));
    assert!(store.set_channel_child(9999, "x").is_err());
}

#[test]
fn session_token_stores_hash_revokes_and_refuses_duplicates() {
    let store = Store::open_in_memory().unwrap();
    let r = store.start_run(&run("608", "fix", "fixer", 0)).unwrap();
    let tok = SessionToken {
        token_hash: "sha256:deadbeef".into(),
        run: r,
        unit: "608".into(),
        step: "fix".into(),
        role: "fixer".into(),
        agent: "haiku-light".into(),
        expires: at(60),
        revoked: false,
    };
    store.add_session_token(&tok).unwrap();
    assert_eq!(store.session_token("sha256:deadbeef").unwrap(), Some(tok.clone()));
    assert_eq!(store.session_token("sha256:nope").unwrap(), None);

    assert!(store.add_session_token(&tok).is_err(), "hash is the primary key");

    assert!(store.revoke_session_token("sha256:deadbeef").unwrap());
    assert!(!store.revoke_session_token("sha256:nope").unwrap());
    let got = store.session_token("sha256:deadbeef").unwrap().unwrap();
    assert!(got.revoked);
    assert_eq!(got.expires, at(60));
}

#[test]
fn unit_position_columns_round_trip_and_are_queryable() {
    let store = Store::open_in_memory().unwrap();
    let parent = unit_at("scan-1", "scan", Some(StepState::Done), None);
    let child_a = unit_at("scan-1.a", "triage", Some(StepState::Waiting), Some("scan-1"));
    let child_b = unit_at("scan-1.b", "triage", Some(StepState::Pending), Some("scan-1"));
    let mut merged = unit_at("scan-1.c", "triage", Some(StepState::Dropped), Some("scan-1"));
    merged.merged_into = Some("scan-1.a".into());
    let unrelated = unit_at("700", "fix", Some(StepState::Running), None);
    for u in [&parent, &child_a, &child_b, &merged, &unrelated] {
        store.upsert_unit(u).unwrap();
    }

    // The JSON is the source of truth: the whole unit comes back, merged_into included.
    assert_eq!(store.get_unit("scan-1.c").unwrap(), Some(merged.clone()));
    assert_eq!(store.get_unit("scan-1").unwrap().unwrap().step.as_deref(), Some("scan"));

    let kids: Vec<String> =
        store.children_of("scan-1").unwrap().into_iter().map(|u| u.id).collect();
    assert_eq!(kids, vec!["scan-1.a", "scan-1.b", "scan-1.c"]);
    assert!(store.children_of("700").unwrap().is_empty());

    let triage: Vec<String> = store
        .units_at("triage", None)
        .unwrap()
        .into_iter()
        .map(|u| u.id)
        .collect();
    assert_eq!(triage, vec!["scan-1.a", "scan-1.b", "scan-1.c"]);

    let waiting = store.units_at("triage", Some(StepState::Waiting)).unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].id, "scan-1.a");
    assert!(store.units_at("triage", Some(StepState::Held)).unwrap().is_empty());
    assert_eq!(store.units_at("fix", Some(StepState::Running)).unwrap()[0].id, "700");

    // Re-upserting a unit moves its position columns along with its JSON.
    let mut moved = child_b.clone();
    moved.step = Some("fix".into());
    moved.state = Some(StepState::Waiting);
    store.upsert_unit(&moved).unwrap();
    assert!(store.units_at("triage", Some(StepState::Pending)).unwrap().is_empty());
    assert_eq!(store.units_at("fix", Some(StepState::Waiting)).unwrap()[0].id, "scan-1.b");
}

#[test]
fn classic_units_without_position_are_not_found_by_position_queries() {
    let store = Store::open_in_memory().unwrap();
    store.upsert_unit(&Unit::new("608", UnitKind::Port, "Port 608", at(0))).unwrap();
    let got = store.get_unit("608").unwrap().unwrap();
    assert_eq!(got.pipeline, None);
    assert_eq!(got.step, None);
    assert_eq!(got.state, None);
    assert_eq!(got.parent, None);
    assert_eq!(got.merged_into, None);
    assert!(store.units_at("fix", None).unwrap().is_empty());
    assert!(store.children_of("608").unwrap().is_empty());
}

#[test]
fn run_data_survives_a_read_only_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kads.db");
    let id = {
        let store = Store::open(&path).unwrap();
        let id = store.start_run(&run("608", "fix", "fixer", 0)).unwrap();
        store.add_decision(&decision("608", "fixer", Some(id), 1)).unwrap();
        id
    };
    let ro = Store::open_read_only(&path).unwrap();
    assert_eq!(ro.get_run(id).unwrap().unwrap().unit, "608");
    assert_eq!(ro.decisions(&DecisionFilter::default()).unwrap().len(), 1);
    assert!(ro.start_run(&run("608", "fix", "fixer", 2)).is_err());
}
