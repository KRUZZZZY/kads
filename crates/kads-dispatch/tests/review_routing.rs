//! Review routing by fixer (D-169) and spot checks (D-170) in the dispatcher: a review lane with
//! `review_fixers` takes only the units whose fixer it names, the other review lanes leave those
//! units to it while it can start, and a unit awaiting its spot check is the `by` lane's alone.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kads_core::config::{from_sources, ConfigError, ConfigSet};
use kads_core::model::{LaneRole, UnitKind, UnitStatus};
use kads_core::records::{Rest, SessionRecord, Unit};
use kads_dispatch::engine::{evaluate, Plan};
use kads_dispatch::explain::render_unit;
use kads_dispatch::world::{Resources, World};
use kads_quota::QuotaView;
use serde_json::json;

/// The zene shape: every Claude model in family `anthropic` (providers.toml), DeepSeek, GLM and
/// OpenAI models by their own families.
const PROVIDERS: &str = r#"
[[provider]]
name = "fakep"
adapter = "fake"

[[provider]]
name = "anthropic"
adapter = "claude"

[[model]]
id = "claude-opus-5-5"
provider = "fakep"
family = "anthropic"

[[model]]
id = "claude-sonnet-5-5"
provider = "fakep"
family = "anthropic"

[[model]]
id = "claude-fable-5-2"
provider = "fakep"
family = "anthropic"

[[model]]
id = "claude-haiku-5-5"
provider = "fakep"
family = "anthropic"

[[model]]
id = "claude-haiku-cli"
provider = "anthropic"
family = "anthropic"

[[model]]
id = "deepseek-v4-1-flash-1017"
provider = "fakep"
family = "deepseek"

[[model]]
id = "opencode-go/deepseek-v4.1-flash"
provider = "fakep"

[[model]]
id = "opencode-go/glm-5.3"
provider = "fakep"

[[model]]
id = "gpt-6.2-sol"
provider = "fakep"
family = "openai"

[[model]]
id = "gpt-6-luna"
provider = "fakep"
family = "openai"
"#;

const PAIRINGS: &str = r#"
[profile.sonnet]
model = "claude-sonnet-5-5"

[profile.ds]
model = "opencode-go/deepseek-v4.1-flash"

[pairing.sonnet-deepseek]
lead = "sonnet"
worker = "ds"

[pairing.sonnet-sonnet]
lead = "sonnet"
worker = "sonnet"
"#;

const ACCOUNTS: &str = r#"
[[account]]
name = "work"
provider = "anthropic"
config_dir = "/tmp/kads-test-claude"
"#;

const POLICY: &str = "[global]\nmax_concurrent = 8\n";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap()
}

fn sources(lanes: &str) -> BTreeMap<String, String> {
    let mut s = BTreeMap::new();
    s.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    s.insert("providers.toml".to_string(), PROVIDERS.to_string());
    s.insert("pairings.toml".to_string(), PAIRINGS.to_string());
    s.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    s.insert("lanes.toml".to_string(), lanes.to_string());
    s.insert("policy.toml".to_string(), POLICY.to_string());
    s
}

fn config(lanes: &str) -> ConfigSet {
    from_sources(Path::new("."), &sources(lanes)).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn config_with(lanes: &str, file: &str, text: &str) -> ConfigSet {
    let mut s = sources(lanes);
    s.insert(file.to_string(), text.to_string());
    from_sources(Path::new("."), &s).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
}

fn errors(lanes: &str) -> Vec<ConfigError> {
    from_sources(Path::new("."), &sources(lanes)).expect_err("expected config errors")
}

/// A review lane, unlimited (`max_open = 0`, as the zene review lanes) unless `extra` sets it.
fn review_lane(name: &str, model: &str, extra: &str) -> String {
    let open = if extra.contains("max_open") { "" } else { "max_open = 0\n" };
    format!("[[lane]]\nname = \"{name}\"\nkind = \"any\"\nrole = \"review\"\nrunner = {{ model = \"{model}\" }}\n{open}{extra}\n")
}

/// sol-qa is the main reviewer (priority 10); vibe-qa (DeepSeek) is routed Opus/Sonnet/Fable work and
/// haiku-qa DeepSeek and GLM work. `vibe_extra` / `sol_extra` are added to those lanes.
fn live_shape(vibe_extra: &str, sol_extra: &str) -> String {
    [
        review_lane("sol-qa", "gpt-6.2-sol", &format!("priority = 10\n{sol_extra}")),
        review_lane(
            "vibe-qa",
            "deepseek-v4-1-flash-1017",
            &format!(
                "{}review_fixers = [\"claude-opus\", \"claude-sonnet\", \"claude-fable\"]\n{vibe_extra}",
                if vibe_extra.contains("priority") { "" } else { "priority = 5\n" }
            ),
        ),
        review_lane("haiku-qa", "claude-haiku-5-5", "max_open = 2\nreview_fixers = [\"deepseek\", \"glm\"]"),
    ]
    .concat()
}

fn world(units: Vec<Unit>) -> World {
    World {
        now: now(),
        units: units.into(),
        running: Vec::new(),
        quota: QuotaView::default(),
        rests: Vec::new(),
        signals: BTreeMap::new(),
        resources: Resources { ram_avail_gb: Some(64.0), disk_free_gb: Some(500.0), gaming: false, ..Default::default() },
        lane_runtime: BTreeMap::new(),
        build_trains: 0,
        mem_peaks: Vec::new(),
        recent_starts: Vec::new(),
    }
}

fn starts(plan: &Plan) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = plan.starts.iter().map(|s| (s.lane.clone(), s.unit.clone())).collect();
    v.sort();
    v
}

fn pair(lane: &str, unit: &str) -> (String, String) {
    (lane.to_string(), unit.to_string())
}

/// A unit in QA whose latest fix session ran `fixer` (the fix job's `fixer_model` and `fix_models`).
/// Older units wait longer and so come first.
fn in_qa(id: &str, fixer: &str, age_min: i64) -> Unit {
    let mut u = Unit::new(id, UnitKind::Bug, format!("title {id}"), now() - Duration::minutes(age_min));
    u.status = UnitStatus::InQa;
    u.data = json!({ "fixer_model": fixer, "fix_models": [fixer] });
    u
}

fn session_on(lane: &str, unit: &str) -> SessionRecord {
    SessionRecord {
        id: 1,
        unit: unit.to_string(),
        lane: lane.to_string(),
        role: LaneRole::Review,
        purpose: "review".to_string(),
        account: None,
        model: "m".to_string(),
        adapter: "fake".to_string(),
        started: now() - Duration::minutes(5),
        finished: None,
        state: "running".to_string(),
        rc: None,
        run_dir: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        pid: None,
        detail: String::new(),
    }
}

fn gate_reason(plan: &Plan, lane: &str) -> String {
    plan.results.iter().find(|r| r.lane == lane).map(|r| r.reason.clone()).unwrap_or_default()
}

#[test]
fn a_fixer_entry_names_a_family_or_an_id_prefix() {
    let cfg = config(&live_shape("", ""));
    let m = |entry: &str, model: &str| cfg.fixer_entry_matches(entry, model);
    assert!(m("claude-opus", "claude-opus-5-5"));
    assert!(!m("claude-opus", "claude-haiku-5-5"), "Opus work is not Haiku work");
    assert!(m("claude-haiku", "claude-haiku-5-5"));
    assert!(m("claude-fable", "claude-fable-5-2"));
    assert!(m("anthropic", "claude-haiku-5-5"), "the providers.toml family names every Claude model");
    assert!(m("claude", "claude-sonnet-5-5"), "an id prefix up to a dash");
    assert!(m("deepseek", "opencode-go/deepseek-v4.1-flash"), "the derived family, route dropped");
    assert!(m("deepseek", "deepseek-v4-1-flash-1017"));
    assert!(m("glm", "opencode-go/glm-5.3"));
    assert!(m("gpt", "gpt-6.2-sol") && m("openai", "gpt-6-luna"));
    assert!(!m("claude-op", "claude-opus-5-5"), "a prefix ends at a dash");
    assert!(!m("deepseek", "claude-opus-5-5") && !m("", "claude-opus-5-5"));
    assert!(m("Claude-Opus", "claude-opus-5-5"), "entries are not case sensitive");
}

#[test]
fn a_lane_with_review_fixers_takes_only_the_fixers_it_names() {
    let cfg = config(&live_shape("", ""));
    // Each unit goes to its routed reviewer; the main reviewer has nothing left to take.
    let w = world(vec![
        in_qa("OPUS", "claude-opus-5-5", 30),
        in_qa("DS", "opencode-go/deepseek-v4.1-flash", 20),
        in_qa("GLM", "opencode-go/glm-5.3", 10),
    ]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![pair("haiku-qa", "DS"), pair("vibe-qa", "OPUS")]);

    // A Haiku-fixed unit is listed by no routed lane: only sol-qa takes it, and the routed lanes say why.
    let w = world(vec![in_qa("HAIKU", "claude-haiku-5-5", 10)]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![pair("sol-qa", "HAIKU")]);
    let vibe = gate_reason(&plan, "vibe-qa");
    assert!(vibe.contains("1 excluded: fixer claude-haiku-5-5 not in review_fixers (D-169)"), "{vibe}");
    let haiku = gate_reason(&plan, "haiku-qa");
    assert!(haiku.contains("excluded: fixed by this lane's model family (D-107)"), "the family rule comes first: {haiku}");
    // With sol-qa off, why names each lane's filter.
    let off = config(&live_shape("", "enabled = false"));
    let plan = evaluate(&off, &w);
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
    let text = render_unit(&off, &w, &plan, "HAIKU");
    assert!(text.contains("vibe-qa: no — fixer claude-haiku-5-5 not in review_fixers [claude-opus, claude-sonnet, claude-fable] (D-169)"), "{text}");
    assert!(text.contains("waiting for a review lane whose review_fixers names its fixer claude-haiku-5-5 (D-169)"), "{text}");

    // A pairing label stands for its lead: Sonnet's duet is Sonnet work.
    let mut duet = in_qa("DUET", "x", 10);
    duet.data = json!({ "fixer_model": "pairing:sonnet-sonnet", "fix_models": ["claude-sonnet-5-5"] });
    let plan = evaluate(&cfg, &world(vec![duet]));
    assert_eq!(starts(&plan), vec![pair("vibe-qa", "DUET")]);
    // A Sonnet lead with a DeepSeek worker is Sonnet work too, but D-107 bars vibe-qa (DeepSeek
    // fixed it as well), so it is no routed unit and sol-qa takes it.
    let mut mixed = in_qa("MIXED", "x", 10);
    mixed.data = json!({ "fixer_model": "pairing:sonnet-deepseek" });
    let plan = evaluate(&cfg, &world(vec![mixed]));
    assert_eq!(starts(&plan), vec![pair("sol-qa", "MIXED")]);

    // A unit with no recorded fixer is only for lanes without the key.
    let mut unknown = in_qa("NOFIX", "x", 10);
    unknown.data = json!({});
    let plan = evaluate(&cfg, &world(vec![unknown]));
    assert_eq!(starts(&plan), vec![pair("sol-qa", "NOFIX")]);
}

#[test]
fn the_main_reviewer_leaves_routed_units_to_their_lane_while_it_can_start() {
    // Two Opus units: vibe-qa takes the older; sol-qa leaves the other for vibe-qa's next tick.
    let cfg = config(&live_shape("", ""));
    let w = world(vec![in_qa("A", "claude-opus-5-5", 30), in_qa("B", "claude-sonnet-5-5", 20)]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![pair("vibe-qa", "A")]);
    let sol = gate_reason(&plan, "sol-qa");
    assert!(sol.contains("left to routed reviewer vibe-qa (D-169)"), "{sol}");
    let text = render_unit(&cfg, &w, &plan, "B");
    assert!(text.contains("review route"), "{text}");
    assert!(text.contains("fixer claude-sonnet-5-5 is listed by vibe-qa (review_fixers)"), "{text}");

    // The evaluation order does not matter: with sol-qa first, it still leaves them.
    let cfg = config(&live_shape("priority = 90", ""));
    let plan = evaluate(&cfg, &world(vec![in_qa("A", "claude-opus-5-5", 30), in_qa("B", "claude-opus-5-5", 20)]));
    assert_eq!(starts(&plan), vec![pair("vibe-qa", "A")]);

    // Priority alone does not route: an unfiltered vibe-qa takes the first unit and sol-qa the second.
    let plain = [
        review_lane("sol-qa", "gpt-6.2-sol", "priority = 10"),
        review_lane("vibe-qa", "deepseek-v4-1-flash-1017", "priority = 5"),
    ]
    .concat();
    let plan = evaluate(&config(&plain), &world(vec![in_qa("A", "claude-opus-5-5", 30), in_qa("B", "claude-opus-5-5", 20)]));
    assert_eq!(starts(&plan), vec![pair("sol-qa", "B"), pair("vibe-qa", "A")]);
}

#[test]
fn the_main_reviewer_takes_routed_units_when_their_lane_is_blocked() {
    let units = || vec![in_qa("A", "claude-opus-5-5", 30)];

    // Outside its `when` (the zene way of switching a lane off by time or quota).
    let cfg = config(&live_shape("when = \"false\"", ""));
    let plan = evaluate(&cfg, &world(units()));
    assert_eq!(starts(&plan), vec![pair("sol-qa", "A")]);

    // Disabled.
    let cfg = config(&live_shape("enabled = false", ""));
    assert_eq!(starts(&evaluate(&cfg, &world(units()))), vec![pair("sol-qa", "A")]);

    // Resting.
    let cfg = config(&live_shape("", ""));
    let mut w = world(units());
    w.rests.push(Rest { target: "lane:vibe-qa".into(), until: now() + Duration::hours(1), reason: "limit".into() });
    assert_eq!(starts(&evaluate(&cfg, &w)), vec![pair("sol-qa", "A")]);

    // Full: at its max_open with one review running.
    let cfg = config(&live_shape("max_open = 1", ""));
    let mut w = world(units());
    w.running.push(session_on("vibe-qa", "BUSY"));
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![pair("sol-qa", "A")]);
}

/// A unit awaiting its spot check (D-170): only the `by` lane, whatever the routing.
fn awaiting_spot(id: &str, fixer: &str, by: &str) -> Unit {
    let mut u = in_qa(id, fixer, 30);
    u.data["spot_check"] = json!({ "by": by, "first_lane": "vibe-qa", "first_model": "deepseek-v4-1-flash-1017", "first_verdict": "ACCEPT", "round": 1 });
    u.status_reason = format!("awaiting spot check by {by}");
    u
}

#[test]
fn a_unit_awaiting_its_spot_check_is_the_by_lanes_alone() {
    // vibe-qa is routed Opus work but may not take the spot check; sol-qa may, though it would
    // otherwise leave Opus work to vibe-qa.
    let cfg = config(&live_shape("", ""));
    let w = world(vec![awaiting_spot("S", "claude-opus-5-5", "sol-qa")]);
    let plan = evaluate(&cfg, &w);
    assert_eq!(starts(&plan), vec![pair("sol-qa", "S")]);
    let vibe = gate_reason(&plan, "vibe-qa");
    assert!(vibe.contains("1 awaiting spot check by sol-qa (D-170)"), "{vibe}");

    // The `by` lane down: nobody takes it, and why says what it waits for.
    let cfg = config(&live_shape("", "enabled = false"));
    let plan = evaluate(&cfg, &w);
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
    let text = render_unit(&cfg, &w, &plan, "S");
    assert!(text.contains("awaiting spot check by sol-qa (first review ACCEPT by vibe-qa) (D-170)"), "{text}");
    assert!(text.contains("vibe-qa: no — awaiting spot check by sol-qa (D-170)"), "{text}");

    // The family rule still binds the spot checker: a GPT fix is not sol-qa's to check.
    let cfg = config(&live_shape("", ""));
    let plan = evaluate(&cfg, &world(vec![awaiting_spot("G", "gpt-6-luna", "sol-qa")]));
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
}

#[test]
fn review_routing_keys_are_validated() {
    let has = |errs: &[ConfigError], needle: &str| errs.iter().any(|e| e.file == "lanes.toml" && e.message.contains(needle));
    let fix_lane = "[[lane]]\nname = \"fix-1\"\nkind = \"any\"\nrunner = { model = \"claude-opus-5-5\" }\nreview_fixers = [\"deepseek\"]\n";
    assert!(has(&errors(fix_lane), "review_fixers is only for a lane that serves a review role"));
    let empty = review_lane("r", "gpt-6.2-sol", "review_fixers = []");
    assert!(has(&errors(&empty), "review_fixers is empty"));

    let base = review_lane("sol-qa", "gpt-6.2-sol", "");
    let spot = |extra: &str| [base.clone(), review_lane("vibe-qa", "deepseek-v4-1-flash-1017", extra)].concat();
    assert!(has(&errors(&spot("spot_check = { pct = 20, by = \"nobody\" }")), "spot_check by 'nobody' is not a lane"));
    assert!(has(&errors(&spot("spot_check = { pct = 20, by = \"vibe-qa\" }")), "names the lane itself"));
    assert!(has(&errors(&spot("spot_check = { pct = 120, by = \"sol-qa\" }")), "pct must be within 0..=100"));
    let to_fix_lane = [
        spot("spot_check = { pct = 20, by = \"fix-1\" }"),
        "[[lane]]\nname = \"fix-1\"\nkind = \"any\"\nrunner = { model = \"claude-opus-5-5\" }\n".to_string(),
    ]
    .concat();
    assert!(has(&errors(&to_fix_lane), "spot_check by 'fix-1' does not serve a review role"));

    let haiku = |extra: &str| review_lane("haiku-qa", "claude-haiku-cli", &format!("account = \"work\"\n{extra}"));
    assert!(has(&errors(&haiku("autocompact = 50000")), "autocompact must be at least 100000"));
    assert!(has(&errors(&review_lane("vibe-qa", "deepseek-v4-1-flash-1017", "autocompact = 100000")), "autocompact is only for a lane whose runner is one model on a claude adapter"));

    // The valid shape loads, with no warning about the routing keys.
    let ok = [
        base,
        review_lane(
            "vibe-qa",
            "deepseek-v4-1-flash-1017",
            "review_fixers = [\"claude-opus\", \"claude-sonnet\", \"claude-fable\"]\nspot_check = { pct = 20, by = \"sol-qa\" }",
        ),
        haiku("review_fixers = [\"deepseek\", \"glm\"]\nspot_check = { pct = 20, by = \"sol-qa\" }\nautocompact = 100000"),
    ]
    .concat();
    let cfg = config(&ok);
    assert!(!cfg.warnings.iter().any(|w| w.contains("D-169") || w.contains("D-170")), "{:?}", cfg.warnings);
    let spot = cfg.lane("haiku-qa").unwrap().spot_check.clone().unwrap();
    assert_eq!((spot.pct, spot.by.as_str()), (20, "sol-qa"));
    assert_eq!(cfg.lane("haiku-qa").unwrap().autocompact, Some(100_000));

    // Warnings: an entry naming no model, and a disabled spot checker.
    let warned = config(
        &[
            review_lane("sol-qa", "gpt-6.2-sol", "enabled = false"),
            review_lane("vibe-qa", "deepseek-v4-1-flash-1017", "review_fixers = [\"mistral\"]\nspot_check = { pct = 20, by = \"sol-qa\" }"),
        ]
        .concat(),
    );
    assert!(warned.warnings.iter().any(|w| w.contains("entry 'mistral' names no model")), "{:?}", warned.warnings);
    assert!(warned.warnings.iter().any(|w| w.contains("spot_check by sol-qa is disabled")), "{:?}", warned.warnings);
}

#[test]
fn a_unit_awaiting_its_spot_check_counts_in_the_review_backlog() {
    // The backlog brake holds fix starts at one unit waiting for review; the spot-check unit is
    // such a unit (not accepted), so the fix lane is held.
    let lanes = [
        live_shape("", "enabled = false"),
        "[[lane]]\nname = \"fix-1\"\nkind = \"any\"\nrunner = { model = \"claude-opus-5-5\" }\n".to_string(),
    ]
    .concat();
    let cfg = config_with(&lanes, "quotas.toml", "[autoscale]\nbacklog_slow = 1\nbacklog_hold = 1\n");
    let mut queued = Unit::new("Q", UnitKind::Bug, "title Q", now() - Duration::hours(1));
    queued.status = UnitStatus::Queued;
    let w = world(vec![awaiting_spot("S", "claude-opus-5-5", "sol-qa"), queued]);
    let plan = evaluate(&cfg, &w);
    assert!(starts(&plan).is_empty(), "{:?}", starts(&plan));
    let fix = plan.results.iter().find(|r| r.lane == "fix-1").unwrap();
    assert_eq!(fix.gate, "review_backlog", "{fix:?}");
    assert!(fix.reason.contains("1 reviews pending"), "{}", fix.reason);
}

/// D-172: with `review_independence = "lead"`, only the latest fix session's driver bars its family.
/// The live case: Opus fixed the unit and called the DeepSeek subagent (and an earlier DeepSeek round
/// may be on the branch); vibe-qa still reviews it. Without the key the family rule bars it as before.
#[test]
fn lead_independence_lets_a_subagents_family_review_the_leads_work() {
    let mut u = in_qa("OPUS", "claude-opus-5-5", 30);
    u.data = json!({ "fixer_model": "claude-opus-5-5",
                     "fix_models": ["deepseek-v4-1-flash-1017", "claude-opus-5-5", "claude-haiku-5-5"] });
    let all = config(&live_shape("", ""));
    assert_eq!(starts(&evaluate(&all, &world(vec![u.clone()]))), vec![pair("sol-qa", "OPUS")]);
    let lead = config(&live_shape("review_independence = \"lead\"", ""));
    assert_eq!(starts(&evaluate(&lead, &world(vec![u]))), vec![pair("vibe-qa", "OPUS")]);

    // Lead mode still bars the lead's own family: a DeepSeek-driven fix is never DeepSeek-reviewed.
    let mut ds = in_qa("DS", "deepseek-v4-1-flash-1017", 30);
    ds.data = json!({ "fixer_model": "deepseek-v4-1-flash-1017", "fix_models": ["deepseek-v4-1-flash-1017"] });
    let no_fixers = config(&[
        review_lane("sol-qa", "gpt-6.2-sol", "priority = 10\nenabled = false"),
        review_lane("vibe-qa", "deepseek-v4-1-flash-1017", "review_independence = \"lead\""),
    ].concat());
    assert!(starts(&evaluate(&no_fixers, &world(vec![ds]))).is_empty());
}

#[test]
fn review_independence_is_validated() {
    let errs = errors(&review_lane("vibe-qa", "deepseek-v4-1-flash-1017", "review_independence = \"some\""));
    assert!(errs.iter().any(|e| format!("{e}").contains("review_independence must be")), "{errs:?}");
}
