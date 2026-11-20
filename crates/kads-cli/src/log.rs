//! `kads log`: read the audit log.

use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, Utc};
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_core::timeutil::{fmt_local_full, parse_duration};
use kads_store::EventFilter;

use crate::cli::LogArgs;
use crate::ctx::Ctx;

pub fn run(ctx: &Ctx, args: &LogArgs) -> Result<i32> {
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    let now = Utc::now();
    let filter = EventFilter {
        since: args
            .since
            .as_deref()
            .map(|s| parse_when(s, now))
            .transpose()?,
        until: args
            .until
            .as_deref()
            .map(|s| parse_when(s, now))
            .transpose()?,
        lane: args.lane.clone(),
        unit: args.unit.clone(),
        kind: args
            .kind
            .as_deref()
            .map(|k| k.parse::<EventKind>().map_err(|e| anyhow!(e)))
            .transpose()?,
        limit: (args.limit > 0).then_some(args.limit),
        after_id: None,
    };
    for event in store.events(&filter)? {
        if args.json {
            println!("{}", serde_json::to_string(&event)?);
        } else {
            println!("{}", event_line(&event));
        }
    }
    Ok(0)
}

/// An RFC 3339 timestamp, or a duration back from `now`.
pub fn parse_when(s: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    let dur: Duration = parse_duration(s)
        .map_err(|e| anyhow!("bad time '{s}': not an RFC 3339 timestamp, and {e}"))?;
    now.checked_sub_signed(dur)
        .ok_or_else(|| anyhow!("time '{s}' is out of range"))
}

/// `<local time> <kind> [lane] [unit] [account] <summary>`; absent parts are left out.
pub fn event_line(e: &EventRecord) -> String {
    let mut parts = vec![fmt_local_full(e.at), e.kind.to_string()];
    if let Some(lane) = &e.lane {
        parts.push(format!("[{lane}]"));
    }
    if let Some(unit) = &e.unit {
        parts.push(format!("[{unit}]"));
    }
    if let Some(account) = &e.account {
        parts.push(format!("[{account}]"));
    }
    parts.push(e.summary.clone());
    parts.join(" ")
}
