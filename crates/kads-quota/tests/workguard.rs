//! The work-account guard (D-130..D-133): personal first with the choice made at every start,
//! protected hours on the five-hour window, the weekly reserve to the reset, and the learned rate.
//!
//! Times are fixed. 2026-11-23 is a Monday; in November Europe/London is UTC, so the protected
//! hours Mon-Fri 09:00-17:00 Europe/London are 09:00-17:00 UTC. Work's weekly window resets
//! Wednesday 2026-11-25 00:00 UTC.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigSet, WeeklyReserve};
use kads_core::model::WindowKind;
use kads_core::records::QuotaSample;
use kads_quota::protect::{
    self, clean_days, learned_rate, p75, read_five_hour, reserve_lifts_at, running_deadline, FiveHour,
};
use kads_quota::{admit, admit_session, choose_account, choose_account_session, Admit, QuotaView};

const ACCOUNTS: &str = r#"
[[account]]
name = "personal"
provider = "anthropic"

[[account]]
name = "work"
provider = "anthropic"

[[account.protect]]
days = "Mon-Fri"
from = "09:00"
to = "17:00"
tz = "Europe/London"

[account.weekly_reserve]
per_protected_hour_pct = 2.4
margin_pct = 5.0
learn = false

[[failover]]
from = "personal"
to = "work"
"#;

const QUOTAS: &str = r#"
[[window]]
account = "personal"
window = "five_hour"

[[window]]
account = "personal"
window = "seven_day"

[[window]]
account = "work"
window = "five_hour"
on_stale = "use_last"

[[window]]
account = "work"
window = "seven_day"
on_stale = "use_last"
"#;

const PROVIDERS: &str = r#"
[[provider]]
name = "anthropic"
adapter = "claude"
"#;

fn config() -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), QUOTAS.to_string());
    from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

/// Monday 2026-11-23 at `h:m` UTC, plus `days`.
fn mon(days: i64, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 23, h, m, 0).unwrap() + Duration::days(days)
}

fn reset() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 25, 0, 0, 0).unwrap()
}

fn sample(account: &str, window: WindowKind, used: f64, resets: Option<DateTime<Utc>>, at: DateTime<Utc>) -> QuotaSample {
    QuotaSample { account: account.into(), window, used_pct: used, resets_at: resets, observed_at: at, source: "test".into() }
}

/// Work samples at `now`: five_hour (`resets` None = idle, used 0) and seven_day at `weekly`.
fn work_view(now: DateTime<Utc>, resets: Option<DateTime<Utc>>, weekly: f64) -> QuotaView {
    let used = if resets.is_some() { 20.0 } else { 0.0 };
    QuotaView {
        samples: vec![
            sample("work", WindowKind::FiveHour, used, resets, now),
            sample("work", WindowKind::SevenDay, weekly, Some(reset()), now),
            sample("personal", WindowKind::FiveHour, 100.0, Some(now + Duration::hours(2)), now),
            sample("personal", WindowKind::SevenDay, 100.0, Some(now + Duration::days(3)), now),
        ],
        ..Default::default()
    }
}

fn wall() -> Duration {
    Duration::hours(3)
}

fn protected(v: &Admit) -> (&str, Option<DateTime<Utc>>) {
    match v {
        Admit::Protected { reason, next_allowed, .. } => (reason.as_str(), *next_allowed),
        other => panic!("expected Protected, got {other:?}"),
    }
}

// ---- (2) protected hours ---------------------------------------------------------------

#[test]
fn mon_0800_is_refused_with_and_without_a_window() {
    let cfg = config();
    let now = mon(0, 8, 0);
    // (c) no window: one opened now ends 13:00, after 09:00.
    let v = admit_session(&cfg, &work_view(now, None, 10.0), "work", false, now, wall());
    let (reason, next) = protected(&v);
    assert!(reason.contains("no five-hour window is active"), "{reason}");
    assert_eq!(next, Some(mon(0, 17, 0)));
    assert_eq!(
        v.explain("work"),
        "work protected 09:00-17:00 Mon-Fri Europe/London: no five-hour window is active; one started now would end Mon 11-23 13:00, after the protected start Mon 11-23 09:00; next start allowed after Mon 11-23 17:00"
    );
    // (b) a window resetting 10:00 overlaps 09:00.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 10, 0)), 10.0), "work", false, now, wall());
    assert!(protected(&v).0.contains("after the protected start"), "{v:?}");
}

#[test]
fn mon_0430_depends_on_the_active_window() {
    let cfg = config();
    let now = mon(0, 4, 30);
    // (c) no window: 04:30 + 5h = 09:30 > 09:00.
    let v = admit_session(&cfg, &work_view(now, None, 10.0), "work", false, now, wall());
    assert_eq!(protected(&v).1, Some(mon(0, 17, 0)));
    // (b) a window resetting 08:00: the session (wall 3h) ends 07:30, and the window ends before 09:00.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 8, 0)), 10.0), "work", false, now, wall());
    assert_eq!(v, Admit::Ok);
    // (b) a window resetting 06:00: the session would outlast it into a window that ends after 09:00.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 6, 0)), 10.0), "work", false, now, wall());
    let (reason, next) = protected(&v);
    assert!(reason.contains("would outlast the five-hour window"), "{reason}");
    assert_eq!(next, Some(mon(0, 17, 0)));
    // The same window with a 1h wall fits.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 6, 0)), 10.0), "work", false, now, Duration::hours(1));
    assert_eq!(v, Admit::Ok);
    // `admit` without a wall assumes five hours: even the 08:00 window is too short.
    let v = admit(&cfg, &work_view(now, Some(mon(0, 8, 0)), 10.0), "work", false, now);
    assert!(matches!(v, Admit::Protected { .. }), "{v:?}");
}

#[test]
fn a_window_that_resets_early_enough_lets_a_session_start_at_its_reset() {
    let cfg = config();
    let now = mon(0, 2, 0);
    // Window resets 03:00; a 3h session would outlast it; from 03:00 a new window ends 08:00 <= 09:00.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 3, 0)), 10.0), "work", false, now, wall());
    assert_eq!(protected(&v).1, Some(mon(0, 3, 0)));
    // And 03:00 with no window is admitted.
    let at = mon(0, 3, 0);
    assert_eq!(admit_session(&cfg, &work_view(at, None, 10.0), "work", false, at, wall()), Admit::Ok);
}

#[test]
fn mon_1200_is_inside_and_mon_1705_is_free() {
    let cfg = config();
    let now = mon(0, 12, 0);
    let v = admit_session(&cfg, &work_view(now, None, 10.0), "work", false, now, wall());
    let (reason, next) = protected(&v);
    assert_eq!(reason, "inside protected hours");
    assert_eq!(next, Some(mon(0, 17, 0)));
    assert!(v.explain("work").ends_with("next start allowed after Mon 11-23 17:00"), "{}", v.explain("work"));
    // Urgency lifts the brake, never the protection.
    assert!(matches!(admit_session(&cfg, &work_view(now, None, 10.0), "work", true, now, wall()), Admit::Protected { .. }));

    let now = mon(0, 17, 5);
    assert_eq!(admit_session(&cfg, &work_view(now, None, 10.0), "work", false, now, wall()), Admit::Ok);
    // After 17:00 the five-hour window may run to 100% (only the limit stops it).
    let full = work_view(now, Some(now + Duration::hours(4)), 10.0);
    let mut full = full;
    full.samples[0].used_pct = 99.0;
    assert_eq!(admit_session(&cfg, &full, "work", false, now, wall()), Admit::Ok);
}

#[test]
fn stale_or_missing_five_hour_sample_fails_safe_near_a_protected_start() {
    let cfg = config();
    // (d) stale near the start: 09:00 - 03:00 = 6h < 5h + 3h.
    let now = mon(0, 3, 0);
    let mut v = work_view(now, None, 10.0);
    v.samples[0].observed_at = now - Duration::hours(2);
    let verdict = admit_session(&cfg, &v, "work", false, now, wall());
    assert!(protected(&verdict).0.contains("no fresh five-hour sample"), "{verdict:?}");
    // Missing: the same.
    v.samples.remove(0);
    assert!(matches!(admit_session(&cfg, &v, "work", false, now, wall()), Admit::Protected { .. }));
    // Far from a start (Mon 00:30: 8.5h >= 8h), a stale sample does not refuse.
    let now = mon(0, 0, 30);
    let mut v = work_view(now, None, 10.0);
    v.samples[0].observed_at = now - Duration::hours(2);
    assert_eq!(admit_session(&cfg, &v, "work", false, now, wall()), Admit::Ok);
}

#[test]
fn weekends_are_not_protected() {
    let cfg = config();
    // Saturday 2026-11-28 12:00.
    let now = mon(5, 12, 0);
    let mut v = work_view(now, None, 10.0);
    for s in &mut v.samples {
        if s.window == WindowKind::SevenDay && s.account == "work" {
            s.resets_at = Some(Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).unwrap());
        }
    }
    assert_eq!(admit_session(&cfg, &v, "work", false, now, wall()), Admit::Ok);
}

#[test]
fn running_deadline_is_the_backstop_for_a_session_past_its_wall() {
    let cfg = config();
    let rules = protect::rules(cfg.account("work").unwrap());
    // Inside protected hours: stop now.
    assert_eq!(running_deadline(&rules, FiveHour::Idle, mon(0, 10, 0)), Some(mon(0, 10, 0)));
    // Admitted at 04:30 in a window resetting 08:00: may run to 08:00 (usage after it opens a window past 09:00).
    assert_eq!(running_deadline(&rules, FiveHour::Active(mon(0, 8, 0)), mon(0, 4, 30)), Some(mon(0, 8, 0)));
    // Started 03:00 with no window: its own window ends 08:00.
    assert_eq!(running_deadline(&rules, FiveHour::Idle, mon(0, 3, 0)), Some(mon(0, 8, 0)));
    // Started Sunday 20:00 with no window: usage up to 04:00 Monday counts in windows that end by 09:00.
    let sun = mon(-1, 20, 0);
    assert_eq!(running_deadline(&rules, FiveHour::Idle, sun), Some(mon(0, 4, 0)));
    // Unknown window: five hours before the start.
    assert_eq!(running_deadline(&rules, FiveHour::Unknown, mon(0, 2, 0)), Some(mon(0, 4, 0)));
    // A window already overlapping the start: stop now.
    assert_eq!(running_deadline(&rules, FiveHour::Active(mon(0, 10, 0)), mon(0, 7, 0)), Some(mon(0, 7, 0)));
    // No protect windows: no deadline.
    assert_eq!(running_deadline(&[], FiveHour::Idle, mon(0, 7, 0)), None);
}

#[test]
fn read_five_hour_treats_a_past_reset_as_idle_and_old_samples_as_unknown() {
    let now = mon(0, 6, 0);
    let s = sample("work", WindowKind::FiveHour, 30.0, Some(now - Duration::minutes(5)), now - Duration::minutes(2));
    assert_eq!(read_five_hour(Some(&s), 900, now), FiveHour::Idle);
    let s = sample("work", WindowKind::FiveHour, 30.0, Some(now + Duration::hours(1)), now - Duration::minutes(20));
    assert_eq!(read_five_hour(Some(&s), 900, now), FiveHour::Unknown);
    let s = sample("work", WindowKind::FiveHour, 30.0, None, now);
    assert_eq!(read_five_hour(Some(&s), 900, now), FiveHour::Unknown);
    assert_eq!(read_five_hour(None, 900, now), FiveHour::Unknown);
}

// ---- (3) weekly reserve ----------------------------------------------------------------

#[test]
fn tue_1600_at_85_is_under_the_reserve_but_inside_protected_hours() {
    let cfg = config();
    let now = mon(1, 16, 0);
    let acct = cfg.account("work").unwrap();
    let seven = sample("work", WindowKind::SevenDay, 85.0, Some(reset()), now);
    // One protected hour left: reserve 5 + 2.4 = 7.4, so the week may be used to 92.6%.
    assert_eq!(protect::reserve_verdict(acct, 2.4, "configured", Some(&seven), now), None);
    let v = admit_session(&cfg, &work_view(now, None, 85.0), "work", false, now, wall());
    assert_eq!(protected(&v).0, "inside protected hours");
}

#[test]
fn tue_1730_after_the_last_protected_hour_only_the_margin_is_kept() {
    let cfg = config();
    let now = mon(1, 17, 30);
    assert_eq!(admit_session(&cfg, &work_view(now, None, 90.0), "work", false, now, wall()), Admit::Ok);
    let v = admit_session(&cfg, &work_view(now, None, 95.0), "work", false, now, wall());
    match &v {
        Admit::WeeklyReserve { reserve_pct, protected_hours_left, until, .. } => {
            assert_eq!(*reserve_pct, 5.0);
            assert_eq!(*protected_hours_left, 0.0);
            assert_eq!(*until, Some(reset()));
        }
        other => panic!("expected WeeklyReserve, got {other:?}"),
    }
    assert!(v.explain("work").contains("weekly reserve: seven_day at 95% >= 95.0%"), "{}", v.explain("work"));
}

#[test]
fn the_reserve_scales_with_the_protected_hours_left() {
    let cfg = config();
    let acct = cfg.account("work").unwrap();
    let rw = acct.weekly_reserve.clone().unwrap();
    let rules = protect::rules(acct);
    // Mon 17:05: Tuesday's 8 hours are left: reserve 5 + 19.2 = 24.2.
    let (reserve, hours) = protect::reserve_at(&rw, 2.4, &rules, mon(0, 17, 5), reset());
    assert_eq!(hours, 8.0);
    assert!((reserve - 24.2).abs() < 1e-9, "{reserve}");
    // Mon 17:05 at 80%: refused; it lifts when 6.25 protected hours are left (Tue 10:45).
    let now = mon(0, 17, 5);
    let v = admit_session(&cfg, &work_view(now, None, 80.0), "work", false, now, wall());
    assert!(matches!(v, Admit::WeeklyReserve { .. }), "{v:?}");
    assert_eq!(reserve_lifts_at(&rw, 2.4, &rules, 80.0, now, reset()), mon(1, 10, 45));
    // Sunday 2026-11-22 12:00: Mon+Tue = 16h -> reserve 43.4; 48% is allowed (live numbers that day).
    let sun = mon(-1, 12, 0);
    let (reserve, hours) = protect::reserve_at(&rw, 2.4, &rules, sun, reset());
    assert_eq!(hours, 16.0);
    assert!((reserve - 43.4).abs() < 1e-9);
    let mut v = work_view(sun, None, 48.0);
    v.samples.retain(|s| s.account == "work");
    assert_eq!(admit_session(&cfg, &v, "work", false, sun, wall()), Admit::Ok);
}

#[test]
fn reserve_line_names_rate_hours_and_reserve() {
    let cfg = config();
    let acct = cfg.account("work").unwrap();
    let now = mon(0, 17, 5);
    let rate = protect::rate_for(acct, &BTreeMap::new(), now).unwrap();
    assert_eq!(rate.source, "configured");
    let seven = sample("work", WindowKind::SevenDay, 50.0, Some(reset()), now);
    let line = protect::reserve_line(acct, &rate, Some(&seven), now).unwrap();
    assert!(line.contains("rate 2.40%/protected h (configured)"), "{line}");
    assert!(line.contains("8.0 protected h left"), "{line}");
    assert!(line.contains("reserve 24.2%"), "{line}");
    assert!(line.contains("to 75.8% (now 50.0%)"), "{line}");
}

// ---- learning --------------------------------------------------------------------------

#[test]
fn p75_interpolates() {
    assert_eq!(p75(&[]), None);
    assert_eq!(p75(&[2.0]), Some(2.0));
    assert!((p75(&[1.56, 2.39]).unwrap() - 2.1825).abs() < 1e-9);
    assert_eq!(p75(&[1.0, 2.0, 3.0, 4.0, 5.0]), Some(4.0));
}

/// Weekly samples every 30 minutes from `from` to `to`, rising `per_h` per protected hour and
/// `off_h` per other hour.
fn series(rules: &[protect::ProtectRule], from: DateTime<Utc>, to: DateTime<Utc>, per_h: f64, off_h: f64) -> Vec<QuotaSample> {
    let mut out = Vec::new();
    let mut t = from;
    let mut used = 1.0;
    while t <= to {
        out.push(sample("work", WindowKind::SevenDay, (used * 10.0_f64).round() / 10.0, Some(reset() + Duration::days(7)), t));
        let step = Duration::minutes(30);
        let inside = protect::inside(rules, t).is_some();
        used += if inside { per_h / 2.0 } else { off_h / 2.0 };
        t += step;
    }
    out
}

#[test]
fn the_rate_is_learned_from_clean_protected_days_only() {
    let cfg = config();
    let acct = cfg.account("work").unwrap();
    let rules = protect::rules(acct);
    let mut rw = WeeklyReserve { per_protected_hour_pct: 3.0, ..WeeklyReserve::default() };
    // Mon..Fri of the week after (2026-11-30 .. 12-04), learned on Saturday.
    let now = mon(12, 12, 0);
    let samples = series(&rules, mon(7, 0, 0), now, 2.0, 0.0);
    let all = clean_days(&rules, &samples, &[], now);
    assert_eq!(all.len(), 5, "{all:?}");
    for d in &all {
        assert!((d.rate - 2.0).abs() < 0.15, "{d:?}");
    }
    // A KADS session on Wednesday leaves that day out.
    let busy = vec![(mon(9, 10, 0), mon(9, 11, 0))];
    let days = clean_days(&rules, &samples, &busy, now);
    assert_eq!(days.len(), 4);
    assert!(days.iter().all(|d| d.start != mon(9, 9, 0)));
    // Three or more clean days: the p75 replaces the floor, even below it.
    let r = learned_rate(&rw, days.clone(), now);
    assert_eq!(r.source, "learned");
    assert!((r.rate - 2.0).abs() < 0.15, "{r:?}");
    // Two clean days: the configured value is the floor.
    let r = learned_rate(&rw, days[..2].to_vec(), now);
    assert_eq!((r.source.as_str(), r.rate), ("floor", 3.0));
    // Learning off: the configured value.
    rw.learn = false;
    assert_eq!(learned_rate(&rw, days, now).source, "configured");
}

#[test]
fn a_partial_day_counts_when_it_covers_half_the_interval_and_a_reset_is_skipped() {
    let cfg = config();
    let rules = protect::rules(cfg.account("work").unwrap());
    let now = mon(5, 12, 0);
    // Friday 2026-11-27: samples stop at 14:45 (5.75 of 8 hours) - counted.
    let mut samples = vec![
        sample("work", WindowKind::SevenDay, 34.0, Some(reset() + Duration::days(7)), mon(4, 8, 59)),
        sample("work", WindowKind::SevenDay, 43.0, Some(reset() + Duration::days(7)), mon(4, 14, 45)),
    ];
    let days = clean_days(&rules, &samples, &[], now);
    assert_eq!(days.len(), 1);
    assert!((days[0].rate - 1.565).abs() < 0.01, "{:?}", days[0]);
    // Stopping at 11:00 (2 of 8 hours) is too little.
    samples[1].observed_at = mon(4, 11, 0);
    assert!(clean_days(&rules, &samples, &[], now).is_empty());
    // An interval across a weekly reset is left out.
    samples[1].observed_at = mon(4, 16, 59);
    samples[1].resets_at = Some(reset() + Duration::days(14));
    assert!(clean_days(&rules, &samples, &[], now).is_empty());
}

// ---- (1) personal first ------------------------------------------------------------------

#[test]
fn failover_to_work_only_while_personal_is_blocked_and_only_when_work_is_admitted() {
    let cfg = config();
    // Mon 12:00: personal limited, work protected: the lane stays on personal and names work's refusal.
    let now = mon(0, 12, 0);
    let c = choose_account_session(&cfg, &work_view(now, None, 10.0), "personal", false, now, wall());
    assert_eq!(c.account, "personal");
    assert!(!c.via_failover);
    assert!(matches!(c.primary_admit, Admit::Limit { .. }));
    assert_eq!(c.failover_refusals.len(), 1);
    assert!(matches!(c.failover_refusals[0].1, Admit::Protected { .. }));
    // Mon 17:05: work is admitted, the start fails over.
    let now = mon(0, 17, 5);
    let c = choose_account_session(&cfg, &work_view(now, None, 10.0), "personal", false, now, wall());
    assert_eq!(c.account, "work");
    assert!(c.via_failover);
    // Thursday 03:00: personal's week has reset (new samples well under the limit): back to personal.
    let thu = mon(3, 3, 0);
    let mut v = work_view(thu, None, 10.0);
    v.samples.retain(|s| s.account == "work");
    v.samples.push(sample("personal", WindowKind::FiveHour, 0.0, None, thu));
    v.samples.push(sample("personal", WindowKind::SevenDay, 0.0, Some(thu + Duration::days(7)), thu));
    let c = choose_account(&cfg, &v, "personal", false, thu);
    assert_eq!(c.account, "personal");
    assert!(!c.via_failover);
}

// ---- validation --------------------------------------------------------------------------

fn rejected(accounts: &str) -> String {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), accounts.to_string());
    match from_sources(Path::new("."), &sources) {
        Ok(_) => panic!("accepted: {accounts}"),
        Err(e) => format!("{e:?}"),
    }
}

#[test]
fn protect_and_reserve_are_validated() {
    let base = "[[account]]\nname = \"work\"\nprovider = \"anthropic\"\n";
    let e = rejected(&format!("{base}[[account.protect]]\ndays = \"Mon-Fri\"\nfrom = \"9am\"\nto = \"17:00\"\n"));
    assert!(e.contains("protect window"), "{e}");
    let e = rejected(&format!("{base}[[account.protect]]\nfrom = \"09:00\"\nto = \"17:00\"\ntz = \"America/New_York\"\n"));
    assert!(e.contains("unsupported time zone"), "{e}");
    let e = rejected(&format!("{base}[account.weekly_reserve]\nenabled = true\n"));
    assert!(e.contains("needs at least one [[account.protect]]"), "{e}");
    let e = rejected(&format!(
        "{base}[[account.protect]]\nfrom = \"09:00\"\nto = \"17:00\"\n[account.weekly_reserve]\nmargin_pct = 120\n"
    ));
    assert!(e.contains("margin_pct must be within 0..=100"), "{e}");
    let e = rejected(&format!("{base}[account.weekly_reserve]\nrate = 2\n"));
    assert!(e.contains("rate"), "{e}");
    // Defaults: enabled, margin 5, learn, the measured rate.
    let cfg = config();
    let r = WeeklyReserve::default();
    assert!(r.enabled && r.learn);
    assert_eq!(r.margin_pct, 5.0);
    assert_eq!(r.per_protected_hour_pct, kads_core::config::DEFAULT_PER_PROTECTED_HOUR_PCT);
    assert_eq!(cfg.account("work").unwrap().protect.len(), 1);
}

#[test]
fn a_reserve_that_lifts_inside_protected_hours_names_their_end() {
    let cfg = config();
    let now = mon(0, 17, 5);
    // 80% at Mon 17:05 lifts at Tue 10:45 (inside Tuesday's protected hours): a start waits for 17:00.
    match admit_session(&cfg, &work_view(now, None, 80.0), "work", false, now, wall()) {
        Admit::WeeklyReserve { until, .. } => assert_eq!(until, Some(mon(1, 17, 0))),
        other => panic!("expected WeeklyReserve, got {other:?}"),
    }
}

// ---- the free horizon (workguard2) ---------------------------------------------------------

#[test]
fn sunday_1300_with_a_window_resetting_1600_is_admitted_even_with_a_5h_wall() {
    let cfg = config();
    let sun = mon(-1, 13, 0);
    let mut v = work_view(sun, Some(mon(-1, 16, 0)), 10.0);
    v.samples.retain(|s| s.account == "work");
    // 13:00 + 5h wall + 5h = 23:00 Sunday, before Monday 09:00: no window it touches reaches it.
    assert_eq!(admit_session(&cfg, &v, "work", false, sun, Duration::hours(5)), Admit::Ok);
    assert_eq!(admit(&cfg, &v, "work", false, sun), Admit::Ok);
}

#[test]
fn monday_0200_with_a_window_resetting_0600_and_a_3h_wall_applies_rule_b() {
    let cfg = config();
    let now = mon(0, 2, 0);
    // 02:00 + 3h + 5h = 10:00 > 09:00, so rule (b) decides: 05:00 <= 06:00 and 06:00 <= 09:00.
    assert_eq!(admit_session(&cfg, &work_view(now, Some(mon(0, 6, 0)), 10.0), "work", false, now, wall()), Admit::Ok);
    // A window resetting 04:00 is outlasted (05:00 > 04:00): refused.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 4, 0)), 10.0), "work", false, now, wall());
    assert!(protected(&v).0.contains("would outlast"), "{v:?}");
    // A 4h wall ends exactly at the 06:00 reset: admitted.
    assert_eq!(admit_session(&cfg, &work_view(now, Some(mon(0, 6, 0)), 10.0), "work", false, now, Duration::hours(4)), Admit::Ok);
    // With a 5h wall it is outlasted.
    let v = admit_session(&cfg, &work_view(now, Some(mon(0, 6, 0)), 10.0), "work", false, now, Duration::hours(5));
    assert!(matches!(v, Admit::Protected { .. }), "{v:?}");
}

#[test]
fn friday_1800_is_admitted_whatever_the_five_hour_sample_says() {
    let cfg = config();
    let fri = mon(4, 18, 0);
    let mut v = work_view(fri, Some(mon(4, 19, 0)), 10.0);
    v.samples.retain(|s| s.account == "work");
    for s in &mut v.samples {
        if s.window == WindowKind::SevenDay {
            s.resets_at = Some(Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).unwrap());
        }
    }
    assert_eq!(admit_session(&cfg, &v, "work", false, fri, Duration::hours(5)), Admit::Ok);
    // Stale or missing samples too: Monday 09:00 is far beyond the horizon.
    v.samples.retain(|s| s.window != WindowKind::FiveHour);
    assert_eq!(admit_session(&cfg, &v, "work", false, fri, Duration::hours(5)), Admit::Ok);
}

#[test]
fn the_backstop_deadline_is_never_inside_the_free_horizon() {
    let cfg = config();
    let rules = protect::rules(cfg.account("work").unwrap());
    // Sunday 13:00, window resetting 16:00: the session may run until Monday 04:00.
    let sun = mon(-1, 13, 0);
    assert_eq!(running_deadline(&rules, FiveHour::Active(mon(-1, 16, 0)), sun), Some(mon(0, 4, 0)));
    // Any start admitted through the horizon (now + wall + 5h <= start) has its deadline at or after now + wall.
    for (now, five) in [(sun, FiveHour::Active(mon(-1, 16, 0))), (mon(-1, 20, 0), FiveHour::Unknown), (mon(0, 1, 0), FiveHour::Idle)] {
        let w = Duration::hours(3);
        assert!(now + w + Duration::hours(5) <= mon(0, 9, 0));
        assert_eq!(admit_session(&cfg, &work_view(now, None, 10.0), "work", false, now, w), Admit::Ok);
        assert!(running_deadline(&rules, five, now).unwrap() >= now + w, "{now}");
    }
}
