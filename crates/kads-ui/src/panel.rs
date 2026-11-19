//! `kads status --panel`: a compact read-out for a desktop panel widget, derived from the status
//! view model. One JSON object on one line, in the shape the Plasma widget reads (`epoch`, `at`,
//! `headline {text, level, sub}`, `attention [{level, text}]`), plus a `panel` object with the
//! numbers as data and a ready-made multi-line `tooltip`.
//!
//! Levels: `bad` (supervisor stopped, health red, or a bad attention item), `warn` (something
//! needs the owner), `busy` (agents working), `ok` (idle and green). `attention` lists what needs
//! the owner first (level warn or bad, counted by the widget's "N to check" badge), then info lines
//! (working agents, queue, train, usage) that only fill the tooltip.

use serde_json::{json, Value};

/// Whether a supervisor (`kads run`) is running on the home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supervisor {
    Running,
    /// No pid file: the supervisor is not running.
    Stopped,
    /// A pid file names a process that is not a running `kads run`.
    Stale,
}

impl Supervisor {
    pub fn as_str(self) -> &'static str {
        match self {
            Supervisor::Running => "running",
            Supervisor::Stopped => "stopped",
            Supervisor::Stale => "stale",
        }
    }
}

const MAX_AGENT_LINES: usize = 12;

fn s<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or("")
}

fn arr<'a>(v: &'a Value, ptr: &str) -> &'a [Value] {
    v.pointer(ptr)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn number(vm: &Value, label: &str) -> Option<i64> {
    arr(vm, "/numbers")
        .iter()
        .find(|n| n.get("label").and_then(Value::as_str) == Some(label))
        .and_then(|n| n.get("value"))
        .and_then(Value::as_i64)
}

fn health_row<'a>(vm: &'a Value, label: &str) -> Option<&'a Value> {
    arr(vm, "/health")
        .iter()
        .find(|r| r.get("label").and_then(Value::as_str) == Some(label))
}

/// The panel read-out of a view model `vm` (from `viewmodel::build`).
pub fn panel(vm: &Value, supervisor: Supervisor) -> Value {
    let green = vm
        .pointer("/kads/health/green")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // A supervisor draining for a restart or stop: not green, not red (its check is amber).
    let draining = s(vm, "/kads/health/state") == "draining";
    let health_line = s(vm, "/kads/health/line").to_string();
    let working = arr(vm, "/kads/agents/working");
    let ready = number(vm, "Ready");
    let accepted = number(vm, "Accepted 24 h");

    // The merge train: its schedule row and the hosted CI row of the health section.
    let train = health_row(vm, "Merge train");
    let train_text = train.map_or("", |r| s(r, "/value")).to_string();
    let train_level = train.map_or("off", |r| s(r, "/level")).to_string();
    let ci = health_row(vm, "Hosted CI");

    // Usage: every quota window; the line shows the highest fresh one.
    let quotas = arr(vm, "/quotas");
    let usage: Vec<Value> = quotas
        .iter()
        .map(|q| {
            json!({
                "name": s(q, "/name"),
                "account": s(q, "/account"),
                "pct": q.get("pct").cloned().unwrap_or(Value::Null),
                "note": s(q, "/note"),
                "level": s(q, "/level"),
                "stale": q.get("stale").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect();
    let peak = quotas
        .iter()
        .filter(|q| !q.get("stale").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|q| Some((q.get("pct")?.as_f64()?, s(q, "/name"))))
        .max_by(|a, b| a.0.total_cmp(&b.0));

    // What needs the owner: units awaiting a person, failed health checks, the view model's own
    // warn/bad attention items, and warn/bad health rows (train, CI, jobs).
    let mut needs: Vec<Value> = Vec::new();
    match supervisor {
        Supervisor::Running => {}
        Supervisor::Stopped => needs.push(json!({ "level": "bad", "text": "Supervisor stopped (kads-zene.service)" })),
        Supervisor::Stale => needs.push(json!({ "level": "bad", "text": "Supervisor pid file is stale: kads run is not running" })),
    }
    for c in arr(vm, "/kads/health/checks") {
        let level = s(c, "/level");
        if level == "warn" || level == "bad" {
            needs.push(json!({ "level": level, "text": format!("Health {}: {}", s(c, "/name"), s(c, "/text")) }));
        }
    }
    for a in arr(vm, "/kads/awaiting_human") {
        needs.push(json!({ "level": "warn", "text": format!("Awaiting you: {} {}", s(a, "/unit"), s(a, "/title")) }));
    }
    for a in arr(vm, "/attention") {
        let level = s(a, "/level");
        if level == "warn" || level == "bad" {
            needs.push(json!({ "level": level, "text": s(a, "/text") }));
        }
    }
    for r in arr(vm, "/health") {
        let level = s(r, "/level");
        if level == "warn" || level == "bad" {
            needs.push(json!({ "level": level, "text": format!("{}: {}", s(r, "/label"), s(r, "/value")) }));
        }
    }

    let level =
        if supervisor != Supervisor::Running || !(green || draining) || needs.iter().any(|n| n["level"] == "bad")
        {
            "bad"
        } else if !needs.is_empty() {
            "warn"
        } else if !working.is_empty() {
            "busy"
        } else {
            "ok"
        };

    let text = if supervisor != Supervisor::Running {
        format!("KADS · {}", supervisor.as_str())
    } else {
        let mut parts = vec![if green {
            "KADS".to_string()
        } else if draining {
            "KADS · DRAINING".to_string()
        } else {
            "KADS · RED".to_string()
        }];
        parts.push(format!("{} working", working.len()));
        if let Some(n) = ready {
            parts.push(format!("{n} ready"));
        }
        if let Some(n) = accepted {
            parts.push(format!("{n} acc/24h"));
        }
        parts.push(format!(
            "train {}",
            if train_level.is_empty() {
                "off"
            } else {
                train_level.as_str()
            }
        ));
        if let Some((pct, _)) = peak {
            parts.push(format!("use {pct:.0}%"));
        }
        parts.join(" · ")
    };

    // Info lines: working agents, then queue, train and usage.
    let mut info: Vec<String> = Vec::new();
    for w in working.iter().take(MAX_AGENT_LINES) {
        let min = w.get("elapsed_s").and_then(Value::as_i64).unwrap_or(0) / 60;
        info.push(format!(
            "{} {} on {} ({}, {}, {min}m)",
            s(w, "/lane"),
            s(w, "/phase"),
            s(w, "/unit"),
            s(w, "/role"),
            s(w, "/model")
        ));
    }
    if working.len() > MAX_AGENT_LINES {
        info.push(format!(
            "… and {} more working",
            working.len() - MAX_AGENT_LINES
        ));
    }
    let queue_line = s(vm, "/queue_line");
    if !queue_line.is_empty() {
        info.push(format!("Queue: {queue_line}"));
    }
    if !train_text.is_empty() {
        info.push(format!("Merge train: {train_text}"));
    }
    if let Some(c) = ci {
        info.push(format!("Hosted CI: {}", s(c, "/value")));
    }
    for q in quotas {
        if let Some(pct) = q.get("pct").and_then(Value::as_f64) {
            let stale = if q.get("stale").and_then(Value::as_bool).unwrap_or(false) {
                ", stale"
            } else {
                ""
            };
            info.push(format!(
                "Usage {} {pct:.0}% ({}{stale})",
                s(q, "/name"),
                s(q, "/note")
            ));
        }
    }
    for a in arr(vm, "/accounts") {
        let level = s(a, "/level");
        if level == "warn" || level == "bad" {
            info.push(format!("Account {}: {}", s(a, "/name"), s(a, "/status")));
        }
    }
    if !health_line.is_empty() {
        info.push(health_line.clone());
    }

    let mut attention = needs.clone();
    attention.extend(info.iter().map(|t| json!({ "level": "info", "text": t })));

    let mut tooltip: Vec<String> = Vec::new();
    if needs.is_empty() {
        tooltip.push("Nothing needs you.".to_string());
    } else {
        tooltip.push("Needs you:".to_string());
        tooltip.extend(needs.iter().map(|n| format!("• {}", s(n, "/text"))));
    }
    tooltip.push(String::new());
    tooltip.extend(info.iter().cloned());

    let working_rows: Vec<Value> = working
        .iter()
        .map(|w| {
            json!({
                "unit": s(w, "/unit"),
                "lane": s(w, "/lane"),
                "phase": s(w, "/phase"),
                "role": s(w, "/role"),
                "model": s(w, "/model"),
                "elapsed_s": w.get("elapsed_s").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    json!({
        "epoch": vm.get("epoch").cloned().unwrap_or(Value::Null),
        "at": s(vm, "/at"),
        "headline": { "text": text, "level": level, "sub": s(vm, "/headline/sub") },
        "attention": attention,
        "panel": {
            "supervisor": supervisor.as_str(),
            "health": { "green": green, "line": health_line },
            "working": working_rows,
            "ready": ready,
            "accepted_24h": accepted,
            "train": { "text": train_text, "level": train_level },
            "usage": usage,
            "needs_owner": needs,
            "tooltip": tooltip.join("\n"),
        },
    })
}

/// The read-out when no view model can be built (a store or config error): one bad line.
pub fn panel_error(error: &str, epoch: f64, at: &str) -> Value {
    json!({
        "epoch": epoch,
        "at": at,
        "headline": { "text": "KADS · no status", "level": "bad", "sub": error },
        "attention": [ { "level": "bad", "text": error } ],
        "panel": { "supervisor": "unknown", "tooltip": error },
    })
}
