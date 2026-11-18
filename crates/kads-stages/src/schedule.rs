//! Schedules for stages and jobs: `manual`, `on:<event>`, `every <duration>` and `at HH:MM [days]`.
//!
//! `At` times are wall-clock times in the local zone (the same convention as `kads doctor`).
//! For a local time that falls in a DST gap, the occurrence is taken as the UTC reading of the
//! naive time; that case is rare and only shifts the run by the zone offset.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use kads_core::config::JobCfg;
use kads_core::timeutil::{parse_days, parse_duration, parse_hhmm};

#[derive(Debug, Clone, PartialEq)]
pub enum When {
    Manual,
    On(String),
    Every(Duration),
    At { time: NaiveTime, days: u8 },
}

/// Parse a stage schedule string: "manual", "on:<event>", "every 10m", "at 06:00" or
/// "at 06:00 Mon-Fri" (days as in `kads_core::timeutil::parse_days`; omitted means every day).
pub fn parse_when(s: &str) -> Result<When, String> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("manual") {
        return Ok(When::Manual);
    }
    if let Some(event) = t.strip_prefix("on:") {
        let event = event.trim();
        return if event.is_empty() { Err("'on:' needs an event name".into()) } else { Ok(When::On(event.into())) };
    }
    if let Some(d) = t.strip_prefix("every ") {
        return every(parse_duration(d)?, s);
    }
    if let Some(rest) = t.strip_prefix("at ") {
        let rest = rest.trim();
        let (time, days) = match rest.split_once(char::is_whitespace) {
            Some((time, days)) => (time, days),
            None => (rest, ""),
        };
        return Ok(When::At { time: parse_hhmm(time)?, days: parse_days(days)? });
    }
    Err(format!("'{s}' is not manual, on:<event>, every <duration> or at HH:MM [days]"))
}

fn every(d: Duration, src: &str) -> Result<When, String> {
    if d <= Duration::zero() {
        return Err(format!("'{src}': the interval must be positive"));
    }
    Ok(When::Every(d))
}

/// The schedule of a `[[job]]`: exactly one of `every` or `at`, with `days` applying to `at`.
pub fn job_when(job: &JobCfg) -> Result<When, String> {
    match (&job.every, &job.at) {
        (Some(_), Some(_)) => Err(format!("job '{}': set exactly one of every or at", job.name)),
        (None, None) => Err(format!("job '{}': set one of every or at", job.name)),
        (Some(e), None) => {
            if !job.days.trim().is_empty() {
                return Err(format!("job '{}': days applies to at, not every", job.name));
            }
            every(parse_duration(e)?, e)
        }
        (None, Some(a)) => Ok(When::At { time: parse_hhmm(a)?, days: parse_days(&job.days)? }),
    }
}

/// Whether the schedule wants a run at `now`, given the last attempt (`None` if never run).
/// `Manual` and `On` are never due here: they run when asked or when their event fires.
pub fn due(w: &When, last_run: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let last_run = sane_last_run(last_run, now);
    match w {
        When::Manual | When::On(_) => false,
        When::Every(d) => match last_run {
            None => true,
            Some(l) => now - l >= *d,
        },
        When::At { time, days } => {
            let today = now.with_timezone(&Local).date_naive();
            let occ = occurrence(today, *time);
            let ran_today = match last_run {
                None => false,
                Some(l) => l >= occ,
            };
            allowed(*days, today) && now >= occ && !ran_today
        }
    }
}

/// The earliest instant at or after `now` at which [`due`] is true, or `None` for `Manual`/`On`
/// (and for a day mask that allows no day). `due(..)` is true exactly when this equals `now`.
pub fn next_due(w: &When, last_run: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let last_run = sane_last_run(last_run, now);
    match w {
        When::Manual | When::On(_) => None,
        When::Every(d) => Some(match last_run {
            None => now,
            Some(l) => (l + *d).max(now),
        }),
        When::At { time, days } => {
            let mut date = now.with_timezone(&Local).date_naive();
            // A week covers every weekday; one more day covers "today already ran, it is late".
            for _ in 0..8 {
                if allowed(*days, date) {
                    let occ = occurrence(date, *time);
                    if !last_run.is_some_and(|l| l >= occ) {
                        return Some(occ.max(now));
                    }
                }
                date = date.succ_opt()?;
            }
            None
        }
    }
}

/// Slack for a last run stamped slightly ahead of `now` (clocks of two writers, rounding).
const CLOCK_SLACK_S: i64 = 120;

/// A last run more than [`CLOCK_SLACK_S`] in the future means the clock was set back (or the stamp
/// was written under a wrong clock). Such a stamp would hold the job until the clock caught up, so
/// it counts as never run: the job runs at once and writes a sane stamp (stream/observe).
fn sane_last_run(last_run: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    last_run.filter(|l| *l <= now + chrono::Duration::seconds(CLOCK_SLACK_S))
}

fn allowed(days: u8, date: NaiveDate) -> bool {
    days & (1 << date.weekday().num_days_from_monday()) != 0
}

/// The UTC instant of `time` on local date `date`.
fn occurrence(date: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
    let naive = date.and_time(time);
    match Local.from_local_datetime(&naive).earliest() {
        Some(t) => t.with_timezone(&Utc),
        None => naive.and_utc(),
    }
}

#[cfg(test)]
mod clock_jump_tests {
    use super::*;

    #[test]
    fn a_last_run_in_the_future_after_a_clock_jump_does_not_hold_the_job() {
        let now = DateTime::parse_from_rfc3339("2026-11-18T10:00:00Z").unwrap().with_timezone(&Utc);
        let every = When::Every(chrono::Duration::minutes(10));
        // The clock was set back a day after the last run was stamped.
        let future = now + chrono::Duration::days(1);
        assert!(due(&every, Some(future), now));
        assert_eq!(next_due(&every, Some(future), now), Some(now));
        // A stamp a minute ahead (slack) is still honoured.
        assert!(!due(&every, Some(now + chrono::Duration::minutes(1)), now));
        let at = When::At { time: NaiveTime::from_hms_opt(0, 0, 0).unwrap(), days: 0x7f };
        assert!(due(&at, Some(future), now), "an at-job is not skipped for the day by a future stamp");
    }
}
