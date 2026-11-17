# KADS in Rust — master design

Status: v1, written 2026-11-16 by the maintainer (Claude) from eight as-built area specs in `spec/areas/`.
This file is binding for the builder. The area files are the *as-built reference* (what the Python does today,
with file:line cites and known pitfalls); this file says what the Rust app **is**. Where they conflict, this wins.
Where this file is silent, preserve the Python behaviour documented in the areas and say so in the traceability matrix.

## 0. Goal

Replace the Python pipeline in `~/.local/share/zene-bunny-fix` (KADS: find → triage → queue → fix → check → review →
rework → merge train, github.com/KRUZZZZY/kads, issue #1) with one Rust application that is:

1. **Comprehensive** — every feature in `areas/07-feature-inventory-and-principles.md` (F-001..F-243) is implemented,
   or explicitly marked DROP/DEFER with a reason in `spec/TRACEABILITY.md`. Nothing silently disappears.
2. **Adjustable by hand** — lanes, models, providers, accounts, quotas, schedules, holds, stages, gates and repo
   commands are plain TOML files a human edits in an editor. No code change to add/remove/retune a lane.
3. **Explainable** — the single biggest failure of the Python system is that nobody could tell *why* nothing was
   running (a one-slot group, a sticky account pin, a stale limit flag). The app must answer that in one command.
4. **An application**, not a pile of scripts: one binary, one supervisor, one state store, one status view.
5. **Repo-agnostic** — Zene Studio is the first configured repo, not a hard-wired assumption (KADS issue #1).

## 1. Non-negotiable behaviours (carry over from the Python; see areas for detail)

- Never push; never touch a repo's main/default branch or force anything. Merges happen only on integration branches.
- Evidence rule for rejections; two independent reviews for features; ACCEPT/ACCEPT-NOTE/ACCEPT-FIXED/REJECT verdicts.
- Negative control ("red proof"): a regression test must fail without the fix and pass with it. **Fix the Python bug:**
  a build failure is *not* red (negctl.py:148-151 counts it as proof). Distinguish BuildFailed from TestRed.
- A refused session (usage limit) is **not an attempt**: the job returns unchanged; budgets are not spent.
- Budgets, rounds and claim closure are shared per issue across models/ports (the issue ledger), never reset on handoff.
- Realtime/product rules belong to the *repo's* own rules file, which the brief injects; the app only enforces process.
- Disk/RAM floors, and "fresh branch merged up to fix base before each round".
- Terra-priority style policies are expressible as config policies, not code paths (see §6).

## 2. Process model

One binary `kads` with subcommands. One long-running supervisor `kads run` (tokio) owns everything that today is
~12 systemd units and timers: fix loop, QA loop, scoping, usage monitor, merge train, CI watcher, autopilot, digest,
patrol/triage schedulers, backups. A single user-systemd unit just runs `kads run`; **all schedules live in
`kads/schedule.toml`**. Graceful stop/restart = `kads stop|reload` (no STOP-* files; keep reading legacy hold files only
in `import-legacy` mode).

Workspace crates (names fixed, internals your call):
`kads-core` (types, config load/validate/watch, errors) · `kads-store` (SQLite, event log, migrations) ·
`kads-quota` (probes, windows, brakes) · `kads-adapters` (claude, opencode, codex, fake) · `kads-dispatch`
(lanes, slots, gates, the "why" engine) · `kads-job` (run_job, checks, negctl, review, rework, ledger) ·
`kads-train` (merge train, gates, CI, doctor) · `kads-stages` (finder/triage/classify plug-in runner) ·
`kads-ui` (TUI + web) · `kads-cli` (binary `kads`).

## 3. Config: the hand-edit surface

Directory `~/.config/kads/<instance>/` (path overridable with `--home`, default instance `zene`). All files TOML,
all hot-reloaded on change, all validated before being applied (an invalid edit is rejected with file:line and the
previous config stays live). Every file documents itself with commented examples; `kads init` writes them all.

| File | Contents |
|---|---|
| `repo.toml` | repo path(s), base/integration branch naming, build/test/lint commands, gate list, worktree root, rules file(s) injected into briefs |
| `lanes.toml` | one `[[lane]]` per lane (see §3.1) |
| `providers.toml` | models/providers: adapter, model id, effort, context cap, price table, schedule blocks (peak hours), concurrency slots per kind |
| `accounts.toml` | named accounts (config dir *path only*, never secrets), failover edges, brake percents |
| `quotas.toml` | windows to probe per account/provider, probe type, staleness limits, brake/limit thresholds, reserve percent |
| `pairings.toml` | duet pairings (lead + worker), caps, cycle limits |
| `tiers.toml` | difficulty bands → tier names; tier → which lanes may serve it; escalation order |
| `policy.toml` | named policies: holds, priorities, "terra" style priority gates, review rules, budgets |
| `stages.toml` | pluggable stages (finder, triage, classifier, checks) — see §7 |
| `schedule.toml` | cron-like schedules for supervisor jobs |

### 3.1 Lane (the unit users edit most)

```toml
[[lane]]
name       = "duet-opus-deepseek"
enabled    = true
kind       = "feature"          # feature | bug | ci | integration | any
runner     = { pairing = "opus-deepseek" }   # or { model = "claude-opus-5-5", effort = "medium" }
account    = "work"             # REQUIRED for claude runners; enforced at launch (§4.2)
tiers      = ["opus-medium", "opus-xhigh"]
slot_group = ""                 # optional; empty = own slot. Lanes sharing a group share ONE open slot.
max_open   = 1                  # units held (running + in review/rework) at once for this lane
holds_slot_in_review = false    # default false: a unit awaiting review does NOT block the lane (the 11-16 incident)
priority   = 50
needs      = { ram_gb = 3, disk_gb = 40 }
when       = ""                 # optional policy expression, e.g. "not policy.terra_active or lane.terra_downtime"
```
`kads lane list|show|enable|disable|set <name> key=value|add|remove|clone` edit these files **preserving comments and
formatting** (use `toml_edit`). Adding a lane is copying a block. No lane has hidden behaviour: anything a lane can do is a
documented field.

## 4. Dispatch: explainable by construction

### 4.1 Decision engine
Each tick the dispatcher evaluates every enabled lane through an ordered, *named* gate list and records the first gate that
fails as a structured `GateResult { lane, gate, reason, until: Option<Instant>, evidence }`. Gates (initial set; extendable):
`enabled`, `policy_hold`, `slot_group`, `max_open`, `global_cap`, `account_available`, `account_brake`, `quota_window`,
`provider_resting`, `schedule_block`, `ram_floor`, `disk_floor`, `queue_has_work_for_tiers`, `claim_conflict`.
The result of each tick is persisted (ring buffer + event log).

### 4.2 `kads why`
`kads why [lane]` prints, per lane: running / idle / blocked, the blocking gate, the exact numbers (e.g. "slot_group
'hard' held by duet-features unit Q050-494 in review since 14:57"; "queue has 136 ready units, 0 match tiers
[sonnet-high]"), when it clears, and the config key to change. `kads why --unit <id>` explains a unit. This replaces
reading 75k lines of log. It is a first-class acceptance criterion.

### 4.3 Account integrity (fixes the overnight 11-15/16 failure)
- A lane's `account` is authoritative. At launch the adapter must prove the session's effective account equals it
  (config dir + a probe/whoami where available) and abort *before spending* if not.
- Job pinning is advisory history, never overriding lane config. Failover is an explicit edge in `accounts.toml`
  (`personal -> work`), is logged as an event, and never rotates back automatically.
- Limit flags are per account and per window. A limit on one account can never block lanes on another.
- Usage-limit detection uses the structured API error (`api_error`, status 429, reset time) where the CLI provides it;
  regex on text is fallback only, and a refusal with 0 tokens and rc!=0 within seconds is classified `Refused`, not an attempt.
- Stale quota data is shown as stale and handled per `quotas.toml` (`on_stale = "assume_ok" | "assume_limited"`).

### 4.4 Concurrency
Slots are explicit and visible in `kads status`. Defaults favour throughput: no shared groups unless configured.
Provide `kads slots` showing every group, who holds it, and why.

## 5. State and audit

- **SQLite** (rusqlite, WAL, versioned migrations) is the only source of truth. Tables at minimum: units, jobs/runs, reviews,
  verdicts, ledger (budgets/rounds/claims), lanes_runtime, quota_samples, gate_results, events, trains, train_members.
- **Append-only `events` table** is the audit log: every dispatch decision, session start/stop with account/model/cost,
  verdict, config change (with diff — the Python CONFIG-JOURNAL idea), quota sample, operator action. `kads log` filters it
  (`--since 20h --lane X --unit Y --kind dispatch`). Nothing is overwritten silently.
- Per-run artefact directories on disk (briefs, session logs, final reports) kept in the Python layout where cheap, referenced
  from the DB; log retention configurable.
- `kads import-legacy <path>` reads the existing `qwen/` state (ACCEPTED.tsv, rework/, state/, issues/, BUG-INVENTORY.jsonl,
  FEATURE-QUEUE.jsonl, LANES.json, knob files…) into the DB and writes the TOML configs. It must be idempotent and read-only
  on the source. This is how cutover happens.

## 6. Policies instead of special cases

"Terra priority", BUGS-HOLD, features-only, 40% brake, work-after-personal, Luna pacing are all **named policies** in
`policy.toml` with: trigger/condition, what they block (by lane kind/tier/provider), what they exempt (by lane name or
flag), and an owner note + expiry date. `kads policy list|enable|disable|explain`. Any policy that blocks work while its
release condition can never become true must be detected and reported (the train-35 sweep-file deadlock; a limit with no
clearing path): implement `kads doctor` rules for "blocked by condition that has no producer".

## 7. Stages (finder, triage, checks) are plug-ins

A stage is a named step with `stages.toml`: `inputs`, `outputs`, `run` (internal Rust, or an **external command** speaking
JSON on stdin/stdout), `schedule`, `needs` (e.g. GPU handshake, quota), `on_fail`. The first release may shell out to
the existing Python helpers (classifier/Clef, triage, patrol prompt runner) through this interface; the contract is the
deliverable, rewriting them in Rust is later and optional. Checks (submit check, negative control, gates) use the same
interface so a repo can add/remove checks in config.

## 8. Adapters

`trait Adapter { launch, resume, stream_events, parse_usage, detect_limit, cancel, effective_account }`. Implement `claude`
(via the existing `haiku-exec`/jail wrapper at first, behind the trait), `opencode`, `codex`, and a deterministic `fake`
adapter used by every integration test (scripted outputs, scripted limits, scripted slowness). Adapters never read secret
files; credential locations are config paths handed to the child process. Context caps and kill-on-overflow are adapter
features driven by `providers.toml`.

## 9. Merge train

Port as a stage list with a `Gate` trait (name, command, pass criteria, timeout, retry). Preserve: due conditions (count/age),
oldest-N, conflict forecast, bisect-with-reversal, train doctor on repeats, postponement reasons each with a clearing
condition surfaced by `kads why --train`, promotion, versioning, backup (secret-scanned). CI pushes are **off by default
and require an explicit policy**; the Python's live timer that pushes despite a stop order is a bug not to reproduce.

## 10. UI

`kads status` (text, scriptable `--json`), `kads tui` (ratatui: lanes, slots, quotas, queues, running sessions, recent
events, why-blocked), `kads web` (axum, read-only first, same data; mobile-friendly). Panels must cover everything
`status/zene_status.py` shows (see area 06 §status). Colour thresholds as today (amber 75, red 90). `kads notify` hook for
Telegram via an external command (`notify-me`) configured in `schedule.toml`/`policy.toml`.

## 11. Build constraints (this machine)

- Work only inside `~/Documents/AI_KOS_PROJECT/projects/zene-queue/`. **Do not modify** `~/.local/share/zene-bunny-fix`, the
  Zene product trees, systemd units, or any running service. Do not start/stop services. Reading the Python state for
  import is allowed (read-only). Never read `sb-config.yaml`, tokens, or credential stores.
- `cargo build -j2`; set `CARGO_TARGET_DIR` inside the project; keep `target/` under ~8 GB (run `cargo clean -p` or prune
  if it grows). Free disk is ~180 GB but other agents share it. No network except crates.io.
- No real model calls in tests; no real git pushes; test repos are temp dirs.
- Follow repo conventions: no git commits unless asked; leave the tree uncommitted for review.

## 12. Milestones (build in order; each ends with passing tests and a short `spec/PROGRESS.md` entry)

- **M0** workspace, config schema + loader + validator + `kads init`, store + migrations + events, `kads log`.
- **M1** import-legacy (read-only, idempotent, golden-tested on a copy of real state), `kads status --json`.
- **M2** dispatch engine, gates, slots, `kads why` / `kads slots`, fake adapter; **shadow mode**: `kads plan` computes what it
  *would* start from imported live state and prints it, so it can be compared with the Python loop without running both.
- **M3** quota probes, accounts, account integrity, providers/schedules, autoscale.
- **M4** run_job, checks (submit check, negctl), review/QA loop, rework, ledger, ACCEPTED.
- **M5** adapters (claude/opencode/codex), duet runner.
- **M6** merge train, gates, CI, doctor, backup.
- **M7** stages runtime + wrappers for finder/triage/classifier; benchmark + digest.
- **M8** TUI + web; `kads doctor`; docs (`README`, `CONFIG.md`, `OPERATIONS.md`).
- **M9** cutover runbook (`spec/CUTOVER.md`): shadow period, parity checks, how to stop the Python services, rollback.

Definition of done for each milestone: `cargo test` green, `cargo clippy -D warnings` clean, the milestone's inventory rows
updated in `TRACEABILITY.md` (ID → crate/module → test name → status).

## 13. Defects in the as-built system the Rust version must not reproduce

(Each is detailed with file:line in the area files.)
- One-slot concurrency group held through review/rework serialising all hard work (areas 01, 04).
- Sticky/legacy account pin sending work-lane jobs to a limited personal account; a limit with no clearing path (01, 03).
- Limit flags/regex false positives; usage monitor 401 leaving data stale (03, 06).
- Hot-looping "Prepared packet changed after dispatch" retry (02).
- Feature lanes that are all `duet:*` ignoring the tier model so ready work has no taker; `feature_lane_open()` false (04).
- 26 units waiting on split parents that can never appear on base; unchecked verdicts NOT_A_BUG/ALREADY_DONE/NEEDS_CLARIFICATION (04).
- Policy keys read by no code (`work_account_feature_downtime`, `claude_feature_ladder_during_terra`) (05).
- Train blocked on sweep SUMMARY files nobody produces; CI timer pushing despite stop (05).
- Beam bypassing PATROL-HOLD and usage gate; silent patrol slice failures; negctl build-failure-as-red (08).
- Non-atomic control writes; `lanes.py add` overwriting whole lane dicts; CLI vs dispatcher "holding" divergence (01).
Add regression tests for each.

## 14. Deliverables

`crates/*`, `README.md`, `CONFIG.md` (every key), `OPERATIONS.md`, `examples/` (a complete sample instance reproducing today's
lanes), `spec/TRACEABILITY.md` (all F-IDs), `spec/PROGRESS.md`, `spec/CUTOVER.md`, `spec/DECISIONS.md` (any place you
deviated from this file and why).
