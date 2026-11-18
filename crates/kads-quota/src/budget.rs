//! Prepaid budgets (`accounts.toml [[budget]]`, stream/observe). The spend on an account since the
//! budget's start is the sum of its finished sessions' reported cost; a session that reports no
//! cost (OpenCode Go reports 0) is priced from its tokens. When the spend reaches the budget the
//! supervisor sets a manual block (keyed to the `monthly` window, so an operator's own manual block
//! is never touched) whose reason names the numbers and the fix; `kads why` shows it at the
//! `account_available` gate. The block is lifted when the spend is under the budget again (the
//! budget was raised). Running sessions are never stopped.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::accounts::Budget;
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, Severity, WindowKind};
use kads_core::records::{AccountBlock, EventRecord, SessionRecord};
use kads_store::Store;
use serde_json::json;

/// Source tag of the block a budget sets.
pub const SOURCE: &str = "budget";
/// The window the block is keyed to (it never clears by a sample: only manual blocks of this
/// window and source are the budget's).
pub const BLOCK_WINDOW: WindowKind = WindowKind::Monthly;

/// The spend on a budget's account.
#[derive(Debug, Clone, PartialEq)]
pub struct Spend {
    pub account: String,
    pub usd: f64,
    pub budget: f64,
    pub since: DateTime<Utc>,
    pub sessions: usize,
    /// Sessions whose cost was estimated from tokens.
    pub estimated: usize,
    /// Sessions that reported no cost and could not be priced (no price known).
    pub unpriced: usize,
}

impl Spend {
    pub fn pct(&self) -> f64 {
        if self.budget > 0.0 {
            100.0 * self.usd / self.budget
        } else {
            0.0
        }
    }
}

/// The cost of one finished session: its reported cost when above zero, else its tokens at the
/// budget's prices, else at the model's `[model.price]`. None when nothing prices it.
pub fn session_cost(cfg: &ConfigSet, b: Option<&Budget>, s: &SessionRecord) -> (Option<f64>, bool) {
    if let Some(c) = s.cost_usd.filter(|c| *c > 0.0) {
        return (Some(c), false);
    }
    let (inp, out) = (s.input_tokens.unwrap_or(0) as f64, s.output_tokens.unwrap_or(0) as f64);
    if inp == 0.0 && out == 0.0 {
        return (Some(0.0), false);
    }
    if let Some(b) = b.filter(|b| b.price_input > 0.0 || b.price_output > 0.0) {
        return (Some((inp * b.price_input + out * b.price_output) / 1e6), true);
    }
    let model = cfg.providers.model.iter().find(|m| m.id == s.model);
    match model.and_then(|m| m.price.as_ref()) {
        Some(p) => (Some((inp * p.input + out * p.output) / 1e6), true),
        None => (None, false),
    }
}

/// The spend on `b`'s account since its start.
pub fn spend(store: &Store, cfg: &ConfigSet, b: &Budget) -> kads_store::Result<Spend> {
    let since = b.since_utc().unwrap_or(DateTime::<Utc>::MIN_UTC);
    let mut sp = Spend { account: b.account.clone(), usd: 0.0, budget: b.usd, since, sessions: 0, estimated: 0, unpriced: 0 };
    for s in store.sessions_since(since)? {
        if s.account.as_deref() != Some(b.account.as_str()) || s.finished.is_none() {
            continue;
        }
        sp.sessions += 1;
        match session_cost(cfg, Some(b), &s) {
            (Some(c), est) => {
                sp.usd += c;
                if est {
                    sp.estimated += 1;
                }
            }
            (None, _) => sp.unpriced += 1,
        }
    }
    Ok(sp)
}

/// One pass over the budgets: block an account whose spend reached its budget, lift the block when
/// it no longer has, and warn once when the spend passes `warn_pct`. Returns one line per change.
pub fn enforce(store: &Store, cfg: &ConfigSet, now: DateTime<Utc>) -> kads_store::Result<Vec<String>> {
    let mut out = Vec::new();
    let blocks = store.blocks()?;
    for b in &cfg.accounts.budget {
        let sp = spend(store, cfg, b)?;
        let ours = blocks
            .iter()
            .find(|x| x.account == b.account && x.kind == BlockKind::Manual && x.window == Some(BLOCK_WINDOW) && x.source == SOURCE);
        let reached = sp.usd >= b.usd;
        let unpriced = if sp.unpriced > 0 { format!("; {} session(s) could not be priced", sp.unpriced) } else { String::new() };
        if reached && ours.is_none() {
            let reason = format!(
                "prepaid budget reached: ${:.2} of ${:.2} spent since {} ({} sessions{unpriced}); \
                 top up and raise accounts.toml [[budget]] usd for '{}'",
                sp.usd,
                b.usd,
                sp.since.format("%Y-%m-%d"),
                sp.sessions,
                b.account
            );
            store.set_block(&AccountBlock {
                account: b.account.clone(),
                kind: BlockKind::Manual,
                window: Some(BLOCK_WINDOW),
                until: Some(now + Duration::days(3650)),
                reason: reason.clone(),
                source: SOURCE.to_string(),
                set_at: now,
            })?;
            store.append_event(&EventRecord::new(EventKind::Limit, SOURCE, format!("{}: {reason}", b.account)).at(now).account(b.account.clone()))?;
            store.append_event(
                &EventRecord::new(EventKind::Notify, SOURCE, format!("{} lanes stopped: {reason}", b.account))
                    .at(now)
                    .account(b.account.clone())
                    .data(json!({ "severity": Severity::Pipeline.as_str(), "category": "pipeline" })),
            )?;
            out.push(format!("{}: budget reached, account blocked", b.account));
        } else if !reached && ours.is_some() {
            store.clear_block(&b.account, BlockKind::Manual, Some(BLOCK_WINDOW))?;
            store.append_event(
                &EventRecord::new(
                    EventKind::Limit,
                    SOURCE,
                    format!("{}: budget block lifted: ${:.2} of ${:.2} spent", b.account, sp.usd, b.usd),
                )
                .at(now)
                .account(b.account.clone()),
            )?;
            out.push(format!("{}: budget block lifted", b.account));
        }
        // One warning per budget and start date when the spend passes warn_pct.
        let key = format!("budget.warned.{}.{}", b.account, sp.since.timestamp());
        if b.warn_pct > 0.0 && !reached && sp.pct() >= b.warn_pct && store.kv_get(&key)?.is_none() {
            store.kv_set(&key, &now.to_rfc3339(), now)?;
            store.append_event(
                &EventRecord::new(
                    EventKind::Notify,
                    SOURCE,
                    format!(
                        "{} prepaid budget at {:.0}%: ${:.2} of ${:.2}; its lanes stop at 100%",
                        b.account,
                        sp.pct(),
                        sp.usd,
                        b.usd
                    ),
                )
                .at(now)
                .account(b.account.clone())
                .data(json!({ "severity": Severity::Pipeline.as_str(), "category": "pipeline" })),
            )?;
            out.push(format!("{}: budget warning at {:.0}%", b.account, sp.pct()));
        }
    }
    Ok(out)
}
