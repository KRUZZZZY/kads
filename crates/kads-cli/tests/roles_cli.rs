//! End-to-end tests for the roles model commands: `role`, `agent`, `step`, `pipeline`, `config
//! check --explain-legacy` and `config schema`. Each test runs the built `kads` binary against a
//! home under the cargo target tmp directory.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .expect("run kads")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

/// A fresh scratch directory for one test, under the cargo target tmp directory.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("roles_cli").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A home with the example config written by `kads init` (classic default pipeline).
fn init_home(name: &str) -> PathBuf {
    let home = scratch(name).join("home");
    let out = kads(&home, &["init"]);
    assert_eq!(code(&out), 0, "init failed: {}{}", stdout(&out), stderr(&out));
    home
}

fn read(home: &Path, file: &str) -> String {
    std::fs::read_to_string(home.join(file)).unwrap()
}

fn run_ok(home: &Path, args: &[&str]) -> Output {
    let out = kads(home, args);
    assert_eq!(code(&out), 0, "kads {args:?} failed:\n{}{}", stdout(&out), stderr(&out));
    out
}

/// A home with a valid two-step flow written by hand: scan (entry) routes to fix, fix routes to
/// complete or back to itself. The classic files stay in place. A new step must be reachable from
/// the entry at the moment it is added, so the CLI tests start from a flow that already has its
/// steps and edit inside it.
fn home_with_flow(name: &str) -> PathBuf {
    let home = init_home(name);
    run_ok(&home, &["agent", "add", "luna", "--model", "gpt-6-luna", "--account", "codex"]);
    std::fs::write(home.join("fix.md"), "Fix the unit.\n").unwrap();
    std::fs::write(
        home.join("roles.toml"),
        "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"luna\"]\n\n\
         [[role]]\nname = \"fix\"\nkind = \"work\"\nagents = [\"luna\"]\nprompt = \"fix.md\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join("pipeline.toml"),
        "[pipeline]\nname = \"start\"\nentry = [\"scan\"]\n\n\
         [[step]]\nname = \"scan\"\nrole = \"scan\"\nnext = { done = \"fix\", empty = \"complete\" }\n\n\
         [[step]]\nname = \"fix\"\nrole = \"fix\"\nnext = { pass = \"complete\", fail = \"fix\", escalate = \"hold:escalated\", hold = \"hold:held\" }\nmax_rounds = 2\n",
    )
    .unwrap();
    run_ok(&home, &["config", "check"]);
    home
}

#[test]
fn classic_default_pipeline_is_shown_with_its_steps() {
    let home = init_home("classic-show");
    let out = run_ok(&home, &["pipeline", "show"]);
    let text = stdout(&out);
    for step in ["fix", "review", "integrate"] {
        assert!(text.contains(step), "{text}");
    }
    assert!(text.contains("classic default"), "{text}");
    assert!(text.contains("(classic default pipeline: no roles.toml/pipeline.toml)"), "{text}");
    assert!(text.contains("[entry]"), "{text}");
    assert!(text.contains("[terminal]"), "{text}");

    let graph = stdout(&run_ok(&home, &["pipeline", "show", "--graph"]));
    assert!(graph.contains("fix --pass--> review"), "{graph}");
    assert!(graph.contains("terminal: integrate"), "{graph}");

    let mermaid = stdout(&run_ok(&home, &["pipeline", "show", "--mermaid"]));
    assert!(mermaid.starts_with("flowchart TD\n"), "{mermaid}");
    assert!(mermaid.contains("-->|pass|"), "{mermaid}");
}

#[test]
fn first_role_add_on_a_classic_home_materialises_the_classic_pair() {
    // The first role edit on a home with neither file writes the embedded classic pair to disk
    // and applies the edit on top (D-37). The new role is used by no step yet: a warning only.
    let home = init_home("first-role-materialises");
    run_ok(&home, &["agent", "add", "luna", "--model", "gpt-6-luna", "--account", "codex"]);
    let out = run_ok(&home, &["role", "add", "scan", "--kind", "scan", "--agent", "luna"]);
    assert!(stdout(&out).contains("first roles.toml and pipeline.toml"), "{}", stdout(&out));
    assert!(stderr(&out).contains("warning: no step uses role scan yet"), "{}", stderr(&out));

    let roles = read(&home, "roles.toml");
    assert!(roles.starts_with("# written by kads from the embedded classic pipeline on "), "{roles}");
    assert!(roles.contains("name = \"fix\"") && roles.contains("name = \"scan\""), "{roles}");
    let pipeline = read(&home, "pipeline.toml");
    assert!(pipeline.contains("name = \"classic\"") && pipeline.contains("[status_map]"), "{pipeline}");

    // The classic flow is unchanged: the same three steps, now read from disk.
    let list = stdout(&run_ok(&home, &["step", "list"]));
    for step in ["fix", "review", "integrate"] {
        assert!(list.lines().any(|l| l.starts_with(&format!("{step} "))), "{list}");
    }
    let show = stdout(&run_ok(&home, &["pipeline", "show"]));
    assert!(show.starts_with("pipeline classic v1"), "{show}");
    run_ok(&home, &["config", "check"]);

    // One config_change event per written file (the agent add above logged its own), each carrying
    // the summary that says why the classic pair appeared.
    let log = run_ok(&home, &["log", "--kind", "config_change", "--json"]);
    let events: Vec<Value> = stdout(&log).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let pair: Vec<&Value> = events.iter().filter(|e| e["data"]["file"] == "roles.toml" || e["data"]["file"] == "pipeline.toml").collect();
    assert_eq!(pair.len(), 2, "{events:?}");
    assert!(pair.iter().all(|e| e["summary"].as_str().unwrap_or("").contains("first roles.toml and pipeline.toml")), "{pair:?}");
}

#[test]
fn a_refused_first_edit_on_a_classic_home_writes_no_files() {
    // Removing the entry step is refused by the edit itself. The classic pair is written only when
    // the edit is valid, so the refusal leaves the home without roles.toml or pipeline.toml.
    let home = init_home("classic-refused");
    let out = kads(&home, &["step", "rm", "fix"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("step fix is still used by the pipeline entry"), "{}", stderr(&out));
    assert!(!home.join("roles.toml").exists());
    assert!(!home.join("pipeline.toml").exists());
    let show = stdout(&run_ok(&home, &["pipeline", "show"]));
    assert!(show.contains("classic default pipeline"), "{show}");
}

#[test]
fn an_untouched_materialised_classic_dispatches_byte_identically() {
    // Dispatch output on the embedded classic must not change when the files are written from it.
    // `pipeline set version=1` is a no-op edit that still materialises the pair.
    let home = init_home("plan-identity");
    let before = dispatch_output(&home, &["plan", "--json"]);
    let before_slots = dispatch_output(&home, &["slots", "--json"]);
    assert!(!before.is_empty() && !before_slots.is_empty());

    run_ok(&home, &["pipeline", "set", "version=1"]);
    assert!(home.join("roles.toml").exists() && home.join("pipeline.toml").exists());

    let after = dispatch_output(&home, &["plan", "--json"]);
    let after_slots = dispatch_output(&home, &["slots", "--json"]);
    assert_eq!(after, before, "plan --json changed after materialising the classic pair");
    assert_eq!(after_slots, before_slots, "slots --json changed after materialising the classic pair");
}

/// stdout of a dispatch read command at a fixed clock and fixed host resources, as the parity
/// gate runs them. Fails the test on a non-zero exit.
fn dispatch_output(home: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_kads"))
        .env("TZ", "UTC")
        .env("KADS_RESOURCES", "ram=64,disk=500,gaming=0")
        .arg("--home")
        .arg(home)
        .args(["--now", "2026-11-16T17:42:20Z"])
        .args(args)
        .output()
        .expect("run kads");
    assert_eq!(code(&out), 0, "kads {args:?} failed:\n{}{}", stdout(&out), stderr(&out));
    out.stdout
}

#[test]
fn steps_roles_and_pipeline_edit_through_the_cli_and_stay_valid() {
    let home = home_with_flow("grow");
    run_ok(&home, &["role", "add", "fix2", "--kind", "work", "--agent", "luna", "--prompt", "fix.md"]);
    run_ok(&home, &["role", "set", "fix", "needs.ram_gb=4.0"]);
    run_ok(&home, &["role", "clone", "fix", "fix-b"]);
    run_ok(&home, &["step", "set", "fix", "max_rounds=3"]);
    run_ok(&home, &["step", "set", "scan", "next.empty=fix"]);
    run_ok(&home, &["step", "move", "fix"]);
    run_ok(&home, &["pipeline", "set", "name=grown"]);
    run_ok(&home, &["config", "check"]);

    let list = stdout(&run_ok(&home, &["step", "list"]));
    let fix_line = list.lines().position(|l| l.starts_with("fix ")).unwrap();
    let scan_line = list.lines().position(|l| l.starts_with("scan ")).unwrap();
    assert!(fix_line < scan_line, "move put fix first:\n{list}");

    let roles = stdout(&run_ok(&home, &["role", "list"]));
    assert!(roles.contains("fix2") && roles.contains("fix-b"), "{roles}");
    let fix: Value = serde_json::from_str(&stdout(&run_ok(&home, &["role", "show", "fix"]))).unwrap();
    assert_eq!(fix["prompt"][0], "fix.md");
    assert_eq!(fix["needs"]["ram_gb"], 4.0);
    assert_eq!(fix["declared_outcomes"][0], "pass");

    let mermaid = stdout(&run_ok(&home, &["pipeline", "show", "--mermaid"]));
    assert!(mermaid.starts_with("flowchart TD"), "{mermaid}");
    assert!(mermaid.contains("scan (entry"), "{mermaid}");
    let graph = stdout(&run_ok(&home, &["pipeline", "show", "--graph"]));
    assert!(graph.contains("scan --empty--> fix"), "{graph}");
    assert!(graph.contains("fix --pass--> complete"), "{graph}");

    let log = run_ok(&home, &["log", "--kind", "config_change", "--json"]);
    let events: Vec<Value> = stdout(&log).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(events.len() >= 8, "{events:?}");
    assert!(events.iter().all(|e| e["actor"] == "operator"));
    assert!(events.iter().any(|e| e["data"]["file"] == "pipeline.toml"));
    assert!(events.iter().any(|e| e["data"]["file"] == "roles.toml"));
}

#[test]
fn step_add_from_routes_an_existing_outcome_into_the_new_step_in_one_edit() {
    // A second review between review and integrate, in one edit: review.accept now routes to
    // recheck, and recheck's own routes carry on to integrate. Without --from the new step would
    // be unreachable and refused.
    let home = init_home("step-from");
    let out = run_ok(
        &home,
        &[
            "step", "add", "recheck", "--role", "review", "--from", "review.accept",
            "--next", "accept=integrate", "--next", "rework=fix",
            "--next", "reject=hold:escalated", "--next", "escalate=hold:escalated",
        ],
    );
    assert!(
        stderr(&out).contains("warning: review.accept routed to integrate; now routes to recheck"),
        "{}",
        stderr(&out)
    );
    let graph = stdout(&run_ok(&home, &["pipeline", "show", "--graph"]));
    assert!(graph.contains("review --accept--> recheck"), "{graph}");
    assert!(graph.contains("recheck --accept--> integrate"), "{graph}");
    assert!(!graph.contains("review --accept--> integrate"), "{graph}");
    run_ok(&home, &["config", "check"]);
}

#[test]
fn step_add_from_refuses_an_unknown_step_or_outcome_and_writes_nothing() {
    let home = init_home("step-from-refused");
    let next = ["--next", "accept=integrate", "--next", "rework=fix", "--next", "reject=hold:escalated", "--next", "escalate=hold:escalated"];
    let add = |from: &str| {
        let mut args = vec!["step", "add", "recheck", "--role", "review", "--from", from];
        args.extend(next);
        kads(&home, &args)
    };

    let out = add("nosuch.accept");
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("no step named nosuch"), "{}", stderr(&out));

    // The review role declares accept, rework, reject and escalate; bogus is not one of them.
    let out = add("review.bogus");
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("bogus"), "{}", stderr(&out));

    let out = add("review");
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("bad --from 'review': expected step.outcome"), "{}", stderr(&out));

    // Every refusal leaves the classic default in force, with no file written.
    assert!(!home.join("roles.toml").exists());
    assert!(!home.join("pipeline.toml").exists());
}

#[test]
fn an_invalid_edit_exits_1_and_leaves_the_files_byte_identical() {
    let home = home_with_flow("invalid-edit");
    let before: Vec<String> = ["roles.toml", "pipeline.toml", "agents.toml"].iter().map(|f| read(&home, f)).collect();

    // A step pointing at a role that does not exist.
    let out = kads(&home, &["step", "add", "bad", "--role", "nosuch"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("nosuch"), "{}", stderr(&out));

    // A route to a step that does not exist.
    let out = kads(&home, &["step", "set", "scan", "next.done=nowhere"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("nowhere"), "{}", stderr(&out));

    // A prompt file that is not in the config directory.
    let out = kads(&home, &["role", "add", "fix3", "--kind", "work", "--agent", "luna", "--prompt", "missing.md"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));

    // A new step nothing routes into is unreachable from the entry.
    let out = kads(&home, &["step", "add", "stray", "--role", "scan"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));

    let after: Vec<String> = ["roles.toml", "pipeline.toml", "agents.toml"].iter().map(|f| read(&home, f)).collect();
    assert_eq!(after, before);
}

#[test]
fn removals_are_refused_while_something_still_names_the_step_or_role() {
    let home = home_with_flow("refusals");
    let before: Vec<String> = ["roles.toml", "pipeline.toml"].iter().map(|f| read(&home, f)).collect();

    // scan is the entry step: it cannot go.
    let out = kads(&home, &["step", "rm", "scan"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("still used by"), "{}", stderr(&out));

    // scan routes into fix, so fix cannot go.
    let out = kads(&home, &["step", "rm", "fix"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));

    // scan's step runs the scan role: the role cannot go either.
    let out = kads(&home, &["role", "rm", "scan"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));

    let after: Vec<String> = ["roles.toml", "pipeline.toml"].iter().map(|f| read(&home, f)).collect();
    assert_eq!(after, before);
}

#[test]
fn agent_show_expands_a_pairing_into_a_lead_with_a_partner() {
    let home = init_home("agent-show");
    let out = run_ok(&home, &["agent", "show", "pairing:opus-deepseek"]);
    let agent: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(agent["name"], "pairing:opus-deepseek");
    assert_eq!(agent["runner"]["model"], "claude-opus-5-5");
    assert_eq!(agent["subagent"][0]["name"], "partner");
    assert_eq!(agent["subagent"][0]["runner"]["model"], "opencode-go/deepseek-v4.1-flash");

    let lane = run_ok(&home, &["agent", "show", "lane:duet-features"]);
    let lane_agent: Value = serde_json::from_str(&stdout(&lane)).unwrap();
    assert_eq!(lane_agent["subagent"][0]["name"], "partner");

    let missing = kads(&home, &["agent", "show", "nobody"]);
    assert_eq!(code(&missing), 1);
}

#[test]
fn agent_edits_add_clone_set_and_remove() {
    let home = init_home("agent-edits");
    run_ok(&home, &["agent", "add", "opus", "--model", "claude-opus-5-5", "--effort", "high", "--account", "personal"]);
    run_ok(&home, &["agent", "clone", "opus", "opus2"]);
    run_ok(&home, &["agent", "set", "opus2", "runner.effort=\"low\""]);
    let shown: Value = serde_json::from_str(&stdout(&run_ok(&home, &["agent", "show", "opus2"]))).unwrap();
    assert_eq!(shown["runner"]["effort"], "low");
    assert_eq!(shown["account"], "personal");
    let first: Value = serde_json::from_str(&stdout(&run_ok(&home, &["agent", "show", "opus"]))).unwrap();
    assert_eq!(first["runner"]["effort"], "high", "source untouched");
    run_ok(&home, &["agent", "rm", "opus2"]);
    assert!(!stdout(&run_ok(&home, &["agent", "list"])).contains("opus2"));
    // A pairing and a model together is refused by the argument parser.
    let both = kads(&home, &["agent", "add", "x", "--model", "m", "--pairing", "opus-haiku"]);
    assert_eq!(code(&both), 2, "{}", stderr(&both));
}

#[test]
fn config_check_explain_legacy_lists_each_lane_with_its_steps() {
    let home = init_home("explain-legacy");
    let out = run_ok(&home, &["config", "check", "--explain-legacy"]);
    let text = stdout(&out);
    assert!(text.contains("config ok ("), "{text}");
    let line = text
        .lines()
        .find(|l| l.starts_with("lane duet-features:"))
        .unwrap_or_else(|| panic!("no duet-features line in:\n{text}"));
    assert!(line.contains("legacy role=fix kind=feature"), "{line}");
    assert!(line.contains("→ serves roles [fix], steps [fix]"), "{line}");
    assert!(line.contains("agent lane:duet-features"), "{line}");
}

#[test]
fn config_schema_writes_one_parseable_file_per_config_file() {
    let dir = scratch("schema-out").join("schemas");
    let out = kads(Path::new(env!("CARGO_TARGET_TMPDIR")), &["config", "schema", "--out", dir.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 14, "{names:?}");
    assert!(names.contains(&"lanes.schema.json".to_string()), "{names:?}");
    assert!(names.contains(&"sandboxes.schema.json".to_string()), "{names:?}");
    for name in &names {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        let schema: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(schema["additionalProperties"], false, "{name}");
    }

    let one = kads(Path::new(env!("CARGO_TARGET_TMPDIR")), &["config", "schema", "--file", "roles.toml"]);
    assert_eq!(code(&one), 0);
    let schema: Value = serde_json::from_str(&stdout(&one)).unwrap();
    assert_eq!(schema["title"], "roles.toml");

    let bad = kads(Path::new(env!("CARGO_TARGET_TMPDIR")), &["config", "schema", "--file", "nope.toml"]);
    assert_eq!(code(&bad), 1);
}

#[test]
fn role_add_human_writes_a_valid_human_role_and_refuses_an_agent_or_an_engine() {
    let home = home_with_flow("role-add-human");
    run_ok(&home, &["role", "add", "ask", "--kind", "human"]);
    run_ok(&home, &["config", "check"]);
    let roles = read(&home, "roles.toml");
    let block = roles.split("[[role]]").find(|b| b.contains("name = \"ask\"")).expect("ask role written");
    assert!(block.contains("kind = \"human\""), "{block}");
    assert!(block.contains("engine = \"\""), "a human role names no engine: {block}");
    assert!(!block.contains("agents"), "a human role has no agents: {block}");

    let before = read(&home, "roles.toml");
    let agent = kads(&home, &["role", "add", "ask2", "--kind", "human", "--agent", "luna"]);
    assert_ne!(code(&agent), 0, "{}", stdout(&agent));
    assert!(stderr(&agent).contains("takes no agent"), "{}", stderr(&agent));
    let engine = kads(&home, &["role", "add", "ask3", "--kind", "human", "--engine", "internal:negctl"]);
    assert_ne!(code(&engine), 0);
    assert!(stderr(&engine).contains("no engine or command"), "{}", stderr(&engine));
    assert_eq!(read(&home, "roles.toml"), before, "a refused add writes nothing");
}

#[test]
fn role_add_takes_an_engine_and_a_command_and_stays_valid() {
    let home = home_with_flow("role-add-engine");
    run_ok(&home, &["role", "add", "gate", "--kind", "check", "--engine", "internal:negctl"]);
    run_ok(&home, &["role", "add", "lint", "--kind", "check", "--command", "./scripts/lint.sh", "--fast"]);
    run_ok(&home, &["config", "check"]);

    let roles = read(&home, "roles.toml");
    assert!(roles.contains("engine = \"internal:negctl\""), "{roles}");
    assert!(roles.contains("command = [\"./scripts/lint.sh\", \"--fast\"]"), "{roles}");
    let lint: Value = serde_json::from_str(&stdout(&run_ok(&home, &["role", "show", "lint"]))).unwrap();
    assert_eq!(lint["engine"], "command");
    assert_eq!(lint["command"][1], "--fast");
    let gate: Value = serde_json::from_str(&stdout(&run_ok(&home, &["role", "show", "gate"]))).unwrap();
    assert_eq!(gate["engine"], "internal:negctl");

    // A command needs the command engine: an explicit engine other than `command` is refused.
    let clash = kads(&home, &["role", "add", "bad", "--kind", "check", "--engine", "internal:negctl", "--command", "x"]);
    assert_ne!(code(&clash), 0);
    assert!(stderr(&clash).contains("--command needs engine command"), "{}", stderr(&clash));
}

#[test]
fn role_show_and_list_report_the_outcomes_the_output_schema_declares() {
    let home = home_with_flow("role-outcomes");
    std::fs::write(
        home.join("fix-outcome.json"),
        r#"{"type":"object","properties":{"outcome":{"type":"string","enum":["ship","hold"]}},"required":["outcome"]}"#,
    )
    .unwrap();
    std::fs::write(
        home.join("roles.toml"),
        "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"luna\"]\n\n\
         [[role]]\nname = \"fix\"\nkind = \"work\"\nagents = [\"luna\"]\nprompt = \"fix.md\"\noutput = \"fix-outcome.json\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join("pipeline.toml"),
        "[pipeline]\nname = \"start\"\nentry = [\"scan\"]\n\n\
         [[step]]\nname = \"scan\"\nrole = \"scan\"\nnext = { done = \"fix\", empty = \"complete\" }\n\n\
         [[step]]\nname = \"fix\"\nrole = \"fix\"\nnext = { ship = \"complete\", hold = \"hold:held\" }\nmax_rounds = 2\n",
    )
    .unwrap();
    // Validation reads the schema's enum, so this passes only if it and the show/list agree.
    run_ok(&home, &["config", "check"]);

    let fix: Value = serde_json::from_str(&stdout(&run_ok(&home, &["role", "show", "fix"]))).unwrap();
    assert_eq!(fix["declared_outcomes"], serde_json::json!(["ship", "hold"]), "{fix}");
    let list = stdout(&run_ok(&home, &["role", "list"]));
    let fix_line = list.lines().find(|l| l.starts_with("fix")).expect("fix row");
    assert!(fix_line.contains("ship,hold"), "{list}");
    assert!(!fix_line.contains("pass"), "the kind default is not shown: {list}");
}
