//! `kads sim` end to end, through the binary. Every session is scripted on the fake adapter: no
//! model is called and nothing leaves the machine. Scratch directories live under `target/tmp`.
//!
//! The scenario tests that finish a whole unit (the happy path, the reviewer2 variant and the task
//! card) assert the design's expectations as written. They are not weakened to match what the
//! engine does today; a red one is a real gap, reported with its trace.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const EXAMPLE: &str = "../../examples/pipelines/code-review";

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(EXAMPLE)
}

fn scenario(name: &str) -> PathBuf {
    example().join("scenarios").join(name)
}

/// A scratch directory under `target/tmp` of this workspace (never the system temp dir).
fn scratch() -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn kads(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .env("KADS_BIN", env!("CARGO_BIN_EXE_kads"))
        .args(args)
        .output()
        .expect("run kads")
}

fn sim(dir: &Path, scenario: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["sim", dir.to_str().unwrap(), "--scenario", scenario.to_str().unwrap()];
    args.extend_from_slice(extra);
    kads(&args)
}

/// Write a scenario file in `dir`.
fn write_scenario(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("scenario.toml");
    fs::write(&path, body).unwrap();
    path
}

/// Copy a directory tree (the instance) to `to`.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// The unit id a finished `kads sim` printed: "sim unit <id> after <n> ticks".
fn sim_unit(stdout: &str) -> String {
    let line = stdout
        .lines()
        .find(|l| l.starts_with("sim unit "))
        .unwrap_or_else(|| panic!("no 'sim unit' line in:\n{stdout}"));
    line.split_whitespace().nth(2).expect("unit id").to_string()
}

/// The `home:` line of a kept simulation.
fn kept_home(stdout: &str) -> PathBuf {
    let line = stdout
        .lines()
        .find(|l| l.starts_with("home: "))
        .unwrap_or_else(|| panic!("no 'home:' line in:\n{stdout}"));
    PathBuf::from(line.trim_start_matches("home: "))
}

fn tail(stdout: &str, lines: usize) -> String {
    let all: Vec<&str> = stdout.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

const MINIMAL: &str = r#"
[sim]
submit = { kind = "code-review", target = "src/" }
max_ticks = 5

[[agents.luna-scanner.steps]]
lines = ["scan: nothing to report"]
report = '{"findings": []}'

[expect]
parent_state = "done"
children = 0
max_ticks_used = 5
"#;

#[test]
fn a_minimal_scenario_passes_and_prints_its_trace() {
    let dir = scratch();
    let file = write_scenario(dir.path(), MINIMAL);
    let out = sim(&example(), &file, &[]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{}", text(&out.stderr));
    assert!(stdout.contains("TRACE t01 "), "{stdout}");
    assert!(stdout.contains(" scan scan luna-scanner -> empty"), "{stdout}");
    assert!(stdout.contains("EXPECT ok parent_state"), "{stdout}");
    assert!(stdout.lines().any(|l| l == "sim: ok"), "{stdout}");
}

#[test]
fn a_failed_expectation_prints_the_failure_and_exits_one() {
    let dir = scratch();
    let file = write_scenario(dir.path(), &MINIMAL.replace("children = 0", "children = 2"));
    let out = sim(&example(), &file, &[]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert!(stdout.contains("EXPECT FAILED children: want 2, got 0"), "{stdout}");
    assert!(stdout.lines().any(|l| l.starts_with("sim: FAILED")), "{stdout}");
}

#[test]
fn a_script_for_an_agent_the_instance_does_not_declare_is_refused() {
    let dir = scratch();
    let file = write_scenario(
        dir.path(),
        &MINIMAL.replace("[[agents.luna-scanner.steps]]", "[[agents.nobody.steps]]\nlines = []\n\n[[agents.luna-scanner.steps]]"),
    );
    let out = sim(&example(), &file, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("nobody"), "stderr:\n{}", text(&out.stderr));
}

#[test]
fn a_simulation_leaves_the_instance_directory_as_it_was() {
    let dir = scratch();
    let instance = dir.path().join("instance");
    copy_tree(&example(), &instance);
    let before = fs::read(instance.join("providers.toml")).unwrap();
    let file = write_scenario(dir.path(), MINIMAL);
    let out = sim(&instance, &file, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    assert_eq!(fs::read(instance.join("providers.toml")).unwrap(), before);
    assert!(!instance.join("state").exists(), "the instance got a state directory");
    assert!(!instance.join("worktrees").exists());
}

/// The happy path (DESIGN-ROLES §0, §13 item 1): a rejected-then-fixed round, an invalid decision
/// that falls back, a subagent call, and the parent completing after both children.
#[test]
fn the_happy_path_completes_with_a_rejected_then_fixed_round_and_a_fallback() {
    let out = sim(&example(), &scenario("happy-path.toml"), &[]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "sim did not complete. Last lines:\n{}", tail(&stdout, 40));

    let trace: Vec<&str> = stdout.lines().filter(|l| l.starts_with("TRACE ")).collect();
    for role in ["scan", "triage", "fix", "review", "integrate", "supervise"] {
        assert!(trace.iter().any(|l| l.split_whitespace().any(|w| w == role)), "no {role} in the trace");
    }
    let reject = trace
        .iter()
        .position(|l| l.contains(" review ") && l.ends_with("-> reject"))
        .expect("a review rejects");
    let unit = trace[reject].split_whitespace().nth(2).unwrap().to_string();
    assert!(
        trace[reject + 1..]
            .iter()
            .any(|l| l.split_whitespace().nth(2) == Some(unit.as_str()) && l.contains(" review ") && l.ends_with("-> accept")),
        "the rejected unit {unit} is never accepted:\n{stdout}"
    );
    assert!(stdout.lines().any(|l| l.starts_with("FALLBACK ")), "no decision fallback:\n{stdout}");
}

/// Acceptance item 3: a reviewer added with kads commands runs with no Rust change. The reviewer
/// accepts every fix, so the scripts are order-free: every review of either reviewer accepts.
const REVIEWER2: &str = r#"
[sim]
submit = { kind = "code-review", target = "src/" }
max_ticks = 60

[[agents.luna-scanner.steps]]
lines = ["scan: two findings"]
report = '{"findings": [{"title": "a", "file": "src/lib.txt", "line": 1, "what": "x", "severity": "low", "confidence": "high"}, {"title": "b", "file": "tests/README.txt", "line": 1, "what": "y", "severity": "low", "confidence": "high"}]}'

[[agents.clef.steps]]
lines = ["decide: first"]
report = '{"items": [{"id": "child-404", "difficulty": 0.3, "tier": "bug-easy", "priority": 1, "duplicate_of": null, "rationale": "x"}], "merge": []}'

[[agents.clef.steps]]
lines = ["decide: retry"]
report = '{"items": [{"id": "child-404", "difficulty": 0.3, "tier": "bug-easy", "priority": 1, "duplicate_of": null, "rationale": "x"}], "merge": []}'

[[agents.opus-deepseek-duet.steps]]
lines = ["fix child 1"]
files = [["src/lib.txt", "pub fn lib() -> u32 { 1 }\n"]]
commit_message = "fix child 1"
report = '{"outcome": "pass", "summary": "fixed"}'

[[agents.opus-deepseek-duet.steps]]
lines = ["fix child 2"]
files = [["tests/README.txt", "tests: unit checks\n"]]
commit_message = "fix child 2"
report = '{"outcome": "pass", "summary": "fixed"}'

[[agents.luna-reviewer.steps]]
lines = ["review 1"]
report = '{"outcome": "accept", "summary": "fine", "blocking": []}'

[[agents.luna-reviewer.steps]]
lines = ["review 2"]
report = '{"outcome": "accept", "summary": "fine", "blocking": []}'

[[agents.luna-reviewer.steps]]
lines = ["review 3"]
report = '{"outcome": "accept", "summary": "fine", "blocking": []}'

[[agents.luna-reviewer.steps]]
lines = ["review 4"]
report = '{"outcome": "accept", "summary": "fine", "blocking": []}'

[[agents.sonnet-deepseek.steps]]
lines = ["integrate 1"]
files = [["src/merged-1.txt", "1\n"]]
commit_message = "integrate 1"
report = '{"outcome": "pass", "summary": "merged", "commits": []}'

[[agents.sonnet-deepseek.steps]]
lines = ["integrate 2"]
files = [["src/merged-2.txt", "2\n"]]
commit_message = "integrate 2"
report = '{"outcome": "pass", "summary": "merged", "commits": []}'

[[agents.sol-supervisor.steps]]
lines = ["supervise 1"]
report = '{"outcome": "done", "summary": "ok"}'

[[agents.sol-supervisor.steps]]
lines = ["supervise 2"]
report = '{"outcome": "done", "summary": "ok"}'

[[agents.sol-supervisor.steps]]
lines = ["supervise parent"]
report = '{"outcome": "done", "summary": "ok"}'

[expect]
parent_state = "done"
children = 2
children_complete = 2

[expect.min_runs]
reviewer2 = 2
"#;

#[test]
fn a_second_reviewer_added_with_kads_commands_runs_after_the_review() {
    let dir = scratch();
    let instance = dir.path().join("instance");
    copy_tree(&example(), &instance);
    let home = instance.to_str().unwrap();

    let out = kads(&["--home", home, "role", "add", "reviewer2", "--kind", "review", "--agent", "luna-reviewer"]);
    assert_eq!(out.status.code(), Some(0), "role add: {}{}", text(&out.stdout), text(&out.stderr));
    let out = kads(&[
        "--home",
        home,
        "step",
        "add",
        "review2",
        "--role",
        "reviewer2",
        "--from",
        "review.accept",
        "--next",
        "accept=integrate",
        "--next",
        "reject=fix",
        "--next",
        "rework=fix",
        "--next",
        "escalate=hold:needs-human",
    ]);
    assert_eq!(out.status.code(), Some(0), "step add: {}{}", text(&out.stdout), text(&out.stderr));
    let out = kads(&["--home", home, "lane", "set", "review-lane", "roles=[\"review\",\"reviewer2\"]"]);
    assert_eq!(out.status.code(), Some(0), "lane set: {}{}", text(&out.stdout), text(&out.stderr));

    let file = write_scenario(dir.path(), REVIEWER2);
    let out = sim(&instance, &file, &[]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "sim did not complete. Last lines:\n{}", tail(&stdout, 40));
    assert!(
        stdout.lines().any(|l| l.starts_with("TRACE ") && l.split_whitespace().any(|w| w == "reviewer2")),
        "reviewer2 never ran:\n{stdout}"
    );
}

/// Acceptance item 9: `kads task <parent> --md` on a unit that went scan to complete reads as a card.
#[test]
fn a_completed_happy_path_has_a_task_card_with_its_timeline_and_children() {
    let out = sim(&example(), &scenario("happy-path.toml"), &["--keep"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "sim did not complete. Last lines:\n{}", tail(&stdout, 40));
    let parent = sim_unit(&stdout);
    let home = kept_home(&stdout);

    let card = kads(&["--home", home.to_str().unwrap(), "task", parent.as_str(), "--md"]);
    let card_text = text(&card.stdout);
    assert_eq!(card.status.code(), Some(0), "{}", text(&card.stderr));
    assert!(card_text.starts_with("# "), "{card_text}");
    assert!(card_text.contains("scan") && card_text.contains("complete"), "{card_text}");
    assert!(card_text.contains(&format!("{parent}.1")) && card_text.contains(&format!("{parent}.2")), "{card_text}");
    let _ = fs::remove_dir_all(home.parent().unwrap());
}

/// Every shipped pipeline passes every scenario it ships (DESIGN-ROLES §10.2): each directory under
/// examples/pipelines with a repo.toml, against each scenarios/*.toml in it, exit 0.
#[test]
fn every_shipped_pipeline_passes_every_scenario() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines");
    let mut pipelines: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("repo.toml").is_file())
        .collect();
    pipelines.sort();
    let names: Vec<String> = pipelines.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.iter().any(|n| n == "code-review") && names.iter().any(|n| n == "minimal"), "{names:?}");

    let mut ran = 0;
    for dir in &pipelines {
        let mut scenarios: Vec<PathBuf> = fs::read_dir(dir.join("scenarios"))
            .unwrap_or_else(|_| panic!("{} has no scenarios/ directory", dir.display()))
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        scenarios.sort();
        assert!(!scenarios.is_empty(), "{} has no scenarios/*.toml", dir.display());
        for scenario in scenarios {
            let out = sim(dir, &scenario, &[]);
            assert!(
                out.status.success(),
                "{} against {} exited {:?}:\n{}",
                dir.display(),
                scenario.display(),
                out.status.code(),
                tail(&text(&out.stdout), 40)
            );
            ran += 1;
        }
    }
    assert!(ran >= 3, "only {ran} scenario(s) ran");
}

/// The not-an-attempt and invalid-output expectations fail when the counts are short.
#[test]
fn short_not_attempt_and_invalid_output_counts_fail_the_scenario() {
    let body = fs::read_to_string(scenario("limits-and-timeouts.toml")).unwrap();
    for (from, to, want) in [
        ("fix = 1\nreview = 1\n", "fix = 3\nreview = 1\n", "EXPECT FAILED not_attempt_runs.fix"),
        ("invalid_outputs = 2\n", "invalid_outputs = 3\n", "EXPECT FAILED invalid_outputs"),
    ] {
        let edited = body.replacen(from, to, 1);
        assert_ne!(edited, body, "the scenario has no '{from}' to edit");
        let dir = scratch();
        let file = write_scenario(dir.path(), &edited);
        let out = sim(&example(), &file, &[]);
        let stdout = text(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{stdout}");
        assert!(stdout.contains(want), "{stdout}");
    }
}

/// D-97: the minimal pipeline with its bound flow. The same scenario (a rework cycle) runs with the
/// flow off, in shadow and on; every run ends with the unit done, and the flow compared its
/// decisions and never disagreed.
#[test]
fn the_minimal_flow_gives_the_same_result_in_every_drive_mode_and_never_disagrees() {
    let minimal = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines/minimal");
    for mode in ["off", "shadow", "on"] {
        let tmp = scratch();
        let dir = tmp.path().join("inst");
        copy_tree(&minimal, &dir);
        let flows = dir.join("flows.toml");
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/flows/minimal-bound.toml")).unwrap().replace("drive = \"shadow\"", &format!("drive = \"{mode}\""));
        fs::write(&flows, text).unwrap();
        let out = sim(&dir, &dir.join("scenarios/basic.toml"), &["--keep"]);
        let stdout = text_of(&out);
        assert!(out.status.success(), "drive = {mode}: {stdout}");
        if mode == "off" {
            continue;
        }
        let home = stdout.lines().find_map(|l| l.strip_prefix("home: ")).expect("home line").trim().to_string();
        let status = kads(&["--home", &home, "flow", "status"]);
        let s = text_of(&status);
        assert!(s.contains("disagreements: 0; faults: 0"), "drive = {mode}: {s}");
        assert!(!s.contains("compared since start: 0"), "{s}");
        assert!(s.contains("every real unit maps to a flow state"), "{s}");
    }
}

fn text_of(o: &Output) -> String {
    format!("{}{}", text(&o.stdout), text(&o.stderr))
}
