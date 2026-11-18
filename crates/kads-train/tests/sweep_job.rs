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
