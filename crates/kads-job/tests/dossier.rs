//! The task dossier: directory layout, store mirror, finish, invalid output, session-log cap,
//! legacy dossier and prompt-change tracking. Temp dirs and an in-memory store; no model calls.

use std::fs;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::model::{LaneRole, UnitKind};
use kads_core::prompt::Rendered;
use kads_core::records::{SessionRecord, Unit};
use kads_job::dossier::{legacy_dossier, track_prompt_changes, RunWriter, RECORD_SCHEMA, SESSION_LOG_CAP};
use kads_store::{DecisionFilter, EventFilter, Store};
use serde_json::{json, Value};

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 9, 0, 0).unwrap()
}

fn unit(store: &Store, id: &str) -> Unit {
    let u = Unit::new(id, UnitKind::Bug, "dossier test unit", t0());
    store.upsert_unit(&u).unwrap();
    u
}

fn rendered(text: &str, variant: Option<&str>) -> Rendered {
    Rendered {
        text: text.to_string(),
        sha256: kads_job::dossier::sha256_hex(text.as_bytes()),
        sources: vec!["agents/luna.md".into(), "prompts/scan.md".into()],
        variant: variant.map(str::to_string),
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn run_writer_layout_and_store_mirror() {
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-1");

    let mut w = RunWriter::start(
        &store, &runs, &u, "bug-flow", "scan", "scanner", "luna", Some("luna-1"), 1, None,
        Some("cfg-abc"), t0(),
    )
    .unwrap();

    assert_eq!(w.dir, runs.join("Q050-1").join("01-scan"));
    assert!(w.dir.join("record.json").is_file());

    let prompt = rendered("Scan the unit.\nSecond line.", Some("a"));
    w.write_prompt(&prompt).unwrap();
    let text = read(&w.dir.join("prompt.md"));
    let first = text.lines().next().unwrap();
    assert!(first.starts_with("<!-- sha256: "), "first line: {first}");
    assert!(first.contains(&prompt.sha256));
    assert!(first.contains("variant: a"));
    assert!(first.contains("sources: agents/luna.md, prompts/scan.md"));
    assert!(text.ends_with("Scan the unit.\nSecond line."));

    w.write_output(&json!({"findings": 3})).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&read(&w.dir.join("output.json"))).unwrap(), json!({"findings": 3}));

    let path = w.attach_evidence("../shot 1.png", b"PNGDATA").unwrap();
    assert_eq!(path, w.dir.join("evidence").join("_.-shot-1.png"));
    assert_eq!(fs::read(&path).unwrap(), b"PNGDATA");

    w.write_diff("--- a\n+++ b\n").unwrap();
    assert_eq!(read(&w.dir.join("diff.patch")), "--- a\n+++ b\n");

    let rec = w.record();
    assert_eq!(rec["schema"], json!(RECORD_SCHEMA));
    assert_eq!(rec["unit"], json!("Q050-1"));
    assert_eq!(rec["pipeline"], json!("bug-flow"));
    assert_eq!(rec["lane"], json!("luna-1"));
    assert_eq!(rec["config_snapshot"], json!("cfg-abc"));
    assert_eq!(rec["state"], json!("running"));
    assert_eq!(rec["prompt"]["sha256"], json!(prompt.sha256));
    assert_eq!(rec["evidence"][0]["path"], json!("evidence/_.-shot-1.png"));
    assert_eq!(rec["artefacts"][0]["kind"], json!("diff"));
    assert_eq!(rec["run_id"], json!(w.run_id));

    // The store row exists, runs, and carries the dossier record and directory.
    let row = store.get_run(w.run_id).unwrap().unwrap();
    assert_eq!(row.state, "running");
    assert_eq!(row.step, "scan");
    assert_eq!(row.run_dir.as_deref(), Some(w.dir.display().to_string().as_str()));
    assert_eq!(row.record["run_id"], json!(w.run_id));

    // A second top-level run for the same unit gets 02.
    let w2 = RunWriter::start(
        &store, &runs, &u, "bug-flow", "fix", "fixer", "sonnet", None, 1, None, None, t0(),
    )
    .unwrap();
    assert_eq!(w2.dir, runs.join("Q050-1").join("02-fix"));
}

#[test]
fn child_runs_live_under_children_and_link_in_store() {
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-2");

    let mut parent = RunWriter::start(
        &store, &runs, &u, "bug-flow", "fix", "fixer", "lead", None, 1, None, None, t0(),
    )
    .unwrap();
    let child = RunWriter::start(
        &store, &runs, &u, "bug-flow", "partner", "partner", "worker", None, 1, Some(parent.run_id),
        None, t0(),
    )
    .unwrap();
    assert_eq!(child.dir, parent.dir.join("children").join("01-partner"));
    assert!(child.dir.join("record.json").is_file());
    assert_eq!(store.get_run(child.run_id).unwrap().unwrap().parent_run, Some(parent.run_id));

    parent.add_child(&store, &child, "partner", "delegate", "kads").unwrap();
    let links = store.run_children(parent.run_id).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].child_run, child.run_id);
    assert_eq!(links[0].name, "partner");
    assert_eq!(parent.record()["children"][0]["name"], json!("partner"));
    assert_eq!(parent.record()["children"][0]["run_id"], json!(child.run_id));
}

#[test]
fn set_merges_objects_and_replaces_scalars() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-3");
    let mut w = RunWriter::start(&store, &tmp.path().join("r"), &u, "p", "fix", "fixer", "lead", None, 1, None, None, t0())
        .unwrap();
    w.set("tokens", json!({"input": 100})).unwrap();
    w.set("tokens", json!({"output": 7})).unwrap();
    w.set("model", json!("sonnet")).unwrap();
    w.set("model", json!("opus")).unwrap();
    let on_disk: Value = serde_json::from_str(&read(&w.dir.join("record.json"))).unwrap();
    assert_eq!(on_disk["tokens"], json!({"input": 100, "output": 7, "cache_read": null, "cache_write": null}));
    assert_eq!(on_disk["model"], json!("opus"));
}

#[test]
fn finish_updates_store_and_record() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-4");
    let mut w = RunWriter::start(&store, &tmp.path().join("r"), &u, "p", "review", "reviewer", "luna", None, 1, None, None, t0())
        .unwrap();
    let prompt = rendered("Review.", Some("b"));
    w.write_prompt(&prompt).unwrap();
    w.write_output(&json!({"verdict": "accept"})).unwrap();
    let end = t0() + Duration::minutes(3);
    w.finish(&store, "done", Some("accept"), end).unwrap();

    let row = store.get_run(w.run_id).unwrap().unwrap();
    assert_eq!(row.state, "done");
    assert_eq!(row.outcome.as_deref(), Some("accept"));
    assert_eq!(row.finished, Some(end));
    assert_eq!(row.prompt_sha.as_deref(), Some(prompt.sha256.as_str()));
    assert_eq!(row.variant.as_deref(), Some("b"));
    assert_eq!(row.record["state"], json!("done"));
    assert_eq!(row.record["duration_s"], json!(180));

    let on_disk: Value = serde_json::from_str(&read(&w.dir.join("record.json"))).unwrap();
    assert_eq!(on_disk["state"], json!("done"));
    assert_eq!(on_disk["outcome"], json!("accept"));
    assert_eq!(on_disk["prompt"]["variant"], json!("b"));
}

#[test]
fn invalid_output_is_kept_with_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-5");
    let mut w = RunWriter::start(&store, &tmp.path().join("r"), &u, "p", "scan", "scanner", "luna", None, 1, None, None, t0())
        .unwrap();
    let errors = vec!["missing field `verdict`".to_string(), "findings must be an array".to_string()];
    w.write_invalid_output("{\"findings\": 3", &errors).unwrap();
    let out: Value = serde_json::from_str(&read(&w.dir.join("output.json"))).unwrap();
    assert_eq!(out["valid"], json!(false));
    assert_eq!(out["raw"], json!("{\"findings\": 3"));
    assert_eq!(out["errors"], json!(errors));
    assert_eq!(w.record()["output_valid"], json!(false));
}

#[test]
fn session_log_is_capped_and_marked() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-6");
    let mut w = RunWriter::start(&store, &tmp.path().join("r"), &u, "p", "fix", "fixer", "lead", None, 1, None, None, t0())
        .unwrap();

    let big = tmp.path().join("big.log");
    let total = SESSION_LOG_CAP as usize + 4096;
    fs::write(&big, vec![b'x'; total]).unwrap();
    w.link_session_log(&big).unwrap();
    let kept = fs::read(w.dir.join("session.log")).unwrap();
    let half = SESSION_LOG_CAP as usize / 2;
    let marker = format!("\n[... truncated {} bytes ...]\n", total - 2 * half);
    let marker_at = kept.windows(marker.len()).position(|w| w == marker.as_bytes()).expect("marker present");
    assert_eq!(marker_at, half, "the marker sits between the two kept halves");
    assert_eq!(kept.len(), 2 * half + marker.len());
    assert!(kept.ends_with(&vec![b'x'; half]), "the last half of the stream is kept");
    assert_eq!(w.record()["session_log"]["truncated"], json!(true));
    assert_eq!(w.record()["session_log"]["bytes"], json!(total));

    let small = tmp.path().join("small.log");
    fs::write(&small, "hello\n").unwrap();
    w.link_session_log(&small).unwrap();
    assert_eq!(read(&w.dir.join("session.log")), "hello\n");
    assert_eq!(w.record()["session_log"]["truncated"], json!(false));
}

#[test]
fn decisions_and_events_stay_in_the_store() {
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-7");
    let tmp = tempfile::tempdir().unwrap();
    let w = RunWriter::start(&store, &tmp.path().join("r"), &u, "p", "scan", "scanner", "luna", None, 1, None, None, t0())
        .unwrap();
    let found = store
        .decisions(&DecisionFilter { unit: Some("Q050-7".into()), ..DecisionFilter::default() })
        .unwrap();
    assert!(found.is_empty());
    let events = store.events(&EventFilter { unit: Some("Q050-7".into()), ..EventFilter::default() }).unwrap();
    assert!(events.is_empty());
    assert_eq!(store.runs_for_unit("Q050-7").unwrap().len(), 1);
    assert_eq!(w.run_id, store.runs_for_unit("Q050-7").unwrap()[0].id);
}

#[test]
fn legacy_dossier_for_a_unit_with_sessions_only() {
    let store = Store::open_in_memory().unwrap();
    let mut u = unit(&store, "1247");
    u.data = json!({"legacy_state": {"outcome": "accepted", "model": "old-model"}});
    store.upsert_unit(&u).unwrap();
    let session = SessionRecord {
        id: 0,
        unit: "1247".into(),
        lane: "fix-a".into(),
        role: LaneRole::Fix,
        purpose: "implementation".into(),
        account: Some("work".into()),
        model: "sonnet".into(),
        adapter: "claude".into(),
        started: t0(),
        finished: Some(t0() + Duration::minutes(5)),
        state: "done".into(),
        rc: Some(0),
        run_dir: None,
        cost_usd: Some(0.25),
        input_tokens: Some(1000),
        output_tokens: Some(200),
        pid: None,
        detail: String::new(),
    };
    store.start_session(&session).unwrap();
    store.start_session(&SessionRecord { started: t0() + Duration::minutes(10), cost_usd: Some(0.5), input_tokens: None, ..session.clone() }).unwrap();

    let d = legacy_dossier(&store, "1247").unwrap();
    assert_eq!(d["legacy"], json!(true));
    assert_eq!(d["unit"], json!("1247"));
    assert_eq!(d["outcome"], json!("accepted"));
    assert_eq!(d["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(d["cost_usd"], json!(0.75));
    assert_eq!(d["tokens"]["input"], json!(1000));
    assert_eq!(d["tokens"]["output"], json!(400));
    assert_eq!(d["finished"], json!((t0() + Duration::minutes(5)).to_rfc3339_opts(chrono::SecondsFormat::Micros, true)));
    assert!(d["events"].is_array());

    assert!(legacy_dossier(&store, "no-such-unit").is_err());
}

#[test]
fn prompt_changes_are_journaled_as_config_changes() {
    let store = Store::open_in_memory().unwrap();
    let parts_v1 = vec![
        ("agents/luna.md".to_string(), "You are Luna.\n".to_string()),
        ("prompts/scan.md".to_string(), "Scan {{ unit.id }}.\nBe brief.\n".to_string()),
        ("step:prompt_extra".to_string(), "extra".to_string()),
    ];
    // First sighting is a baseline, not a change.
    assert!(track_prompt_changes(&store, &parts_v1, t0()).unwrap().is_empty());
    assert!(store.events(&EventFilter::default()).unwrap().is_empty());

    // Unchanged text: nothing.
    assert!(track_prompt_changes(&store, &parts_v1, t0()).unwrap().is_empty());

    let mut parts_v2 = parts_v1.clone();
    parts_v2[1].1 = "Scan {{ unit.id }}.\nBe thorough.\n".to_string();
    let changed = track_prompt_changes(&store, &parts_v2, t0() + Duration::minutes(1)).unwrap();
    assert_eq!(changed, vec!["prompts/scan.md".to_string()]);

    let events = store.events(&EventFilter { kind: Some(kads_core::model::EventKind::ConfigChange), ..EventFilter::default() }).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].summary, "prompt prompts/scan.md changed");
    assert_eq!(events[0].data["file"], json!("prompts/scan.md"));
    let diff = events[0].data["diff"].as_str().unwrap();
    assert!(diff.contains("-Be brief."), "diff: {diff}");
    assert!(diff.contains("+Be thorough."), "diff: {diff}");
}

#[test]
fn finish_keeps_the_keys_mcp_wrote_while_the_run_was_open() {
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    let store = Store::open_in_memory().unwrap();
    let u = unit(&store, "Q050-9");
    let mut w = RunWriter::start(
        &store, &runs, &u, "bug-flow", "scan", "scanner", "luna", None, 1, None, None, t0(),
    )
    .unwrap();

    // What an MCP tool writes through the store while the session runs. The writer's copy does not
    // have these keys, and must not overwrite them when the run finishes.
    let mut stored = w.record().clone();
    stored["submitted_result"] = json!({"findings": [{"title": "null check"}]});
    stored["evidence"] = json!([{"name": "notes.txt"}]);
    store.update_run_record(w.run_id, &stored).unwrap();
    // A key only the writer owns is still written.
    w.set("tokens", json!({"input": 7, "output": 3})).unwrap();

    w.finish(&store, "done", Some("done"), t0() + Duration::seconds(5)).unwrap();

    let run = store.get_run(w.run_id).unwrap().expect("run exists");
    assert_eq!(run.state, "done");
    assert_eq!(run.record["submitted_result"], json!({"findings": [{"title": "null check"}]}));
    assert_eq!(run.record["evidence"], json!([{"name": "notes.txt"}]));
    assert_eq!(run.record["tokens"]["input"], json!(7));
    let on_disk: Value = serde_json::from_str(&read(&w.dir.join("record.json"))).unwrap();
    assert_eq!(on_disk["submitted_result"], json!({"findings": [{"title": "null check"}]}));
}
