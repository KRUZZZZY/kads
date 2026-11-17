//! Free-only OpenCode routing, ported from PY `qwen/test_opencode_free.py`. Offline: fixture JSON
//! only, no CLI, no network.

use kads_adapters::adapter::{Adapter, StreamState};
use kads_adapters::opencode::OpencodeAdapter;
use kads_adapters::opencode_free::{eligible, parse_catalog, profile, text_from_events, ALLOWED, NONZERO_COST_REST_S};
use kads_adapters::types::{Caps, StopReason};
use serde_json::{json, Value};

fn model(name: &str) -> Value {
    json!({
        "id": name,
        "providerID": "opencode",
        "status": "active",
        "name": name,
        "cost": {"input": 0, "output": 0, "cache": {"read": 0, "write": 0}},
        "capabilities": {"toolcall": true}
    })
}

#[test]
fn test_paid_or_non_coding_models_are_refused() {
    assert!(eligible(&model("space-bunny-free"), ALLOWED));

    let mut paid = model("space-bunny-free");
    paid["cost"]["output"] = json!(0.01);
    assert!(!eligible(&paid, ALLOWED));

    assert!(!eligible(&model("gpt-6-luna"), ALLOWED));

    let mut cached = model("space-bunny-free");
    cached["cost"]["cache"]["write"] = json!(1);
    assert!(!eligible(&cached, ALLOWED));

    let mut unknown = model("space-bunny-free");
    unknown["cost"]["input"] = json!(false);
    assert!(!eligible(&unknown, ALLOWED));

    let mut no_tools = model("space-bunny-free");
    no_tools["capabilities"]["toolcall"] = json!(false);
    assert!(!eligible(&no_tools, ALLOWED));
}

#[test]
fn test_every_auxiliary_model_is_the_selected_free_model() {
    let temp = tempfile::TempDir::new().unwrap();
    let config = profile("space-bunny-free", Some(temp.path()), &["fff-proxy".to_string()]);
    let expected = "opencode/space-bunny-free";
    assert_eq!(config["model"], expected);
    assert_eq!(config["small_model"], expected);
    for role in ["build", "title", "summary", "compaction"] {
        assert_eq!(config["agent"][role]["model"], expected, "{role}");
    }
    assert_eq!(config["provider"]["opencode"]["whitelist"], json!(["space-bunny-free"]));
    assert_eq!(config["enabled_providers"], json!(["opencode"]));
    assert_eq!(config["permission"]["task"], "deny");
    assert_eq!(config["mcp"]["fff"]["cwd"], Value::String(temp.path().display().to_string()));
}

#[test]
fn test_catalog_filters_nonzero_cost() {
    let mut paid = model("mimo-v2.6-flash-free");
    paid["cost"]["input"] = json!(1);
    let text = format!(
        "opencode/space-bunny-free\n{}\nopencode/mimo-v2.6-flash-free\n{}\n",
        serde_json::to_string_pretty(&model("space-bunny-free")).unwrap(),
        serde_json::to_string_pretty(&paid).unwrap(),
    );
    let keys: Vec<String> = parse_catalog(&text, ALLOWED).keys().cloned().collect();
    assert_eq!(keys, vec!["space-bunny-free".to_string()]);
}

#[test]
fn test_provider_errors_are_not_part_of_final_answer() {
    let events = vec![
        json!({"type": "text", "part": {"text": "Done"}}),
        json!({"type": "error", "error": {"message": "rate limit"}}),
    ];
    assert_eq!(text_from_events(&events), "Done");
}

#[test]
fn test_catalog_skips_unverifiable_records_and_checks_identity() {
    let mut text = String::new();
    text += "opencode/paid-model\n{bad metadata}\n";
    text += "opencode/space-bunny-free\n{bad metadata}\n";
    text += &format!("opencode/mimo-v2.6-flash-free\n{}", model("mimo-v2.6-flash-free"));
    text += &format!("\nopencode/ling-3.1-flash-free\n{}", model("space-bunny-free"));
    let keys: Vec<String> = parse_catalog(&text, ALLOWED).keys().cloned().collect();
    assert_eq!(keys, vec!["mimo-v2.6-flash-free".to_string()]);
}

/// The PY test drains a session whose CLI already exited. In KADS the runner feeds every buffered
/// line to `on_line` after the child exits, so the cost stop is the adapter's per-step check. The
/// step here has no token record, as in the PY fixture, and must still count.
#[test]
fn test_nonzero_cost_pauses_even_when_cli_already_exited() {
    let adapter = OpencodeAdapter;
    let mut st = StreamState::default();
    let caps = Caps { cost_cap_usd: Some(0.0), ..Caps::default() };
    let line = json!({"type": "step_finish", "part": {"cost": 0.01}}).to_string();
    let stop = adapter.on_line(&line, &mut st, &caps);
    assert_eq!(stop, Some(StopReason::CostCap { usd: 0.01, cap: 0.0 }));
    assert_eq!(st.usage.cost_usd, 0.01);
    assert_eq!(NONZERO_COST_REST_S, 3600);
}
