//! Account pacing (D-54): a generic port of the Python Luna pacing (`qwen/luna_pace.py`).
//!
//! The weekly (`seven_day`) usage of a paced account sets a level. Level 0 leaves every ceiling
//! alone; level 1 pauses scan roles; level 2 halves the fix ceiling; level 3 stops fix; level 4
//! caps review at one. The level rises one step when the burn rate outruns the budget that lasts to
//! the weekly reset, and falls one step when the burn runs well below it. A level only ever lowers
//! a ceiling, and a pace older than `stale` is ignored, so the ceilings apply again.
//!
//! The functions up to [`others_available`] are pure. [`step_paces`] is the one that touches the
//! store: the quota-probe tick calls it, and it writes the pace to kv `pace.<account>`.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::policy::PaceCfg;
use kads_core::config::ConfigSet;
use kads_core::model::WindowKind;
use kads_core::records::Rest;
use kads_core::timeutil::parse_duration;
use kads_store::Store;
use serde::{Deserialize, Serialize};

use crate::admit::{admit, QuotaView};
use crate::Result;

/// kv key prefix: `pace.<account>` holds the latest [`Pace`] of that account as JSON.
pub const PACE_KEY_PREFIX: &str = "pace.";

/// The highest level. Level 4 is reached when the weekly usage is inside the reserve.
pub const MAX_LEVEL: u8 = 4;

/// One step of the pace of one account. Field names follow the Python `decide()` output, plus
/// `at` (when the step was written; readers ignore a pace older than `stale`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pace {
    pub level: u8,
    /// When the level last changed. The up and down guards count from here.
    pub changed: DateTime<Utc>,
    /// Why this step is at its level: "steady", "burn X%/h > budget Y%/h", or the reserve text.
    pub why: String,
    /// Weekly used percent at this step.
    pub used: f64,
    pub hours_left: Option<f64>,
    /// Percent per hour that lasts to the reset (rounded to 2 decimals).
    pub budget_pct_h: Option<f64>,
    /// Percent per hour over the burn window (rounded to 2 decimals).
    pub burn_pct_h: Option<f64>,
    /// True at level 0: scan roles may run.
    pub scope: bool,
    /// Multiplier on the fix ceiling.
    pub fix_factor: f64,
    /// Review cap; Some(1) at level 4.
    pub qa_max: Option<u32>,
    pub others_available: bool,
    pub at: DateTime<Utc>,
}

impl Default for Pace {
    /// The pace before any step: level 0, no changes yet (the epoch), nothing capped.
    fn default() -> Self {
        Pace {
            level: 0,
            changed: DateTime::<Utc>::default(),
            why: "steady".to_string(),
            used: 0.0,
            hours_left: None,
            budget_pct_h: None,
            burn_pct_h: None,
            scope: true,
            fix_factor: 1.0,
            qa_max: None,
            others_available: false,
            at: DateTime::<Utc>::default(),
        }
    }
}

/// The numbers of one `[[pace]]` table, parsed (kads-core validates the durations first).
#[derive(Debug, Clone, PartialEq)]
pub struct PaceParams {
    pub reserve_pct: f64,
    pub burn_window: Duration,
    pub up: f64,
    pub down: f64,
    pub up_every: Duration,
    pub down_every: Duration,
    pub stale: Duration,
    pub fix_only_when_others_out: bool,
}

impl PaceParams {
    /// Python's constants (RESERVE 5, BURN_WINDOW_H 2, UP 1.2, DOWN 0.7, 30 and 60 minutes, STALE 1 h)
    /// are the defaults of [`PaceCfg`].
    pub fn from_cfg(cfg: &PaceCfg) -> PaceParams {
        let dur = |text: &str, fallback: Duration| parse_duration(text).unwrap_or(fallback);
        PaceParams {
            reserve_pct: cfg.reserve_pct,
            burn_window: dur(&cfg.burn_window, Duration::hours(2)),
            up: cfg.up,
            down: cfg.down,
            up_every: dur(&cfg.up_every, Duration::minutes(30)),
            down_every: dur(&cfg.down_every, Duration::minutes(60)),
            stale: dur(&cfg.stale, Duration::hours(1)),
            fix_only_when_others_out: cfg.fix_only_when_others_out,
        }
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Percent per hour of the rise over `window`, measured after the last weekly reset (a drop in
/// `history` or `used`). `history` is (observed at, used percent), oldest first. None unless at
/// least one hour of samples lies after that reset.
pub fn burn_rate(history: &[(DateTime<Utc>, f64)], used: f64, now: DateTime<Utc>, window: Duration) -> Option<f64> {
    let mut rows: Vec<(DateTime<Utc>, f64)> = history.iter().copied().filter(|(t, _)| now - *t <= window).collect();
    rows.push((now, used));
    let mut start = 0;
    for i in 1..rows.len() {
        if rows[i].1 < rows[i - 1].1 {
            start = i;
        }
    }
    let rows = &rows[start..];
    let (first, last) = (rows[0], rows[rows.len() - 1]);
    let dt_h = (last.0 - first.0).num_milliseconds() as f64 / 3_600_000.0;
    if dt_h < 1.0 {
        return None;
    }
    Some((last.1 - first.1).max(0.0) / dt_h)
}

/// The next pace from the previous one and this weekly reading. `reset` is the weekly reset (None
/// when the sample has none, which leaves the budget and the budget guards out).
pub fn pace(
    prev: &Pace,
    used: f64,
    reset: Option<DateTime<Utc>>,
    burn: Option<f64>,
    others_available: bool,
    now: DateTime<Utc>,
    params: &PaceParams,
) -> Pace {
    let hours_left = reset.map(|r| ((r - now).num_milliseconds() as f64 / 3_600_000.0).max(0.5));
    let budget = hours_left.map(|h| (100.0 - params.reserve_pct - used).max(0.0) / h);
    let mut level = prev.level;
    let mut changed = prev.changed;
    let mut why = "steady".to_string();
    if used >= 100.0 - params.reserve_pct {
        level = MAX_LEVEL;
        why = format!("{used}% used, inside the {:.0}% reserve", params.reserve_pct);
    } else if let (Some(budget), Some(burn)) = (budget, burn) {
        if burn > budget * params.up && level < MAX_LEVEL && now - changed >= params.up_every {
            level += 1;
            why = format!("burn {burn:.1}%/h > budget {budget:.1}%/h");
        } else if burn < budget * params.down && level > 0 && now - changed >= params.down_every {
            level -= 1;
            why = format!("burn {burn:.1}%/h < budget {budget:.1}%/h");
        }
    }
    if level != prev.level {
        changed = now;
    }
    let fix_factor = if level >= 3 || (params.fix_only_when_others_out && others_available) {
        0.0
    } else if level == 2 {
        0.5
    } else {
        1.0
    };
    Pace {
        level,
        changed,
        why,
        used,
        hours_left,
        budget_pct_h: budget.map(round2),
        burn_pct_h: burn.map(round2),
        scope: level < 1,
        fix_factor,
        qa_max: (level >= MAX_LEVEL).then_some(1),
        others_available,
        at: now,
    }
}

/// The pace in force: None when there is none or it is older than `stale`.
pub fn live(pace: Option<&Pace>, now: DateTime<Utc>, stale: Duration) -> Option<&Pace> {
    pace.filter(|p| now - p.at <= stale)
}

/// The ceiling for `kind` ("fix", "review" or "scan") with the pace applied. It only ever lowers
/// the ceiling. No live pace, or a kind listed in `unpaced`, leaves the ceiling as it is.
/// fix: 0 when the factor is 0 or the ceiling is 0, else max(1, floor(ceiling x factor)).
/// review: min(ceiling, max(1, qa_max)) when the pace sets a qa_max.
pub fn cap(kind: &str, ceiling: u32, pace: Option<&Pace>, unpaced: &[String], now: DateTime<Utc>, stale: Duration) -> u32 {
    let Some(p) = live(pace, now, stale) else {
        return ceiling;
    };
    if unpaced.iter().any(|k| k == kind) {
        return ceiling;
    }
    match kind {
        "fix" => {
            if p.fix_factor <= 0.0 || ceiling == 0 {
                0
            } else {
                ((f64::from(ceiling) * p.fix_factor).floor() as u32).max(1)
            }
        }
        "review" => match p.qa_max {
            Some(q) => ceiling.min(q.max(1)),
            None => ceiling,
        },
        _ => ceiling,
    }
}

/// Whether scan roles may run on the account now: true with no live pace, at level 0, or when
/// scan is unpaced.
pub fn scoping_allowed(pace: Option<&Pace>, unpaced: &[String], now: DateTime<Utc>, stale: Duration) -> bool {
    match live(pace, now, stale) {
        None => true,
        Some(p) => p.scope || unpaced.iter().any(|k| k == "scan"),
    }
}

/// True when any of `others` is available now: admitted by [`admit`] and with no active rest on
/// its provider (`provider:<name>`, the rest target the dispatch gates use).
pub fn others_available(cfg: &ConfigSet, view: &QuotaView, rests: &[Rest], others: &[String], now: DateTime<Utc>) -> bool {
    others.iter().any(|name| {
        let rested = cfg.account(name).is_some_and(|a| {
            let target = format!("provider:{}", a.provider);
            rests.iter().any(|r| r.target == target && r.until > now)
        });
        !rested && admit(cfg, view, name, false, now).is_ok()
    })
}

/// The paces stored in kv, by account.
pub fn load_paces(store: &Store) -> Result<std::collections::BTreeMap<String, Pace>> {
    Ok(store
        .kv_prefix(PACE_KEY_PREFIX)?
        .into_iter()
        .filter_map(|(key, value)| {
            let account = key.strip_prefix(PACE_KEY_PREFIX)?.to_string();
            Some((account, serde_json::from_str::<Pace>(&value).ok()?))
        })
        .collect())
}

/// Steps the pace of every enabled `[[pace]]` table once (the quota-probe tick). A table whose
/// account has no weekly sample, or a stale one, stores nothing: its kv pace is removed, so its
/// ceilings apply. Returns one line per level change.
pub fn step_paces(store: &Store, set: &ConfigSet, now: DateTime<Utc>) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    if set.policy.pace.iter().all(|p| !p.enabled) {
        return Ok(notes);
    }
    let view = QuotaView::load(store)?;
    let rests = store.rests()?;
    let paces = &view.paces;
    for cfg in set.policy.pace.iter().filter(|p| p.enabled) {
        let params = PaceParams::from_cfg(cfg);
        let key = format!("{PACE_KEY_PREFIX}{}", cfg.account);
        let weekly = view.samples.iter().find(|s| s.account == cfg.account && s.window == WindowKind::SevenDay);
        let Some(sample) = weekly.filter(|s| now - s.observed_at <= params.stale) else {
            store.kv_delete(&key)?;
            continue;
        };
        let history: Vec<(DateTime<Utc>, f64)> = store
            .samples_since(&cfg.account, WindowKind::SevenDay, now - params.burn_window)?
            .iter()
            .map(|s| (s.observed_at, s.used_pct))
            .collect();
        let burn = burn_rate(&history, sample.used_pct, now, params.burn_window);
        let prev = paces.get(&cfg.account).cloned().unwrap_or_default();
        let others = others_available(set, &view, &rests, &cfg.others, now);
        let next = pace(&prev, sample.used_pct, sample.resets_at, burn, others, now, &params);
        store.kv_set(&key, &serde_json::to_string(&next)?, now)?;
        if next.level != prev.level {
            notes.push(format!("pace {} level {} -> {}: {}", cfg.account, prev.level, next.level, next.why));
        }
    }
    Ok(notes)
}
