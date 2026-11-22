//! Durations ("15s", "10m", "3h", "2d"), day specs ("Mon-Fri", "Sat,Sun"), time windows that may
//! cross midnight, and the small set of time zones the config accepts ("UTC", "local", "+01:00").

use chrono::{DateTime, Datelike, Duration, FixedOffset, Local, NaiveDate, NaiveTime, Offset, TimeZone, Utc, Weekday};

pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty duration".into());
    }
    let (num, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(t.len()));
    let n: f64 = num.parse().map_err(|_| format!("bad duration '{s}' (use e.g. 15s, 10m, 3h, 2d)"))?;
    let secs = match unit.trim() {
        "" | "s" | "sec" | "secs" => n,
        "m" | "min" | "mins" => n * 60.0,
        "h" | "hr" | "hours" => n * 3600.0,
        "d" | "day" | "days" => n * 86400.0,
        "w" | "week" | "weeks" => n * 7.0 * 86400.0,
        u => return Err(format!("bad duration unit '{u}' in '{s}' (use s, m, h, d, w)")),
    };
    Ok(Duration::milliseconds((secs * 1000.0) as i64))
}

pub fn fmt_duration(d: Duration) -> String {
    let s = d.num_seconds();
    if s < 0 {
        return format!("-{}", fmt_duration(-d));
    }
    if s < 120 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 3 * 86400 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d{}h", s / 86400, (s % 86400) / 3600)
    }
}

/// Local wall time for display, e.g. "11-16 14:57".
pub fn fmt_local(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%m-%d %H:%M").to_string()
}

pub fn fmt_local_full(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()
}

fn weekday(s: &str) -> Result<Weekday, String> {
    match s.trim().to_ascii_lowercase().get(..3).unwrap_or("") {
        "mon" => Ok(Weekday::Mon),
        "tue" => Ok(Weekday::Tue),
        "wed" => Ok(Weekday::Wed),
        "thu" => Ok(Weekday::Thu),
        "fri" => Ok(Weekday::Fri),
        "sat" => Ok(Weekday::Sat),
        "sun" => Ok(Weekday::Sun),
        _ => Err(format!("bad weekday '{s}'")),
    }
}

/// "Mon-Fri", "Sat,Sun", "Mon-Wed,Fri", "*" or "" (every day). Returns a 7-bit mask, Mon = bit 0.
pub fn parse_days(spec: &str) -> Result<u8, String> {
    let s = spec.trim();
    if s.is_empty() || s == "*" || s.eq_ignore_ascii_case("daily") {
        return Ok(0x7f);
    }
    let mut mask = 0u8;
    for part in s.split(',') {
        if let Some((a, b)) = part.split_once('-') {
            let (a, b) = (weekday(a)?.num_days_from_monday(), weekday(b)?.num_days_from_monday());
            let mut d = a;
            loop {
                mask |= 1 << d;
                if d == b {
                    break;
                }
                d = (d + 1) % 7;
            }
        } else {
            mask |= 1 << weekday(part)?.num_days_from_monday();
        }
    }
    Ok(mask)
}

pub fn parse_hhmm(s: &str) -> Result<NaiveTime, String> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").map_err(|_| format!("bad time '{s}' (use HH:MM)"))
}

/// A configured zone. Named zones are a deliberate non-goal (DECISIONS D-07) except one: `Europe/London`
/// (D-66), whose rule is hard-coded below rather than read from a tz database.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zone {
    Utc,
    Local,
    Fixed(FixedOffset),
    London,
}

/// The last Sunday of a month, as a date.
fn last_sunday(year: i32, month: u32) -> NaiveDate {
    let mut day = NaiveDate::from_ymd_opt(year, month + 1, 1)
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(year + 1, 1, 1).unwrap())
        .pred_opt()
        .unwrap();
    while day.weekday() != Weekday::Sun {
        day = day.pred_opt().unwrap();
    }
    day
}

/// The UK clock (EU rule, in force since 1996): British Summer Time runs from 01:00 UTC on the last
/// Sunday of March to 01:00 UTC on the last Sunday of October. Returns the UTC offset in seconds.
pub fn london_offset_secs(t: DateTime<Utc>) -> i32 {
    let y = t.year();
    let start = last_sunday(y, 3).and_hms_opt(1, 0, 0).unwrap().and_utc();
    let end = last_sunday(y, 10).and_hms_opt(1, 0, 0).unwrap().and_utc();
    if t >= start && t < end {
        3600
    } else {
        0
    }
}

pub fn parse_zone(s: &str) -> Result<Zone, String> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("utc") || t == "Z" || t.eq_ignore_ascii_case("etc/utc") {
        return Ok(Zone::Utc);
    }
    if t.eq_ignore_ascii_case("local") {
        return Ok(Zone::Local);
    }
    if t.eq_ignore_ascii_case("Europe/London") {
        return Ok(Zone::London);
    }
    let sign = match t.chars().next() {
        Some('+') => 1,
        Some('-') => -1,
        _ => return Err(format!("unsupported time zone '{s}' (use UTC, local, Europe/London or +HH:MM)")),
    };
    let hm = parse_hhmm(&t[1..])?;
    let secs = sign * (hm.format("%H").to_string().parse::<i32>().unwrap() * 3600
        + hm.format("%M").to_string().parse::<i32>().unwrap() * 60);
    FixedOffset::east_opt(secs).map(Zone::Fixed).ok_or_else(|| format!("bad offset '{s}'"))
}

impl Zone {
    pub fn offset_at(&self, t: DateTime<Utc>) -> FixedOffset {
        match self {
            Zone::Utc => FixedOffset::east_opt(0).unwrap(),
            Zone::Local => Local.offset_from_utc_datetime(&t.naive_utc()).fix(),
            Zone::Fixed(o) => *o,
            Zone::London => FixedOffset::east_opt(london_offset_secs(t)).unwrap(),
        }
    }
}

/// A recurring window `[from, to)` on the given days, in a zone; `to <= from` crosses midnight
/// (the window then belongs to the day it starts on).
#[derive(Debug, Clone, PartialEq)]
pub struct TimeWindow {
    pub days: u8,
    pub from: NaiveTime,
    pub to: NaiveTime,
    pub zone: Zone,
    /// A one-off window: only the occurrence that starts on this local date counts (D-66).
    pub on: Option<NaiveDate>,
}

impl TimeWindow {
    pub fn parse(days: &str, from: &str, to: &str, tz: &str) -> Result<TimeWindow, String> {
        Ok(TimeWindow {
            days: parse_days(days)?,
            from: parse_hhmm(from)?,
            to: parse_hhmm(to)?,
            zone: parse_zone(tz)?,
            on: None,
        })
    }

    /// A window that happens once: it starts on local date `on` and nowhere else.
    pub fn once(on: &str, from: &str, to: &str, tz: &str) -> Result<TimeWindow, String> {
        let date = NaiveDate::parse_from_str(on.trim(), "%Y-%m-%d")
            .map_err(|e| format!("bad date '{on}' (use YYYY-MM-DD): {e}"))?;
        Ok(TimeWindow { on: Some(date), ..TimeWindow::parse("*", from, to, tz)? })
    }

    /// If `t` is inside the window, the end of that occurrence.
    pub fn active_until(&self, t: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let off = self.zone.offset_at(t);
        let lt = t.with_timezone(&off);
        // Candidate occurrences start today or yesterday (for windows crossing midnight).
        for back in 0..=1 {
            let day = lt.date_naive() - Duration::days(back);
            if self.days & (1 << day.weekday().num_days_from_monday()) == 0 {
                continue;
            }
            if self.on.is_some_and(|on| on != day) {
                continue;
            }
            let start = off.from_local_datetime(&day.and_time(self.from)).single()?;
            let mut end_day = day;
            if self.to <= self.from {
                end_day += Duration::days(1);
            }
            let end = off.from_local_datetime(&end_day.and_time(self.to)).single()?;
            if lt >= start && lt < end {
                return Some(end.with_timezone(&Utc));
            }
        }
        None
    }

    /// The occurrence that starts on local date `day`, as UTC `[start, end)`; None when the window
    /// does not run that day. The zone offset is taken at each end separately, so an occurrence on
    /// a clock-change day is still placed at its local wall times.
    pub fn occurrence_on(&self, day: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        if self.days & (1 << day.weekday().num_days_from_monday()) == 0 || self.on.is_some_and(|on| on != day) {
            return None;
        }
        let local = |d: NaiveDate, t: NaiveTime| -> Option<DateTime<Utc>> {
            let naive = d.and_time(t);
            // First guess with the offset at the naive time read as UTC, then settle on the offset
            // in force at that instant.
            let guess = naive.and_utc();
            let off = self.zone.offset_at(guess);
            let first = off.from_local_datetime(&naive).single()?.with_timezone(&Utc);
            let off2 = self.zone.offset_at(first);
            Some(off2.from_local_datetime(&naive).single()?.with_timezone(&Utc))
        };
        let end_day = if self.to <= self.from { day + Duration::days(1) } else { day };
        Some((local(day, self.from)?, local(end_day, self.to)?))
    }

    /// Every occurrence that overlaps `[from, to)`, oldest first, unclipped.
    pub fn occurrences(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
        let mut out = Vec::new();
        if to <= from {
            return out;
        }
        let first = from.with_timezone(&self.zone.offset_at(from)).date_naive() - Duration::days(1);
        let last = to.with_timezone(&self.zone.offset_at(to)).date_naive();
        let mut day = first;
        while day <= last {
            if let Some((s, e)) = self.occurrence_on(day) {
                if s < to && e > from {
                    out.push((s, e));
                }
            }
            day += Duration::days(1);
        }
        out
    }

    /// The first occurrence that starts at or after `t` (looked for up to 8 days ahead).
    pub fn next_start(&self, t: DateTime<Utc>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let today = t.with_timezone(&self.zone.offset_at(t)).date_naive();
        (-1..=8).filter_map(|d| self.occurrence_on(today + Duration::days(d))).find(|(s, _)| *s >= t)
    }

    /// Blocked if inside the window, or if the window starts within `lead`.
    pub fn blocks(&self, t: DateTime<Utc>, lead: Duration) -> Option<DateTime<Utc>> {
        if let Some(end) = self.active_until(t) {
            return Some(end);
        }
        if lead > Duration::zero() {
            if let Some(end) = self.active_until(t + lead) {
                return Some(end);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durations() {
        assert_eq!(parse_duration("15s").unwrap(), Duration::seconds(15));
        assert_eq!(parse_duration("10m").unwrap(), Duration::minutes(10));
        assert_eq!(parse_duration("3h").unwrap(), Duration::hours(3));
        assert_eq!(parse_duration("1.5h").unwrap(), Duration::minutes(90));
        assert!(parse_duration("3x").is_err());
        assert_eq!(fmt_duration(Duration::minutes(90)), "1h30m");
    }
    #[test]
    fn days_and_windows() {
        assert_eq!(parse_days("Mon-Fri").unwrap(), 0b0011111);
        assert_eq!(parse_days("Sat,Sun").unwrap(), 0b1100000);
        assert_eq!(parse_days("Fri-Mon").unwrap(), 0b1110001);
        let w = TimeWindow::parse("Mon-Fri", "01:00", "04:00", "UTC").unwrap();
        // 2026-11-16 is a Monday.
        let t = Utc.with_ymd_and_hms(2026, 11, 16, 2, 0, 0).unwrap();
        assert_eq!(w.active_until(t), Some(Utc.with_ymd_and_hms(2026, 11, 16, 4, 0, 0).unwrap()));
        let early = Utc.with_ymd_and_hms(2026, 11, 16, 0, 30, 0).unwrap();
        assert_eq!(w.active_until(early), None);
        assert!(w.blocks(early, Duration::minutes(45)).is_some());
        let sat = Utc.with_ymd_and_hms(2026, 11, 21, 2, 0, 0).unwrap();
        assert_eq!(w.active_until(sat), None);
        let night = TimeWindow::parse("*", "22:00", "06:00", "+01:00").unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 11, 16, 23, 30, 0).unwrap(); // 00:30 local next day
        assert!(night.active_until(t2).is_some());
    }

    #[test]
    fn occurrences_and_next_start_follow_the_london_clock() {
        let w = TimeWindow::parse("Mon-Fri", "09:00", "17:00", "Europe/London").unwrap();
        // November: GMT, 09:00 local = 09:00 UTC. 2026-11-23 is a Monday.
        let mon = Utc.with_ymd_and_hms(2026, 11, 23, 8, 0, 0).unwrap();
        let (s, e) = w.next_start(mon).unwrap();
        assert_eq!(s, Utc.with_ymd_and_hms(2026, 11, 23, 9, 0, 0).unwrap());
        assert_eq!(e, Utc.with_ymd_and_hms(2026, 11, 23, 17, 0, 0).unwrap());
        // From Friday evening the next start is Monday.
        let fri = Utc.with_ymd_and_hms(2026, 11, 27, 18, 0, 0).unwrap();
        assert_eq!(w.next_start(fri).unwrap().0, Utc.with_ymd_and_hms(2026, 11, 30, 9, 0, 0).unwrap());
        // A week holds five occurrences.
        let all = w.occurrences(mon, mon + Duration::days(7));
        assert_eq!(all.len(), 5);
        // Summer time: 09:00 BST = 08:00 UTC (2026-03-30 is the Monday after the change).
        let bst = Utc.with_ymd_and_hms(2026, 3, 30, 6, 0, 0).unwrap();
        assert_eq!(w.next_start(bst).unwrap().0, Utc.with_ymd_and_hms(2026, 3, 30, 8, 0, 0).unwrap());
        // On the change day itself (Friday before the October change is still BST).
        let oct = Utc.with_ymd_and_hms(2026, 10, 23, 6, 0, 0).unwrap();
        assert_eq!(w.next_start(oct).unwrap().0, Utc.with_ymd_and_hms(2026, 10, 23, 8, 0, 0).unwrap());
        let after = Utc.with_ymd_and_hms(2026, 10, 26, 6, 0, 0).unwrap();
        assert_eq!(w.next_start(after).unwrap().0, Utc.with_ymd_and_hms(2026, 10, 26, 9, 0, 0).unwrap());
    }
}
