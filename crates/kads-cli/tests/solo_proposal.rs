//! The 2026-11-22 solo-driver proposal (spec/instance-proposals/2026-11-22-solo) on the shipped Zene
//! instance: it loads, its lanes get the runner they should, and the command lines their sessions run.
//! No model is called: the driver's runner is replaced by a recorder after `solo_runner` wrapped it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kads_adapters::adapter::Adapter;
use kads_adapters::{AdapterError, Caps, CancelToken, ClaudeAdapter, SessionRequest, SessionResult};
use kads_cli::runners::{account_spec, solo_runner};
use kads_core::config::ConfigSet;
use kads_core::model::LaneRole;
use kads_job::run::SessionRunner;
use serde_json::Value;

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "state" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &to.join(&name));
        } else {
            fs::copy(&path, to.join(&name)).unwrap();
        }
    }
}

/// The shipped instance with the proposal's files laid over it.
fn proposal_instance(dir: &Path) -> ConfigSet {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    copy_dir(&root.join("instances/zene"), dir);
    copy_dir(&root.join("spec/instance-proposals/2026-11-22-solo"), dir);
    ConfigSet::load(dir).unwrap_or_else(|e| panic!("the proposal does not load: {e:#?}"))
}

#[derive(Default, Clone)]
struct Recorder(Arc<Mutex<Option<SessionRequest>>>);

impl SessionRunner for Recorder {
    fn run(&self, req: &SessionRequest, _cancel: &CancelToken) -> Result<SessionResult, AdapterError> {
        *self.0.lock().unwrap() = Some(req.clone());
        Err(AdapterError::Other("recorded".into()))
    }

    fn name(&self) -> String {
        "recorder".into()
    }
}

fn request(cfg: &ConfigSet, lane: &str, model: &str, run_dir: PathBuf) -> SessionRequest {
    let l = cfg.lane(lane).unwrap();
    SessionRequest {
        unit: "4919".into(),
        lane: lane.into(),
        role: LaneRole::Fix,
        purpose: "implementation".into(),
        model: model.into(),
        effort: l.runner.as_ref().and_then(|r| r.effort),
        prompt: "the brief".into(),
        cwd: PathBuf::from("/work/wt"),
        run_dir,
        write: true,
        resume: None,
        account: l.account.as_deref().and_then(|a| account_spec(cfg, a)),
        caps: Caps::default(),
        env: BTreeMap::new(),
        command: cfg.model_provider(model).unwrap().command.clone(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

/// The argv the adapter builds for the request the solo runner handed its driver.
fn recorded(cfg: &ConfigSet, lane: &str, model: &str, run_dir: PathBuf) -> SessionRequest {
    let rec = Recorder::default();
    let solo = solo_runner(cfg, cfg.lane(lane).unwrap(), Box::new(rec.clone())).unwrap();
    let _ = solo.run(&request(cfg, lane, model, run_dir), &CancelToken::default());
    let got = rec.0.lock().unwrap().clone();
    got.expect("the driver ran")
}

#[test]
fn the_proposal_loads_and_its_claude_driver_runs_with_agents_and_the_builtins_denied() {
    let tmp = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let home = tmp.path().join("h");
    let cfg = proposal_instance(&home);
    for name in ["solo-top-opus", "solo-mid-sonnet", "solo-low-deepseek", "solo-ci-opus", "solo-port-sonnet"] {
        let lane = cfg.lane(name).unwrap();
        assert!(lane.enabled, "{name}");
        assert!(!lane.subagent.is_empty(), "{name}");
    }
    assert!(cfg.lanes.lane.iter().filter(|l| l.name.starts_with("duet-")).all(|l| !l.enabled), "every duet lane is off");
    // D-125: the lane strength is the driver's at its effort.
    let s = |n: &str| cfg.lane_strength(cfg.lane(n).unwrap());
    assert_eq!((s("solo-top-opus"), s("solo-mid-sonnet"), s("solo-low-deepseek")), (Some(48.0), Some(42.0), Some(33.0)));

    let req = recorded(&cfg, "solo-top-opus", "claude-opus-5-5", tmp.path().join("r1"));
    let spec = ClaudeAdapter::default().command(&req);
    let argv = std::iter::once(spec.program.clone()).chain(spec.args.iter().cloned()).collect::<Vec<_>>();
    println!("claude argv: {}", argv.join(" "));
    assert!(spec.args.windows(2).any(|w| w[0] == "--agents" && w[1].ends_with("/r1/agents.json")), "{argv:?}");
    assert!(spec.args.windows(2).any(|w| w[0] == "--tools" && w[1] == "Read,Edit,Write,Bash,Grep,Glob,WebSearch,WebFetch,Agent"), "{argv:?}");
    assert!(spec.args.iter().any(|a| a.starts_with("--disallowedTools=Agent(claude),")), "{argv:?}");
    assert!(!spec.args.contains(&"--safe-mode".to_string()), "--safe-mode drops --agents: {argv:?}");
    assert!(spec.args.windows(2).any(|w| w[0] == "--setting-sources" && w[1].is_empty()), "no setting files: {argv:?}");
    assert!(!spec.args.iter().any(|a| a == "local"), "{argv:?}");
    assert!(spec.args.windows(2).any(|w| w[0] == "--settings" && w[1].ends_with("/r1/solo-settings.json")), "{argv:?}");
    assert!(spec.args.windows(2).any(|w| w[0] == "--max-budget-usd" && w[1] == "60"), "Opus cost cap: {argv:?}");
    assert!(req.env.contains_key("KADS_BIN"), "the budget hook binary is mounted");
    let agents: Value = serde_json::from_str(&fs::read_to_string(tmp.path().join("r1/agents.json")).unwrap()).unwrap();
    assert_eq!(agents["sonnet"]["model"], "claude-sonnet-5-5");
    assert_eq!(agents["haiku"]["model"], "claude-haiku-5-5");
    assert!(req.prompt.contains("## Working with subagents"), "the instance's driver prompt is appended");
}

#[test]
fn the_deepseek_driver_gets_the_delegate_mcp_server_in_its_opencode_config() {
    let tmp = tempfile::Builder::new().prefix("kads").tempdir_in("/tmp").unwrap();
    let home = tmp.path().join("h");
    let cfg = proposal_instance(&home);
    let model = "opencode-go/deepseek-v4.1-flash";
    let req = recorded(&cfg, "solo-low-deepseek", model, tmp.path().join("r2"));
    let spec = kads_adapters::opencode::OpencodeAdapter.command(&req);
    println!("opencode argv: {} {}", spec.program, spec.args.join(" "));
    let config: Value = serde_json::from_str(&req.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
    println!("OPENCODE_CONFIG_CONTENT mcp: {}", config["mcp"]);
    assert_eq!(config["permission"]["task"], "deny", "the provider's permissions are kept");
    let cmd: Vec<&str> = config["mcp"]["kads_delegate"]["command"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(&cmd[1..3], ["delegate-relay", "--socket"]);
    assert!(cmd[3].ends_with("/r2/delegate.sock"), "{cmd:?}");
    assert_eq!(config["mcp"]["kads_delegate"]["timeout"], 1_320_000);
    assert!(req.prompt.contains("tool `delegate_haiku`: claude-haiku-5-5 at high effort, at most 8 calls"), "{}", req.prompt);
}
