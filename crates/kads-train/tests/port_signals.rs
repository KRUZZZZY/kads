//! D-151: a port unit ranks as the unit it ports. Live 2026-11-24: 54 CI fixes sat port-pending
//! since 2026-11-19..23 because their ports were queued with urgent and ci off (rank 290 of 2708,
//! band bottom). A port now inherits every ranking signal at creation, and the supervisor backfills
//! the ports queued before that.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_dispatch::rank;
use kads_store::{EventFilter, Store};
use kads_train::port::{backfill_port_signals, queue_port};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap()
}

/// A CI regression unit as the CI job files it: urgent, ci, priority 0, a low Clef rank.
fn ci_parent(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("CI regression: {id}"), t0());
    u.ci = true;
    u.urgent = true;
    u.priority = 0;
    u.status = UnitStatus::Accepted;
    u.branch = Some(format!("fix/{id}"));
    u.data = json!({ "clef_rank": 0.07, "terra": true, "pinned": true });
    u
}

fn plain_parent(id: &str) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("fix {id}"), t0());
    u.priority = 60;
    u.tier = Some("bug".into());
    u.status = UnitStatus::Accepted;
    u.branch = Some(format!("fix/{id}"));
    u
}

/// The live `[ranking]` terms (policy.toml, 2026-11-24).
const POLICY: &str = r#"
[ranking]
terms = [
  { term = "ci", order = "desc" },
  { term = "urgent", order = "desc" },
  { term = "terra", order = "desc" },
  { term = "pinned", order = "desc" },
  { term = "rework", order = "desc" },
  { term = "clef", order = "desc" },
  { term = "priority", order = "asc" },
  { term = "pct", order = "asc" },
  { term = "age", order = "asc" },
]
"#;

fn config() -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("policy.toml".to_string(), POLICY.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

#[test]
fn the_port_of_a_ci_urgent_parent_takes_every_ranking_signal() {
    let mut store = Store::open_in_memory().unwrap();
    let mut parent = ci_parent("ci-512849fa221097db");
    parent.tier = Some("ci-urgent".into());
    store.upsert_unit(&parent).unwrap();

    let pid = queue_port(&mut store, &parent.id, "conflicts with the fix base", "fix", t0()).unwrap();
    let port = store.get_unit(&pid).unwrap().unwrap();
    assert_eq!(port.kind, UnitKind::Port);
    assert!(port.ci, "a CI fix's port is a CI fix");
    assert!(port.urgent);
    assert_eq!(port.priority, 0);
    assert_eq!(port.tier.as_deref(), Some("ci-urgent"), "the ci-urgent tier is kept");
    assert_eq!(port.data["terra"], true);
    assert_eq!(port.data["pinned"], true);
    assert_eq!(port.data["clef_rank"], 0.07);
    assert_eq!(port.data["original"], parent.id.as_str(), "the port's own data is still written");
}

#[test]
fn the_port_of_a_ci_parent_ranks_before_an_older_normal_unit() {
    let mut store = Store::open_in_memory().unwrap();
    let parent = ci_parent("ci-00e6f05f41fa4f1a");
    store.upsert_unit(&parent).unwrap();
    let pid = queue_port(&mut store, &parent.id, "conflict", "fix", t0() + Duration::days(3)).unwrap();
    let port = store.get_unit(&pid).unwrap().unwrap();

    // A week older, priority 0, the highest Clef rank and the easiest: it wins every term after ci.
    let mut older = Unit::new("5440", UnitKind::Bug, "an ordinary bug", t0() - Duration::days(7));
    older.status = UnitStatus::Queued;
    older.priority = 0;
    older.pct = Some(0.0);
    older.data = json!({ "clef_rank": 1.0 });

    let cfg = config();
    let specs = rank::specs(&cfg);
    let mut ranked = [&older, &port];
    ranked.sort_by(|a, b| rank::compare(&specs, &rank::sort_keys(&cfg, &specs, a), &rank::sort_keys(&cfg, &specs, b)));
    assert_eq!(ranked[0].id, pid, "the CI port is the next unit taken");
}

#[test]
fn a_plain_parents_port_is_unchanged() {
    let mut store = Store::open_in_memory().unwrap();
    let parent = plain_parent("4972");
    store.upsert_unit(&parent).unwrap();
    let pid = queue_port(&mut store, &parent.id, "conflict", "fix", t0()).unwrap();
    let port = store.get_unit(&pid).unwrap().unwrap();
    assert!(!port.ci);
    assert!(!port.urgent);
    assert_eq!(port.priority, 60, "the parent's priority, as before D-151");
    assert_eq!(port.tier.as_deref(), Some("bug"));
    for k in ["terra", "pinned", "clef_rank"] {
        assert!(port.data.get(k).is_none(), "{k} is not invented");
    }
}

/// A port as queue_port wrote it before D-151: priority and tier copied, ci and urgent off.
fn old_port(store: &Store, parent: &mut Unit, status: UnitStatus) -> String {
    let pid = format!("{}-port", parent.id);
    let mut port = Unit::new(&pid, UnitKind::Port, format!("Port: {}", parent.title), t0());
    port.status = status;
    port.priority = parent.priority;
    port.tier = parent.tier.clone();
    port.data = json!({ "original": parent.id, "target_base": "fix", "reason": "conflict" });
    store.upsert_unit(&port).unwrap();
    parent.status = UnitStatus::PortPending;
    parent.data["port_unit"] = json!(pid);
    store.upsert_unit(parent).unwrap();
    pid
}

#[test]
fn the_backfill_gives_an_existing_queued_port_its_parents_signals_once() {
    let mut store = Store::open_in_memory().unwrap();
    let mut ci = ci_parent("ci-0b372147c313d00a");
    let ci_port = old_port(&store, &mut ci, UnitStatus::Queued);
    let mut plain = plain_parent("5039");
    let plain_port = old_port(&store, &mut plain, UnitStatus::Queued);
    let mut busy = ci_parent("ci-12f4249981b085d6");
    let busy_port = old_port(&store, &mut busy, UnitStatus::Fixing);
    let before = store.get_unit(&plain_port).unwrap().unwrap();

    let now = t0() + Duration::days(4);
    let fixed = backfill_port_signals(&mut store, now).unwrap();
    assert_eq!(fixed, vec![ci_port.clone()]);

    let port = store.get_unit(&ci_port).unwrap().unwrap();
    assert!(port.ci && port.urgent);
    assert_eq!(port.priority, 0);
    assert_eq!(port.data["clef_rank"], 0.07);
    assert_eq!(port.data["terra"], true);
    assert_eq!(port.data["pinned"], true);
    assert_eq!(port.data["original"], ci.id.as_str(), "the port's other data is kept");
    assert_eq!(port.status, UnitStatus::Queued, "only signals change");

    let after = store.get_unit(&plain_port).unwrap().unwrap();
    assert_eq!((after.ci, after.urgent, after.priority, after.tier.clone()), (before.ci, before.urgent, before.priority, before.tier));
    assert_eq!(after.data, before.data, "a plain parent's port is not touched");
    assert!(!store.get_unit(&busy_port).unwrap().unwrap().ci, "a running port is left to its session");

    let events = store.events(&EventFilter { unit: Some(ci_port.clone()), ..EventFilter::default() }).unwrap();
    let ev = events.iter().find(|e| e.kind == EventKind::Train).expect("one train event");
    assert_eq!(ev.data["backfill"], "port-signals");
    assert!(ev.summary.contains("D-151"), "{}", ev.summary);

    assert!(backfill_port_signals(&mut store, now).unwrap().is_empty(), "idempotent");
}
