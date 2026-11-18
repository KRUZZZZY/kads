//! The `sweep` job: KADS runs the Terra sweeps itself (`[sweep_gate].commands`). Each command here is a
//! tiny shell line that appends `{kind} {train}` to a log, so a test can count the runs.

use chrono::Utc;
use kads_core::config::policy::SweepGateCfg;
use kads_store::Store;
use kads_train::sweep::{self, SweepPick, SweepRecord};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

const BASE: &str = "050/m0-train-35";

struct Env {
    _dir: TempDir,
    log: PathBuf,
    store: Store,
    cfg: SweepGateCfg,
}

/// A gate with both kinds; each command appends one line to the log and exits with `exit`.
fn env_with(exit: i32) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("runs.log");
    let mut commands = BTreeMap::new();
    for kind in ["buttons", "session"] {
        let line = format!("echo {{kind}} {{train}} >> '{}'; exit {exit}", log.display());
        commands.insert(kind.to_string(), vec!["sh".to_string(), "-c".to_string(), line]);
    }
    let cfg = SweepGateCfg { enabled: true, activate_after_train: 26, commands, ..SweepGateCfg::default() };
    Env { _dir: dir, log, store: Store::open_in_memory().unwrap(), cfg }
}

fn env() -> Env {
    env_with(0)
}

impl Env {
    fn job(&self) -> String {
        sweep::sweep_job(&self.store, &self.cfg, BASE, Utc::now()).unwrap()
    }

    fn status(&self, kind: &str) -> Option<String> {
        sweep::sweep_record(&self.store, BASE, kind).unwrap().map(|r| r.status)
    }

    fn runs(&self) -> Vec<String> {
        fs::read_to_string(&self.log).unwrap_or_default().lines().map(str::to_string).collect()
    }

    fn put(&self, kind: &str, status: &str) {
        let now = Utc::now();
        let rec = SweepRecord {
            train: "m0-train-35".into(),
            kind: kind.into(),
            status: status.into(),
            started: now.to_rfc3339(),
            at: now.to_rfc3339(),
            summary: String::new(),
        };
        sweep::write_record(&self.store, &rec, now).unwrap();
    }
}

#[test]
fn sweep_job_runs_a_missing_kind_and_records_complete() {
    let e = env();
    assert_eq!(e.job(), "sweep buttons for m0-train-35: complete");
    assert_eq!(e.status("buttons").as_deref(), Some("complete"));
    // One sweep per job run: session is untouched until the next run.
    assert_eq!(e.status("session"), None);
    assert_eq!(e.runs(), vec!["buttons m0-train-35"]);

    assert_eq!(e.job(), "sweep session for m0-train-35: complete");
    assert_eq!(e.status("session").as_deref(), Some("complete"));
    assert_eq!(e.runs(), vec!["buttons m0-train-35", "session m0-train-35"]);
}

#[test]
fn sweep_job_does_not_rerun_a_complete_or_failed_sweep() {
    let e = env();
    e.put("buttons", "complete");
    e.put("session", "failed");
    assert_eq!(e.job(), "nothing to sweep");
    assert!(e.runs().is_empty());
    assert_eq!(e.status("buttons").as_deref(), Some("complete"));
    assert_eq!(e.status("session").as_deref(), Some("failed"));
}

#[test]
fn sweep_job_records_a_nonzero_exit_as_failed() {
    let e = env_with(3);
    assert_eq!(e.job(), "sweep buttons for m0-train-35: failed (exit 3)");
    assert_eq!(e.status("buttons").as_deref(), Some("failed"));
    // A failed sweep is finished: the next run moves on to session, and then has nothing to do.
    assert_eq!(e.job(), "sweep session for m0-train-35: failed (exit 3)");
    assert_eq!(e.job(), "nothing to sweep");
    assert_eq!(e.runs().len(), 2);
}

#[test]
fn sweep_job_does_not_start_while_running() {
    let e = env();
    e.put("buttons", "running");
    e.put("session", "running");
    assert_eq!(e.job(), "sweep buttons, session for m0-train-35 still running");
    assert!(e.runs().is_empty());
    assert_eq!(e.status("buttons").as_deref(), Some("running"));

    // A running kind is skipped, not restarted; another kind with no record may still run.
    let e = env();
    e.put("buttons", "running");
    assert_eq!(e.job(), "sweep session for m0-train-35: complete");
    assert_eq!(e.status("buttons").as_deref(), Some("running"));
    assert_eq!(e.runs(), vec!["session m0-train-35"]);
}

#[test]
fn sweep_job_retries_after_error() {
    let e = env();
    e.put("buttons", "error");
    e.put("session", "complete");
    assert_eq!(e.job(), "sweep buttons for m0-train-35: complete");
    assert_eq!(e.status("buttons").as_deref(), Some("complete"));
    assert_eq!(e.runs(), vec!["buttons m0-train-35"]);
}

#[test]
fn sweep_job_records_error_when_the_command_cannot_start() {
    let mut e = env();
    e.cfg.commands.insert("buttons".into(), vec!["/nonexistent/kads-sweep-command".into()]);
    let line = e.job();
    assert!(line.starts_with("sweep buttons for m0-train-35: error"), "{line}");
    assert_eq!(e.status("buttons").as_deref(), Some("error"));
    // The error is retried on the next run (and errors again), never treated as finished.
    match sweep::next_sweep(&e.store, &e.cfg, BASE).unwrap() {
        SweepPick::Run { kind, .. } => assert_eq!(kind, "buttons"),
        other => panic!("expected a retry of buttons, got {other:?}"),
    }
}

#[test]
fn sweep_job_does_nothing_with_the_gate_off() {
    let mut e = env();
    e.cfg.enabled = false;
    assert_eq!(e.job(), "gate off");
    assert!(e.runs().is_empty());
    assert_eq!(e.status("buttons"), None);

    // Before the activation train the gate is not active either.
    let mut e = env();
    e.cfg.activate_after_train = 36;
    assert_eq!(e.job(), "gate off");
    assert!(e.runs().is_empty());
}

#[test]
fn sweep_job_runs_in_advisory_mode_too() {
    let mut e = env();
    e.cfg.mode = "advisory".into();
    assert_eq!(e.job(), "sweep buttons for m0-train-35: complete");
    assert_eq!(e.status("buttons").as_deref(), Some("complete"));
}

#[test]
fn sweep_job_skips_a_kind_with_no_command() {
    let mut e = env();
    e.cfg.commands.remove("buttons");
    assert_eq!(e.job(), "sweep session for m0-train-35: complete");
    assert_eq!(e.job(), "nothing to sweep");
    assert_eq!(e.status("buttons"), None);
}

#[test]
fn sweep_command_placeholders_use_the_summary_fill() {
    let argv = vec!["run".to_string(), "--train={train}".to_string(), "{kind}/{train}".to_string()];
    assert_eq!(
        sweep::fill_command(&argv, BASE, "session"),
        vec!["run".to_string(), "--train=m0-train-35".to_string(), "session/m0-train-35".to_string()]
    );
}

/// A sweep the old runner already finished left its SUMMARY and no record. The gate counts it as
/// done, so the job must not run it again.
#[test]
fn sweep_job_does_not_rerun_a_sweep_whose_summary_is_already_there() {
    let mut e = env();
    let root = e.log.parent().unwrap().to_path_buf();
    e.cfg.kinds = vec!["buttons".to_string(), "session".to_string()];
    e.cfg.summary = format!("{}/{{kind}}/{{train}}/SUMMARY.md", root.display());
    let done = root.join("buttons").join("m0-train-35");
    fs::create_dir_all(&done).unwrap();
    fs::write(done.join("SUMMARY.md"), "done").unwrap();
    e.job();
    assert_eq!(e.runs(), vec!["session m0-train-35".to_string()], "only the kind with no SUMMARY runs");
    assert_eq!(e.status("buttons"), None);
}

// ---- D-91: {base}, stale records, preflight, findings through intake -----------------------

#[test]
fn commands_get_the_full_base_as_well_as_the_train() {
    let argv = vec!["run".to_string(), "--train".to_string(), "{base}".to_string(), "{train}/{kind}".to_string()];
    assert_eq!(
        sweep::fill_command(&argv, BASE, "buttons"),
        vec!["run", "--train", "050/m0-train-35", "m0-train-35/buttons"]
    );
}

#[test]
fn a_stale_running_record_is_recovered_and_run_again() {
    let e = env();
    let old = Utc::now() - chrono::Duration::hours(7);
    let rec = SweepRecord {
        train: "m0-train-35".into(),
        kind: "buttons".into(),
        status: "running".into(),
        started: old.to_rfc3339(),
        at: old.to_rfc3339(),
        summary: String::new(),
    };
    sweep::write_record(&e.store, &rec, old).unwrap();
    // A fresh running record is left alone (another process may be running it).
    e.put("session", "running");
    let recovered = sweep::recover_stale(&e.store, &e.cfg, BASE, Utc::now()).unwrap();
    assert_eq!(recovered, vec!["buttons"]);
    assert_eq!(e.status("buttons").as_deref(), Some("error"));
    assert_eq!(e.status("session").as_deref(), Some("running"));
    assert_eq!(e.job(), "sweep buttons for m0-train-35: complete", "an error record is due again");
}

#[test]
fn a_failing_preflight_says_why_and_writes_no_record() {
    let mut e = env();
    e.cfg.preflight = vec!["sh".into(), "-c".into(), "echo 'pinned build is not {train}'; exit 3".into()];
    let why = sweep::preflight(&e.cfg, BASE, "buttons").unwrap_err();
    assert!(why.contains("exited 3") && why.contains("pinned build is not m0-train-35"), "{why}");
    e.cfg.preflight = vec!["true".into()];
    assert!(sweep::preflight(&e.cfg, BASE, "buttons").is_ok());
    assert_eq!(e.status("buttons"), None);
}

fn ingest_config(dir: &std::path::Path, findings: &std::path::Path) -> kads_core::config::ConfigSet {
    let policy = format!(
        "[sweep_gate]\nenabled = true\nmode = \"advisory\"\nkinds = [\"buttons\", \"session\"]\nitem_filter = 'unit.terra'\nsummary = \"{}/{{kind}}/runs/{{train}}/SUMMARY.md\"\nfindings = [\"{}\"]\n",
        dir.display(),
        findings.display()
    );
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("policy.toml".to_string(), policy);
    kads_core::config::from_sources(dir, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

#[test]
fn findings_of_the_sweep_enter_through_intake_once() {
    let dir = tempfile::tempdir().unwrap();
    let queue = dir.path().join("easy.jsonl");
    let run = dir.path().join("buttons/runs/m0-train-35");
    let other = dir.path().join("buttons/runs/m0-train-34");
    let row = |cluster: &str, title: &str, run: &std::path::Path, line: u32| {
        serde_json::json!({
            "cluster": cluster, "title": title, "file": "src/gui/Mixer.cpp", "line": line,
            "urgent": cluster.ends_with('u'), "difficulty": "easy", "angle": "gui-sweep",
            "report_evidence": [format!("{}/results.jsonl", run.display()), ""],
            "text": format!("GUI SWEEP FAILURE: {title}"),
        })
        .to_string()
    };
    let lines = [
        row("gui-1118-mute-u", "Mute button does nothing", &run, 120),
        row("gui-1118-solo", "Solo button does nothing", &run, 300),
        // The same defect through another control: one unit, the other kept as its duplicate.
        row("gui-1118-mute-menu", "Mute button does nothing", &run, 124),
        // Another train's sweep: not this one's finding.
        row("gui-1117-old", "Old finding", &other, 1),
        "not json".to_string(),
    ];
    fs::write(&queue, lines.join("\n")).unwrap();
    let set = ingest_config(dir.path(), &queue);
    let store = Store::open_in_memory().unwrap();
    let got = sweep::ingest_findings(&store, &set, BASE, "buttons", Utc::now()).unwrap();
    assert_eq!((got.rows, got.queued, got.duplicates, got.known, got.unreadable), (3, 2, 1, 0, 1), "{got:?}");
    let mute = store.get_unit("gui-1118-mute-u").unwrap().unwrap();
    assert!(mute.urgent);
    assert_eq!(mute.data["terra"], serde_json::json!(true));
    assert_eq!(mute.data["sweep"]["train"], serde_json::json!("m0-train-35"));
    assert_eq!(mute.data["intake"]["source"], serde_json::json!("sweep"));
    assert_eq!(store.get_unit("gui-1118-mute-menu").unwrap().unwrap().merged_into.as_deref(), Some("gui-1118-mute-u"));
    assert!(store.get_unit("gui-1117-old").unwrap().is_none());

    // Read again (the next job run, or a restart): nothing new, nothing written twice.
    let again = sweep::ingest_findings(&store, &set, BASE, "buttons", Utc::now()).unwrap();
    assert_eq!((again.rows, again.queued, again.duplicates, again.known), (3, 0, 0, 3), "{again:?}");
}
