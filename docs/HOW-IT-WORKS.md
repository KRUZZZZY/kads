# How KADS works

KADS (KRUZZZZY's Agent Delegation Surface) is a work-queue supervisor for coding agents. It holds a
queue of units of work (bugs, features, ports), starts agent sessions on them (Claude Code, Codex,
OpenCode and others, each through an adapter), checks what each session produced without a model,
has an independent session review it, sends rejected work back, and merges accepted work in batches
through a merge train. One process, `kads run`, does all of it from a directory of TOML files and
one SQLite database.

This page walks through the whole path and says where each piece lives in the source. It was written
against the code at version 0.2.0 (`Cargo.toml`); every `path:line` below was read at that point and
will drift. Paths are relative to the repository root. Where a behaviour is taken from a module's own
documentation and not traced through the code, the text says so.

Other documents: `OPERATIONS.md` is the command reference and runbook, `CONFIG.md` describes every
config key, `ROLES.md` covers roles and pipelines, and `spec/` holds the design, the decision log
(`spec/DECISIONS.md`, entries `D-nn`) and older planning notes. Parts of `spec/`
describe the system before it went live and are out of date; where they differ from this page, the
code is the reference.

Status: KADS has been the live pipeline for one repository (the Zene Studio DAW) since 2026-11-18,
run as a systemd user unit (`kads-zene.service`) with its home in `~/.config/kads/zene`. The copy of
that instance's config in this repository is `instances/zene/`.

## 1. The parts

The workspace has 11 crates under `crates/`. The binary is `kads` (`crates/kads-cli`). A separate
cargo workspace, `gui/`, builds the desktop status window `kads-gui`.

```
                          +--------------------------------------------+
   TOML files in the      |  kads run  (kads-cli/src/supervisor.rs)    |
   home directory         |                                            |
   lanes, accounts,  ---> |  config watcher      kads-core/config      |
   policy, roles, ...     |  schedule jobs       kads-stages/schedule  |
                          |  dispatch engine     kads-dispatch         |
                          |  quota + admission   kads-quota            |
                          |  merge train, CI     kads-train            |
                          |  notices             (notify command)      |
                          +-------+--------------------+---------------+
                                  |                    |
                    starts        |                    | reads and writes
                                  v                    v
   +--------------------------------------+    +---------------------------+
   | one session per start (kads-job)     |    | SQLite store, WAL         |
   |  claim -> worktree -> brief ->       |<-->| (kads-store)              |
   |  adapter -> checks -> route          |    | units, events, sessions,  |
   |                                      |    | runs, ledger, quota, kv   |
   |  +--------------------------------+  |    +-------------+-------------+
   |  | bwrap jail (kads-adapters)     |  |                  ^
   |  |  agent CLI in its own process  |  |                  | read-only
   |  |  group, git push blocked       |  |                  |
   |  |        |  MCP (kads-mcp),      |  |    +-------------+-------------+
   |  |        v  per-session token    |  |    | kads why / status /       |
   |  |  kads mcp --relay -> socket ------+    | health / tui  (kads-ui)   |
   |  +--------------------------------+  |    | kads-gui, panel widget,   |
   +--------------------------------------+    | telegram chat, digest     |
                                               +---------------------------+
```

| Crate | Holds |
| --- | --- |
| `kads-core` | Config types, loading, validation and the reload watcher (`src/config/`), the condition language (`src/expr.rs`), prompt rendering (`src/prompt.rs`), the flow checker (`src/prove/`), record types and shared enums (`src/records.rs`, `src/model.rs`). |
| `kads-store` | The SQLite store: migrations, units, events, sessions, runs, ledger, session tokens. |
| `kads-quota` | Quota probes, per-account admission, limits, failover choice, pacing, prepaid budgets, host resource readings. |
| `kads-adapters` | One adapter per agent CLI, the shared subprocess runner, the sandbox wrapper, per-CLI MCP config writers. |
| `kads-dispatch` | The dispatch engine (gates, selection, ranking, slot groups) and the text behind `why`, `slots` and `plan`. |
| `kads-job` | What happens around one session: the fix run, checks, review, escalation, duet and solo drivers, the generic step runner, the step router, intake. |
| `kads-mcp` | The MCP server sessions use to talk to KADS. |
| `kads-train` | The merge train, its gates, repairs, hosted CI, autopilot, worktree garbage collection, backup. |
| `kads-stages` | Schedules, external stage commands (JSON on stdin and stdout), digest, benchmark, analytics. |
| `kads-ui` | The read-only status snapshot, the view model, health, the terminal UI. |
| `kads-cli` | Every subcommand, the supervisor, session units, doctor, the Telegram chat, the legacy import. |

The supervisor is plain threads and child processes. `tokio` and `axum` are listed in the workspace
dependencies (`Cargo.toml`) but no crate uses them, and there is no web view.

## 2. The supervisor loop

`kads run` is `supervisor::run` (`crates/kads-cli/src/supervisor.rs:350`). At start it:

- loads the config; if the files on disk do not validate, it starts on the last config that did
  (`config-last-good.json` in the state directory) and records the rejection;
- claims the pid file `kads.pid`, one supervisor per home;
- opens the store and refuses to start on one that fails its integrity check, sending one notice;
- adopts sessions a previous supervisor left running (section 6), then releases the claims of
  sessions that are really gone;
- snapshots the database, and tells systemd it is ready.

Then it repeats one cycle every tick (15 s by default, `[global] tick` in `policy.toml`). A panic in
a cycle is caught and recorded and the next cycle runs (`supervisor.rs:428-434`). One cycle is
`cycle_phases` (`supervisor.rs:760`), in this order:

1. **Heartbeat.** Write the tick time to the store; `kads status` and `kads health` read it.
2. **Config.** Poll the config watcher. A change that validates becomes the live config and is
   written to the event log with its diff; one that does not is reported once and the previous
   config stays live (`poll_config`, `supervisor.rs:998`; `reject`, `:1088`).
3. **Control requests.** `kads stop` and `kads reload` write a row in the `control` table; the
   cycle reads it here. A stop request ends the cycle early.
4. **Recovery.** Release units whose session process is gone, unless this process is still working
   on them (`reliability::recover_with`).
5. **Prepaid budgets.** Block an account whose spend has reached its budget
   (`kads-quota/src/budget.rs:91`).
6. **Machine and network samples.**
7. **Check steps.** Pipeline steps of kind `check` run inline, with no session
   (`kads-job/src/check_run.rs`).
8. **Schedule jobs.** For every enabled `[[job]]` in `schedule.toml` that is due: mark it run, then
   run it. `dispatch` and `review` only set a flag for step 9. `train` and `sweep` start a thread.
   Everything else runs to completion on the loop thread (`run_inline_job`, `supervisor.rs:1188`):
   `quota-probe`, `train-watch`, `autopilot`, `digest`, `doctor`, `backup`, `import-new`, `ci`,
   `patrol`, `prevention`, `worktree-gc`, `clef-pass`, and `stage:<name>`. The task names are a
   closed list (`kads-core/src/config/validate.rs:53`). A job inside a pause window uses up its due
   time and is reported as skipped.
9. **Dispatch.** If a dispatch job was due, run one dispatch tick and start the sessions it plans
   (section 5). Otherwise only publish the in-flight set for other processes to read.
10. **Long-session notices, stall detection, health notices.** A stall is "work is waiting, a lane
    could take it, and nothing has started for `[reliability] stall_after`"
    (`kads-cli/src/reliability.rs`).
11. **Notices.** Send new `notify` events through the configured command (section 11).

After each cycle the loop collects finished sessions and pets the systemd watchdog. On SIGINT,
SIGTERM or `kads stop` it stops starting work, waits for its own threads (trains, jobs, thread-mode
sessions) and exits; sessions running as their own systemd units are left running for the next
supervisor to adopt.

`kads run --once` runs one cycle, waits for what it started, and exits.

## 3. The data model

### Store

One SQLite file, `<home>/<state_dir>/kads.db`, opened in WAL mode; opening fails if WAL cannot be
set (`crates/kads-store/src/lib.rs:129-131`). Schema changes are numbered migrations
(`crates/kads-store/src/migrations.rs`), counted in `PRAGMA user_version`. Any number of processes
may read it; `why`, `status`, the TUI and the GUI are readers.

The tables, by purpose:

| Table | Holds |
| --- | --- |
| `units` | One row per unit of work. Indexed columns (status, tier, lane, priority, urgent) plus the full record as JSON. |
| `events` | The audit log. Append-only. |
| `sessions` | One row per agent session: unit, lane, role, account, model, adapter, start, end, state, exit code, run directory, tokens, cost, pid. |
| `runs`, `run_children`, `decisions`, `channel_records` | One row per step attempt of any role, with child runs (subagents, duet turns), the decisions a `decide` role made, and records passed between steps. |
| `ledger_events`, `checkpoints`, `holds` | The issue ledger (below). |
| `reviews`, `accepted` | Review records and the list of accepted work the train merges from. |
| `trains`, `train_members`, `repairs` | Merge train attempts, what each merged, and verified repairs. |
| `quota_samples`, `account_blocks`, `rests` | Usage samples per account and window, blocks on accounts, rests on models and lanes. |
| `gate_results` | The gate outcome of each lane for the last 500 dispatch ticks (`lib.rs:53`, `record_tick` at `:909`). |
| `session_tokens` | Hashes of MCP session tokens. |
| `control`, `kv`, `lanes_runtime`, `config_snapshots` | Stop and reload requests, small keyed state (train lock, fix base, heartbeat), per-lane runtime, applied configs. |

### Units

A unit (`crates/kads-core/src/records.rs:9`) has an id, a kind (`bug`, `claim`, `feature`, `port`,
`integration`, `test-fix`, `doctor`), a status, an optional tier and difficulty (`pct`), a priority,
an `urgent` flag, dependencies, the lane holding it, a round counter, and a free-form `data` object.

The status is a closed enum of 28 values (`crates/kads-core/src/model.rs:48-77`). In a pipeline a
unit also has a position `(step, state)`; for units of the built-in pipeline the position is derived
from the status through the pipeline's `[status_map]` (`crates/kads-dispatch/src/position.rs:22`).

### Events

Every decision is one row in `events`: kind, time, lane, unit, account, actor, a one-line summary
and a JSON payload. Two triggers abort any `UPDATE` or `DELETE` on the table
(`migrations.rs:34-37`), so the log can only grow. Kinds include `dispatch`, `gate`,
`session_start`, `session_end`, `verdict`, `unit_status`, `ledger`, `config_change`,
`config_rejected`, `quota_sample`, `limit`, `failover`, `train`, `notify`, `stall`, `operator`
(`model.rs:237-262`). `kads log` filters it.

### Ledger

Budgets are counted per issue, not per unit or model. A port of a unit (`<id>-portN`) shares the
identity of the original, so every model, lane and port working on one issue draws on one set of
counters, and a hand-off never resets them (`crates/kads-job/src/ledger.rs:1-5`). Before each fix
session `ledger::gate` (`ledger.rs:194`) answers run, exhausted, or diagnostic needed, from
`[budgets]` in `policy.toml` (`max_new_sessions`, `implementation_attempts_per_checkpoint`,
`max_diagnostics`, ...). A unit that keeps ending without a fix gets one read-only diagnostic
session; a new plan is a checkpoint that resets the implementation counter
(`crates/kads-job/src/diagnose.rs`).

### Files on disk

Each attempt has a run directory under `<state_dir>/runs/` with the prompt, the session log, check
output and whatever the session left. For roles on the generic engine the directory is a dossier
(`record.json`, `prompt.md`, `output.json`, `session.log`, `evidence/`, `diff.patch`, `children/`)
mirrored by the `runs` row; the store is the source of truth and the directory is the readable copy
(`crates/kads-job/src/dossier.rs`). Each unit works in its own git worktree under
`repo.worktree_root`.

## 4. Configuration

### Files

The home directory (`--home`, else `$KADS_HOME`, else `~/.config/kads/<instance>`) holds TOML files.
The loader reads a fixed set (`crates/kads-core/src/config/mod.rs:55-79`):

| File | Contents |
| --- | --- |
| `repo.toml` | The repository: path, worktree root, branch naming, build, test and gate commands, the train, negative-control globs, state paths, resource floors. |
| `lanes.toml` | One `[[lane]]` per lane. More lanes may live in `lanes.d/**/*.toml`. |
| `providers.toml` | Models and providers: adapter, command, effort, context cap, prices, concurrency slots, rest and schedule blocks, the sandbox profile. |
| `accounts.toml` | Named accounts (a config directory path, never a secret), `[[failover]]` edges, protected hours, prepaid `[[budget]]`s. |
| `quotas.toml` | Which usage windows to probe for which account, how, and what to do when a sample is stale. |
| `pairings.toml` | Duet pairings: a lead model and a worker model. |
| `tiers.toml` | Difficulty bands to tier names, and the escalation ladder per unit kind. |
| `policy.toml` | Global caps, budgets, review rules, named policies (holds and preferences), ranking, admission, notifications, reliability, CI. |
| `stages.toml` | External stage commands. |
| `schedule.toml` | `[[job]]` entries: a task and when it runs (`every 5m`, `at 09:00`, `manual`, `on:<event>`), pause windows, quiet hours. |
| `agents.toml`, `roles.toml`, `pipeline.toml`, `sandboxes.toml` | The roles model (below). Optional. |
| `flows.toml` | The automation's rules written as a checkable model (section 10). Optional. |

A lane is the unit people edit most (`crates/kads-core/src/config/lanes.rs:15`): a name, the unit
kinds it takes, a role (`fix` or `review`), a runner (one model with an effort, or a pairing), an
account, the tiers it serves, an optional slot group, `max_open`, a priority, resource needs and an
optional `when` condition. Conditions here and in policies use one small expression language
(`crates/kads-core/src/expr.rs`).

### Validation and hot reload

`ConfigSet::load` (`config/mod.rs:335`) parses every file and then `validate`
(`config/validate.rs:218`) checks the set as a whole: references between files, closed lists,
ranges, prompt templates that must render, and, when `flows.toml` exists, that the flow compiles and
its laws hold (`validate.rs:2754-2790`). Errors carry file, line and column (`mod.rs:199`).

The watcher (`config/watch.rs`) compares the length and modification time of every config file on
each poll, which is cheap when nothing changed. On a change it re-reads and re-validates everything.
A valid set replaces the live one. An invalid set is rejected, the previous one stays live, and the
same bad content is reported once, not on every poll. There is no restart to apply an edit.

`kads config check` runs the same load and validation by hand. `kads lane ...`, `kads policy ...`
and friends edit the TOML in place and keep comments (`config/edit.rs`); a value that fails
validation leaves the file unchanged.

### The embedded classic pipeline and a home-defined pipeline

A pipeline is steps, each run by a role, with routes from each outcome to the next step. Four nouns
describe it: an **agent** (`agents.toml`: a model on an adapter, its tools and sandbox), a **role**
(`roles.toml`: a kind, an engine, prompt files, an output schema), a **step** (`pipeline.toml`: a
role and `next = { outcome = target }`), and a **sandbox** profile (`sandboxes.toml`). Role kinds are
`scan`, `decide`, `work`, `review`, `check`, `integrate`, `supervise` and `human`
(`config/roles.rs:167`).

When a home has neither `roles.toml` nor `pipeline.toml`, the loader uses a pipeline compiled into
the binary, `crates/kads-core/src/config/classic.toml`: three steps, `fix` (engine `builtin:fix`),
`review` (`builtin:review`) and `integrate` (`internal:train`), and the `[status_map]` that turns a
unit status into a position. `kads init` writes that kind of home by default.

A home that writes its own files can add steps and roles. Roles with engine `generic` run through
one step runner (`crates/kads-job/src/agent_run.rs:113`) and are routed by
`crates/kads-job/src/pipeline.rs`. The Zene instance does both: its `fix`, `review` and `integrate`
steps keep the built-in engines, and it adds generic steps for bug-finding scans, triage of hosted
CI failures, review of train repairs, and a long-lived `supervise` step that watches the train
(`instances/zene/roles.toml`, `instances/zene/pipeline.toml`). `examples/pipelines/minimal/` and
`examples/pipelines/code-review/` are smaller whole instances, and `kads sim` runs one end to end on
the fake adapter with no model call.

## 5. Dispatch

A dispatch tick answers one question per lane: start a session now, and on which unit, or not, and
why not. The engine is pure. It reads a `World` assembled from the store
(`crates/kads-dispatch/src/world.rs`) and the config, and returns a `Plan`: one `GateResult` per
lane and a list of starts (`crates/kads-dispatch/src/engine.rs:307`). Tests build the `World` by
hand, so gates never touch SQLite.

### Lane order and one start per lane

Lanes are sorted by `cost_rank` (lanes with one first, cheapest first), then `priority`, then the
lane dispatched longest ago (`engine.rs:311-318`). With `[admission] enabled`, the next lane is
instead the one whose difficulty band is furthest below its share, re-judged after every start. Each
lane may plan at most one start per tick, and a unit planned by one lane is claimed for the rest of
the tick.

### Selection

For each lane the engine first selects a candidate unit (`select`, `engine.rs:2012`), then runs the
gates. A fix lane's candidates fall into three classes, and an earlier class always wins
(`engine.rs:151-169`):

1. `own-rework`: a unit this lane already holds that came back for rework, retry or a check bounce;
2. `unowned-rework`: rework or retry whose lane no longer exists or holds nothing;
3. `queued`: a fresh queued unit.

Within the winning class the order is lexicographic over the terms of `[ranking]`; with no
`[ranking]` it is urgent first, then priority, difficulty and age
(`crates/kads-core/src/config/policy.rs:344`). `kads rank` prints the candidates with each term's
value.

Candidates are filtered before ranking: the lane's kind and tiers, unmet dependencies, policies
that prefer or hold certain work, and two rules about who a lane is
(`crates/kads-dispatch/src/strength.rs`):

- **Strength floor.** A unit promoted off a lane carries `min_strength`; only a strictly stronger
  lane may take it, and among those only the lowest rung.
- **Independent review.** A review lane never takes a unit that a model of its own family worked
  on. There is no fallback to a same-family reviewer; the unit waits.

Each filter counts what it removed, so a lane with no work can say "136 ready, 0 match tiers
[...]" and not only "no work".

### Gates

The gates run in a fixed order and the first one that fails is the lane's answer
(`engine.rs:39-74`, 34 gates). A refusal carries the gate name, a sentence with the numbers, when it
clears if that is known, the evidence as JSON, and the config key that would change the outcome.

| Group | Gates |
| --- | --- |
| The lane itself | `enabled`, `pause_window`, `infra_hold`, `network`, `policy_hold`, `sweep_gate`, `slot_group`, `max_open` |
| Its account | `account_available`, `account_protect`, `weekly_reserve`, `account_brake`, `quota_window`, `pace` |
| Its model and provider | `lane_resting`, `provider_resting`, `model_slots`, `schedule_block` |
| The queue | `queue_has_work_for_tiers`, `claim_conflict` |
| Shared capacity | `global_cap`, `account_cap`, `outside_ceiling`, `band_capacity`, `band_floor`, `review_backlog`, `build_pool`, `memory_pressure`, `memory_budget`, `ram_floor`, `disk_budget`, `disk_floor`, `btrfs_floor`, `start_gap` |

The lane's own conditions come first and shared capacity last on purpose: a lane that is
quota-blocked or has no work is explained by that, not by "the global cap is full".

When a flow drives the supervisor (section 10) a 35th answer, `flow`, can refuse a start that passed
every gate (`engine.rs:384-430`).

### Slot groups

Lanes that share a `slot_group` share one open slot (`gate_slot_group`, `engine.rs:825`). A lane in
a group waits while another member has a session running. Whether a unit waiting for review still
holds the group is the lane's `holds_slot_in_review` (default false). The default is no groups, so
lanes run in parallel up to `[global] max_concurrent` fix sessions and `max_reviews` reviews.

### `why`, `plan`, `slots`

These three commands run the same tick the supervisor runs
(`crates/kads-cli/src/dispatch_cmds.rs:65`) and print it
(`crates/kads-dispatch/src/explain.rs`):

- `kads why [LANE]` prints, per lane, running, would start, or blocked, with the gate, the numbers,
  when it clears and the key to edit. `kads why --unit <ID>` explains one unit: where it is and
  which lanes could take it. `kads why --train` explains the merge train.
- `kads plan` prints the starts a tick would make and writes nothing; `--record` stores the gate
  results and one event, and still starts nothing.
- `kads slots` prints global counts, slot groups with their holders, and per-lane occupancy.

Because the explanation is the engine's own output and not a second implementation, it cannot
disagree with what the supervisor does.

## 6. The life of a session

### Start

For each planned start the supervisor writes a `dispatch` event and launches the session
(`supervisor.rs:1407`). There are two modes (`[sessions] mode` in `policy.toml`):

- `unit` (the default): the session is its own transient systemd user unit, started with
  `systemd-run` into a slice with a memory limit, running `kads session-run <id>`. A supervisor
  restart, update or crash does not stop it; the next supervisor adopts units still running and
  collects the outcome of ones that ended meanwhile (`crates/kads-cli/src/session_unit.rs`).
- `thread`: the session runs on a supervisor thread. A supervisor that was not started by a systemd
  service (a terminal, a test) uses threads whatever the setting, and says so once
  (`crates/kads-core/src/config/sessions.rs:17-19`).

### The fix run

For a unit at the built-in fix step, `run_fix` (`crates/kads-job/src/run.rs:161`) does, in order
(`attempt`, `run.rs:252`):

1. **Claim.** Move the unit to `fixing` and take it for the lane in one transaction
   (`Store::claim_unit`, `kads-store/src/lib.rs:443`). If another process got there first, nothing
   happens.
2. **Budget gate.** The ledger says run, exhausted (the unit is held) or diagnostic needed.
3. **Worktree.** Create or reuse the unit's worktree and branch, and merge the current fix base
   into it, so each round starts from the newest integrated line.
4. **Prepare.** Run the repository's own configure-and-build so the session starts on a tree that
   builds. A failure here holds the unit as `blocked-build`; it is not an attempt.
5. **Brief.** Compose the prompt (below) and write it to the run directory.
6. **Session.** Hand the request to the adapter.
7. **Record.** Write the session row with how it ended, tokens and cost.
8. **Decide.** A session that does not count leaves the unit as it was (section 8). A counted one
   goes to the checks (section 7).

If anything fails after the claim, the unit goes back to the status it had before, unless it has
already moved on (`run.rs:206-232`).

### Brief and prompt

For the built-in fix engine the brief is a template file, `<home>/<prompts_dir>/fix.md`, with a
built-in fallback; placeholders are expanded in a single pass, so text inserted for one placeholder
is never expanded again (`crates/kads-job/src/brief.rs`). It carries the unit's text, the notes from
earlier rounds (review findings, check failures), and the repository's rules files, each cut to
6,000 characters (`brief.rs:30`).

For roles with their own prompt files, the prompt is the agent's files, then one of the role's
files, then the step's `prompt_extra`. Each part is a minijinja template rendered in strict mode: an
unknown variable is an error at render time and, through validation, at config load
(`crates/kads-core/src/prompt.rs`). Files are read on every render, so an edit takes effect on the
next session. `kads prompt` renders and compares prompts without running anything.

### Adapters

An adapter turns a session request into a command line and reads the CLI's output
(`trait Adapter`, `crates/kads-adapters/src/adapter.rs:52`). Adapters exist for `claude`,
`opencode`, `codex`, `vibe`, `clef` (a local decision model over HTTP, no child process), `command`
(any script) and a scripted `fake` used by the tests (`crates/kads-adapters/src/lib.rs:51-61`).

All of them go through one runner (`adapter.rs:101`):

- **Account first.** `effective_account` checks the account's config directory and, where
  configured, an identity command, before anything is spawned. A mismatch aborts the start with
  nothing spent.
- **Clean environment.** The child's environment is cleared. It inherits seven variables from the
  parent (`adapter.rs:27`) plus what the adapter, the provider config and the request add.
- **Push blocked.** `no_push_env` (`adapter.rs:362`) sets git config through environment variables
  so every push URL is rewritten to an invalid scheme and `push.default` is `nothing`. It is applied
  twice, the second time last, so nothing can switch it back. The code comment is plain that this
  guards against accidental pushes and is not isolation: a process can overwrite its own
  environment. Isolation is the sandbox.
- **Own process group.** The child is spawned with `process_group(0)` (`adapter.rs:155`). A stop
  signals that group and nothing else; KADS never kills by process name (`adapter.rs:521-528`).
- **Caps while it runs.** Each stdout line goes to the adapter's `on_line`, which tracks usage and
  can stop the session at a context, request or cost cap. The runner also stops a session that
  produces no first event, goes quiet, passes its wall-clock limit, or loops: a log-content detector
  recognises the same line or block repeating (`crates/kads-adapters/src/loop_guard.rs`).
- **Outcome.** `Completed`, `Refused`, `Limit`, `Transient`, `Killed`, `Stalled` or `DriverError`
  (`crates/kads-adapters/src/types.rs:139`).

### Sandbox

A provider names a sandbox profile, and the runner wraps the session command in it
(`ProviderSandbox`, `crates/kads-cli/src/runners.rs:68`; `wrap`,
`crates/kads-adapters/src/sandbox.rs:75`). The implemented backend is bubblewrap (`bwrap`): new
user, pid, ipc and uts namespaces always, a network namespace when the profile's `net` is `deny` or
`loopback`, the filesystem read-only except the paths in `fs.write`, and account config directories
bound read-only last so they stay read-only even inside a writable path. For a session the worktree
is writable only when the session is a write session; the run directory and a private `tmp` are
always writable. The environment is reduced to the profile's allowlist.

Other backends: `haiku-exec` (no prefix; the jail is an external wrapper's), `none` (only for an
agent marked `unsandboxed = true`), and `landlock`, which is refused as not implemented
(`sandbox.rs:1-15`). bubblewrap cannot report what it denied, so violations are read from the
session log afterwards, best effort. `kads sandbox test <profile>` checks what a profile lets a
session write and reach.

### MCP

Sessions of generic roles talk to KADS through an MCP server (`crates/kads-mcp`): JSON-RPC 2.0,
newline-delimited, over stdio or a unix socket.

- **Token.** Before the session starts, the step runner mints a random token for that one run, with
  an expiry of the role's timeout plus ten minutes (`issue_session`,
  `crates/kads-job/src/agent_run.rs:1256`). Only its SHA-256 is stored
  (`crates/kads-store/src/token.rs`). The token resolves to a scope: the run, unit, step, role, role
  kind and agent.
- **Transport.** The server runs outside the jail on a socket in the run directory, and the CLI
  inside the jail starts `kads mcp --relay <socket>`, because a jail has neither the config nor the
  store. The CLI's MCP config file is written into the run directory with mode 0600.
- **Allow-lists.** Every `tools/call` passes two checks: the tool must be listed for the role's
  kind, and the agent's `tools` allowlist must match the tool name
  (`crates/kads-mcp/src/registry.rs:250`). A role may grant extra read-only tools.
- **Audit and limit.** Every call, allowed or refused, is one event. A run may make at most 200
  calls (`crates/kads-mcp/src/server.rs:26`).

The tools cover reading the task, reporting progress, submitting findings, decisions and results,
attaching evidence, calling a subagent, holding a unit, asking a person, and read-only views of
status, agents, `why`, units and the train. `kads mcp tools` prints the table.

Two caveats. The built-in fix and review engines do not issue a token; their sessions report through
files (the fixer's report, the reviewer's verdict block). And the crate's own header says the MCP
protocol version and `initialize` shape were written from memory (`crates/kads-mcp/src/lib.rs:5-6`);
treat compatibility with a given CLI version as unverified.

## 7. Checks, review and rework

The lifecycle of a unit in the built-in pipeline, by status:

```
   intake --> queued <----------------------------------------------+
                |                                                   |
                | a fix lane claims it                              |
                v                                                   |
   +--------> fixing ----> refused, limit, transient, stall:        |
   |            |          not an attempt, the unit goes            |
   |            |          back to the status it had                |
   |            | counted session                                   |
   |            v                                                   |
   |   submit check, proof, negative control (no model)             |
   |            |                    |                              |
   |            | a check fails      | all pass                     |
   |            v                    v                              |
   +-------- precheck              in-qa                            |
   |         (bounce; a repeat       |                              |
   |          failure escalates) ----|------------------------------+
   |                                 | a review lane claims it      |
   |                                 v                              |
   |                             reviewing                          |
   |                             |   |   |                          |
   |      founded rejection      |   |   | rounds exhausted:        |
   +-------- rework <------------+   |   +--- escalate to the next -+
                                     |        tier or a stronger lane
                                     | accept
                                     v
                                 accepted --- merge train ---> integrated
                                     |
                                     +-- conflict with the fix base:
                                         a port unit rebases it

   Side exits, each with a recorded reason: held, blocked-build,
   blocked-diagnostic, budget-exhausted, human-queue, deferred, parked,
   dropped.
```

### Submit check

After a counted session the fix run inspects the branch without a model (`submit_check`,
`crates/kads-job/src/checks.rs:807`). One row per check: there are commits on the branch, the
worktree is clean, the fixer's report exists, a regression test was added or changed (or the claim
was closed without one), the scope guard (product files changed outside the finding's neighbourhood,
or a large patch), configured pattern rules over the added lines, and an optional external command.
With `[proof] enabled` a proof-manifest row is added: the session must leave a manifest naming its
claim and the artefacts that show it, and the check decides what the claim needs from the fixer's
verdict and the changed files, not from the manifest's own words (`crates/kads-job/src/proof.rs`).

### Negative control

A regression test proves a fix only if it fails without the fix. `negctl`
(`checks.rs:488`) takes the product files the branch changed (by `[negctl] product_globs`), reverts
only those to the fix base, builds and runs the tests whose files the branch changed, then restores
the product files and runs them again. Product files are restored on every path, including a panic
(`checks.rs:432-447`).

The verdict has three values (`checks.rs:449`):

- `Proven`: the tests fail without the change and pass with it.
- `NotProven`: the tests pass without the change, so they prove nothing. The unit bounces.
- `NotJudged`: the check could not decide. This covers no product change, no changed test, a dirty
  tree, a timeout, and a **build failure** on either side.

The last case matters. A tree that does not build without the fix also "fails", and counting that
as a red test would accept fixes whose test never ran. A build failure is therefore never proof and
never a bounce; only a test that ran and passed without the fix sends the unit back
(`run.rs:754-761`). Older documents name the two cases `TestRed` and `BuildFailed`; in the code they
are `Proven` and a `NotJudged` reason.

### Bounce and repeat failure

A failed check sends the unit to `precheck` with the failures as its notes, back to the same lane
(`bounce`, `run.rs:916`). With `[checks] on_repeat_failure = "escalate"`, the checks run on every
round and a unit that fails them more than `max_bounces` times is escalated instead of reaching a
reviewer (`check_failed`, `run.rs:878`), so a unit failing a deterministic check never spends a
review session. Without that setting a unit that bounced once skips the check next time and goes to
review whatever it says.

### Review

A unit that passes becomes `in-qa`. A review lane claims it and runs a fresh session on the unit's
worktree (`crates/kads-job/src/review_job.rs:81`). The reviewer answers with a structured verdict;
`review::decide` (`crates/kads-job/src/review.rs:242`) turns it into a decision:

- **Allowed verdicts.** Fixes and features: `ACCEPT`, `ACCEPT-NOTE`, `REWORK`, `REJECT`. Claims:
  `CONFIRM`, `DISPUTE`. `ACCEPT-FIXED` where small reviewer fixes are enabled. A verdict its review
  kind does not allow is unusable (`review.rs:83`).
- **Unusable answers.** No parsable verdict, a non-zero exit with an accept, a dirty worktree, or a
  moved HEAD without `ACCEPT-FIXED`. Two in a row escalate as `QA-ERROR`.
- **Evidence-only rejection.** A rejection must list blocking entries, and each entry counts only if
  its category is in a closed list, its `what` is not empty and its evidence matches
  `[review] evidence_regex` (`founded`, `review.rs:123`). A rejection with no founded entry is sent
  back to the reviewer once with its own answer; if the second answer still has none, the unit is
  accepted with a note and the rejection is recorded as unfounded (`review.rs:325-353`). A reviewer
  cannot send work back on an opinion.
- **An accept that lists founded blocking entries is a rejection.**
- **Reviewer fixes.** A reviewer may make one small fix. It is kept only if it passes the small-fix
  limits; otherwise its commits are saved as a patch and dropped, and the dropped commit is the
  evidence for the rework.
- **Usage limit.** A review cut short by a limit is cancelled and not counted.

An accept commits the unit, its row in `accepted`, the review record and the events in one
transaction (`Store::commit_accept`, `kads-store/src/lib.rs:1030`). With
`[review] two_stage_features`, a feature that passes code review moves to `feature-verify` for a
second review before it is accepted.

### Rework rounds and escalation

A founded rejection sends the unit to `rework` with the findings as notes, and the lane that holds
it takes it first (class `own-rework`). Rounds are limited (`[global] max_rounds_bug`,
`feature_max_rounds`); a rejection at the last round escalates.

`escalate` (`crates/kads-job/src/escalate.rs:93`) moves a unit up, never down:

- If the lane has a strength, the unit gets `min_strength` at least that high and waits for the
  next rung of stronger lanes. If no enabled lane is stronger, it goes to the ladder's terminal rung.
- Otherwise it steps along `tiers.toml`'s ladder for its kind: the next tier, or `human` (status
  `human-queue` and one notice), or `defer`.

The branch is kept across the move, and the round counter restarts for the new rung.

### Duet and solo drivers

A lane's runner is one model, a duet, or a solo driver with subagents.

- **Duet** (`crates/kads-job/src/duet.rs`): a pairing from `pairings.toml`. A lead model plans and
  reviews with read-only calls; a worker model edits, builds, tests and commits, one fresh session
  per packet of work. KADS orchestrates the turns and keeps each call's prompt and files under the
  run directory (`duet/NN-<role>/`, `duet/calls.jsonl`, `duet/summary.json`).
- **Solo** (`crates/kads-job/src/solo.rs`): one driver model that may hand bounded work to weaker
  models itself. A Claude driver gets Claude Code's own subagents, restricted to the configured
  ones, with a hook that counts and refuses starts past the budget (`kads agent-budget`). An
  OpenCode driver gets one delegate tool per subagent, served by `kads delegate-relay`.

A solo driver's subagents are recorded as their own session rows (`run.rs:1091`). How duet and
solo sessions count against slots and budgets was not traced for this page.

## 8. Quota and accounts

### Samples and probes

An account is a named login (`accounts.toml`): a provider and a config directory path. KADS never
reads credentials; it hands the path to the child. Usage is tracked per account and per window:
`five_hour`, `seven_day`, `rolling`, `weekly`, `monthly` (`crates/kads-core/src/model.rs:268`).

Samples come from probes (`crates/kads-quota/src/probe.rs:356-371`): `command` (run an argv, parse
its JSON), `file`, `json-file`, and `session_log` (read usage a provider writes into its own logs).
The `quota-probe` schedule job runs them. Probes only produce samples; `apply_sample`
(`crates/kads-quota/src/limits.rs:28`) records each and sets a limit block when a window is at its
limit, and `clear_limits` (`limits.rs:165`) removes blocks that have expired or been superseded by a
newer sample, so every limit has a way to clear. `kads quota sample` records one by hand.

### Admission

`admit_session` (`crates/kads-quota/src/admit.rs:382`) answers whether a session may start on one
account now. The verdicts (`admit.rs:98`): `Ok`, `Unknown`, `Disabled`, `Identity`, `Limit`,
`Infra`, `Reserve`, `Manual`, `Stale`, `Brake`, `Protected`, `WeeklyReserve`. Each maps onto one of
the account gates of section 5, so `kads why` names it.

- **Per account.** Every check looks only at the account it is asked about. A limit on one account
  never blocks a lane on another.
- **Brake.** A percentage below the limit at which new starts stop, so running sessions have room
  to finish.
- **Stale data.** A sample older than its window's `stale_after_s` is handled as `quotas.toml`
  says: `assume_ok`, `assume_limited` or `use_last`. It is shown as stale, never silently trusted.
- **Protected hours and weekly reserve.** An account can name hours in which its owner uses it by
  hand; no session is admitted that could put usage into a five-hour window overlapping them, and a
  share of the weekly window is kept back (`crates/kads-quota/src/protect.rs`).
- **Pacing.** A paced account lowers its own ceilings step by step when the burn rate would exhaust
  the weekly window before it resets (`crates/kads-quota/src/pace.rs`).
- **Prepaid budgets.** Spend is summed from session cost; reaching the budget blocks the account
  until the budget is raised (`crates/kads-quota/src/budget.rs`).

### Failover

A lane's `account` is authoritative. `[[failover]]` in `accounts.toml` is a one-way edge `from` to
`to`. The account is chosen afresh at every session start (`choose_account_session`,
`admit.rs:530`): the lane's own account whenever it is admitted, and the first admitted failover
target only while the lane's account is quota-blocked. A unit that once ran on the failover account
goes back to the lane's account as soon as it is available. The pin recorded on the unit is history
and is never consulted. A running session is never moved. A start through an edge is marked
`via_failover` in its `dispatch` event.

### Refused sessions are not attempts

Only a session that completed, or was stopped at a context, request or cost cap or by the loop
detector, spends an attempt (`counts_as_attempt`,
`crates/kads-adapters/src/types.rs:152`). A refusal, a usage limit, a transient provider error, a
stall or a cancellation leaves the unit in the status it had, with no budget or round spent
(`run.rs:589-607`). A driver error (the session could not run at all) is handled apart: the unit
becomes `driver-error` (`run.rs:585-587`).

What an uncounted session does leave behind is handled by `settle_uncounted` (`run.rs:987`,
`crates/kads-quota/src/rate_limit.rs`), which goes by what the message says, not its HTTP status:

- a **plan limit** blocks the account for the window it names, until the reset it names. If a fresh
  sample shows the account well below its limit, the limit belongs to the model, and only the model
  rests;
- a **transient rate limit or overload** rests the model for the `Retry-After` it carries, else for
  a backoff that grows per account and model;
- **provider trouble** rests the provider or lane for a while.

## 9. The merge train

Accepted work is not merged one unit at a time. A train (`crates/kads-train/src/train.rs:153`)
takes a batch of accepted branches, merges them onto a new branch, proves the result, and only then
moves the **fix base**, the branch every new worktree starts from. One train runs at a time, under
the kv key `train.lock` (`train.rs:45`). The `train` schedule job starts it on its own thread; with a
`[build_pool]` configured it waits for a free build slot (`supervisor.rs:1163-1178`).

The sequence (`run_locked`, `train.rs:198`):

1. **Preflight.** Read the fix base. Refuse to start if a configured list file is missing. If the
   train worktree is dirty with the train's own leftovers, save and clean them; if it holds
   something else, postpone, since that may be a person's work.
2. **Select.** Read the accepted rows, oldest first, with any branches listed in `first_file`
   leading and those in `exclude_file` left out. Units already contained in the base are skipped.
3. **Due.** A train is due when at least `min_candidates` wait or the oldest has waited
   `max_wait_h` (`[train]` in `repo.toml`), or a verified repair is pending. With
   `[train.freshness]` a train may start early when enough waiting branches have gone stale against
   the base. Otherwise the verdict is `NotDue`.
4. **Disk.** Postpone when free space is below the floor.
5. **Dry run.** Test-merge each candidate against the fix base, looking at up to `scan_factor` x
   `max_merges` candidates so the train fills its slots with branches that merge cleanly. A branch
   that conflicts is not merged: its issue gets a port unit that puts the fix back on the newest
   line (`crates/kads-train/src/port.rs`), and after `max_port_attempts` conflicts the unit is held.
6. **Merge.** Create the train branch (an existing branch of the same name is renamed, never
   deleted) and merge the survivors one by one. Then apply verified repairs pinned to this base.
7. **Build and bar.** Build the tree and run the test bar (`[train] bar_command`), compared with a
   baseline of tests known to fail on the base line. A new failure is first rerun alone; a pass
   alone is recorded as flaky. A real failure is pinned to a merge, by the files a compile error
   names or by bisection, that merge is taken off, the unit is sent back, and the train is built and
   barred again. Nothing promotes on a bar that did not run on the tree that promotes
   (`train.rs:445-447`).
8. **Gates.** Each configured gate is a command whose output has one row per gate id with `PASS`,
   `FAIL` or `SKIP`. The rows are compared with the last good run; a regression fails the train
   (`crates/kads-train/src/gate.rs`).
9. **Promote.** Record the display version, mark the merged units `integrated`, and write the fix
   base last. That write is the commit point: everything before it can be redone, and a crash before
   it leaves the old base in place.

Every attempt ends in one of five verdicts (`crates/kads-train/src/verdict.rs:8`): `NotDue`,
`Postponed` (with what clears it), `Promoted`, `Failed` (a check blocked promotion; the base did not
move) or `Aborted` (something broke mid-train).

Around the train:

- **Doctor.** After repeated failures with the same signature that could not be pinned, a
  diagnosis-only session is asked which merged branches cause it. Its answer is checked against the
  failing train's merge set and applied as port jobs; it never edits or builds
  (`crates/kads-train/src/doctor.rs`).
- **Supervise hand-off.** With `[train.handoff]` on, a failed, aborted or long-postponed train is
  handed once to a long-lived `supervise` step as a unit (`crates/kads-train/src/handoff.rs`,
  `crates/kads-job/src/agent_run/supervise.rs`). That session may make a repair: a commit on top of
  the failed train's head, queued only after structured checks pass
  (`crates/kads-train/src/repair.rs`), and, when configured, reviewed by a different model before
  the next train applies it under its full bar and gates.
- **Train watch.** Notices for a train running too long, refused the same way repeatedly, or
  postponed for hours (`crates/kads-train/src/watch.rs`).
- **Autopilot.** Small rules run on a schedule. It moves units between statuses the pipeline already
  uses, lowers the bar's job count after a train was killed for memory, and raises alerts. It never
  runs a model and never deletes (`crates/kads-train/src/autopilot.rs`). `kads autopilot off`
  switches it off.
- **Hosted CI.** Off by default. When enabled, a configured command submits the promoted base (and
  optionally each candidate) and a watch step polls the results and files one urgent unit per
  distinct failure (`crates/kads-train/src/ci.rs`, `ci_watch.rs`). KADS itself runs no `git push`;
  the configured command is the one place a push happens, gated by a named policy and a secret
  scan.
- **Housekeeping.** A worktree garbage collector strips build directories of idle units and removes
  the worktrees of finished ones (`crates/kads-train/src/worktree_gc.rs`); `kads backup` writes a
  secret-scanned snapshot of the train state.

## 10. Flows and `kads prove`

A pipeline with holds, retries, caps and a train can deadlock in ways no single rule shows: a hold
whose release condition nothing produces, two rules that answer one event differently. `flows.toml`
describes the automation as a small model, and `kads prove` checks that model exhaustively
(`crates/kads-core/src/prove/`; guide in `spec/FLOWS.md`).

A flow has `[[process]]` tables (a kind of thing with states, an instance count and bounded
counters), `[[var]]` shared variables with fixed ranges, `[[rule]]` tables (one thing that can
happen: move an instance from a state to a state when a condition holds), and `[[law]]` tables.
Because every range is finite, the checker visits every reachable state
(`prove/check.rs:391`); a law that passes cannot be broken by any order of events the rules allow.

Checked with no law written: no counter leaves its range, no two rules contradict, nothing gets
stuck, everything can always come to rest, and every rule can fire. A law is one of `never`,
`always_possible` or `leads_to`. A broken law prints the shortest run that breaks it.

`kads prove` with no file proves two things: the live configuration translated into a flow
(`prove/derive.rs`: pipeline steps, outcomes, round limits, whether anything is switched on to run
each step) and the home's `flows.toml`. Validation runs the same check when the config loads, so an
edit that makes the flow unsound is rejected like any other invalid edit.

A flow can also be bound to the real store (`prove/drive.rs`, `crates/kads-dispatch/src/flow.rs`):
processes to units, the train and sweeps, states to real positions, variables to real counts, rules
to the supervisor's own actions. `[flow] drive` then selects:

- `off`: the flow is only proved;
- `shadow`: for every start, route and promotion the supervisor also asks the flow, and records a
  `flow_disagreement` event when the answers differ;
- `on`: the flow's answer decides.

The proof is small-scope: it holds for the model's instance counts and counter ranges, while the
supervisor evaluates the same guards over the real units, whatever their number. `kads flow status`
shows the mode, the bindings, decisions compared, disagreements and any real state the flow does not
describe.

## 11. Observability

Everything below reads the store; none of it needs the supervisor's cooperation beyond the
heartbeat and the in-flight set it publishes each cycle.

| Command | Answers |
| --- | --- |
| `kads why` | Why each lane starts or waits (section 5). The first thing to run when nothing is happening. |
| `kads status` | Queue counts, running sessions, lane and account state, recent events. `--json`, `--view-model`, and `--panel` for a desktop widget. |
| `kads agents` | Every agent working now: phase, unit, lane, model, account, elapsed, tokens, cost. |
| `kads health` | One verdict. Green only when dispatch ticked recently, every enabled job ran within its interval, no lane failed its last sessions in a row, nothing is stuck, the config on disk is the live one, and the store passes its integrity check (`crates/kads-ui/src/health.rs:304`). Exit 0 green, 1 red, 3 draining. Each red line carries its fix. |
| `kads doctor` | Health rules over config and store: a policy that blocks on a condition nothing produces, units with no automatic way out, and similar (`crates/kads-cli/src/doctor.rs`, `stuck.rs`). Read-only; exit 1 on a bad finding. |
| `kads log` | The event log, filtered by time, lane, unit or kind. |
| `kads task`, `kads tasks` | One unit's dossier: its runs, decisions and key events. |
| `kads stats`, `kads bench`, `kads digest` | Outcome analytics, a model benchmark, and a plain-text digest of what was accepted, sent back, escalated and merged. |
| `kads tui` | A terminal view (`crates/kads-ui/src/tui.rs`). |
| `kads-gui` | A desktop window over the same snapshot (`gui/`, a separate cargo workspace). Read-only over a home. |

**Notices.** Anything that wants a person's attention writes a `notify` event with a category and a
severity. The supervisor sends new ones through an external command, the argv in `[notify]` of
`policy.toml`; `targets` route categories to different commands, and during `[quiet_hours]`
(`schedule.toml`) only urgent notices go at once while the rest are queued into one message
(`supervisor.rs:2443-2610`). KADS has no built-in messaging client for notices: the command is
yours.

**Telegram chat.** `kads telegram serve` is a separate long-running process: an allowed user's
message becomes a turn of a read-only agent session that can call the read-only KADS tools (status,
agents, `why`, unit query, train status) and answer in the chat
(`crates/kads-cli/src/telegram.rs`).

**Stalls.** The stall detector (section 2, step 10) attaches the full `why` text to its event, so
the notice already says which gate holds each free lane.
