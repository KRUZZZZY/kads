# Getting started with KADS

KADS is a work-queue supervisor. One binary, `kads`, reads a directory of TOML files (the *home*),
keeps its state in one SQLite file, and drives coding-agent sessions (Claude Code, Codex, OpenCode)
through the roles of a pipeline: find, triage, fix, check, review, rework and a merge train. This guide
is the practical path from a clone to a running supervisor on your own repository.

It does not repeat the reference documents. Use them alongside it:

| Document | Holds |
| --- | --- |
| [HOW-IT-WORKS.md](HOW-IT-WORKS.md) | The model: units, lanes, gates, the dispatch cycle, the train. |
| [../CONFIG.md](../CONFIG.md) | Every config key: type, default, meaning, validation. |
| [../ROLES.md](../ROLES.md) | Agents, roles, steps, sandboxes, prompts, the dossier. |
| [../OPERATIONS.md](../OPERATIONS.md) | The command reference and the runbook. |
| `spec/DECISIONS.md` | Why things are the way they are (entries `D-01` onwards). |

Conventions: commands are run from the repository root. `K` is the binary and `H` the home:

```sh
K=target/debug/kads
H=$HOME/.config/kads/myproject     # any directory outside /tmp
```

`--home` is a global flag. Without it the home is `$KADS_HOME`, else `~/.config/kads/<instance>`,
where `--instance` defaults to `zene` (the first project KADS ran). Pass `--home` every time, or
export `KADS_HOME`, so a command never lands on a home you did not mean.

Section 14 lists which commands in this guide were run while it was written and which were not.

---

## 1. Prerequisites

| Need | Why | Notes |
| --- | --- | --- |
| Linux | bubblewrap, systemd user units, `/proc` and cgroup readings | Nothing else has been tried. |
| Rust toolchain with cargo | The build | The workspace declares `rust-version = "1.80"`. `gui/` pins its own toolchain (section 2). |
| A C compiler | SQLite is compiled in (`rusqlite`, feature `bundled`) | No system SQLite library is needed. |
| `git` | Worktrees, branches, the merge train | KADS shells out to `git`. |
| `bwrap` (bubblewrap) | The only implemented sandbox backend | Without it every `bwrap` profile fails its self-check. |
| systemd user session | Each session runs as a transient user unit (`[sessions] mode = "unit"`, the default) | Without one, set `[sessions] mode = "thread"` in `policy.toml`. |
| `sqlite3` CLI | Optional: copying or inspecting the store | Never edit `state/kads.db` by hand. |

**Agent CLIs.** KADS starts the CLI you name in `providers.toml`; it holds no API keys and performs no
login. Install and log in to each CLI yourself, then tell KADS where that login lives (the account's
`config_dir`). You need only the adapters your lanes use.

| Adapter | CLI | Login KADS expects | Things to know |
| --- | --- | --- | --- |
| `claude` | Claude Code (`claude`) | A logged-in config directory, passed as `CLAUDE_CONFIG_DIR` | A session on this adapter must name an account. To use the CLI's default directory (`~/.claude`) set `allow_default_dir = true` on the account. |
| `codex` | Codex CLI (`codex`) | The account's `config_dir` is passed as `CODEX_HOME` | Sessions cannot be resumed, and `context_cap`, `max_requests` and `cost_cap_usd` are not enforced. |
| `opencode` | OpenCode (`opencode run`) | OpenCode's own login; the account is optional | A read-only request is only a line in the prompt; the sandbox is what stops writes. |
| `command` | Any program | Yours | The prompt arrives on stdin. `command` is required. |
| `fake` | None | None | The scripted adapter used by tests and `kads sim`. |

`clef` (a local model over HTTP) and `vibe` (the Mistral Vibe CLI) also exist; see CONFIG.md, "Adapter
clef" and "Adapter vibe".

A working review needs **two model families**. A reviewer is never of the family that did the work
(D-107), so a home with one provider can fix and can never review. `kads config check` warns about it.

## 2. Build and test

`.cargo/config.toml` sets `jobs = 2`, keeps build output in `target/` (git-ignored) and points
`TMPDIR` at `target/tmp` for everything cargo runs. Cargo does not create that directory, and tests
that use temporary directories fail without it:

```sh
mkdir -p target/tmp
cargo build -p kads-cli -j2                                   # target/debug/kads
cargo test --workspace -j2
cargo clippy --workspace --all-targets -j2 -- -D warnings
target/debug/kads --version                                   # kads 0.2.0
```

Check free disk first. A debug build of the binary with the workspace's test binaries measured
9.6 GB in `target/debug` when this guide was written (section 13 has the budget). The tests need no
network, no agent CLI and no login: sessions in tests run on the `fake` adapter.

To install, copy the binary somewhere on `PATH` (the systemd unit in section 9 assumes
`~/.local/bin/kads`). A release build is `cargo build --release -p kads-cli -j2`.

**The GUI.** `gui/` is a separate cargo workspace (crate `kads-gui`, a read-only status window over a
home) with its own toolchain pin (`gui/rust-toolchain.toml`) and its own output directory:

```sh
cd gui && cargo build -j2                                     # output in ../target/gui
```

As the tree stands this builds only on the original author's machine: `gui/Cargo.toml` takes its UI
toolkit (Rune) and four patched crates from absolute paths in another checkout (`gui/NOTICE.md`, D-23).
Treat the GUI as optional. Everything it shows is also in `kads status`, `kads agents` and `kads tui`.

## 3. First run, with no model and no login

`kads sim` copies an instance directory into a temporary home, creates a temporary git repository,
submits one unit and runs dispatch cycles on the `fake` adapter. It calls no model and changes
nothing in the instance.

```sh
$K sim examples/pipelines/minimal --scenario examples/pipelines/minimal/scenarios/basic.toml
```

The trace shows one unit going `work -> review (reject) -> work -> review (accept) -> complete`, then
one `EXPECT ok` line per expectation and `sim: ok` (exit 0). `--keep` prints the temporary home so
you can read it afterwards with `task`, `why --unit` and `log`. This is the quickest way to see what
a pipeline does, and the right way to test a pipeline change before a real session spends anything.

## 4. Create a home

```sh
$K --home $H init --template minimal
$K --home $H config check
```

`init` writes the files, then validates them. It never deletes, and refuses to overwrite an existing
file without `--force`. Three templates are embedded in the binary:

| Template | What you get | Use it when |
| --- | --- | --- |
| `minimal` | `work -> review -> complete` with a rejection loop; one agent, two lanes, one scenario | You are starting out. This guide uses it. |
| `code-review` | Scan, triage, fix, review, integrate, supervise, with prompts, schemas and scenarios | You want the full shape to cut down. |
| `classic` (default) | The ten TOML files of `examples/zene`: 21 lanes (6 enabled), quotas, schedules, the built-in fix and review engines | You want to read a large real configuration. Its accounts, probes and paths are one machine's. |

A home is plain files:

```
$H/
  repo.toml        the repository, its commands, train settings, resource floors
  providers.toml   how to start each CLI, and the models it serves
  accounts.toml    the logins sessions run under
  agents.toml      who: model, effort, account, sandbox, tools
  roles.toml       the jobs: kind, agents, prompt, output schema
  pipeline.toml    the steps and where each outcome goes
  lanes.toml       concurrency: which roles a lane serves, how many at once
  sandboxes.toml   where a session may read, write and connect
  policy.toml      global caps, budgets, notifications, session mode
  quotas.toml  schedule.toml  tiers.toml  pairings.toml  stages.toml
  prompts/  agents/  schemas/  scenarios/
  state/           created on first use: kads.db, runs/, logs/, backups/
```

Only `repo.toml` is required; the others default to empty. Unknown keys are errors, reported as
`file:line:col`. Warnings never fail a load. A fresh `minimal` home prints `config ok (<hash>)` and
five warnings: three tiers with no lane, a lane with no `strength`, and the review-family warning from
section 1.

Two placement rules:

- **Not under `/tmp`.** The sandbox replaces `/tmp` with an empty tmpfs, so a home, repository or
  worktree under `/tmp` is refused before a run starts.
- **No secrets in the home.** Config holds paths and command lines only. The Telegram token is the one
  credential KADS reads, from a separate file (section 11).

## 5. Point it at your repository

Edit `$H/repo.toml`. Start with a scratch clone, not a tree you work in: KADS creates worktrees and
branches, and the train resets and cleans its own worktree.

```toml
[repo]
name = "myproject"
path = "/abs/path/to/scratch-clone"     # absolute
base_branch = "main"                    # never touched by the train
fix_base = "kads/fix-base"              # the line fixes branch from and trains promote
worktree_root = "/abs/path/to/worktrees"  # per-unit worktrees, as kads-<unit>

[branches]
bug = "bugs/kads-{id}"
feature = "feat/kads-{id}"
train = "kads/train-{n}"

[commands]
build = "make -j2"                      # run by the train before its bar
test_focused = "make test TESTS={tests}"

[rules]
files = ["AGENTS.md"]                   # repository files every session is told to read

[product]
description = "One line that tells an agent what it is changing"

[train]
bar_command = "make test"               # the full test bar a train must pass
min_candidates = 1                      # default 25
max_wait_h = 0.0                        # default 24
worktree = ""                           # empty: the repository itself

[resources]
ram_floor_gb = 6.0                      # defaults shown
disk_floor_gb = 40.0
```

What matters first:

- **`fix_base` must differ from `base_branch`.** The `minimal` template sets both to `main`, and the
  train then aborts with `fix base 'main' is the base branch; the train never touches it`. Create a
  branch for it: `git -C <clone> branch kads/fix-base`.
- **Resource floors stop new starts.** With the defaults, a machine with under 40 GB free on the
  repository's filesystem shows every lane `BLOCKED at disk_floor`. Lower the floor for a small
  repository, or set `disk_path`.
- **Remove the remote on a trial clone** (`git -C <clone> remote remove origin`). Session children
  run with an environment that blocks `git push`, and hosted CI (`[ci]` in `policy.toml`) is off unless
  you turn it on; with it on, KADS pushes `ci/*` branches to the remote you name. A clone with no
  remote cannot push at all.
- **The train needs a schedule job.** `minimal` schedules only `dispatch`. Add a `[[job]]` with
  `task = "train"` to `schedule.toml` when you want merges; `examples/zene/schedule.toml` shows the
  usual set (`dispatch`, `review`, `quota-probe`, `train`, `autopilot`, `digest`, `doctor`, `backup`).
- **Checks.** `[commands].prepare` runs in a unit's worktree before each fix session; `[negctl]` proves
  that a new test fails without the fix; `[[gate]]` commands run before a train promotes. All are
  optional and all are in CONFIG.md, "repo.toml".

`spec/trial/repo.toml.in` is a complete small example: a pure-Python scratch repository with a build
command, a test command, a negative control and a train bar.

## 6. Accounts, providers, agents and lanes

Four files answer four questions. CONFIG.md has every key; these are the ones a first home needs.

**providers.toml: how is a session started?**

```toml
[[provider]]
name = "anthropic"
adapter = "claude"
command = ["claude", "-p", "--model", "{model}", "--effort", "{effort}",
           "--output-format", "stream-json", "--verbose", "--resume", "{resume}",
           "--tools", "{tools}", "--permission-mode", "bypassPermissions",
           "--safe-mode", "--strict-mcp-config"]

[[model]]
id = "claude-sonnet-5-5"
provider = "anthropic"
family = "anthropic"
strength = 60.0          # any consistent scale; used when a unit is promoted to a stronger lane
cost_cap_usd = 2.0       # per session
```

The templates leave `command` out, and that does not start the stock CLI: with no `{placeholder}` in
the command the adapter appends a default tail written for wrapper scripts (`-C {cwd} -o {out} ...`).
Write the full command for the CLI you have. `instances/zene/providers.toml` holds the forms used in
production for `claude -p`, `codex exec` and `opencode run`; CLI flags change between versions, so
check them against yours. The placeholders and the rule that drops an empty one (`--resume {resume}`
disappears as a pair when there is nothing to resume) are in CONFIG.md, "Command templates". The
prompt always arrives on stdin.

Those production commands bypass the CLI's own permission prompts. The sandbox is what contains the
session, which is why section 8 tests it before anything runs.

**accounts.toml: under which login?**

```toml
[[account]]
name = "work"
provider = "anthropic"
config_dir = "~/.config/claude-profiles/work"
identity_command = ["/abs/path/to/print-identity"]   # optional
expect_identity = "expected-login-name"                # optional
```

`kads --home $H account verify work` checks the directory (and the identity, when set) the way a
session start would, and starts nothing. A mismatch at session start blocks the account until you
clear it. One login per account; a limit on one account never blocks lanes on another. Quota
probes, brakes and failover between accounts are in OPERATIONS.md section 4.

**agents.toml: who does a job?** An `[[agent]]` is a `runner` (model and effort), an `account`, prompt
files, a `tools` allowlist and a `sandbox` profile. The `minimal` template's `worker` is the pattern.

**lanes.toml: how many at once, and for which roles?**

```toml
[[lane]]
name = "work-lane"
roles = ["work"]
account = "work"
max_open = 1
```

A lane is a concurrency container. It serves the roles it names; work is dispatched only to a role
that some enabled lane serves. `policy.toml` `[global] max_concurrent` caps all lanes together. The
account a session runs under is the lane's, else the agent's, else the provider's `default_account`.

Edit by hand or with the commands, which keep comments and validate before they write:

```sh
$K --home $H agent add reviewer --model claude-sonnet-5-5 --effort high --account work
$K --home $H lane set work-lane max_open=2
$K --home $H lane show work-lane
$K --home $H agent list ; $K --home $H lane list ; $K --home $H account list
```

`agent add` takes only a model that `providers.toml` already serves; add the `[[model]]` block by hand
first. `lane add <NAME> --model M --account A` (or `--pairing P`) creates a lane disabled.

## 7. Add a role

[ROLES.md](../ROLES.md), "Add a role in five minutes", is the full recipe with a prompt, a schema and a
scenario. In short, to put a second reviewer after the first:

```sh
# 1. an agent to fill it
$K --home $H agent add reviewer --model claude-sonnet-5-5 --effort high --account work
$K --home $H agent set reviewer sandbox=read-only-scan 'tools=["kads_task_get","kads_evidence_attach","kads_result_submit"]'
# 2. write prompts/review2.md and schemas/review2.json (role add refuses missing files)
# 3. the role
$K --home $H role add reviewer2 --kind review --agent reviewer --prompt prompts/review2.md --output schemas/review2.json
# 4. a step, routed from the first review's accept
$K --home $H step add review2 --role reviewer2 --from review.accept \
    --next accept=complete --next reject=work --next unclear=hold:needs-human
# 5. a lane that serves it
$K --home $H lane set review-lane 'roles=["review","reviewer2"]'
# 6. check, look, simulate
$K --home $H config check
$K --home $H pipeline show --graph
$K sim $H --scenario $H/scenarios/review2.toml --keep
```

Three things catch people out: a step added with `--next` and no `--from` is unreachable and is
refused; the prompt is rendered in strict mode, so an optional field needs an `is defined` guard;
and a scenario's `[expect.min_runs]` counts by role name, not step name.

The role's `kind` (`scan`, `decide`, `work`, `review`, `check`, `integrate`, `supervise`, `human`) decides
what the engine does with the result. No role name is special.

## 8. Dry-run before anything starts

None of these starts a session. Run them in this order on a new or changed home.

| Command | Answers | Exit |
| --- | --- | --- |
| `$K --home $H config check` | Do the files load and agree with each other? | 1 on an error |
| `$K --home $H sandbox test <profile>` | What can a session in this profile write, read and reach? Run it for every profile an agent uses. | 1 on a leak |
| `$K --home $H doctor` | Health rules over config and store, each finding with a `fix:` line | 1 on a bad finding |
| `$K --home $H prove` | Explores every state the rules can reach: nothing stuck, no two rules contradict | 1 when broken |
| `$K sim $H --scenario <file>` | Does the pipeline route a scripted unit as expected? | 1 when an expectation fails |
| `$K --home $H why` | Per lane: would start, running, or blocked at which gate, with the key to change | 0 |
| `$K --home $H plan` | The starts the next dispatch tick would make. Writes nothing without `--record`. | 0 |
| `$K --home $H account verify <account>` | Is the login where the config says? | 1 on a mismatch |

`sandbox test` writes a file inside a throwaway worktree, in the repository outside it and in `$HOME`,
tries to read the usual credential directories, and lists the network interfaces. Each probe is judged
from the host. For the `minimal` profiles it prints `PASS` lines and `sandbox test: passed`; a `SKIP`
on `read-only-scan` reminds you that a profile with no `fs.read` can read the whole filesystem.

Two commands spend real tokens and come last:

- `$K --home $H lane test <lane>` sends one trivial read-only prompt through the lane's exact runner
  (adapter, command, jail, account, model). `PASS` needs exit 0 and the expected answer.
- `$K --home $H run --once` runs one supervisor cycle, waits for the sessions it started, and exits.
  Submit one unit first (section 10) and read the result before you let it loop.

Before the first unattended run, bound the spend: `cost_cap_usd` per model (not enforced on `codex`),
`max_rounds` and budgets per step, quota windows and brakes per account. KADS runs agent CLIs with
their own permission prompts off, on your logins, in a loop; the sandbox and these caps are the
protection, and they are yours to set. An agent with no `sandbox` runs unjailed (`config check` warns).

`spec/REAL-TRIAL.md` is a longer runbook for one supervised unit through the `code-review` pipeline on
a scratch clone, and `spec/trial/` is the scratch repository and scripts used for real-session trials.
Both are written around the original instance's providers and wrappers; read them for the method
(scratch clone, throwaway fix base, no remote, one unit, a spend limit written down beforehand).

## 9. Run the supervisor

**Foreground.**

```sh
$K --home $H run
```

One supervisor per home (a second refuses, naming the first's pid). Each cycle it applies config
edits, handles control requests, runs due schedule jobs, dispatches sessions and sends notices. It
stops on `kads stop`, SIGINT or SIGTERM, and all three mean the same: start nothing new, finish
running threads, exit. There is no kill-now command.

In the default `unit` session mode each session is its own transient unit,
`kads-s-<id>.service` in `kads-sessions.slice`. A supervisor restart or crash does not end those
sessions; the next `kads run` adopts them. List them with `systemctl --user list-units 'kads-s-*'`.

**As a systemd user service.** Save as `~/.config/systemd/user/kads-myproject.service`:

```ini
[Unit]
Description=KADS supervisor (myproject)
After=network-online.target
StartLimitIntervalSec=15min
StartLimitBurst=5

[Service]
Type=notify
NotifyAccess=main
WatchdogSec=20min
TimeoutStartSec=10min
ExecStart=%h/.local/bin/kads --home %h/.config/kads/myproject run
Restart=on-failure
RestartSec=30
KillMode=mixed
TimeoutStopSec=5h
Environment=PATH=%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin
Environment=LANG=en_GB.UTF-8
Environment=TMPDIR=%h/.cache/kads-tmp

[Install]
WantedBy=default.target
```

```sh
mkdir -p ~/.cache/kads-tmp
systemctl --user daemon-reload
systemctl --user enable --now kads-myproject.service
journalctl --user -u kads-myproject.service -f
```

Notes on the unit:

- `Type=notify`: the supervisor reports ready once the store passes its integrity check, and pings
  the watchdog every cycle. A loop that stops cycling for `WatchdogSec` is restarted.
- `TimeoutStopSec` must be longer than your longest merge train: a stop waits for the train thread.
  A short value kills a train in the middle of its test bar.
- `PATH` must find `git`, `bwrap` and every agent CLI. `TMPDIR` must exist and must not be `/tmp`.
- `%h` is the user's home directory. The unit needs no absolute user path.
- Useful drop-ins: `MemoryHigh=`/`MemoryMax=` for the supervisor and its train builds;
  `UnsetEnvironment=DISPLAY WAYLAND_DISPLAY` so builds and tests never open windows on your desktop;
  `Environment=GIT_CEILING_DIRECTORIES=<parent of the worktree root>` when the worktrees sit inside
  another git checkout.
- For the service to outlive your login session: `loginctl enable-linger $USER`.

## 10. Day to day

**Submit work.**

```sh
$K --home $H submit minimal src/                       # prints the new unit id
echo '{"file":"src/a.c","line":"19","text":"..."}' | $K --home $H submit minimal src/a.c --json-stdin
```

`submit <KIND> <TARGET>` uses the pipeline's manual trigger for that kind; `--json-stdin` merges a JSON
object into the unit's data, where prompts can read it. A home on the built-in classic pipeline (no
`roles.toml`) uses `unit add <ID> --kind bug --title "..."` instead. Finders, importers and scan roles
create units without you.

**Watch.**

| Command | Shows |
| --- | --- |
| `$K --home $H status` | Health line, queue counts, lanes, running sessions, accounts, machine, recent events |
| `$K --home $H agents` | Every agent working now: phase, unit, lane, model, account, elapsed, tokens, cost |
| `$K --home $H tui` | The same in a terminal view. Tab or `1`-`5` switch tabs, `r` refreshes, `q` quits |
| `$K --home $H health` | One verdict. Exit 0 green, 1 red, 3 draining. Each red line carries its fix |
| `$K --home $H unit list` | Units with their step and state (`work:waiting`, `review:running`, `hold:held`) |
| `$K --home $H task <unit> --md` | One unit's dossier: timeline, runs, outcome |
| `$K --home $H log --since 2h` | The audit trail. `--unit`, `--lane`, `--kind` narrow it |

`health` is red on a home with no supervisor (`no dispatch tick recorded yet`). That is correct.
Every run leaves a folder under `$H/state/runs/<unit>/` with the exact prompt, the session log, the
validated output and the diff.

**Resolve held units.** A unit holds when a route says so (`hold:needs-human`), a `human` step parks
it, a budget or `max_rounds` runs out, or an agent calls `kads_hold` or `kads_ask_human`.

```sh
$K --home $H resolve --list                             # units a human step parked
$K --home $H resolve <unit> <outcome> --note "why"      # route it by one of its outcomes
$K --home $H why --unit <unit>                          # why it sits where it sits
$K --home $H unit move <unit> <step> --reason "why"     # operator move, no gates evaluated
```

`resolve` releases only units a `human` step parked. For any other pipeline unit use `unit move`
(to a declared step, or `complete`, `drop`, `fail`, `hold`; `--state` defaults to `waiting`). For a
classic unit use `unit set-status <ID> <STATUS> --reason "..."`. Both record an operator event.

**Block an account.** When a login is needed for something else, or is misbehaving:

```sh
$K --home $H account block work --until 6h --reason "needed for a demo"
$K --home $H quota show                                 # the verdict and active blocks per account
$K --home $H account unblock work
```

`--until` takes a duration (`6h`, `2d`) or an RFC 3339 time. Running sessions are not stopped; the
account's lanes show `BLOCKED at account_available` with your reason. To pause one lane use
`lane disable <lane>`; to pause everything for set hours use a `[[pause_window]]` in `schedule.toml`.

**Edit a lane safely.** The files are the truth, and there is no override layer.

1. Prefer the command: `$K --home $H lane set <lane> key=value ...`. Values are TOML literals. A value
   that fails validation exits 1, prints `file:line:col` and leaves the file unchanged. A good one
   prints the diff and records a `config_change` event.
2. After a hand edit run `$K --home $H config check`.
3. A running supervisor polls the home every 2 seconds and applies a valid set by itself.
   `$K --home $H reload` asks for a reload at the next cycle. An invalid set is rejected, the
   previous configuration stays live, and `health` is red until the files load again.
4. For a new or changed runner: `lane add` (created disabled), `lane test <lane>`, then
   `lane enable <lane>`. `$K --home $H why <lane>` shows what it would do.
5. `$K --home $H config history` lists config and prompt changes with their diffs.

Prompt files are read on every render, so a prompt edit applies to the next session with no reload.

**Stop and drain.**

```sh
$K --home $H stop              # start nothing new; exit when trains and jobs finish
$K --home $H stop --drain      # also wait for every running session
systemctl --user restart kads-myproject.service      # SIGTERM: the same drain, then a new start
```

While a supervisor drains, `health` reads `DRAINING` and exits 3. `stop` with no supervisor running
exits 1 and queues nothing. To end one session, stop its unit (`systemctl --user stop kads-s-<id>`);
the supervisor collects it as lost, which is not counted as an attempt. Before signalling any process
by pid, print what it is (`ps -o pid,pgid,stat,cmd -p <PID>`).

## 11. Notifications

`policy.toml`:

```toml
[notify]
command = ["/usr/local/bin/my-notifier"]   # the text is appended as the last argument; no shell
min_severity = "pipeline"                  # info | digest | pipeline
```

```sh
$K --home $H notify --check "test line"    # prints: notify command rc=0
```

The supervisor sends pipeline notices as they happen (escalations, stage failures, stalls, a health
check that turns red and needs a person), at most five per cycle. A `digest` schedule job sends a
daily summary through the same command; `kads digest` prints one without sending. Doctor findings are
recorded but not sent. `[[notify.targets]]` routes categories (`stall`, `recovered`, `human`, `train`,
`ceiling`, `pipeline`) to different commands, and `[quiet_hours]` in `schedule.toml` holds non-urgent
notices until morning.

Any program works as the command: a script that calls `curl` on a webhook, `notify-send`, a mail
command. For a first trial, append to a file:

```toml
command = ["/bin/sh", "-c", "printf '%s\\n' \"$1\" >> /abs/path/notify.log", "notify"]
```

**Telegram.** Two separate things:

- *Notices to Telegram* are just a notify command that posts to the Bot API. KADS ships none.
- *Chat with the queue* is `kads telegram serve` (`[telegram]` in `policy.toml`): a bot that answers
  `/status`, `/agents`, `/why <unit|lane|train>` at once and passes free text to a read-only Codex
  session that can query the queue. It needs `enabled = true`, an `account` on the `codex` adapter, and
  a credentials file (default `~/.config/kads/secrets/telegram.env`, mode 600) holding
  `TELEGRAM_BOT_TOKEN` and `TELEGRAM_ALLOWED_USERS`. Run it as its own user unit with
  `ExecStart=%h/.local/bin/kads --home %h/.config/kads/myproject telegram serve`.

`kads telegram check` validates the setup. It reads the credentials file and calls the bot's `getMe`
even when `enabled = false`, and the default path is shared by every home on the machine, so it
contacts Telegram whenever that file exists.

## 12. Troubleshooting: why is nothing running?

Work down this list; each step narrows the question. The full walkthrough, with worked incidents, is
[OPERATIONS.md section 3](../OPERATIONS.md#3-answering-why-is-nothing-running).

1. **Is the supervisor up?** `kads status` (its health line), or `systemctl --user status <unit>`.
2. **Is the config live?** `kads health`. A rejected edit keeps the old config running.
3. **What does the doctor say?** `kads doctor`. Start with `config`, `quota-stale`, `limit-clearing`.
4. **Which lane is blocked, by what?** `kads why`. Each lane prints `WOULD START`, a running line, or
   `BLOCKED at <gate>` with `why:` (the numbers), `clears:` (when) and `change:` (the file and key).
   Only the first failing gate is named.
5. **Is it the unit?** `kads why --unit <id>` lists the lanes that could take it and each one's reason.
6. **Is it a slot or a cap?** `kads slots`.
7. **Is it the train?** `kads why --train`.
8. **What happened?** `kads log --since 20h --kind dispatch`.

Gates a new home meets most often:

| Gate | Usual cause on a new home |
| --- | --- |
| `queue_has_work_for_tiers` | No unit is waiting at a step this lane serves. Submit one, or check the lane's `roles`. |
| `quota_window` | A `[[window]]` in `quotas.toml` has no fresh sample and `on_stale = "assume_limited"`. The `classic` template starts like this. Fix the probe, or record one with `kads quota sample`. |
| `account_available` | The account is disabled or blocked (`kads quota show`). |
| `disk_floor`, `ram_floor` | `[resources]` floors in `repo.toml` against the free space or memory you have. |
| `global_cap`, `max_open` | Everything allowed is already running. |

Other first-week problems:

- **A session starts and dies at once.** Read `$H/state/runs/<unit>/<NN>-<step>/session.log`. The usual
  causes are a provider `command` that does not match the CLI, a CLI that is not on the supervisor's
  `PATH`, or a login the sandbox cannot see. `lane test` reproduces it with one prompt.
- **Work is done and never reviewed.** The reviewer shares the worker's model family (section 1).
- **`account ... MISMATCH: config dir ... does not exist`.** The account's `config_dir` is a
  placeholder from the template. Point it at a real login.
- **The train never runs.** No `train` job in `schedule.toml`, `fix_base` equal to `base_branch`, or
  fewer accepted units than `[train] min_candidates` (default 25) inside `max_wait_h`.
- **`path ... is under /tmp`.** Move the home, the repository and the worktree root out of `/tmp`.
- **Tests fail right after a clone.** `mkdir -p target/tmp`.

## 13. Working on KADS itself

**Layout.** The core is one cargo workspace of eleven crates under `crates/`:

| Crate | Holds |
| --- | --- |
| `kads-core` | Config types, loading, validation, hot reload; the condition language; flows and `prove` |
| `kads-store` | The SQLite store, migrations, the append-only event log |
| `kads-quota` | Probes, windows, admission per account, brakes, limits, failover |
| `kads-adapters` | Session adapters (`claude`, `codex`, `opencode`, `command`, `clef`, `vibe`, `fake`), sandboxing, git safety wrappers |
| `kads-dispatch` | The dispatch engine: gates, selection order, and the `why`, `slots` and `plan` explanations |
| `kads-job` | One run: brief, checks, negative control, review and rework, subagents, escalation |
| `kads-mcp` | The MCP server sessions use to report results and findings |
| `kads-train` | The merge train, its doctor, backup, autopilot, the CI adapter |
| `kads-stages` | External finder and check stages, schedules, digest, benchmark |
| `kads-ui` | The status snapshot, view model, text rendering, the TUI |
| `kads-cli` | The `kads` binary: every subcommand and the supervisor |

Also in the tree: `gui/` (section 2), `examples/` (the embedded templates and two flow files),
`instances/zene/` (the configuration of the production instance, kept as a worked example),
`ui/plasma/` (a KDE panel widget) and `spec/` (design, decisions, runbooks).

**Tests** live in each crate's `tests/` directory and run on the `fake` adapter with temporary homes and
repositories. Useful single targets:

```sh
cargo test -p kads-core --test config_doc -j2      # fails when a config key is missing from CONFIG.md
cargo test -p kads-cli --test sim -j2              # the example pipelines' scenarios
cargo test -p kads-dispatch -j2                    # gates and explanations
```

**The bar for a change:**

```sh
cargo test --workspace -j2
cargo clippy --workspace --all-targets -j2 -- -D warnings
```

Clippy warnings are errors. A new config key needs its row in CONFIG.md in the same change, and a
key only a newer binary understands should come with a `kads_min_version` line in the files that use
it. The templates under `examples/` are embedded at build time, so an edit there needs a rebuild
before `kads init` shows it.

**Decisions.** `spec/DECISIONS.md` is one table of numbered entries (`D-01` to `D-189` at the time of
writing): what was decided, why, and its status. Code comments, config comments and the reference
documents cite these numbers; search the file for the number to find the reasoning. Add an entry
when a change chooses between readings, departs from `spec/DESIGN.md` or `spec/DESIGN-ROLES.md`, or
alters behaviour an operator relies on. `spec/PROGRESS.md` is the milestone log.

**Disk.** `target/` grows quickly. A debug binary plus all test binaries is about 10 GB, a release
build and the GUI's `target/gui` add several more. The project's stated budget of about 8 GB is no
longer met by a full test build. Check free space before building, and prune with
`cargo clean -p <crate>` instead of letting it grow. Scratch homes are best kept under `target/`
(for example `--home target/my-home`): git ignores them and they are outside `/tmp`.

**Never test against a live home.** `doctor` and any command that opens the store create `state/` in
the home they run on, and `lane`, `agent`, `role` and `step` edits rewrite its files. Copy the home
first, or use `kads sim`, which always works on a copy.

## 14. What was run for this guide

Run on 2026-11-30 with `target/debug/kads` 0.2.0 built from the working tree, on Linux, against scratch
homes and a scratch repository under `target/`:

- `cargo build -p kads-cli -j2` and `cargo test --workspace -j2` (2150 passed, 0 failed, 1 ignored).
  `cargo clippy --workspace --all-targets -j2 -- -D warnings` ran and stopped on one `single_match`
  lint in a file that was not yet committed.
- `init --template minimal`, `init` (classic), `config check`, `config history`, the `sim` line in
  section 3, `doctor`, `prove`, `why`, `why --unit`, `why --train`, `plan`, `slots`, `status`,
  `status --panel`, `health`, `agents`, `sandbox list`, `sandbox test` (both `minimal` profiles),
  `submit` (with and without `--json-stdin`), `unit add|list|move|set-status`, `task --md`, `tasks`,
  `log`, `rank`, `resolve --list`, `account list|verify|block|unblock`, `quota show`,
  `lane list|show|set|add|enable|disable` (including a rejected value), `agent add|set|list`,
  `role add|list`, `step add`, `pipeline show --graph`, `notify --check` (the file-append command of
  section 11), `digest`, `mcp tools`, `telegram check`, `worktree gc --dry-run`,
  `train run --dry-run`, `backup`.

Not run; described from the code, the command help and the other documents:

- `kads run`, `run --once`, `stop`, `reload`, and so every real session, the systemd unit, session
  units, draining and hot reload. The unit file follows `spec/cutover.sh`.
- `lane test`, `resolve <unit> <outcome>`, `telegram serve`, `kads tui` (needs a terminal).
- The provider command of section 6 against a real CLI, and any agent login.
- The `gui/` build, the release build, and the scripts in `spec/trial/`.
- The `review2` scenario of section 7; ROLES.md records its own run of it.
