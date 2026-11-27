//! `kads config schema`: a JSON Schema (draft 2020-12) for each config file.
//!
//! Hand-written, not derived. The config structs live in kads-core and carry no schema derive,
//! and a schema crate would add a dependency tree for a tool that prints a few hundred lines.
//! The tables below list each file's top-level keys with their types, and the keys of the
//! array-of-table entries and sub-tables that a person edits most often. Anything not listed
//! inside a plain `object` is left open; objects that list their keys reject unknown keys, as
//! the loader does (`deny_unknown_fields`). When a struct in kads-core changes, update its table
//! here; the `every_config_file_has_a_schema` test checks the file list, not the keys.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use kads_core::config::{FILES, ROLE_FILES};
use serde_json::{json, Map, Value};

/// One key of a config table. `ty` is one of: `string`, `bool`, `int`, `number`, `string[]`,
/// `int[]`, `strmap` (string to string), `object`, `object[]` (array of tables), `map` (object
/// whose values have the keys in `kids`), `any`, or `enum:a|b|c`.
pub struct Key {
    pub name: &'static str,
    pub ty: &'static str,
    pub kids: &'static [Key],
}

const fn k(name: &'static str, ty: &'static str) -> Key {
    Key { name, ty, kids: &[] }
}

const fn kt(name: &'static str, ty: &'static str, kids: &'static [Key]) -> Key {
    Key { name, ty, kids }
}

const RUNNER: &[Key] = &[
    k("pairing", "string"),
    k("model", "string"),
    k("effort", "enum:low|medium|high|xhigh|max"),
];

const NEEDS: &[Key] = &[k("ram_gb", "number"), k("disk_gb", "number")];

const LANE: &[Key] = &[
    k("name", "string"),
    k("enabled", "bool"),
    k("kind", "enum:feature|bug|ci|integration|any"),
    k("role", "enum:fix|review"),
    kt("runner", "object", RUNNER),
    k("account", "string"),
    k("tiers", "string[]"),
    k("slot_group", "string"),
    k("max_open", "int"),
    k("holds_slot_in_review", "bool"),
    k("priority", "int"),
    kt("needs", "object", NEEDS),
    k("when", "string"),
    k("flags", "string[]"),
    k("max_pct", "number"),
    k("urgent_only", "bool"),
    k("max_new_units", "int"),
    k("roles", "string[]"),
    k("cost_rank", "int"),
    k("any_tier", "bool"),
    k("band", "string"),
    kt("subagent", "object[]", LANE_SUBAGENT),
    k("driver_prompt", "string"),
    k("review_fixers", "string[]"),
    k("review_independence", "string"),
    kt("spot_check", "object", SPOT_CHECK),
    k("autocompact", "int"),
    k("note", "string"),
];

const SPOT_CHECK: &[Key] = &[k("pct", "int"), k("by", "string")];

const LANE_SUBAGENT: &[Key] = &[
    k("name", "string"),
    kt("runner", "object", RUNNER),
    k("description", "string"),
    k("prompt", "any"),
    k("tools", "string[]"),
    k("max_calls", "int"),
    k("timeout_s", "int"),
    k("account", "string"),
    k("exception", "string"),
];

const SUBAGENT: &[Key] = &[
    k("name", "string"),
    kt("runner", "object", RUNNER),
    k("prompt", "any"),
    k("mode", "enum:delegate|verify|scout|parallel"),
    k("max_calls", "int"),
    kt("budget", "object", &[k("tokens", "int"), k("usd", "number")]),
    k("when", "string"),
    k("tools", "string[]"),
];

const AGENT: &[Key] = &[
    k("name", "string"),
    kt("runner", "object", RUNNER),
    k("account", "string"),
    k("prompt", "any"),
    k("tools", "string[]"),
    k("sandbox", "string"),
    k("unsandboxed", "bool"),
    k("context_cap", "int"),
    k("max_requests", "int"),
    k("cost_cap_usd", "number"),
    k("note", "string"),
    kt("subagent", "object[]", SUBAGENT),
    kt("duet_prompts", "object", DUET_PROMPTS),
];

const ROLE: &[Key] = &[
    k("name", "string"),
    k("kind", "enum:scan|decide|work|review|check|integrate|supervise|human"),
    k("agents", "string[]"),
    k("select", "enum:ladder|round-robin|cheapest-available|expr"),
    k("select_expr", "string"),
    k("prompt", "any"),
    k("variant", "string"),
    k("input", "string"),
    k("output", "string"),
    k("output_to", "string"),
    k("outcomes", "string[]"),
    k("timeout", "string"),
    k("on_invalid", "enum:retry-once|fail|hold"),
    k("fallback", "string"),
    k("engine", "string"),
    k("command", "string[]"),
    kt("needs", "object", &[k("account", "string"), k("ram_gb", "number")]),
    k("two_stage", "string"),
    k("export", "string"),
    k("max_rounds", "int"),
    k("note", "string"),
    k("supervise", "object"),
];

const STEP: &[Key] = &[
    k("name", "string"),
    k("role", "string"),
    k("lane", "string"),
    k("when", "string"),
    k("else", "string"),
    k("next", "strmap"),
    k("max_rounds", "int"),
    k("prompt_extra", "string"),
    k("join", "enum:all-children"),
    kt("budget", "object", &[k("usd", "number"), k("sessions", "int")]),
];

const SANDBOX: &[Key] = &[
    k("name", "string"),
    k("backend", "enum:bwrap|landlock|haiku-exec|none"),
    kt(
        "worktree",
        "object",
        &[
            k("mode", "enum:fresh|reuse|detached|none"),
            k("from", "enum:unit-base|integration-tip|fix-base"),
            k("branch", "string"),
            k("readonly", "bool"),
        ],
    ),
    kt("fs", "object", &[k("read", "string[]"), k("write", "string[]")]),
    k("net", "string"),
    kt("env", "object", &[k("allow", "string[]"), k("from_account", "bool")]),
    kt(
        "limits",
        "object",
        &[
            k("cpu_s", "int"),
            k("mem_gb", "number"),
            k("procs", "int"),
            k("disk_gb", "number"),
            k("wall", "string"),
        ],
    ),
    k("note", "string"),
];

const ACCOUNT: &[Key] = &[
    k("name", "string"),
    k("provider", "string"),
    k("config_dir", "string"),
    k("enabled", "bool"),
    k("brake_five_hour_pct", "number"),
    k("check_config_dir", "bool"),
    k("allow_default_dir", "bool"),
    k("identity_command", "string[]"),
    k("expect_identity", "string"),
    k("period", "object[]"),
    kt(
        "protect",
        "object[]",
        &[k("days", "string"), k("from", "string"), k("to", "string"), k("tz", "string"), k("why", "string")],
    ),
    kt(
        "weekly_reserve",
        "object",
        &[k("enabled", "bool"), k("per_protected_hour_pct", "number"), k("margin_pct", "number"), k("learn", "bool")],
    ),
    k("note", "string"),
];

const PROVIDER: &[Key] = &[
    k("name", "string"),
    k("adapter", "string"),
    k("command", "string[]"),
    kt("env", "strmap", &[]),
    k("default_account", "string"),
    k("rest_s", "int"),
    k("limited_rest_s", "int"),
    k("stall_rest_after", "int"),
    k("stall_window_s", "int"),
    k("first_event_s", "int"),
    k("quiet_s", "int"),
    k("long_notice_h", "number"),
    k("resumable", "bool"),
    k("unverified", "string"),
    k("url", "string"),
    k("retries", "int"),
    k("retry_backoff_s", "number"),
    k("timeout_s", "int"),
    k("check_model", "bool"),
    k("allow_remote", "bool"),
];

const MODEL: &[Key] = &[
    k("id", "string"),
    k("provider", "string"),
    k("context_cap", "int"),
    k("max_requests", "int"),
    k("slots", "int"),
    kt("slots_by_kind", "strmap", &[]),
    k("shared_channel", "string"),
    k("paid", "bool"),
    k("cost_cap_usd", "number"),
    k("family", "string"),
    k("retired", "bool"),
    k("strength", "number"),
    k("strength_by_effort", "object"),
    k("driver", "bool"),
];

const SUBAGENT_EXCEPTION: &[Key] = &[k("name", "string"), k("driver", "string"), k("subagent", "string"), k("why", "string")];

const TRIGGER: &[Key] = &[k("on", "string"), kt("submit", "map", &[])];

const PIPELINE_HEAD: &[Key] = &[k("name", "string"), k("version", "int"), k("entry", "string[]")];

const REPAIR_KEYS: &[Key] = &[
    k("enabled", "bool"),
    k("prep", "any"),
    k("build_dir", "string"),
    k("tests_dir", "string"),
    k("build_jobs", "int"),
    k("ctest_jobs", "int"),
    k("ctest_timeout_s", "int"),
    k("check_timeout_s", "int"),
    k("gate_checks", "string[]"),
    k("allowed_gates", "string[]"),
    k("metadata_files", "string[]"),
    k("docs_prefix", "string"),
    k("protected_prefix", "string"),
    k("gate_name_markers", "string[]"),
    k("trees_dir", "string"),
];

const REPO_KEYS: &[Key] = &[
    k("repo", "object"),
    k("build_pool", "object"),
    k("branches", "object"),
    k("commands", "object"),
    k("gate", "object[]"),
    k("rules", "object"),
    k("product", "object"),
    k("negctl", "object"),
    k("train", "object"),
    k("resources", "object"),
    k("paths", "object"),
    k("report", "object"),
    k("prompt_vars", "object"),
    k("session_env", "object"),
    kt("repair", "object", REPAIR_KEYS),
    kt("worktree_gc", "object", WORKTREE_GC_KEYS),
];

/// `[worktree_gc]` (D-104).
const WORKTREE_GC_KEYS: &[Key] = &[
    k("enabled", "bool"),
    k("idle_hours", "number"),
    k("strip_build", "bool"),
    k("remove_terminal", "bool"),
    k("remove_orphans", "bool"),
    k("build_dir", "string"),
    k("pressure_margin_gb", "number"),
    k("pressure_every", "string"),
    k("runs_keep_days", "number"),
    k("repair_trees_keep_hours", "number"),
];

const PAIRING_PROFILE: &[Key] = &[
    k("model", "string"),
    k("effort", "enum:low|medium|high|xhigh|max"),
    k("context_cap", "int"),
    k("autocompact", "int"),
    k("max_requests", "int"),
    k("provider_route", "string"),
    k("lean", "bool"),
];

const PAIRING_PAIRING: &[Key] = &[
    k("lead", "string"),
    k("worker", "string"),
    k("why", "string"),
    k("max_cycles", "int"),
    kt("duet_prompts", "object", DUET_PROMPTS),
];

/// `duet_prompts` of an agent or a pairing (D-61, D-65): the duet's turn templates.
const DUET_PROMPTS: &[Key] = &[
    k("plan", "string"),
    k("review", "string"),
    k("retry", "string"),
    k("final", "string"),
    k("worker", "string"),
];

const LANES_KEYS: &[Key] = &[kt("lane", "object[]", LANE)];
const PROVIDERS_KEYS: &[Key] = &[
    kt("provider", "object[]", PROVIDER),
    kt("model", "object[]", MODEL),
    kt("subagent_exception", "object[]", SUBAGENT_EXCEPTION),
];
const ACCOUNTS_KEYS: &[Key] = &[kt("account", "object[]", ACCOUNT), k("failover", "object[]"), k("budget", "object[]")];
const QUOTAS_KEYS: &[Key] = &[
    k("defaults", "object"),
    k("probe", "object[]"),
    k("window", "object[]"),
    k("reserve", "object"),
    k("autoscale", "object"),
];
const PAIRINGS_KEYS: &[Key] = &[
    k("limits", "object"),
    k("lean_tools", "object"),
    kt("profile", "map", PAIRING_PROFILE),
    kt("pairing", "map", PAIRING_PAIRING),
];
const TIERS_KEYS: &[Key] = &[k("tier", "object[]"), k("ladder", "object")];
const RANK_TERM: &[Key] = &[
    k("term", "enum:ci|urgent|terra|pinned|priority|pct|tier_rank|escalation|rework|age|kind|round"),
    k("order", "enum:asc|desc"),
];
const RANKING: &[Key] = &[kt("terms", "object[]", RANK_TERM), k("kind_order", "string[]")];
const PACE: &[Key] = &[
    k("account", "string"),
    k("enabled", "bool"),
    k("reserve_pct", "number"),
    k("burn_window", "string"),
    k("up", "number"),
    k("down", "number"),
    k("up_every", "string"),
    k("down_every", "string"),
    k("stale", "string"),
    k("unpaced", "string[]"),
    k("fix_only_when_others_out", "bool"),
    k("others", "string[]"),
];
const SWEEP_GATE: &[Key] = &[
    k("enabled", "bool"),
    k("activate_after_train", "int"),
    k("kinds", "string[]"),
    k("item_filter", "string"),
    k("exclusive_exempt", "string"),
    k("summary", "string"),
    k("note", "string"),
    k("mode", "string"),
];
const BAND: &[Key] = &[
    k("name", "string"),
    k("below", "number"),
    k("tiers", "string[]"),
    k("kinds", "string[]"),
    k("share", "int"),
    k("lend_to", "string[]"),
];
const POLICY_KEYS: &[Key] = &[
    k("global", "object"),
    k("budgets", "object"),
    k("review", "object"),
    k("policy", "object[]"),
    k("ci", "object"),
    k("notify", "object"),
    k("reliability", "object"),
    k("actions", "object"),
    kt("ranking", "object", RANKING),
    kt("any_tier", "object", &[k("tiers", "string[]")]),
    kt("pace", "object[]", PACE),
    kt("sweep_gate", "object", SWEEP_GATE),
    kt("bands", "object", &[k("default", "string"), k("lend", "bool"), k("takeover_after", "string")]),
    kt("band", "object[]", BAND),
    kt("sessions", "object", SESSIONS),
    kt("admission", "object", ADMISSION),
    kt("telegram", "object", TELEGRAM),
];
/// `[telegram]` (D-181).
const TELEGRAM: &[Key] = &[
    k("enabled", "bool"),
    k("env_file", "string"),
    k("submit_kind", "string"),
    k("poll_timeout_s", "int"),
    k("reply_timeout", "string"),
    k("max_open", "int"),
];
/// `[admission]` (D-135..D-137).
const ADMISSION: &[Key] = &[
    k("enabled", "bool"),
    k("ceiling", "int"),
    k("ram_floor_gb", "number"),
    k("ram_floor_gaming_gb", "number"),
    k("disk_floor_gb", "number"),
    k("fix_gb", "number"),
    k("review_gb", "number"),
    k("subagent_gb", "number"),
    k("learn", "bool"),
    k("percentile", "number"),
    k("min_samples", "int"),
    k("learn_days", "int"),
    k("build_pool_gb", "number"),
    k("train_gb", "number"),
    k("slice_high_gb", "number"),
    k("psi_some_avg60_pct", "number"),
    k("disk_fix_gb", "number"),
    k("disk_review_gb", "number"),
    kt("account_caps", "map", &[]),
    k("band_floor", "int"),
    k("review_floor", "int"),
    k("outside_ceiling", "int"),
];
/// `[sessions]` (D-115).
const SESSIONS: &[Key] = &[
    k("mode", "enum:unit|thread"),
    k("slice", "string"),
    k("unit_prefix", "string"),
    k("memory_max_gb", "number"),
    k("memory_high_fraction", "number"),
    k("systemd_run", "string"),
    k("systemctl", "string"),
];
const STAGES_KEYS: &[Key] = &[k("stage", "object[]")];
const SCHEDULE_KEYS: &[Key] = &[k("job", "object[]"), k("quiet_hours", "object"), k("pause_window", "object[]")];
const AGENTS_KEYS: &[Key] = &[kt("agent", "object[]", AGENT)];
const ROLES_KEYS: &[Key] = &[kt("role", "object[]", ROLE)];
const PIPELINE_KEYS: &[Key] = &[
    kt("pipeline", "object", PIPELINE_HEAD),
    kt("trigger", "object[]", TRIGGER),
    kt("step", "object[]", STEP),
    k("status_map", "strmap"),
];
const SANDBOXES_KEYS: &[Key] = &[kt("sandbox", "object[]", SANDBOX)];

/// The top-level keys of one config file, or None when `file` is not a config file.
fn keys_of(file: &str) -> Option<&'static [Key]> {
    Some(match file {
        "repo.toml" => REPO_KEYS,
        "lanes.toml" => LANES_KEYS,
        "providers.toml" => PROVIDERS_KEYS,
        "accounts.toml" => ACCOUNTS_KEYS,
        "quotas.toml" => QUOTAS_KEYS,
        "pairings.toml" => PAIRINGS_KEYS,
        "tiers.toml" => TIERS_KEYS,
        "policy.toml" => POLICY_KEYS,
        "stages.toml" => STAGES_KEYS,
        "schedule.toml" => SCHEDULE_KEYS,
        "agents.toml" => AGENTS_KEYS,
        "roles.toml" => ROLES_KEYS,
        "pipeline.toml" => PIPELINE_KEYS,
        "sandboxes.toml" => SANDBOXES_KEYS,
        _ => return None,
    })
}

/// Every config file, in the order `kads init` and the loader use.
pub fn all_files() -> Vec<&'static str> {
    FILES.iter().chain(ROLE_FILES.iter()).copied().collect()
}

fn type_schema(key: &Key) -> Value {
    match key.ty {
        "string" => json!({ "type": "string" }),
        "bool" => json!({ "type": "boolean" }),
        "int" => json!({ "type": "integer" }),
        "number" => json!({ "type": "number" }),
        "string[]" => json!({ "type": "array", "items": { "type": "string" } }),
        "int[]" => json!({ "type": "array", "items": { "type": "integer" } }),
        "strmap" => json!({ "type": "object", "additionalProperties": { "type": "string" } }),
        "object" => object_schema(key.kids),
        "object[]" => json!({ "type": "array", "items": object_schema(key.kids) }),
        "map" => json!({ "type": "object", "additionalProperties": object_schema(key.kids) }),
        "any" => json!({}),
        other => match other.strip_prefix("enum:") {
            Some(list) => json!({ "type": "string", "enum": list.split('|').collect::<Vec<_>>() }),
            None => json!({}),
        },
    }
}

/// An object with its keys listed, unknown keys refused; or a bare object when no keys are listed.
fn object_schema(kids: &[Key]) -> Value {
    if kids.is_empty() {
        return json!({ "type": "object" });
    }
    let mut props = Map::new();
    for key in kids {
        props.insert(key.name.to_string(), type_schema(key));
    }
    json!({ "type": "object", "properties": props, "additionalProperties": false })
}

/// The JSON Schema document for one config file, or None when `file` is not a config file.
pub fn schema_for(file: &str) -> Option<Value> {
    let keys = keys_of(file)?;
    let mut props = Map::new();
    for key in keys {
        props.insert(key.name.to_string(), type_schema(key));
    }
    // Every file may name the oldest binary that reads it (D-117).
    props.insert(kads_core::config::MIN_VERSION_KEY.to_string(), json!({ "type": "string" }));
    let role_note = if ROLE_FILES.contains(&file) {
        " Optional: without roles.toml and pipeline.toml the classic pipeline applies."
    } else {
        ""
    };
    Some(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": file,
        "description": format!("KADS configuration file {file}.{role_note} Generated by `kads config schema`."),
        "type": "object",
        "properties": props,
        "additionalProperties": false,
    }))
}

/// File stem used for `--out`: `lanes.toml` becomes `lanes.schema.json`.
fn out_name(file: &str) -> String {
    format!("{}.schema.json", file.strip_suffix(".toml").unwrap_or(file))
}

/// Print one schema (`file` given), or every schema as one JSON object keyed by file name, or with
/// `out` write one `<stem>.schema.json` per file into that directory.
pub fn run(file: Option<&str>, out: Option<&Path>) -> Result<i32> {
    let names: Vec<&str> = match file {
        Some(f) => {
            if !all_files().contains(&f) {
                eprintln!("not a config file: {f} (expected one of {})", all_files().join(", "));
                return Ok(1);
            }
            vec![f]
        }
        None => all_files(),
    };
    let schemas: Vec<(&str, Value)> = names
        .iter()
        .map(|n| schema_for(n).map(|s| (*n, s)).ok_or_else(|| anyhow!("no schema for {n}")))
        .collect::<Result<_>>()?;
    match out {
        Some(dir) => {
            std::fs::create_dir_all(dir)?;
            for (name, schema) in &schemas {
                let path: PathBuf = dir.join(out_name(name));
                std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(schema)?))?;
                println!("wrote {}", path.display());
            }
        }
        None if file.is_some() => println!("{}", serde_json::to_string_pretty(&schemas[0].1)?),
        None => {
            let map: Map<String, Value> = schemas.into_iter().map(|(n, s)| (n.to_string(), s)).collect();
            println!("{}", serde_json::to_string_pretty(&Value::Object(map))?);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_config_file_has_a_schema() {
        for file in all_files() {
            let schema = schema_for(file).unwrap_or_else(|| panic!("no schema for {file}"));
            assert_eq!(schema["title"], file);
            assert_eq!(schema["additionalProperties"], false);
        }
        assert_eq!(all_files().len(), 14);
    }

    #[test]
    fn enums_and_nested_keys_are_listed() {
        let lanes = schema_for("lanes.toml").unwrap();
        let lane = &lanes["properties"]["lane"]["items"];
        assert_eq!(lane["properties"]["kind"]["enum"][0], "feature");
        assert_eq!(lane["properties"]["runner"]["properties"]["effort"]["enum"][4], "max");
        assert_eq!(lane["additionalProperties"], false);
    }

    #[test]
    fn unknown_file_has_no_schema() {
        assert!(schema_for("nope.toml").is_none());
    }
}
