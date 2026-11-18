//! `kads stats --usage` (stream/observe): usage rates over the session records, per account and per
//! model: sessions started, tokens and cost per hour and per day, accept rate and cost per accepted
//! unit; how fast each quota window is being used, with when it runs out at that pace; and the
//! prepaid budgets. Read-only.
//!
//! Cost is the session's reported cost, or its tokens priced as `kads_quota::budget::session_cost`
//! does (OpenCode Go reports 0). Accepts are credited to the newest fix session on the unit that
//! finished before the accept.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::LaneRole;
use kads_core::records::SessionRecord;
use kads_core::timeutil::fmt_duration;
use kads_quota::budget::{self, session_cost};
use kads_store::Store;
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::dispatch_cmds::parse_now;
use crate::log::parse_when;
use crate::render::table;

/// Hours of quota samples a burn rate is measured over.
const BURN_HOURS: i64 = 6;

#[derive(Debug, Default, Clone)]
struct Group {
    sessions: usize,
    running: usize,
    finished: usize,
    failed: usize,
    input: u64,
    output: u64,
    cost: f64,
    unpriced: usize,
    fix_units: std::collections::BTreeSet<String>,
    accepted: usize,
    day_input: u64,
    day_output: u64,
    day_cost: f64,
}

fn add(g: &mut Group, cfg: &ConfigSet, s: &SessionRecord, now: DateTime<Utc>) {
    g.sessions += 1;
    if s.finished.is_none() {
        g.running += 1;
        return;
    }
    g.finished += 1;
    if kads_ui::health::FAILED_STATES.contains(&s.state.as_str()) {
        g.failed += 1;
    }
    let (inp, out) = (s.input_tokens.unwrap_or(0), s.output_tokens.unwrap_or(0));
    g.input += inp;
    g.output += out;
    let cost = session_cost(cfg, None, s).0;
    match cost {
        Some(c) => g.cost += c,
        None => g.unpriced += 1,
    }
    if s.finished.is_some_and(|f| now - f <= Duration::days(1)) {
        g.day_input += inp;
        g.day_output += out;
        g.day_cost += cost.unwrap_or(0.0);
    }
    if s.role == LaneRole::Fix {
        g.fix_units.insert(s.unit.clone());
    }
}

/// What a session was for, for the verification share (STRUCTURE.md item d): `verification` is a
/// review lane or a purpose naming a review, a feature verification, a CI triage, a repair review, a
/// sweep or a check; `implementation` is a fix, integration or duet session; everything else (scans,
/// triage, diagnostics, train supervision) is `other` and is in neither side of the share. Deterministic
/// checks (submit rows, negative control, the proof manifest) run no model, so they have no tokens.
pub fn session_class(s: &SessionRecord) -> &'static str {
    let p = s.purpose.as_str();
    let verifying = ["review", "verify", "ci-triage", "sweep", "check", "qa"].iter().any(|w| p.contains(w));
    if s.role == LaneRole::Review || verifying {
        "verification"
    } else if matches!(p, "implementation" | "integration" | "mechanical") || p.starts_with("duet-") || p == "fix" {
        "implementation"
    } else {
        "other"
    }
}

#[derive(Default)]
struct Share {
    ver_tokens: u64,
    impl_tokens: u64,
    other_tokens: u64,
    ver_cost: f64,
    impl_cost: f64,
    other_cost: f64,
    sessions: usize,
}

fn pct(part: f64, whole: f64) -> Value {
    if whole > 0.0 { json!(round(part / whole * 100.0, 1)) } else { Value::Null }
}

fn share_json(key: &str, g: &Share) -> Value {
    let (vt, it) = (g.ver_tokens as f64, g.impl_tokens as f64);
    json!({
        "key": key, "sessions": g.sessions,
        "verification_tokens": g.ver_tokens, "implementation_tokens": g.impl_tokens, "other_tokens": g.other_tokens,
        "verification_cost_usd": round(g.ver_cost, 4), "implementation_cost_usd": round(g.impl_cost, 4), "other_cost_usd": round(g.other_cost, 4),
        "verification_token_share_pct": pct(vt, vt + it),
        "verification_cost_share_pct": pct(g.ver_cost, g.ver_cost + g.impl_cost),
    })
}

/// The share of tokens and cost spent on verification against implementation, per UTC day of the
/// session's finish, and in total. No quota: it only reports.
pub fn verification_share(cfg: &ConfigSet, sessions: &[SessionRecord]) -> Value {
    let mut days: BTreeMap<String, Share> = BTreeMap::new();
    let mut total = Share::default();
    for s in sessions.iter().filter(|s| s.finished.is_some()) {
        let tokens = s.input_tokens.unwrap_or(0) + s.output_tokens.unwrap_or(0);
        let cost = session_cost(cfg, None, s).0.unwrap_or(0.0);
        let day = s.finished.map_or_else(String::new, |f| f.format("%Y-%m-%d").to_string());
        for g in [days.entry(day).or_default(), &mut total] {
            g.sessions += 1;
            match session_class(s) {
                "verification" => {
                    g.ver_tokens += tokens;
                    g.ver_cost += cost;
                }
                "implementation" => {
                    g.impl_tokens += tokens;
                    g.impl_cost += cost;
                }
                _ => {
                    g.other_tokens += tokens;
                    g.other_cost += cost;
                }
            }
        }
    }
    json!({
        "total": share_json("total", &total),
        "per_day": days.iter().map(|(d, g)| share_json(d, g)).collect::<Vec<_>>(),
    })
}

/// Compute the whole report as JSON.
pub fn report(cfg: &ConfigSet, store: &Store, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<Value> {
    let sessions = store.sessions_since(since)?;
    let hours = ((now - sessions.first().map_or(since, |s| s.started.max(since))).num_seconds() as f64 / 3600.0).max(1.0 / 60.0);
    let mut by_account: BTreeMap<String, Group> = BTreeMap::new();
    let mut by_model: BTreeMap<String, Group> = BTreeMap::new();
    for s in &sessions {
        add(by_account.entry(s.account.clone().unwrap_or_else(|| "-".into())).or_default(), cfg, s, now);
        add(by_model.entry(s.model.clone()).or_default(), cfg, s, now);
    }
    // Credit each accept in the window to the newest fix session that finished before it.
    for a in store.accepted_rows()?.iter().filter(|a| a.at >= since) {
        let credited = store
            .sessions_for_unit(&a.unit)?
            .into_iter()
            .filter(|s| s.role == LaneRole::Fix && s.finished.is_some_and(|f| f <= a.at))
            .max_by_key(|s| s.finished);
        if let Some(s) = credited {
            if let Some(g) = by_account.get_mut(s.account.as_deref().unwrap_or("-")) {
                g.accepted += 1;
            }
            if let Some(g) = by_model.get_mut(&s.model) {
                g.accepted += 1;
            }
        }
    }
    let group_json = |key: &str, g: &Group| {
        let accept_rate = if g.fix_units.is_empty() { Value::Null } else { json!(g.accepted as f64 / g.fix_units.len() as f64) };
        let per_accept = if g.accepted == 0 { Value::Null } else { json!(round(g.cost / g.accepted as f64, 4)) };
        json!({
            "key": key,
            "sessions": g.sessions, "running": g.running, "finished": g.finished, "failed": g.failed,
            "input_tokens": g.input, "output_tokens": g.output,
            "tokens_per_hour": round((g.input + g.output) as f64 / hours, 0),
            "cost_usd": round(g.cost, 4), "cost_per_hour": round(g.cost / hours, 4),
            "tokens_last_24h": g.day_input + g.day_output, "cost_last_24h": round(g.day_cost, 4),
            "unpriced_sessions": g.unpriced,
            "fix_units": g.fix_units.len(), "accepted": g.accepted,
            "accept_rate": accept_rate, "cost_per_accept": per_accept,
        })
    };
    let windows: Vec<Value> = cfg.quotas.window.iter().map(|w| burn(store, &w.account, w.window, now)).collect::<Result<_>>()?;
    let budgets: Vec<Value> = cfg
        .accounts
        .budget
        .iter()
        .map(|b| {
            let sp = budget::spend(store, cfg, b)?;
            let days = ((now - sp.since).num_seconds() as f64 / 86400.0).max(1.0 / 24.0);
            let per_day = sp.usd / days;
            let left = (b.usd - sp.usd).max(0.0);
            Ok(json!({
                "account": b.account, "budget_usd": b.usd, "since": sp.since.to_rfc3339(),
                "spent_usd": round(sp.usd, 4), "pct": round(sp.pct(), 1), "per_day_usd": round(per_day, 4),
                "days_left": if per_day > 0.0 { json!(round(left / per_day, 1)) } else { Value::Null },
                "sessions": sp.sessions, "estimated": sp.estimated, "unpriced": sp.unpriced,
            }))
        })
        .collect::<Result<_>>()?;
    Ok(json!({
        "since": since.to_rfc3339(),
        "hours": round(hours, 2),
        "by_account": by_account.iter().map(|(k, g)| group_json(k, g)).collect::<Vec<_>>(),
        "by_model": by_model.iter().map(|(k, g)| group_json(k, g)).collect::<Vec<_>>(),
        "verification": verification_share(cfg, &sessions),
        "windows": windows,
        "budgets": budgets,
    }))
}

fn round(x: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (x * f).round() / f
}

/// The burn rate of one quota window over the last [`BURN_HOURS`]: percentage points per hour,
/// measured since the last reset seen in the samples, and when the window reaches 100% at that pace
/// (or that it resets first).
fn burn(store: &Store, account: &str, window: kads_core::model::WindowKind, now: DateTime<Utc>) -> Result<Value> {
    let mut samples = store.samples_since(account, window, now - Duration::hours(BURN_HOURS))?;
    samples.sort_by_key(|s| s.observed_at);
    // Measure from the newest drop (a reset) on.
    if let Some(i) = samples.windows(2).rposition(|w| w[1].used_pct + 0.5 < w[0].used_pct) {
        samples.drain(..=i);
    }
    let latest = samples.last();
    let mut v = json!({
        "account": account, "window": window.as_str(),
        "pct": latest.map(|s| s.used_pct), "resets_at": latest.and_then(|s| s.resets_at).map(|t| t.to_rfc3339()),
        "observed_at": latest.map(|s| s.observed_at.to_rfc3339()),
        "pct_per_hour": Value::Null, "runs_out_at": Value::Null, "note": "",
    });
    let (Some(first), Some(last)) = (samples.first(), latest) else {
        v["note"] = json!(format!("no samples in the last {BURN_HOURS} h"));
        return Ok(v);
    };
    let hours = (last.observed_at - first.observed_at).num_seconds() as f64 / 3600.0;
    if hours < 0.25 {
        v["note"] = json!("too few samples to measure a rate");
        return Ok(v);
    }
    let rate = (last.used_pct - first.used_pct) / hours;
    v["pct_per_hour"] = json!(round(rate, 2));
    if rate <= 0.0 {
        v["note"] = json!("not rising");
        return Ok(v);
    }
    let out = last.observed_at + Duration::seconds(((100.0 - last.used_pct) / rate * 3600.0) as i64);
    v["runs_out_at"] = json!(out.to_rfc3339());
    v["note"] = json!(match last.resets_at {
        Some(r) if r <= out => format!("resets first ({} before running out)", fmt_duration(out - r)),
        _ => format!("runs out in {} at this pace", fmt_duration((out - now).max(Duration::zero()))),
    });
    Ok(v)
}

/// `kads stats --usage [--since D] [--by account|model] [--json]`. Default window 7 days.
pub fn run(ctx: &Ctx, now_arg: Option<&str>, since: Option<&str>, _by: &str, json_out: bool) -> Result<i32> {
    let now = parse_now(now_arg)?;
    let since = match since {
        Some(s) => parse_when(s, now)?,
        None => now - Duration::days(7),
    };
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    let v = report(&set, &store, since, now)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print!("{}", text(&v));
    }
    Ok(0)
}

fn text(v: &Value) -> String {
    let mut out = format!(
        "kads usage since {} ({:.1} h). Cost: reported, else tokens x price; Go reports $0, so set a [[budget]] price.\n",
        v["since"].as_str().unwrap_or(""),
        v["hours"].as_f64().unwrap_or(0.0)
    );
    let f = |x: &Value, k: &str, p: usize| x.get(k).and_then(Value::as_f64).map_or("-".to_string(), |n| format!("{n:.p$}"));
    let i = |x: &Value, k: &str| x.get(k).and_then(Value::as_f64).map_or("-".to_string(), |n| kads_ui::agents::short_tokens(n.max(0.0) as u64));
    for (title, key) in [("BY ACCOUNT", "by_account"), ("BY MODEL", "by_model")] {
        out.push_str(&format!("\n{title}\n"));
        let rows: Vec<Vec<String>> = v[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| {
                vec![
                    g["key"].as_str().unwrap_or("").to_string(),
                    format!("{} ({} run)", g["sessions"], g["running"]),
                    g["failed"].to_string(),
                    i(g, "tokens_per_hour"),
                    i(g, "tokens_last_24h"),
                    f(g, "cost_per_hour", 3),
                    f(g, "cost_last_24h", 2),
                    format!("{}/{}", g["accepted"], g["fix_units"]),
                    g["accept_rate"].as_f64().map_or("-".into(), |r| format!("{:.0}%", r * 100.0)),
                    f(g, "cost_per_accept", 2),
                ]
            })
            .collect();
        if rows.is_empty() {
            out.push_str("no sessions in this window\n");
        } else {
            out.push_str(&table(
                &["KEY", "SESSIONS", "FAILED", "TOK/H", "TOK 24H", "$/H", "$ 24H", "ACCEPTED/UNITS", "ACCEPT", "$/ACCEPT"],
                &rows,
            ));
        }
    }
    out.push_str("\nVERIFICATION SHARE (checks run no model; reviews, feature verification, sweeps and CI triage against implementation)\n");
    let share_row = |g: &Value| {
        vec![
            g["key"].as_str().unwrap_or("").to_string(),
            g["sessions"].to_string(),
            kads_ui::agents::short_tokens(g["verification_tokens"].as_u64().unwrap_or(0)),
            kads_ui::agents::short_tokens(g["implementation_tokens"].as_u64().unwrap_or(0)),
            g["verification_token_share_pct"].as_f64().map_or("-".into(), |p| format!("{p:.1}%")),
            f(g, "verification_cost_usd", 2),
            f(g, "implementation_cost_usd", 2),
            g["verification_cost_share_pct"].as_f64().map_or("-".into(), |p| format!("{p:.1}%")),
        ]
    };
    let mut rows: Vec<Vec<String>> = v["verification"]["per_day"].as_array().into_iter().flatten().map(share_row).collect();
    rows.push(share_row(&v["verification"]["total"]));
    out.push_str(&table(&["DAY", "SESSIONS", "VERIF TOK", "IMPL TOK", "TOK SHARE", "VERIF $", "IMPL $", "$ SHARE"], &rows));
    out.push_str("\nQUOTA WINDOWS (burn over the last 6 h)\n");
    let rows: Vec<Vec<String>> = v["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            vec![
                format!("{} {}", w["account"].as_str().unwrap_or(""), w["window"].as_str().unwrap_or("")),
                f(w, "pct", 1),
                f(w, "pct_per_hour", 2),
                w["note"].as_str().unwrap_or("").to_string(),
            ]
        })
        .collect();
    out.push_str(&if rows.is_empty() { "no windows configured\n".to_string() } else { table(&["WINDOW", "USED %", "%/H", "PROJECTION"], &rows) });
    out.push_str("\nPREPAID BUDGETS (accounts.toml [[budget]])\n");
    let rows: Vec<Vec<String>> = v["budgets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| {
            vec![
                b["account"].as_str().unwrap_or("").to_string(),
                format!("${} of ${}", f(b, "spent_usd", 2), f(b, "budget_usd", 2)),
                format!("{}%", f(b, "pct", 1)),
                format!("${}/day", f(b, "per_day_usd", 2)),
                f(b, "days_left", 1),
                format!("{} ({} est., {} unpriced)", b["sessions"], b["estimated"], b["unpriced"]),
            ]
        })
        .collect();
    out.push_str(&if rows.is_empty() {
        "none configured\n".to_string()
    } else {
        table(&["ACCOUNT", "SPENT", "USED", "RATE", "DAYS LEFT", "SESSIONS"], &rows)
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn session(role: LaneRole, purpose: &str, tokens: u64, cost: f64, day: u32) -> SessionRecord {
        let at = DateTime::parse_from_rfc3339(&format!("2026-11-{day:02}T10:00:00Z")).unwrap().with_timezone(&Utc);
        SessionRecord {
            id: 0,
            unit: "U".into(),
            lane: "l".into(),
            role,
            purpose: purpose.into(),
            account: None,
            model: "m".into(),
            adapter: "fake".into(),
            started: at,
            finished: Some(at),
            state: "done".into(),
            rc: Some(0),
            run_dir: None,
            cost_usd: Some(cost),
            input_tokens: Some(tokens),
            output_tokens: Some(0),
            pid: None,
            detail: String::new(),
        }
    }

    #[test]
    fn sessions_are_classed_and_the_share_is_per_day_and_total() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
        let cfg = ConfigSet::load(&dir).unwrap();
        let ss = vec![
            session(LaneRole::Fix, "implementation", 3000, 3.0, 10),
            session(LaneRole::Review, "review", 1000, 1.0, 10),
            session(LaneRole::Fix, "feature-verify", 1000, 1.0, 11),
            session(LaneRole::Fix, "implementation", 1000, 1.0, 11),
            session(LaneRole::Fix, "patrol", 500, 0.5, 11),
        ];
        assert_eq!(session_class(&ss[1]), "verification");
        assert_eq!(session_class(&ss[2]), "verification");
        assert_eq!(session_class(&ss[4]), "other");
        let v = verification_share(&cfg, &ss);
        assert_eq!(v["total"]["verification_tokens"], 2000);
        assert_eq!(v["total"]["implementation_tokens"], 4000);
        assert_eq!(v["total"]["other_tokens"], 500);
        assert_eq!(v["total"]["verification_token_share_pct"], 33.3);
        let days = v["per_day"].as_array().unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0]["key"], "2026-11-10");
        assert_eq!(days[0]["verification_token_share_pct"], 25.0);
        assert_eq!(days[1]["verification_token_share_pct"], 50.0);
        assert!(verification_share(&cfg, &[])["total"]["verification_token_share_pct"].is_null());
    }
}
