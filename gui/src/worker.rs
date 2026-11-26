// SPDX-License-Identifier: GPL-2.0-or-later
//! Background worker. Once a second it asks the store for its largest event id (a read-only
//! probe). It builds a full snapshot when that id moves, every 15 s, or on a refresh command.
//! Each build is sent as one `Update`, and the Rune waker is called so the window redraws.
//! A task card (the Tasks tab's Enter) is built on this thread too, by the shared
//! `kads_job::task_card::task_card`. The window thread never touches the store.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use kads_core::config::ConfigSet;
use kads_core::records::EventRecord;
use kads_job::task_card::{Format, task_card};
use kads_store::{EventFilter, Store};

use crate::data::{EventRow, View, parse_view};

/// The change probe runs at this interval.
pub const PROBE_EVERY: Duration = Duration::from_secs(1);
/// A full rebuild happens at least this often, even with no change.
pub const REFRESH_EVERY: Duration = Duration::from_secs(15);
/// After a failed build the next try comes this soon (a busy store, a config mid-edit).
pub const RETRY_EVERY: Duration = Duration::from_secs(3);
/// Rows in the Log tab.
const LOG_ROWS: usize = 200;
/// Event text is cut to this many characters (the view model's limit).
const SUMMARY_CHARS: usize = 220;

/// Messages from the window to the worker.
pub enum Command {
    /// Rebuild now, whatever the probe says.
    Refresh,
    /// Build the task card (text form) of this unit and send it back as `Update::Card`.
    Card(String),
}

/// Messages from the worker to the window: one per build attempt.
pub enum Update {
    Good {
        view: Box<View>,
        built_at: DateTime<Utc>,
        build_ms: u128,
        /// `None` when the log query failed: keep the previous log.
        log: Option<Vec<EventRow>>,
        benchmark: Result<kads_stages::Benchmark, String>,
    },
    Failed(String),
    /// A task card, or the reason it could not be built (the text then starts with "cannot").
    Card { unit: String, text: String },
}

/// Start the worker thread. `wake` is the Rune waker, called after every update.
pub fn spawn(home: PathBuf, wake: rune::Waker) -> (Sender<Command>, Receiver<Update>) {
    let (update_tx, update_rx) = mpsc::channel();
    let (command_tx, command_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("kads-gui-worker".into())
        .spawn(move || run(&home, &command_rx, &update_tx, &*wake))
        .expect("cannot start the kads-gui worker thread");
    (command_tx, update_rx)
}

fn run(home: &Path, commands: &Receiver<Command>, updates: &Sender<Update>, wake: &dyn Fn()) {
    let mut probe: Option<Store> = None;
    let mut seen: Option<i64> = None;
    let mut last_build: Option<Instant> = None;
    let mut force = true;
    let mut failing = false;
    loop {
        // Every store call on this thread is guarded: one panic here used to end the thread, and
        // the window then waited for data forever (2026-11-26).
        if probe.is_none() {
            probe = guarded(|| open_probe(home)).and_then(Result::ok);
        }
        // After a failed build, try again soon: the window shows nothing until one succeeds.
        let every = if failing { RETRY_EVERY } else { REFRESH_EVERY };
        let mut due = force || last_build.is_none_or(|t| t.elapsed() >= every);
        let id = probe.as_ref().map(|s| guarded(|| s.max_event_id()));
        match id {
            Some(Some(Ok(id))) => {
                if seen != Some(id) {
                    seen = Some(id);
                    due = true;
                }
            }
            Some(_) => probe = None,
            None => {}
        }
        if due {
            force = false;
            last_build = Some(Instant::now());
            let update = build(home, probe.as_ref());
            failing = matches!(update, Update::Failed(_));
            if updates.send(update).is_err() {
                return;
            }
            wake();
        }
        match commands.recv_timeout(PROBE_EVERY) {
            Ok(Command::Refresh) => force = true,
            Ok(Command::Card(unit)) => {
                let text = guarded(|| card_text(home, &unit))
                    .unwrap_or_else(|| "cannot build the task card: the builder panicked".to_string());
                if updates.send(Update::Card { unit, text }).is_err() {
                    return;
                }
                wake();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Run `f`, turning a panic into None so the worker thread lives on.
fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

/// One snapshot build. A panic in the view model (a config shape this build did not expect) is
/// caught and reported like any other failure, so the worker keeps running and the window keeps
/// its last good data instead of going stale for good.
fn build(home: &Path, probe: Option<&Store>) -> Update {
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kads_ui::snapshot(home, None) {
        Ok(snap) => {
            let log = probe
                .and_then(|s| s.events(&EventFilter { limit: Some(LOG_ROWS), ..Default::default() }).ok())
                .map(|events| events.iter().map(log_row).collect());
            Update::Good {
                view: Box::new(parse_view(&snap.vm)),
                built_at: snap.built_at,
                build_ms: snap.build_ms,
                log,
                benchmark: probe
                    .ok_or_else(|| "cannot open the store".to_string())
                    .and_then(|store| kads_stages::compute_benchmark(store, None).map_err(|e| format!("{e:#}"))),
            }
        }
        Err(e) => Update::Failed(format!("{e:#}")),
    }));
    built.unwrap_or_else(|p| {
        let why = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string());
        Update::Failed(format!("building the view panicked: {why}"))
    })
}

/// The task card of one unit, as text. A failure is returned as one line that says why.
fn card_text(home: &Path, unit: &str) -> String {
    let built = ConfigSet::load_lenient(home)
        .map_err(|errs| errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))
        .and_then(|cfg| {
            let db = home.join(&cfg.repo.paths.state_dir).join("kads.db");
            let store = Store::open_read_only(&db).map_err(|e| e.to_string())?;
            task_card(&store, &cfg, unit, Format::Text).map_err(|e| format!("{e:#}"))
        });
    match built {
        Ok(text) => text,
        Err(e) => format!("cannot build the task card: {e}"),
    }
}

/// A read-only store handle for the probe and the log. Fails while the home has no store yet.
fn open_probe(home: &Path) -> Result<Store, String> {
    let cfg = ConfigSet::load_lenient(home).map_err(|errs| {
        errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    })?;
    let db = home.join(&cfg.repo.paths.state_dir).join("kads.db");
    Store::open_read_only(&db).map_err(|e| e.to_string())
}

fn log_row(e: &EventRecord) -> EventRow {
    let summary: String = e.summary.chars().take(SUMMARY_CHARS).collect();
    EventRow {
        t: e.at.with_timezone(&Local).format("%H:%M:%S").to_string(),
        kind: e.kind.as_str().to_string(),
        noise: summary.starts_with("autoscale:"),
        msg: summary,
    }
}
