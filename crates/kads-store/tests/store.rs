use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::model::{
    BlockKind, EventKind, LaneRole, PacketVerdict, UnitKind, UnitStatus, Verdict, WindowKind,
};
use kads_core::records::{
    AcceptedRow, AccountBlock, EventRecord, GateResult, QuotaSample, Rest, SessionRecord, Unit,
};
use kads_store::{EventFilter, Store, StoreError};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn at(min: i64) -> DateTime<Utc> {
    t0() + Duration::minutes(min)
}

fn event(kind: EventKind, lane: Option<&str>, unit: Option<&str>, min: i64) -> EventRecord {
    let mut e = EventRecord::new(kind, "test", format!("event at {min}")).at(at(min));
    if let Some(l) = lane {
        e = e.lane(l);
    }
    if let Some(u) = unit {
        e = e.unit(u);
    }
    e
}

fn gate(lane: &str, n: i64) -> GateResult {
    GateResult {
        lane: lane.to_string(),
        gate: "start".to_string(),
        passed: true,
        reason: format!("tick {n}"),
        until: None,
        evidence: json!({"n": n}),
        fix_hint: String::new(),
        unit: Some(format!("u{n}")),
        account: None,
    }
}

#[test]
fn migrate_twice_on_same_file_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("kads.db");
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version(), 3);
        let mode: String = store
            .conn()
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        store.append_event(&event(EventKind::Operator, None, None, 0)).unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version(), 3);
    // Re-running migrations must not touch existing rows.
    assert_eq!(store.events(&EventFilter::default()).unwrap().len(), 1);
}

#[test]
fn append_and_filter_events() {
    let store = Store::open_in_memory().unwrap();
    let mut first = event(EventKind::Dispatch, Some("fix-a"), Some("u1"), 0);
    first.id = 999; // must be ignored
    first.account = Some("acct-1".into());
    first.data = json!({"model": "m1"});
    let id0 = store.append_event(&first).unwrap();
    assert_ne!(id0, 999);
    store.append_event(&event(EventKind::Gate, Some("fix-b"), None, 1)).unwrap();
    store.append_event(&event(EventKind::Dispatch, Some("fix-a"), Some("u2"), 2)).unwrap();
    store.append_event(&event(EventKind::Verdict, Some("fix-a"), Some("u1"), 3)).unwrap();
    store.append_event(&event(EventKind::Dispatch, Some("fix-b"), Some("u3"), 4)).unwrap();

    let all = store.events(&EventFilter::default()).unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.windows(2).all(|w| w[0].id < w[1].id));
    assert_eq!(all[0].id, id0);
    assert_eq!(all[0].account.as_deref(), Some("acct-1"));
    assert_eq!(all[0].data, json!({"model": "m1"}));
    assert_eq!(all[0].at, at(0));
    assert_eq!(all[0].kind, EventKind::Dispatch);

    let lane_a = store
        .events(&EventFilter { lane: Some("fix-a".into()), ..Default::default() })
        .unwrap();
    assert_eq!(lane_a.len(), 3);

    let unit_u1 = store
        .events(&EventFilter { unit: Some("u1".into()), ..Default::default() })
        .unwrap();
    assert_eq!(unit_u1.len(), 2);

    let dispatches = store
        .events(&EventFilter { kind: Some(EventKind::Dispatch), ..Default::default() })
        .unwrap();
    assert_eq!(dispatches.len(), 3);

    // since inclusive, until exclusive
    let window = store
        .events(&EventFilter { since: Some(at(2)), until: Some(at(4)), ..Default::default() })
        .unwrap();
    let mins: Vec<_> = window.iter().map(|e| e.at).collect();
    assert_eq!(mins, vec![at(2), at(3)]);

    // limit keeps the newest rows, still ascending
    let newest2 = store.events(&EventFilter { limit: Some(2), ..Default::default() }).unwrap();
    assert_eq!(newest2.iter().map(|e| e.at).collect::<Vec<_>>(), vec![at(3), at(4)]);

    let newest_lane_a = store
        .events(&EventFilter {
            lane: Some("fix-a".into()),
            limit: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(newest_lane_a.len(), 1);
    assert_eq!(newest_lane_a[0].at, at(3));
}

#[test]
fn events_are_append_only() {
    let store = Store::open_in_memory().unwrap();
    store.append_event(&event(EventKind::Operator, None, None, 0)).unwrap();

    let upd = store.conn().execute("UPDATE events SET summary = 'changed'", []);
    let err = upd.expect_err("UPDATE on events must fail");
    assert!(err.to_string().contains("append-only"), "{err}");

    let del = store.conn().execute("DELETE FROM events", []);
    let err = del.expect_err("DELETE on events must fail");
    assert!(err.to_string().contains("append-only"), "{err}");

    assert_eq!(store.events(&EventFilter::default()).unwrap().len(), 1);
}

fn sample_unit(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Port, format!("Port {id}"), at(0));
    u.status = UnitStatus::Rework;
    u.tier = Some("T2".into());
    u.lane = Some("fix-1".into());
    u.priority = 3;
    u.urgent = true;
    u.depends_on = vec!["607".into()];
    u.packet_verdict = Some(PacketVerdict::Ready);
    u.data = json!({"batch": "b1", "acceptance": ["x", "y"]});
    u
}

#[test]
fn unit_round_trip_upsert_list_and_counts() {
    let store = Store::open_in_memory().unwrap();
    let u = sample_unit("608-port3");
    store.upsert_unit(&u).unwrap();
    assert_eq!(store.get_unit("608-port3").unwrap(), Some(u.clone()));
    assert_eq!(store.get_unit("nope").unwrap(), None);

    let other = Unit::new("609", UnitKind::Bug, "Bug 609", at(1));
    store.upsert_unit(&other).unwrap();
    assert_eq!(store.list_units().unwrap(), vec![u.clone(), other.clone()]);

    // Upsert replaces, not duplicates.
    let mut changed = u.clone();
    changed.urgent = false;
    store.upsert_unit(&changed).unwrap();
    assert_eq!(store.list_units().unwrap().len(), 2);
    assert_eq!(store.get_unit("608-port3").unwrap(), Some(changed.clone()));

    let rework = store.units_with_status(&[UnitStatus::Rework]).unwrap();
    assert_eq!(rework, vec![changed]);
    assert!(store.units_with_status(&[]).unwrap().is_empty());
    assert!(store.units_with_status(&[UnitStatus::Held]).unwrap().is_empty());

    let counts = store.count_by_status().unwrap();
    assert_eq!(counts, vec![(UnitStatus::Queued, 1), (UnitStatus::Rework, 1)]);
}

#[test]
fn set_status_updates_unit_and_writes_event() {
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&Unit::new("u1", UnitKind::Bug, "t", at(0))).unwrap();
    store.set_status("u1", UnitStatus::Fixing, "picked", "fix-1", at(5)).unwrap();

    let u = store.get_unit("u1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Fixing);
    assert_eq!(u.status_reason, "picked");
    assert_eq!(u.status_since, at(5));
    assert_eq!(u.updated_at, at(5));

    let evs = store
        .events(&EventFilter { unit: Some("u1".into()), ..Default::default() })
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].kind, EventKind::UnitStatus);
    assert_eq!(evs[0].actor, "fix-1");
    assert_eq!(evs[0].at, at(5));
    assert_eq!(evs[0].summary, "queued -> fixing: picked");
    assert_eq!(
        evs[0].data,
        json!({"from": "queued", "to": "fixing", "reason": "picked"})
    );

    let err = store.set_status("missing", UnitStatus::Fixing, "", "x", at(6)).unwrap_err();
    assert!(matches!(err, StoreError::Other(_)), "{err}");
}

#[test]
fn claim_unit_succeeds_once() {
    let mut store = Store::open_in_memory().unwrap();
    store.upsert_unit(&Unit::new("u1", UnitKind::Bug, "t", at(0))).unwrap();
    let from = [UnitStatus::Queued, UnitStatus::Retry];

    assert!(store.claim_unit("u1", "fix-a", &from, UnitStatus::Fixing, at(1)).unwrap());
    let u = store.get_unit("u1").unwrap().unwrap();
    assert_eq!(u.status, UnitStatus::Fixing);
    assert_eq!(u.lane.as_deref(), Some("fix-a"));

    // Second claim with the same `from`: the unit is now Fixing, so nothing changes.
    assert!(!store.claim_unit("u1", "fix-b", &from, UnitStatus::Fixing, at(2)).unwrap());
    let u = store.get_unit("u1").unwrap().unwrap();
    assert_eq!(u.lane.as_deref(), Some("fix-a"));
    assert_eq!(u.status_since, at(1));

    // Exactly one claim event was written.
    let evs = store
        .events(&EventFilter { unit: Some("u1".into()), ..Default::default() })
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].kind, EventKind::UnitStatus);
}

#[test]
fn latest_samples_returns_newest_per_window() {
    let store = Store::open_in_memory().unwrap();
    let sample = |account: &str, window: WindowKind, pct: f64, min: i64| QuotaSample {
        account: account.to_string(),
        window,
        used_pct: pct,
        resets_at: None,
        observed_at: at(min),
        source: "probe".to_string(),
    };
    store.insert_sample(&sample("A", WindowKind::FiveHour, 10.0, 5)).unwrap();
    // Inserted later but observed earlier: must not win.
    store.insert_sample(&sample("A", WindowKind::FiveHour, 40.0, 1)).unwrap();
    let mut weekly = sample("A", WindowKind::Weekly, 70.0, 2);
    weekly.resets_at = Some(at(600));
    store.insert_sample(&weekly).unwrap();
    store.insert_sample(&sample("B", WindowKind::FiveHour, 1.0, 0)).unwrap();

    let latest = store.latest_samples().unwrap();
    assert_eq!(latest.len(), 3);
    let find = |a: &str, w: WindowKind| {
        latest.iter().find(|s| s.account == a && s.window == w).unwrap().clone()
    };
    let a5 = find("A", WindowKind::FiveHour);
    assert_eq!(a5.used_pct, 10.0);
    assert_eq!(a5.observed_at, at(5));
    let aw = find("A", WindowKind::Weekly);
    assert_eq!(aw.used_pct, 70.0);
    assert_eq!(aw.resets_at, Some(at(600)));
    assert_eq!(find("B", WindowKind::FiveHour).used_pct, 1.0);
}

#[test]
fn set_and_clear_blocks_per_window() {
    let store = Store::open_in_memory().unwrap();
    let block = |kind: BlockKind, window: Option<WindowKind>, reason: &str, min: i64| AccountBlock {
        account: "A".to_string(),
        kind,
        window,
        until: Some(at(min + 30)),
        reason: reason.to_string(),
        source: "usage_monitor".to_string(),
        set_at: at(min),
    };
    store.set_block(&block(BlockKind::Brake, None, "first", 0)).unwrap();
    store.set_block(&block(BlockKind::Limit, Some(WindowKind::FiveHour), "limit", 1)).unwrap();
    assert_eq!(store.blocks().unwrap().len(), 2);

    // Same key updates in place.
    store.set_block(&block(BlockKind::Brake, None, "second", 2)).unwrap();
    let blocks = store.blocks().unwrap();
    assert_eq!(blocks.len(), 2);
    let brake = blocks.iter().find(|b| b.kind == BlockKind::Brake).unwrap();
    assert_eq!(brake.reason, "second");
    assert_eq!(brake.window, None);
    assert_eq!(brake.until, Some(at(32)));
    let limit = blocks.iter().find(|b| b.kind == BlockKind::Limit).unwrap();
    assert_eq!(limit.window, Some(WindowKind::FiveHour));

    // Window-less clear does not touch the windowed block of the same kind.
    assert!(!store.clear_block("A", BlockKind::Limit, None).unwrap());
    assert!(store.clear_block("A", BlockKind::Limit, Some(WindowKind::FiveHour)).unwrap());
    assert!(!store.clear_block("A", BlockKind::Limit, Some(WindowKind::FiveHour)).unwrap());
    assert!(store.clear_block("A", BlockKind::Brake, None).unwrap());
    assert!(store.blocks().unwrap().is_empty());
}

#[test]
fn set_rest_keeps_the_later_until() {
    let store = Store::open_in_memory().unwrap();
    let rest = |until_min: i64, reason: &str| Rest {
        target: "provider:zen".to_string(),
        until: at(until_min),
        reason: reason.to_string(),
    };
    store.set_rest(&rest(10, "first")).unwrap();
    store.set_rest(&rest(5, "earlier")).unwrap();
    let r = store.rests().unwrap();
    assert_eq!(r, vec![rest(10, "first")]);

    store.set_rest(&rest(20, "later")).unwrap();
    assert_eq!(store.rests().unwrap(), vec![rest(20, "later")]);

    assert!(store.clear_rest("provider:zen").unwrap());
    assert!(!store.clear_rest("provider:zen").unwrap());
    assert!(store.rests().unwrap().is_empty());
}

#[test]
fn record_tick_keeps_last_500_ticks() {
    let mut store = Store::open_in_memory().unwrap();
    let mut last = 0;
    for n in 1..=502 {
        last = store.record_tick(at(n), &[gate("fix-a", n), gate("fix-b", n)]).unwrap();
        assert_eq!(last, n);
    }
    assert_eq!(last, 502);

    let (tick, when, gates) = store.last_tick().unwrap().expect("a tick exists");
    assert_eq!(tick, 502);
    assert_eq!(when, at(502));
    assert_eq!(gates, vec![gate("fix-a", 502), gate("fix-b", 502)]);

    let count = |sql: &str| -> i64 { store.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(count("SELECT COUNT(*) FROM gate_results WHERE tick = 1"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM gate_results WHERE tick = 2"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM gate_results WHERE tick = 3"), 2);
    assert_eq!(count("SELECT COUNT(DISTINCT tick) FROM gate_results"), 500);
}

#[test]
fn last_tick_is_none_when_empty() {
    let mut store = Store::open_in_memory().unwrap();
    assert!(store.last_tick().unwrap().is_none());
    assert_eq!(store.record_tick(at(0), &[]).unwrap(), 1);
    // An empty tick stores no rows, so the next tick reuses its number (documented).
    assert!(store.last_tick().unwrap().is_none());
}

#[test]
fn kv_round_trip() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.kv_get("k").unwrap(), None);
    store.kv_set("k", "v1", at(0)).unwrap();
    assert_eq!(store.kv_get("k").unwrap().as_deref(), Some("v1"));
    store.kv_set("k", "v2", at(1)).unwrap();
    assert_eq!(store.kv_get("k").unwrap().as_deref(), Some("v2"));
    store.kv_delete("k").unwrap();
    assert_eq!(store.kv_get("k").unwrap(), None);
}

#[test]
fn control_requests_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let a = store.request_control("pause", at(0)).unwrap();
    let b = store.request_control("resume", at(1)).unwrap();
    assert_eq!(store.pending_control().unwrap(), vec![(a, "pause".into()), (b, "resume".into())]);
    store.mark_control_done(a, at(2)).unwrap();
    assert_eq!(store.pending_control().unwrap(), vec![(b, "resume".into())]);
    assert!(store.mark_control_done(12345, at(3)).is_err());
}

#[test]
fn sessions_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let mut rec = SessionRecord {
        id: 0,
        unit: "u1".into(),
        lane: "fix-1".into(),
        role: LaneRole::Fix,
        purpose: "implementation".into(),
        account: Some("acct".into()),
        model: "m".into(),
        adapter: "adapter".into(),
        started: at(0),
        finished: None,
        state: "running".into(),
        rc: None,
        run_dir: Some("/run/x".into()),
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: Some(4242),
        detail: String::new(),
    };
    let id = store.start_session(&rec).unwrap();
    rec.id = id;
    assert_eq!(store.running_sessions().unwrap(), vec![rec.clone()]);

    store
        .finish_session(id, "done", Some(0), at(5), Some(0.25), Some(1000), Some(200), "ok")
        .unwrap();
    assert!(store.running_sessions().unwrap().is_empty());

    rec.state = "done".into();
    rec.rc = Some(0);
    rec.finished = Some(at(5));
    rec.cost_usd = Some(0.25);
    rec.input_tokens = Some(1000);
    rec.output_tokens = Some(200);
    rec.detail = "ok".into();
    assert_eq!(store.sessions_for_unit("u1").unwrap(), vec![rec.clone()]);
    // started is at(0): since is inclusive, so at(0) matches and at(1) does not.
    assert_eq!(store.sessions_since(at(0)).unwrap(), vec![rec.clone()]);
    assert!(store.sessions_since(at(1)).unwrap().is_empty());
    assert!(store.sessions_for_unit("other").unwrap().is_empty());

    assert!(store
        .finish_session(999, "done", None, at(5), None, None, None, "")
        .is_err());
}

#[test]
fn accepted_rows_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let a = AcceptedRow {
        unit: "608".into(),
        branch: "bugs/608".into(),
        head: "0123456789abcdef".into(),
        verdict: Verdict::AcceptFixed,
        title: "Fix thing".into(),
        reviewer: "luna".into(),
        kind: UnitKind::Bug,
        ci: true,
        at: at(3),
        batch_of: Some("609".into()),
    };
    let b = AcceptedRow { unit: "610".into(), verdict: Verdict::Confirm, batch_of: None, ci: false, ..a.clone() };
    assert!(store.add_accepted(&a).unwrap() > 0);
    store.add_accepted(&b).unwrap();
    assert_eq!(store.accepted_rows().unwrap(), vec![a, b]);
}

#[test]
fn lane_runtime_counts_dispatches() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.lane_runtime("fix-1").unwrap(), None);
    store.note_dispatch("fix-1", at(1)).unwrap();
    store.note_dispatch("fix-1", at(2)).unwrap();
    assert_eq!(store.lane_runtime("fix-1").unwrap(), Some((Some(at(2)), 2)));
    assert_eq!(store.lane_runtime("fix-2").unwrap(), None);
}

// ---- D-51: a status write moves a pipeline unit's position with the status ----

fn classic_map() -> kads_core::config::pipeline::StatusMap {
    let (_, pipeline) = kads_core::config::classic_roles_and_pipeline();
    kads_core::config::pipeline::StatusMap::from_map(&pipeline.status_map).unwrap()
}

#[test]
fn set_status_synced_moves_a_pipeline_unit_and_leaves_a_classic_unit_alone() {
    use kads_core::model::StepState;
    let map = classic_map();
    let mut store = Store::open_in_memory().unwrap();

    let mut pipe = sample_unit("p1");
    pipe.pipeline = Some("classic".to_string());
    pipe.step = Some("fix".to_string());
    pipe.state = Some(StepState::Waiting);
    store.upsert_unit(&pipe).unwrap();
    store
        .set_status_synced("p1", UnitStatus::InQa, "implemented", "fix", at(5), &map)
        .unwrap();
    let got = store.get_unit("p1").unwrap().unwrap();
    assert_eq!((got.step.as_deref(), got.state), (Some("review"), Some(StepState::Waiting)));
    assert_eq!(got.status, UnitStatus::InQa);
    let ev = store.events(&EventFilter { unit: Some("p1".into()), ..Default::default() }).unwrap();
    let last = ev.last().unwrap();
    assert_eq!(last.data["step"], "review");
    assert_eq!(last.data["state"], "waiting");

    // A status the map does not name keeps the step and holds the unit. Under the classic map
    // `budget-exhausted` is `hold:held`, so a smaller map that names only `in-qa` is used here.
    let only_qa = kads_core::config::pipeline::StatusMap::from_map(
        &[("in-qa".to_string(), "review:waiting".to_string())].into_iter().collect(),
    )
    .unwrap();
    store
        .set_status_synced("p1", UnitStatus::Exhausted, "budget spent", "fix", at(6), &only_qa)
        .unwrap();
    let got = store.get_unit("p1").unwrap().unwrap();
    assert_eq!((got.step.as_deref(), got.state), (Some("review"), Some(StepState::Held)));
    // Under the classic map the same status is a hold, and the step becomes `hold`.
    store
        .set_status_synced("p1", UnitStatus::Exhausted, "budget spent", "fix", at(6), &map)
        .unwrap();
    let got = store.get_unit("p1").unwrap().unwrap();
    assert_eq!((got.step.as_deref(), got.state), (Some("hold"), Some(StepState::Held)));

    // A classic unit has no step: nothing moves, and the event carries no position.
    store.upsert_unit(&sample_unit("c1")).unwrap();
    store.set_status_synced("c1", UnitStatus::InQa, "x", "fix", at(7), &map).unwrap();
    let got = store.get_unit("c1").unwrap().unwrap();
    assert_eq!((got.step, got.state), (None, None));
    let ev = store.events(&EventFilter { unit: Some("c1".into()), ..Default::default() }).unwrap();
    assert!(ev.last().unwrap().data.get("step").is_none());
}

#[test]
fn claim_unit_synced_moves_the_position_in_the_same_write() {
    use kads_core::model::StepState;
    let map = classic_map();
    let mut store = Store::open_in_memory().unwrap();
    let mut pipe = sample_unit("p2");
    pipe.status = UnitStatus::Queued;
    pipe.lane = None;
    pipe.pipeline = Some("classic".to_string());
    pipe.step = Some("fix".to_string());
    pipe.state = Some(StepState::Waiting);
    store.upsert_unit(&pipe).unwrap();
    let won = store
        .claim_unit_synced("p2", "fix-1", &[UnitStatus::Queued], UnitStatus::Fixing, at(1), &map)
        .unwrap();
    assert!(won);
    let got = store.get_unit("p2").unwrap().unwrap();
    assert_eq!((got.step.as_deref(), got.state), (Some("fix"), Some(StepState::Running)));
    assert_eq!(got.lane.as_deref(), Some("fix-1"));
    // A second claim of the same status loses and changes nothing.
    let again = store
        .claim_unit_synced("p2", "fix-2", &[UnitStatus::Queued], UnitStatus::Fixing, at(2), &map)
        .unwrap();
    assert!(!again);
    assert_eq!(store.get_unit("p2").unwrap().unwrap().lane.as_deref(), Some("fix-1"));
}

/// D-98: a limit block with neither a window nor an end would never clear. The store gives it a
/// short end and logs a warning instead of keeping it forever.
#[test]
fn a_limit_block_with_no_window_and_no_end_gets_a_short_end_and_a_warning() {
    let store = Store::open_in_memory().unwrap();
    store
        .set_block(&AccountBlock {
            account: "personal".into(),
            kind: BlockKind::Limit,
            window: None,
            until: None,
            reason: "API error 429: rate limited".into(),
            source: "fix".into(),
            set_at: t0(),
        })
        .unwrap();
    let blocks = store.blocks().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].until, Some(t0() + Duration::seconds(kads_store::ENDLESS_LIMIT_DEFAULT_S)));
    let ev = store.events(&EventFilter { kind: Some(EventKind::Limit), ..Default::default() }).unwrap();
    assert!(ev.iter().any(|e| e.summary.starts_with("warning:") && e.account.as_deref() == Some("personal")), "{ev:?}");

    // A manual block may still have no end; only limits are guarded.
    store
        .set_block(&AccountBlock {
            account: "work".into(),
            kind: BlockKind::Manual,
            window: None,
            until: None,
            reason: "operator".into(),
            source: "operator".into(),
            set_at: t0(),
        })
        .unwrap();
    assert!(store.blocks().unwrap().iter().any(|b| b.account == "work" && b.until.is_none()));
}
