//! `panel::panel`: the compact panel read-out derived from a view model.

use kads_ui::panel::{panel, panel_error, Supervisor};
use serde_json::{json, Value};

fn vm() -> Value {
    json!({
        "at": "13:02:11",
        "epoch": 1795006931.3,
        "headline": { "text": "Working", "level": "busy", "sub": "15 enabled lanes; 3586 open units; 2 running" },
        "attention": [],
        "health": [
            { "label": "Fix lanes", "value": "11 enabled, 1 running", "level": "ok" },
            { "label": "Merge train", "value": "every 3h, last 25m ago: started", "level": "ok" },
            { "label": "Hosted CI", "value": "every 5m, last 4m ago: watch: failed", "level": "warn" }
        ],
        "numbers": [
            { "label": "Ready", "value": 2435, "sub": "" },
            { "label": "Accepted 24 h", "value": 6, "sub": "" }
        ],
        "queue_line": "2390 queued; 2435 ready; 2 running",
        "quotas": [
            { "name": "work five_hour", "account": "work", "pct": 66.0, "note": "resets 14:40", "level": "ok", "stale": false },
            { "name": "work seven_day", "account": "work", "pct": 14.0, "note": "resets 11-25", "level": "ok", "stale": false },
            { "name": "old window", "account": "x", "pct": 99.0, "note": "", "level": "bad", "stale": true }
        ],
        "accounts": [
            { "name": "personal", "status": "account personal limit until 11-19", "lanes": "", "level": "bad" },
            { "name": "codex", "status": "account codex admitted", "lanes": "luna-qa", "level": "ok" }
        ],
        "kads": {
            "health": { "green": true, "line": "GREEN: dispatch ticking", "checks": [
                { "name": "supervisor", "level": "ok", "text": "ticked 2s ago" } ] },
            "awaiting_human": [],
            "agents": { "working": [
                { "phase": "running", "unit": "new-p14-391", "lane": "port-deepseek", "role": "fix", "model": "deepseek", "elapsed_s": 900 },
                { "phase": "reviewing", "unit": "Q050-279", "lane": "luna-qa", "role": "review", "model": "gpt-6-luna", "elapsed_s": 1509 }
            ] }
        }
    })
}

fn texts(p: &Value, level: &str) -> Vec<String> {
    p["attention"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["level"] == level)
        .map(|a| a["text"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn running_and_green_shows_the_numbers_on_one_line() {
    let p = panel(&vm(), Supervisor::Running);
    assert_eq!(
        p["headline"]["text"], "KADS · 2 working · 2435 ready · 6 acc/24h · train ok · use 66%",
        "the stale 99% window is not the peak"
    );
    // Hosted CI is warn: it needs the owner, so the level is warn and the badge counts it.
    assert_eq!(p["headline"]["level"], "warn");
    assert_eq!(
        texts(&p, "warn"),
        vec!["Hosted CI: every 5m, last 4m ago: watch: failed".to_string()]
    );
    let info = texts(&p, "info");
    assert!(
        info[0].starts_with("port-deepseek running on new-p14-391"),
        "{info:?}"
    );
    assert!(info
        .iter()
        .any(|t| t == "Merge train: every 3h, last 25m ago: started"));
    assert!(info
        .iter()
        .any(|t| t.starts_with("Usage work five_hour 66%")));
    // A blocked account is shown for information; it does not raise the level by itself.
    assert!(info
        .iter()
        .any(|t| t == "Account personal: account personal limit until 11-19"));
    assert!(!info.iter().any(|t| t.starts_with("Account codex")));
    assert_eq!(p["panel"]["supervisor"], "running");
    assert_eq!(p["panel"]["ready"], 2435);
    assert_eq!(p["panel"]["accepted_24h"], 6);
    assert_eq!(p["panel"]["working"].as_array().unwrap().len(), 2);
    assert_eq!(p["panel"]["train"]["level"], "ok");
    assert!(p["panel"]["tooltip"]
        .as_str()
        .unwrap()
        .starts_with("Needs you:\n• Hosted CI"));
    assert_eq!(p["epoch"], vm()["epoch"]);
}

#[test]
fn quiet_and_green_is_busy_then_ok() {
    let mut v = vm();
    v["health"][2]["level"] = json!("ok");
    let p = panel(&v, Supervisor::Running);
    assert_eq!(p["headline"]["level"], "busy");
    assert!(p["panel"]["tooltip"]
        .as_str()
        .unwrap()
        .starts_with("Nothing needs you."));
    v["kads"]["agents"]["working"] = json!([]);
    assert_eq!(panel(&v, Supervisor::Running)["headline"]["level"], "ok");
}

#[test]
fn stopped_or_stale_supervisor_says_so_and_is_bad() {
    let p = panel(&vm(), Supervisor::Stopped);
    assert_eq!(p["headline"]["text"], "KADS · stopped");
    assert_eq!(p["headline"]["level"], "bad");
    assert_eq!(
        texts(&p, "bad")[0],
        "Supervisor stopped (kads-zene.service)"
    );
    let p = panel(&vm(), Supervisor::Stale);
    assert_eq!(p["headline"]["text"], "KADS · stale");
    assert_eq!(p["panel"]["supervisor"], "stale");
}

#[test]
fn red_health_and_awaiting_units_need_the_owner() {
    let mut v = vm();
    v["kads"]["health"]["green"] = json!(false);
    v["kads"]["health"]["checks"][0] =
        json!({ "name": "supervisor", "level": "bad", "text": "no tick for 20m" });
    v["kads"]["awaiting_human"] =
        json!([{ "unit": "Q050-9", "title": "pick a fix", "step": "ask", "since": "" }]);
    let p = panel(&v, Supervisor::Running);
    assert!(p["headline"]["text"]
        .as_str()
        .unwrap()
        .starts_with("KADS · RED · 2 working"));
    assert_eq!(p["headline"]["level"], "bad");
    assert!(texts(&p, "bad").contains(&"Health supervisor: no tick for 20m".to_string()));
    assert!(texts(&p, "warn").contains(&"Awaiting you: Q050-9 pick a fix".to_string()));
}

#[test]
fn an_empty_view_model_still_gives_a_line() {
    let p = panel(&json!({}), Supervisor::Running);
    assert_eq!(p["headline"]["text"], "KADS · RED · 0 working · train off");
    assert_eq!(p["headline"]["level"], "bad");
    let e = panel_error("store locked", 1.0, "12:00:00");
    assert_eq!(e["headline"]["text"], "KADS · no status");
    assert_eq!(e["headline"]["level"], "bad");
}

#[test]
fn draining_health_is_amber_not_red() {
    let mut v = vm();
    v["health"][2]["level"] = json!("ok");
    v["kads"]["health"] = json!({
        "green": false, "state": "draining",
        "line": "DRAINING: restart or stop in progress, 2 sessions left (since 13:45)",
        "checks": [ { "name": "draining", "level": "warn",
                      "text": "draining since 13:45 (signal: restart or stop requested): 2 session(s) left, starting nothing new" } ]
    });
    let p = panel(&v, Supervisor::Running);
    assert!(p["headline"]["text"].as_str().unwrap().starts_with("KADS · DRAINING · 2 working"), "{p}");
    assert_eq!(p["headline"]["level"], "warn", "draining needs a look, it is not a fault");
    assert!(texts(&p, "warn")[0].starts_with("Health draining: draining since 13:45"), "{p}");
    // A bad check beside the drain is red as ever.
    v["kads"]["health"]["state"] = json!("red");
    v["kads"]["health"]["checks"].as_array_mut().unwrap().push(json!({ "name": "config", "level": "bad", "text": "config rejected" }));
    assert_eq!(panel(&v, Supervisor::Running)["headline"]["level"], "bad");
}
