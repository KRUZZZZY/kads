//! `kads status`: one snapshot of the queue, the running sessions, lanes, accounts and events.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::model::LaneRole;
use kads_core::records::{EventRecord, SessionRecord};
use kads_quota::{admit, Admit, QuotaView};
use kads_store::EventFilter;
use serde::Serialize;

use crate::ctx::Ctx;
use crate::ui_cmds;

#[derive(Debug, Serialize)]
pub struct StatusReport {
    pub at: DateTime<Utc>,
    pub units_by_status: BTreeMap<String, usize>,
    /// The one queue (D-88) and intake (D-89): ready units by class, and the intake decisions.
    pub queue: QueueReport,
    pub running: Vec<SessionRecord>,
    pub lanes: Vec<LaneState>,
    pub accounts: Vec<AccountState>,
    pub recent_events: Vec<EventRecord>,
    /// Every agent working now (with the supervisor's in-flight sessions and their phase) and the
    /// last finished (stream/observe).
    pub agents: serde_json::Value,
    /// The health verdict and its checks (`kads health`).
    pub health: serde_json::Value,
    /// The machine: current reading and recent history.
    pub machine: serde_json::Value,
}

#[derive(Debug, Serialize, Default)]
pub struct QueueReport {
    pub mode: String,
    pub ready: usize,
    pub ready_by_class: BTreeMap<String, usize>,
    pub duplicates: usize,
    pub refused: usize,
    pub clef_pending: usize,
    /// The re-rank sweep (stream/rest): open units Clef ranked on its current scale, of the pool.
    pub clef_ranked: usize,
    pub clef_pool: usize,
}

fn queue_report(set: &kads_core::config::ConfigSet, units: &[kads_core::records::Unit]) -> QueueReport {
    let mut r = QueueReport { mode: set.policy.queue.mode.clone(), ..QueueReport::default() };
    for u in units {
        if u.status.is_fix_dispatchable() {
            r.ready += 1;
            *r.ready_by_class.entry(kads_dispatch::queue::queue_class(set, u).to_string()).or_insert(0) += 1;
        }
        match u.data.pointer("/intake/decision").and_then(serde_json::Value::as_str) {
            Some("duplicate") => r.duplicates += 1,
            Some("rejected") => r.refused += 1,
            _ => {}
        }
        if u.status.is_open() && kads_job::intake::clef_pending(u) {
            r.clef_pending += 1;
        }
        if kads_job::intake::in_rerank_pool(u) {
            r.clef_pool += 1;
            if kads_job::intake::rank_on_scale(u) {
                r.clef_ranked += 1;
            }
        }
    }
    r
}

#[derive(Debug, Serialize)]
pub struct LaneState {
    pub name: String,
    pub enabled: bool,
    pub role: LaneRole,
}

#[derive(Debug, Serialize)]
pub struct AccountState {
    pub name: String,
    pub admit: Admit,
    pub explain: String,
}

/// `kads status`. Text (the default) is the view model rendered as text; `--json` is the report
/// below; `--view-model` is the view model as pretty JSON.
pub fn run(ctx: &Ctx, json: bool, view_model: bool, now_arg: Option<&str>) -> Result<i32> {
    if view_model {
        return ui_cmds::print_view_model(ctx, now_arg);
    }
    if !json {
        if let Some(line) = crate::supervisor::status_line(ctx) {
            println!("{line}");
        }
        return ui_cmds::print_status_text(ctx, now_arg);
    }
    let (set, _) = crate::observe::config_for_reading(ctx)?;
    let store = ctx.open_store(&set)?;
    let now = Utc::now();
    let view = QuotaView::load(&store)?;
    let health = crate::observe::full_health(ctx, None).map(|h| h.to_json()).unwrap_or_else(|e| {
        serde_json::json!({ "green": false, "state": "red", "line": format!("RED: {e:#}"), "checks": [] })
    });
    let report = StatusReport {
        at: now,
        units_by_status: store
            .count_by_status()?
            .into_iter()
            .map(|(status, n)| (status.as_str().to_string(), n))
            .collect(),
        queue: queue_report(&set, &store.list_units()?),
        running: store.running_sessions()?,
        lanes: set
            .lanes
            .lane
            .iter()
            .map(|l| LaneState {
                name: l.name.clone(),
                enabled: l.enabled,
                role: l.role,
            })
            .collect(),
        accounts: set
            .accounts
            .account
            .iter()
            .map(|a| {
                let verdict = admit(&set, &view, &a.name, false, now);
                let explain = verdict.explain(&a.name);
                AccountState {
                    name: a.name.clone(),
                    admit: verdict,
                    explain,
                }
            })
            .collect(),
        recent_events: store.events(&EventFilter {
            limit: Some(10),
            ..Default::default()
        })?,
        agents: kads_ui::agents::agents_json(&set, &store, now, kads_ui::agents::RECENT_FINISHED)?,
        health,
        machine: kads_ui::machine::history_json(&store, now),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(0)
}
