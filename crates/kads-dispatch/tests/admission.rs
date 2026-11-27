//! Memory-budget admission and band fairness (WP-A, D-135..D-137): the memory, pressure and disk
//! budget, learned reserves, per-account caps, the safety ceiling, band floors, the deficit order,
//! the outside ceiling for CI and port lanes, overflow lanes last, and the P0-2 gate order.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::{GateResult, Rest, SessionRecord, Unit};
use kads_dispatch::admission;
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::explain::{render_slots, render_why};
use kads_dispatch::world::{MemPeak, Resources, World};
use kads_quota::QuotaView;

const PROVIDERS: &str = "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m1\"\nprovider = \"fakep\"\n\n[[model]]\nid = \"m2\"\nprovider = \"fakep\"\n";

const ACCOUNTS: &str = "[[account]]\nname = \"personal\"\nprovider = \"fakep\"\n\n[[account]]\nname = \"work\"\nprovider = \"fakep\"\n";

/// Admission on, the slice pinned at 16 GB, build pool 9 GB: a cgroup budget of 7 GB, which holds
/// four default fix sessions (1.5 GB each). PSI 5%, floors from the table.
const ADMISSION: &str = "[admission]\nenabled = true\nslice_high_gb = 16.0\nbuild_pool_gb = 9.0\ntrain_gb = 6.0\nram_floor_gb = 6.0\ndisk_floor_gb = 40.0\nreview_floor = 0\n";

const BANDS: &str = "\n[queue]\nmode = \"single\"\n\n[bands]\ndefault = \"medium\"\n\n[[band]]\nname = \"bottom\"\nbelow = 0.35\n\n[[band]]\nname = \"medium\"\nbelow = 0.65\n\n[[band]]\nname = \"top\"\nkinds = [\"ci\"]\n";

/// `ADMISSION` with some keys replaced or added (`"key = value"` lines).
fn adm(over: &[&str]) -> String {
    let mut lines: Vec<String> = ADMISSION.lines().map(str::to_string).collect();
    for o in over {
        let key = o.split('=').next().unwrap().trim();
        match lines.iter().position(|l| l.split('=').next().unwrap().trim() == key) {
            Some(i) => lines[i] = (*o).to_string(),
            None => lines.push((*o).to_string()),
        }
    }
    lines.join("\n") + "\n"
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap()
}

fn config(lanes: &str, policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("lanes.toml".to_string(), lanes.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn res(ram: f64) -> Resources {
    Resources {
        ram_avail_gb: Some(ram),
        disk_free_gb: Some(500.0),
        gaming: false,
        psi_some_avg60: Some(0.5),
        slice_high_gb: None,
        slice_anon_gb: None,
        btrfs: None,
        network: None,
    }
}

fn world(units: Vec<Unit>, running: Vec<SessionRecord>) -> World {
    World {
        now: now(),
        units: units.into(),
        running,
        quota: QuotaView::default(),
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: res(64.0),
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn bug(id: &str, pct: f64) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - Duration::hours(1));
    u.status = UnitStatus::Queued;
    u.pct = Some(pct);
    u
}

fn bugs(n: usize, pct: f64) -> Vec<Unit> {
    (0..n).map(|i| bug(&format!("B{i}-{pct}"), pct)).collect()
}

fn session(id: i64, lane: &str, account: Option<&str>) -> SessionRecord {
    SessionRecord {
        id,
        unit: format!("R{id}"),
        lane: lane.to_string(),
        role: LaneRole::Fix,
        purpose: "implementation".to_string(),
        account: account.map(str::to_string),
        model: "m1".to_string(),
        adapter: "fake".to_string(),
        started: now() - Duration::minutes(10),
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: None,
        detail: String::new(),
    }
}

fn lane(name: &str, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrunner = {{ model = \"m1\" }}\nmax_open = 0\ncost_rank = 1\n{extra}\n")
}

fn result<'a>(plan: &'a Plan, lane: &str) -> &'a GateResult {
    plan.results.iter().find(|r| r.lane == lane).unwrap_or_else(|| panic!("no result for {lane}"))
}

fn started(plan: &Plan) -> Vec<String> {
    let mut v: Vec<String> = plan.starts.iter().map(|s| s.lane.clone()).collect();
    v.sort();
    v
}

fn peak(lane: &str, model: &str, gb: f64, hours_ago: i64) -> MemPeak {
    MemPeak { lane: lane.into(), model: model.into(), role: LaneRole::Fix, started: now() - Duration::hours(hours_ago), peak_gb: gb }
}

// ---- the memory budget ----------------------------------------------------------------------

#[test]
fn the_budget_admits_while_the_reserves_fit_and_names_the_math_when_they_do_not() {
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 20\n{ADMISSION}"));
    let three: Vec<SessionRecord> = (1..=3).map(|i| session(i, "fix", None)).collect();
    let plan = evaluate(&c, &world(bugs(3, 0.5), three));
    assert_eq!(started(&plan), vec!["fix"], "3 x 1.5 + 1.5 = 6.0 <= 7.0");

    let four: Vec<SessionRecord> = (1..=4).map(|i| session(i, "fix", None)).collect();
    let plan = evaluate(&c, &world(bugs(3, 0.5), four));
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "memory_budget", "{}", r.reason);
    assert!(r.reason.contains("reserved 6.0 GB (4 running)"), "{}", r.reason);
    assert!(r.reason.contains("= 7.5 GB > budget min(slice MemoryHigh 16.0 GB (configured) − build pool 9.0 GB = 7.0 GB"), "{}", r.reason);
    assert!(r.reason.contains("default fix 1.5 GB"), "{}", r.reason);
}

#[test]
fn the_host_bound_counts_what_the_running_sessions_already_hold_once() {
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 20\n{ADMISSION}"));
    let two: Vec<SessionRecord> = (1..=2).map(|i| session(i, "fix", None)).collect();
    // MemAvailable 8.5 − floor 6 = 2.5. The two running reserve 3.0; the slice says they hold 2.0
    // of it already, so the host budget is 2.5 + 2.0 = 4.5 and 3.0 + 1.5 = 4.5 fits.
    let mut w = world(bugs(2, 0.5), two.clone());
    w.resources = Resources { slice_anon_gb: Some(2.0), ..res(8.5) };
    assert_eq!(started(&evaluate(&c, &w)), vec!["fix"]);
    // Without the slice reading nothing is assumed resident: 2.5 < 4.5, refused.
    let mut w = world(bugs(2, 0.5), two);
    w.resources = res(8.5);
    let plan = evaluate(&c, &w);
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "memory_budget", "{}", r.reason);
    assert!(r.reason.contains("MemAvailable 8.5 GB − floor 6.0 GB + resident 0.0 GB = 2.5 GB"), "{}", r.reason);
}

#[test]
fn unreadable_ram_fails_closed_and_a_train_takes_its_reserve() {
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 20\n{ADMISSION}"));
    let mut w = world(bugs(1, 0.5), Vec::new());
    w.resources.ram_avail_gb = None;
    let plan = evaluate(&c, &w);
    assert_eq!(result(&plan, "fix").gate, "memory_budget");
    assert!(result(&plan, "fix").reason.contains("fails closed"));

    // A train reserves host RAM, not the sessions slice (it builds in kads-zene.service, D-142):
    // slice 16 − 9 = 7.0 GB stays; host 13.0 − 6 − 6 = 1.0 GB, below one fix session.
    let mut w = world(bugs(1, 0.5), Vec::new());
    w.build_trains = 1;
    w.resources.ram_avail_gb = Some(13.0);
    let plan = evaluate(&c, &w);
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "memory_budget", "{}", r.reason);
    assert!(r.reason.contains("build pool 9.0 GB = 7.0 GB"), "{}", r.reason);
    assert!(r.reason.contains("MemAvailable 13.0 GB − floor 6.0 GB − train 6.0 GB + resident 0.0 GB = 1.0 GB"), "{}", r.reason);

    // With plenty of host RAM a train no longer shrinks the slice bound: the session starts.
    let mut w = world(bugs(1, 0.5), Vec::new());
    w.build_trains = 1;
    let plan = evaluate(&c, &w);
    assert_ne!(result(&plan, "fix").gate, "memory_budget");
}

#[test]
fn the_slice_limit_is_read_from_the_world_when_not_configured() {
    let policy = "[global]\nmax_concurrent = 20\n[admission]\nenabled = true\nbuild_pool_gb = 9.0\nreview_floor = 0\n";
    let c = config(&lane("fix", ""), policy);
    let mut w = world(bugs(1, 0.5), (1..=7).map(|i| session(i, "fix", None)).collect());
    w.resources.slice_high_gb = Some(20.0);
    // 20 − 9 = 11 GB: 7 x 1.5 = 10.5, the eighth does not fit.
    let plan = evaluate(&c, &w);
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "memory_budget", "{}", r.reason);
    assert!(r.reason.contains("slice MemoryHigh 20.0 GB − build pool"), "{}", r.reason);
    // Unknown slice limit: the host bound alone.
    w.resources.slice_high_gb = None;
    assert_eq!(started(&evaluate(&c, &w)), vec!["fix"]);
}

// ---- reserves -------------------------------------------------------------------------------

#[test]
fn a_reserve_is_the_lanes_learned_p95_then_its_models_then_the_default() {
    let lanes = [lane("fix", ""), lane("new", "").replace("model = \"m1\"", "model = \"m2\"")].concat();
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{ADMISSION}"));
    let mut w = world(Vec::new(), Vec::new());
    w.mem_peaks = vec![peak("fix", "m1", 2.0, 1), peak("fix", "m1", 3.0, 2), peak("fix", "m1", 2.5, 3), peak("old", "m2", 9.0, 24 * 30)];
    let fix = c.lane("fix").unwrap();
    let r = admission::lane_reserve(&c, &w, fix);
    assert_eq!(r.gb, 3.0);
    assert!(r.source.contains("p95 of 3 peaks of lane fix"), "{}", r.source);

    // The new lane has no peaks; its model m2 has only one, and that one is older than learn_days.
    let new = c.lane("new").unwrap();
    assert_eq!(admission::lane_reserve(&c, &w, new).source, "default fix 1.5 GB");
    w.mem_peaks.extend([peak("other", "m2", 1.0, 1), peak("other", "m2", 1.2, 1), peak("other2", "m2", 4.0, 1)]);
    let r = admission::lane_reserve(&c, &w, new);
    assert_eq!(r.gb, 4.0);
    assert!(r.source.contains("peaks of model m2"), "{}", r.source);
}

#[test]
fn a_default_reserve_adds_the_lanes_subagents() {
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 20\n{ADMISSION}subagent_gb = 0.5\n"));
    let w = world(Vec::new(), Vec::new());
    let r = admission::reserve_for(&c, &w, "solo", Some("m1"), LaneRole::Fix, 2);
    assert_eq!(r.gb, 2.5);
    assert_eq!(r.source, "default fix 1.5 GB + 2 subagent(s) x 0.5 GB");
    let r = admission::reserve_for(&c, &w, "qa", Some("m1"), LaneRole::Review, 0);
    assert_eq!(r.gb, 0.7);
}

// ---- pressure, disk, accounts, ceiling ------------------------------------------------------

#[test]
fn memory_pressure_and_the_disk_budget_refuse_with_their_numbers() {
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 20\n{ADMISSION}"));
    let mut w = world(bugs(1, 0.5), Vec::new());
    w.resources.psi_some_avg60 = Some(7.25);
    let plan = evaluate(&c, &w);
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "memory_pressure", "{}", r.reason);
    assert!(r.reason.contains("7.25% >= 5.00%"), "{}", r.reason);
    // Unreadable PSI does not refuse.
    w.resources.psi_some_avg60 = None;
    assert_eq!(started(&evaluate(&c, &w)), vec!["fix"]);

    // 50 free − 3 x 3 reserved − 3 = 38 < 40.
    let mut w = world(bugs(1, 0.5), (1..=3).map(|i| session(i, "fix", None)).collect());
    w.resources.disk_free_gb = Some(50.0);
    let plan = evaluate(&c, &w);
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "disk_budget", "{}", r.reason);
    assert!(r.reason.contains("50.0 GB free − 9.0 GB reserved by 3 session(s) − this lane 3.0 GB = 38.0 GB < floor 40.0 GB"), "{}", r.reason);
}

#[test]
fn an_account_cap_counts_every_session_on_the_account() {
    let lanes = [lane("p", "account = \"personal\""), lane("w", "account = \"work\"")].concat();
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{ADMISSION}account_caps = {{ personal = 2, work = 3 }}\n"));
    let running = vec![session(1, "p", Some("personal")), session(2, "gone-review", Some("personal"))];
    let plan = evaluate(&c, &world(bugs(4, 0.5), running));
    let r = result(&plan, "p");
    assert_eq!(r.gate, "account_cap", "{}", r.reason);
    assert_eq!(r.reason, "account 'personal' runs 2 of its 2 sessions at once");
    assert!(result(&plan, "w").passed);
}

#[test]
fn an_unknown_capped_account_is_a_config_error() {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("lanes.toml".to_string(), lane("fix", ""));
    sources.insert("policy.toml".to_string(), format!("{ADMISSION}account_caps = {{ nobody = 1 }}\n"));
    let err = from_sources(Path::new("."), &sources).unwrap_err();
    assert!(format!("{err:?}").contains("unknown account 'nobody'"), "{err:?}");
}

#[test]
fn with_admission_on_max_concurrent_is_only_the_safety_ceiling() {
    // max_concurrent 1 would hold a second session; the admission ceiling 8 replaces it.
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 1\n{ADMISSION}ceiling = 8\n"));
    let plan = evaluate(&c, &world(bugs(2, 0.5), vec![session(1, "fix", None)]));
    assert_eq!(started(&plan), vec!["fix"]);
    let eight: Vec<SessionRecord> = (1..=8).map(|i| session(i, "fix", None)).collect();
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 1\n{}", adm(&["ceiling = 8", "slice_high_gb = 0"])));
    let plan = evaluate(&c, &world(bugs(2, 0.5), eight));
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "global_cap", "{}", r.reason);
    assert!(r.reason.starts_with("admission safety ceiling 8 reached"), "{}", r.reason);
}

#[test]
fn admission_off_leaves_dispatch_as_it_was() {
    // Off: the instantaneous RAM floor gate, no memory budget.
    let c = config(&lane("fix", "needs = { ram_gb = 3.0 }"), "[global]\nmax_concurrent = 20\n");
    let mut w = world(bugs(1, 0.5), (1..=10).map(|i| session(i, "fix", None)).collect());
    w.resources = res(8.0);
    let plan = evaluate(&c, &w);
    assert_eq!(result(&plan, "fix").gate, "ram_floor");
}

// ---- P0-2: the gate that names the cause ----------------------------------------------------

#[test]
fn a_resting_lane_is_explained_by_its_rest_not_by_a_full_cap() {
    let lanes = [lane("busy", ""), lane("rested", "")].concat();
    let c = config(&lanes, "[global]\nmax_concurrent = 1\n");
    let mut w = world(bugs(2, 0.5), vec![session(1, "busy", None)]);
    w.rests.push(Rest { target: "lane:rested".into(), until: now() + Duration::hours(1), reason: "limit".into() });
    let plan = evaluate(&c, &w);
    assert_eq!(result(&plan, "rested").gate, "lane_resting", "{}", result(&plan, "rested").reason);
    assert_eq!(result(&plan, "busy").gate, "global_cap");
}

// ---- fairness -------------------------------------------------------------------------------

fn banded(name: &str, band: &str, cost: i32, extra: &str) -> String {
    format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrunner = {{ model = \"m1\" }}\nband = \"{band}\"\nmax_open = 1\ncost_rank = {cost}\n{extra}\n")
}

fn queue3() -> Vec<Unit> {
    [bugs(2, 0.1), bugs(2, 0.5), bugs(2, 0.9)].concat()
}

#[test]
fn the_next_lane_is_the_band_furthest_below_its_share_not_the_cheapest() {
    // Two cheap medium lanes would take the budget first by cost rank; by deficit every band gets one.
    let lanes = [
        banded("mid-a", "medium", 1, ""),
        banded("mid-b", "medium", 1, ""),
        banded("low", "bottom", 2, ""),
        banded("top", "top", 3, ""),
    ]
    .concat();
    // 16 − 11.5 = 4.5 GB: three sessions.
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{}{BANDS}", adm(&["build_pool_gb = 11.5"])));
    let plan = evaluate(&c, &world(queue3(), Vec::new()));
    let s = started(&plan);
    assert_eq!(s.len(), 3, "{s:?}");
    assert!(s.contains(&"low".to_string()) && s.contains(&"top".to_string()), "{s:?}");
    // Evaluation order: the three bands at zero first, the second medium lane last.
    let order: Vec<&str> = plan.results.iter().map(|r| r.lane.as_str()).collect();
    assert_eq!(order.last(), Some(&"mid-b"), "{order:?}");
    assert_eq!(result(&plan, "mid-b").gate, "memory_budget");
}

#[test]
fn a_band_floor_keeps_room_for_a_heavier_band_that_cannot_fit_yet() {
    // top's lane needs 3.0 GB (learned) and only 2.5 GB are free; without the floor the 1.5 GB medium
    // lane would take the room and top would wait for ever behind lighter bands.
    let lanes = [banded("mid", "medium", 1, "").replace("max_open = 1", "max_open = 2"), banded("top", "top", 3, "")].concat();
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{ADMISSION}{BANDS}"));
    // budget 7.0; running: mid 1.5 + two sessions of a removed lane 2 x 1.5 = 4.5, headroom 2.5.
    let mut w = world(queue3(), vec![session(1, "mid", None), session(2, "removed", None), session(3, "removed", None)]);
    // Recorded under another model, so the m1 lanes' model fallback does not read them.
    w.mem_peaks = vec![peak("top", "m-top", 3.0, 1), peak("top", "m-top", 3.0, 2), peak("top", "m-top", 3.0, 3)];
    let plan = evaluate(&c, &w);
    assert_eq!(result(&plan, "top").gate, "memory_budget", "{}", result(&plan, "top").reason);
    let r = result(&plan, "mid");
    assert_eq!(r.gate, "band_floor", "{}", r.reason);
    assert!(r.reason.contains("kept for top (1 slot, 3.0 GB)"), "{}", r.reason);
    // Once top runs its floor is met and medium may use the rest.
    w.running.push(session(4, "top", None));
    w.running.retain(|s| s.lane != "removed");
    let plan = evaluate(&c, &w);
    assert!(result(&plan, "mid").passed, "{}", result(&plan, "mid").reason);
}

#[test]
fn a_review_floor_keeps_room_for_one_review() {
    let lanes = [
        lane("fix", ""),
        "[[lane]]\nname = \"qa\"\nkind = \"any\"\nrole = \"review\"\nrunner = { model = \"m2\" }\nmax_open = 1\n".to_string(),
    ]
    .concat();
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{}", adm(&["review_floor = 1"])));
    let mut in_qa = bug("Q1", 0.5);
    in_qa.status = UnitStatus::InQa;
    in_qa.data = serde_json::json!({ "fix_models": ["m1"] });
    let mut units = bugs(1, 0.5);
    units.push(in_qa);
    // 7.0 − 4 x 1.5 = 1.0: a fix (1.5) does not fit anyway; with 3 running, 2.5 left: the fix fits
    // but would leave 1.0, and the review floor keeps 0.7: allowed. With 2.1 left it is not.
    let w = world(units.clone(), (1..=3).map(|i| session(i, "fix", None)).collect());
    let plan = evaluate(&c, &w);
    assert!(result(&plan, "fix").passed, "{}", result(&plan, "fix").reason);
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{}", adm(&["review_floor = 1", "slice_high_gb = 15.6"])));
    let plan = evaluate(&c, &w);
    let r = result(&plan, "fix");
    assert_eq!(r.gate, "band_floor", "{}", r.reason);
    assert!(r.reason.contains("review (1 slot, 0.7 GB)"), "{}", r.reason);
    assert!(result(&plan, "qa").passed, "{}", result(&plan, "qa").reason);
}

#[test]
fn ci_and_port_lanes_sit_outside_the_bands_with_a_ceiling_of_one_each() {
    let lanes = [
        banded("ci-a", "top", 3, "kind = \"ci\"\nflags = [\"band_exempt\"]").replace("kind = \"any\"\n", ""),
        banded("ci-b", "top", 3, "kind = \"ci\"\nflags = [\"band_exempt\"]").replace("kind = \"any\"\n", ""),
        banded("top", "top", 3, ""),
    ]
    .concat();
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{ADMISSION}{BANDS}"));
    let mut ci1 = bug("CI1", 0.9);
    ci1.ci = true;
    let mut ci2 = bug("CI2", 0.9);
    ci2.ci = true;
    let plan = evaluate(&c, &world(vec![ci1, ci2, bug("T1", 0.9)], Vec::new()));
    let s = started(&plan);
    assert_eq!(s.iter().filter(|l| l.starts_with("ci-")).count(), 1, "{s:?}");
    let blocked = plan.results.iter().find(|r| r.lane.starts_with("ci-") && !r.passed).unwrap();
    assert_eq!(blocked.gate, "outside_ceiling", "{}", blocked.reason);
    // The exempt lanes go first.
    assert!(plan.results[0].lane.starts_with("ci-"), "{:?}", plan.results.iter().map(|r| &r.lane).collect::<Vec<_>>());
}

#[test]
fn an_overflow_lane_comes_last_and_takes_only_what_is_left() {
    let lanes = [
        lane("fallback", "flags = [\"overflow\"]\ncost_rank = 0").replace("cost_rank = 1\n", ""),
        banded("mid", "medium", 2, ""),
    ]
    .concat();
    // 16 − 13 = 3.0: two sessions; the mid lane takes one (max_open 1), the overflow lane the other.
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{}{BANDS}", adm(&["build_pool_gb = 13.0"])));
    let plan = evaluate(&c, &world(queue3(), Vec::new()));
    assert_eq!(plan.results.last().map(|r| r.lane.as_str()), Some("fallback"));
    assert_eq!(started(&plan), vec!["fallback", "mid"]);
    // With only one session of room the banded lane gets it.
    let c = config(&lanes, &format!("[global]\nmax_concurrent = 20\n{}{BANDS}", adm(&["build_pool_gb = 14.0"])));
    let plan = evaluate(&c, &world(queue3(), Vec::new()));
    assert_eq!(started(&plan), vec!["mid"]);
}

// ---- explanations ---------------------------------------------------------------------------

#[test]
fn slots_and_why_show_the_admission_math() {
    let c = config(&lane("fix", ""), &format!("[global]\nmax_concurrent = 20\n{ADMISSION}account_caps = {{ personal = 4 }}\n"));
    let w = world(bugs(1, 0.5), (1..=2).map(|i| session(i, "fix", Some("personal"))).collect());
    let plan = evaluate(&c, &w);
    let text = render_slots(&c, &w, &plan);
    assert!(text.contains("admission: budget 7.0 GB = min(slice MemoryHigh 16.0 GB (configured)"), "{text}");
    assert!(text.contains("reserved 3.0 GB by 2 running"), "{text}");
    assert!(text.contains("planned 1 (1.5 GB)"), "{text}");
    assert!(text.contains("headroom 2.5 GB"), "{text}");
    assert!(text.contains("personal 2/4"), "{text}");
    assert!(text.contains("fix 1.5 GB (default fix 1.5 GB)"), "{text}");
    let why = render_why(&c, &w, &plan, None, false);
    assert!(why.contains("admission: budget 7.0 GB"), "{why}");
}

/// D-144: an overflow reviewer waits while a main reviewer only used its one start of the tick, and
/// reviews when the main reviewer is held by something real (here its max_open).
#[test]
fn an_overflow_reviewer_waits_for_a_main_reviewer_that_started_this_tick() {
    let review = |name: &str, extra: &str| {
        format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrole = \"review\"\nrunner = {{ model = \"m2\" }}\n{extra}\n")
    };
    let in_qa = |id: &str| {
        let mut u = bug(id, 0.5);
        u.status = UnitStatus::InQa;
        u.data = serde_json::json!({ "fix_models": ["m1"] });
        u
    };
    let policy = format!("[global]\nmax_concurrent = 20\nmax_reviews = 5\n{ADMISSION}");
    let units = vec![in_qa("Q1"), in_qa("Q2")];

    let lanes = [review("main", "max_open = 0\npriority = 10"), review("spare", "max_open = 0\nflags = [\"overflow\"]")].concat();
    let plan = evaluate(&config(&lanes, &policy), &world(units.clone(), Vec::new()));
    assert_eq!(started(&plan), vec!["main"]);
    let r = result(&plan, "spare");
    assert_eq!(r.gate, "overflow_wait", "{}", r.reason);
    assert!(r.reason.contains("main started Q"), "{}", r.reason);

    // The main reviewer cannot take more (max_open 1, holding one): the overflow lane reviews.
    let lanes = [review("main", "max_open = 1\npriority = 10"), review("spare", "max_open = 0\nflags = [\"overflow\"]")].concat();
    let mut busy = session(1, "main", None);
    busy.role = LaneRole::Review;
    busy.unit = "Q0".into();
    let mut held = in_qa("Q0");
    held.status = UnitStatus::Reviewing;
    held.lane = Some("main".into());
    let mut all = units.clone();
    all.push(held);
    let plan = evaluate(&config(&lanes, &policy), &world(all, vec![busy]));
    assert_eq!(started(&plan), vec!["spare"], "{:?}", plan.results);
}
