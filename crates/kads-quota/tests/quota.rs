//! Admission, limits, probes, autoscaling and resource checks for kads-quota.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use kads_core::config::quotas::AutoscaleCfg;
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, EventKind, LaneRole, UnitKind, WindowKind};
use kads_core::records::{AccountBlock, QuotaSample, SessionRecord, Unit};
use kads_quota::admit::{admit, choose_account, Admit, ExternalUsage, QuotaView};
use kads_quota::autoscale::{fixer_factor, scale};
use kads_quota::limits::{apply_sample, clear_limits};
use kads_quota::probe::{parse_probe_json, should_poll, FileProbe, QuotaProbe, SessionLogProbe};
use kads_quota::rate_limit::{record_session_limit, SessionLimit, Settled};
use kads_quota::resources::{gaming_active, ram_floor};
use kads_store::{EventFilter, Store};

const NOW: &str = "2026-11-16T12:00:00Z";

fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).expect("rfc3339 literal").with_timezone(&Utc)
}

fn plus(t: DateTime<Utc>, secs: i64) -> DateTime<Utc> {
    t + Duration::seconds(secs)
}

fn now() -> DateTime<Utc> {
    at(NOW)
}

/// accounts.toml: `periods` is appended to the work account's table.
fn accounts_toml(periods: &str) -> String {
    format!(
        r#"
[[account]]
name = "personal"
provider = "anthropic"

[[account]]
name = "work"
provider = "anthropic"
{periods}

[[account]]
name = "spare"
provider = "anthropic"

[[failover]]
from = "personal"
to = "work"
"#
    )
}

/// quotas.toml: five_hour and seven_day for personal and work. `work_five_brake` sets the
/// explicit window brake for work five_hour; `on_stale` applies to every window.
fn quotas_toml(on_stale: &str, work_five_brake: Option<f64>) -> String {
    let brake = work_five_brake.map_or(String::new(), |b| format!("brake_pct = {b}\n"));
    format!(
        r#"
[defaults]
stale_after_s = 900
on_stale = "{on_stale}"

[[window]]
account = "personal"
window = "five_hour"
stale_after_s = 900
on_stale = "{on_stale}"

[[window]]
account = "personal"
window = "seven_day"
stale_after_s = 900
on_stale = "{on_stale}"

[[window]]
account = "work"
window = "five_hour"
stale_after_s = 900
on_stale = "{on_stale}"
{brake}
[[window]]
account = "work"
window = "seven_day"
stale_after_s = 900
on_stale = "{on_stale}"
"#
    )
}

fn config_full(on_stale: &str, work_five_brake: Option<f64>, periods: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n".to_string());
    sources.insert(
        "providers.toml".to_string(),
        "[[provider]]\nname = \"anthropic\"\nadapter = \"claude\"\n".to_string(),
    );
    sources.insert("accounts.toml".to_string(), accounts_toml(periods));
    sources.insert("quotas.toml".to_string(), quotas_toml(on_stale, work_five_brake));
    from_sources(Path::new("."), &sources).expect("test config must validate")
}

/// Standard config: work five_hour brakes at 40%, on_stale = assume_limited.
fn config() -> ConfigSet {
    config_full("assume_limited", Some(40.0), "")
}

fn sample(account: &str, window: WindowKind, used_pct: f64, observed: DateTime<Utc>, resets: Option<DateTime<Utc>>) -> QuotaSample {
    QuotaSample {
        account: account.to_string(),
        window,
        used_pct,
        resets_at: resets,
        observed_at: observed,
        source: "test".to_string(),
    }
}

/// Fresh five_hour and seven_day samples for one account, observed at `t`.
fn fresh(account: &str, t: DateTime<Utc>, five: f64, seven: f64) -> Vec<QuotaSample> {
    vec![
        sample(account, WindowKind::FiveHour, five, t, Some(plus(t, 5 * 3600))),
        sample(account, WindowKind::SevenDay, seven, t, Some(plus(t, 7 * 86400))),
    ]
}

fn block(account: &str, kind: BlockKind, window: Option<WindowKind>, until: Option<DateTime<Utc>>, set_at: DateTime<Utc>) -> AccountBlock {
    AccountBlock {
        account: account.to_string(),
        kind,
        window,
        until,
        reason: format!("{kind} test block"),
        source: "test".to_string(),
        set_at,
    }
}

fn view(samples: Vec<QuotaSample>, blocks: Vec<AccountBlock>) -> QuotaView {
    QuotaView { samples, blocks, ..Default::default() }
}

// (1) isolation: a limit on personal never affects work.
#[test]
fn personal_limit_does_not_block_work() {
    let cfg = config();
    let t = now();
    let mut samples = fresh("personal", t, 10.0, 10.0);
    samples.extend(fresh("work", t, 10.0, 10.0));
    let v = view(
        samples,
        vec![block("personal", BlockKind::Limit, Some(WindowKind::FiveHour), Some(at("2026-11-19T00:00:00Z")), t)],
    );
    assert!(matches!(admit(&cfg, &v, "personal", false, t), Admit::Limit { .. }));
    assert_eq!(admit(&cfg, &v, "work", false, t), Admit::Ok);
    assert_eq!(admit(&cfg, &v, "work", true, t), Admit::Ok);
    assert_eq!(admit(&cfg, &v, "nobody", false, t), Admit::Unknown);
}

// (2) no sample: Stale under assume_limited, Ok under assume_ok; an old sample is stale too.
#[test]
fn missing_sample_is_stale_unless_assume_ok() {
    let t = now();
    let cfg = config();
    let empty = view(vec![], vec![]);
    assert_eq!(
        admit(&cfg, &empty, "work", false, t),
        Admit::Stale { window: WindowKind::FiveHour, age_s: i64::MAX }
    );

    let old = view(vec![sample("work", WindowKind::FiveHour, 1.0, plus(t, -960), None)], vec![]);
    assert_eq!(
        admit(&cfg, &old, "work", false, t),
        Admit::Stale { window: WindowKind::FiveHour, age_s: 960 }
    );

    let lenient = config_full("assume_ok", Some(40.0), "");
    assert_eq!(admit(&lenient, &empty, "work", false, t), Admit::Ok);
    assert_eq!(admit(&lenient, &old, "work", false, t), Admit::Ok);
}

// (3) brake for non-urgent work, lifted for urgent; limit at 100 holds even when urgent.
#[test]
fn brake_applies_to_non_urgent_only() {
    let cfg = config();
    let t = now();
    let resets = plus(t, 5 * 3600);
    let mut samples = vec![sample("work", WindowKind::FiveHour, 45.0, t, Some(resets))];
    samples.push(sample("work", WindowKind::SevenDay, 10.0, t, None));
    let v = view(samples, vec![]);

    let braked = admit(&cfg, &v, "work", false, t);
    assert_eq!(
        braked,
        Admit::Brake { window: WindowKind::FiveHour, used_pct: 45.0, brake_pct: 40.0, until: Some(resets) }
    );
    assert!(braked.explain("work").contains("five_hour at 45% >= brake 40%"), "{}", braked.explain("work"));
    assert_eq!(admit(&cfg, &v, "work", true, t), Admit::Ok);

    let full = view(
        vec![
            sample("work", WindowKind::FiveHour, 100.0, t, Some(resets)),
            sample("work", WindowKind::SevenDay, 10.0, t, None),
        ],
        vec![],
    );
    assert_eq!(
        admit(&cfg, &full, "work", true, t),
        Admit::Limit { window: Some(WindowKind::FiveHour), until: Some(resets), reason: "sample at 100%".to_string() }
    );
}

// (4) apply_sample sets a limit at 100%; a newer sample clears it; an older one does not.
#[test]
fn newer_sample_clears_limit_older_does_not() {
    let cfg = config();
    let t0 = now();
    let t1 = plus(t0, 600);

    let mut store = Store::open_in_memory().unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 10.0, t0, None), t0).unwrap();
    let events = apply_sample(
        &mut store,
        &cfg,
        &sample("personal", WindowKind::FiveHour, 100.0, t0, Some(plus(t0, 5 * 3600))),
        t0,
    )
    .unwrap();
    assert!(events.iter().any(|e| e.kind == EventKind::Limit && e.summary.starts_with("limit set")));
    let v = QuotaView::load(&store).unwrap();
    assert!(matches!(admit(&cfg, &v, "personal", false, t0), Admit::Limit { .. }));

    // Newer sample below the limit clears it.
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 50.0, t1, None), t1).unwrap();
    assert!(
        events.iter().any(|e| e.kind == EventKind::Limit && e.summary.starts_with("limit cleared")),
        "{events:?}"
    );
    let v = QuotaView::load(&store).unwrap();
    assert_eq!(admit(&cfg, &v, "personal", false, t1), Admit::Ok);
    let logged = store
        .events(&EventFilter { kind: Some(EventKind::Limit), ..Default::default() })
        .unwrap();
    assert!(logged.iter().any(|e| e.summary.starts_with("limit cleared")));
}

#[test]
fn older_sample_does_not_clear_limit() {
    let cfg = config();
    let t0 = now();
    let mut store = Store::open_in_memory().unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 10.0, t0, None), t0).unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 100.0, t0, None), t0).unwrap();

    // A sample observed five minutes before the limit, applied a minute after it.
    let older = sample("personal", WindowKind::FiveHour, 50.0, plus(t0, -300), None);
    let events = apply_sample(&mut store, &cfg, &older, plus(t0, 60)).unwrap();
    assert!(!events.iter().any(|e| e.summary.starts_with("limit cleared")), "{events:?}");

    let v = QuotaView::load(&store).unwrap();
    assert!(matches!(admit(&cfg, &v, "personal", false, t0), Admit::Limit { .. }));
    let cleared = clear_limits(&mut store, &cfg, plus(t0, 60)).unwrap();
    assert!(cleared.is_empty());
}

#[test]
fn expired_limit_is_cleared() {
    let cfg = config();
    let t0 = now();
    let mut store = Store::open_in_memory().unwrap();
    let limit = block("personal", BlockKind::Limit, Some(WindowKind::FiveHour), Some(plus(t0, 60)), t0);
    store.set_block(&limit).unwrap();
    let cleared = clear_limits(&mut store, &cfg, plus(t0, 120)).unwrap();
    assert_eq!(cleared.len(), 1);
    assert!(cleared[0].summary.contains("expired"), "{}", cleared[0].summary);
    assert!(store.blocks().unwrap().is_empty());
}

// (5) choose_account: pins are advisory, failover edges are followed.
#[test]
fn choose_account_follows_d02() {
    let cfg = config();
    let t = now();
    let mut ok = fresh("personal", t, 10.0, 10.0);
    ok.extend(fresh("work", t, 10.0, 10.0));
    let healthy = view(ok.clone(), vec![]);

    // The lane is on work: work is used (unit pins are never consulted).
    let c = choose_account(&cfg, &healthy, "work", false, t);
    assert_eq!(c.account, "work");
    assert!(!c.via_failover);
    assert!(c.admit.is_ok());

    // Lane on personal, personal limited: fail over to work.
    let mut limited = ok.clone();
    limited.retain(|s| !(s.account == "personal" && s.window == WindowKind::FiveHour));
    limited.push(sample("personal", WindowKind::FiveHour, 100.0, t, Some(plus(t, 3600))));
    let limited_view = view(limited.clone(), vec![]);
    let c = choose_account(&cfg, &limited_view, "personal", false, t);
    assert_eq!(c.account, "work");
    assert!(c.via_failover);
    assert!(c.admit.is_ok());
    assert_eq!(c.primary, "personal");
    assert!(matches!(c.primary_admit, Admit::Limit { .. }));

    // D-130: the choice is made at every start. Once personal is ok again, the next start (a rework
    // of a unit that ran on work included) goes back to personal.
    let c = choose_account(&cfg, &healthy, "personal", false, t);
    assert_eq!(c.account, "personal");
    assert!(!c.via_failover);
    assert!(c.primary_admit.is_ok());
    assert!(c.failover_refusals.is_empty());

    // Lane on spare, which has no edge to work.
    let mut spare_ok = ok.clone();
    spare_ok.retain(|s| s.account != "spare");
    let c = choose_account(&cfg, &view(spare_ok, vec![]), "spare", false, t);
    assert_eq!(c.account, "spare");
    assert!(!c.via_failover);
    assert!(c.admit.is_ok());
}

// (6) autoscaling.
#[test]
fn autoscale_factor_and_scale() {
    let cfg = AutoscaleCfg::default();
    assert_eq!(fixer_factor(11, &cfg), 1.0);
    assert_eq!(fixer_factor(12, &cfg), 0.5);
    assert_eq!(fixer_factor(24, &cfg), 0.0);
    let off = AutoscaleCfg { enabled: false, ..AutoscaleCfg::default() };
    assert_eq!(fixer_factor(99, &off), 1.0);

    assert_eq!(scale(5, 0.5), 2);
    assert_eq!(scale(1, 0.5), 1);
    assert_eq!(scale(5, 0.0), 0);
    assert_eq!(scale(0, 1.0), 0);
    assert_eq!(scale(5, 1.0), 5);
}

// (7) probe parsing and the session log.
#[test]
fn parse_probe_json_both_shapes() {
    let t = now();
    let shape_a = r#"{"account":"work","windows":[
        {"window":"five_hour","used_pct":6.0,"resets_at":"2026-11-16T15:00:00Z","observed_at":"2026-11-16T11:59:00Z"},
        {"window":"seven_day","used_pct":40.5,"resets_at":"2026-11-20T00:00:00Z"}]}"#;
    let got = parse_probe_json(shape_a, None, "file", t).unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].account, "work");
    assert_eq!(got[0].window, WindowKind::FiveHour);
    assert_eq!(got[0].used_pct, 6.0);
    assert_eq!(got[0].resets_at, Some(at("2026-11-16T15:00:00Z")));
    assert_eq!(got[0].observed_at, at("2026-11-16T11:59:00Z"));
    assert_eq!(got[1].observed_at, t, "observed_at defaults to now");
    assert_eq!(got[1].source, "file");

    // No account in the JSON: the default account is used.
    let no_account = r#"{"windows":[{"window":"five_hour","used_pct":1.0}]}"#;
    assert_eq!(parse_probe_json(no_account, Some("personal"), "command", t).unwrap()[0].account, "personal");
    assert!(parse_probe_json(no_account, None, "command", t).is_err());

    let legacy = r#"{"checked_at": 1780000000.5, "usage": {
        "five_hour": {"percent": 6.0, "resets_at": "2026-11-16T15:00:00Z"},
        "seven_day": {"percent": 40.0, "resets_at": null},
        "seven_day_opus": {"percent": 3.0}}}"#;
    let got = parse_probe_json(legacy, Some("work"), "command", t).unwrap();
    assert_eq!(got.len(), 2, "non-window keys are skipped: {got:?}");
    let checked = DateTime::from_timestamp(1780000000, 500_000_000).unwrap();
    for s in &got {
        assert_eq!(s.observed_at, checked, "legacy observed_at is checked_at, not now");
        assert_eq!(s.account, "work");
    }
    assert!(parse_probe_json(legacy, None, "command", t).is_err(), "legacy needs a default account");

    assert!(parse_probe_json("not json", Some("work"), "file", t).is_err());
    assert!(parse_probe_json(r#"{"other":1}"#, Some("work"), "file", t).is_err());
}

#[test]
fn file_probe_reads_and_parses() {
    let dir = tempfile::tempdir().unwrap();
    let path: PathBuf = dir.path().join("usage.json");
    fs::write(&path, r#"{"account":"work","windows":[{"window":"five_hour","used_pct":12.5}]}"#).unwrap();
    let probe = FileProbe { name: "f".into(), path, account: None };
    let got = probe.probe(now()).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].used_pct, 12.5);
    assert_eq!(got[0].source, "file");
}

fn rate_line(ts: &str, kind: &str, status: &str, utilization: Option<f64>, resets: i64) -> String {
    let util = utilization.map_or(String::new(), |u| format!(",\"utilization\":{u}"));
    format!(
        "{{\"type\":\"rate_limit_event\",\"timestamp\":\"{ts}\",\"rate_limit_info\":{{\"rateLimitType\":\"{kind}\",\"status\":\"{status}\"{util},\"resetsAt\":{resets}}}}}"
    )
}

#[test]
fn session_log_probe_keeps_last_per_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let lines = [
        r#"{"type":"assistant","timestamp":"2026-11-16T09:00:00Z"}"#.to_string(),
        rate_line("2026-11-16T10:00:00Z", "five_hour", "allowed", Some(0.2), 1795000000),
        "not json at all".to_string(),
        rate_line("2026-11-16T10:30:00Z", "five_hour", "rejected", None, 1795000000),
        rate_line("2026-11-16T11:30:00Z", "seven_day", "allowed", Some(0.37), 1795500000),
        rate_line("2026-11-16T11:45:00Z", "five_hour", "allowed", Some(0.5), 1795000000),
        rate_line("2026-11-16T11:50:00Z", "bogus_window", "allowed", Some(0.9), 1795000000),
    ];
    fs::write(&path, lines.join("\n")).unwrap();
    let probe = SessionLogProbe { name: "s".into(), path: path.clone(), account: Some("work".into()) };
    let got = probe.probe(now()).unwrap();
    assert_eq!(got.len(), 2, "{got:?}");
    let five = got.iter().find(|s| s.window == WindowKind::FiveHour).unwrap();
    let seven = got.iter().find(|s| s.window == WindowKind::SevenDay).unwrap();
    assert!((five.used_pct - 50.0).abs() < 1e-9, "last five_hour event wins: {}", five.used_pct);
    assert_eq!(five.observed_at, at("2026-11-16T11:45:00Z"));
    assert_eq!(five.resets_at, DateTime::from_timestamp(1795000000, 0));
    assert!((seven.used_pct - 37.0).abs() < 1e-9);
    assert_eq!(five.source, "session_log");

    // A rejected event alone reads as 100%.
    let rejected = dir.path().join("rejected.jsonl");
    fs::write(&rejected, rate_line("2026-11-16T10:30:00Z", "five_hour", "rejected", None, 1795000000)).unwrap();
    let probe = SessionLogProbe { name: "r".into(), path: rejected, account: Some("work".into()) };
    let got = probe.probe(now()).unwrap();
    assert_eq!(got[0].used_pct, 100.0);

    let no_account = SessionLogProbe { name: "n".into(), path, account: None };
    assert!(no_account.probe(now()).is_err());
}

#[test]
fn gaming_check_and_ram_floor() {
    assert!(!gaming_active(&[]));
    let on = vec!["/bin/sh".to_string(), "-c".to_string(), "echo gamemode is active".to_string()];
    assert!(gaming_active(&on));
    let off = vec!["/bin/sh".to_string(), "-c".to_string(), "echo nothing running".to_string()];
    assert!(!gaming_active(&off));

    let res = kads_core::config::repo::Resources::default();
    assert_eq!(ram_floor(&res, false), 6.0);
    assert_eq!(ram_floor(&res, true), 12.0);
}

// (8) polling cadence, and the period override of the five-hour brake.
#[test]
fn should_poll_cases() {
    let t = now();
    assert!(!should_poll(None, Some(plus(t, 60)), t, 300), "retry pending blocks polling");
    assert!(should_poll(None, Some(plus(t, -60)), t, 300), "retry passed, never observed");
    assert!(should_poll(None, None, t, 300));
    assert!(!should_poll(Some(plus(t, -100)), None, t, 300));
    assert!(!should_poll(Some(plus(t, -300)), None, t, 300), "exactly poll_s old is not older");
    assert!(should_poll(Some(plus(t, -301)), None, t, 300));
    assert!(!should_poll(Some(plus(t, -1000)), Some(plus(t, 30)), t, 300));
}

fn period_toml(allow_full_window: bool) -> String {
    format!(
        r#"[[account.period]]
start = "2026-11-16T00:00:00Z"
end = "2026-11-17T00:00:00Z"
brake_five_hour_pct = 60
allow_full_window_ending_at_end = {allow_full_window}
"#
    )
}

#[test]
fn period_override_and_full_window() {
    let t = now();
    let resets_inside = at("2026-11-16T15:00:00Z");
    let resets_after = at("2026-11-17T03:00:00Z");
    let cfg_allow = config_full("assume_limited", None, &period_toml(true));
    let cfg_plain = config_full("assume_limited", None, &period_toml(false));

    let work = |five: f64, resets: DateTime<Utc>, at_time: DateTime<Utc>| {
        view(
            vec![
                sample("work", WindowKind::FiveHour, five, at_time, Some(resets)),
                sample("work", WindowKind::SevenDay, 10.0, at_time, None),
            ],
            vec![],
        )
    };

    // Inside the period, window ends before the period end, full-window flag: brake lifted.
    assert_eq!(admit(&cfg_allow, &work(70.0, resets_inside, t), "work", false, t), Admit::Ok);
    // Window outlives the period: the period brake of 60 applies.
    assert_eq!(
        admit(&cfg_allow, &work(70.0, resets_after, t), "work", false, t),
        Admit::Brake { window: WindowKind::FiveHour, used_pct: 70.0, brake_pct: 60.0, until: Some(resets_after) }
    );
    // Without the flag the period brake applies even when the window ends inside it.
    assert!(matches!(
        admit(&cfg_plain, &work(70.0, resets_inside, t), "work", false, t),
        Admit::Brake { brake_pct, .. } if brake_pct == 60.0
    ));
    // Outside the period the account's own brake (100, i.e. none) applies.
    // (D-112: the sample must still be inside its window then; one past its reset reads as unknown.)
    let later = at("2026-11-18T12:00:00Z");
    let resets_later = at("2026-11-18T15:00:00Z");
    assert_eq!(admit(&cfg_plain, &work(70.0, resets_later, later), "work", false, later), Admit::Ok);
}

// (8b) precedence of the five-hour brake: an active period beats the window's own brake_pct,
// which beats the account's brake_five_hour_pct; outside any period the window brake applies.
#[test]
fn active_period_wins_over_window_brake() {
    let t = now();
    let resets_inside = at("2026-11-16T15:00:00Z");
    let resets_after = at("2026-11-17T03:00:00Z");
    // Window brake 40 on work five_hour; period brake 60 covers `now`.
    let cfg_plain = config_full("assume_limited", Some(40.0), &period_toml(false));
    let cfg_allow = config_full("assume_limited", Some(40.0), &period_toml(true));
    let work = |five: f64, resets: DateTime<Utc>, at_time: DateTime<Utc>| {
        view(
            vec![
                sample("work", WindowKind::FiveHour, five, at_time, Some(resets)),
                sample("work", WindowKind::SevenDay, 10.0, at_time, None),
            ],
            vec![],
        )
    };

    // 50% is above the window brake of 40 but below the period brake of 60: admitted.
    assert_eq!(admit(&cfg_plain, &work(50.0, resets_after, t), "work", false, t), Admit::Ok);
    // 70% is above the period brake: the period's 60 is reported, not the window's 40.
    assert_eq!(
        admit(&cfg_plain, &work(70.0, resets_after, t), "work", false, t),
        Admit::Brake { window: WindowKind::FiveHour, used_pct: 70.0, brake_pct: 60.0, until: Some(resets_after) }
    );
    // Full-window flag and the window ends inside the period: no brake at all, even at 70%.
    assert_eq!(admit(&cfg_allow, &work(70.0, resets_inside, t), "work", false, t), Admit::Ok);
    // Outside the period the window's own brake (40) applies.
    // (D-112: the sample must still be inside its window then; one past its reset reads as unknown.)
    let later = at("2026-11-18T12:00:00Z");
    let resets_later = at("2026-11-18T15:00:00Z");
    assert_eq!(
        admit(&cfg_plain, &work(50.0, resets_later, later), "work", false, later),
        Admit::Brake { window: WindowKind::FiveHour, used_pct: 50.0, brake_pct: 40.0, until: Some(resets_later) }
    );
}

#[test]
fn quota_view_loads_from_store() {
    let t = now();
    let store = Store::open_in_memory().unwrap();
    store.insert_sample(&sample("work", WindowKind::FiveHour, 3.0, t, None)).unwrap();
    let v = QuotaView::load(&store).unwrap();
    assert_eq!(v.samples.len(), 1);
    assert!(v.blocks.is_empty());
}

#[test]
fn file_probe_missing_file_is_error() {
    let probe = FileProbe { name: "gone".into(), path: PathBuf::from("/nonexistent/kads-quota-test.json"), account: None };
    assert!(probe.probe(now()).is_err());
}

/// A session on `account` started at `started`, with the given token counts.
fn kads_session(account: &str, started: DateTime<Utc>, tokens: (u64, u64)) -> SessionRecord {
    SessionRecord {
        id: 0,
        unit: "U1".into(),
        lane: "fixer".into(),
        role: LaneRole::Fix,
        purpose: "implementation".into(),
        account: Some(account.into()),
        model: "fake-m".into(),
        adapter: "fake".into(),
        started,
        finished: Some(started),
        state: "done".into(),
        rc: Some(0),
        run_dir: None,
        cost_usd: None,
        input_tokens: Some(tokens.0),
        output_tokens: Some(tokens.1),
        pid: None,
        detail: String::new(),
    }
}

// (D-46) A jump in usage that no KADS session explains is recorded, and the brake it trips says so.
// A jump that a session in the same interval explains (1000 tokens or more) is not recorded.
#[test]
fn outside_usage_is_recorded_only_when_no_kads_session_explains_it() {
    let cfg = config();
    let t0 = now();
    let t1 = plus(t0, 1200);

    // No session in the interval: recorded, with the note the brake carries.
    let mut store = Store::open_in_memory().unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 10.0, t0, None), t0).unwrap();
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 41.0, t1, None), t1).unwrap();
    let external: Vec<_> = events.iter().filter(|e| e.kind == EventKind::ExternalUsage).collect();
    assert_eq!(external.len(), 1, "one external_usage event: {events:?}");
    assert_eq!(external[0].data["kads_sessions"].as_u64(), Some(0));
    assert_eq!(external[0].data["delta"].as_f64(), Some(31.0));
    let view = QuotaView::load(&store).unwrap();
    let brake = Admit::Brake { window: WindowKind::FiveHour, used_pct: 41.0, brake_pct: 40.0, until: None };
    let explained = brake.explain_with("personal", &view, t1);
    assert!(
        explained.contains(
            "brake tripped by usage not attributed to kads sessions (+31.0% since 12:00, 0 kads sessions)"
        ),
        "{explained}"
    );

    // A session of 1000 tokens or more in the interval explains the jump: nothing is recorded.
    let mut store = Store::open_in_memory().unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 10.0, t0, None), t0).unwrap();
    store.start_session(&kads_session("personal", plus(t0, 300), (900, 200))).unwrap();
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 41.0, t1, None), t1).unwrap();
    assert!(events.iter().all(|e| e.kind != EventKind::ExternalUsage), "{events:?}");

    // A session under 1000 tokens does not explain it: recorded, and the session is counted.
    let mut store = Store::open_in_memory().unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 10.0, t0, None), t0).unwrap();
    store.start_session(&kads_session("personal", plus(t0, 300), (400, 100))).unwrap();
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 41.0, t1, None), t1).unwrap();
    let external: Vec<_> = events.iter().filter(|e| e.kind == EventKind::ExternalUsage).collect();
    assert_eq!(external.len(), 1, "{events:?}");
    assert_eq!(external[0].data["kads_sessions"].as_u64(), Some(1));
}

#[test]
fn a_small_rise_is_not_outside_usage() {
    let cfg = config();
    let t0 = now();
    let mut store = Store::open_in_memory().unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 10.0, t0, None), t0).unwrap();
    let t1 = plus(t0, 600);
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 14.0, t1, None), t1).unwrap();
    assert!(events.iter().all(|e| e.kind != EventKind::ExternalUsage), "{events:?}");
}

#[test]
fn an_outside_usage_note_lapses_after_its_window_period() {
    let t0 = now();
    let record = |window, at| ExternalUsage {
        account: "personal".into(),
        window,
        at,
        from_pct: 10.0,
        to_pct: 41.0,
        delta: 31.0,
        kads_sessions: 0,
        since: t0,
    };
    let view = QuotaView {
        external: vec![record(WindowKind::FiveHour, t0), record(WindowKind::SevenDay, t0)],
        ..QuotaView::default()
    };
    assert!(view.external_note("personal", WindowKind::FiveHour, plus(t0, 4 * 3600)).is_some());
    assert!(view.external_note("personal", WindowKind::FiveHour, plus(t0, 6 * 3600)).is_none());
    assert!(view.external_note("personal", WindowKind::SevenDay, plus(t0, 6 * 86_400)).is_some());
    assert!(view.external_note("personal", WindowKind::SevenDay, plus(t0, 8 * 86_400)).is_none());
    assert!(view.external_note("work", WindowKind::FiveHour, plus(t0, 60)).is_none(), "other accounts");
}

/// Python test_account_failover.py::test_bad_usage_observation_is_refused: a utilization above
/// 100%, an empty window list and a boolean percent are all refused.
#[test]
fn py_test_bad_usage_observation_is_refused() {
    let t = now();
    let bad = [
        r#"{"account":"work","windows":[{"window":"five_hour","used_pct":150.0}]}"#,
        r#"{"account":"work","windows":[]}"#,
        r#"{"account":"work","windows":[{"window":"five_hour","used_pct":true}]}"#,
    ];
    for text in bad {
        assert!(parse_probe_json(text, Some("work"), "file", t).is_err(), "accepted: {text}");
    }
    let edges = r#"{"account":"work","windows":[{"window":"five_hour","used_pct":100.0},{"window":"seven_day","used_pct":0}]}"#;
    assert_eq!(parse_probe_json(edges, None, "file", t).unwrap().len(), 2, "0 and 100 are in range");
}

/// Python test_account_failover.py::test_unavailable_work_does_not_mutate_or_rotate_a_job: with
/// both accounts limited, the lane's account is kept, nothing is failed over and no pin is made.
#[test]
fn py_test_unavailable_work_does_not_mutate_or_rotate_a_job() {
    let cfg = config();
    let t = now();
    let both_limited = view(
        vec![
            sample("personal", WindowKind::FiveHour, 100.0, t, Some(plus(t, 3600))),
            sample("work", WindowKind::FiveHour, 100.0, t, Some(plus(t, 3600))),
        ],
        vec![],
    );
    let job = Unit::new("Q-9", UnitKind::Bug, "t", t);
    let c = choose_account(&cfg, &both_limited, "personal", false, t);
    assert_eq!(c.account, "personal");
    assert!(!c.via_failover);
    assert!(matches!(c.admit, Admit::Limit { .. }), "{:?}", c.admit);
    assert_eq!(c.failover_refusals.len(), 1, "the refused target is named");
    assert_eq!(c.failover_refusals[0].0, "work");
    assert_eq!(job.failover_account, None, "no pin is made");
    assert_eq!(job.account_pin, None);
}

/// Python test_account_failover.py::test_actual_weekly_reset_is_retained_instead_of_thirty_minute_polling:
/// a rejected seven_day rate event holds the account until its real reset, more than a day out.
#[test]
fn py_test_actual_weekly_reset_is_retained_instead_of_thirty_minute_polling() {
    let cfg = config();
    let t = now();
    let resets = t.timestamp() + 25 * 3600;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    fs::write(&path, rate_line("2026-11-16T12:00:00Z", "seven_day", "rejected", None, resets)).unwrap();
    let probe = SessionLogProbe { name: "s".into(), path, account: Some("personal".into()) };

    let mut store = Store::open_in_memory().unwrap();
    for s in probe.probe(t).unwrap() {
        apply_sample(&mut store, &cfg, &s, t).unwrap();
    }
    let v = QuotaView::load(&store).unwrap();
    match admit(&cfg, &v, "personal", false, t) {
        Admit::Limit { until: Some(until), .. } => {
            assert_eq!(until, DateTime::from_timestamp(resets, 0).unwrap(), "the real reset is kept");
            assert!(until - t > Duration::hours(24), "{until} is not a day out");
        }
        other => panic!("expected a limit until the weekly reset, got {other:?}"),
    }
}

/// Python test_account_failover.py::test_session_log_timestamp_does_not_rejuvenate_an_old_rate_event:
/// a rate event with no timestamp of its own is dated by the file's mtime, never by now.
#[test]
fn py_test_session_log_timestamp_does_not_rejuvenate_an_old_rate_event() {
    let t = now();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let undated = format!(
        "{{\"type\":\"rate_limit_event\",\"rate_limit_info\":{{\"rateLimitType\":\"five_hour\",\"status\":\"allowed\",\"utilization\":0.01,\"resetsAt\":{}}}}}",
        t.timestamp() + 3600
    );
    fs::write(&path, undated).unwrap();
    let an_hour_ago = t - Duration::hours(1);
    fs::File::options().write(true).open(&path).unwrap().set_modified(std::time::SystemTime::from(an_hour_ago)).unwrap();

    let probe = SessionLogProbe { name: "s".into(), path, account: Some("personal".into()) };
    let got = probe.probe(t).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].observed_at, an_hour_ago, "dated by the file mtime");
    assert!(got[0].observed_at < t - Duration::minutes(30), "an old event stays old");
}

// Python: test_account_infrastructure_pause_blocks_even_urgent_dispatch. An infra block holds the
// account for urgent work too; urgent lifts the brake only, not a block.
#[test]
fn an_infra_block_holds_an_urgent_lane_too() {
    let cfg = config();
    let t = now();
    let blocked = view(
        fresh("work", t, 10.0, 10.0),
        vec![block("work", BlockKind::Infra, None, None, t)],
    );
    assert!(matches!(admit(&cfg, &blocked, "work", true, t), Admit::Infra { .. }));
    assert!(matches!(admit(&cfg, &blocked, "work", false, t), Admit::Infra { .. }));
    let clear = view(fresh("work", t, 10.0, 10.0), vec![]);
    assert_eq!(admit(&cfg, &clear, "work", true, t), Admit::Ok);
}

// (D-81) on_stale = "use_last": the stale sample's numbers decide as if fresh, so staleness alone never blocks.
#[test]
fn stale_sample_under_the_limit_is_admitted_under_use_last() {
    let cfg = config_full("use_last", Some(40.0), "");
    let t = now();
    let old = plus(t, -960); // older than the 900 s default
    let v = view(vec![sample("work", WindowKind::FiveHour, 10.0, old, None)], vec![]);
    assert_eq!(admit(&cfg, &v, "work", false, t), Admit::Ok);
    // No sample at all is no verdict either: it is not stale, there is nothing to use.
    assert_eq!(admit(&cfg, &view(vec![], vec![]), "work", false, t), Admit::Ok);
}

#[test]
fn stale_sample_over_the_limit_still_limits_under_use_last() {
    let cfg = config_full("use_last", Some(40.0), "");
    let t = now();
    let old = plus(t, -960);
    let resets = plus(t, 3600);
    let v = view(vec![sample("work", WindowKind::FiveHour, 100.0, old, Some(resets))], vec![]);
    match admit(&cfg, &v, "work", false, t) {
        Admit::Limit { window, until, reason } => {
            assert_eq!(window, Some(WindowKind::FiveHour));
            assert_eq!(until, Some(resets));
            assert_eq!(reason, "sample at 100%");
        }
        other => panic!("a stale sample at the limit must still limit: {other:?}"),
    }
}

#[test]
fn stale_sample_over_the_brake_still_brakes_under_use_last() {
    let cfg = config_full("use_last", Some(40.0), "");
    let t = now();
    let old = plus(t, -960);
    let v = view(vec![sample("work", WindowKind::FiveHour, 45.0, old, None)], vec![]);
    assert_eq!(
        admit(&cfg, &v, "work", false, t),
        Admit::Brake { window: WindowKind::FiveHour, used_pct: 45.0, brake_pct: 40.0, until: None }
    );
    // Urgent work still lifts the brake, as for a fresh sample.
    assert_eq!(admit(&cfg, &v, "work", true, t), Admit::Ok);
}

#[test]
fn assume_limited_still_blocks_a_stale_sample() {
    let cfg = config();
    let t = now();
    let old = plus(t, -960);
    let v = view(vec![sample("work", WindowKind::FiveHour, 10.0, old, None)], vec![]);
    assert_eq!(admit(&cfg, &v, "work", false, t), Admit::Stale { window: WindowKind::FiveHour, age_s: 960 });
}

#[test]
fn use_last_stale_note_names_the_age_and_only_when_stale() {
    use kads_quota::admit::stale_used_note;
    let cfg = config_full("use_last", Some(40.0), "");
    let t = now();
    let stale = view(vec![sample("work", WindowKind::FiveHour, 10.0, plus(t, -960), None)], vec![]);
    assert_eq!(
        stale_used_note(&cfg, &stale, "work", WindowKind::FiveHour, t).as_deref(),
        Some("stale sample (age 16m) used as last known")
    );
    let fresh_view = view(vec![sample("work", WindowKind::FiveHour, 10.0, t, None)], vec![]);
    assert_eq!(stale_used_note(&cfg, &fresh_view, "work", WindowKind::FiveHour, t), None);
    // Under assume_limited the stale sample is not used: there is no such note.
    assert_eq!(stale_used_note(&config(), &stale, "work", WindowKind::FiveHour, t), None);
}

fn limit<'a>(account: Option<&'a str>, model: &'a str, reason: &'a str, until: Option<DateTime<Utc>>) -> SessionLimit<'a> {
    SessionLimit { account, model, reason, until, window: None, source: "fix", fallback_rest_s: 3600 }
}

/// The exact result line of P0-1 (state/runs/4919.r2/duet/02-worker/session.log:84), as the claude
/// adapter now reports it: a plan limit with its reset parsed from the text.
const WEEKLY: &str = "You've hit your weekly limit · resets Nov 26, 3am (Europe/London)";

/// D-110: a plan limit while the account's fresh sample of that window is well below 100 rests only
/// the model, until the reset; the account stays admitted and no failover happens.
#[test]
fn a_plan_limit_under_a_low_fresh_sample_rests_the_model_not_the_account() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let t = at("2026-11-21T22:21:48Z");
    for s in fresh("personal", plus(t, -60), 10.0, 44.0) {
        apply_sample(&mut store, &cfg, &s, plus(t, -60)).unwrap();
    }
    let reset = at("2026-11-26T03:00:00Z");
    let mut l = limit(Some("personal"), "claude-haiku-5-5", WEEKLY, Some(reset));
    l.window = Some(WindowKind::SevenDay);
    let got = record_session_limit(&store, &cfg, &l, 0.5, t).unwrap();
    assert!(matches!(&got, Settled::Model(r) if r.target == "claude-haiku-5-5" && r.until == reset), "{got:?}");
    assert!(store.blocks().unwrap().is_empty(), "no account block");
    let view = QuotaView::load(&store).unwrap();
    assert_eq!(admit(&cfg, &view, "personal", false, plus(t, 60)), Admit::Ok);
    let c = choose_account(&cfg, &view, "personal", false, plus(t, 60));
    assert!(!c.via_failover && c.account == "personal", "{c:?}");
    // The rest event says why.
    let ev = store.events(&EventFilter { kind: Some(EventKind::Rest), ..Default::default() }).unwrap();
    assert!(ev.iter().any(|e| e.summary.contains("plan limit of the model") && e.summary.contains("claude-haiku-5-5")), "{ev:?}");
}

/// D-110: the same limit blocks the account when the account's own numbers do not rule it out: a
/// sample near the limit, a stale sample, or none at all. The reset comes from the text.
#[test]
fn a_plan_limit_blocks_the_account_when_its_samples_cannot_rule_it_out() {
    let cfg = config();
    let t = at("2026-11-21T22:21:48Z");
    for (case, samples) in [
        ("near", fresh("personal", plus(t, -60), 10.0, 85.0)),
        ("stale", fresh("personal", plus(t, -3600), 10.0, 44.0)),
        ("none", Vec::new()),
    ] {
        let mut store = Store::open_in_memory().unwrap();
        for s in &samples {
            apply_sample(&mut store, &cfg, s, s.observed_at).unwrap();
        }
        let got = record_session_limit(&store, &cfg, &limit(Some("personal"), "claude-haiku-5-5", WEEKLY, None), 0.5, t).unwrap();
        let Settled::Account(b) = got else { panic!("{case}: {got:?}") };
        assert_eq!(b.window, Some(WindowKind::SevenDay), "{case}");
        assert!(b.until.is_some_and(|u| u > t && u - t < Duration::days(6)), "{case}: parsed reset {:?}", b.until);
        assert!(store.rests().unwrap().is_empty(), "{case}");
    }
}

/// D-111: a 429 with no plan words rests the model (not the account) with a full-jitter backoff
/// counted per (account, model); a Retry-After wins; a quiet hour starts the run over.
#[test]
fn a_transient_rate_limit_rests_the_model_with_jittered_backoff_per_account_and_model() {
    let cfg = config();
    let store = Store::open_in_memory().unwrap();
    let t = now();
    let mut got = Vec::new();
    for i in 0..6 {
        let at = plus(t, i * 600);
        let s = record_session_limit(&store, &cfg, &limit(Some("personal"), "m1", "API error 429: rate limited", None), 0.5, at).unwrap();
        assert!(matches!(&s, Settled::Model(r) if r.target == "m1"), "{s:?}");
        got.push((s.until().unwrap() - at).num_seconds());
    }
    assert_eq!(got, vec![300, 600, 1200, 2400, 3600, 3600]);
    assert!(store.blocks().unwrap().is_empty(), "no account block");
    // Another model on the same account has its own run.
    let other = record_session_limit(&store, &cfg, &limit(Some("personal"), "m2", "HTTP 429 Too Many Requests", None), 0.5, plus(t, 3000)).unwrap();
    assert_eq!(other.until(), Some(plus(t, 3000 + 300)));
    // Retry-After in the message wins over the backoff.
    let ra = record_session_limit(&store, &cfg, &limit(Some("work"), "m1", "429 Too Many Requests; retry-after: 45", None), 0.5, t).unwrap();
    assert_eq!(ra.until(), Some(plus(t, 45)));
    // After a quiet hour the run starts over.
    let quiet = plus(t, 5 * 600 + 3601);
    let s = record_session_limit(&store, &cfg, &limit(Some("personal"), "m1", "overloaded", None), 0.5, quiet).unwrap();
    assert_eq!(s.until(), Some(plus(quiet, 300)));
    // No account: still the model.
    let s = record_session_limit(&store, &cfg, &limit(None, "m3", "GoUsageLimitError: OpenCode Go usage limit reached (monthly, resets in ~12h 37m)", None), 0.5, t).unwrap();
    assert_eq!(s.until(), Some(plus(t, (12 * 60 + 37) * 60)));
}

/// D-110: a transient rate-limit block left on an account (the D-98 form) never moves a unit to the
/// failover account; a real limit still does.
#[test]
fn failover_ignores_a_transient_block() {
    let cfg = config();
    let t = now();
    let mut transient = block("personal", BlockKind::Limit, None, Some(plus(t, 600)), t);
    transient.reason = "API error 429: rate limited (transient: rests 10m, rate limit 1 in a row)".into();
    let mut samples = fresh("personal", t, 5.0, 5.0);
    samples.extend(fresh("work", t, 5.0, 5.0));
    let v = view(samples.clone(), vec![transient]);
    let c = choose_account(&cfg, &v, "personal", false, plus(t, 10));
    assert!(!c.via_failover && c.account == "personal", "{c:?}");
    let real = block("personal", BlockKind::Limit, Some(WindowKind::SevenDay), Some(plus(t, 86400)), t);
    let c = choose_account(&cfg, &view(samples, vec![real]), "personal", false, plus(t, 10));
    assert!(c.via_failover && c.account == "work", "{c:?}");
}

/// D-112: a file probe that re-reads an unchanged file stores and logs the observation once, and the
/// `limit set` event is written only when the block is new or its end changes.
#[test]
fn unchanged_probe_samples_are_stored_once_and_limit_events_fire_on_change() {
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let t = now();
    let reset = plus(t, 86400);
    let s = sample("personal", WindowKind::SevenDay, 100.0, t, Some(reset));
    let mut limit_events = 0;
    for pass in 0..5 {
        let events = apply_sample(&mut store, &cfg, &s, plus(t, pass * 600)).unwrap();
        limit_events += events.iter().filter(|e| e.summary.starts_with("limit set")).count();
    }
    assert_eq!(limit_events, 1);
    assert_eq!(store.samples_since("personal", WindowKind::SevenDay, plus(t, -1)).unwrap().len(), 1);
    let samples = store.events(&EventFilter { kind: Some(EventKind::QuotaSample), ..Default::default() }).unwrap();
    assert_eq!(samples.len(), 1, "{samples:?}");
    // A new observation at the same percent and reset: stored, but no new limit event.
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 100.0, plus(t, 900), Some(reset)), plus(t, 900)).unwrap();
    assert!(!events.iter().any(|e| e.summary.starts_with("limit set")), "{events:?}");
    // A new reset is a change.
    let later = plus(reset, 3600);
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 100.0, plus(t, 1800), Some(later)), plus(t, 1800)).unwrap();
    assert!(events.iter().any(|e| e.summary.starts_with("limit set")), "{events:?}");
}

/// D-112: a sample whose window has reset says nothing about the window now: it neither limits nor
/// sets a limit block.
#[test]
fn a_sample_past_its_reset_reads_as_unknown() {
    let cfg = config_full("use_last", Some(40.0), "");
    let mut store = Store::open_in_memory().unwrap();
    let t = now();
    let old = sample("work", WindowKind::FiveHour, 100.0, plus(t, -6 * 3600), Some(plus(t, -3600)));
    let events = apply_sample(&mut store, &cfg, &old, t).unwrap();
    assert!(!events.iter().any(|e| e.summary.starts_with("limit set")), "{events:?}");
    let v = view(vec![old.clone(), sample("work", WindowKind::SevenDay, 10.0, t, None)], vec![]);
    assert_eq!(admit(&cfg, &v, "work", false, t), Admit::Ok, "use_last: unknown is no verdict");
    let strict = config();
    let v = view(vec![old, sample("work", WindowKind::SevenDay, 10.0, t, None)], vec![]);
    assert!(matches!(admit(&strict, &v, "work", false, t), Admit::Stale { window: WindowKind::FiveHour, .. }));
}

fn dead_config(polls: Option<u32>) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n".to_string());
    sources.insert("providers.toml".to_string(), "[[provider]]\nname = \"anthropic\"\nadapter = \"claude\"\n".to_string());
    sources.insert("accounts.toml".to_string(), accounts_toml(""));
    let polls = polls.map_or(String::new(), |p| format!("dead_after_polls = {p}\n"));
    sources.insert(
        "quotas.toml".to_string(),
        format!(
            r#"
[defaults]
{polls}
[[probe]]
name = "work-usage"
kind = "file"
path = "/nonexistent"
account = "work"
every = "10m"

[[window]]
account = "work"
window = "five_hour"
probe = "work-usage"
brake_pct = 40.0
on_stale = "use_last"

[[window]]
account = "work"
window = "seven_day"
probe = "work-usage"
on_stale = "use_last"
"#
        ),
    );
    from_sources(Path::new("."), &sources).expect("test config must validate")
}

/// D-112: a braked window whose probe stopped (newest sample older than 3 x its 10 m interval)
/// reads as limited whatever its on_stale, and raises one pipeline notice; an unbraked window keeps
/// use_last; a fresh sample ends it with one recovery event.
#[test]
fn a_dead_probe_on_a_braked_window_reads_as_limited_and_notices_once() {
    let cfg = dead_config(None);
    let mut store = Store::open_in_memory().unwrap();
    let t = now();
    for s in fresh("work", t, 10.0, 20.0) {
        apply_sample(&mut store, &cfg, &s, t).unwrap();
    }
    let v = QuotaView::load(&store).unwrap();
    assert_eq!(admit(&cfg, &v, "work", false, plus(t, 30 * 60)), Admit::Ok, "at exactly 3 polls it is still alive");
    assert_eq!(admit(&cfg, &v, "work", false, plus(t, 31 * 60)), Admit::Stale { window: WindowKind::FiveHour, age_s: 31 * 60 });
    // Off by config.
    assert_eq!(admit(&dead_config(Some(0)), &v, "work", false, plus(t, 31 * 60)), Admit::Ok);

    let first = kads_quota::notice_dead_probes(&mut store, &cfg, plus(t, 31 * 60)).unwrap();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].kind, EventKind::Notify);
    assert_eq!(first[0].data["severity"], "pipeline");
    assert!(first[0].summary.contains("work-usage") && first[0].summary.contains("five_hour"), "{}", first[0].summary);
    assert!(kads_quota::notice_dead_probes(&mut store, &cfg, plus(t, 41 * 60)).unwrap().is_empty(), "once per episode");

    for s in fresh("work", plus(t, 50 * 60), 10.0, 20.0) {
        apply_sample(&mut store, &cfg, &s, plus(t, 50 * 60)).unwrap();
    }
    let back = kads_quota::notice_dead_probes(&mut store, &cfg, plus(t, 51 * 60)).unwrap();
    assert_eq!(back.len(), 1, "{back:?}");
    assert!(back[0].summary.contains("reporting again"), "{}", back[0].summary);
    let v = QuotaView::load(&store).unwrap();
    assert_eq!(admit(&cfg, &v, "work", false, plus(t, 51 * 60)), Admit::Ok);
}

// D-160: a plan limit with no window ("try again at Nov 29th", Codex) clears when the window it
// waits for resets early; it does not clear on another window, or on a sample merely below 100%.
fn windowless_plan_block(account: &str, until: DateTime<Utc>, set_at: DateTime<Utc>) -> AccountBlock {
    AccountBlock {
        reason: "ERROR: You've hit your usage limit. Try again at Nov 29th, 2026 9:54 PM.".to_string(),
        source: "review".to_string(),
        ..block(account, BlockKind::Limit, None, Some(until), set_at)
    }
}

#[test]
fn windowless_plan_block_clears_when_its_window_resets_early() {
    let cfg = config();
    let t0 = now();
    let weekly_end = plus(t0, 5 * 86400);
    let mut store = Store::open_in_memory().unwrap();
    // Before the block: weekly at 74%, resetting at the block's end (the provider refused below 100%).
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 74.0, plus(t0, -600), Some(plus(weekly_end, -60))), plus(t0, -600)).unwrap();
    store.set_block(&windowless_plan_block("personal", weekly_end, t0)).unwrap();

    // Same window, still below 100% and the same reset: the block holds.
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 75.0, plus(t0, 600), Some(plus(weekly_end, -60))), plus(t0, 600)).unwrap();
    assert!(!events.iter().any(|e| e.summary.starts_with("limit cleared")), "{events:?}");
    assert_eq!(store.blocks().unwrap().len(), 1);

    // The owner resets the week early: 0%, a reset two days past the block's end. The block clears.
    let t1 = plus(t0, 3600);
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 0.0, t1, Some(plus(weekly_end, 2 * 86400))), t1).unwrap();
    let cleared: Vec<_> = events.iter().filter(|e| e.summary.starts_with("limit cleared")).collect();
    assert_eq!(cleared.len(), 1, "{events:?}");
    assert!(cleared[0].summary.contains("reset early"), "{}", cleared[0].summary);
    assert!(store.blocks().unwrap().is_empty());
}

#[test]
fn windowless_plan_block_ignores_a_window_it_does_not_wait_for() {
    let cfg = config();
    let t0 = now();
    let five_end = plus(t0, 2 * 3600);
    let mut store = Store::open_in_memory().unwrap();
    // The five-hour window is what ran out; the weekly is low and resets days later.
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 98.0, plus(t0, -600), Some(five_end)), plus(t0, -600)).unwrap();
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 20.0, plus(t0, -600), Some(plus(t0, 4 * 86400))), plus(t0, -600)).unwrap();
    store.set_block(&windowless_plan_block("personal", five_end, t0)).unwrap();

    // A newer weekly sample (low, reset well past the block's end) must not clear a five-hour block.
    let t1 = plus(t0, 600);
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 21.0, t1, Some(plus(t0, 4 * 86400))), t1).unwrap();
    assert!(!events.iter().any(|e| e.summary.starts_with("limit cleared")), "{events:?}");
    assert_eq!(store.blocks().unwrap().len(), 1);
}
