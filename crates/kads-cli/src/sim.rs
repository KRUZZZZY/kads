//! `kads sim` (DESIGN-ROLES §10.2): run a synthetic unit through a pipeline on the fake adapter.
//!
//! The instance directory is copied into a fresh temporary home. In the copy, the repository is a
//! new git repository, every provider is a fake provider, every agent (and every subagent) runs a
//! model of its own whose script comes from the scenario, and every account is one simulated
//! account. The scenario's unit is submitted, and dispatch cycles run in-process until nothing is
//! waiting or running, or until `max_ticks`. The trace names each run and each state change; the
//! scenario's `[expect]` table decides the exit code. The instance directory is never written.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration, Utc};
use kads_adapters::FakeStep;
use kads_stages::analytics;
use kads_core::config::ConfigSet;
use kads_core::model::StepState;
use kads_core::records::Unit;
use kads_job::pipeline;
use kads_store::{DecisionFilter, EventFilter, Store};
use serde::Deserialize;
use serde_json::{json, Value};
use toml_edit::{value, DocumentMut, Item, Value as TomlValue};

use crate::ctx::Ctx;
use crate::dispatch_cmds::parse_now;
use crate::supervisor;

/// Simulated time between two dispatch cycles. Larger than every shipped `schedule.toml` interval.
const TICK: i64 = 60;
/// The clock when `--now` is not given, so a run is the same on every machine.
const DEFAULT_START: &str = "2026-11-16T12:00:00Z";
/// Files and directories of an instance that are generated state, not configuration.
const SKIP_AT_TOP: &[&str] = &["state", "worktrees", "reports", "target", ".git"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    sim: SimSection,
    #[serde(default)]
    agents: BTreeMap<String, AgentScript>,
    #[serde(default)]
    expect: Expect,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SimSection {
    submit: Submit,
    #[serde(default = "default_max_ticks")]
    max_ticks: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    kind: String,
    target: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentScript {
    #[serde(default)]
    steps: Vec<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    parent_state: Option<String>,
    children: Option<usize>,
    children_complete: Option<usize>,
    decision_fallback: Option<bool>,
    #[serde(default)]
    min_runs: BTreeMap<String, usize>,
    /// Runs per role that were not an attempt (limit, stall, refusal, cancelled, ...).
    #[serde(default)]
    not_attempt_runs: BTreeMap<String, usize>,
    /// Runs that recorded an invalid output at any point (a retry that then succeeds still counts).
    invalid_outputs: Option<usize>,
    max_ticks_used: Option<u32>,
}

fn default_max_ticks() -> u32 {
    60
}

/// One script the simulation writes: the key a scenario names it by, its file and its steps.
struct ScriptPlan {
    key: String,
    file: PathBuf,
    steps: Vec<Value>,
}

/// What a simulation reports: its trace lines, its expectations, and where its home was.
#[derive(Default)]
struct Report {
    trace: Vec<String>,
    expectations: Vec<(String, bool, String)>,
    ticks: u32,
    unit: String,
    home: Option<PathBuf>,
}

/// Run the scenario against the instance in `dir`. Returns 0 when every expectation holds, 1 when
/// one fails or the instance does not validate.
pub fn run(dir: &Path, scenario_path: &Path, keep: bool, json: bool, now: Option<&str>) -> Result<i32> {
    let text = fs::read_to_string(scenario_path)
        .with_context(|| format!("cannot read scenario {}", scenario_path.display()))?;
    let scenario: Scenario = toml::from_str(&text)
        .with_context(|| format!("scenario {}", scenario_path.display()))?;
    let start = parse_now(Some(now.unwrap_or(DEFAULT_START)))?;
    let base = temp_base()?;
    let home = base.join("home");
    let result = simulate(dir, &scenario, &base, &home, start);
    let mut report = match result {
        Ok(report) => report,
        Err(e) => {
            if !keep {
                let _ = fs::remove_dir_all(&base);
            }
            return Err(e);
        }
    };
    if keep {
        report.home = Some(home.clone());
    } else {
        fs::remove_dir_all(&base).with_context(|| format!("cannot remove {}", base.display()))?;
    }
    Ok(print_report(&report, &scenario, json))
}

fn print_report(report: &Report, scenario: &Scenario, json: bool) -> i32 {
    let failed: Vec<&(String, bool, String)> = report.expectations.iter().filter(|(_, ok, _)| !ok).collect();
    let ok = failed.is_empty();
    if json {
        let expectations: Vec<Value> = report
            .expectations
            .iter()
            .map(|(name, ok, detail)| json!({"name": name, "ok": ok, "detail": detail}))
            .collect();
        let value = json!({
            "ok": ok,
            "unit": report.unit,
            "ticks": report.ticks,
            "max_ticks": scenario.sim.max_ticks,
            "home": report.home.as_ref().map(|h| h.display().to_string()),
            "trace": report.trace,
            "expectations": expectations,
        });
        println!("{value}");
    } else {
        for line in &report.trace {
            println!("{line}");
        }
        for (name, ok, detail) in &report.expectations {
            let tag = if *ok { "ok" } else { "FAILED" };
            println!("EXPECT {tag} {name}: {detail}");
        }
        println!("sim unit {} after {} ticks", report.unit, report.ticks);
        if let Some(home) = &report.home {
            println!("home: {}", home.display());
        }
        println!("sim: {}", if ok { "ok".to_string() } else { format!("FAILED ({} expectation(s))", failed.len()) });
    }
    i32::from(!ok)
}

/// Build the temporary home and run the scenario in it.
fn simulate(dir: &Path, scenario: &Scenario, base: &Path, home: &Path, start: DateTime<Utc>) -> Result<Report> {
    if !dir.join("repo.toml").is_file() {
        bail!("{} is not an instance directory (no repo.toml)", dir.display());
    }
    copy_tree(dir, home, true)?;
    let repo = base.join("repo");
    let worktrees = base.join("worktrees");
    let scripts = base.join("scripts");
    fs::create_dir_all(&worktrees)?;
    fs::create_dir_all(&scripts)?;
    make_git_repo(&repo)?;

    let plans = script_plans(dir, scenario, &scripts)?;
    rewrite_instance(home, &repo, &worktrees, &scripts, &plans)?;
    for plan in &plans {
        let body = json!({"cursor": true, "steps": plan.steps});
        fs::write(&plan.file, serde_json::to_string_pretty(&body)?)
            .with_context(|| format!("cannot write {}", plan.file.display()))?;
    }
    // A fake session that calls MCP tools starts this binary as its `kads mcp --stdio` server.
    if std::env::var_os("KADS_BIN").filter(|p| !p.is_empty()).is_none() {
        let exe = std::env::current_exe().context("cannot find the kads binary for MCP calls")?;
        std::env::set_var("KADS_BIN", exe);
    }

    let ctx = Ctx { home: home.to_path_buf() };
    let set = ctx.load_config().context("the simulated instance does not validate")?;
    let mut store = ctx.open_store(&set)?;
    let unit_id = pipeline::submit(&mut store, &set, &scenario.sim.submit.kind, &scenario.sim.submit.target, start, Value::Null)?;

    let mut report = Report { unit: unit_id.clone(), ..Report::default() };
    let mut seen_run = 0i64;
    let mut seen_event = 0i64;
    let mut snapshot: BTreeMap<String, String> = BTreeMap::new();
    for tick in 1..=scenario.sim.max_ticks {
        let now = start + Duration::seconds(TICK * i64::from(tick));
        supervisor::run(&ctx, true, Some(now))?;
        report.ticks = tick;
        trace_tick(&store, tick, &mut seen_run, &mut seen_event, &mut snapshot, &mut report.trace)?;
        if !any_active(&store)? {
            break;
        }
    }
    check(&store, scenario, &unit_id, &mut report)?;
    Ok(report)
}

/// The temporary directory for one simulation: `$KADS_SIM_DIR`, else `target/tmp` of this
/// workspace. Each run gets its own subdirectory.
fn temp_base() -> Result<PathBuf> {
    let root = match std::env::var_os("KADS_SIM_DIR").filter(|p| !p.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"),
    };
    fs::create_dir_all(&root).with_context(|| format!("cannot create {}", root.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = root.join(format!("sim-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&base)?;
    Ok(fs::canonicalize(&base)?)
}

/// Copy a directory tree. At the top level, the generated-state names are left out.
fn copy_tree(src: &Path, dst: &Path, top: bool) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("cannot create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("cannot read {}", src.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if top && SKIP_AT_TOP.iter().any(|skip| name == *skip) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&from, &to, false)?;
        } else if kind.is_file() {
            fs::copy(&from, &to).with_context(|| format!("cannot copy {}", from.display()))?;
        }
    }
    Ok(())
}

/// A git repository on `main` with one commit: `src/lib.txt` and `tests/`.
fn make_git_repo(repo: &Path) -> Result<()> {
    fs::create_dir_all(repo.join("src"))?;
    fs::create_dir_all(repo.join("tests"))?;
    fs::write(repo.join("src/lib.txt"), "pub fn lib() {}\n")?;
    fs::write(repo.join("tests/README.txt"), "tests\n")?;
    git(repo, &["init", "-q"])?;
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
    git(repo, &["add", "-A"])?;
    git(
        repo,
        &[
            "-c",
            "user.name=kads-sim",
            "-c",
            "user.email=kads-sim@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    )
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(kads_adapters::gitsafe::ceiling_env(dir))
        .output()
        .with_context(|| format!("cannot run git {args:?}"))?;
    if !out.status.success() {
        bail!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// The scripts for every agent and every subagent the instance declares. A key not declared by the
/// instance is an error, so a scenario cannot silently script nothing.
fn script_plans(dir: &Path, scenario: &Scenario, scripts: &Path) -> Result<Vec<ScriptPlan>> {
    let set = ConfigSet::load(dir).map_err(|errs| {
        anyhow!("the instance does not validate: {}", errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))
    })?;
    let mut plans = Vec::new();
    for agent in &set.agents.agent {
        plans.push(plan(scripts, &agent.name, &scenario.agents)?);
        for sub in &agent.subagent {
            plans.push(plan(scripts, &format!("{}/{}", agent.name, sub.name), &scenario.agents)?);
        }
    }
    for key in scenario.agents.keys() {
        if !plans.iter().any(|p| &p.key == key) {
            let known: Vec<&str> = plans.iter().map(|p| p.key.as_str()).collect();
            bail!("scenario scripts '{key}', which the instance does not declare (agents: {})", known.join(", "));
        }
    }
    Ok(plans)
}

fn plan(scripts: &Path, key: &str, scripted: &BTreeMap<String, AgentScript>) -> Result<ScriptPlan> {
    let steps = match scripted.get(key) {
        Some(script) => script.steps.iter().map(step_json).collect::<Result<Vec<Value>>>()?,
        None => Vec::new(),
    };
    Ok(ScriptPlan {
        key: key.to_string(),
        file: scripts.join(format!("{}.json", key.replace('/', "--"))),
        steps,
    })
}

/// One scenario step as the fake adapter's JSON: the scenario's keys over the defaults of a
/// `FakeStep`. A key that `FakeStep` does not have is an error.
fn step_json(step: &toml::Value) -> Result<Value> {
    let given = serde_json::to_value(step)?;
    let Value::Object(given) = given else {
        bail!("a step must be a table, got {step}");
    };
    let mut merged = serde_json::to_value(FakeStep::default())?;
    let Value::Object(defaults) = &mut merged else {
        bail!("FakeStep does not serialise to an object");
    };
    for (key, value) in given {
        if !defaults.contains_key(&key) {
            bail!("unknown step field '{key}' (fields: {})", defaults.keys().cloned().collect::<Vec<_>>().join(", "));
        }
        defaults.insert(key, value);
    }
    // Validate now, so a bad step fails before the run starts.
    serde_json::from_value::<FakeStep>(merged.clone()).map_err(|e| anyhow!("step: {e}"))?;
    Ok(merged)
}

/// Point the copied instance at the simulation: repository, worktrees, fake providers and models,
/// one account per agent, one lane per role serving one unit at a time.
fn rewrite_instance(home: &Path, repo: &Path, worktrees: &Path, scripts: &Path, plans: &[ScriptPlan]) -> Result<()> {
    edit(home, "repo.toml", |doc| {
        doc["repo"]["path"] = value(repo.display().to_string());
        doc["repo"]["worktree_root"] = value(worktrees.display().to_string());
        doc["repo"]["fix_base"] = value("main");
        doc["repo"]["base_branch"] = value("main");
        // D-176: a simulation never probes the real network, and its fake providers need none.
        doc["resources"]["network_gate"] = value(false);
        Ok(())
    })?;

    // Each sim model is a provider of its own; the original providers keep their names and turn
    // fake too, with an empty script, so nothing can reach a real CLI.
    let unused = scripts.join("unused.json");
    fs::write(&unused, json!({"cursor": true, "steps": []}).to_string())?;
    edit(home, "providers.toml", |doc| {
        if let Some(providers) = doc.get_mut("provider").and_then(Item::as_array_of_tables_mut) {
            for provider in providers.iter_mut() {
                provider["adapter"] = value("fake");
                provider["env"] = Item::Value(TomlValue::InlineTable(env_table(&unused)));
            }
        }
        Ok(())
    })?;
    let mut appended = String::new();
    for plan in plans {
        let model = model_id(&plan.key);
        appended.push_str(&format!(
            "\n[[provider]]\nname = {}\nadapter = \"fake\"\nenv = {{ KADS_FAKE_SCRIPT = {} }}\n\n[[model]]\nid = {}\nprovider = {}\nfamily = \"sim\"\n",
            quote(&model),
            quote(&plan.file.display().to_string()),
            quote(&model),
            quote(&model),
        ));
    }
    let providers_path = home.join("providers.toml");
    let text = fs::read_to_string(&providers_path)?;
    fs::write(&providers_path, format!("{text}{appended}"))?;

    // One simulated login per agent, on that agent's own provider: the config check requires an
    // account's provider to serve the models it runs. Quota has no windows, so nothing is gated.
    let mut accounts = String::new();
    for plan in plans.iter().filter(|p| !p.key.contains('/')) {
        let name = model_id(&plan.key);
        accounts.push_str(&format!(
            "\n[[account]]\nname = {}\nprovider = {}\ncheck_config_dir = false\n",
            quote(&name),
            quote(&name),
        ));
    }
    fs::write(home.join("accounts.toml"), accounts)?;

    edit(home, "agents.toml", |doc| {
        let Some(agents) = doc.get_mut("agent").and_then(Item::as_array_of_tables_mut) else {
            return Ok(());
        };
        for agent in agents.iter_mut() {
            let name = agent.get("name").and_then(Item::as_str).unwrap_or_default().to_string();
            agent["account"] = value(model_id(&name));
            set_runner_model(&mut agent["runner"], &model_id(&name))?;
            if let Some(subs) = agent.get_mut("subagent").and_then(Item::as_array_of_tables_mut) {
                for sub in subs.iter_mut() {
                    let sub_name = sub.get("name").and_then(Item::as_str).unwrap_or_default().to_string();
                    set_runner_model(&mut sub["runner"], &model_id(&format!("{name}/{sub_name}")))?;
                }
            }
        }
        Ok(())
    })?;

    edit(home, "lanes.toml", |doc| {
        if let Some(lanes) = doc.get_mut("lane").and_then(Item::as_array_of_tables_mut) {
            for lane in lanes.iter_mut() {
                // A lane's account would have to match every model its roles run; the agents carry
                // their own accounts, so the lane keeps none.
                lane.remove("account");
                lane["max_open"] = value(1);
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// The model id a script key runs as: `sim-<agent>` or `sim-<agent>-<subagent>`.
fn model_id(key: &str) -> String {
    format!("sim-{}", key.replace('/', "-"))
}

fn set_runner_model(item: &mut Item, model: &str) -> Result<()> {
    let Some(TomlValue::InlineTable(table)) = item.as_value_mut() else {
        bail!("a runner must be an inline table");
    };
    table.insert("model", TomlValue::from(model));
    Ok(())
}

fn env_table(script: &Path) -> toml_edit::InlineTable {
    let mut table = toml_edit::InlineTable::new();
    table.insert("KADS_FAKE_SCRIPT", TomlValue::from(script.display().to_string()));
    table
}

/// A TOML basic string.
fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn edit(home: &Path, file: &str, change: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
    let path = home.join(file);
    let text = fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut doc: DocumentMut = text.parse().with_context(|| format!("{file}: not TOML"))?;
    change(&mut doc).with_context(|| format!("editing {file}"))?;
    fs::write(&path, doc.to_string()).with_context(|| format!("cannot write {}", path.display()))
}

/// Print the runs and state changes of one tick. Runs come in id order; a state change is a
/// `ROUTE`, and a decision fallback is also written as its own line.
fn trace_tick(
    store: &Store,
    tick: u32,
    seen_run: &mut i64,
    seen_event: &mut i64,
    snapshot: &mut BTreeMap<String, String>,
    out: &mut Vec<String>,
) -> Result<()> {
    let units = store.list_units()?;
    let mut runs = Vec::new();
    for unit in &units {
        runs.extend(store.runs_for_unit(&unit.id)?.into_iter().filter(|r| r.id > *seen_run));
    }
    runs.sort_by_key(|r| r.id);
    for run in &runs {
        *seen_run = (*seen_run).max(run.id);
        let outcome = run.outcome.clone().unwrap_or_else(|| run.state.clone());
        out.push(format!("TRACE t{tick:02} {} {} {} {} -> {outcome}", run.unit, run.step, run.role, run.agent));
    }

    let mut ordered: Vec<&Unit> = units.iter().collect();
    ordered.sort_by(|a, b| a.id.cmp(&b.id));
    for unit in ordered {
        let here = format!("{}:{}", unit.step.as_deref().unwrap_or("-"), state_name(unit.state));
        let before = snapshot.get(&unit.id).cloned();
        if before.as_deref() != Some(here.as_str()) {
            let from = before.unwrap_or_else(|| "(new)".to_string());
            out.push(format!("ROUTE t{tick:02} {} {from} -> {here}", unit.id));
            snapshot.insert(unit.id.clone(), here);
        }
    }

    let fresh: Vec<_> = store
        .events(&EventFilter::default())?
        .into_iter()
        .filter(|e| e.id > *seen_event)
        .collect();
    for event in fresh {
        *seen_event = (*seen_event).max(event.id);
        if event.summary.starts_with("decision fallback") {
            let unit = event.unit.as_deref().unwrap_or("-");
            out.push(format!("FALLBACK t{tick:02} {unit} {}", event.summary));
        }
    }
    Ok(())
}

fn state_name(state: Option<StepState>) -> &'static str {
    state.map(|s| s.as_str()).unwrap_or("-")
}

/// Whether any unit is still waiting or running.
fn any_active(store: &Store) -> Result<bool> {
    Ok(store
        .list_units()?
        .iter()
        .any(|u| matches!(u.state, Some(StepState::Waiting | StepState::Running))))
}

/// Evaluate the scenario's expectations against the finished store.
fn check(store: &Store, scenario: &Scenario, unit_id: &str, report: &mut Report) -> Result<()> {
    let expect = &scenario.expect;
    let parent = store.get_unit(unit_id)?.ok_or_else(|| anyhow!("the submitted unit {unit_id} is gone"))?;
    let children = store.children_of(unit_id)?;
    let complete = children.iter().filter(|c| c.state == Some(StepState::Done)).count();

    if let Some(want) = &expect.parent_state {
        let got = state_name(parent.state);
        report.expectations.push(("parent_state".into(), got == want, format!("want {want}, got {got}")));
    }
    if let Some(want) = expect.children {
        let got = children.len();
        report.expectations.push(("children".into(), got == want, format!("want {want}, got {got}")));
    }
    if let Some(want) = expect.children_complete {
        report.expectations.push((
            "children_complete".into(),
            complete == want,
            format!("want {want}, got {complete}"),
        ));
    }
    if let Some(want) = expect.decision_fallback {
        let decisions = store.decisions(&DecisionFilter { unit: Some(unit_id.to_string()), ..Default::default() })?;
        let got = decisions.iter().any(|d| d.fallback);
        report.expectations.push(("decision_fallback".into(), got == want, format!("want {want}, got {got}")));
    }
    if !expect.min_runs.is_empty() || !expect.not_attempt_runs.is_empty() || expect.invalid_outputs.is_some() {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut not_attempts: BTreeMap<String, usize> = BTreeMap::new();
        let mut invalid = 0usize;
        for unit in store.list_units()? {
            for run in store.runs_for_unit(&unit.id)? {
                *counts.entry(run.role.clone()).or_default() += 1;
                if analytics::is_not_attempt(&run) {
                    *not_attempts.entry(run.role.clone()).or_default() += 1;
                }
                if analytics::invalid_output_recorded(&run) {
                    invalid += 1;
                }
            }
        }
        for (role, want) in &expect.min_runs {
            let got = counts.get(role).copied().unwrap_or(0);
            report.expectations.push((format!("min_runs.{role}"), got >= *want, format!("want at least {want}, got {got}")));
        }
        for (role, want) in &expect.not_attempt_runs {
            let got = not_attempts.get(role).copied().unwrap_or(0);
            report.expectations.push((
                format!("not_attempt_runs.{role}"),
                got >= *want,
                format!("want at least {want}, got {got}"),
            ));
        }
        if let Some(want) = expect.invalid_outputs {
            report.expectations.push((
                "invalid_outputs".into(),
                invalid >= want,
                format!("want at least {want}, got {invalid}"),
            ));
        }
    }
    if let Some(max) = expect.max_ticks_used {
        report.expectations.push((
            "max_ticks_used".into(),
            report.ticks <= max,
            format!("want at most {max}, used {}", report.ticks),
        ));
    }
    Ok(())
}
