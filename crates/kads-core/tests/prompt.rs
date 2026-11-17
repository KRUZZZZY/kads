//! Prompt templates end to end on a config directory: composition order, hot reload, variant
//! selection, strict undefined at render time and at config check (D-31).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use kads_core::config::{line_of, ConfigError, ConfigSet};
use kads_core::prompt::{compose, compose_detailed, render, render_composition, render_in, PromptContext};
use tempfile::TempDir;

const REPO: &str = "[repo]\nname = \"x\"\npath = \"/work/x\"\n";
const PROVIDERS: &str = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"
";
const LANES: &str = "[[lane]]\nname = \"f1\"\nrunner = { model = \"m\" }\nroles = [\"scan\", \"fix\"]\n";
const SANDBOXES: &str = "[[sandbox]]\nname = \"box\"\nbackend = \"landlock\"\n";
const AGENTS: &str = "\
[[agent]]
name = \"lead\"
runner = { model = \"m\" }
sandbox = \"box\"
prompt = [\"prompts/agent.md\"]
";
const ROLES: &str = "\
[[role]]
name = \"scan\"
kind = \"scan\"
agents = [\"lead\"]
prompt = \"prompts/scan.md\"
output = \"schemas/scan.json\"
output_to = \"findings\"

[[role]]
name = \"fix\"
kind = \"work\"
agents = [\"lead\"]
prompt = [\"prompts/fix-a.md\", \"prompts/fix-b.md\"]
variant = \"hash(unit.id)\"
";
const PIPELINE: &str = "\
[pipeline]
name = \"p\"
entry = [\"scan\"]

[[step]]
name = \"scan\"
role = \"scan\"
prompt_extra = \"Scan step for {{ unit.id }}.\"
next = { done = \"fix\", empty = \"complete\" }

[[step]]
name = \"fix\"
role = \"fix\"
next = { pass = \"complete\", fail = \"complete\", escalate = \"complete\", hold = \"complete\" }
";
const SCHEMA: &str = r#"{
  "type": "object",
  "properties": { "title": { "type": "string" } },
  "required": ["title"],
  "additionalProperties": false
}"#;

/// The valid base files. Prompt files a test does not override are the valid ones below.
fn base() -> BTreeMap<&'static str, String> {
    let mut m = BTreeMap::new();
    m.insert("repo.toml", REPO.to_string());
    m.insert("providers.toml", PROVIDERS.to_string());
    m.insert("lanes.toml", LANES.to_string());
    m.insert("sandboxes.toml", SANDBOXES.to_string());
    m.insert("agents.toml", AGENTS.to_string());
    m.insert("roles.toml", ROLES.to_string());
    m.insert("pipeline.toml", PIPELINE.to_string());
    m.insert("schemas/scan.json", SCHEMA.to_string());
    m.insert("prompts/agent.md", "AGENT for {{ role.name }}.".to_string());
    m.insert("prompts/scan.md", "SCAN {{ unit.title }} round {{ round }}.\n{% for f in channel.findings %}- {{ f.title }}\n{% endfor %}".to_string());
    m.insert("prompts/fix-a.md", "FIX-A {{ unit.id }}.".to_string());
    m.insert("prompts/fix-b.md", "FIX-B {{ unit.id }}.".to_string());
    m
}

/// Write the base files with `overrides` applied, into a fresh directory.
fn fixture(overrides: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let mut files = base();
    for (k, v) in overrides {
        files.insert(k, v.to_string());
    }
    for (name, text) in files {
        write(dir.path(), name, &text);
    }
    dir
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn load_err(dir: &Path) -> Vec<ConfigError> {
    ConfigSet::load(dir).expect_err("expected a config check failure")
}

fn ctx(cfg: &ConfigSet) -> PromptContext {
    PromptContext::sample(cfg, "scan", Some("scan"), "lead")
}

#[test]
fn the_valid_fixture_loads_and_its_prompts_pass_the_check() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    assert!(!cfg.classic_default);
}

#[test]
fn composition_is_agent_then_role_then_step_extra() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap();
    let parts = compose(&cfg, "lead", "scan", Some("scan"), "u-1").unwrap();
    let sources: Vec<&str> = parts.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(sources, ["prompts/agent.md", "prompts/scan.md", "step:prompt_extra"]);

    let r = render(&parts, &ctx(&cfg)).unwrap();
    assert!(r.text.starts_with("AGENT for scan.\n\nSCAN Sample unit round 1."), "{}", r.text);
    assert!(r.text.ends_with("\n\nScan step for sample-unit."), "{}", r.text);
    assert_eq!(r.variant, None, "a single role prompt is not a variant");
}

#[test]
fn editing_a_prompt_file_changes_the_next_render_and_its_hash() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap();
    let before = render_composition(&compose_detailed(&cfg, "lead", "scan", Some("scan"), "u-1").unwrap(), &ctx(&cfg)).unwrap();

    // Same file, same render: same hash.
    let again = render_composition(&compose_detailed(&cfg, "lead", "scan", Some("scan"), "u-1").unwrap(), &ctx(&cfg)).unwrap();
    assert_eq!(before.sha256, again.sha256);

    // Edit the role prompt on disk. No reload of the config set is needed.
    write(dir.path(), "prompts/scan.md", "EDITED {{ unit.title }}.");
    let after = render_composition(&compose_detailed(&cfg, "lead", "scan", Some("scan"), "u-1").unwrap(), &ctx(&cfg)).unwrap();
    assert!(after.text.contains("EDITED Sample unit."), "{}", after.text);
    assert!(!after.text.contains("SCAN"), "{}", after.text);
    assert_ne!(before.sha256, after.sha256);
    assert_eq!(after.sha256.len(), 64);
}

#[test]
fn variant_selection_is_deterministic_and_spreads_across_keys() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap();
    let pick = |key: &str| compose_detailed(&cfg, "lead", "fix", None, key).unwrap().variant.unwrap();

    // The same key always picks the same file.
    for key in ["u-1", "u-2", "some-long-unit-id"] {
        assert_eq!(pick(key), pick(key), "key {key}");
    }
    // Across many keys both files are chosen, and each is roughly half the keys.
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for i in 0..400 {
        *counts.entry(pick(&format!("unit-{i}"))).or_default() += 1;
    }
    assert_eq!(counts.len(), 2, "{counts:?}");
    for (file, n) in &counts {
        assert!((120..=280).contains(n), "{file} chosen {n} of 400");
    }
    // The chosen file is the one the composed parts carry.
    let c = compose_detailed(&cfg, "lead", "fix", None, "unit-7").unwrap();
    let variant = c.variant.clone().unwrap();
    assert!(c.parts.iter().any(|(s, _)| *s == variant));
}

#[test]
fn an_empty_variant_picks_the_first_prompt_and_an_unknown_one_is_an_error() {
    let dir = fixture(&[]);
    let mut cfg = ConfigSet::load(dir.path()).unwrap();
    let fix = cfg.roles.role.iter_mut().find(|r| r.name == "fix").unwrap();
    fix.variant = String::new();
    for key in ["a", "b", "c"] {
        let c = compose_detailed(&cfg, "lead", "fix", None, key).unwrap();
        assert_eq!(c.variant.as_deref(), Some("prompts/fix-a.md"));
    }
    let fix = cfg.roles.role.iter_mut().find(|r| r.name == "fix").unwrap();
    fix.variant = "random".to_string();
    let err = compose(&cfg, "lead", "fix", None, "a").unwrap_err();
    assert!(err.contains("unknown variant `random`"), "{err}");
}

#[test]
fn an_unknown_variable_fails_at_render_and_names_the_variable_and_file() {
    let dir = fixture(&[("prompts/scan.md", "Hi {{ unit.nope }}.")]);
    let cfg = ConfigSet::load(dir.path());
    // The check already rejects it; render the parts directly to see the render-time message.
    let err = cfg.expect_err("the config check should reject the prompt");
    assert!(err.iter().any(|e| e.message.contains("undefined variable `unit.nope`")), "{err:#?}");

    let good = fixture(&[]);
    let cfg = ConfigSet::load(good.path()).unwrap();
    let parts = vec![("prompts/scan.md".to_string(), "Hi {{ unit.nope }}.".to_string())];
    let msg = render(&parts, &ctx(&cfg)).unwrap_err();
    assert!(msg.starts_with("prompts/scan.md: line 1: undefined variable `unit.nope`"), "{msg}");
}

#[test]
fn a_bare_unknown_name_is_an_error_at_render() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap();
    let parts = vec![("x.md".to_string(), "{{ nonexistent }}".to_string())];
    let msg = render(&parts, &ctx(&cfg)).unwrap_err();
    assert!(msg.contains("undefined variable `nonexistent`"), "{msg}");
}

#[test]
fn the_config_check_rejects_an_unknown_variable_in_a_role_prompt_at_the_reference() {
    let dir = fixture(&[("prompts/scan.md", "Hello {{ nonexistent }}.")]);
    let errs = load_err(dir.path());
    let hit = errs
        .iter()
        .find(|e| e.file == "roles.toml" && e.message.contains("template error in prompts/scan.md"))
        .unwrap_or_else(|| panic!("{errs:#?}"));
    assert!(hit.message.contains("undefined variable `nonexistent`"), "{hit:?}");
    assert_eq!(hit.line, line_of(ROLES, "\"prompts/scan.md\""), "{hit:?}");
}

#[test]
fn the_config_check_rejects_a_syntax_error_in_an_agent_prompt_in_agents_toml() {
    let dir = fixture(&[("prompts/agent.md", "broken {% if %}")]);
    let errs = load_err(dir.path());
    let hit = errs
        .iter()
        .find(|e| e.file == "agents.toml" && e.message.contains("template error in prompts/agent.md"))
        .unwrap_or_else(|| panic!("{errs:#?}"));
    assert_eq!(hit.line, line_of(AGENTS, "\"prompts/agent.md\""), "{hit:?}");
}

#[test]
fn the_config_check_rejects_a_bad_step_prompt_extra_in_pipeline_toml() {
    let pipeline = PIPELINE.replace("Scan step for {{ unit.id }}.", "Scan {{ step.nope }}.");
    let dir = fixture(&[("pipeline.toml", &pipeline)]);
    let errs = load_err(dir.path());
    let hit = errs
        .iter()
        .find(|e| e.file == "pipeline.toml" && e.message.contains("prompt_extra"))
        .unwrap_or_else(|| panic!("{errs:#?}"));
    assert!(hit.message.contains("step.nope"), "{hit:?}");
}

#[test]
fn a_valid_prompt_with_title_round_and_a_channel_loop_passes_the_check() {
    // The base scan prompt already uses unit.title, round and channel.findings with f.title.
    let dir = fixture(&[(
        "prompts/scan.md",
        "{{ unit.title }} {{ unit.id }} {{ round }}\n{% for f in channel.findings %}{{ f.title }}{% endfor %}",
    )]);
    ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
}

#[test]
fn a_channel_field_the_schema_does_not_declare_fails_the_check() {
    let dir = fixture(&[("prompts/scan.md", "{% for f in channel.findings %}{{ f.nope }}{% endfor %}")]);
    let errs = load_err(dir.path());
    let hit = errs.iter().find(|e| e.file == "roles.toml").unwrap_or_else(|| panic!("{errs:#?}"));
    assert!(hit.message.contains("undefined value") && hit.message.contains("f.nope"), "{hit:?}");
}

#[test]
fn the_sample_context_has_every_documented_key_and_real_values() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap();
    let c = PromptContext::sample(&cfg, "fix", None, "lead");
    let v = serde_json::to_value(&c).unwrap();
    for key in ["unit", "repo", "role", "agent", "step", "lane", "round", "prior", "channel", "rules", "schema", "tools"] {
        assert!(v.get(key).is_some(), "missing {key}");
    }
    assert_eq!(c.role["name"], "fix");
    assert_eq!(c.agent["name"], "lead");
    assert_eq!(c.step["name"], "fix", "the first step of the role when none is named");
    assert!(c.prior.get("fix").is_some() && c.prior.get("scan").is_some());
    assert!(c.channel.get("findings").is_some());
    assert!(c.schema.is_empty(), "fix has no output schema");
    let scan = PromptContext::sample(&cfg, "scan", Some("scan"), "lead");
    assert!(scan.schema.contains("\"title\""), "{}", scan.schema);
}

/// A config with the base files plus `[prompt_vars]` entries appended to repo.toml.
fn fixture_with_vars(vars: &str) -> TempDir {
    let dir = fixture(&[]);
    let path = dir.path().join("repo.toml");
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("\n[prompt_vars]\n");
    text.push_str(vars);
    fs::write(&path, text).unwrap();
    dir
}

#[test]
fn vars_holds_the_prompt_vars_table_and_report_dir_from_report() {
    let dir = fixture_with_vars("pipeline_root = \"/srv/pipeline\"\n");
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    let ctx = ctx(&cfg);
    assert_eq!(ctx.vars["pipeline_root"], "/srv/pipeline");
    assert_eq!(ctx.vars["report_dir"], cfg.repo.report.dir.as_str());
    assert_eq!(ctx.brief, serde_json::json!({}), "a generic role has no brief");
    let rendered = render_one_text(&cfg, "{{ vars.pipeline_root }} in {{ vars.report_dir }}");
    assert_eq!(rendered, format!("/srv/pipeline in {}", cfg.repo.report.dir));
}

#[test]
fn a_prompt_vars_report_dir_overrides_the_report_section() {
    let dir = fixture_with_vars("report_dir = \"custom/dir\"\n");
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    assert_eq!(ctx(&cfg).vars["report_dir"], "custom/dir");
}

#[test]
fn a_template_naming_an_unset_vars_key_fails_strictly() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    let parts = vec![("p.md".to_string(), "{{ vars.nope }}".to_string())];
    let err = render(&parts, &ctx(&cfg)).unwrap_err();
    assert!(err.contains("vars.nope"), "{err}");
}

#[test]
fn an_include_renders_the_file_with_the_same_context() {
    let dir = fixture(&[]);
    write(dir.path(), "prompts/inner.md", "inner {{ unit.id }} round {{ round }} {{ vars.report_dir }}");
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    let parts = vec![("prompts/outer.md".to_string(), "outer [{% include \"prompts/inner.md\" %}]".to_string())];
    let rendered = render_in(&parts, &ctx(&cfg), Some(dir.path())).unwrap();
    assert_eq!(rendered.text, format!("outer [inner sample-unit round 1 {}]", cfg.repo.report.dir));
}

#[test]
fn an_include_outside_the_config_directory_is_refused_and_the_error_names_the_path() {
    let dir = fixture(&[]);
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    for bad in ["../x.md", "/etc/passwd", "prompts/../../x.md"] {
        let parts = vec![("p.md".to_string(), format!("{{% include \"{bad}\" %}}"))];
        let err = render_in(&parts, &ctx(&cfg), Some(dir.path())).unwrap_err();
        assert!(err.contains(bad), "error must name {bad}: {err}");
        assert!(err.contains("refused"), "{err}");
    }
}

#[test]
fn an_include_without_a_config_directory_is_not_resolved() {
    let dir = fixture(&[]);
    write(dir.path(), "prompts/inner.md", "inner");
    let cfg = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    let parts = vec![("p.md".to_string(), "{% include \"prompts/inner.md\" %}".to_string())];
    assert!(render(&parts, &ctx(&cfg)).is_err());
}

fn render_one_text(cfg: &ConfigSet, text: &str) -> String {
    let parts = vec![("p.md".to_string(), text.to_string())];
    render(&parts, &ctx(cfg)).unwrap().text
}
