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
pub fn apply_sample(
    store: &mut Store,
    cfg: &ConfigSet,
    s: &QuotaSample,
    now: DateTime<Utc>,
) -> Result<Vec<EventRecord>> {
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
    if s.used_pct >= limit && !superseded {
        let reason = format!("sample at {}%", s.used_pct);
        store.set_block(&AccountBlock {
            account: s.account.clone(),
            kind: BlockKind::Limit,
            window: Some(s.window),
            until: s.resets_at,
            reason: reason.clone(),
            source: "sample".to_string(),
            set_at: now,
        })?;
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
        let Some(reason) = clear_reason(cfg, b, &samples, now) else {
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
