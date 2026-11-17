//! `kads stats` (DESIGN-ROLES §10.6) over the store of a kept simulation. Scratch homes live under
//! `target/tmp`. No model is called: every session is scripted on the fake adapter.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines/code-review")
}

fn kads(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .env("KADS_BIN", env!("CARGO_BIN_EXE_kads"))
        .args(args)
        .output()
        .expect("run kads")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Run the limits scenario with `--keep` and return the kept home.
fn kept_sim_home() -> PathBuf {
    let scenario = example().join("scenarios/limits-and-timeouts.toml");
    let out = kads(&["sim", example().to_str().unwrap(), "--scenario", scenario.to_str().unwrap(), "--keep"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    let line = stdout.lines().find(|l| l.starts_with("home: ")).expect("a home line");
    PathBuf::from(line.trim_start_matches("home: "))
}

fn stats_json(home: &Path, args: &[&str]) -> Value {
    let home_s = home.display().to_string();
    let mut all = vec!["--home", &home_s, "stats", "--json"];
    all.extend_from_slice(args);
    let out = kads(&all);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    serde_json::from_str(&text(&out.stdout)).expect("stats --json is JSON")
}

fn group<'a>(stats: &'a Value, key: &str) -> &'a Value {
    stats["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"] == key)
        .unwrap_or_else(|| panic!("no group {key} in {stats}"))
}

#[test]
fn stats_by_role_separates_attempts_from_runs_that_were_not_attempts() {
    let home = kept_sim_home();
    let stats = stats_json(&home, &["--by", "role"]);
    assert_eq!(stats["by"], "role");
    // Scan 1, triage 1, fix 2 (one limit), review 2 (one stall), integrate 1, supervise 1.
    assert_eq!(stats["runs"], 8, "{stats}");

    let fix = group(&stats, "fix");
    assert_eq!((fix["runs"].as_u64(), fix["attempts"].as_u64(), fix["not_attempts"].as_u64()), (Some(2), Some(1), Some(1)));
    assert_eq!(fix["outcomes"]["limit"], 1);

    let review = group(&stats, "review");
    assert_eq!((review["runs"].as_u64(), review["attempts"].as_u64(), review["not_attempts"].as_u64()), (Some(2), Some(1), Some(1)));
    assert_eq!((review["accepted"].as_u64(), review["rejected"].as_u64()), (Some(1), Some(0)));
    assert_eq!(review["acceptance_rate"], 1.0);
    assert_eq!(review["outcomes"]["stalled"], 1);

    // The invalid scan answer was retried inside the same run: one scan run, one attempt.
    let scan = group(&stats, "scan");
    assert_eq!((scan["runs"].as_u64(), scan["attempts"].as_u64()), (Some(1), Some(1)));
}

#[test]
fn stats_by_agent_variant_and_lane_group_the_same_runs() {
    let home = kept_sim_home();
    for by in ["agent", "variant", "lane"] {
        let stats = stats_json(&home, &["--by", by]);
        let total: u64 = stats["groups"].as_array().unwrap().iter().map(|g| g["runs"].as_u64().unwrap()).sum();
        assert_eq!(total, 8, "--by {by}: {stats}");
    }
    let review_variants = stats_json(&home, &[]);
    let variants = review_variants["variants"].as_array().unwrap();
    let decided: u64 = variants.iter().map(|g| g["review_runs"].as_u64().unwrap()).sum();
    assert_eq!(decided, 2, "{review_variants}");
}

#[test]
fn stats_text_prints_its_tables_and_suggestions_are_labelled() {
    let home = kept_sim_home();
    let home_s = home.display().to_string();
    let out = kads(&["--home", &home_s, "stats", "--by", "role"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    for heading in ["== ROLE ==", "REVIEW ACCEPTANCE BY PROMPT VARIANT", "ROUNDS TO ACCEPT BY TIER", "COST PER ACCEPTED UNIT", "DECISION ACCURACY BY TIER", "TIERS.TOML SUGGESTIONS (suggestions only; no file is written)"] {
        assert!(stdout.contains(heading), "missing {heading}:\n{stdout}");
    }
    assert!(stdout.contains("n=8"), "{stdout}");
}

#[test]
fn stats_refuses_an_unknown_grouping_and_writes_nothing() {
    let home = kept_sim_home();
    let home_s = home.display().to_string();
    let before = fs::read_to_string(home.join("tiers.toml")).unwrap();
    let out = kads(&["--home", &home_s, "stats", "--by", "tier"]);
    assert_ne!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(home.join("tiers.toml")).unwrap(), before);
}
