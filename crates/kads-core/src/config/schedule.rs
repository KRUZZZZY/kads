//! schedule.toml: recurring and one-off jobs (`[[job]]`) that run a named task.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ScheduleFile {
    pub job: Vec<JobCfg>,
    /// `[quiet_hours]`: a daily window in which only the `urgent` notification categories are sent
    /// at once; the rest wait and are sent together when the window ends (DESIGN-ROLES §10.5).
    pub quiet_hours: Option<QuietHours>,
    /// `[[pause_window]]`: owner-requested pauses of dispatch, the merge train, CI or named jobs (D-66).
    #[serde(default)]
    pub pause_window: Vec<PauseWindow>,
}

/// `[[pause_window]]` (D-66). One window, either on one date (`date`) or on `days`. While it is
/// active, each thing in `stops` is refused or reported skipped. Nothing already running is stopped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PauseWindow {
    pub name: String,
    /// Local start time, `HH:MM`.
    pub start: String,
    /// Local end time, `HH:MM`. At or before `start` crosses midnight.
    pub end: String,
    /// `local` (the default), `UTC`, `+HH:MM`, or `Europe/London` (the only named zone; see D-66).
    #[serde(default = "local_zone")]
    pub tz: String,
    /// One-off: the local date `YYYY-MM-DD` on which the window starts. Mutually exclusive with `days`.
    #[serde(default)]
    pub date: Option<String>,
    /// Recurring: `Mon-Fri`, `Sat,Sun` and so on. Empty or `daily` means every day. Used without `date`.
    #[serde(default)]
    pub days: String,
    /// What the window stops: `dispatch`, `train`, `ci`, or `schedule:<job name>`.
    #[serde(default)]
    pub stops: Vec<String>,
    /// False keeps the window in the file but inert (the expired 2026-11-12 example is false).
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Owner note, shown in the explanation and in the job's skipped line.
    #[serde(default)]
    pub note: String,
}

/// What a pause can stop: the dispatch tick, or one scheduled job.
#[derive(Debug, Clone, Copy)]
pub enum PauseTarget<'a> {
    Dispatch,
    Job(&'a JobCfg),
}

/// An active pause: the window's name, when it ends, and the stop that matched.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivePause {
    pub name: String,
    pub until: chrono::DateTime<chrono::Utc>,
    pub stop: String,
    pub note: String,
}

impl PauseWindow {
    /// The time window this pause covers, or the reason it is malformed.
    pub fn window(&self) -> Result<crate::timeutil::TimeWindow, String> {
        match &self.date {
            Some(d) => crate::timeutil::TimeWindow::once(d, &self.start, &self.end, &self.tz),
            None => crate::timeutil::TimeWindow::parse(&self.days, &self.start, &self.end, &self.tz),
        }
    }

    /// The stop in `stops` that applies to `target`, if any.
    pub fn stop_for(&self, target: PauseTarget<'_>) -> Option<&str> {
        self.stops.iter().map(String::as_str).find(|s| match target {
            PauseTarget::Dispatch => *s == "dispatch",
            PauseTarget::Job(job) => match *s {
                "train" => job.task == "train",
                "ci" => job.task == "ci",
                other => other.strip_prefix("schedule:") == Some(job.name.as_str()),
            },
        })
    }
}

/// The first enabled pause window active at `now` that stops `target`. Windows are read in file order.
pub fn active_pause(f: &ScheduleFile, now: chrono::DateTime<chrono::Utc>, target: PauseTarget<'_>) -> Option<ActivePause> {
    f.pause_window.iter().filter(|p| p.enabled).find_map(|p| {
        let stop = p.stop_for(target)?;
        let until = p.window().ok()?.active_until(now)?;
        Some(ActivePause { name: p.name.clone(), until, stop: stop.to_string(), note: p.note.clone() })
    })
}

/// `[quiet_hours]`. Times are `HH:MM`; `to` at or before `from` crosses midnight.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    pub from: String,
    pub to: String,
    /// `local` (the default), `UTC` or `+HH:MM`.
    #[serde(default = "local_zone")]
    pub tz: String,
    /// Categories sent at once during the window.
    #[serde(default = "stall_urgent")]
    pub urgent: Vec<String>,
}

fn local_zone() -> String {
    "local".into()
}

fn stall_urgent() -> Vec<String> {
    vec!["stall".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct JobCfg {
    pub name: String,
    pub task: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub every: Option<String>,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub days: String,
    #[serde(default)]
    pub jitter_s: u64,
}

fn yes() -> bool {
    true
}
