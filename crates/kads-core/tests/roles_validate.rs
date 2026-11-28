//! Reference checks for the roles model (agents, roles, pipeline, sandboxes, lane `roles`): each
//! bad reference is reported with the right file and the line where the bad name is written.

use std::collections::BTreeMap;
use std::path::Path;

use kads_core::config::{from_sources, line_of, ConfigError};

const REPO: &str = "[repo]\nname = \"x\"\npath = \"/work/x\"\n";
const PROVIDERS: &str = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"
";
const PAIRINGS: &str = "\
[profile.p-lead]
model = \"m\"

[profile.p-worker]
model = \"m\"

[pairing.p]
lead = \"p-lead\"
worker = \"p-worker\"
";
const LANES: &str = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"scan\"]\n";
const SANDBOXES: &str = "[[sandbox]]\nname = \"box\"\nbackend = \"landlock\"\n";
const AGENTS: &str = "\
[[agent]]
name = \"lead\"
runner = { model = \"m\" }
sandbox = \"box\"
";
const ROLES: &str = "\
[[role]]
name = \"scan\"
kind = \"scan\"
agents = [\"lead\"]
";
const PIPELINE: &str = "\
[pipeline]
name = \"p\"
entry = [\"scan\"]

[[step]]
name = \"scan\"
role = \"scan\"
next = { done = \"complete\", empty = \"complete\" }
";

fn base() -> BTreeMap<String, String> {
    [
        ("repo.toml", REPO),
        ("providers.toml", PROVIDERS),
        ("pairings.toml", PAIRINGS),
        ("lanes.toml", LANES),
        ("sandboxes.toml", SANDBOXES),
        ("agents.toml", AGENTS),
        ("roles.toml", ROLES),
        ("pipeline.toml", PIPELINE),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// `base()` with one file replaced.
fn with(file: &str, text: &str) -> BTreeMap<String, String> {
    let mut m = base();
    m.insert(file.to_string(), text.to_string());
    m
}

fn load(sources: &BTreeMap<String, String>) -> Result<kads_core::config::ConfigSet, Vec<ConfigError>> {
    from_sources(Path::new("."), sources)
}

/// The errors of a load that must fail; panics with the loaded errors if it did not fail.
fn errors(sources: &BTreeMap<String, String>) -> Vec<ConfigError> {
    match load(sources) {
        Ok(_) => panic!("expected validation errors, the set loaded"),
        Err(errs) => errs,
    }
}

/// Assert one error sits in `file` at `line`, and its message contains `needle`.
fn expect_error(errs: &[ConfigError], file: &str, line: usize, needle: &str) {
    assert!(
        errs.iter().any(|e| e.file == file && e.line == line && e.message.contains(needle)),
        "no error in {file}:{line} containing {needle:?}; got: {errs:#?}"
    );
}

#[test]
fn the_valid_base_set_loads_without_the_classic_default() {
    let set = load(&base()).unwrap_or_else(|e| panic!("{e:#?}"));
    assert!(!set.classic_default);
    assert!(set.agent("lead").is_some());
    assert!(set.sandbox("box").is_some());
    assert!(set.step("scan").is_some());
    assert!(set.warnings.is_empty(), "{:?}", set.warnings);
}

#[test]
fn role_naming_an_unknown_agent_is_an_error_at_its_line() {
    let roles = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"ghost\"]\n";
    let errs = errors(&with("roles.toml", roles));
    expect_error(&errs, "roles.toml", line_of(roles, "ghost"), "ghost");
}

#[test]
fn role_naming_an_unknown_pairing_or_lane_is_an_error() {
    let roles = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"pairing:nope\"]\n";
    expect_error(&errors(&with("roles.toml", roles)), "roles.toml", 4, "nope");
    let roles = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"lane:nope\"]\n";
    expect_error(&errors(&with("roles.toml", roles)), "roles.toml", 4, "nope");
}

#[test]
fn role_select_expr_without_an_expression_is_an_error() {
    let roles = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nselect = \"expr\"\n";
    expect_error(&errors(&with("roles.toml", roles)), "roles.toml", 2, "select_expr");
}

#[test]
fn unknown_role_kind_is_a_parse_error_in_roles_toml() {
    let roles = "[[role]]\nname = \"scan\"\nkind = \"wizard\"\n";
    let errs = errors(&with("roles.toml", roles));
    expect_error(&errs, "roles.toml", 3, "wizard");
}

#[test]
fn agent_naming_an_unknown_sandbox_is_an_error() {
    let agents = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\nsandbox = \"nowhere\"\n";
    expect_error(&errors(&with("agents.toml", agents)), "agents.toml", 4, "nowhere");
}

#[test]
fn agent_naming_an_unknown_account_is_an_error() {
    let agents = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\naccount = \"ghost\"\n";
    expect_error(&errors(&with("agents.toml", agents)), "agents.toml", 4, "ghost");
}

#[test]
fn claude_agent_without_an_account_is_an_error() {
    let providers = PROVIDERS.replace("adapter = \"fake\"", "adapter = \"claude\"");
    let mut m = with("agents.toml", AGENTS);
    m.insert("providers.toml".into(), providers);
    expect_error(&errors(&m), "agents.toml", 2, "account is required");
}

#[test]
fn subagent_with_an_unknown_model_is_an_error_at_its_line() {
    let agents = "\
[[agent]]
name = \"lead\"
runner = { model = \"m\" }

[[agent.subagent]]
name = \"partner\"
runner = { model = \"not-a-model\" }
";
    expect_error(&errors(&with("agents.toml", agents)), "agents.toml", 6, "not-a-model");
}

#[test]
fn subagent_with_an_unknown_pairing_is_an_error() {
    let agents = "\
[[agent]]
name = \"lead\"
runner = { model = \"m\" }

[[agent.subagent]]
name = \"partner\"
runner = { pairing = \"ghost\" }
";
    expect_error(&errors(&with("agents.toml", agents)), "agents.toml", 6, "ghost");
}

#[test]
fn step_naming_an_unknown_role_is_an_error_at_its_line() {
    let pipeline = "[pipeline]\nname = \"p\"\nentry = [\"scan\"]\n\n[[step]]\nname = \"scan\"\nrole = \"ghost-role\"\n";
    expect_error(&errors(&with("pipeline.toml", pipeline)), "pipeline.toml", 7, "ghost-role");
}

#[test]
fn step_naming_an_unknown_lane_is_an_error_at_its_line() {
    let pipeline = "[pipeline]\nname = \"p\"\nentry = [\"scan\"]\n\n[[step]]\nname = \"scan\"\nrole = \"scan\"\nlane = \"ghost-lane\"\n";
    expect_error(&errors(&with("pipeline.toml", pipeline)), "pipeline.toml", 8, "ghost-lane");
}

#[test]
fn entry_naming_an_unknown_step_is_an_error() {
    let pipeline = "[pipeline]\nname = \"p\"\nentry = [\"nowhere\"]\n\n[[step]]\nname = \"scan\"\nrole = \"scan\"\n";
    expect_error(&errors(&with("pipeline.toml", pipeline)), "pipeline.toml", 3, "nowhere");
}

#[test]
fn pipeline_file_without_its_head_table_is_an_error() {
    let pipeline = "[[step]]\nname = \"scan\"\nrole = \"scan\"\n";
    expect_error(&errors(&with("pipeline.toml", pipeline)), "pipeline.toml", 1, "[pipeline]");
}

#[test]
fn lane_naming_an_unknown_role_is_an_error_at_its_line() {
    let lanes = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"ghost\"]\n";
    expect_error(&errors(&with("lanes.toml", lanes)), "lanes.toml", 4, "ghost");
}

#[test]
fn trigger_with_a_bad_prefix_is_an_error_at_its_line() {
    let pipeline = format!("{PIPELINE}\n[[trigger]]\non = \"nightly\"\n");
    let text = pipeline.as_str();
    expect_error(&errors(&with("pipeline.toml", text)), "pipeline.toml", line_of(text, "nightly"), "nightly");
}

#[test]
fn trigger_forms_that_are_legal_load() {
    for on in ["manual", "schedule:every 1h", "event:ci-green", "git:refs/heads/*"] {
        let pipeline = format!("{PIPELINE}\n[[trigger]]\non = \"{on}\"\n");
        assert!(load(&with("pipeline.toml", &pipeline)).is_ok(), "trigger {on} should load");
    }
}

#[test]
fn status_map_with_a_bad_state_is_an_error_at_its_line() {
    let pipeline = format!("{PIPELINE}\n[status_map]\nqueued = \"scan:sleeping\"\n");
    let text = pipeline.as_str();
    expect_error(&errors(&with("pipeline.toml", text)), "pipeline.toml", line_of(text, "sleeping"), "sleeping");
}

#[test]
fn status_map_with_an_unknown_status_is_an_error() {
    let pipeline = format!("{PIPELINE}\n[status_map]\nno-such-status = \"scan:waiting\"\n");
    let text = pipeline.as_str();
    expect_error(&errors(&with("pipeline.toml", text)), "pipeline.toml", line_of(text, "no-such-status"), "no-such-status");
}

#[test]
fn status_map_naming_an_undeclared_step_is_an_error() {
    let pipeline = format!("{PIPELINE}\n[status_map]\nqueued = \"ghost:waiting\"\n");
    let text = pipeline.as_str();
    expect_error(&errors(&with("pipeline.toml", text)), "pipeline.toml", line_of(text, "ghost"), "ghost");
}

#[test]
fn status_map_may_use_the_pseudo_steps() {
    let pipeline = format!("{PIPELINE}\n[status_map]\ndriver-error = \"fail:failed\"\ndropped = \"drop:dropped\"\nheld = \"hold:held\"\n");
    assert!(load(&with("pipeline.toml", &pipeline)).is_ok());
}

#[test]
fn sandbox_with_an_unknown_backend_is_an_error_at_its_line() {
    let sandboxes = "[[sandbox]]\nname = \"box\"\nbackend = \"docker\"\n";
    expect_error(&errors(&with("sandboxes.toml", sandboxes)), "sandboxes.toml", 3, "docker");
}

#[test]
fn sandbox_with_an_unknown_worktree_mode_is_an_error() {
    let sandboxes = "[[sandbox]]\nname = \"box\"\nworktree = { mode = \"teleport\" }\n";
    expect_error(&errors(&with("sandboxes.toml", sandboxes)), "sandboxes.toml", 3, "teleport");
}

#[test]
fn sandbox_with_an_unknown_net_policy_is_an_error() {
    let sandboxes = "[[sandbox]]\nname = \"box\"\nnet = \"internet\"\n";
    expect_error(&errors(&with("sandboxes.toml", sandboxes)), "sandboxes.toml", 3, "internet");
}

#[test]
fn allowlist_net_policy_is_legal() {
    let sandboxes = "[[sandbox]]\nname = \"box\"\nnet = \"allowlist:[\\\"api.example.invalid\\\"]\"\n";
    assert!(load(&with("sandboxes.toml", sandboxes)).is_ok());
}

#[test]
fn every_reference_error_is_collected_in_one_load() {
    let mut m = base();
    m.insert("pipeline.toml".into(), format!("{PIPELINE}\n[[trigger]]\non = \"nightly\"\n"));
    m.insert("sandboxes.toml".into(), "[[sandbox]]\nname = \"box\"\nbackend = \"docker\"\n".into());
    let errs = errors(&m);
    let files: Vec<&str> = errs.iter().map(|e| e.file.as_str()).collect();
    assert!(files.contains(&"pipeline.toml") && files.contains(&"sandboxes.toml"), "{errs:#?}");
    assert!(errs.iter().all(|e| e.line >= 1), "{errs:#?}");
}

/// `base()` with two files replaced.
fn with_two(first: (&str, &str), second: (&str, &str)) -> BTreeMap<String, String> {
    let mut m = base();
    m.insert(first.0.to_string(), first.1.to_string());
    m.insert(second.0.to_string(), second.1.to_string());
    m
}

/// A builtin (classic-style) role that is not a generic step.
const BUILTIN_FIX_ROLE: &str = "\n[[role]]\nname = \"fix\"\nkind = \"work\"\nengine = \"builtin:fix\"\n";

#[test]
fn a_lane_without_a_runner_serving_generic_roles_loads_and_runs_their_agents() {
    let lanes = "[[lane]]\nname = \"f1\"\nroles = [\"scan\"]\n";
    let set = load(&with("lanes.toml", lanes)).unwrap_or_else(|e| panic!("{e:#?}"));
    let lane = set.lane("f1").unwrap();
    assert!(lane.runner.is_none(), "no runner block was written");
    // The gates read the lane's models from the agents of the roles it serves (D-39).
    assert_eq!(set.lane_models(lane), vec![("lead".to_string(), "m".to_string(), None)]);
}

#[test]
fn a_lane_without_a_runner_serving_a_builtin_role_is_an_error_at_its_line() {
    let roles = format!("{ROLES}{BUILTIN_FIX_ROLE}");
    let lanes = "[[lane]]\nname = \"f1\"\nroles = [\"fix\"]\n";
    let errs = errors(&with_two(("roles.toml", &roles), ("lanes.toml", lanes)));
    expect_error(&errs, "lanes.toml", line_of(lanes, "name = \"f1\""), "has no runner");
}

#[test]
fn a_builtin_role_on_a_lane_with_a_runner_loads() {
    let roles = format!("{ROLES}{BUILTIN_FIX_ROLE}");
    let lanes = "[[lane]]\nname = \"f1\"\nroles = [\"fix\"]\nrunner = { model = \"m\" }\n";
    let set = load(&with_two(("roles.toml", &roles), ("lanes.toml", lanes))).unwrap_or_else(|e| panic!("{e:#?}"));
    assert!(set.lane("f1").unwrap().runner.is_some());
}

/// D-122: a `driver = false` model may not drive an enabled fix lane through the agents of its roles
/// either; as a subagent of such an agent it may.
#[test]
fn a_driver_false_model_never_drives_through_a_role_agent() {
    let providers = format!("{PROVIDERS}\n[[model]]\nid = \"h\"\nprovider = \"fake\"\ndriver = false\n");
    let roles = format!("{ROLES}\n[[role]]\nname = \"fixr\"\nkind = \"work\"\nagents = [\"hlead\"]\n");
    let lanes = format!("{LANES}\n[[lane]]\nname = \"w\"\nroles = [\"fixr\"]\n");
    let agents = |runner: &str| format!("{AGENTS}\n[[agent]]\nname = \"hlead\"\nrunner = {{ model = \"{runner}\" }}\nsandbox = \"box\"\n\n[[agent.subagent]]\nname = \"helper\"\nrunner = {{ model = \"h\" }}\n");
    let mut src = base();
    src.insert("providers.toml".into(), providers.clone());
    src.insert("roles.toml".into(), roles.clone());
    src.insert("lanes.toml".into(), lanes.clone());
    src.insert("agents.toml".into(), agents("h"));
    let errs = load(&src).expect_err("a Haiku-like agent drives the lane");
    assert!(errs.iter().any(|e| e.message.contains("agent 'hlead' runs model 'h', which has driver = false")), "{errs:#?}");
    src.insert("agents.toml".into(), agents("m"));
    let ok = load(&src);
    assert!(ok.as_ref().err().is_none_or(|errs| !errs.iter().any(|e| e.message.contains("driver = false"))), "{ok:?}");
}

#[test]
fn read_tools_grant_only_read_only_kads_tools() {
    let ok = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"lead\"]\nread_tools = [\"kads_why\", \"kads_unit_query\", \"kads_train_status\"]\n";
    let set = load(&with("roles.toml", ok)).unwrap_or_else(|e| panic!("{e:#?}"));
    assert_eq!(set.role("scan").unwrap().read_tools.len(), 3);
    let bad = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"lead\"]\nread_tools = [\"kads_why\", \"kads_train_action\"]\n";
    expect_error(&errors(&with("roles.toml", bad)), "roles.toml", 5, "kads_train_action");
}
