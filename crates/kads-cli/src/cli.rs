//! Argument model. Kept apart from the dispatch so the shape of the command line is in one place.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "kads",
    version,
    about = "KADS: the work queue that drives a repository's fix lanes"
)]
pub struct Cli {
    /// Config and state directory. Default: $KADS_HOME, else ~/.config/kads/<instance>.
    #[arg(long, global = true, value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// Instance name, used only for the default home directory.
    #[arg(long, global = true, default_value = "zene")]
    pub instance: String,
    /// Fixed clock for the dispatch commands (why, slots, plan), RFC 3339. Default: now.
    #[arg(long, global = true, hide = true, value_name = "RFC3339")]
    pub now: Option<String>,
    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Write an example config into the home directory, then validate it. Never deletes.
    Init {
        /// Overwrite config files that already exist.
        #[arg(long)]
        force: bool,
        /// classic: the examples/zene instance (default). code-review: examples/pipelines/code-review,
        /// the DESIGN-ROLES §0 flow with its prompts, schemas and scenarios. minimal: one worker agent,
        /// work -> review -> complete with a rejection loop.
        #[arg(long, default_value = "classic", value_parser = ["classic", "code-review", "minimal"])]
        template: String,
    },
    /// Check the config files.
    Config {
        #[command(subcommand)]
        command: ConfigCmd,
    },
    /// Show audit-log events, newest last.
    Log(LogArgs),
    /// The task dossier for one unit: its runs, decisions and key events. Read-only.
    Task {
        /// Unit id.
        id: String,
        /// One JSON object: unit, runs, children, decisions, events.
        #[arg(long, conflicts_with = "md")]
        json: bool,
        /// A pasteable Markdown task card.
        #[arg(long)]
        md: bool,
    },
    /// Units with their latest run, filtered. Read-only.
    Tasks {
        /// Units with a run at this step, or currently at it.
        #[arg(long)]
        step: Option<String>,
        /// The unit's step state (or the latest run's state when it has none).
        #[arg(long)]
        state: Option<String>,
        /// The latest run's outcome.
        #[arg(long)]
        outcome: Option<String>,
        /// Units with a run by this role.
        #[arg(long)]
        role: Option<String>,
        /// Activity at or after this: a duration back from now (2d, 6h) or an RFC 3339 timestamp.
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
        /// One JSON array.
        #[arg(long)]
        json: bool,
    },
    /// Export units, runs and decisions as JSON lines. Read-only.
    Export {
        /// Only what changed at or after this: a duration back from now or an RFC 3339 timestamp.
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
        /// Output format. Only jsonl.
        #[arg(long, default_value = "jsonl")]
        format: String,
    },
    /// The decisions the decide roles made: applied, fallen back or invalid. With --report, the
    /// decided children by tier against what became of them. Read-only.
    Decisions {
        /// Only decisions whose owner is this unit (the parent whose children were decided).
        #[arg(long)]
        unit: Option<String>,
        /// Only decisions of this role.
        #[arg(long)]
        role: Option<String>,
        /// Only decisions made at or after this: a duration back from now or an RFC 3339 timestamp.
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
        /// One JSON value instead of the table.
        #[arg(long)]
        json: bool,
        /// Accuracy by tier: decided children, completion and mean rounds to accept.
        #[arg(long)]
        report: bool,
    },
    /// Render and compare the prompts sessions receive.
    Prompt {
        #[command(subcommand)]
        command: PromptCmd,
    },
    /// Inspect and edit lanes (lanes.toml).
    Lane {
        #[command(subcommand)]
        command: LaneCmd,
    },
    /// Inspect and edit policies (policy.toml).
    Policy {
        #[command(subcommand)]
        command: PolicyCmd,
    },
    /// Inspect and edit roles (roles.toml): the jobs a pipeline step runs.
    Role {
        #[command(subcommand)]
        command: RoleCmd,
    },
    /// Inspect and edit agents (agents.toml): who fills a role.
    Agent {
        #[command(subcommand)]
        command: AgentCmd,
    },
    /// Inspect and edit pipeline steps (pipeline.toml).
    Step {
        #[command(subcommand)]
        command: StepCmd,
    },
    /// Show the pipeline: its steps, routes, entry and terminal steps.
    Pipeline {
        #[command(subcommand)]
        command: PipelineCmd,
    },
    /// Queue counts, running sessions, lane and account state, and recent events.
    Status {
        #[arg(long)]
        json: bool,
        /// Print the status view model (the Zene Status JSON shape plus a `kads` object), pretty.
        #[arg(long, conflicts_with = "json")]
        view_model: bool,
        /// Print the compact panel read-out on one line: headline, level, what needs the owner,
        /// working agents, queue, accepted in 24 h, train and usage, and a tooltip. For desktop
        /// panel widgets; prints JSON (level bad) even when the store cannot be read.
        #[arg(long, conflicts_with_all = ["json", "view_model"])]
        panel: bool,
    },
    /// Every agent working right now (phase dispatched, preparing, running or reviewing; unit,
    /// lane, model, harness, account, elapsed, tokens and cost so far) and the last finished.
    Agents {
        #[arg(long)]
        json: bool,
        /// Finished sessions to list.
        #[arg(long, default_value_t = 8)]
        recent: usize,
    },
    /// One verdict: green only when dispatch ticked recently, every enabled job ran within its
    /// interval, no lane failed its last starts in a row and nothing is stuck. Exit 0 when green,
    /// 1 when red, 3 while the supervisor drains for a restart or stop (DRAINING: running sessions
    /// finish, nothing new starts; red again after 2 h or when any other check is bad).
    Health {
        #[arg(long)]
        json: bool,
    },
    /// Terminal status view: tabs Overview, Work, Resources, Activity and Why. Keys: Tab/Left/Right
    /// or 1-5 switch tabs, r refreshes, q quits.
    Tui {
        /// Reload interval: 15s, 10m, 3h. Default 15s, the old Zene Status interval.
        #[arg(long, default_value = "15s", value_name = "DUR")]
        refresh: String,
    },
    /// Import the legacy qwen/ pipeline state into the store. Idempotent; never writes the source.
    ImportLegacy {
        /// The legacy `qwen/` directory.
        path: PathBuf,
        /// Compute and print the report without writing.
        #[arg(long)]
        dry_run: bool,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Explain each lane: would it start a unit now, and if not, why not and what clears it.
    /// Read-only.
    Why {
        /// Only this lane.
        lane: Option<String>,
        /// Explain one unit: its state, and the lanes that could take it.
        #[arg(long)]
        unit: Option<String>,
        /// Explain the merge train: last train, lock, what is due and what clears it.
        #[arg(long)]
        train: bool,
        /// Include disabled lanes.
        #[arg(long)]
        all: bool,
        /// Print the plan and a world summary as JSON.
        #[arg(long)]
        json: bool,
        /// With --unit: show the unit's rank among each lane's candidates even when no [ranking]
        /// is configured (D-48).
        #[arg(long)]
        explain_rank: bool,
    },
    /// Slot picture: global counts, slot groups and per-lane occupancy. Read-only.
    Slots {
        #[arg(long)]
        json: bool,
        /// Show the rank of each planned start even when no [ranking] is configured (D-48).
        #[arg(long)]
        explain_rank: bool,
    },
    /// Shadow dispatch tick: the starts it would make. Writes nothing unless --record.
    Plan {
        #[arg(long)]
        json: bool,
        /// Store this tick's gate results and append one dispatch event.
        #[arg(long)]
        record: bool,
        /// Show the rank and deciding terms of each start even when no [ranking] is configured
        /// (D-48). Classic output is unchanged without it.
        #[arg(long)]
        explain_rank: bool,
    },
    /// The ranked fix candidates of each lane, in the order the lane takes them (D-48), with the
    /// value of every ranking term. Read-only.
    Rank {
        /// Only this lane.
        #[arg(long)]
        lane: Option<String>,
        /// Show at most this many candidates per lane.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// The work queue: Clef's re-rank of the open pool (stream/rest).
    Queue {
        #[command(subcommand)]
        command: QueueCmd,
    },
    /// Quota samples, probes and the admission view per account.
    Quota {
        #[command(subcommand)]
        command: QuotaCmd,
    },
    /// Accounts: list, block, unblock, verify the login.
    Account {
        #[command(subcommand)]
        command: AccountCmd,
    },
    /// The autopilot switch, and one autopilot pass.
    Autopilot {
        #[command(subcommand)]
        command: AutopilotCmd,
    },
    /// The merge train: run it, or a dry run of it.
    Train {
        #[command(subcommand)]
        command: TrainCmd,
    },
    /// Per-unit worktrees under `[repo] worktree_root` (D-104): `worktree gc [--dry-run]` frees
    /// build directories and finished worktrees.
    Worktree {
        #[command(subcommand)]
        command: WorktreeCmd,
    },
    /// Pipeline stages: list them, run one now.
    Stage {
        #[command(subcommand)]
        command: StageCmd,
    },
    /// Owner chat over a Telegram bot (D-181, `[telegram]` in policy.toml): `serve` polls until
    /// killed, `once` polls once, `check` validates the setup and calls getMe.
    Telegram {
        #[command(subcommand)]
        command: TelegramCmd,
    },
    /// Notification command: `notify --check [TEXT]` sends one test line through it.
    Notify {
        /// Run the configured notify command with TEXT as its last argument.
        #[arg(long)]
        check: bool,
        /// Text of the test line. Default: "kads notify test".
        text: Option<String>,
    },
    /// Units: add operator items, list, show, change status, move a pipeline unit.
    Unit {
        #[command(subcommand)]
        command: UnitCmd,
    },
    /// Resolve a unit held for a person: `resolve <unit> <outcome> [--note TEXT]`. `--list` shows the
    /// units awaiting a person.
    Resolve {
        /// Unit id.
        unit: Option<String>,
        /// Outcome to route by: one of the outcomes the unit was parked with.
        outcome: Option<String>,
        /// Free text kept in the run record.
        #[arg(long)]
        note: Option<String>,
        /// List the units awaiting a person instead of resolving one.
        #[arg(long)]
        list: bool,
    },
    /// Submit a unit to the pipeline's manual trigger for KIND. Prints the new unit id.
    Submit {
        /// Trigger kind, e.g. code-review.
        kind: String,
        /// Value that replaces `{arg}` in the trigger's submit table.
        target: String,
        /// Read a JSON object from stdin and merge it into the new unit's data.
        #[arg(long)]
        json_stdin: bool,
    },
    /// Model benchmark over the classic fix attempts. Read-only. For every pipeline's runs (roles,
    /// agents, prompt variants, tiers) use `kads stats`.
    Bench {
        /// Window: a duration back from now (7d, 12h) or an RFC 3339 time. Default: all time.
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
        /// Print the markdown table instead of JSON.
        #[arg(long)]
        markdown: bool,
    },
    /// Outcome analytics over the runs, decisions and units of any pipeline: attempts, outcomes,
    /// review acceptance, rounds to accept, cost per accepted unit, prompt variants, decision accuracy
    /// and tiers.toml suggestions. Read-only; the suggestions are printed, never written.
    Stats {
        /// Window: a duration back from now (7d, 12h) or an RFC 3339 time. Default: all time.
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
        /// Group the table by role, agent, variant or lane.
        #[arg(long, default_value = "role", value_parser = ["role", "agent", "variant", "lane"])]
        by: String,
        /// One JSON object instead of the tables.
        #[arg(long)]
        json: bool,
        /// Usage rates instead: per account and per model, tokens and cost per hour and day,
        /// sessions, accept rate, cost per accepted unit, quota burn rate and run-out projection,
        /// and prepaid budgets.
        #[arg(long)]
        usage: bool,
    },
    /// Digest of what was accepted, sent back, escalated and trained. Print only.
    Digest {
        /// Window: a duration back from now or an RFC 3339 time. Default 1d (7d with --weekly).
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
        /// Weekly scorecard, with a 7-day default window.
        #[arg(long)]
        weekly: bool,
    },
    /// Snapshot the trains, members, accepted ledger and events into OUT_DIR. Secret-scanned.
    Backup {
        /// Directory that receives the snapshot.
        out_dir: PathBuf,
    },
    /// The flow that drives the supervisor (D-97): `status` shows the mode, the bindings, how many
    /// decisions were compared with the engine's, the last disagreements, and any real state the
    /// flow does not describe.
    Flow {
        #[command(subcommand)]
        command: FlowCmd,
    },
    /// Prove the automation's rules by visiting every state they can reach (D-86): nothing gets
    /// stuck, no two rules contradict, and every written law holds. With no FILE it proves the live
    /// configuration and the instance's flows.toml. A broken law prints the shortest run that
    /// breaks it. Exit 1 when anything is broken.
    Prove {
        /// A flow file to prove instead of the instance.
        file: Option<PathBuf>,
        /// Print the flow being proved (the live configuration written as a flow) and stop.
        #[arg(long)]
        show: bool,
        #[arg(long)]
        json: bool,
    },
    /// Health rules over the config and the store. Exit 1 when any finding is bad.
    Doctor {
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<DoctorCmd>,
    },
    /// Simulate a pipeline on the fake adapter (DESIGN-ROLES §10.2): copy INSTANCE_DIR into a
    /// temporary home, submit the scenario's unit, run dispatch cycles, print the trace and check
    /// the scenario's expectations. Exits 0 when every expectation holds. The instance is not changed.
    Sim {
        /// Instance directory: its config files, prompts/, agents/ and schemas/ are copied.
        #[arg(value_name = "INSTANCE_DIR")]
        dir: PathBuf,
        /// Scenario file (TOML): [sim] submit and max_ticks, [agents.<name>] steps, [expect].
        #[arg(long, value_name = "FILE")]
        scenario: PathBuf,
        /// Keep the temporary home and print its path (for `kads --home <path> task ...`).
        #[arg(long)]
        keep: bool,
        /// Print one JSON object instead of the trace.
        #[arg(long)]
        json: bool,
    },
    /// Run the supervisor: apply config edits, dispatch sessions, run due schedule jobs and send
    /// pipeline notices. Stops on `kads stop`, SIGINT or SIGTERM. One pid file per home.
    Run {
        /// One cycle: start what is due, wait for those sessions, then exit.
        #[arg(long)]
        once: bool,
    },
    /// Ask the running supervisor to stop: it starts nothing new and exits when its own threads
    /// (trains, jobs, thread-mode sessions) finish. Session units keep running and the next
    /// `kads run` adopts them (D-115); `--drain` waits for them too. With no running supervisor this
    /// exits 1 and queues nothing; `--queue` queues the request for the next `kads run` instead.
    Stop {
        /// Queue the stop for the next `kads run` when no supervisor is running.
        #[arg(long)]
        queue: bool,
        /// Also wait for every session unit to finish before the supervisor exits.
        #[arg(long)]
        drain: bool,
    },
    /// Run one dispatched session (D-115). The supervisor starts this inside a transient systemd
    /// unit; `ID` names the launch directory under `<state>/sessions/`. Not for hand use.
    #[command(hide = true)]
    SessionRun { id: String },
    /// The delegate tool of an OpenCode solo driver (D-124): an MCP server on stdio that relays each
    /// call to the broker of the KADS process running the session, over the unix socket PATH. OpenCode
    /// starts it inside the session's jail. Not for hand use.
    #[command(hide = true)]
    DelegateRelay {
        #[arg(long, value_name = "PATH")]
        socket: std::path::PathBuf,
    },
    /// The Agent-tool hook of a Claude solo session (D-127): reads the hook's JSON on stdin, counts the
    /// start in STATE and exits 2 (refusing it, with the reason on stderr) when the agent type is not
    /// one of the `--limit NAME=N` subagents or its budget is spent. Not for hand use.
    #[command(hide = true)]
    AgentBudget {
        #[arg(long, value_name = "STATE")]
        state: std::path::PathBuf,
        #[arg(long = "limit", value_name = "NAME=N")]
        limits: Vec<String>,
    },
    /// Ask the running supervisor to reload the config at its next cycle.
    Reload,
    /// The MCP server agent sessions talk to: `--stdio` serves one session (token in KADS_SESSION),
    /// `--socket PATH` serves supervisors. `kads mcp tools` prints the tool table.
    Mcp(crate::mcp_cmds::McpArgs),
    /// Sandbox profiles (sandboxes.toml): `list`, `show <profile>`, and `test <profile>`, a self-check
    /// of what the profile lets a session write and reach (DESIGN-ROLES §9).
    Sandbox {
        #[command(subcommand)]
        command: SandboxCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum FlowCmd {
    /// Mode, bindings, decisions compared, disagreements, undescribed state. Exit 1 when the flow
    /// is broken, disagrees with the engine, or leaves real state undescribed.
    Status {
        /// Read this store file (a copy of the live one, say) instead of the instance's.
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SandboxCmd {
    /// List the profiles with their backend, worktree mode, network policy and agents.
    List,
    /// Show one profile's settings.
    Show { name: String },
    /// Self-check one profile: writes inside and outside the worktree, into $HOME, and the network.
    Test { name: String },
}

#[derive(Debug, Subcommand)]
pub enum QueueCmd {
    /// Ask the `clef-pass` job to rank every open unit Clef has not ranked on its current scale,
    /// `[intake].rerank_batch` per run, until the pool is done. Resumable: the request and each
    /// unit's rank are in the store. Prints the progress.
    Rerank {
        /// Also re-rank units already ranked before now (a new Clef model, say).
        #[arg(long)]
        all: bool,
        /// Withdraw the request (the sweep still runs where `[intake].backfill` or the single queue
        /// turns it on).
        #[arg(long, conflicts_with = "all")]
        stop: bool,
        /// Only print the progress; record nothing.
        #[arg(long, conflicts_with_all = ["all", "stop"])]
        status: bool,
        /// Also run one bounded clef-pass now, in this process, instead of waiting for the job.
        #[arg(long = "run-now", conflicts_with_all = ["stop", "status"])]
        run_now: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum QuotaCmd {
    /// Per account: admission verdict, latest samples per window, active blocks. Read-only.
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Record one operator-entered usage sample (source "operator").
    Sample {
        /// Account name from accounts.toml.
        account: String,
        /// five_hour | seven_day | rolling | weekly | monthly.
        window: String,
        /// Used percentage of the window.
        pct: f64,
        /// When the window resets, RFC 3339.
        #[arg(long, value_name = "RFC3339")]
        resets: Option<String>,
    },
    /// Run every configured probe once and apply each sample it returns.
    Probe,
}

#[derive(Debug, Subcommand)]
pub enum AccountCmd {
    /// List accounts from accounts.toml.
    List,
    /// Set a manual block on an account until a time.
    Block {
        account: String,
        /// Until: RFC 3339, or a duration from now (6h, 2d).
        #[arg(long, value_name = "RFC3339|DUR")]
        until: String,
        #[arg(long)]
        reason: String,
    },
    /// Clear blocks on an account. Without --kind: limit, infra, reserve and manual. Identity
    /// blocks are cleared only with `--kind identity`, after the profile is fixed.
    Unblock {
        account: String,
        /// limit | infra | reserve | identity | manual.
        #[arg(long)]
        kind: Option<String>,
    },
    /// Check the account's config dir and identity, as a session start would. Starts no session.
    Verify { account: String },
}

#[derive(Debug, Subcommand)]
pub enum AutopilotCmd {
    /// Clear the autopilot off switch.
    On,
    /// Set the autopilot off switch: the autopilot pass does nothing while it is set.
    Off,
    /// Run one autopilot pass now and print what it did.
    Run,
}

#[derive(Debug, Subcommand)]
pub enum TrainCmd {
    /// Run the merge train once. With --dry-run it takes no lock and writes nothing.
    Run {
        #[arg(long)]
        dry_run: bool,
        /// Run even when the train is not yet due.
        #[arg(long)]
        force: bool,
    },
    /// Record a Terra sweep outcome by hand (D-57): status running, complete, failed or error.
    Sweep {
        /// The fix base name, e.g. `050/m0-train-26`. Its last segment keys the record.
        train: String,
        /// The sweep kind, e.g. `buttons` or `session`.
        kind: String,
        /// running | complete | failed | error
        status: String,
    },
    /// Run one sweep command and record it: running first, then complete (exit 0), failed (other
    /// exit) or error (cannot start, or killed by a signal). Give the command after `--`.
    SweepRun {
        /// The fix base name, e.g. `050/m0-train-26`.
        train: String,
        /// The sweep kind, e.g. `buttons` or `session`.
        kind: String,
        /// The command to run, after `--`.
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },    /// List verified train repairs (D-58): id, status, fix base, commit and summary. Read-only.
    Repairs,
    /// Queue a verified repair (D-58). Commits the worktree's edits on top of SOURCE_HEAD, runs the
    /// `[repair]` checks, and records the repair pending on the fix base. A failed check queues
    /// nothing; the worktree keeps its edits for a corrected spec.
    RepairQueue {
        /// The fix base name the repair is for, e.g. `050/m0-train-26`.
        base: String,
        /// The failed train's name (recorded on the repair).
        #[arg(long)]
        train: String,
        /// The failed train's head commit: the repair commit's parent.
        source_head: String,
        /// The repair worktree (create it with `train repair-checkout`).
        #[arg(long)]
        worktree: PathBuf,
        /// JSON file: {"summary": "...", "checks": [...], "supersedes": [...]}.
        #[arg(long)]
        spec: PathBuf,
    },
    /// Create a new repair worktree at REV under `[repair] trees_dir` and print its path. Existing
    /// repair worktrees are never touched.
    RepairCheckout {
        /// The commit, branch or ref the worktree starts from.
        rev: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum TelegramCmd {
    /// Long-poll the bot until killed: messages from allowed users become units, answers go back.
    Serve,
    /// One non-blocking poll and one pass over the open questions, then exit.
    Once,
    /// Check the config, the credentials file (never printed), the trigger, and the bot (getMe).
    Check,
}

#[derive(Debug, Subcommand)]
pub enum WorktreeCmd {
    /// Run the worktree garbage collector once (D-104): strip the build directory of resting and
    /// idle units, remove the worktrees of final units and of old `kads-*` directories no unit
    /// names. Prints each directory, its action, the reason and the size. Live units, dirty trees
    /// and non-`kads-*` directories are never removed.
    Gc {
        /// Print what would be done (with sizes) and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Disk-pressure mode regardless of free space: the idle age for build stripping is 0.
        #[arg(long)]
        pressure: bool,
        /// Show the directories kept too.
        #[arg(long)]
        all: bool,
        /// JSON report.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum StageCmd {
    /// List stages with their schedule and last run.
    List,
    /// Run one stage now, through the same gates a schedule uses.
    Run { name: String },
}

#[derive(Debug, Subcommand)]
pub enum UnitCmd {
    /// Add an operator-entered unit (queued).
    Add {
        /// Unit id, e.g. OP-001.
        id: String,
        /// bug | claim | feature | port | integration | test-fix | doctor.
        #[arg(long)]
        kind: String,
        #[arg(long)]
        title: String,
        /// Tier name from tiers.toml.
        #[arg(long)]
        tier: Option<String>,
        /// Difficulty percentile, 0 = easiest.
        #[arg(long)]
        pct: Option<f64>,
        /// Lower is more urgent.
        #[arg(long, default_value_t = 50)]
        priority: i64,
        #[arg(long)]
        urgent: bool,
    },
    /// List units, optionally filtered.
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        lane: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Explain one unit: its state, and the lanes that could take it (same as `why --unit`).
    Show { id: String },
    /// Set a unit's status. Recorded as an operator action.
    SetStatus {
        id: String,
        /// A unit status, e.g. queued, held, dropped.
        status: String,
        #[arg(long)]
        reason: String,
    },
    /// Move a pipeline unit to a declared step, or to complete, drop, fail or hold, without
    /// evaluating gates. Recorded as an operator event. Refuses classic units.
    Move {
        id: String,
        /// A declared step, or complete, drop, fail or hold.
        step: String,
        /// waiting | pending | running | held | done | dropped | failed.
        #[arg(long, default_value = "waiting")]
        state: String,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// The config journal: config and prompt changes, oldest first.
    History {
        /// Changes at or after this: a duration back from now or an RFC 3339 timestamp.
        #[arg(long, value_name = "DUR|RFC3339")]
        since: Option<String>,
    },
    /// Load and validate every config file.
    Check {
        /// After the check, print each lane's legacy role as the roles model reads it: the roles it
        /// serves, the steps, and the agent.
        #[arg(long)]
        explain_legacy: bool,
    },
    /// Print a JSON Schema for each config file (one file with --file).
    Schema {
        /// One config file, e.g. lanes.toml.
        #[arg(long, value_name = "NAME")]
        file: Option<String>,
        /// Write <stem>.schema.json per file into this directory instead of printing.
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RoleCmd {
    /// List roles.
    List,
    /// Show one role, with its declared outcomes.
    Show { name: String },
    /// Add a role. Creates roles.toml (and pipeline.toml beside it) when absent.
    Add {
        name: String,
        /// scan | decide | work | review | check | integrate | supervise | human.
        #[arg(long)]
        kind: String,
        /// Agent name from agents.toml; the role's agents list starts with it.
        #[arg(long)]
        agent: Option<String>,
        /// Prompt file, relative to the config directory.
        #[arg(long)]
        prompt: Option<String>,
        /// JSON Schema path for the role's output.
        #[arg(long)]
        output: Option<String>,
        /// Executor: generic | builtin:<name> | internal:<name> | command. A human role takes none
        /// (it is written as engine = "").
        #[arg(long)]
        engine: Option<String>,
        /// argv for engine `command`: `--command ./gate.sh --fast`. Takes every word that follows, so
        /// put it last. Given alone, it selects engine `command`.
        #[arg(long, num_args = 1.., allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Copy a role under a new name.
    Clone { src: String, new: String },
    /// Remove a role. Refused while a step or lane still names it.
    Rm { name: String },
    /// Set fields: `role set <name> key=value ...`. Values are TOML literals; anything else is a
    /// string. Dotted keys reach inline tables, e.g. needs.ram_gb=4.
    Set {
        name: String,
        #[arg(required = true, value_name = "KEY=VALUE")]
        assignments: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCmd {
    /// List declared agents.
    List,
    /// Show an agent in expanded form: `pairing:<p>` and `lane:<l>` resolved, subagents included.
    Show { name: String },
    /// Add an agent running one model, or a pairing.
    Add {
        name: String,
        /// Model id from providers.toml.
        #[arg(long, conflicts_with = "pairing")]
        model: Option<String>,
        /// Effort for --model.
        #[arg(long, requires = "model")]
        effort: Option<String>,
        /// Pairing name from pairings.toml.
        #[arg(long, conflicts_with = "model")]
        pairing: Option<String>,
        /// Account from accounts.toml. Claude runners need one.
        #[arg(long)]
        account: Option<String>,
    },
    /// Copy an agent under a new name, subagents included.
    Clone { src: String, new: String },
    /// Remove an agent. Refused while a role still names it.
    Rm { name: String },
    /// Set fields: `agent set <name> key=value ...`, as for `role set`.
    Set {
        name: String,
        #[arg(required = true, value_name = "KEY=VALUE")]
        assignments: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum StepCmd {
    /// List steps with their role, lane pin and routes.
    List,
    /// Add a step. Routes: `--next outcome=target`, repeatable; target is a step, complete, drop
    /// or hold:<reason>. `--from step.outcome` routes an existing step's outcome into this one in
    /// the same edit, so the new step is reachable from the entry.
    Add {
        name: String,
        /// Role from roles.toml.
        #[arg(long)]
        role: String,
        /// Place the step right after this one (default: last).
        #[arg(long)]
        after: Option<String>,
        #[arg(long = "next", value_name = "OUTCOME=TARGET")]
        next: Vec<String>,
        /// Route `<step>.next.<outcome>` to this step, repeatable.
        #[arg(long = "from", value_name = "STEP.OUTCOME")]
        from: Vec<String>,
    },
    /// Remove a step. Refused while a route, the entry or the status map still names it.
    Rm { name: String },
    /// Move a step to sit right after another step (default: first).
    Move {
        name: String,
        #[arg(long)]
        after: Option<String>,
    },
    /// Set fields: `step set <name> key=value ...`. Dotted keys set routes, e.g. next.pass=review.
    Set {
        name: String,
        #[arg(required = true, value_name = "KEY=VALUE")]
        assignments: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PipelineCmd {
    /// Print the pipeline: entry, each step with its role, kind, engine, pin and routes.
    Show {
        /// One line per route: `fix --pass--> review`.
        #[arg(long, conflicts_with = "mermaid")]
        graph: bool,
        /// A Mermaid flowchart (`flowchart TD`).
        #[arg(long)]
        mermaid: bool,
    },
    /// Set fields on the [pipeline] head: `pipeline set name=... entry=["scan"]`.
    Set {
        #[arg(required = true, value_name = "KEY=VALUE")]
        assignments: Vec<String>,
    },
}

#[derive(Debug, Args)]
pub struct LogArgs {
    /// Events at or after this: a duration back from now (20h, 90m) or an RFC 3339 timestamp.
    #[arg(long, value_name = "DUR|RFC3339")]
    pub since: Option<String>,
    /// Events before this, same forms as --since.
    #[arg(long, value_name = "DUR|RFC3339")]
    pub until: Option<String>,
    /// Only events for this lane.
    #[arg(long)]
    pub lane: Option<String>,
    /// Only events for this unit.
    #[arg(long)]
    pub unit: Option<String>,
    /// Only events of this kind, e.g. config_change.
    #[arg(long)]
    pub kind: Option<String>,
    /// Newest N events (0 for all).
    #[arg(long, default_value_t = 100)]
    pub limit: usize,
    /// One JSON object per line.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum LaneCmd {
    /// List lanes.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show one lane in full, with the models it resolves to.
    Show { name: String },
    /// Set `enabled = true`.
    Enable { name: String },
    /// Set `enabled = false`.
    Disable { name: String },
    /// Set fields: `lane set <name> key=value ...`. Values are TOML literals; anything that is
    /// not a TOML literal is taken as a string.
    Set {
        name: String,
        #[arg(required = true, value_name = "KEY=VALUE")]
        assignments: Vec<String>,
    },
    /// Add a new disabled lane running a pairing, or a single model.
    Add {
        name: String,
        /// Pairing name from pairings.toml.
        #[arg(long)]
        pairing: Option<String>,
        /// Model id from providers.toml.
        #[arg(long)]
        model: Option<String>,
        /// Effort for --model.
        #[arg(long, requires = "model")]
        effort: Option<String>,
        /// Account from accounts.toml. Claude runners need one; validation says so otherwise.
        #[arg(long)]
        account: Option<String>,
    },
    /// Remove a lane.
    Remove { name: String },
    /// Copy a lane under a new name; the copy is disabled.
    Clone { src: String, new: String },
    /// Smoke-test a lane before enabling it: one trivial read-only prompt through each side of the
    /// lane's exact runner (adapter, command, jail, account, model). Exit 0 when every side answers.
    Test {
        name: String,
        #[arg(long)]
        json: bool,
        /// Longest one side may run, in seconds (default 300).
        #[arg(long)]
        timeout_s: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PolicyCmd {
    /// List policies.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Set `enabled = true` on a policy.
    Enable { name: String },
    /// Set `enabled = false` on a policy.
    Disable { name: String },
    /// Show a policy and the lanes it currently blocks.
    Explain { name: String },
}

#[derive(Debug, Subcommand)]
pub enum PromptCmd {
    /// Render the prompt a session for this unit and step would receive. Prints the text, then its
    /// sha256 and sources.
    Render {
        #[arg(long)]
        unit: String,
        #[arg(long)]
        step: String,
        /// Agent to render for. Default: the role's first agent, else the unit's lane.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Line diff of two runs' prompt.md.
    Diff {
        /// Run ids, as `kads task` shows them.
        run_a: i64,
        run_b: i64,
    },
}

/// `kads doctor <command>`.
#[derive(Debug, Subcommand)]
pub enum DoctorCmd {
    /// Move units the legacy import left with no automatic way out (D-118): batched and claimed
    /// waits -> queued; legacy driver-error/no-result/escalated -> queued with the imported budget
    /// rows reset; budgets spent only by imported sessions -> reset and queued; plus the autopilot's
    /// settle moves. One audit event per unit; running it again moves nothing. Dry run by default.
    MigrateStuck {
        /// Show what would move and write nothing (the default).
        #[arg(long)]
        dry_run: bool,
        /// Write the moves.
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        json: bool,
    },
}
