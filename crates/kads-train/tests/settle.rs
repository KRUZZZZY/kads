//! D-118: the automatic exits of `waiting` and `port-pending` (autopilot `settle_plan`).

use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_store::Store;
use kads_train::autopilot::settle_plan;
use kads_train::run_autopilot;
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap()
}

fn unit(id: &str, status: UnitStatus) -> Unit {
    let mut u = Unit::new(id, UnitKind::Feature, id, t0());
    u.status = status;
    u
}

fn units() -> Vec<Unit> {
    let mut out = vec![
        unit("dep-done", UnitStatus::Integrated),
        unit("dep-open", UnitStatus::Accepted),
        unit("s.1", UnitStatus::Integrated),
        unit("s.2", UnitStatus::Integrated),
        unit("t.1", UnitStatus::Integrated),
        unit("t.2", UnitStatus::Queued),
        unit("port-done", UnitStatus::Integrated),
        unit("port-open", UnitStatus::Queued),
    ];
    let mut w = unit("w-met", UnitStatus::Waiting);
    w.depends_on = vec!["dep-done".into(), "s".into()];
    out.push(w);
    let mut w = unit("w-open", UnitStatus::Waiting);
    w.depends_on = vec!["dep-done".into(), "dep-open".into()];
    out.push(w);
    let mut w = unit("w-missing", UnitStatus::Waiting);
    w.depends_on = vec!["nowhere".into()];
    out.push(w);
    // A split parent with every stage merged (and a dependency of w-met through its stages).
    let mut s = unit("s", UnitStatus::Waiting);
    s.data = json!({"split_into": ["s.1", "s.2"]});
    s.depends_on = vec!["dep-open".into()];
    out.push(s);
    let mut t = unit("t", UnitStatus::Waiting);
    t.data = json!({"split_into": ["t.1", "t.2"]});
    out.push(t);
    out.push(unit("w-nothing", UnitStatus::Waiting));
    let mut p = unit("p-done", UnitStatus::PortPending);
    p.data = json!({"port_unit": "port-done"});
    out.push(p);
    let mut p = unit("p-open", UnitStatus::PortPending);
    p.data = json!({"port_unit": "port-open"});
    out.push(p);
    out
}

#[test]
fn each_waiting_state_leaves_when_what_it_waits_for_is_done() {
    let plan = settle_plan(&units());
    let moves: Vec<(&str, UnitStatus, &str)> = plan.iter().map(|s| (s.unit.as_str(), s.to, s.rule)).collect();
    assert_eq!(
        moves,
        vec![
            ("w-met", UnitStatus::Queued, "deps-met"),
            ("s", UnitStatus::Integrated, "split-done"),
            ("p-done", UnitStatus::Integrated, "ported"),
        ]
    );
}

#[test]
fn autopilot_applies_the_plan_once() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let cfg = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("{e:?}"));
    let mut store = Store::open_in_memory().unwrap();
    for u in units() {
        store.upsert_unit(&u).unwrap();
    }
    let base = || Some("base".to_string());
    let first = run_autopilot(&mut store, &cfg, t0(), &base, false).unwrap();
    let mut settled = first.settled.clone();
    settled.sort();
    assert_eq!(settled, vec!["p-done", "s", "w-met"]);
    assert_eq!(store.get_unit("w-met").unwrap().unwrap().status, UnitStatus::Queued);
    assert_eq!(store.get_unit("s").unwrap().unwrap().status, UnitStatus::Integrated);
    assert_eq!(store.get_unit("w-nothing").unwrap().unwrap().status, UnitStatus::Waiting);
    let second = run_autopilot(&mut store, &cfg, t0(), &base, false).unwrap();
    assert!(second.settled.is_empty(), "{:?}", second.settled);
}
