//! Quota samples applied to the store: record the sample, set a limit when a window is at its
//! limit, and clear limits that have expired or been superseded by a newer sample.

use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind};
use kads_core::records::{AccountBlock, EventRecord, QuotaSample};
use kads_store::Store;
use serde_json::json;

use crate::admit::{limit_for, ExternalUsage, EXTERNAL_KEY_PREFIX};
use crate::Result;

const ACTOR: &str = "quota";

fn write_event(store: &Store, mut rec: EventRecord) -> Result<EventRecord> {
    rec.id = store.append_event(&rec)?;
    Ok(rec)
}

/// Insert `s`, log it, set a Limit block if it is at or over the window's limit, then run
/// [`clear_limits`]. Returns every event written, in order.
///
/// D-112: a sample already stored (same account, window and `observed_at`: a file probe re-reading
/// an unchanged file) is not stored or logged again; only [`clear_limits`] runs. A sample whose
/// window has already reset (`resets_at` at or before `now`) never sets a limit. The `limit set`
/// event is written only when the block is new or its end changed.
pub fn apply_sample(
    store: &mut Store,
    cfg: &ConfigSet,
    s: &QuotaSample,
    now: DateTime<Utc>,
) -> Result<Vec<EventRecord>> {
    if store.has_sample(&s.account, s.window, s.observed_at)? {
        return clear_limits(store, cfg, now);
    }
    let previous = store.sample_before(&s.account, s.window, s.observed_at)?;
    store.insert_sample(s)?;
    let mut events = Vec::new();

    let sample_rec = EventRecord::new(
        EventKind::QuotaSample,
        ACTOR,
        format!("{} {} at {}%", s.account, s.window, s.used_pct),
    )
    .at(now)
    .account(&s.account)
    .data(json!({
        "used_pct": s.used_pct,
        "resets_at": s.resets_at,
        "observed_at": s.observed_at,
        "source": s.source,
    }));
    events.push(write_event(store, sample_rec)?);

    if let Some(prev) = &previous {
        if let Some(event) = external_usage(store, cfg, prev, s, now)? {
            events.push(event);
        }
    }

    // A sample older than the newest one for its window must not set a limit the newer
    // sample has already superseded.
    let superseded = store
        .latest_samples()?
        .iter()
        .any(|n| n.account == s.account && n.window == s.window && n.observed_at > s.observed_at);
    let limit = limit_for(cfg, &s.account, s.window);
    let reset_passed = s.resets_at.is_some_and(|r| r <= now);
    if s.used_pct >= limit && !superseded && !reset_passed {
        let reason = format!("sample at {}%", s.used_pct);
        let unchanged = store
            .blocks()?
            .iter()
            .any(|b| b.account == s.account && b.kind == BlockKind::Limit && b.window == Some(s.window) && b.until == s.resets_at);
        store.set_block(&AccountBlock {
            account: s.account.clone(),
            kind: BlockKind::Limit,
            window: Some(s.window),
            until: s.resets_at,
            reason: reason.clone(),
            source: "sample".to_string(),
            set_at: now,
        })?;
        if !unchanged {
            let rec = EventRecord::new(
                EventKind::Limit,
                ACTOR,
                format!("limit set: {} {} ({reason})", s.account, s.window),
            )
            .at(now)
            .account(&s.account)
            .data(json!({ "until": s.resets_at, "source": "sample" }));
            events.push(write_event(store, rec)?);
        }
    }

    events.extend(clear_limits(store, cfg, now)?);
    Ok(events)
}

/// Usage that KADS did not cause (D-46). The used percentage rose by more than
/// `[reliability].external_usage_pct` since `prev`, and the KADS sessions of this account started
/// in between were none, or used under 1000 tokens together. Records the `external_usage` event
/// and keeps the latest record in kv `external.<account>.<window>`.
fn external_usage(
    store: &Store,
    cfg: &ConfigSet,
    prev: &QuotaSample,
    s: &QuotaSample,
    now: DateTime<Utc>,
) -> Result<Option<EventRecord>> {
    let delta = s.used_pct - prev.used_pct;
    if delta <= cfg.policy.reliability.external_usage_pct {
        return Ok(None);
    }
    let sessions: Vec<_> = store
        .sessions_since(prev.observed_at)?
        .into_iter()
        .filter(|x| x.account.as_deref() == Some(s.account.as_str()) && x.started <= s.observed_at)
        .collect();
    let tokens: u64 = sessions
        .iter()
        .map(|x| x.input_tokens.unwrap_or(0) + x.output_tokens.unwrap_or(0))
        .sum();
    if !sessions.is_empty() && tokens >= 1000 {
        return Ok(None);
    }
    let record = ExternalUsage {
        account: s.account.clone(),
        window: s.window,
        at: s.observed_at,
        from_pct: prev.used_pct,
        to_pct: s.used_pct,
        delta,
        kads_sessions: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
        since: prev.observed_at,
    };
    store.kv_set(
        &format!("{EXTERNAL_KEY_PREFIX}{}.{}", s.account, s.window.as_str()),
        &serde_json::to_string(&record)?,
        now,
    )?;
    let rec = EventRecord::new(
        EventKind::ExternalUsage,
        ACTOR,
        format!(
            "external usage on {} {}: {:.1}% -> {:.1}% since {} with {} kads session(s)",
            s.account,
            s.window,
            prev.used_pct,
            s.used_pct,
            prev.observed_at.format("%H:%M"),
            record.kads_sessions
        ),
    )
    .at(now)
    .account(&s.account)
    .data(serde_json::to_value(&record)?);
    write_event(store, rec).map(Some)
}

/// Clear each Limit block that has expired, or whose window has a newer sample below its limit.
/// Each clear appends a Limit event. Returns the events written.
pub fn clear_limits(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>) -> Result<Vec<EventRecord>> {
    let blocks = store.blocks()?;
    let samples = store.latest_samples()?;
    let mut events = Vec::new();
    for b in blocks.iter().filter(|b| b.kind == BlockKind::Limit) {
        let reason = match clear_reason(cfg, b, &samples, now) {
            Some(r) => Some(r),
            None => early_reset_reason(store, cfg, b, &samples)?,
        };
        let Some(reason) = reason else {
            continue;
        };
        store.clear_block(&b.account, BlockKind::Limit, b.window)?;
        let label = b.window.map_or_else(|| "-".to_string(), |w| w.to_string());
        let rec = EventRecord::new(
            EventKind::Limit,
            ACTOR,
            format!("limit cleared: {} {} ({reason})", b.account, label),
        )
        .at(now)
        .account(&b.account);
        events.push(write_event(store, rec)?);
    }
    Ok(events)
}

fn clear_reason(cfg: &ConfigSet, b: &AccountBlock, samples: &[QuotaSample], now: DateTime<Utc>) -> Option<String> {
    if b.until.is_some_and(|u| u <= now) {
        return Some("expired".to_string());
    }
    let Some(window) = b.window else {
        return transient_clear_reason(cfg, b, samples);
    };
    let latest = samples.iter().find(|s| s.account == b.account && s.window == window)?;
    (latest.observed_at > b.set_at && latest.used_pct < limit_for(cfg, &b.account, window))
        .then(|| format!("newer sample at {}% clears it", latest.used_pct))
}

/// A transient rate-limit block (no window, D-98) clears as soon as a sample of the account newer
/// than the block shows every window of the account below its limit: the provider was busy, the
/// account was not spent.
fn transient_clear_reason(cfg: &ConfigSet, b: &AccountBlock, samples: &[QuotaSample]) -> Option<String> {
    if !crate::rate_limit::is_transient(&b.reason) {
        return None;
    }
    let mine: Vec<&QuotaSample> = samples.iter().filter(|s| s.account == b.account).collect();
    if !mine.iter().any(|s| s.observed_at > b.set_at) {
        return None;
    }
    let configured = cfg.quotas.window.iter().filter(|w| w.account == b.account).map(|w| w.window);
    let mut windows: Vec<_> = mine.iter().map(|s| s.window).chain(configured).collect();
    windows.sort_by_key(|w| w.as_str());
    windows.dedup();
    let mut parts = Vec::new();
    for w in windows {
        let latest = mine.iter().find(|s| s.window == w)?;
        if latest.used_pct >= limit_for(cfg, &b.account, w) {
            return None;
        }
        parts.push(format!("{w} {}%", latest.used_pct));
    }
    Some(format!("fresh sample shows every window below its limit: {}", parts.join(", ")))
}

/// Slack when matching a block's end to a window's reset time: a provider's "try again at 9:54 PM"
/// and the probed `resets_at` differ by seconds to a minute.
const RESET_MATCH_S: i64 = 15 * 60;

/// D-160: a plan-limit block whose message named no window ("try again at Nov 29th, 2026 9:54 PM",
/// Codex) clears once the window it waits for has reset early. The block's window is the one whose
/// last sample before the block reset within [`RESET_MATCH_S`] of the block's end; it has reset when
/// a sample newer than the block moves that window's reset well past the block's end and shows it
/// below its limit (an owner-pressed or provider reset). A sample merely below the limit is not
/// enough: providers refuse below 100% (Codex refused at a 74% weekly sample on 2026-11-24).
fn early_reset_reason(
    store: &Store,
    cfg: &ConfigSet,
    b: &AccountBlock,
    samples: &[QuotaSample],
) -> Result<Option<String>> {
    if b.window.is_some() || crate::rate_limit::is_transient(&b.reason) {
        return Ok(None);
    }
    let Some(until) = b.until else {
        return Ok(None);
    };
    let slack = chrono::Duration::seconds(RESET_MATCH_S);
    for latest in samples.iter().filter(|s| s.account == b.account && s.observed_at > b.set_at) {
        let Some(new_reset) = latest.resets_at else {
            continue;
        };
        if new_reset <= until + slack || latest.used_pct >= limit_for(cfg, &b.account, latest.window) {
            continue;
        }
        let Some(before) = store.sample_before(&b.account, latest.window, b.set_at + chrono::Duration::seconds(1))? else {
            continue;
        };
        let matched = before.resets_at.is_some_and(|r| (r - until).num_seconds().abs() <= RESET_MATCH_S);
        if matched {
            return Ok(Some(format!(
                "{} reset early: now {}%, resets {} (the block waited for {})",
                latest.window,
                latest.used_pct,
                new_reset.format("%m-%d %H:%M UTC"),
                until.format("%m-%d %H:%M UTC")
            )));
        }
    }
    Ok(None)
}

/// kv prefix of a window whose probe is dead and has been reported (D-112).
pub const DEAD_KEY_PREFIX: &str = "quota.dead.";

/// D-112: one pipeline notice when a guarded window's probe stops (its newest sample is older than
/// `dead_after_polls` probe intervals, so admission now reads it as limited), and one plain event when
/// it recovers. Each episode is reported once (kv `quota.dead.<account>.<window>`). Returns the events.
pub fn notice_dead_probes(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>) -> Result<Vec<EventRecord>> {
    let view = crate::admit::QuotaView::load(store)?;
    let dead = crate::admit::dead_windows(cfg, &view, now);
    let mut events = Vec::new();
    for (account, window, d) in &dead {
        let key = format!("{DEAD_KEY_PREFIX}{account}.{}", window.as_str());
        if store.kv_get(&key)?.is_some() {
            continue;
        }
        store.kv_set(&key, &now.to_rfc3339(), now)?;
        let text = format!(
            "quota probe '{}' looks dead: the newest {account} {window} sample is {}m old (over {}m); \
             the account reads as limited until a fresh sample arrives",
            d.probe,
            d.age_s / 60,
            d.after_s / 60
        );
        let rec = EventRecord::new(EventKind::Notify, ACTOR, text)
            .at(now)
            .account(account)
            .data(json!({ "severity": "pipeline", "category": "pipeline", "probe": d.probe, "window": window, "age_s": d.age_s, "after_s": d.after_s }));
        events.push(write_event(store, rec)?);
    }
    for (key, since) in store.kv_prefix(DEAD_KEY_PREFIX)? {
        let rest = key.trim_start_matches(DEAD_KEY_PREFIX);
        if dead.iter().any(|(a, w, _)| rest == format!("{a}.{}", w.as_str())) {
            continue;
        }
        store.kv_delete(&key)?;
        let rec = EventRecord::new(EventKind::Limit, ACTOR, format!("quota probe for {rest} is reporting again (dead since {since})"))
            .at(now)
            .data(json!({ "recovered": rest, "since": since }));
        events.push(write_event(store, rec)?);
    }
    Ok(events)
}
