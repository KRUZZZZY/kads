//! Graph and file checks for the roles model (DESIGN-ROLES §3, §4.2 and §6): outcome routes,
//! gates, reachability, loop bounds, prompt and schema files, engines, and the warnings. Each
//! error must name its file and a message substring, and sit on a line above zero.

use std::collections::BTreeMap;

use kads_core::config::{from_sources, line_of, ConfigError, ConfigSet};

const REPO: &str = "[repo]\nname = \"x\"\npath = \"/work/x\"\n";
const PROVIDERS: &str = "[[provider]]\nname = \"fake\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m\"\nprovider = \"fake\"\n";
const LANES: &str = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"scan\", \"review\"]\n";
const SANDBOXES: &str = "[[sandbox]]\nname = \"box\"\nbackend = \"landlock\"\n";
const AGENTS: &str = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\nsandbox = \"box\"\n";
const PIPELINE: &str = "\
[pipeline]
name = \"p\"
entry = [\"scan\"]

[[step]]
name = \"scan\"
role = \"scan\"
next = { done = \"review\", empty = \"complete\" }

[[step]]
name = \"review\"
role = \"review\"
next = { accept = \"complete\", rework = \"review\", reject = \"drop\", escalate = \"hold:escalated\" }
max_rounds = 3
";

/// roles.toml with `scan` and `review` both served by `lead`. The extra text is appended to the
/// named role's table.
fn roles(scan_extra: &str, review_extra: &str) -> String {
    format!(
        "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"lead\"]\n{scan_extra}\n\
         [[role]]\nname = \"review\"\nkind = \"review\"\nagents = [\"lead\"]\n{review_extra}"
    )
}

const OUTCOME_SCHEMA: &str = r#"{"type":"object","properties":{"outcome":{"type":"string","enum":["ok","retry","stop"]}}}"#;

/// A valid set in a scratch config directory. Tests replace or add files, and write prompt and
/// schema files into the directory.
struct Case {
    dir: tempfile::TempDir,
    sources: BTreeMap<String, String>,
}

impl Case {
    fn new() -> Case {
        let sources = [
            ("repo.toml", REPO),
            ("providers.toml", PROVIDERS),
            ("lanes.toml", LANES),
            ("sandboxes.toml", SANDBOXES),
            ("agents.toml", AGENTS),
            ("roles.toml", roles("", "").as_str()),
            ("pipeline.toml", PIPELINE),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        Case { dir: tempfile::tempdir().expect("tempdir"), sources }
    }

    /// Replace one config file's text.
    fn with(mut self, file: &str, text: &str) -> Case {
        self.sources.insert(file.to_string(), text.to_string());
        self
    }

    /// Write a file into the config directory, creating its folder.
    fn file(self, rel: &str, text: &str) -> Case {
        let path = self.dir.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
        self
    }

    fn load(&self) -> Result<ConfigSet, Vec<ConfigError>> {
        from_sources(self.dir.path(), &self.sources)
    }

    /// The errors of a load that must fail.
    fn errors(&self) -> Vec<ConfigError> {
        match self.load() {
            Ok(_) => panic!("expected validation errors, the set loaded"),
            Err(errs) => errs,
        }
    }

    /// The set of a load that must succeed.
    fn ok(&self) -> ConfigSet {
        self.load().unwrap_or_else(|e| panic!("expected the set to load: {e:#?}"))
    }
}

/// One error in `file` whose message contains `needle`. Returns its line, which must be above 0.
fn expect_error(errs: &[ConfigError], file: &str, needle: &str) -> usize {
    let hit = errs
        .iter()
        .find(|e| e.file == file && e.message.contains(needle))
        .unwrap_or_else(|| panic!("no error in {file} containing {needle:?}; got: {errs:#?}"));
    assert!(hit.line > 0, "{hit:?}");
    hit.line
}

#[test]
fn valid_base_set_loads_with_no_warnings() {
    let set = Case::new().ok();
    assert!(!set.classic_default);
    assert!(set.warnings.is_empty(), "{:?}", set.warnings);
}

#[test]
fn embedded_classic_passes_every_check() {
    // classic.toml holds the roles and the pipeline in one file; split them the way a config
    // directory would, so the same checks run on it as on any roles-model set.
    let classic: toml::Table = toml::from_str(include_str!("../src/config/classic.toml")).expect("classic parses");
    let mut roles_doc = toml::Table::new();
    roles_doc.insert("role".to_string(), classic["role"].clone());
    let mut pipeline_doc = toml::Table::new();
    for key in ["pipeline", "trigger", "step", "status_map"] {
        if let Some(v) = classic.get(key) {
            pipeline_doc.insert(key.to_string(), v.clone());
        }
    }
    let lanes = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"fix\", \"review\"]\n";
    let case = Case::new()
        .with("lanes.toml", lanes)
        .with("roles.toml", &toml::to_string(&roles_doc).expect("roles text"))
        .with("pipeline.toml", &toml::to_string(&pipeline_doc).expect("pipeline text"));
    let set = case.ok();
    assert!(set.step("integrate").is_some());
}

#[test]
fn next_target_that_is_no_step_is_an_error_at_its_line() {
    let text = PIPELINE.replace("done = \"review\"", "done = \"nowhere\"");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    let line = expect_error(&errs, "pipeline.toml", "next target `nowhere` for outcome `done`");
    assert_eq!(line, line_of(&text, "nowhere"));
}

#[test]
fn an_outcome_with_no_route_is_an_error() {
    let text = PIPELINE.replace(", empty = \"complete\"", "");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "outcome `empty` of role `scan` has no route in next");
}

#[test]
fn a_next_key_the_role_does_not_declare_is_an_error() {
    let text = PIPELINE.replace("empty = \"complete\"", "empty = \"complete\", bogus = \"complete\"");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(
        &errs,
        "pipeline.toml",
        "outcome `bogus` is not declared by role `scan` (declares: done, empty)",
    );
}

#[test]
fn reserved_next_keys_load_without_the_role_declaring_them() {
    // `children-done` on scan and `exhausted` on review (which has max_rounds): neither is an
    // outcome of either role.
    let text = PIPELINE
        .replace("empty = \"complete\" }", "empty = \"complete\", \"children-done\" = \"complete\" }")
        .replace("escalate = \"hold:escalated\" }", "escalate = \"hold:escalated\", exhausted = \"drop\" }");
    Case::new().with("pipeline.toml", &text).ok();
}

#[test]
fn reserved_next_key_targets_are_still_checked() {
    let text = PIPELINE.replace("escalate = \"hold:escalated\" }", "escalate = \"hold:escalated\", exhausted = \"nowhere\" }");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    let line = expect_error(&errs, "pipeline.toml", "next target `nowhere` for outcome `exhausted`");
    assert_eq!(line, line_of(&text, "nowhere"));

    let text = PIPELINE.replace("empty = \"complete\" }", "empty = \"complete\", \"children-done\" = \"nowhere\" }");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "next target `nowhere` for outcome `children-done`");
}

#[test]
fn a_near_miss_of_a_reserved_key_is_still_an_undeclared_outcome() {
    let text = PIPELINE.replace("empty = \"complete\" }", "empty = \"complete\", exhaust = \"complete\" }");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "outcome `exhaust` is not declared by role `scan`");
}

#[test]
fn a_wildcard_next_covers_every_outcome() {
    let text = PIPELINE.replace("next = { done = \"review\", empty = \"complete\" }", "next = { \"*\" = \"review\" }");
    Case::new().with("pipeline.toml", &text).ok();
}

#[test]
fn when_without_else_is_an_error() {
    let text = PIPELINE.replace("role = \"scan\"\n", "role = \"scan\"\nwhen = \"channel.findings.count > 0\"\n");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "when needs else");
}

#[test]
fn gate_with_else_and_the_roles_model_roots_loads() {
    let text = PIPELINE.replace(
        "role = \"scan\"\n",
        "role = \"scan\"\nwhen = \"channel.findings.count > 0 and prev.n > 0\"\nelse = \"complete\"\n",
    );
    let set = Case::new().with("pipeline.toml", &text).ok();
    assert_eq!(set.step("scan").map(|s| s.r#else.as_str()), Some("complete"));
}

#[test]
fn a_gate_on_an_unknown_root_is_an_error() {
    let text = PIPELINE.replace(
        "role = \"scan\"\n",
        "role = \"scan\"\nwhen = \"bogus.x > 0\"\nelse = \"complete\"\n",
    );
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "unknown root 'bogus'");
}

#[test]
fn an_unknown_join_is_an_error() {
    let text = PIPELINE.replace("role = \"scan\"\n", "role = \"scan\"\njoin = \"some\"\n");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "join `some` is not one of");
}

#[test]
fn a_step_no_route_reaches_is_an_error() {
    let text = format!(
        "{PIPELINE}\n[[step]]\nname = \"orphan\"\nrole = \"review\"\n\
         next = {{ accept = \"complete\", rework = \"complete\", reject = \"complete\", escalate = \"complete\" }}\n"
    );
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "step `orphan` is unreachable from entry");
}

#[test]
fn a_loop_with_no_bound_is_an_error() {
    // review rework -> scan, scan done -> review: a cycle through two steps with no bound.
    let text = PIPELINE.replace("max_rounds = 3\n", "").replace("rework = \"review\"", "rework = \"scan\"");
    let errs = Case::new().with("pipeline.toml", &text).errors();
    expect_error(&errs, "pipeline.toml", "loop review -> scan -> review has no max_rounds or budget");
}

#[test]
fn a_loop_is_fine_with_max_rounds_or_a_session_budget_on_one_step() {
    let cycle = PIPELINE.replace("rework = \"review\"", "rework = \"scan\"");
    // max_rounds on review bounds the cycle.
    Case::new().with("pipeline.toml", &cycle).ok();
    // A session budget does the same job.
    let budgeted = cycle.replace("max_rounds = 3\n", "budget = { sessions = 3 }\n");
    Case::new().with("pipeline.toml", &budgeted).ok();
}

#[test]
fn a_missing_prompt_file_is_an_error_and_a_present_one_loads() {
    let text = roles("prompt = \"prompts/scan.md\"\n", "");
    let errs = Case::new().with("roles.toml", &text).errors();
    expect_error(&errs, "roles.toml", "prompt file `prompts/scan.md` not found");

    Case::new().with("roles.toml", &text).file("prompts/scan.md", "# scan\n").ok();
}

#[test]
fn a_missing_agent_prompt_file_is_an_error() {
    let agents = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\nsandbox = \"box\"\nprompt = \"prompts/lead.md\"\n";
    let errs = Case::new().with("agents.toml", agents).errors();
    expect_error(&errs, "agents.toml", "prompt file `prompts/lead.md` not found");
}

#[test]
fn output_schema_with_an_unsupported_keyword_is_an_error_carrying_its_path() {
    let schema = r#"{"type":"object","properties":{"email":{"type":"string","format":"email"}}}"#;
    let text = roles("", "output = \"schemas/review.json\"\n");
    let errs = Case::new().with("roles.toml", &text).file("schemas/review.json", schema).errors();
    expect_error(&errs, "roles.toml", "output schema `schemas/review.json`");
    expect_error(&errs, "roles.toml", "unsupported keyword `format`");
}

#[test]
fn output_schema_that_is_missing_or_not_json_is_an_error() {
    let text = roles("", "output = \"schemas/gone.json\"\n");
    let errs = Case::new().with("roles.toml", &text).errors();
    expect_error(&errs, "roles.toml", "output schema `schemas/gone.json` not found");

    let text = roles("", "output = \"schemas/bad.json\"\n");
    let errs = Case::new().with("roles.toml", &text).file("schemas/bad.json", "{ not json").errors();
    expect_error(&errs, "roles.toml", "output schema `schemas/bad.json` is not JSON");
}

#[test]
fn schema_outcome_enum_is_the_role_outcome_set_and_drives_coverage() {
    let text = roles("", "output = \"schemas/review.json\"\n");
    let pipeline = PIPELINE.replace(
        "next = { accept = \"complete\", rework = \"review\", reject = \"drop\", escalate = \"hold:escalated\" }",
        "next = { ok = \"complete\", retry = \"review\", stop = \"drop\" }",
    );
    let case = Case::new()
        .with("roles.toml", &text)
        .with("pipeline.toml", &pipeline)
        .file("schemas/review.json", OUTCOME_SCHEMA);
    let set = case.ok();
    let review = set.role("review").expect("review role");
    assert_eq!(set.role_outcomes(review), vec!["ok".to_string(), "retry".to_string(), "stop".to_string()]);

    // Dropping the route for `stop` leaves an outcome the schema declares with no route.
    let missing = pipeline.replace(", stop = \"drop\"", "");
    let errs = case.with("pipeline.toml", &missing).errors();
    expect_error(&errs, "pipeline.toml", "outcome `stop` of role `review` has no route in next");
}

#[test]
fn command_engine_without_a_command_is_an_error() {
    let text = roles("engine = \"command\"\n", "");
    let errs = Case::new().with("roles.toml", &text).errors();
    expect_error(&errs, "roles.toml", "engine `command` needs a non-empty command");
}

#[test]
fn command_engine_with_a_command_loads() {
    let text = roles("engine = \"command\"\ncommand = [\"scan.sh\"]\n", "");
    Case::new().with("roles.toml", &text).ok();
}

#[test]
fn human_role_with_agents_is_an_error() {
    let text = format!("{}\n[[role]]\nname = \"ask\"\nkind = \"human\"\nagents = [\"lead\"]\n", roles("", ""));
    let errs = Case::new().with("roles.toml", &text).errors();
    expect_error(&errs, "roles.toml", "kind human must have no agents");
}

#[test]
fn generic_role_with_no_agent_and_no_serving_lane_is_an_error() {
    let text = "[[role]]\nname = \"scan\"\nkind = \"scan\"\n\n[[role]]\nname = \"review\"\nkind = \"review\"\nagents = [\"lead\"]\n";
    let lanes = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"review\"]\n";
    let errs = Case::new().with("roles.toml", text).with("lanes.toml", lanes).errors();
    expect_error(&errs, "roles.toml", "engine generic needs at least one agent");
}

#[test]
fn generic_role_with_no_agent_but_a_lane_runner_gets_a_warning() {
    // `scan` has no agent, but the lane that serves it has its own runner.
    let text = "[[role]]\nname = \"scan\"\nkind = \"scan\"\n\n[[role]]\nname = \"review\"\nkind = \"review\"\nagents = [\"lead\"]\n";
    let set = Case::new().with("roles.toml", text).ok();
    assert!(
        set.warnings.iter().any(|w| w == "role scan gets its agent from lane runners"),
        "{:?}",
        set.warnings
    );
}

#[test]
fn unserved_role_unsandboxed_agent_and_no_backend_are_warnings() {
    let lanes = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"scan\"]\n";
    let agents = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\n";
    let sandboxes = "[[sandbox]]\nname = \"box\"\nbackend = \"none\"\n";
    let set = Case::new()
        .with("lanes.toml", lanes)
        .with("agents.toml", agents)
        .with("sandboxes.toml", sandboxes)
        .ok();
    for want in [
        "role review is not served by any enabled lane",
        "agent lead has no sandbox profile",
        "sandbox box has backend none",
    ] {
        assert!(set.warnings.iter().any(|w| w.contains(want)), "missing {want:?} in {:?}", set.warnings);
    }
}

#[test]
fn an_agent_marked_unsandboxed_gets_no_sandbox_warning() {
    let agents = "[[agent]]\nname = \"lead\"\nrunner = { model = \"m\" }\nunsandboxed = true\n";
    let set = Case::new().with("agents.toml", agents).ok();
    assert!(!set.warnings.iter().any(|w| w.contains("no sandbox profile")), "{:?}", set.warnings);
}
