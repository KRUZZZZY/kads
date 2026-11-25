//! The status view model, its text rendering and the TUI drawing on a TestBackend. The config is
//! the example set; the store is in memory; the world is built by hand from the store's parts.

use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, StepState, UnitKind, UnitStatus, Verdict, WindowKind};
use kads_core::records::{AcceptedRow, AccountBlock, EventRecord, QuotaSample, Rest, RunRecord, SessionRecord, Unit};
use kads_dispatch::engine::evaluate;
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use kads_store::Store;
use kads_ui::{build, draw, draw_screen, pct_level, render_text, CardView, Screen, Tab};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use serde_json::{json, Value};

/// The 29 top-level keys of the old Zene Status view model, in emitted order (spec/areas/09 a).
const KEYS: [&str; 29] = [
    "at",
    "day",
    "epoch",
    "lanes",
    "sessions",
    "accounts",
    "train",
    "health",
    "quotas",
    "machine",
    "builds",
    "top",
    "plan_value",
    "progress",
    "v24",
    "delivered",
    "totals",
    "numbers",
    "queue_line",
    "ladder",
    "tiers",
    "milestones",
    "events",
    "notes",
    "pipeline_notes",
    "background",
    "schedule",
    "attention",
    "headline",
];

const LEVELS: [&str; 6] = ["ok", "busy", "warn", "bad", "info", "off"];

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
}

fn example_config() -> ConfigSet {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/zene");
    ConfigSet::load(Path::new(dir)).unwrap_or_else(|e| panic!("example config rejected: {e:?}"))
}

/// Units, one running session, quota samples, an identity block, a rest, a held unit and events.
fn fixture() -> (ConfigSet, Store, World, kads_dispatch::Plan) {
    let mut cfg = example_config();
    // The example lane is disabled; the fixture runs it so the running-session path is exercised.
    cfg.lanes.lane.iter_mut().find(|l| l.name == "haiku-bugs").expect("example lane").enabled = true;
    let store = Store::open_in_memory().unwrap();

    let units = [
        ("1001", UnitKind::Bug, UnitStatus::Accepted, Some("bug-urgent"), 0),
        ("1002", UnitKind::Bug, UnitStatus::InQa, Some("bug-easy"), 0),
        ("1003", UnitKind::Feature, UnitStatus::Queued, Some("sonnet-high"), 0),
        ("1004", UnitKind::Feature, UnitStatus::Rework, Some("opus-medium"), 0),
        ("1005", UnitKind::Feature, UnitStatus::Held, Some("haiku-max"), 120),
        ("1006", UnitKind::Bug, UnitStatus::Integrated, None, 0),
    ];
    for (id, kind, status, tier, held_minutes) in units {
        let mut u = Unit::new(id, kind, format!("title {id}"), now());
        u.status = status;
        u.tier = tier.map(str::to_string);
        u.status_since = now() - Duration::minutes(held_minutes);
        if status == UnitStatus::Held {
            u.status_reason = "waiting for a reviewer".to_string();
        }
        store.upsert_unit(&u).unwrap();
    }

    store
        .start_session(&SessionRecord {
            id: 0,
            unit: "1003".into(),
            lane: "haiku-bugs".into(),
            role: kads_core::model::LaneRole::Fix,
            purpose: "implementation".into(),
            account: Some("work".into()),
            model: "claude-haiku-5-5".into(),
            adapter: "claude".into(),
            started: now() - Duration::minutes(5),
            finished: None,
            state: "running".into(),
            rc: None,
            run_dir: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            pid: None,
            detail: "max".into(),
        })
        .unwrap();

    store
        .add_accepted(&AcceptedRow {
            unit: "1001".into(),
            branch: "bugs/qwen-1001".into(),
            head: "abc123".into(),
            verdict: Verdict::Accept,
            title: "title 1001".into(),
            reviewer: "luna".into(),
            kind: UnitKind::Bug,
            ci: false,
            at: now() - Duration::hours(1),
            batch_of: None,
        })
        .unwrap();
    store
        .add_accepted(&AcceptedRow {
            unit: "2001".into(),
            branch: "feat/2001".into(),
            head: "def456".into(),
            verdict: Verdict::Accept,
            title: "feature 2001".into(),
            reviewer: "luna".into(),
            kind: UnitKind::Feature,
            ci: false,
            at: now() - Duration::hours(72),
            batch_of: None,
        })
        .unwrap();

    store
        .insert_sample(&QuotaSample {
            account: "work".into(),
            window: WindowKind::FiveHour,
            used_pct: 92.0,
            resets_at: Some(now() + Duration::hours(3)),
            observed_at: now() - Duration::minutes(1),
            source: "test".into(),
        })
        .unwrap();
    store
        .insert_sample(&QuotaSample {
            account: "personal".into(),
            window: WindowKind::FiveHour,
            used_pct: 62.0,
            resets_at: Some(now() + Duration::hours(2)),
            observed_at: now() - Duration::minutes(1),
            source: "test".into(),
        })
        .unwrap();
    store
        .set_block(&AccountBlock {
            account: "codex".into(),
            kind: BlockKind::Identity,
            window: None,
            until: None,
            reason: "login is not the expected one".into(),
            source: "test".into(),
            set_at: now(),
        })
        .unwrap();
    store
        .set_rest(&Rest {
            target: "claude-haiku-5-5".into(),
            until: now() + Duration::hours(1),
            reason: "transient failures".into(),
        })
        .unwrap();

    let mut verdict = EventRecord::new(EventKind::Verdict, "luna", "ACCEPT unit 1001").at(now() - Duration::minutes(30));
    verdict.unit = Some("1001".into());
    store.append_event(&verdict).unwrap();
    let rework = EventRecord::new(EventKind::Verdict, "luna", "unit 1004 sent back")
        .at(now() - Duration::minutes(20))
        .data(json!({ "verdict": "REWORK" }));
    store.append_event(&rework).unwrap();
    store
        .append_event(&EventRecord::new(EventKind::Housekeeping, "sup", "autoscale: fix cap 2 -> 3").at(now() - Duration::minutes(10)))
        .unwrap();
    store
        .append_event(&EventRecord::new(EventKind::Dispatch, "plan", "shadow plan: 0 starts").at(now() - Duration::minutes(5)))
        .unwrap();

    let world = World {
        now: now(),
        units: store.list_units().unwrap().into(),
        running: store.running_sessions().unwrap(),
        quota: QuotaView::load(&store).unwrap(),
        rests: store.rests().unwrap(),
        signals: Default::default(),
        resources: Resources { ram_avail_gb: Some(12.5), disk_free_gb: Some(180.0), gaming: false, ..Default::default() },
        lane_runtime: Default::default(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    };
    let plan = evaluate(&cfg, &world);
    (cfg, store, world, plan)
}

fn fixture_vm() -> Value {
    let (cfg, store, world, plan) = fixture();
    build(&cfg, &store, &world, &plan, now())
}

fn buffer_text(buffer: &Buffer) -> String {
    buffer.content().iter().map(|c| c.symbol()).collect()
}

#[test]
fn view_model_has_the_29_keys_in_order_and_the_kads_object() {
    let vm = fixture_vm();
    let keys: Vec<&str> = vm.as_object().unwrap().keys().map(String::as_str).collect();
    let mut expected: Vec<&str> = KEYS.to_vec();
    expected.push("kads");
    assert_eq!(keys, expected);
    assert_eq!(vm["kads"]["version"], 1);
    assert!(vm["kads"]["why"].is_array());
    assert!(vm["kads"]["slots"].is_object() || vm["kads"]["slots"].is_array());
}

#[test]
fn populated_fields_follow_the_old_shapes() {
    let (cfg, store, world, plan) = fixture();
    let vm = build(&cfg, &store, &world, &plan, now());

    let lanes = vm["lanes"].as_array().unwrap();
    assert_eq!(lanes.len(), cfg.lanes.lane.len());
    for lane in lanes {
        assert!(LEVELS.contains(&lane["level"].as_str().unwrap()), "{lane}");
        assert!(lane["state"].is_string());
    }
    let running = lanes.iter().find(|l| l["name"] == "haiku-bugs").unwrap();
    assert_eq!(running["state"], "holds 1003");
    assert_eq!(running["level"], "busy");

    let sessions = vm["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["item"], "1003");
    assert_eq!(sessions[0]["min"], 5);

    assert_eq!(vm["quotas"].as_array().unwrap().len(), cfg.quotas.window.len());
    let work5 = vm["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["name"] == "work five_hour")
        .unwrap();
    assert_eq!(work5["pct"], 92.0);
    assert_eq!(work5["level"], "bad");

    assert_eq!(vm["numbers"].as_array().unwrap().len(), 4);
    assert_eq!(vm["progress"]["bugs"]["done"], 2);
    assert_eq!(vm["progress"]["bugs"]["left"], 1);
    assert_eq!(vm["progress"]["features"]["done"], 0);
    assert_eq!(vm["totals"]["fix_verdicts"], 1);
    assert_eq!(vm["totals"]["features"], 1);
    assert_eq!(vm["v24"][0]["value"], 1, "one accept in the last 24 h");
    assert_eq!(vm["v24"][1]["value"], 1, "one rework in the last 24 h");

    let events = vm["events"].as_array().unwrap();
    assert_eq!(events[0]["msg"], "shadow plan: 0 starts", "newest first");
    assert!(events.iter().any(|e| e["noise"] == true), "autoscale line is noise");

    let schedule = vm["schedule"].as_array().unwrap();
    assert_eq!(schedule.len(), 1);
    assert!(schedule[0]["text"].as_str().unwrap().starts_with("paused: transient failures"));

    assert!(vm["train"]["state"].as_str().unwrap().is_empty());
    assert!(vm["builds"].as_array().unwrap().is_empty());
    assert!(vm["milestones"].as_array().unwrap().is_empty());
}

#[test]
fn attention_names_identity_quota_and_held_units() {
    let vm = fixture_vm();
    let text: Vec<String> = vm["attention"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["text"].as_str().unwrap().to_string())
        .collect();
    assert!(text.iter().any(|t| t.contains("codex") && t.contains("identity")), "{text:?}");
    assert!(text.iter().any(|t| t.contains("work five_hour")), "{text:?}");
    assert!(text.iter().any(|t| t.contains("unit 1005 held")), "{text:?}");
    assert_eq!(vm["headline"]["level"], "bad");
    assert_eq!(vm["attention"][0]["level"], "bad", "most severe first");
}

#[test]
fn every_level_is_in_the_vocabulary() {
    let vm = fixture_vm();
    for key in ["lanes", "accounts", "quotas", "machine", "health", "attention"] {
        for item in vm[key].as_array().unwrap() {
            let level = item["level"].as_str().unwrap_or("");
            assert!(LEVELS.contains(&level), "{key}: {item}");
        }
    }
    assert!(LEVELS.contains(&vm["headline"]["level"].as_str().unwrap()));
}

#[test]
fn pct_level_thresholds_match_the_old_app() {
    assert_eq!(pct_level(74.9), "ok");
    assert_eq!(pct_level(75.0), "warn");
    assert_eq!(pct_level(89.9), "warn");
    assert_eq!(pct_level(90.0), "bad");
}

#[test]
fn render_text_has_the_four_sections_in_order() {
    let text = render_text(&fixture_vm());
    let at = |title: &str| text.find(&format!("== {title} ==")).unwrap_or_else(|| panic!("no {title}: {text}"));
    assert!(at("Overview") < at("Work"));
    assert!(at("Work") < at("Resources"));
    assert!(at("Resources") < at("Activity"));
    assert!(text.contains("[######----]") || text.contains("[#"), "quota bars: {text}");
    assert!(text.contains("running sessions (1):"));
}

#[test]
fn render_text_copes_with_an_empty_view_model() {
    let text = render_text(&json!({}));
    assert!(text.contains("== Overview =="));
    assert!(text.contains("running sessions (0):"));
}

#[test]
fn every_tab_draws_on_a_120_by_40_test_backend() {
    let vm = fixture_vm();
    for tab in Tab::ALL {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw(f, &vm, tab)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        for t in Tab::ALL {
            assert!(text.contains(t.title()), "{:?} frame lacks tab title {}", tab, t.title());
        }
    }
}

#[test]
fn resources_tab_shows_quota_gauges_and_the_why_tab_shows_lanes() {
    let vm = fixture_vm();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|f| draw(f, &vm, Tab::Resources)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("work five_hour"), "{text}");
    assert!(text.contains("Plan quotas"), "{text}");

    terminal.draw(|f| draw(f, &vm, Tab::Why)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("haiku-bugs"), "{text}");
}

#[test]
fn draw_survives_an_empty_or_odd_view_model() {
    for vm in [json!({}), json!(null), json!({ "lanes": 3, "quotas": [{ "pct": "x" }] })] {
        for tab in Tab::ALL {
            let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
            terminal.draw(|f| draw(f, &vm, tab)).unwrap();
        }
    }
}

// ----- the Pipeline and Tasks views, and the kads.pipeline / roles / recent_runs / awaiting_human keys

/// The view model over the store as it is now: the world is rebuilt from the store, so units added
/// after `fixture` count.
fn vm_of(cfg: &ConfigSet, store: &Store) -> Value {
    let world = World {
        now: now(),
        units: store.list_units().unwrap().into(),
        running: store.running_sessions().unwrap(),
        quota: QuotaView::load(store).unwrap(),
        rests: store.rests().unwrap(),
        signals: Default::default(),
        resources: Resources { ram_avail_gb: Some(12.5), disk_free_gb: Some(180.0), gaming: false, ..Default::default() },
        lane_runtime: Default::default(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    };
    let plan = evaluate(cfg, &world);
    build(cfg, store, &world, &plan, now())
}

fn run_started(unit: &str, step: &str, role: &str, agent: &str, started: DateTime<Utc>) -> RunRecord {
    RunRecord {
        id: 0,
        unit: unit.into(),
        pipeline: "classic".into(),
        step: step.into(),
        role: role.into(),
        agent: agent.into(),
        lane: Some("sonnet-1".into()),
        attempt: 1,
        started,
        finished: None,
        state: "running".into(),
        outcome: None,
        prompt_sha: None,
        variant: None,
        config_snapshot: None,
        parent_run: None,
        run_dir: None,
        record: json!({}),
    }
}

#[test]
fn kads_object_carries_the_pipeline_roles_runs_and_awaiting_humans() {
    let (cfg, store, _world, _plan) = fixture();
    let mut at_review = Unit::new("2002", UnitKind::Bug, "title 2002", now());
    at_review.pipeline = Some("classic".into());
    at_review.step = Some("review".into());
    at_review.state = Some(StepState::Waiting);
    store.upsert_unit(&at_review).unwrap();
    let mut held = Unit::new("2003", UnitKind::Bug, "held for a person", now());
    held.pipeline = Some("classic".into());
    held.step = Some("review".into());
    held.state = Some(StepState::Held);
    held.data = json!({ "human": { "step": "review", "role": "human", "since": "2026-11-16T11:00:00Z", "outcomes": ["accept"] } });
    store.upsert_unit(&held).unwrap();

    let started = now() - Duration::minutes(10);
    store.start_run(&run_started("1003", "fix", "fix", "sonnet", started)).unwrap();
    let done = store.start_run(&run_started("1002", "review", "review", "luna", started + Duration::minutes(1))).unwrap();
    store.finish_run(done, "done", Some("accept"), started + Duration::minutes(3), &json!({"cost_usd": 0.42})).unwrap();

    let vm = vm_of(&cfg, &store);
    let kads = &vm["kads"];
    assert_eq!(vm["kads"]["version"], 1, "the version is unchanged: the new keys are additive");

    let pipeline = &kads["pipeline"];
    assert_eq!(pipeline["name"], "classic");
    assert_eq!(pipeline["version"], 1);
    assert_eq!(pipeline["classic_default"], true);
    let steps = pipeline["steps"].as_array().unwrap();
    let names: Vec<&str> = steps.iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["fix", "review", "integrate"]);
    let count = |step: &Value, key: &str| step[key].as_u64().unwrap();
    // fixture: 1003 and 1004 are queued or rework (fix waiting); 1002 is in-qa; 1001 is accepted.
    // 2002 is a review waiting unit and 2003 a held one (in the fixture's sense: step review, held).
    assert_eq!(count(&steps[0], "waiting"), 2, "{}", steps[0]);
    assert_eq!(count(&steps[1], "waiting"), 2, "1002 in-qa and 2002: {}", steps[1]);
    assert_eq!(count(&steps[1], "held"), 1, "2003 is held at review: {}", steps[1]);
    assert_eq!(count(&steps[2], "waiting"), 1, "1001 is accepted: {}", steps[2]);
    assert_eq!(steps[0]["kind"], "work");
    assert_eq!(steps[1]["engine"], "builtin:review");
    let fix_lanes: Vec<&str> = steps[0]["lanes"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
    assert!(fix_lanes.contains(&"sonnet-1"), "{fix_lanes:?}");

    let roles = kads["roles"].as_array().unwrap();
    let fix_role = roles.iter().find(|r| r["name"] == "fix").expect("the fix role");
    assert_eq!(fix_role["kind"], "work");
    assert!(fix_role["served_by"].as_array().unwrap().iter().any(|l| l == "sonnet-1"), "{fix_role}");

    let runs = kads["recent_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[0]["unit"], "1002", "newest first");
    assert_eq!(runs[0]["outcome"], "accept");
    assert_eq!(runs[0]["cost_usd"], 0.42);
    assert_eq!(runs[0]["duration_s"], 120);
    assert_eq!(runs[1]["unit"], "1003");
    assert!(runs[1]["duration_s"].is_null(), "a running run has no duration: {}", runs[1]);
    assert!(runs[1]["cost_usd"].is_null());

    let awaiting = kads["awaiting_human"].as_array().unwrap();
    assert_eq!(awaiting.len(), 1, "{awaiting:?}");
    assert_eq!(awaiting[0]["unit"], "2003");
    assert_eq!(awaiting[0]["step"], "review");
    assert_eq!(awaiting[0]["since"], "2026-11-16T11:00:00Z");
}

#[test]
fn pipeline_tab_shows_the_steps_with_counts_and_the_roles() {
    let vm = fixture_vm();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|f| draw(f, &vm, Tab::Pipeline)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("classic default"), "{text}");
    assert!(text.contains("STEPS"), "{text}");
    assert!(text.contains("builtin:review"), "{text}");
    assert!(text.contains("waiting    2"), "fix has two waiting units: {text}");
    assert!(text.contains("ROLES"), "{text}");
}

#[test]
fn tasks_tab_lists_recent_runs_and_the_footer_names_the_keys() {
    let vm = fixture_vm();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let screen = Screen { tab: Tab::Tasks, ..Screen::default() };
    terminal.draw(|f| draw_screen(f, &vm, &screen)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("(no runs yet)"), "{text}");
    assert!(text.contains("Enter card"), "the footer names the card key: {text}");

    let (cfg, store, _world, _plan) = fixture();
    let started = now() - Duration::minutes(10);
    store.start_run(&run_started("1003", "fix", "fix", "sonnet", started)).unwrap();
    let vm = vm_of(&cfg, &store);
    let screen = Screen { tab: Tab::Tasks, selected: 0, ..Screen::default() };
    terminal.draw(|f| draw_screen(f, &vm, &screen)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("1003"), "the run's unit is listed: {text}");
    assert!(text.contains("running"), "a running run says so: {text}");
    assert!(text.contains("> "), "the selected row is marked: {text}");
}

#[test]
fn task_card_pane_shows_the_text_and_the_footer_names_the_close_key() {
    let vm = fixture_vm();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let card = CardView {
        unit: "1003".into(),
        text: "1003  bug  Fix the thing\nstatus    queued\n".into(),
        scroll: 0,
    };
    let screen = Screen { tab: Tab::Tasks, card: Some(card), ..Screen::default() };
    terminal.draw(|f| draw_screen(f, &vm, &screen)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Task card: 1003"), "{text}");
    assert!(text.contains("Fix the thing"), "{text}");
    assert!(text.contains("Esc back"), "{text}");
}

#[test]
fn new_tabs_survive_an_empty_view_model() {
    for vm in [json!({}), json!({ "kads": { "pipeline": 3, "recent_runs": "x", "roles": [null] } })] {
        for tab in [Tab::Pipeline, Tab::Tasks] {
            let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
            terminal.draw(|f| draw(f, &vm, tab)).unwrap();
        }
    }
}

// ---- quota attention, one accepted figure, never-happened heartbeats ---------------------------

/// The view model of a store whose only quota sample is `work five_hour` at `pct`, observed `age`
/// before now.
fn quota_only_vm(pct: f64, age: Duration) -> Value {
    let cfg = example_config();
    let store = Store::open_in_memory().unwrap();
    store
        .insert_sample(&QuotaSample {
            account: "work".into(),
            window: WindowKind::FiveHour,
            used_pct: pct,
            resets_at: Some(now() + Duration::hours(3)),
            observed_at: now() - age,
            source: "test".into(),
        })
        .unwrap();
    vm_of(&cfg, &store)
}

/// The attention items of a view model as (level, text) pairs.
fn attention_of(vm: &Value) -> Vec<(String, String)> {
    vm["attention"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["level"].as_str().unwrap().to_string(), a["text"].as_str().unwrap().to_string()))
        .collect()
}

#[test]
fn a_hot_quota_with_a_stale_sample_is_a_warning_that_says_it_is_stale() {
    let items = attention_of(&quota_only_vm(95.0, Duration::hours(3)));
    let hot: Vec<&(String, String)> = items.iter().filter(|(_, t)| t.starts_with("quota work five_hour")).collect();
    assert_eq!(hot.len(), 1, "one item for the quota: {items:?}");
    assert_eq!(hot[0].0, "warn", "{items:?}");
    assert!(hot[0].1.contains("(stale: sample 3.0 h old)"), "{}", hot[0].1);
    assert!(hot[0].1.contains("95%"), "{}", hot[0].1);
}

#[test]
fn a_hot_quota_with_a_fresh_sample_stays_bad() {
    let items = attention_of(&quota_only_vm(95.0, Duration::minutes(1)));
    let hot: Vec<&(String, String)> = items.iter().filter(|(_, t)| t.starts_with("quota work five_hour")).collect();
    assert_eq!(hot.len(), 1, "{items:?}");
    assert_eq!(hot[0].0, "bad", "{items:?}");
    assert!(!hot[0].1.contains("stale"), "{}", hot[0].1);
}

#[test]
fn text_and_view_model_show_one_accepted_24h_figure() {
    // The fixture has one accepted ledger row in the last 24 hours and no verdict event that says
    // "accepted", so the figure must come from the ledger everywhere it appears.
    let vm = fixture_vm();
    let tile = vm["numbers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["label"] == "Accepted 24 h")
        .expect("Accepted 24 h tile");
    let n = tile["value"].as_u64().unwrap();
    assert_eq!(n, 1);
    let v24 = vm["v24"].as_array().unwrap().iter().find(|k| k["label"] == "accepted").expect("v24 accepted");
    assert_eq!(v24["value"].as_u64(), Some(n));
    let text = render_text(&vm);
    assert!(text.contains(&format!("  Accepted 24 h: {n} (")), "{text}");
    assert!(text.contains(&format!("  accepted: {n}\n")), "{text}");
    assert!(vm["queue_line"].as_str().unwrap().contains(&format!("{n} accepted in 24 h")));
}

#[test]
fn a_heartbeat_that_never_happened_reads_never_and_is_not_stale() {
    let vm = fixture_vm();
    let tick = &vm["kads"]["heartbeat"]["tick"];
    assert!(tick["age_s"].is_null(), "{tick}");
    assert_eq!(tick["stale"], false, "{tick}");
    let text = render_text(&vm);
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("tick"))
        .unwrap_or_else(|| panic!("no tick line: {text}"));
    assert!(line.contains("never (nothing recorded yet; not stale)"), "{line}");
    assert!(!line.contains("STALE"), "{line}");
}

/// D-166: `kads health` warns while the current fix base's `[train] after_promote` run did not
/// succeed (failed, or never ran for that base), and is ok once it did.
#[test]
fn health_warns_when_the_fix_base_has_no_successful_after_promote() {
    let (mut cfg, store, world, _) = fixture();
    let check = |cfg: &ConfigSet, store: &Store| {
        kads_ui::health::health(cfg, store, &world, now(), None).checks.into_iter().find(|c| c.name == "after_promote")
    };
    assert!(check(&cfg, &store).is_none(), "no command configured: no check");
    cfg.repo.train.after_promote = Some(vec!["pin".into(), "{base}".into()]);
    store.kv_set("fix_base", "050/m0-train-52", now()).unwrap();
    let c = check(&cfg, &store).expect("check");
    assert_eq!(c.level, "warn");
    assert!(c.text.contains("has not run for the current fix base 050/m0-train-52"), "{}", c.text);

    let rec = |rc: i32| {
        json!({
            "base": "050/m0-train-52", "sha": "abc", "rc": rc, "timed_out": false,
            "started_at": "2026-11-16T11:00:00Z", "finished_at": "2026-11-16T11:01:00Z",
            "argv": ["pin", "050/m0-train-52"], "log": "/runs/after-promote.log"
        })
        .to_string()
    };
    store.kv_set(kads_train::integrated::HOOK_KEY, &rec(2), now()).unwrap();
    let c = check(&cfg, &store).expect("check");
    assert_eq!((c.level, c.text.contains("failed (rc 2)")), ("warn", true), "{}", c.text);

    store.kv_set(kads_train::integrated::HOOK_KEY, &rec(0), now()).unwrap();
    assert_eq!(check(&cfg, &store).expect("check").level, "ok");
}

/// D-168: `kads health` is red (with a notice) once two train attempts in a row were postponed for a
/// dirty train worktree, or one has been for longer than the train's interval; amber for one; and the
/// check goes away once a train runs.
#[test]
fn health_is_red_when_trains_keep_postponing_for_a_dirty_worktree() {
    let (cfg, store, world, _) = fixture();
    let check = |store: &Store, at: DateTime<Utc>| {
        kads_ui::health::health(&cfg, store, &world, at, None).checks.into_iter().find(|c| c.name == "train_worktree")
    };
    let postponed = |at: DateTime<Utc>| {
        let reason = kads_train::train::DIRTY_REASON;
        EventRecord::new(EventKind::Train, "train", format!("train postponed: {reason}"))
            .at(at)
            .data(json!({ "train_verdict": "postponed", "reason": reason, "clears": "clean or reset the train worktree", "base": "fix" }))
    };
    assert!(check(&store, now()).is_none(), "no postponement: no check");
    store.append_event(&postponed(now() - Duration::minutes(5))).unwrap();
    let c = check(&store, now()).expect("check");
    assert_eq!((c.level, c.notify), ("warn", false), "{c:?}");
    // The example schedule runs the train every 3h: one postponement older than that is red.
    let c = check(&store, now() + Duration::hours(4)).expect("check");
    assert_eq!(c.level, "bad", "{c:?}");

    store.append_event(&postponed(now() - Duration::minutes(1))).unwrap();
    let c = check(&store, now()).expect("check");
    assert_eq!((c.level, c.notify), ("bad", true), "{c:?}");
    let wt = kads_train::train::train_worktree(&cfg.repo).display().to_string();
    assert!(c.text.contains(&wt) && c.fix.contains(&format!("git -C {wt} status")), "{c:?}");
    assert!(c.detail.starts_with("2 attempt(s) in a row"), "{}", c.detail);

    // A train that runs ends the streak.
    store
        .append_event(&EventRecord::new(EventKind::Train, "train", "train train-9 promoted at abc: 1 merged").at(now()).data(json!({ "train": "train-9" })))
        .unwrap();
    assert!(check(&store, now()).is_none());
}
