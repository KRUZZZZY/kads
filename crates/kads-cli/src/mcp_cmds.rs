//! `kads mcp`: the MCP server agent sessions talk to (DESIGN-ROLES §8), and the tool table that
//! `spec/mcp-tools.md` is generated from. `--stdio` serves one session (token in `KADS_SESSION`);
//! `--socket PATH` serves supervisors over a unix socket; `kads mcp tools` prints the table.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use kads_core::config::{ConfigSet, Runner};
use kads_job::subagent;
use kads_mcp::registry::{self, Tool};
use kads_core::model::{EventKind, Severity};
use kads_core::records::EventRecord;
use kads_mcp::{serve_socket, serve_stdio, Scope, Server, SubagentHook, TrainHook};
use kads_store::Store;
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::dispatch_cmds;
use crate::runners::build_runner_for;

/// Default target of `kads mcp tools --write-doc`, relative to the working directory.
pub const DEFAULT_DOC: &str = "spec/mcp-tools.md";

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Serve one session on stdin and stdout. The session token is read from `KADS_SESSION`.
    #[arg(long, conflicts_with_all = ["socket", "relay"])]
    pub stdio: bool,
    /// D-155: relay one session (token in `KADS_SESSION`) on stdin and stdout to the server listening
    /// on the unix socket PATH, outside the session's jail. Needs no config or store.
    #[arg(long, value_name = "PATH", conflicts_with = "socket")]
    pub relay: Option<PathBuf>,
    /// Serve supervisors on a unix socket. Each connection starts with the line `{"token": "..."}`.
    #[arg(long, value_name = "PATH", conflicts_with = "stdio")]
    pub socket: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<McpCmd>,
}

#[derive(Debug, Subcommand)]
pub enum McpCmd {
    /// Print the tool table (name, who may call it, description). `--write-doc` also writes the
    /// full reference, with each tool's input schema, to PATH.
    Tools {
        /// Write the Markdown reference to PATH (default `spec/mcp-tools.md`).
        #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = DEFAULT_DOC)]
        write_doc: Option<PathBuf>,
    },
}

/// Run `kads mcp`. Returns the exit code; serving only returns when the transport ends. `now` is the
/// global `--now` clock, for a session whose token was issued under a fixed clock.
pub fn run(ctx: &Ctx, args: McpArgs, now: Option<&str>) -> Result<i32> {
    if let Some(socket) = &args.relay {
        if args.command.is_some() {
            bail!("`kads mcp tools` takes no --relay");
        }
        let token = std::env::var("KADS_SESSION")
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| anyhow!("KADS_SESSION is not set: --relay carries one session and needs its token"))?;
        let stdin = std::io::stdin();
        kads_mcp::relay_session(socket, &token, stdin.lock(), std::io::stdout())
            .with_context(|| format!("relaying MCP to {}", socket.display()))?;
        return Ok(0);
    }
    match args.command {
        Some(McpCmd::Tools { write_doc }) => {
            if args.stdio || args.socket.is_some() {
                bail!("`kads mcp tools` takes no --stdio or --socket");
            }
            tools(write_doc.as_deref())
        }
        None if args.stdio => {
            let token = std::env::var("KADS_SESSION")
                .ok()
                .filter(|t| !t.is_empty())
                .ok_or_else(|| anyhow!("KADS_SESSION is not set: --stdio serves one session and needs its token"))?;
            let server = server(ctx, now)?;
            // Fail fast: a bad token is an error here, not one refusal per message.
            server
                .check_token(&token)
                .map_err(|reason| anyhow!("session token refused: {reason}"))?;
            serve_stdio(&server, &token).context("serving MCP on stdio")?;
            Ok(0)
        }
        None => match args.socket {
            Some(path) => {
                let server = Arc::new(server(ctx, now)?);
                serve_socket(server, &path)
                    .with_context(|| format!("serving MCP on {}", path.display()))?;
                Ok(0)
            }
            None => bail!("choose one of --stdio, --socket <PATH>, or the `tools` subcommand"),
        },
    }
}

/// The MCP server over the home's config and store. Its subagent hook runs `kads_subagent_call`
/// through `kads_job::subagent::call`, with the runners this binary builds.
fn server(ctx: &Ctx, now: Option<&str>) -> Result<Server> {
    let set = Arc::new(ctx.load_config()?);
    let db = ctx.db_path(&set);
    let fixed = now.map(|_| dispatch_cmds::parse_now(now)).transpose()?;
    let hook_cfg = Arc::clone(&set);
    let hook_db = db.clone();
    let hook: SubagentHook = Box::new(move |scope, args| subagent_hook(&hook_cfg, &hook_db, fixed, scope, args));
    let train_cfg = Arc::clone(&set);
    let train_db = db.clone();
    let train_logs = ctx.home.join(&set.repo.paths.state_dir).join(&set.repo.paths.runs_dir).join("train-actions");
    let train: TrainHook = Box::new(move |scope, tool, args| {
        train_hook(&train_cfg, &train_db, &train_logs, fixed.unwrap_or_else(Utc::now), scope, tool, args)
    });
    let mut server = Server::new(set, db).with_subagent_hook(hook).with_train_hook(train);
    if let Some(at) = fixed {
        server = server.with_clock(Box::new(move || at));
    }
    Ok(server)
}

/// The train actions a supervisor may request (DESIGN-ROLES §8, §10.9). Every action that reaches
/// the hook is allowed only when `[actions] train` in policy.toml lists it and the policy has not
/// expired. Each one appends a Train event with the agent and the arguments, whatever it did. No
/// action promotes a train: `promote-request` only records and notifies.
fn train_hook(
    cfg: &ConfigSet,
    db: &Path,
    logs: &Path,
    now: DateTime<Utc>,
    scope: &Scope,
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    let action = args.get("action").and_then(Value::as_str).ok_or("`action` must be a string")?;
    let params = args.get("args").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    let mut store = Store::open(db).map_err(|e| format!("{e:#}"))?;
    let result = run_train_action(cfg, &mut store, logs, now, &scope.agent, action, &params, None);
    let summary = match &result {
        Ok(_) => format!("train action {action} by {} ok", scope.agent),
        Err(reason) => format!("train action {action} by {} refused: {reason}", scope.agent),
    };
    store
        .append_event(
            &EventRecord::new(EventKind::Train, &format!("mcp:{}", scope.agent), summary)
                .at(now)
                .unit(scope.unit.clone())
                .data(json!({"action": action, "args": params, "tool": tool, "run": scope.run, "ok": result.is_ok()})),
        )
        .map_err(|e| format!("{e:#}"))?;
    result
}

/// `repair_runner` replaces the production check runner (tests only; `None` in the hook).
#[allow(clippy::too_many_arguments)] // the action's identity is its signature; see train_hook
fn run_train_action(
    cfg: &ConfigSet,
    store: &mut Store,
    logs: &Path,
    now: DateTime<Utc>,
    agent: &str,
    action: &str,
    params: &Value,
    repair_runner: Option<&dyn kads_train::repair::Runner>,
) -> Result<Value, String> {
    let allowed = &cfg.policy.actions;
    if !allowed.train.iter().any(|a| a == action) {
        let listed = if allowed.train.is_empty() { "none".to_string() } else { allowed.train.join(", ") };
        return Err(format!("train action `{action}` is not allowed: policy.toml [actions] train lists {listed}"));
    }
    let expires = allowed.expires.as_deref().ok_or("policy.toml [actions] has no expires date")?;
    let date = chrono::NaiveDate::parse_from_str(expires, "%Y-%m-%d").map_err(|e| format!("actions.expires: {e}"))?;
    if now.date_naive() > date {
        return Err(format!("train actions expired on {expires}"));
    }
    let text = |key: &str, max: usize| -> Result<String, String> {
        let value = params.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
        if value.is_empty() {
            return Err(format!("args.{key} must be a non-empty string"));
        }
        if value.chars().count() > max {
            return Err(format!("args.{key} is longer than {max} characters"));
        }
        Ok(value)
    };
    match action {
        "rerun-gate" => {
            let checks = kads_train::rerun_gates(store, &cfg.repo, now, logs).map_err(|e| format!("{e:#}"))?;
            let gates: Vec<Value> = checks
                .iter()
                .map(|c| json!({"name": c.name, "rc": c.rc, "ok": c.ok, "rows": serde_json::to_value(&c.rows).unwrap_or(Value::Null)}))
                .collect();
            let all_ok = checks.iter().all(|c| c.ok);
            Ok(json!({"gates": gates, "all_ok": all_ok, "recorded": false}))
        }
        "drop-member" => {
            let branch = text("branch", 200)?;
            let base = kads_train::exclude_member(store, &cfg.repo, &branch, now).map_err(|e| format!("{e:#}"))?;
            Ok(json!({"branch": branch, "skipped_until_base_moves": true, "base": base}))
        }
        "promote-request" => {
            let note = text("note", 500)?;
            let train = params.get("train").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let request = json!({"train": train, "note": note, "agent": agent, "at": now});
            store.kv_set("train.promote_request", &request.to_string(), now).map_err(|e| format!("{e:#}"))?;
            store
                .append_event(
                    &EventRecord::new(EventKind::Notify, "train", format!("promotion requested by {agent}: {note}"))
                        .at(now)
                        .data(json!({"severity": Severity::Pipeline.as_str(), "category": "train", "train": train})),
                )
                .map_err(|e| format!("{e:#}"))?;
            Ok(json!({"requested": true, "promoted": false}))
        }
        "repair-queue" => repair_queue_action(cfg, store, now, params, repair_runner),
        "bisect" => Err("bisect is not implemented (area 05 gap)".to_string()),
        other => Err(format!("unknown train action `{other}`")),
    }
}

/// `repair-queue` (D-58; owner 2026-11-05: Sol may edit, build and submit repairs). The same spec as
/// `kads train repair-queue`, as args: `base`, `train`, `source_head`, `worktree` (a repair checkout
/// under `[repair] trees_dir`) and `repair` (the object: summary, checks, supersedes). Refused while
/// `[repair] enabled` is false. Checks run under `[repair] sandbox` when it is set.
fn repair_queue_action(
    cfg: &ConfigSet,
    store: &mut Store,
    now: DateTime<Utc>,
    params: &Value,
    repair_runner: Option<&dyn kads_train::repair::Runner>,
) -> Result<Value, String> {
    use kads_train::repair::{self, Attempt, CheckSite, Job};
    let repair_cfg = &cfg.repo.repair;
    if !repair_cfg.enabled {
        return Err("train repairs are off: [repair] enabled = false in repo.toml".to_string());
    }
    let text = |key: &str| -> Result<String, String> {
        params
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("args.{key} must be a non-empty string"))
    };
    let (base, train, source_head) = (text("base")?, text("train")?, text("source_head")?);
    let worktree = fs::canonicalize(text("worktree")?).map_err(|e| format!("args.worktree: {e}"))?;
    let trees = fs::canonicalize(&repair_cfg.trees_dir)
        .map_err(|e| format!("[repair] trees_dir {}: {e}", repair_cfg.trees_dir))?;
    if !worktree.starts_with(&trees) {
        return Err(format!("args.worktree must be a repair checkout under {}", trees.display()));
    }
    let spec = params
        .get("repair")
        .filter(|v| v.is_object())
        .ok_or("args.repair must be the repair object (summary, checks, supersedes)")?;
    let logs = cfg.dir.join(&cfg.repo.paths.state_dir).join(&cfg.repo.paths.runs_dir).join("repairs");
    let site = CheckSite { wt: &worktree, repo: Path::new(&cfg.repo.repo.path), instance: &cfg.dir, logs: &logs };
    let job = Job { base, train };
    let at = Attempt { job: &job, wt: &worktree, source_head: &source_head, logs: &logs };
    let row = match repair_runner {
        Some(runner) => repair::queue(store, repair_cfg, runner, at, spec, now),
        None => {
            let runner = repair::check_runner(repair_cfg, &cfg.sandboxes.sandbox, site).map_err(|e| format!("{e:#}"))?;
            repair::queue(store, repair_cfg, runner.as_ref(), at, spec, now)
        }
    }
    .map_err(|e| format!("{e:#}"))?;
    // stream/train: a repair waiting for review gets its review unit at once (the train-watch job
    // requests any that is missing, so a failure here is retried, not lost).
    let review = match kads_train::review::request(store, cfg, &row, now) {
        Ok(id) => id,
        Err(e) => Some(format!("not queued yet: {e:#}")),
    };
    Ok(json!({
        "review": review,
        "id": row.id,
        "train": row.train,
        "base": row.base_name,
        "commit": row.commit,
        "branch": row.branch,
        "status": row.status,
        "paths": row.paths,
        "checks": row.checks.as_array().map_or(0, Vec::len),
    }))
}

/// `kads_subagent_call` for one session: `{name, task, inputs}` in, the subagent's result out.
fn subagent_hook(
    cfg: &ConfigSet,
    db: &Path,
    fixed: Option<DateTime<Utc>>,
    scope: &Scope,
    args: &Value,
) -> Result<Value, String> {
    let name = args.get("name").and_then(Value::as_str).ok_or("`name` must be a string")?;
    let task = args.get("task").and_then(Value::as_str).ok_or("`task` must be a string")?;
    let inputs = args.get("inputs").cloned().unwrap_or_else(|| json!({}));
    let store = Store::open(db).map_err(|e| format!("{e:#}"))?;
    let runner_for = |runner: &Runner| build_runner_for(cfg, runner, "subagent").map(|(built, _, _)| built);
    subagent::call(
        &store,
        cfg,
        scope.run,
        &scope.agent,
        name,
        task,
        &inputs,
        &runner_for,
        fixed.unwrap_or_else(Utc::now),
    )
}

/// Who may call a tool, as the table words it.
fn who(tool: &Tool) -> String {
    if tool.roles.is_empty() {
        "all".to_string()
    } else {
        tool.roles
            .iter()
            .map(|k| registry::kind_name(*k))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn tools(write_doc: Option<&Path>) -> Result<i32> {
    let table = registry::table();
    let name_w = table.iter().map(|t| t.name.len()).max().unwrap_or(0);
    let who_rows: Vec<String> = table.iter().map(who).collect();
    let who_w = who_rows.iter().map(String::len).max().unwrap_or(0).max("who".len());
    println!("{:<name_w$}  {:<who_w$}  description", "name", "who");
    for (tool, who) in table.iter().zip(&who_rows) {
        println!("{:<name_w$}  {:<who_w$}  {}", tool.name, who, tool.description);
    }
    if let Some(path) = write_doc {
        let text = render_doc(&table);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))?;
        println!("wrote {}", path.display());
    }
    Ok(0)
}

/// The Markdown reference: the table, then one section per tool with its input schema.
fn render_doc(table: &[Tool]) -> String {
    let mut out = String::new();
    out.push_str("# KADS MCP tools\n\n");
    out.push_str(
        "<!-- Generated by `kads mcp tools --write-doc` from crates/kads-mcp/src/registry.rs. Do not edit by hand. -->\n\n",
    );
    out.push_str(
        "DESIGN-ROLES §8. Each session gets `KADS_SESSION`, a single-run token. A tool is visible to a \
         session only when its role kind is listed under *who* (or the role grants it in `read_tools`, \
         read-only tools only: kads_why, kads_unit_query, kads_train_status, D-184) and its agent's \
         `tools` allowlist matches the name. Every call is audited.\n\n",
    );
    out.push_str(
        "UNVERIFIED (D-33): the MCP protocol version and the per-CLI config formats are written from memory; \
         no real CLI has been run against this server.\n\n",
    );
    out.push_str("| Tool | Who | Does |\n|---|---|---|\n");
    for tool in table {
        let _ = writeln!(out, "| `{}` | {} | {} |", tool.name, who(tool), tool.description);
    }
    for tool in table {
        let _ = write!(
            out,
            "\n## `{}`\n\n- Who: {}\n- Does: {}\n\nInput schema:\n\n```json\n{}\n```\n",
            tool.name,
            who(tool),
            tool.description,
            serde_json::to_string_pretty(&tool.input_schema).unwrap_or_default(),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    //! Train actions over MCP (DESIGN-ROLES §8, §10.9; D-47). The hook is called directly with a
    //! scope; the server's own audit of the call is in kads-mcp's tests.

    use super::*;
    use kads_core::config::from_sources;
    use chrono::TimeZone;
    use kads_core::config::RoleKind;
    use kads_store::EventFilter;
    use std::collections::BTreeMap;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap()
    }

    fn scope() -> Scope {
        Scope {
            run: 1,
            unit: "Q1".into(),
            step: "boss".into(),
            role: "boss".into(),
            role_kind: RoleKind::Supervise,
            agent: "boss".into(),
            tools_allow: Vec::new(),
            role_grants: Vec::new(),
        }
    }

    /// A config whose repo is `repo` (a directory that exists) with one gate that prints `g1 ok PASS`.
    fn config(repo: &Path, policy: &str) -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert(
            "repo.toml".to_string(),
            format!(
                "[repo]\nname = \"t\"\npath = \"{}\"\nfix_base = \"main\"\n\n[report]\ndir = \"reports\"\n\n[[gate]]\nname = \"echo\"\ncommand = \"echo g1 ok PASS\"\n",
                repo.display()
            ),
        );
        sources.insert("policy.toml".to_string(), policy.to_string());
        from_sources(repo, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    /// A temporary home with a store, a repo directory and a logs directory.
    struct Home {
        _dir: tempfile::TempDir,
        db: PathBuf,
        logs: PathBuf,
        repo: PathBuf,
    }

    fn home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let db = dir.path().join("kads.db");
        drop(Store::open(&db).unwrap());
        let logs = dir.path().join("logs");
        Home { _dir: dir, db, logs, repo }
    }

    fn act(cfg: &ConfigSet, h: &Home, action: &str, args: Value) -> Result<Value, String> {
        let request = json!({"action": action, "args": args});
        train_hook(cfg, &h.db, &h.logs, now(), &scope(), "kads_train_action", &request)
    }

    #[test]
    fn with_no_actions_listed_every_train_action_is_refused_and_audited() {
        let h = home();
        let cfg = config(&h.repo, "");
        for action in ["rerun-gate", "drop-member", "promote-request", "bisect"] {
            let err = act(&cfg, &h, action, json!({"branch": "bugs/kads-1", "note": "x"})).unwrap_err();
            assert!(err.contains("is not allowed") && err.contains("lists none"), "{action}: {err}");
        }
        let store = Store::open(&h.db).unwrap();
        let events = store.events(&EventFilter { kind: Some(EventKind::Train), ..Default::default() }).unwrap();
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|e| e.actor == "mcp:boss" && e.data["ok"] == json!(false)));
        assert!(store.kv_get("train.excluded.bugs/kads-1").unwrap().is_none());
        assert!(store.kv_get("train.promote_request").unwrap().is_none());
    }

    #[test]
    fn listed_actions_act_and_promote_request_never_promotes() {
        let h = home();
        let policy = "[actions]\ntrain = [\"rerun-gate\", \"drop-member\", \"promote-request\", \"bisect\"]\nowner_note = \"owner allowed these 2026-11-16\"\nexpires = \"2099-12-31\"\n";
        let cfg = config(&h.repo, policy);

        let dropped = act(&cfg, &h, "drop-member", json!({"branch": "bugs/kads-1"})).unwrap();
        assert_eq!(dropped["base"], json!("main"));
        let store = Store::open(&h.db).unwrap();
        assert_eq!(store.kv_get("train.excluded.bugs/kads-1").unwrap().as_deref(), Some("main"));

        let requested = act(&cfg, &h, "promote-request", json!({"train": "train-3", "note": "green on the bar"})).unwrap();
        assert_eq!(requested["promoted"], json!(false));
        assert!(store.kv_get("train.promote_request").unwrap().is_some());
        assert!(store.kv_get("fix_base").unwrap().is_none(), "a request never moves the fix base");
        let notices = store.events(&EventFilter { kind: Some(EventKind::Notify), ..Default::default() }).unwrap();
        assert!(notices.iter().any(|e| e.summary == "promotion requested by boss: green on the bar"
            && e.data["category"] == json!("train")));

        let gates = act(&cfg, &h, "rerun-gate", json!({})).unwrap();
        assert_eq!(gates["all_ok"], json!(true));
        assert_eq!(gates["gates"][0]["rows"]["g1"], json!("PASS"));
        assert_eq!(gates["recorded"], json!(false));
        assert!(store.kv_get("gates.last").unwrap().is_none(), "a re-run records no gate baseline");

        let err = act(&cfg, &h, "bisect", json!({})).unwrap_err();
        assert_eq!(err, "bisect is not implemented (area 05 gap)");

        let train_events = store.events(&EventFilter { kind: Some(EventKind::Train), ..Default::default() }).unwrap();
        assert_eq!(train_events.len(), 4, "every action appends a Train event");
        assert!(train_events.iter().any(|e| e.data["args"]["branch"] == json!("bugs/kads-1")));
    }

    #[test]
    fn an_expired_policy_refuses_a_listed_action() {
        let h = home();
        let policy = "[actions]\ntrain = [\"drop-member\"]\nowner_note = \"old\"\nexpires = \"2020-01-01\"\n";
        let cfg = config(&h.repo, policy);
        let err = act(&cfg, &h, "drop-member", json!({"branch": "bugs/kads-1"})).unwrap_err();
        assert_eq!(err, "train actions expired on 2020-01-01");
        assert!(Store::open(&h.db).unwrap().kv_get("train.excluded.bugs/kads-1").unwrap().is_none());
    }

    /// Verification commands succeed without running anything (the repair runner's test double).
    struct Pass;

    impl kads_train::repair::Runner for Pass {
        fn run(&self, _argv: &[String], _cwd: &Path, _log: &Path) -> i32 {
            0
        }
    }

    /// A config for the `repair-queue` action: `[repair]` on or off, the action listed or not. The
    /// profile named is a valid bwrap profile, as validation requires for an enabled repair.
    fn repair_config(home: &Path, repo: &Path, trees: &Path, enabled: bool, listed: bool) -> ConfigSet {
        let mut sources = BTreeMap::new();
        sources.insert(
            "repo.toml".to_string(),
            format!(
                "[repo]\nname = \"t\"\npath = \"{}\"\nfix_base = \"050/m0-train-9\"\n\n[report]\ndir = \"reports\"\n\n\
                 [[gate]]\nname = \"echo\"\ncommand = \"echo g1 ok PASS\"\n\n[repair]\nenabled = {enabled}\n\
                 sandbox = \"worktree-rw\"\ntrees_dir = \"{}\"\n",
                repo.display(),
                trees.display()
            ),
        );
        sources.insert(
            "sandboxes.toml".to_string(),
            "[[sandbox]]\nname = \"worktree-rw\"\nbackend = \"bwrap\"\nfs.write = [\"{worktree}\", \"{run_dir}\", \"{tmp}\"]\nnet = \"deny\"\n"
                .to_string(),
        );
        let policy = if listed {
            "[actions]\ntrain = [\"repair-queue\"]\nowner_note = \"test\"\nexpires = \"2099-01-01\"\n"
        } else {
            ""
        };
        sources.insert("policy.toml".to_string(), policy.to_string());
        from_sources(home, &sources).unwrap_or_else(|e| panic!("config rejected: {e:?}"))
    }

    /// A git repository whose fix base `050/m0-train-9` is the head, and a detached repair worktree
    /// under `trees` with one uncommitted behaviour change. Returns the worktree and the head.
    fn repair_worktree(repo: &Path, trees: &Path) -> (PathBuf, String) {
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(trees).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["config", "user.email", "test@example.invalid"]);
        fs::write(repo.join("src/a.txt"), "one\n").unwrap();
        git(repo, &["add", "src/a.txt"]);
        git(repo, &["commit", "-qm", "base"]);
        git(repo, &["branch", "050/m0-train-9"]);
        let head = git(repo, &["rev-parse", "HEAD"]);
        let wt = trees.join("kads-repair");
        git(repo, &["worktree", "add", "-q", "--detach", &wt.display().to_string(), &head]);
        fs::write(wt.join("src/a.txt"), "two\n").unwrap();
        (wt, head)
    }

    fn repair_params(wt: &Path, head: &str) -> Value {
        json!({
            "base": "050/m0-train-9",
            "train": "050/m0-train-8",
            "source_head": head,
            "worktree": wt.display().to_string(),
            "repair": {"summary": "fix a.txt", "checks": [{"kind": "ctest", "regex": "^Fix$", "targets": ["FixTest"]}]},
        })
    }

    #[test]
    fn repair_queue_is_refused_unless_the_policy_lists_it() {
        let h = home();
        let trees = h._dir.path().join("trees");
        let cfg = repair_config(h._dir.path(), &h.repo, &trees, true, false);
        let mut store = Store::open(&h.db).unwrap();
        let params = json!({"base": "b", "train": "t", "source_head": "s", "worktree": "w", "repair": {}});
        let err = run_train_action(&cfg, &mut store, &h.logs, now(), "sol", "repair-queue", &params, Some(&Pass)).unwrap_err();
        assert!(err.contains("is not allowed") && err.contains("lists none"), "{err}");
        assert!(store.repairs(None).unwrap().is_empty());
    }

    #[test]
    fn repair_queue_is_refused_while_repairs_are_off() {
        let h = home();
        let trees = h._dir.path().join("trees");
        let cfg = repair_config(h._dir.path(), &h.repo, &trees, false, true);
        let mut store = Store::open(&h.db).unwrap();
        let params = json!({"base": "b", "train": "t", "source_head": "s", "worktree": "w", "repair": {}});
        let err = run_train_action(&cfg, &mut store, &h.logs, now(), "sol", "repair-queue", &params, Some(&Pass)).unwrap_err();
        assert!(err.contains("repairs are off") && err.contains("enabled = false"), "{err}");
        assert!(store.repairs(None).unwrap().is_empty());
    }

    #[test]
    fn repair_queue_lands_a_pending_repair_when_the_policy_and_the_table_allow_it() {
        let h = home();
        let trees = h._dir.path().join("trees");
        let (wt, head) = repair_worktree(&h.repo, &trees);
        let cfg = repair_config(h._dir.path(), &h.repo, &trees, true, true);
        let mut store = Store::open(&h.db).unwrap();
        let out = run_train_action(
            &cfg,
            &mut store,
            &h.logs,
            now(),
            "sol",
            "repair-queue",
            &repair_params(&wt, &head),
            Some(&Pass),
        )
        .unwrap();
        assert_eq!(out["status"], json!("pending"));
        assert_eq!(out["train"], json!("050/m0-train-8"));
        assert_eq!(out["checks"], json!(2), "the target build and the targeted ctest: {out}");
        let rows = store.repairs(None).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, kads_store::REPAIR_PENDING);
        assert_eq!(rows[0].base_name, "050/m0-train-9");
        assert_eq!(rows[0].paths, vec!["src/a.txt".to_string()]);
    }

    #[test]
    fn repair_queue_refuses_a_worktree_outside_the_repair_trees() {
        let h = home();
        let trees = h._dir.path().join("trees");
        let (_wt, head) = repair_worktree(&h.repo, &trees);
        let cfg = repair_config(h._dir.path(), &h.repo, &trees, true, true);
        let mut store = Store::open(&h.db).unwrap();
        let params = repair_params(&h.repo, &head);
        let err = run_train_action(&cfg, &mut store, &h.logs, now(), "sol", "repair-queue", &params, Some(&Pass)).unwrap_err();
        assert!(err.contains("must be a repair checkout under"), "{err}");
        assert!(store.repairs(None).unwrap().is_empty());
    }
}
