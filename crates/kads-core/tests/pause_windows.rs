//! `[[pause_window]]` (D-66): inside and outside the window, the Europe/London boundary, a one-off
//! date, recurring days, the stop filter, and the validation rules.

use chrono::{TimeZone, Utc};
use kads_core::config::{active_pause, PauseTarget, ScheduleFile};
use kads_core::timeutil::{london_offset_secs, parse_zone, TimeWindow, Zone};

const PAUSE: &str = r#"
[[job]]
name = "merge-train"
task = "train"
every = "1h"

[[job]]
name = "nightly-ci"
task = "ci"
at = "03:00"

[[job]]
name = "digest"
task = "digest"
at = "09:00"

[[pause_window]]
name = "owner-evening"
start = "19:00"
end = "21:00"
tz = "Europe/London"
date = "2026-11-12"
stops = ["dispatch", "train", "ci"]
note = "owner asked for a pause"
"#;

fn schedule(text: &str) -> ScheduleFile {
    toml::from_str(text).expect("schedule parses")
}

fn job<'a>(f: &'a ScheduleFile, name: &str) -> &'a kads_core::config::JobCfg {
    f.job.iter().find(|j| j.name == name).expect("job exists")
}

#[test]
fn inside_and_outside_the_one_off_window() {
    let f = schedule(PAUSE);
    // 2026-11-12 is after the clocks went back, so London is UTC here.
    let before = Utc.with_ymd_and_hms(2026, 11, 12, 18, 59, 0).unwrap();
    assert!(active_pause(&f, before, PauseTarget::Dispatch).is_none());
    let inside = Utc.with_ymd_and_hms(2026, 11, 12, 19, 0, 0).unwrap();
    let hit = active_pause(&f, inside, PauseTarget::Dispatch).expect("active at 19:00");
    assert_eq!(hit.name, "owner-evening");
    assert_eq!(hit.until, Utc.with_ymd_and_hms(2026, 11, 12, 21, 0, 0).unwrap());
    assert_eq!(hit.note, "owner asked for a pause");
    let end = Utc.with_ymd_and_hms(2026, 11, 12, 21, 0, 0).unwrap();
    assert!(active_pause(&f, end, PauseTarget::Dispatch).is_none(), "the end is exclusive");
}

#[test]
fn a_one_off_date_does_not_repeat_on_another_day() {
    let f = schedule(PAUSE);
    let next_day = Utc.with_ymd_and_hms(2026, 11, 13, 19, 30, 0).unwrap();
    assert!(active_pause(&f, next_day, PauseTarget::Dispatch).is_none());
}

#[test]
fn europe_london_follows_summer_time_and_the_boundary_is_exact() {
    // 2026: BST starts 01:00 UTC on Sun 29 March and ends 01:00 UTC on Sun 25 October.
    let start = Utc.with_ymd_and_hms(2026, 3, 29, 1, 0, 0).unwrap();
    assert_eq!(london_offset_secs(start), 3600);
    assert_eq!(london_offset_secs(start - chrono::Duration::seconds(1)), 0);
    let end = Utc.with_ymd_and_hms(2026, 10, 25, 1, 0, 0).unwrap();
    assert_eq!(london_offset_secs(end), 0);
    assert_eq!(london_offset_secs(end - chrono::Duration::seconds(1)), 3600);
    // Midsummer: a 19:00-21:00 London window is 18:00-20:00 UTC.
    let w = TimeWindow::once("2026-07-01", "19:00", "21:00", "Europe/London").unwrap();
    assert!(w.active_until(Utc.with_ymd_and_hms(2026, 7, 1, 17, 59, 0).unwrap()).is_none());
    assert!(w.active_until(Utc.with_ymd_and_hms(2026, 7, 1, 18, 0, 0).unwrap()).is_some());
    // The same wall clock in UTC is two hours later.
    let utc = TimeWindow::once("2026-07-01", "19:00", "21:00", "UTC").unwrap();
    assert!(utc.active_until(Utc.with_ymd_and_hms(2026, 7, 1, 18, 0, 0).unwrap()).is_none());
    assert_eq!(parse_zone("europe/london").unwrap(), Zone::London);
    assert!(parse_zone("America/New_York").is_err());
}

#[test]
fn recurring_days_skip_the_weekend() {
    let f = schedule(
        r#"
[[pause_window]]
name = "weekday-mornings"
start = "09:00"
end = "10:00"
tz = "Europe/London"
days = "Mon-Fri"
stops = ["dispatch"]
"#,
    );
    // 2026-11-14 is a Saturday, 2026-11-16 a Monday (GMT, so London is UTC).
    assert!(active_pause(&f, Utc.with_ymd_and_hms(2026, 11, 14, 9, 30, 0).unwrap(), PauseTarget::Dispatch).is_none());
    assert!(active_pause(&f, Utc.with_ymd_and_hms(2026, 11, 16, 9, 30, 0).unwrap(), PauseTarget::Dispatch).is_some());
}

#[test]
fn the_stops_choose_what_is_paused() {
    let f = schedule(PAUSE);
    let t = Utc.with_ymd_and_hms(2026, 11, 12, 19, 30, 0).unwrap();
    assert!(active_pause(&f, t, PauseTarget::Job(job(&f, "merge-train"))).is_some(), "train stopped");
    assert!(active_pause(&f, t, PauseTarget::Job(job(&f, "nightly-ci"))).is_some(), "ci stopped");
    assert!(active_pause(&f, t, PauseTarget::Job(job(&f, "digest"))).is_none(), "digest not listed");
    let only_job = schedule(&PAUSE.replace(r#"stops = ["dispatch", "train", "ci"]"#, r#"stops = ["schedule:digest"]"#));
    assert!(active_pause(&only_job, t, PauseTarget::Dispatch).is_none());
    assert!(active_pause(&only_job, t, PauseTarget::Job(job(&only_job, "digest"))).is_some());
    assert!(active_pause(&only_job, t, PauseTarget::Job(job(&only_job, "merge-train"))).is_none());
}

#[test]
fn a_disabled_window_is_inert_even_inside_its_time() {
    let f = schedule(&PAUSE.replace("note = \"owner asked for a pause\"", "enabled = false"));
    let t = Utc.with_ymd_and_hms(2026, 11, 12, 19, 30, 0).unwrap();
    assert!(active_pause(&f, t, PauseTarget::Dispatch).is_none());
}

mod validation {
    use kads_core::config::{from_sources, ConfigError, ConfigSet};
    use std::collections::BTreeMap;
    use std::path::Path;

    fn load(schedule: &str) -> Result<ConfigSet, Vec<ConfigError>> {
        let mut sources = BTreeMap::new();
        sources.insert("repo.toml".to_string(), "[repo]\nname = \"t\"\npath = \"/tmp/t\"\n".to_string());
        sources.insert("schedule.toml".to_string(), schedule.to_string());
        from_sources(Path::new("."), &sources)
    }

    fn refused(schedule: &str, needle: &str) {
        let errs = load(schedule).expect_err("must be refused");
        assert!(
            errs.iter().any(|e| e.message.contains(needle)),
            "expected '{needle}' in {:?}",
            errs.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn date_and_days_together_are_refused() {
        refused(
            "[[pause_window]]\nname = \"w\"\nstart = \"19:00\"\nend = \"21:00\"\ndate = \"2026-11-12\"\ndays = \"Mon\"\nstops = [\"dispatch\"]\n",
            "sets both date and days",
        );
    }

    #[test]
    fn unknown_stops_and_missing_jobs_are_refused() {
        refused(
            "[[pause_window]]\nname = \"w\"\nstart = \"19:00\"\nend = \"21:00\"\nstops = [\"deploy\"]\n",
            "stop 'deploy' is not dispatch",
        );
        refused(
            "[[pause_window]]\nname = \"w\"\nstart = \"19:00\"\nend = \"21:00\"\nstops = [\"schedule:ghost\"]\n",
            "stop 'schedule:ghost'",
        );
        refused("[[pause_window]]\nname = \"w\"\nstart = \"19:00\"\nend = \"21:00\"\nstops = []\n", "stops must name");
    }

    #[test]
    fn bad_times_zone_and_equal_ends_are_refused() {
        refused("[[pause_window]]\nname = \"w\"\nstart = \"25:00\"\nend = \"21:00\"\nstops = [\"dispatch\"]\n", "start: bad time");
        refused(
            "[[pause_window]]\nname = \"w\"\nstart = \"19:00\"\nend = \"21:00\"\ntz = \"Mars/Olympus\"\nstops = [\"dispatch\"]\n",
            "tz: unsupported time zone",
        );
        refused("[[pause_window]]\nname = \"w\"\nstart = \"19:00\"\nend = \"19:00\"\nstops = [\"dispatch\"]\n", "start and end are equal");
    }

    #[test]
    fn an_expired_enabled_window_warns_and_a_disabled_one_does_not() {
        let expired = "[[pause_window]]\nname = \"old\"\nstart = \"19:00\"\nend = \"21:00\"\ntz = \"Europe/London\"\ndate = \"2026-11-12\"\nstops = [\"dispatch\"]\n";
        let set = load(expired).expect("an expired window still loads");
        assert!(set.warnings.iter().any(|w| w.contains("pause_window old expired on 2026-11-12")));
        let disabled = format!("{expired}enabled = false\n");
        let set = load(&disabled).expect("disabled window loads");
        assert!(!set.warnings.iter().any(|w| w.contains("pause_window")));
    }
}
