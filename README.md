# KADS — KRUZZZZY's Agent Delegation Surface

KADS is a supervisor for coding agents. You describe the jobs (find, triage, fix, check, review,
rework, merge), say which agent harness and model fills each one, and KADS runs the work between them
unattended: the queue, routing, quotas and accounts, sandboxes, mechanical checks, independent review,
escalation and merge trains. It contains no model of its own; it is the control plane around agents.
Its adapters drive **Claude Code**, **OpenAI Codex**, **OpenCode** (and through it any provider OpenCode
supports) and **Mistral Vibe**, plus a generic `command` adapter for any script that speaks its JSON.

It is one Rust application: a single `kads` binary, one supervisor process (`kads run`), one SQLite
state store and plain TOML config that a person edits by hand. Retuning a lane, swapping a model,
adding a role or changing a gate never needs a code change. Its other main job is to explain itself:
`kads why` says, per lane, what is running, what is blocked, by which gate, with what numbers, when it
clears and which config key to change.

```
            ┌──────────── roles (each filled by any harness + model) ─────────────┐
 repo  ──►  │ Finder ──► Triage ──► Queue/Dispatch ──► Fixer ──► Checks ──► Review │ ──► Merge train ──► new base
            │ read-only   dedup,      gates, slots,     own       submit,    evidence│     build + test all
            │ sweeps      ranking     accounts, quota   worktree  negative   -only   │     together; doctor
            │                                         sandbox   control    verdict │     agent on failures
            └────────────────── rework ◄── escalation ladder ◄── rejection ───────┘
```

## Status

- **Version 0.2.0, in production for one repository.** Since 2026-11-18 KADS has been the live
  pipeline for [Zene Studio](https://github.com/KRUZZZZY/zene-studio), a C++/Qt DAW: it runs as a
  systemd user service, dispatching fix, review and train sessions across several model providers and
  accounts. It replaced an earlier Python pipeline (kept on this repository's `python-legacy` branch).
- **The repository is a config entry, not a hard-wired assumption.** Build, test and gate commands,
  worktrees and train branches come from `repo.toml`. `examples/pipelines/` and the scratch-repo trial
  in `spec/trial/` run against small Python repos. Expect rough edges outside the Zene setup: some
  defaults and the sample instance still reflect it.
- **Linux only.** Sessions are sandboxed with bubblewrap and run as systemd user units.

## Documentation

| Read this | For |
| --- | --- |
| [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md) | Install, build, create a home, point it at your repo, run it, operate it day to day, work on KADS itself |
| [docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md) | The architecture end to end: supervisor loop, units, dispatch gates, sessions, sandboxes, MCP, checks and review, quota, merge train, flows and `prove` |
| [OPERATIONS.md](OPERATIONS.md) | The runbook: full command reference, "why is nothing running?", quota and limits, notifications, logs and state, disk, health rules |
| [CONFIG.md](CONFIG.md) | Every config key in every TOML file |
| [ROLES.md](ROLES.md) | "Add a role in five minutes", then roles, agents, pipelines, routing, sandboxes and prompts in depth |
| [spec/](spec/README.md) | Design documents and the decision log (D-numbers) the code cites |

## Quick look

```sh
mkdir -p target/tmp                       # test scratch lives here (.cargo/config.toml)
cargo build -p kads-cli -j2               # → target/debug/kads
K=target/debug/kads; H=target/try-home    # a scratch home; never your live one

$K --home $H init                         # write an example config, then validate it
$K --home $H config check                 # every file validated, errors as file:line
$K --home $H why                          # per lane: would it start now, and if not, why not
$K --home $H plan                         # the starts a dispatch tick would make (writes nothing)
$K --home $H prove                        # every state the rules can reach: nothing stuck, every law holds
$K sim examples/pipelines/minimal --scenario examples/pipelines/minimal/scenarios/basic.toml
                                          # a whole pipeline on the fake adapter, no model calls
```

`kads --help` lists every command. `--home` defaults to `$KADS_HOME`, else `~/.config/kads/<instance>`.

## Safety rules

- **Agents never push.** Session children get an environment that blocks `git push`. Merges happen
  only on train branches, never on a main or default branch. The only push KADS itself makes is the
  optional CI job (`policy.toml [ci]`, off by default): when enabled it pushes train candidates to
  `ci/*` branches and `v*-test*` tags on the configured remote, never `main` and never a force push;
  `kads doctor` flags CI enabled without a `push_policy`.
- **Sessions are sandboxed.** Each session runs under a `sandboxes.toml` profile (bubblewrap): it can
  write only what the profile allows, and network access is per profile. `kads sandbox test <profile>`
  checks a profile.
- **Account integrity.** A lane's account is authoritative; failover is an explicit, logged one-way
  edge; a limit on one account never blocks lanes on another. A session refused by a usage limit is not
  an attempt and spends no budget.
- **A build failure is not a red proof.** The negative control counts only a test that fails without
  the fix; a build failure is not judged.
- **Config edits are validated before they apply.** A rejected edit is reported with file and line and
  the previous config stays live.
- **Kills are scoped.** KADS signals only process groups it spawned, never by process name.

## Crate map

Workspace `Cargo.toml`, `members = ["crates/*"]`:

| Crate | What it holds |
| --- | --- |
| `kads-core` | Config types, load, validate and hot-reload watcher, the policy expression language, records, time helpers |
| `kads-store` | SQLite store (WAL), versioned migrations, append-only `events`, units, runs, ledger, quota samples, gate results |
| `kads-quota` | Quota probes, windows, per-account admission, brakes, limit clearing, failover, RAM/disk checks |
| `kads-adapters` | Session adapters `claude`, `opencode`, `codex`, and a scripted `fake` used by tests and `sim` |
| `kads-dispatch` | The dispatch engine: named gates, selection order, slot groups, and the `why` / `slots` / `plan` explanations |
| `kads-job` | A fix run: brief composition, submit check, negative control, review and rework, duet/solo drivers, escalation |
| `kads-mcp` | The MCP server sessions talk to: JSON-RPC 2.0, single-run session tokens, per-role tool allow-lists, audit events |
| `kads-train` | Merge train (selection, merge, build, bar, gates, promote), train doctor, secret-scanned backup, autopilot, CI adapter |
| `kads-stages` | Finder, triage, classifier and check stages as external commands speaking JSON; schedules, digest, benchmark |
| `kads-ui` | Read-only status snapshot, view model, text rendering and the ratatui TUI |
| `kads-cli` | The `kads` binary: every subcommand, the supervisor, Telegram owner chat, `import-legacy` |

`gui/` is a separate cargo workspace (`kads-gui`, a read-only status window over a KADS home). It
currently depends on the Rune UI toolkit and four patched crates through local path dependencies that
are not published, so **it does not build outside the author's machine yet**; everything else
(including the terminal UI, `kads tui`) does.

## Repository layout

```
crates/        the Rust workspace (above)
gui/           kads-gui status window (own workspace and toolchain pin)
examples/      zene/ (the config `kads init` embeds), pipelines/ (code-review, minimal), flows/
instances/     zene/ — the full instance config Zene Studio runs (lanes, roles, prompts, sandboxes, schemas)
docs/          getting started and how it works
spec/          design, decisions (D-numbers), parity and test-port records, trial setup, review notes
```

## Licence

GPL-2.0-or-later; see [LICENSE](LICENSE). (The earlier Python pipeline on the `python-legacy` branch was
published under MIT and keeps that licence.)
