//! The agents view (stream/observe): every agent working right now, with its phase, and the last
//! few that finished. One builder feeds `kads agents`, `kads status --json`, the view model (so the
//! text status, the TUI and the GUI) and anything else that reads the view model.
//!
//! Working agents come from two places: running session rows in the store, and the supervisor's
//! published in-flight set (dispatched sessions with no row yet). Phases:
//!
//! * `dispatched`: the supervisor started the thread; the unit is not claimed yet;
//! * `preparing`: the unit is claimed; its tree is being prepared (a build that can take minutes);
//! * `running`: a work session (fix, diagnostic, duet, generic step) is running;
//! * `reviewing`: a review session is running.
//!
//! Tokens and cost so far are read from the session's run folder while it runs (the OpenCode event
//! stream, or a duet's `calls.jsonl`), and from the session row once it has finished. Reads only.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::LaneRole;
use kads_core::records::SessionRecord;
use kads_store::{pid_exists, Store};
use serde_json::{json, Value};

/// Finished sessions listed by default.
pub const RECENT_FINISHED: usize = 8;
/// Bytes of a session log read for the tokens-so-far figure (the tail; older steps are summed
/// only within this window, so the figure is a floor for very long logs).
const LOG_TAIL_BYTES: u64 = 16 * 1024 * 1024;

/// Usage read from a run folder or a session row.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cost_usd: f64,
    /// Whether anything was found (false: show "-").
    pub known: bool,
}

/// One working agent.
#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub phase: String,
    pub unit: String,
    pub lane: String,
    pub role: String,
    pub model: String,
    pub harness: String,
    pub account: String,
    pub started: DateTime<Utc>,
    pub session_id: Option<i64>,
    pub run_dir: Option<String>,
    pub usage: Usage,
}

/// The phase of a running session row: `reviewing` for a review, else `running`.
pub fn row_phase(s: &SessionRecord) -> &'static str {
    if s.role == LaneRole::Review || s.purpose == "review" {
        "reviewing"
    } else {
        "running"
    }
}

/// The working agents at `now`, oldest first.
pub fn working(cfg: &ConfigSet, store: &Store) -> kads_store::Result<Vec<Agent>> {
    let mut out: Vec<Agent> = Vec::new();
    for s in store.running_sessions()? {
        out.push(Agent {
            phase: row_phase(&s).to_string(),
            unit: s.unit.clone(),
            lane: s.lane.clone(),
            role: s.role.as_str().to_string(),
            model: s.model.clone(),
            harness: if s.adapter.is_empty() { harness_for(cfg, &s.model) } else { s.adapter.clone() },
            account: s.account.clone().unwrap_or_default(),
            started: s.started,
            session_id: Some(s.id),
            run_dir: s.run_dir.clone(),
            usage: s.run_dir.as_deref().map(|d| usage_so_far(Path::new(d))).unwrap_or_default(),
        });
    }
    for e in store.live_in_flight(&pid_exists)? {
        let r = e.record;
        // The published phase is as of the supervisor's last cycle; the unit says whether the
        // thread has claimed it since (then the tree is being prepared).
        let claimed = store.get_unit(&r.unit)?.is_some_and(|u| {
            let busy = u.status.is_running() || u.state == Some(kads_core::model::StepState::Running);
            busy && u.updated_at.timestamp_millis() >= r.started.timestamp_millis()
        });
        let phase = if claimed { "preparing".to_string() } else { e.phase };
        out.push(Agent {
            phase,
            unit: r.unit,
            lane: r.lane,
            role: r.role.as_str().to_string(),
            harness: if e.harness.is_empty() { harness_for(cfg, &r.model) } else { e.harness },
            model: r.model,
            account: r.account.unwrap_or_default(),
            started: r.started,
            session_id: None,
            run_dir: None,
            usage: Usage::default(),
        });
    }
    out.sort_by_key(|a| a.started);
    Ok(out)
}

/// The adapter behind a model id, or for `pairing:<name>` the adapters of its two sides.
pub fn harness_for(cfg: &ConfigSet, label: &str) -> String {
    match label.strip_prefix("pairing:") {
        Some(name) => {
            let Some(p) = cfg.pairing(name) else { return String::new() };
            let mut names: Vec<String> = Vec::new();
            for side in [&p.lead, &p.worker] {
                let Some(profile) = cfg.pairings.profile.get(side) else { continue };
                if let Some(a) = cfg.model_provider(&profile.model).map(|pr| pr.adapter.clone()) {
                    if !names.contains(&a) {
                        names.push(a);
                    }
                }
            }
            names.join("+")
        }
        None => cfg.model_provider(label).map(|p| p.adapter.clone()).unwrap_or_default(),
    }
}

/// Tokens and cost a running session has used so far, from its run folder: a duet's
/// `duet/calls.jsonl` (one line per finished call, with `usage`), plus the OpenCode event stream in
/// `session.log` and in each duet call's `session.log` (`step_finish` parts carry `tokens` and
/// `cost`). Unknown formats give `known = false`. Reads only, and at most the log's tail.
pub fn usage_so_far(run_dir: &Path) -> Usage {
    let mut u = Usage::default();
    let calls = run_dir.join("duet").join("calls.jsonl");
    let mut finished_calls: Vec<String> = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&calls) {
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            if let Some(dir) = v.get("dir").and_then(Value::as_str) {
                finished_calls.push(dir.to_string());
            }
            let usage = v.get("usage").unwrap_or(&Value::Null);
            u.input += usage.get("input").and_then(Value::as_u64).unwrap_or(0);
            u.output += usage.get("output").and_then(Value::as_u64).unwrap_or(0);
            u.cost_usd += usage.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
            u.known = true;
        }
        // The call in progress: the newest call folder not yet in calls.jsonl.
        if let Ok(rd) = std::fs::read_dir(run_dir.join("duet")) {
            let mut dirs: Vec<_> = rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.path()).collect();
            dirs.sort();
            if let Some(last) = dirs.last() {
                if !finished_calls.iter().any(|d| Path::new(d) == last.as_path()) {
                    add_log(&mut u, &last.join("session.log"));
                }
            }
        }
        return u;
    }
    add_log(&mut u, &run_dir.join("session.log"));
    u
}

/// Sum the OpenCode `step_finish` token and cost fields in a log's tail into `u`.
fn add_log(u: &mut Usage, path: &Path) {
    let Ok(mut f) = File::open(path) else { return };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > LOG_TAIL_BYTES && f.seek(SeekFrom::Start(len - LOG_TAIL_BYTES)).is_err() {
        return;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return;
    }
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines() {
        if !line.contains("\"step_finish\"") && !line.contains("\"step-finish\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let part = v.get("part").unwrap_or(&Value::Null);
        let Some(tokens) = part.get("tokens") else { continue };
        u.input += tokens.get("input").and_then(Value::as_u64).unwrap_or(0);
        u.output += tokens.get("output").and_then(Value::as_u64).unwrap_or(0)
            + tokens.get("reasoning").and_then(Value::as_u64).unwrap_or(0);
        u.cost_usd += part.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
        u.known = true;
    }
}

fn usage_json(u: &Usage) -> Value {
    if !u.known {
        return json!({ "input_tokens": Value::Null, "output_tokens": Value::Null, "cost_usd": Value::Null });
    }
    json!({ "input_tokens": u.input, "output_tokens": u.output, "cost_usd": (u.cost_usd * 10000.0).round() / 10000.0 })
}

/// One working agent as JSON (the `kads.agents.working` rows and `kads agents --json`).
pub fn agent_json(a: &Agent, now: DateTime<Utc>) -> Value {
    let mut v = json!({
        "phase": a.phase,
        "unit": a.unit,
        "lane": a.lane,
        "role": a.role,
        "model": a.model,
        "harness": a.harness,
        "account": a.account,
        "started": a.started.to_rfc3339_opts(SecondsFormat::Secs, true),
        "elapsed_s": (now - a.started).num_seconds().max(0),
        "session_id": a.session_id,
        "run_dir": a.run_dir,
    });
    if let (Value::Object(m), Value::Object(u)) = (&mut v, usage_json(&a.usage)) {
        m.extend(u);
    }
    v
}

/// One finished session as JSON: who, what, how it ended, how long, tokens and cost.
pub fn finished_json(s: &SessionRecord) -> Value {
    json!({
        "session_id": s.id,
        "unit": s.unit,
        "lane": s.lane,
        "role": s.role.as_str(),
        "purpose": s.purpose,
        "model": s.model,
        "harness": s.adapter,
        "account": s.account.clone().unwrap_or_default(),
        "outcome": s.state,
        "rc": s.rc,
        "started": s.started.to_rfc3339_opts(SecondsFormat::Secs, true),
        "finished": s.finished.map(|f| f.to_rfc3339_opts(SecondsFormat::Secs, true)),
        "duration_s": s.finished.map(|f| (f - s.started).num_seconds()),
        "input_tokens": s.input_tokens,
        "output_tokens": s.output_tokens,
        "cost_usd": s.cost_usd,
        "detail": s.detail.chars().take(200).collect::<String>(),
    })
}

/// `{working: [...], recent: [...], counts: {phase: n}}`, the agents section of every surface.
pub fn agents_json(cfg: &ConfigSet, store: &Store, now: DateTime<Utc>, recent: usize) -> kads_store::Result<Value> {
    let working = working(cfg, store)?;
    let mut counts = serde_json::Map::new();
    for phase in kads_store::PHASES {
        counts.insert(phase.to_string(), json!(working.iter().filter(|a| a.phase == *phase).count()));
    }
    let finished = store.recent_finished_sessions(recent)?;
    Ok(json!({
        "working": working.iter().map(|a| {
            let mut v = agent_json(a, now);
            // The lane's difficulty band (D-95); only written when the instance has bands.
            if let (Some(band), Value::Object(m)) = (cfg.lane(&a.lane).and_then(|l| l.band.clone()), &mut v) {
                m.insert("band".into(), json!(band));
            }
            v
        }).collect::<Vec<_>>(),
        "recent": finished.iter().map(finished_json).collect::<Vec<_>>(),
        "counts": Value::Object(counts),
    }))
}

/// Seconds as `1h04m`, `12m`, `40s`.
pub fn short_duration(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// A token count as `12.3k` / `1.2M`.
pub fn short_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// The agents section as text (the `kads agents` output and the status section).
pub fn render_agents(v: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let rows = v.get("working").and_then(Value::as_array).cloned().unwrap_or_default();
    let counts = v.get("counts").and_then(Value::as_object);
    let summary: Vec<String> = kads_store::PHASES
        .iter()
        .map(|p| format!("{} {p}", counts.and_then(|c| c.get(*p)).and_then(Value::as_u64).unwrap_or(0)))
        .collect();
    let _ = writeln!(out, "agents working: {} ({})", rows.len(), summary.join(", "));
    if rows.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        let _ = writeln!(
            out,
            "  {:<10} {:<24} {:<22} {:<32} {:<22} {:<12} {:>7} {:>8} {:>8} {:>7}",
            "PHASE", "UNIT", "LANE", "MODEL", "HARNESS", "ACCOUNT", "ELAPSED", "IN", "OUT", "COST"
        );
    }
    for a in &rows {
        let tok = |k: &str| a.get(k).and_then(Value::as_u64).map_or_else(|| "-".to_string(), short_tokens);
        let cost = a.get("cost_usd").and_then(Value::as_f64).map_or_else(|| "-".to_string(), |c| format!("${c:.2}"));
        let _ = writeln!(
            out,
            "  {:<10} {:<24} {:<22} {:<32} {:<22} {:<12} {:>7} {:>8} {:>8} {:>7}",
            s(a, "phase"),
            s(a, "unit"),
            match a.get("band").and_then(Value::as_str) {
                Some(b) => format!("{} [{b}]", s(a, "lane")),
                None => s(a, "lane").to_string(),
            },
            s(a, "model"),
            dash(s(a, "harness")),
            dash(s(a, "account")),
            short_duration(a.get("elapsed_s").and_then(Value::as_i64).unwrap_or(0)),
            tok("input_tokens"),
            tok("output_tokens"),
            cost
        );
    }
    let recent = v.get("recent").and_then(Value::as_array).cloned().unwrap_or_default();
    if !recent.is_empty() {
        let _ = writeln!(out, "last finished:");
        for r in &recent {
            let dur = r.get("duration_s").and_then(Value::as_i64).map_or_else(|| "-".to_string(), short_duration);
            let toks = match (r.get("input_tokens").and_then(Value::as_u64), r.get("output_tokens").and_then(Value::as_u64)) {
                (Some(i), Some(o)) => format!("{}/{}", short_tokens(i), short_tokens(o)),
                _ => "-".to_string(),
            };
            let _ = writeln!(
                out,
                "  {:<12} {:<24} {:<22} {:<14} {:<7} {:>7} tok {:<13} ended {}",
                dash(s(r, "outcome")),
                s(r, "unit"),
                s(r, "lane"),
                s(r, "purpose"),
                s(r, "role"),
                dur,
                toks,
                s(r, "finished").get(11..16).unwrap_or("")
            );
        }
    }
    out
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn dash(x: &str) -> &str {
    if x.is_empty() {
        "-"
    } else {
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_steps_and_duet_calls_are_summed() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("session.log");
        std::fs::write(
            &log,
            "{\"type\":\"step_start\"}\n\
             {\"type\":\"step_finish\",\"part\":{\"cost\":0.01,\"tokens\":{\"input\":100,\"output\":20,\"reasoning\":5}}}\n\
             not json\n\
             {\"type\":\"step_finish\",\"part\":{\"cost\":0.02,\"tokens\":{\"input\":50,\"output\":10}}}\n",
        )
        .unwrap();
        let u = usage_so_far(dir.path());
        assert!(u.known);
        assert_eq!((u.input, u.output), (150, 35));
        assert!((u.cost_usd - 0.03).abs() < 1e-9);

        // A duet folder: finished calls from calls.jsonl, plus the call in progress.
        let duet = tempfile::tempdir().unwrap();
        let d = duet.path().join("duet");
        std::fs::create_dir_all(d.join("01-lead-plan")).unwrap();
        std::fs::create_dir_all(d.join("02-worker")).unwrap();
        std::fs::write(
            d.join("calls.jsonl"),
            format!(
                "{{\"n\":1,\"usage\":{{\"input\":1000,\"output\":200,\"cost_usd\":0.5}},\"dir\":\"{}\"}}\n",
                d.join("01-lead-plan").display()
            ),
        )
        .unwrap();
        std::fs::write(
            d.join("02-worker").join("session.log"),
            "{\"type\":\"step_finish\",\"part\":{\"cost\":0,\"tokens\":{\"input\":7,\"output\":3}}}\n",
        )
        .unwrap();
        let u = usage_so_far(duet.path());
        assert_eq!((u.input, u.output), (1007, 203));

        // Nothing readable: unknown.
        let empty = tempfile::tempdir().unwrap();
        assert!(!usage_so_far(empty.path()).known);
    }

    #[test]
    fn short_forms() {
        assert_eq!(short_duration(3840), "1h04m");
        assert_eq!(short_duration(125), "2m");
        assert_eq!(short_tokens(1_234_567), "1.2M");
        assert_eq!(short_tokens(12_345), "12.3k");
    }
}
