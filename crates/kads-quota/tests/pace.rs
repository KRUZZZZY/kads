//! Account pacing (D-54): the five tests of the Python `qwen/test_luna_pace.py`, ported with the same
//! inputs and the same expected values, and two tests of the stepping function that the Python
//! file never had (it stepped from the usage monitor, not from stored samples).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::policy::PaceCfg;
use kads_core::config::{from_sources, ConfigSet};
use kads_core::model::{BlockKind, WindowKind};
use kads_core::records::{AccountBlock, QuotaSample, Rest};
use kads_quota::admit::QuotaView;
use kads_quota::pace::{burn_rate, cap, load_paces, others_available, pace, scoping_allowed, step_paces, Pace, PaceParams};
use kads_store::Store;

const H: i64 = 3600;

fn at(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).unwrap()
}

/// `h` hours before `now` (fractional hours allowed, in whole milliseconds).
fn ago(now: DateTime<Utc>, h: f64) -> DateTime<Utc> {
    now - Duration::milliseconds((h * 3_600_000.0) as i64)
}

/// The Python constants: RESERVE 5, BURN_WINDOW_H 2, UP 1.2, DOWN 0.7, 30 and 60 minutes, STALE 1 h.
fn params() -> PaceParams {
    PaceParams::from_cfg(&PaceCfg::default())
}

const ACCOUNTS: &str = r#"
[[account]]
name = "codex"
provider = "openai"
check_config_dir = false

[[account]]
name = "opencode-go"
provider = "deepseek"
check_config_dir = false
"#;

const PROVIDERS: &str = r#"
[[provider]]
name = "openai"
adapter = "fake"

[[provider]]
name = "deepseek"
adapter = "fake"
"#;

fn config(policy: &str) -> ConfigSet {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("policy.toml".to_string(), policy.to_string());
    from_sources(Path::new("."), &sources).expect("test config must validate")
}

fn live_pace(at: DateTime<Utc>, fix_factor: f64, qa_max: Option<u32>, scope: bool) -> Pace {
    Pace { at, fix_factor, qa_max, scope, ..Pace::default() }
}

fn limit_block(account: &str, until: DateTime<Utc>, now: DateTime<Utc>) -> AccountBlock {
    AccountBlock {
        account: account.to_string(),
        kind: BlockKind::Limit,
        window: Some(WindowKind::SevenDay),
        until: Some(until),
        reason: "test limit".to_string(),
        source: "test".to_string(),
        set_at: now,
    }
}

#[test]
fn test_burn_rate_measures_after_a_reset() {
    let now = at(10 * H);
    let hist = vec![(ago(now, 1.9), 90.0), (ago(now, 1.5), 0.0), (ago(now, 0.5), 2.0)];
    let got = burn_rate(&hist, 4.0, now, Duration::hours(2)).expect("1.5 h of data after the reset");
    assert!((got - 4.0 / 1.5).abs() < 1e-9, "{got}");
    assert_eq!(burn_rate(&[], 4.0, now, Duration::hours(2)), None); // under an hour of data: no judgement
}

#[test]
fn test_steps_up_when_burning_too_fast_and_holds_otherwise() {
    let p0 = params();
    let now = at(100 * H);
    let reset = Some(now + Duration::hours(100)); // budget = (100-5-30)/100 = 0.65 %/h
    let p = pace(&Pace::default(), 30.0, reset, Some(2.4), false, now, &p0);
    assert_eq!((p.level, p.scope, p.fix_factor), (1, false, 1.0));
    let q = pace(&p, 31.0, reset, Some(2.4), false, now + Duration::seconds(600), &p0); // inside the 30-min guard
    assert_eq!(q.level, 1);
    let q = pace(&p, 31.0, reset, Some(2.4), false, now + Duration::minutes(30), &p0);
    assert_eq!((q.level, q.fix_factor), (2, 0.5));
    let prev = Pace { level: 2, changed: now, ..Pace::default() };
    let r = pace(&prev, 31.0, reset, Some(0.2), false, now + Duration::seconds(3700), &p0);
    assert_eq!(r.level, 1);
}

#[test]
fn test_reserve_and_other_fixers() {
    let now = at(0);
    let p = pace(&Pace::default(), 96.0, Some(now + Duration::hours(10)), None, false, now, &params());
    assert_eq!((p.level, p.qa_max, p.fix_factor), (4, Some(1), 0.0));
    // Python FIX_ONLY_WHEN_OTHERS_OUT = True: this table sets it explicitly.
    let fix_only = PaceParams::from_cfg(&PaceCfg { fix_only_when_others_out: true, ..PaceCfg::default() });
    let p = pace(&Pace::default(), 10.0, Some(now + Duration::hours(100)), Some(0.1), true, now, &fix_only);
    assert_eq!((p.level, p.fix_factor), (0, 0.0)); // another account has quota: Luna only reviews
}

#[test]
fn test_deepseek_available() {
    // Python: DeepSeek is available while the OpenCode Go route is not rested, or OpenDesign has quota.
    // KADS: the others of the pace are the accounts of the DeepSeek models (here opencode-go). An
    // account is unavailable while it is blocked or while its provider is rested.
    let cfg = config("");
    let now = at(1000);
    let others = vec!["opencode-go".to_string()];
    let blocked = QuotaView { blocks: vec![limit_block("opencode-go", at(2000), now)], ..Default::default() };
    assert!(!others_available(&cfg, &blocked, &[], &others, now));
    let expired = QuotaView { blocks: vec![limit_block("opencode-go", at(500), now)], ..Default::default() };
    assert!(others_available(&cfg, &expired, &[], &others, now));
    assert!(others_available(&cfg, &QuotaView::default(), &[], &others, now));
    let rests = vec![Rest { target: "provider:deepseek".to_string(), until: at(2000), reason: "test".to_string() }];
    assert!(!others_available(&cfg, &QuotaView::default(), &rests, &others, now));
}

#[test]
fn test_cap_lowers_but_never_raises_and_ignores_stale() {
    let now = at(10 * H);
    let stale = Duration::hours(1);
    let none: &[String] = &[];
    let fresh = live_pace(now, 0.5, Some(1), false);
    assert_eq!(cap("fix", 2, None, none, now, stale), 2); // no pace
    assert_eq!(
        (
            cap("fix", 2, Some(&fresh), none, now, stale),
            cap("fix", 1, Some(&fresh), none, now, stale),
            cap("fix", 0, Some(&fresh), none, now, stale),
            cap("review", 3, Some(&fresh), none, now, stale),
        ),
        (1, 1, 0, 1)
    );
    assert!(!scoping_allowed(Some(&fresh), none, now, stale));
    let old = live_pace(now - Duration::hours(2), 0.0, None, true);
    assert_eq!(cap("fix", 2, Some(&old), none, now, stale), 2); // stale: ignored
    assert!(scoping_allowed(Some(&old), none, now, stale));
    let unpaced = vec!["review".to_string()];
    let qa_capped = live_pace(now, 0.0, Some(1), true);
    // LUNA-QA-UNPACED: the review kind keeps its ceiling, the fix kind stays paced.
    assert_eq!(
        (cap("review", 2, Some(&qa_capped), &unpaced, now, stale), cap("fix", 2, Some(&qa_capped), &unpaced, now, stale)),
        (2, 0)
    );
}

/// The stepping function: one weekly sample history gives one step, stored in kv and read back.
#[test]
fn step_paces_steps_from_the_weekly_sample_and_stores_it() {
    let cfg = config("[[pace]]\naccount = \"codex\"\n");
    let store = Store::open_in_memory().unwrap();
    let t0 = at(100 * H);
    let reset = t0 + Duration::hours(100);
    for (when, used) in [(ago(t0, 1.5), 0.0), (ago(t0, 0.5), 2.0), (t0, 4.0)] {
        let sample = QuotaSample {
            account: "codex".to_string(),
            window: WindowKind::SevenDay,
            used_pct: used,
            resets_at: Some(reset),
            observed_at: when,
            source: "test".to_string(),
        };
        store.insert_sample(&sample).unwrap();
    }
    let notes = step_paces(&store, &cfg, t0).unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("pace codex level 0 -> 1"), "{notes:?}");
    let stored = load_paces(&store).unwrap();
    let p = &stored["codex"];
    assert_eq!((p.level, p.used, p.scope), (1, 4.0, false));
    assert_eq!(p.at, t0);
    assert!(p.burn_pct_h.is_some());
}

#[test]
fn step_paces_stores_nothing_without_a_weekly_sample() {
    let cfg = config("[[pace]]\naccount = \"codex\"\n");
    let store = Store::open_in_memory().unwrap();
    let notes = step_paces(&store, &cfg, at(100 * H)).unwrap();
    assert!(notes.is_empty());
    assert!(load_paces(&store).unwrap().is_empty());
}
