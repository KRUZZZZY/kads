//! Plain-text status: the four tabs of the old app as sections, in their order (Overview, Work,
//! Resources, Activity). Reads a view model from `viewmodel::build`; prints nothing itself.

use std::fmt::Write as _;

use serde_json::Value;

/// Width of a quota bar in cells: one cell per ten percent.
const BAR_CELLS: usize = 10;

/// Render the view model as text. Missing or empty fields print as absent, never as an error.
pub fn render_text(vm: &Value) -> String {
    let mut out = String::new();
    let head = vm.get("headline").unwrap_or(&Value::Null);
    let _ = writeln!(out, "kads status  {} {}", s(vm, "day"), s(vm, "at"));
    // The health verdict first (stream/observe): green only when dispatch ticks, jobs are on time
    // and nothing is stuck. Each red or amber check follows with its fix.
    if let Some(h) = vm.get("kads").and_then(|k| k.get("health")).filter(|h| h.is_object()) {
        let _ = writeln!(out, "health: {}", s(h, "line"));
        for c in h.get("checks").and_then(Value::as_array).into_iter().flatten() {
            if s(c, "level") == "ok" {
                continue;
            }
            let _ = writeln!(out, "  [{}] {}", s(c, "level"), s(c, "text"));
            if !s(c, "fix").is_empty() {
                let _ = writeln!(out, "        fix: {}", s(c, "fix"));
            }
        }
    }
    let _ = writeln!(out, "{}: {}  [{}]", s(head, "text"), s(head, "sub"), s(head, "level"));
    let health: Vec<String> = arr(vm, "health")
        .iter()
        .map(|c| format!("{} {} [{}]", s(c, "label"), dash(s(c, "value")), s(c, "level")))
        .collect();
    if !health.is_empty() {
        let _ = writeln!(out, "pipeline: {}", health.join("; "));
    }

    overview(&mut out, vm);
    work(&mut out, vm);
    resources(&mut out, vm);
    activity(&mut out, vm);
    heartbeat(&mut out, vm);
    out
}

/// The heartbeat block (D-45): the age of each beat, with STALE over its limit. A beat with no age
/// reads as never happened. Shown only when the view model carries the `kads.heartbeat` object.
fn heartbeat(out: &mut String, vm: &Value) {
    let Some(beats) = vm.get("kads").and_then(|k| k.get("heartbeat")).and_then(Value::as_object) else {
        return;
    };
    section(out, "heartbeat");
    for (name, beat) in beats {
        // A beat that never happened has no age; it is never stale (heartbeat.rs), and the label says so.
        let age = match beat.get("age_s").and_then(Value::as_i64) {
            Some(secs) => format!("{} ago", kads_core::timeutil::fmt_duration(chrono::Duration::seconds(secs))),
            None => "never (nothing recorded yet; not stale)".to_string(),
        };
        let stale = if beat.get("stale").and_then(Value::as_bool) == Some(true) { "  STALE" } else { "" };
        let _ = writeln!(out, "  {name:<8} {age}{stale}");
    }
}

fn overview(out: &mut String, vm: &Value) {
    section(out, "Overview");
    let attention = arr(vm, "attention");
    if attention.is_empty() {
        let _ = writeln!(out, "  Nothing needs you right now.");
    } else {
        let _ = writeln!(out, "  Needs attention:");
        for a in attention {
            let _ = writeln!(out, "    [{}] {}", s(a, "level"), s(a, "text"));
        }
    }
    for tile in arr(vm, "numbers") {
        let _ = writeln!(out, "  {}: {} ({})", s(tile, "label"), n(tile, "value"), s(tile, "sub"));
    }
    let progress = vm.get("progress").unwrap_or(&Value::Null);
    for (key, label) in [("bugs", "Bugs"), ("features", "Features")] {
        let p = progress.get(key).unwrap_or(&Value::Null);
        if p.is_null() {
            continue;
        }
        let _ = writeln!(
            out,
            "  {label}: {} {}, {} left ({}%)",
            n(p, "done"),
            s(p, "done_word"),
            n(p, "left"),
            f(p, "pct")
        );
    }
    let totals = vm.get("totals").unwrap_or(&Value::Null);
    let _ = writeln!(
        out,
        "  All time: {} fix verdicts, {} features",
        n(totals, "fix_verdicts"),
        n(totals, "features")
    );
}

fn work(out: &mut String, vm: &Value) {
    section(out, "Work");
    let lanes = arr(vm, "lanes");
    let _ = writeln!(out, "lanes ({}):", lanes.len());
    for l in lanes {
        let engine = match (s(l, "pairing"), s(l, "model")) {
            ("", m) => format!("{m} {}", s(l, "effort")),
            (p, _) => format!("pair {p}"),
        };
        let _ = writeln!(
            out,
            "  {:<16} [{}] {:<34} {:<24} {}",
            s(l, "name"),
            s(l, "level"),
            s(l, "state"),
            engine.trim(),
            dash(s(l, "account"))
        );
    }
    let sessions = arr(vm, "sessions");
    let _ = writeln!(out, "running sessions ({}):", sessions.len());
    // The agents view (stream/observe): phase, model, harness, account, elapsed, tokens and cost
    // per agent, then the last finished. It replaces the bare session list when present.
    if let Some(agents) = vm.get("kads").and_then(|k| k.get("agents")).filter(|a| a.is_object()) {
        out.push_str(&crate::agents::render_agents(agents));
    } else {
        if sessions.is_empty() {
            let _ = writeln!(out, "  (none)");
        }
        for se in sessions {
            let _ = writeln!(
                out,
                "  {} {} {} {} {} min",
                s(se, "lane"),
                s(se, "item"),
                s(se, "detail"),
                dash(s(se, "account")),
                n(se, "min")
            );
        }
    }
    let accounts = arr(vm, "accounts");
    if !accounts.is_empty() {
        let _ = writeln!(out, "accounts:");
        for a in accounts {
            let _ = writeln!(out, "  {} [{}] {}; lanes: {}", s(a, "name"), s(a, "level"), s(a, "status"), s(a, "lanes"));
        }
    }
    let schedule = arr(vm, "schedule");
    for row in schedule {
        let _ = writeln!(out, "  {}: {} [{}]", s(row, "model"), s(row, "text"), s(row, "level"));
    }
    let _ = writeln!(out, "queue: {}", s(vm, "queue_line"));
    let ladder: Vec<String> = arr(vm, "ladder")
        .iter()
        .map(|t| format!("{} {}", s(t, "label"), n(t, "value")))
        .collect();
    if !ladder.is_empty() {
        let _ = writeln!(out, "tiers: {}", ladder.join(", "));
    }
    let tiers = s(vm, "tiers");
    if !tiers.is_empty() {
        let _ = writeln!(out, "{tiers}");
    }
}

fn resources(out: &mut String, vm: &Value) {
    section(out, "Resources");
    let quotas = arr(vm, "quotas");
    let _ = writeln!(out, "plan quotas:");
    if quotas.is_empty() {
        let _ = writeln!(out, "  (none configured)");
    }
    for q in quotas {
        let note = s(q, "note");
        match q.get("pct").and_then(Value::as_f64) {
            Some(pct) => {
                let _ = writeln!(
                    out,
                    "  {:<22} {} {:>5.1}%  {}  {}",
                    s(q, "name"),
                    bar(pct),
                    pct,
                    s(q, "level"),
                    note
                );
            }
            None => {
                let _ = writeln!(out, "  {:<22} {:<12} {}", s(q, "name"), "(no data)", note);
            }
        }
    }
    let machine = arr(vm, "machine");
    if !machine.is_empty() {
        let _ = writeln!(out, "this machine:");
        for m in machine {
            let _ = writeln!(out, "  {}: {} [{}]", s(m, "name"), s(m, "note"), s(m, "level"));
        }
    }
    if let Some(m) = vm.get("kads").and_then(|k| k.get("machine")).filter(|m| m.is_object()) {
        out.push_str(&crate::machine::render_machine(m));
    }
    let top = s(vm, "top");
    if !top.is_empty() {
        let _ = writeln!(out, "busiest other programs (cores): {top}");
    }
}

fn activity(out: &mut String, vm: &Value) {
    section(out, "Activity");
    let _ = writeln!(out, "last 24 hours:");
    for kv in arr(vm, "v24") {
        let _ = writeln!(out, "  {}: {}", s(kv, "label"), n(kv, "value"));
    }
    let events = arr(vm, "events");
    let hidden = events.iter().filter(|e| e.get("noise").and_then(Value::as_bool) == Some(true)).count();
    let _ = writeln!(out, "recent events ({} shown, {hidden} housekeeping hidden):", events.len() - hidden);
    for e in events.iter().filter(|e| e.get("noise").and_then(Value::as_bool) != Some(true)) {
        let _ = writeln!(out, "  {} {:<14} {}", s(e, "t"), s(e, "kind"), s(e, "msg"));
    }
    let notes: Vec<&Value> = arr(vm, "pipeline_notes").iter().chain(arr(vm, "notes").iter()).collect();
    if !notes.is_empty() {
        let _ = writeln!(out, "notes:");
        for note in notes {
            let _ = writeln!(out, "  {}", note.as_str().unwrap_or(""));
        }
    }
}

fn section(out: &mut String, title: &str) {
    let _ = writeln!(out, "\n== {title} ==");
}

/// `[######----]` for a percentage, one cell per ten percent, clamped to the bar.
pub fn bar(pct: f64) -> String {
    let filled = ((pct / 10.0).round().clamp(0.0, BAR_CELLS as f64)) as usize;
    format!("[{}{}]", "#".repeat(filled), "-".repeat(BAR_CELLS - filled))
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn n(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::Number(x)) => x.to_string(),
        Some(Value::String(x)) => x.clone(),
        _ => "0".to_string(),
    }
}

fn f(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_f64).map_or("0.0".to_string(), |x| format!("{x:.1}"))
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn dash(text: &str) -> &str {
    if text.is_empty() {
        "-"
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::bar;

    #[test]
    fn bar_has_ten_cells_and_rounds_to_tens() {
        assert_eq!(bar(62.0), "[######----]");
        assert_eq!(bar(0.0), "[----------]");
        assert_eq!(bar(100.0), "[##########]");
        assert_eq!(bar(250.0), "[##########]");
    }
}
