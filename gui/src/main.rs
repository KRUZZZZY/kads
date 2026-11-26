// SPDX-License-Identifier: GPL-2.0-or-later
//! KADS status window (Rune). A read-only view of a kads home: the same view model the
//! `kads status` text and the terminal UI show. Keys: 1-9 or Tab pick a tab, r refreshes, q closes.
//! On the Tasks tab, Up/Down select a run, Enter opens its task card and Esc closes the card.
//!
//! Home: `--home DIR`, else `$KADS_HOME`, else `~/.config/kads/zene`.

mod data;
mod theme;
mod views;
mod worker;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use chrono::{DateTime, Utc};
use rune::{AppSpec, Key, KeyEvent, Tx, Waker};

use data::{CardPane, EventRow, View, is_stale};
use views::Tab;
use worker::{Command, Update};

pub struct State {
    pub tab: Tab,
    /// The last good view model. Kept on failure, so the window shows the last data, marked stale.
    pub view: Option<View>,
    pub built_at: Option<DateTime<Utc>>,
    pub build_ms: u128,
    /// When the last good build arrived, for the stale rule.
    pub last_good: Option<Instant>,
    /// The Log tab's rows, newest first.
    pub log: Vec<EventRow>,
    pub benchmark: Option<kads_stages::Benchmark>,
    pub benchmark_error: Option<String>,
    /// The Tasks tab's selected run (an index into the view's runs).
    pub selected: usize,
    /// The open task card, shown in place of the Tasks list.
    pub card: Option<CardPane>,
    /// The last build error, shown in the footer until a build succeeds.
    pub error: Option<String>,
    pub home: PathBuf,
    /// Stale as of the last poll, so a change of state can request a redraw.
    stale_shown: bool,
    updates: Option<Receiver<Update>>,
    commands: Option<Sender<Command>>,
}

impl State {
    fn new(home: PathBuf) -> State {
        State {
            tab: Tab::Overview,
            view: None,
            built_at: None,
            build_ms: 0,
            last_good: None,
            log: Vec::new(),
            benchmark: None,
            benchmark_error: None,
            selected: 0,
            card: None,
            error: None,
            home,
            stale_shown: false,
            updates: None,
            commands: None,
        }
    }

    pub fn is_stale(&self) -> bool {
        self.last_good.is_some_and(|t| is_stale(t.elapsed()))
    }

    /// Switch tabs. An open task card closes: it belongs to the Tasks tab.
    pub fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.card = None;
    }

    fn apply(&mut self, update: Update) {
        match update {
            Update::Good { view, built_at, build_ms, log, benchmark } => {
                self.view = Some(*view);
                self.built_at = Some(built_at);
                self.build_ms = build_ms;
                self.last_good = Some(Instant::now());
                if let Some(rows) = log {
                    self.log = rows;
                }
                match benchmark {
                    Ok(b) => { self.benchmark = Some(b); self.benchmark_error = None; }
                    Err(e) => self.benchmark_error = Some(e),
                }
                self.error = None;
                let runs = self.view.as_ref().map_or(0, |v| v.runs.len());
                self.selected = self.selected.min(runs.saturating_sub(1));
            }
            Update::Failed(e) => self.error = Some(e),
            Update::Card { unit, text } => self.card = Some(CardPane { unit, text }),
        }
    }
}

/// The home directory: `--home DIR`, else `$KADS_HOME`, else `$HOME/.config/kads/zene`.
pub fn home_from(args: &[String], kads_home: Option<OsString>, home: Option<OsString>) -> PathBuf {
    if let Some(dir) = args.iter().position(|a| a == "--home").and_then(|i| args.get(i + 1)) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = kads_home.filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let base = home.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join(".config").join("kads").join("zene")
}

fn init() -> State {
    let home = home_from(
        rune::extra_args(),
        std::env::var_os("KADS_HOME"),
        std::env::var_os("HOME"),
    );
    State::new(home)
}

/// Start the worker. The window draws "loading..." until the first build arrives.
fn setup(s: &mut State, waker: Waker) {
    let (commands, updates) = worker::spawn(s.home.clone(), waker);
    s.commands = Some(commands);
    s.updates = Some(updates);
}

/// Each frame: take in finished builds, and ask for another poll in a second.
/// Returns true (re-run the view) when a build arrived or the stale state changed.
fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    tx.wake_after(worker::PROBE_EVERY);
    let batch: Vec<Update> = s.updates.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
    let mut changed = !batch.is_empty();
    for update in batch {
        s.apply(update);
    }
    let stale = s.is_stale();
    if stale != s.stale_shown {
        s.stale_shown = stale;
        changed = true;
    }
    changed
}

/// Enter on the Tasks tab: ask the worker for the selected run's task card. The pane shows
/// "loading" until the worker's text arrives.
fn open_card(s: &mut State) -> bool {
    let unit = s.view.as_ref().and_then(|v| v.runs.get(s.selected)).map(|r| r.unit.clone());
    let Some(unit) = unit else { return false };
    if let Some(c) = &s.commands {
        let _ = c.send(Command::Card(unit.clone()));
    }
    s.card = Some(CardPane { unit, text: "loading…".to_string() });
    true
}

fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let tasks = s.tab == Tab::Tasks;
    match &ev.key {
        Key::Text(t) => match t.as_str() {
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                s.set_tab(Tab::from_index(t.parse::<usize>().unwrap_or(1) - 1));
                true
            }
            "r" | "R" => {
                if let Some(c) = &s.commands {
                    let _ = c.send(Command::Refresh);
                }
                true
            }
            "q" | "Q" => {
                tx.close_window();
                true
            }
            _ => false,
        },
        Key::Tab => {
            let next = if ev.mods.shift { s.tab.prev() } else { s.tab.next() };
            s.set_tab(next);
            true
        }
        Key::Up if tasks && s.card.is_none() => {
            s.selected = s.selected.saturating_sub(1);
            true
        }
        Key::Down if tasks && s.card.is_none() => {
            let runs = s.view.as_ref().map_or(0, |v| v.runs.len());
            s.selected = (s.selected + 1).min(runs.saturating_sub(1));
            true
        }
        Key::Enter if tasks && s.card.is_none() => open_card(s),
        Key::Escape if s.card.is_some() => {
            s.card = None;
            true
        }
        _ => false,
    }
}

fn main() {
    rune::run(AppSpec::<State> {
        min_size: Some((880.0, 560.0)),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Zene Status", (1180.0, 820.0), init, views::view)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> Option<OsString> {
        Some(OsString::from(s))
    }

    #[test]
    fn benchmark_refresh_failure_keeps_previous_data_and_recovers() {
        fn update(benchmark: Result<kads_stages::Benchmark, String>) -> Update {
            Update::Good {
                view: Box::new(View::default()), built_at: Utc::now(), build_ms: 0,
                log: None, benchmark,
            }
        }
        fn bench(n: u32) -> kads_stages::Benchmark {
            kads_stages::Benchmark { since: None, fit: kads_stages::benchmark::Logit { a: 0.0, b: 0.0, n }, rows: vec![] }
        }
        let mut state = State::new(PathBuf::new());
        state.apply(update(Ok(bench(3))));
        state.apply(update(Err("read failed".into())));
        assert_eq!(state.benchmark.as_ref().unwrap().fit.n, 3);
        assert_eq!(state.benchmark_error.as_deref(), Some("read failed"));
        state.apply(update(Ok(bench(5))));
        assert_eq!(state.benchmark.as_ref().unwrap().fit.n, 5);
        assert!(state.benchmark_error.is_none());
    }

    #[test]
    fn benchmark_tab_is_reachable_and_wraps() {
        assert_eq!(Tab::from_index(8), Tab::Benchmarks);
        assert_eq!(Tab::Tasks.next(), Tab::Benchmarks);
        assert_eq!(Tab::Benchmarks.next(), Tab::Overview);
        assert_eq!(Tab::Overview.prev(), Tab::Benchmarks);
    }

    #[test]
    fn home_flag_wins_over_environment() {
        let args = vec!["--home".to_string(), "/x/kads".to_string()];
        assert_eq!(home_from(&args, os("/env"), os("/h")), PathBuf::from("/x/kads"));
    }

    #[test]
    fn kads_home_wins_over_the_default() {
        assert_eq!(home_from(&[], os("/env"), os("/h")), PathBuf::from("/env"));
        assert_eq!(home_from(&[], os(""), os("/h")), PathBuf::from("/h/.config/kads/zene"));
    }

    #[test]
    fn default_home_is_under_the_user_config_directory() {
        assert_eq!(home_from(&[], None, os("/home/u")), PathBuf::from("/home/u/.config/kads/zene"));
    }

    #[test]
    fn stale_threshold_is_the_old_apps_sixty_seconds() {
        assert_eq!(crate::data::STALE_AFTER.as_secs(), 60);
    }
}
