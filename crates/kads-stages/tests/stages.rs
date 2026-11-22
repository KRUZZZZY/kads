//! Integration tests for kads-stages. Commands are tiny `sh` scripts written into temp dirs;
//! nothing here runs a project script or touches the network.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::time::{Duration as StdDuration, Instant};

use anyhow::anyhow;
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use kads_core::config::{ConfigSet, JobCfg, Policy, StageCfg};
use kads_core::model::EventKind;
use kads_stages::{
    check_graph, due, job_when, last_run, next_due, order, parse_when, run_stage, InternalStage, Registry, StageInput,
    StageOutput, When,
};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap()
}

/// A wall-clock time in the local zone (the schedule's convention), as UTC.
fn local(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Local.with_ymd_and_hms(y, m, d, h, mi, 0).single().unwrap().with_timezone(&Utc)
}

fn stage(v: Value) -> StageCfg {
    serde_json::from_value(v).expect("stage config")
}

fn policy(v: Value) -> Policy {
    serde_json::from_value(v).expect("policy config")
}

fn allow(_: &str) -> Result<(), String> {
    Ok(())
}

/// Write `<dir>/<name>.sh` with `#!/bin/sh` and the given body; returns its path.
fn script(dir: &Path, name: &str, body: &str) -> String {
    let p = dir.join(format!("{name}.sh"));
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    p.display().to_string()
}

/// A script body that prints one JSON line.
fn emit(json_line: &str) -> String {
    format!("cat <<'EOF'\n{json_line}\nEOF")
}

fn run(cfg: &StageCfg, store: &Store, reg: &Registry, log: &Path) -> kads_stages::StageRun {
    run_stage(cfg, store, reg, log, &allow, now()).expect("run_stage")
}

fn all_events(store: &Store) -> Vec<kads_core::records::EventRecord> {
    store.events(&EventFilter::default()).unwrap()
}

// ----- schedules -------------------------------------------------------------------------------

#[test]
fn parse_when_cases() {
    assert_eq!(parse_when("manual").unwrap(), When::Manual);
    assert_eq!(parse_when("on:terra").unwrap(), When::On("terra".into()));
    assert_eq!(parse_when("every 10m").unwrap(), When::Every(Duration::minutes(10)));
    assert_eq!(parse_when("every 90s").unwrap(), When::Every(Duration::seconds(90)));
    let six = chrono::NaiveTime::from_hms_opt(6, 0, 0).unwrap();
    assert_eq!(parse_when("at 06:00").unwrap(), When::At { time: six, days: 0x7f });
    assert_eq!(parse_when("at 06:00 Mon-Fri").unwrap(), When::At { time: six, days: 0b0011111 });
    assert_eq!(parse_when("at 06:00 Sat,Sun").unwrap(), When::At { time: six, days: 0b1100000 });

    for bad in ["on:", "every 0m", "every -5m", "every soon", "at 25:00", "at 06:00 Funday", "sometimes", ""] {
        assert!(parse_when(bad).is_err(), "'{bad}' should be rejected");
    }
}

#[test]
fn job_schedules() {
    let job = |v: Value| -> JobCfg { serde_json::from_value(v).unwrap() };
    assert_eq!(job_when(&job(json!({"name":"d","task":"digest","at":"09:00","days":"Mon-Fri"}))).unwrap(), {
        When::At { time: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(), days: 0b0011111 }
    });
    assert_eq!(job_when(&job(json!({"name":"q","task":"quota-probe","every":"10m"}))).unwrap(), When::Every(Duration::minutes(10)));
    assert!(job_when(&job(json!({"name":"x","task":"doctor"}))).is_err(), "neither every nor at");
    assert!(job_when(&job(json!({"name":"x","task":"doctor","every":"1h","at":"09:00"}))).is_err(), "both");
    assert!(job_when(&job(json!({"name":"x","task":"doctor","every":"1h","days":"Mon"}))).is_err(), "days with every");
}

#[test]
fn every_due_and_next() {
    let w = When::Every(Duration::minutes(10));
    assert!(due(&w, None, now()));
    assert_eq!(next_due(&w, None, now()), Some(now()));

    let recent = now() - Duration::minutes(5);
    assert!(!due(&w, Some(recent), now()));
    assert_eq!(next_due(&w, Some(recent), now()), Some(now() + Duration::minutes(5)));

    let old = now() - Duration::minutes(11);
    assert!(due(&w, Some(old), now()));
    assert_eq!(next_due(&w, Some(old), now()), Some(now()));
}

#[test]
fn at_due_and_next_daily() {
    let w = parse_when("at 06:00").unwrap();

    let before = local(2026, 11, 16, 5, 59);
    assert!(!due(&w, None, before));
    assert_eq!(next_due(&w, None, before), Some(local(2026, 11, 16, 6, 0)));

    let after = local(2026, 11, 16, 6, 1);
    assert!(due(&w, None, after));
    assert_eq!(next_due(&w, None, after), Some(after));

    // Already ran at 06:00:30 today: wait for tomorrow's 06:00.
    let ran_today = local(2026, 11, 16, 6, 0) + Duration::seconds(30);
    assert!(!due(&w, Some(ran_today), after));
    assert_eq!(next_due(&w, Some(ran_today), after), Some(local(2026, 11, 17, 6, 0)));

    // Last ran yesterday: due again today.
    let yesterday = local(2026, 11, 15, 6, 0);
    assert!(due(&w, Some(yesterday), after));
}

#[test]
fn at_due_respects_days() {
    let w = parse_when("at 06:00 Mon-Fri").unwrap();
    // 2026-11-21 is a Saturday, 2026-11-23 a Monday.
    let sat = local(2026, 11, 21, 7, 0);
    let fri_run = local(2026, 11, 20, 6, 0);
    assert!(!due(&w, Some(fri_run), sat), "no run on Saturday");
    assert_eq!(next_due(&w, Some(fri_run), sat), Some(local(2026, 11, 23, 6, 0)));

    let mon = local(2026, 11, 23, 7, 0);
    assert!(due(&w, Some(fri_run), mon), "Monday's run is due");
    assert_eq!(next_due(&w, Some(fri_run), mon), Some(mon));
}

#[test]
fn due_agrees_with_next_due() {
    let w = parse_when("at 06:00 Sat,Sun").unwrap();
    let last = Some(local(2026, 11, 14, 6, 0));
    for clock in [local(2026, 11, 16, 9, 0), local(2026, 11, 21, 5, 0), local(2026, 11, 21, 6, 0), local(2026, 11, 22, 12, 0)] {
        let is_due = due(&w, last, clock);
        assert_eq!(is_due, next_due(&w, last, clock) == Some(clock), "at {clock}");
    }
}

// ----- running stages --------------------------------------------------------------------------

#[test]
fn command_success_stores_outputs_signals_and_events() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let sh = script(
        t.path(),
        "finder",
        &emit(
            r#"{"ok":true,"summary":"found 3","outputs":{"findings":[1,2,3]},"signals":{"terra_exclusive":true,"stray":false},"events":[{"kind":"stage","summary":"scanned repo"}]}"#,
        ),
    );
    let cfg = stage(json!({
        "name": "finder", "kind": "finder", "enabled": true,
        "command": ["sh", sh], "outputs": ["findings", "signal:terra_exclusive"]
    }));

    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(r.ok, "{r:?}");
    assert_eq!(r.failure, None);
    assert!(r.summary.starts_with("found 3"), "{}", r.summary);

    assert_eq!(store.kv_get("artifact.findings").unwrap().as_deref(), Some("[1,2,3]"));
    assert_eq!(store.kv_get("signal.terra_exclusive").unwrap().as_deref(), Some("true"));
    assert_eq!(store.kv_get("signal.stray").unwrap(), None, "undeclared signal must not be stored");
    assert_eq!(store.kv_get("stage.finder.last_ok").unwrap(), Some(now().to_rfc3339()));
    assert_eq!(last_run(&store, "finder").unwrap(), Some(now()));

    let evs = all_events(&store);
    assert!(evs.iter().any(|e| e.kind == EventKind::Stage && e.actor == "stage:finder" && e.summary == "scanned repo"));
    // The undeclared signal is reported, both as an event and in the summary.
    assert!(evs.iter().any(|e| e.kind == EventKind::Stage && e.summary.contains("stray")));
    assert!(r.summary.contains("stray"), "{}", r.summary);

    assert!(t.path().join("finder.log").exists(), "stdout/stderr captured");
}

#[test]
fn undeclared_signal_is_ignored_and_reported() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let sh = script(t.path(), "sig", &emit(r#"{"ok":true,"signals":{"ghost":true}}"#));
    let cfg = stage(json!({"name":"sig","kind":"check","enabled":true,"command":["sh",sh],"outputs":[]}));

    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(r.ok);
    assert_eq!(store.kv_get("signal.ghost").unwrap(), None);
    assert!(r.summary.contains("ghost"), "{}", r.summary);
    assert!(all_events(&store).iter().any(|e| e.summary.contains("ghost")));
}

#[test]
fn stdin_carries_the_contract_input() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    store.kv_set("artifact.findings", "[7]", now()).unwrap();
    let dump = t.path().join("stdin.json");
    let sh = script(
        t.path(),
        "probe",
        &format!("cat > '{}'\n{}", dump.display(), emit(r#"{"ok":true}"#)),
    );
    let cfg = stage(json!({
        "name": "probe", "kind": "finder", "enabled": true,
        "command": ["sh", sh], "inputs": ["findings", "queue"]
    }));

    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(r.ok, "{r:?}");
    let v: Value = serde_json::from_str(&fs::read_to_string(&dump).unwrap()).unwrap();
    assert_eq!(v["stage"], "probe");
    assert_eq!(v["kind"], "finder");
    assert_eq!(v["inputs"]["findings"], json!([7]));
    assert!(v["inputs"]["queue"].is_null(), "unset input is null");
    assert_eq!(v["params"], json!({}));
    assert!(v["now"].as_str().unwrap().starts_with("2026-11-16T10:00:00"), "{}", v["now"]);
}

#[test]
fn failing_command_with_notify_records_failure_and_notification() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let sh = script(t.path(), "bad", "echo 'boom' >&2\nexit 3");
    let cfg = stage(json!({
        "name": "flaky", "kind": "check", "enabled": true,
        "command": ["sh", sh], "on_fail": "notify"
    }));

    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(!r.ok);
    let failure = r.failure.clone().expect("failure set");
    assert!(failure.contains("exit status 3"), "{failure}");

    let last_error = store.kv_get("stage.flaky.last_error").unwrap().expect("last_error set");
    assert!(last_error.contains("exit status 3"));
    assert_eq!(last_run(&store, "flaky").unwrap(), Some(now()), "a failed attempt still counts as a run");
    assert_eq!(store.kv_get("stage.flaky.last_ok").unwrap(), None);
    assert_eq!(store.kv_get("hold.stage.flaky").unwrap(), None, "notify does not hold");

    let evs = all_events(&store);
    assert!(evs.iter().any(|e| e.kind == EventKind::Stage && e.actor == "stage:flaky" && e.summary.contains("failed")));
    let notify = evs.iter().find(|e| e.kind == EventKind::Notify).expect("Notify event");
    assert_eq!(notify.data["severity"], "pipeline");

    let log = fs::read_to_string(t.path().join("flaky.log")).unwrap();
    assert!(log.contains("boom"), "stderr captured: {log}");
}

#[test]
fn hold_records_a_hold_without_notifying() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let sh = script(t.path(), "held", "exit 1");
    let cfg = stage(json!({"name":"gate","kind":"check","enabled":true,"command":["sh",sh],"on_fail":"hold"}));

    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(!r.ok);
    let hold = store.kv_get("hold.stage.gate").unwrap().expect("hold set");
    assert!(hold.contains("exit status 1"));
    let evs = all_events(&store);
    assert!(evs.iter().any(|e| e.kind == EventKind::Stage));
    assert!(!evs.iter().any(|e| e.kind == EventKind::Notify));
}

#[test]
fn ok_false_and_unparsable_output_are_failures_that_store_nothing() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();

    let sh = script(t.path(), "nope", &emit(r#"{"ok":false,"summary":"queue locked","outputs":{"queue":[1]}}"#));
    let cfg = stage(json!({"name":"nope","kind":"finder","enabled":true,"command":["sh",sh],"outputs":["queue"]}));
    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(!r.ok);
    assert!(r.failure.unwrap().contains("queue locked"));
    assert_eq!(store.kv_get("artifact.queue").unwrap(), None, "a failed run stores no outputs");

    let sh = script(t.path(), "garbage", "echo 'no result here'");
    let cfg = stage(json!({"name":"garbage","kind":"finder","enabled":true,"command":["sh",sh]}));
    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(!r.ok);
    assert!(r.failure.unwrap().contains("no JSON object"));
    assert!(store.kv_get("stage.garbage.last_error").unwrap().is_some());
}

#[test]
fn successful_run_clears_last_error() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let sh = script(t.path(), "recover", &emit(r#"{"ok":true}"#));
    let cfg = stage(json!({"name":"recover","kind":"check","enabled":true,"command":["sh",sh]}));
    store.kv_set("stage.recover.last_error", "old failure", now()).unwrap();

    assert!(run(&cfg, &store, &Registry::new(), t.path()).ok);
    assert_eq!(store.kv_get("stage.recover.last_error").unwrap(), None);
}

fn process_alive(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => false,
        Ok(stat) => {
            // The state letter follows the last ')' of "pid (comm) S ...". Zombies are dead.
            let state = stat.rsplit(')').next().unwrap_or("").trim().chars().next();
            !matches!(state, None | Some('Z') | Some('X'))
        }
    }
}

#[test]
fn timeout_kills_the_process_tree() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let pids = t.path().join("pids");
    // The script's own pid, then a background child; the runner must kill both.
    let sh = script(
        t.path(),
        "slow",
        &format!("echo $$ > '{p}'\nsleep 5 &\necho $! >> '{p}'\nwait", p = pids.display()),
    );
    let cfg = stage(json!({"name":"slow","kind":"check","enabled":true,"command":["sh",sh],"timeout_s":1}));

    let started = Instant::now();
    let r = run(&cfg, &store, &Registry::new(), t.path());
    let elapsed = started.elapsed();

    assert!(!r.ok);
    let failure = r.failure.expect("failure");
    assert!(failure.contains("timed out after 1s"), "{failure}");
    assert!(elapsed < StdDuration::from_secs(4), "runner waited {elapsed:?}");

    let listed: Vec<i32> = fs::read_to_string(&pids).unwrap().lines().map(|l| l.trim().parse().unwrap()).collect();
    assert_eq!(listed.len(), 2, "script wrote both pids");
    for pid in listed {
        assert!(!process_alive(pid), "pid {pid} survived the timeout");
    }
}

struct Counter;

impl InternalStage for Counter {
    fn name(&self) -> &str {
        "counter"
    }
    fn run(&self, input: &StageInput) -> anyhow::Result<StageOutput> {
        let n = input.inputs.get("findings").and_then(Value::as_array).map_or(0, Vec::len);
        Ok(StageOutput {
            ok: true,
            summary: format!("{n} findings"),
            outputs: [("count".to_string(), json!(n))].into_iter().collect(),
            ..Default::default()
        })
    }
}

struct Broken;

impl InternalStage for Broken {
    fn name(&self) -> &str {
        "broken"
    }
    fn run(&self, _input: &StageInput) -> anyhow::Result<StageOutput> {
        Err(anyhow!("disk full"))
    }
}

#[test]
fn internal_stage_runs_through_the_registry() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    store.kv_set("artifact.findings", "[\"a\",\"b\"]", now()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(Counter));
    reg.register(Box::new(Broken));

    let cfg = stage(json!({
        "name": "count", "kind": "metric", "enabled": true,
        "run": "internal:counter", "inputs": ["findings"], "outputs": ["count"]
    }));
    let r = run(&cfg, &store, &reg, t.path());
    assert!(r.ok, "{r:?}");
    assert_eq!(r.summary, "2 findings");
    assert_eq!(store.kv_get("artifact.count").unwrap().as_deref(), Some("2"));
    assert!(!t.path().join("count.log").exists(), "no log for an internal stage");

    let missing = stage(json!({"name":"gone","kind":"metric","enabled":true,"run":"internal:nope"}));
    let r = run(&missing, &store, &reg, t.path());
    assert!(!r.ok);
    assert_eq!(r.failure.as_deref(), Some("unknown internal stage 'nope'"));

    let err = stage(json!({"name":"broke","kind":"metric","enabled":true,"run":"internal:broken"}));
    let r = run(&err, &store, &reg, t.path());
    assert!(!r.ok);
    assert!(r.failure.unwrap().contains("disk full"));
    assert!(store.kv_get("stage.broke.last_error").unwrap().is_some());
}

#[test]
fn disabled_stage_is_not_run() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let marker = t.path().join("ran");
    let sh = script(t.path(), "off", &format!("touch '{}'\n{}", marker.display(), emit(r#"{"ok":true}"#)));
    let cfg = stage(json!({"name":"off","kind":"finder","enabled":false,"command":["sh",sh]}));

    let r = run(&cfg, &store, &Registry::new(), t.path());
    assert!(!r.ok);
    assert_eq!(r.summary, "disabled");
    assert_eq!(r.failure, None);
    assert!(!marker.exists(), "disabled stage must not run");
    assert_eq!(last_run(&store, "off").unwrap(), None);
    assert!(all_events(&store).is_empty());
}

#[test]
fn unavailable_account_skips_the_stage_without_failing_it() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let marker = t.path().join("ran");
    let sh = script(t.path(), "codex", &format!("touch '{}'\n{}", marker.display(), emit(r#"{"ok":true}"#)));
    let cfg = stage(json!({
        "name": "finder", "kind": "finder", "enabled": true,
        "command": ["sh", sh], "needs": {"account": "codex"}
    }));

    let asked = RefCell::new(Vec::new());
    let refuse = |account: &str| {
        asked.borrow_mut().push(account.to_string());
        Err::<(), String>("codex is limited".into())
    };
    let r = run_stage(&cfg, &store, &Registry::new(), t.path(), &refuse, now()).unwrap();

    assert_eq!(asked.borrow().as_slice(), ["codex".to_string()]);
    assert!(!r.ok);
    assert_eq!(r.failure, None, "a skip is not a failure");
    assert_eq!(r.summary, "skipped: codex is limited");
    assert!(!marker.exists(), "skipped stage must not run");
    assert!(all_events(&store).is_empty());
    assert_eq!(store.kv_get("stage.finder.last_error").unwrap(), None);
}

// ----- graph -----------------------------------------------------------------------------------

fn terra_policy() -> Policy {
    policy(json!({
        "name": "terra-priority", "enabled": true, "effect": "prefer",
        "when": "signal.terra_exclusive", "unit_filter": "unit.terra or unit.ci"
    }))
}

#[test]
fn policy_on_a_disabled_producer_is_reported() {
    let stages = [stage(json!({
        "name": "terra-snapshot", "kind": "check", "enabled": false,
        "outputs": ["signal:terra_exclusive"], "run": "internal:x"
    }))];
    let problems = check_graph(&stages, &[terra_policy()]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].stage, "terra-priority");
    assert!(problems[0].message.contains("signal.terra_exclusive"), "{}", problems[0].message);
    assert!(problems[0].message.contains("can never change"));
}

#[test]
fn policy_with_an_enabled_producer_is_clean() {
    let stages = [stage(json!({
        "name": "terra-snapshot", "kind": "check", "enabled": true,
        "outputs": ["signal:terra_exclusive"], "run": "internal:x"
    }))];
    assert!(check_graph(&stages, &[terra_policy()]).is_empty());
}

#[test]
fn unit_filter_signal_reads_are_checked_too() {
    let p = policy(json!({"name":"gate-on-signal","when":"always","unit_filter":"signal.sweep_due"}));
    let problems = check_graph(&[], &[p]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].message.contains("signal.sweep_due"));
}

#[test]
fn disabled_policy_is_not_checked() {
    let mut p = terra_policy();
    p.enabled = false;
    assert!(check_graph(&[], &[p]).is_empty());
}

#[test]
fn input_without_an_enabled_producer_is_reported() {
    let triage = stage(json!({
        "name": "triage", "kind": "triage", "enabled": true, "run": "internal:t",
        "inputs": ["findings"], "outputs": ["queue"]
    }));
    let patrol_off = stage(json!({
        "name": "patrol-finder", "kind": "finder", "enabled": false, "run": "internal:p",
        "outputs": ["findings"]
    }));
    let problems = check_graph(&[triage.clone(), patrol_off], &[]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].stage, "triage");
    assert_eq!(problems[0].message, "input findings has no enabled producer");

    // A disabled consumer is not checked.
    let mut off = triage;
    off.enabled = false;
    assert!(check_graph(&[off], &[]).is_empty());
}

#[test]
fn duplicate_producers_are_warned() {
    let a = stage(json!({"name":"a","kind":"finder","enabled":true,"run":"internal:a","outputs":["findings"]}));
    let b = stage(json!({"name":"b","kind":"finder","enabled":true,"run":"internal:b","outputs":["findings"]}));
    let problems = check_graph(&[a, b], &[]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].message.contains("more than one enabled producer"));
    assert!(problems[0].message.contains("a, b"));
}

#[test]
fn order_puts_producers_first_and_keeps_unrelated_stages_in_place() {
    let c = stage(json!({"name":"c","kind":"check","enabled":true,"run":"internal:c","inputs":["y"]}));
    let d = stage(json!({"name":"d","kind":"metric","enabled":true,"run":"internal:d"}));
    let b = stage(json!({"name":"b","kind":"triage","enabled":true,"run":"internal:b","inputs":["x"],"outputs":["y"]}));
    let a = stage(json!({"name":"a","kind":"finder","enabled":true,"run":"internal:a","outputs":["x"]}));
    assert_eq!(order(&[c, d, b, a]).unwrap(), ["d", "a", "b", "c"]);
}

#[test]
fn order_detects_cycles() {
    let a = stage(json!({"name":"a","kind":"other","enabled":true,"run":"internal:a","inputs":["y"],"outputs":["x"]}));
    let b = stage(json!({"name":"b","kind":"other","enabled":true,"run":"internal:b","inputs":["x"],"outputs":["y"]}));
    let err = order(&[a, b]).unwrap_err();
    assert!(err.contains('a') && err.contains('b'), "{err}");

    let s = stage(json!({"name":"s","kind":"other","enabled":true,"run":"internal:s","inputs":["q"],"outputs":["q"]}));
    assert!(order(&[s]).is_err(), "a stage reading its own output is a cycle");
}

// ----- the example instance --------------------------------------------------------------------

#[test]
fn example_instance_reports_the_terra_priority_problem() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let set = ConfigSet::load(&dir).unwrap_or_else(|errs| {
        for e in &errs {
            eprintln!("{e}");
        }
        panic!("examples/zene failed to load: {} error(s)", errs.len());
    });

    let problems = check_graph(&set.stages.stage, &set.policy.policy);
    assert!(
        problems.iter().any(|p| p.stage == "terra-priority" && p.message.contains("signal.terra_exclusive")),
        "expected the terra-priority problem, got {problems:?}"
    );

    for s in &set.stages.stage {
        assert!(parse_when(&s.schedule).is_ok(), "stage {} schedule {}", s.name, s.schedule);
    }
    for j in &set.schedule.job {
        assert!(job_when(j).is_ok(), "job {} schedule", j.name);
    }
}

#[test]
fn next_due_is_none_for_manual_and_on() {
    assert_eq!(next_due(&When::Manual, None, now()), None);
    assert_eq!(next_due(&When::On("x".into()), None, now()), None);
    assert!(!due(&When::Manual, None, now()));
    assert!(!due(&When::On("x".into()), None, now()));
}

/// D-111: a result's `retry_after_s` holds the stage until then (a skip, not a failure), then it runs.
#[test]
fn retry_after_holds_the_stage_until_then() {
    let t = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let reg = Registry::new();
    let sh = script(t.path(), "busy", &emit(r#"{"ok": false, "summary": "provider busy", "retry_after_s": 300}"#));
    let cfg = stage(json!({"name":"busy","kind":"check","enabled":true,"command":["sh",sh],"outputs":[]}));
    let r = run(&cfg, &store, &reg, t.path());
    assert!(!r.ok && r.failure.is_some(), "{r:?}");
    let held = run_stage(&cfg, &store, &reg, t.path(), &allow, now() + Duration::seconds(299)).unwrap();
    assert!(held.failure.is_none() && held.summary.starts_with("skipped"), "{held:?}");
    let again = run_stage(&cfg, &store, &reg, t.path(), &allow, now() + Duration::seconds(300)).unwrap();
    assert!(again.failure.is_some(), "runs again at the time it named: {again:?}");
}
