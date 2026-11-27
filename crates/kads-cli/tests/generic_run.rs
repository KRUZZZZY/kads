//! `kads run --once` on a non-classic pipeline (roles.toml, pipeline.toml, agents.toml): a
//! submitted unit's scan step runs through the generic runner on a fake provider, and its findings
//! become children waiting at the fixer step. No model is called and no network is used.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kads_core::model::StepState;
use kads_store::Store;
use serde_json::{json, Value};

const T0: &str = "2026-11-16T12:00:00Z";
const T1: &str = "2026-11-16T12:00:05Z";

const ROLES: &str = r#"
[[role]]
name = "scan"
kind = "scan"
agents = ["agent-a"]
prompt = "prompts/scan.md"
output = "schemas/findings.json"
output_to = "findings"

[[role]]
name = "fixer"
kind = "work"
agents = ["agent-a"]
prompt = "prompts/fixer.md"
checks = []
"#;

const PIPELINE: &str = r#"
[pipeline]
name = "agent-flow"
version = 1
entry = ["scan"]

[[trigger]]
on = "manual"
submit = { kind = "code-review", target = "{arg}" }

[[step]]
name = "scan"
role = "scan"
next = { done = "fixer", empty = "complete" }

[[step]]
name = "fixer"
role = "fixer"
next = { pass = "complete", fail = "fixer", "*" = "hold:fixer-stuck" }
max_rounds = 3
"#;

const AGENTS: &str = r#"[[agent]]
name = "agent-a"
runner = { model = "fake-m" }
unsandboxed = true
"#;

const LANES: &str = r#"[[lane]]
name = "scanner"
kind = "any"
role = "fix"
roles = ["scan"]
runner = { model = "fake-m" }
max_pct = 1.0
"#;

const FINDINGS_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["findings"],
  "properties": {"findings": {"type": "array", "items": {"type": "object", "required": ["title"]}}}
}"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    fake: PathBuf,
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    let fake = root.join("fake.json");
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(root.join("worktrees")).unwrap();
    fs::create_dir_all(&home).unwrap();

    write(
        &home.join("repo.toml"),
        &format!(
            r#"[repo]
name = "fixture"
path = "{}"
base_branch = "main"
fix_base = "main"
worktree_root = "{}"

[report]
dir = "reports"

[negctl]
product_globs = ["src/**"]
test_globs = ["tests/**"]
test_command = ""

[resources]
network_gate = false
ram_floor_gb = 0.0
disk_floor_gb = 0.0
btrfs_metadata_floor_gb = 0.0
btrfs_unallocated_floor_gb = 0.0
"#,
            repo.display(),
            root.join("worktrees").display()
        ),
    );
    write(
        &home.join("providers.toml"),
        &format!(
            "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = \"{}\" }}\n\n\
             [[model]]\nid = \"fake-m\"\nprovider = \"fakep\"\nslots = 2\n",
            fake.display()
        ),
    );
    write(&home.join("agents.toml"), AGENTS);
    write(&home.join("roles.toml"), ROLES);
    write(&home.join("pipeline.toml"), PIPELINE);
    write(&home.join("lanes.toml"), LANES);
    write(&home.join("schemas/findings.json"), FINDINGS_SCHEMA);
    write(&home.join("prompts/scan.md"), "Scan {{ unit.id }}.\n");
    write(&home.join("prompts/fixer.md"), "Fix {{ unit.title }}.\n");
    write(&home.join("schedule.toml"), "[[job]]\nname = \"dispatch\"\ntask = \"dispatch\"\nevery = \"1s\"\n");
    write(&home.join("policy.toml"), "[global]\ntick = \"1s\"\n");
    Fixture { _tmp: tmp, home, fake }
}

fn kads(home: &Path, now: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
    cmd.arg("--home").arg(home);
    if let Some(now) = now {
        cmd.arg("--now").arg(now);
    }
    cmd.args(args).output().expect("run kads")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn store(home: &Path) -> Store {
    Store::open(&home.join("state").join("kads.db")).expect("open store")
}

fn usage() -> Value {
    json!({"requests": 1, "input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "peak_ctx": 0, "cost_usd": 0.0})
}

fn scan_step(report: &str) -> Value {
    json!({
        "lines": ["fake scan"], "rc": 0, "delay_ms": 0, "outcome": null, "until": null,
        "files": [], "commit_message": null, "report": report, "identity": null,
        "usage": usage(), "session_id": null
    })
}

#[test]
fn run_once_scans_a_submitted_unit_and_fans_its_findings_out_to_the_fixer() {
    let fx = fixture();
    write(
        &fx.fake,
        &serde_json::to_string_pretty(&vec![scan_step(
            r#"Found two.
```json
{"findings": [{"title": "null check"}, {"title": "off by one"}]}
```"#,
        )])
        .unwrap(),
    );

    let out = kads(&fx.home, Some(T0), &["submit", "code-review", "src/lib.rs"]);
    assert_eq!(out.status.code(), Some(0), "submit: {}{}", text(&out.stdout), text(&out.stderr));
    let parent = text(&out.stdout).trim().to_string();
    assert!(parent.starts_with("code-review-"), "{parent}");

    let out = kads(&fx.home, Some(T1), &["run", "--once"]);
    assert_eq!(out.status.code(), Some(0), "run: {}{}", text(&out.stdout), text(&out.stderr));

    let store = store(&fx.home);
    let children = store.children_of(&parent).unwrap();
    assert_eq!(children.len(), 2, "{children:?}");
    for child in &children {
        assert_eq!(child.step.as_deref(), Some("fixer"), "{}", child.id);
        assert_eq!(child.state, Some(StepState::Waiting), "{}", child.id);
        assert_eq!(child.parent.as_deref(), Some(parent.as_str()));
    }

    let unit = store.get_unit(&parent).unwrap().expect("parent exists");
    assert_eq!((unit.step.as_deref(), unit.state), (Some("scan"), Some(StepState::Waiting)));
    assert_eq!(unit.data["join"], json!(true));

    let run_dir = fx.home.join("state").join("runs").join(&parent).join("01-scan");
    let record: Value = serde_json::from_str(&fs::read_to_string(run_dir.join("record.json")).unwrap()).unwrap();
    assert_eq!(record["state"], json!("done"), "{record}");
    assert_eq!(record["outcome"], json!("done"), "{record}");
}
