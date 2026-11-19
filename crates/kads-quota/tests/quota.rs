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

    // Stale pin: the unit was once on personal; the lane is on work.
    let mut pinned = Unit::new("Q-1", UnitKind::Bug, "t", t);
    pinned.account_pin = Some("personal".to_string());
    let c = choose_account(&cfg, &healthy, "work", Some(&pinned), false, t);
    assert_eq!(c.account, "work");
    assert!(!c.via_failover);
    assert!(c.admit.is_ok());

    // Lane on personal, personal limited: fail over to work.
    let mut limited = ok.clone();
    limited.retain(|s| !(s.account == "personal" && s.window == WindowKind::FiveHour));
    limited.push(sample("personal", WindowKind::FiveHour, 100.0, t, Some(plus(t, 3600))));
    let limited_view = view(limited.clone(), vec![]);
    let c = choose_account(&cfg, &limited_view, "personal", None, false, t);
    assert_eq!(c.account, "work");
    assert!(c.via_failover);
    assert!(c.admit.is_ok());
    assert_eq!(c.primary, "personal");
    assert!(matches!(c.primary_admit, Admit::Limit { .. }));

    // Unit started through the personal->work edge stays on work even when personal is ok.
    let mut rerouted = Unit::new("Q-2", UnitKind::Bug, "t", t);
    rerouted.failover_account = Some("work".to_string());
    let c = choose_account(&cfg, &healthy, "personal", Some(&rerouted), false, t);
    assert_eq!(c.account, "work");
    assert!(c.via_failover);
    assert!(c.primary_admit.is_ok());

    // Lane on spare, which has no edge to work: the failover pin is ignored.
    let mut spare_ok = ok.clone();
    spare_ok.retain(|s| s.account != "spare");
    let c = choose_account(&cfg, &view(spare_ok, vec![]), "spare", Some(&rerouted), false, t);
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
    let later = at("2026-11-18T12:00:00Z");
    assert_eq!(admit(&cfg_plain, &work(70.0, resets_after, later), "work", false, later), Admit::Ok);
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
    let later = at("2026-11-18T12:00:00Z");
    assert_eq!(
        admit(&cfg_plain, &work(50.0, resets_after, later), "work", false, later),
        Admit::Brake { window: WindowKind::FiveHour, used_pct: 50.0, brake_pct: 40.0, until: Some(resets_after) }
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
    let c = choose_account(&cfg, &both_limited, "personal", Some(&job), false, t);
    assert_eq!(c.account, "personal");
    assert!(!c.via_failover);
    assert!(matches!(c.admit, Admit::Limit { .. }), "{:?}", c.admit);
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

/// D-98: a 429 block clears as soon as a fresh sample shows every window below its limit; a real
/// usage limit with its reset does not.
#[test]
fn a_transient_rate_limit_clears_on_a_fresh_sample_below_every_limit() {
    use kads_quota::rate_limit::record_session_limit;
    let cfg = config();
    let mut store = Store::open_in_memory().unwrap();
    let t = now();
    let b = record_session_limit(&store, "personal", "API error 429: rate limited", None, None, "fix", t).unwrap();
    assert_eq!(b.until, Some(plus(t, 600)));
    let view = QuotaView::load(&store).unwrap();
    assert!(matches!(admit(&cfg, &view, "personal", false, plus(t, 60)), Admit::Limit { .. }));
    // A real usage limit on the other account, with the reset it names.
    let reset = plus(t, 3 * 3600);
    record_session_limit(&store, "work", "You've hit your usage limit", Some(reset), None, "fix", t).unwrap();

    // Only five_hour sampled: seven_day has no sample yet, so the block stays.
    apply_sample(&mut store, &cfg, &sample("personal", WindowKind::FiveHour, 3.0, plus(t, 60), None), plus(t, 60)).unwrap();
    assert!(store.blocks().unwrap().iter().any(|b| b.account == "personal"), "seven_day unknown");
    let events = apply_sample(&mut store, &cfg, &sample("personal", WindowKind::SevenDay, 18.0, plus(t, 61), None), plus(t, 61)).unwrap();
    assert!(events.iter().any(|e| e.summary.contains("limit cleared: personal")), "{events:?}");
    assert!(!store.blocks().unwrap().iter().any(|b| b.account == "personal"));

    for s in fresh("work", plus(t, 62), 3.0, 18.0) {
        apply_sample(&mut store, &cfg, &s, plus(t, 62)).unwrap();
    }
    let work: Vec<_> = store.blocks().unwrap().into_iter().filter(|b| b.account == "work").collect();
    assert_eq!(work.len(), 1, "a usage limit keeps its reset: {work:?}");
    assert_eq!(work[0].until, Some(reset));
}

/// D-98: consecutive 429s within an hour double the rest up to 2 h; one after a quiet hour starts over.
#[test]
fn rate_limit_backoff_doubles_within_the_hour_and_resets_after() {
    use kads_quota::rate_limit::record_session_limit;
    let store = Store::open_in_memory().unwrap();
    let t = now();
    let mut got = Vec::new();
    for i in 0..6 {
        let at = plus(t, i * 600);
        let b = record_session_limit(&store, "personal", "overloaded", None, None, "fix", at).unwrap();
        got.push((b.until.unwrap() - at).num_minutes());
    }
    assert_eq!(got, vec![10, 20, 40, 80, 120, 120]);
    let quiet = plus(t, 5 * 600 + 3601);
    let b = record_session_limit(&store, "personal", "overloaded", None, None, "fix", quiet).unwrap();
    assert_eq!(b.until, Some(plus(quiet, 600)));
}
