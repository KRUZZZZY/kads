# KADS (Rust)

KADS is the work queue that drives a repository's fix lanes. It replaces the Python pipeline in
`~/.local/share/zene-bunny-fix` (find, triage, queue, fix, check, review, rework, merge train) with one
Rust application: a single `kads` binary, one supervisor (`kads run`), one SQLite state store and one
status view. Lanes, models, accounts, quotas, schedules, holds, stages, gates and repo commands are plain
TOML files that a person edits by hand; nothing needs a code change to retune a lane. The application's
main job is to explain itself: `kads why` says, per lane, what is running, what is blocked, by which gate,
with what numbers, when it clears and which config key to change. The first configured repository is
Zene Studio, but the repository is a config entry, not a hard-wired assumption.

The Python pipeline is still the live system. KADS has run only in shadow mode so far (it computes
starts from imported state and starts nothing). Cutover is described in `spec/CUTOVER.md` and has not
been executed.

## Crate map

Workspace root `Cargo.toml` (`members = ["crates/*"]`, 11 crates):

| Crate | What it holds |
| --- | --- |
| `kads-core` | Config types, load, validate and hot-reload watcher (`config/`), the policy expression language, records, model enums, line diff, time helpers. |
| `kads-store` | SQLite store in WAL mode, versioned migrations, append-only `events` (update and delete are blocked by triggers), units, ledger, quota samples, gate results, control requests. |
| `kads-quota` | Quota probes (`file`, `command`, `session_log`), windows, per-account admission, brakes, limit clearing, failover choice, autoscale factor, RAM, disk and gaming checks. |
| `kads-adapters` | Session adapters `claude`, `opencode`, `codex`, and a scripted `fake` used by tests. Children run in their own process group; KADS signals only groups it spawned. |
| `kads-dispatch` | The dispatch engine: 16 named gates, selection order (own rework, orphan rework, queued), slot groups, and the `why` / `slots` / `plan` explanations. |
| `kads-job` | The fix run: brief composition, submit check, negative control, review and rework, duet runner, escalation, diagnosis, ledger. |
| `kads-mcp` | The MCP server agent sessions talk to (DESIGN-ROLES §8): JSON-RPC 2.0 over stdio or a unix socket, single-run session tokens (only the hash is stored), the per-agent and per-role tool check, and an audit event per call. 14 tools, listed by `kads mcp tools`. Protocol details are unverified against the real CLIs (D-33). |
| `kads-train` | Merge train (due rule, selection, preflight, merge, build, bar, gates, promote or fail), train doctor, backup with secret scan, autopilot, CI adapter (off by default). |
| `kads-stages` | Stage runtime for finder, triage, classifier and check steps as external commands speaking JSON, plus schedules, digest and benchmark. |
| `kads-ui` | Read-only status snapshot, the view model, text rendering and the ratatui TUI. |
| `kads-cli` | The `kads` binary: every subcommand, the supervisor, `import-legacy`. |

Outside the core workspace: `gui/` is a separate cargo workspace (crate `kads-gui`, the Rune status
window, read-only over a KADS home). It has its own toolchain pin and its own target directory.

## Build and test

Run from this directory. `.cargo/config.toml` sets `jobs = 2` and `target-dir = "target"`, so build
output stays inside the project (`target/` is git-ignored).

It also sets `TMPDIR = "target/tmp"` for processes run by cargo, so test scratch (tempfile dirs)
stays out of `/tmp`. Cargo does not create that directory: run `mkdir -p target/tmp` once after a
fresh clone or `cargo clean`, or tests that use tempfile fail.

```sh
cargo build -p kads-cli -j2                         # target/debug/kads
cargo test --workspace -j2
cargo clippy --workspace --all-targets -j2 -- -D warnings
```

The GUI is built on its own, from `gui/`. Its target directory is `target/gui` (`gui/.cargo/config.toml`):

```sh
cd gui && cargo build -j2                           # output in ../target/gui
```

Disk: the design budget for `target/` is about 8 GB (DESIGN section 11). At the time this README was
written `target/` measured 8.3 GB (`debug/` 6.4 GB, `gui/` 1.9 GB and growing). Check free disk before a
GUI build. Run `cargo clean -p <crate>` or prune rather than letting `target/` grow.

Test status is recorded in `spec/PROGRESS.md`. The last recorded run (157 tests, clippy clean) predates
later code; re-run before relying on it.

## Quick start

Use a scratch home for a trial. The commands below never touch the Python state (`import-legacy` only
reads `qwen/`).

```sh
K=target/debug/kads
H=target/shadow-home                                  # or ~/.config/kads/zene for the real home

$K --home $H init                                     # write the 10 example TOML files, then validate
$K --home $H config check                             # validate every file, report file:line
$K --home $H import-legacy ~/.local/share/zene-bunny-fix/qwen --dry-run   # report only, nothing written
$K --home $H import-legacy ~/.local/share/zene-bunny-fix/qwen             # writes the store under $H/state
$K --home $H plan                                     # what would start now (writes nothing)
$K --home $H why                                      # per-lane: would start, or blocked by which gate
$K --home $H slots                                    # slot groups, occupancy, who holds what
$K --home $H status                                   # queue counts, running sessions, recent events
$K --home $H tui                                      # terminal view, keys 1-5 switch tabs, q quits
$K --home $H prove                                    # prove the rules: nothing stuck, every flows.toml law holds
```

`--home` defaults to `$KADS_HOME`, else `~/.config/kads/<instance>` (instance `zene` unless `--instance`).
Full command reference and the "why is nothing running?" walkthrough are in `OPERATIONS.md`.

## Safety rules

- **Never pushes.** No KADS code runs `git push`; session children are started with an environment that
  blocks it (`kads-adapters`, test `no_push`). Merges happen only on train branches (`050/m0-train-N` in
  the Zene config), never on a main or default branch.
- **CI is off by default.** `policy.toml` `[ci] enabled = false`. Even when enabled, the supervisor's
  `ci` job does not submit anything; `kads doctor` reports CI enabled without a push policy as bad.
- **Account integrity.** A lane's `account` is authoritative. Unit pins are advisory history only.
  Failover is an explicit one-way edge in `accounts.toml` and is logged. A limit on one account never
  blocks lanes on another. Limits are kept per account and window.
- **Refused sessions are not attempts.** A session refused by a usage limit returns the unit unchanged
  and spends no budget or round (principle P-05; tests in `kads-job`).
- **A build failure is not a red proof.** The negative control counts only a test that fails without the
  fix (`TestRed`); a build failure is `BuildFailed` and is not judged (decision D-06).
- **Config edits are validated before they apply.** A rejected edit is reported with file and line, and
  the previous config stays live. The last good config is saved under the state directory.
- **Import is read-only on the source.** `import-legacy` never writes into `qwen/`. A test checks that the
  source directory is byte-identical after import.
- **Kills are scoped.** KADS signals only process groups it spawned, never by process name.

## Roles and pipelines

A home can define its own jobs and flow as data: `agents.toml` (who runs), `roles.toml` (the job and its
prompt and output schema), `pipeline.toml` (steps and outcome routes) and `sandboxes.toml` (where a session may
write). With none of these files the embedded classic pipeline runs (D-26).

- `ROLES.md`: "Add a role in five minutes", then the reference for roles, routing, decisions, sandboxes, prompts and the dossier.
- `examples/pipelines/code-review/`: the DESIGN-ROLES §0 flow (scan, triage, fix, review, integrate, supervise). `examples/pipelines/minimal/`: the smallest loop (work, review, rejection back to work).
- `kads sim <instance dir> --scenario <file>` runs a pipeline end to end on the fake adapter, with no model call. Both examples pass their scenarios.
- `spec/REAL-TRIAL.md`: the runbook for one supervised unit through a real pipeline. Not run. `spec/DOCTOR-REAL-2026-11-16.md`: what `kads doctor` says about the real state.

## Documents

- `OPERATIONS.md`: day-to-day runbook, command reference, the "why is nothing running?" walkthrough,
  quota and limit handling, notifications, logs and state layout, disk.
- `CONFIG.md`: every config key (written by a separate packet; may not exist yet).
- `spec/CUTOVER.md`: the M9 runbook for moving from the Python pipeline to KADS. Not executed.
- `spec/DESIGN.md`: the binding design. `spec/DECISIONS.md`: where the build deviated or chose a reading.
- `spec/PROGRESS.md`: milestone log. `spec/TRACEABILITY.md`: every feature row F-001..F-243 mapped to code,
  test and status.
- `spec/SHADOW-2026-11-16.md`: the shadow-mode run (what KADS would start from imported state, and the
  observations).
- `spec/areas/01..10-*.md`: the as-built reference for the Python system (file:line cites and known
  pitfalls).
- `examples/zene/`: the sample instance that `kads init` embeds at build time.
