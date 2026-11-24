//! D-162: the `infra_hold` gate. An infrastructure hold (the rest on `INFRA_REST_TARGET`) stops every
//! lane's new starts, whatever its account or provider, until it ends; `kads why` names it.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::{Rest, Unit, INFRA_REST_TARGET};
use kads_dispatch::engine::evaluate;
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;

fn config() -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert(
        "providers.toml".to_string(),
        "[[provider]]\nname = \"op\"\nadapter = \"opencode\"\n\n[[model]]\nid = \"m1\"\nprovider = \"op\"\nfamily = \"f\"\n\n[[provider]]\nname = \"op2\"\nadapter = \"opencode\"\n\n[[model]]\nid = \"m2\"\nprovider = \"op2\"\nfamily = \"g\"\n".to_string(),
    );
    sources.insert(
        "lanes.toml".to_string(),
        "[[lane]]\nname = \"a\"\nrole = \"fix\"\nkind = \"any\"\nrunner = { model = \"m1\" }\n\n[[lane]]\nname = \"b\"\nrole = \"fix\"\nkind = \"any\"\nrunner = { model = \"m2\" }\n".to_string(),
    );
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 24, 23, 30, 0).unwrap()
}

fn world(rests: Vec<Rest>) -> World {
    let units: Vec<Unit> = (1..=2)
        .map(|i| {
            let mut u = Unit::new(format!("U{i}"), UnitKind::Bug, format!("bug {i}"), now() - Duration::hours(1));
            u.status = UnitStatus::Queued;
            u
        })
        .collect();
    World {
        now: now(),
        units: units.into(),
        running: Vec::new(),
        quota: QuotaView::default(),
        rests,
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn infra_rest(until: DateTime<Utc>) -> Rest {
    Rest { target: INFRA_REST_TARGET.to_string(), until, reason: "infrastructure: disk full (U9); new starts wait 10 min".to_string() }
}

#[test]
fn an_infra_hold_stops_every_lane_and_says_why() {
    let cfg = config();
    let plan = evaluate(&cfg, &world(vec![infra_rest(now() + Duration::minutes(10))]));
    assert!(plan.starts.is_empty());
    for lane in ["a", "b"] {
        let r = plan.results.iter().find(|r| r.lane == lane).unwrap();
        assert!(!r.passed);
        assert_eq!(r.gate, "infra_hold", "{}", r.reason);
        assert!(r.reason.contains("disk full"), "{}", r.reason);
        assert_eq!(r.until, Some(now() + Duration::minutes(10)));
    }
}

#[test]
fn an_ended_infra_hold_lets_lanes_start() {
    let cfg = config();
    let plan = evaluate(&cfg, &world(vec![infra_rest(now() - Duration::minutes(1))]));
    assert_eq!(plan.starts.len(), 2, "{:?}", plan.results);
}
