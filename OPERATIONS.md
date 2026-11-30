# KADS operations runbook

Day-to-day use of `kads` for the owner. The command list comes from the built binary's `--help` output
(2026-11-16). Where a behaviour is taken from code rather than run here, the text says so. Cutover from
the Python pipeline is in `spec/CUTOVER.md`; it was carried out on 2026-11-18 and KADS has been the live
Zene pipeline since.

Conventions used below: `kads` means `target/debug/kads` in this project (or the installed copy). `$H` is
the home directory, `~/.config/kads/zene` for the real Zene instance. Every command accepts the global
`--home <DIR>` (default `$KADS_HOME`, else `~/.config/kads/<instance>`) and `--instance <NAME>` (default
`zene`). The global `--now <RFC3339>` flag is hidden; it fixes the clock for `why`, `slots` and `plan`
(used by the shadow packet and by tests).

---

## 1. Where things are

```
~/.config/kads/zene/                 home (config; hand-edited)
  repo.toml  lanes.toml  providers.toml  accounts.toml  quotas.toml
  pairings.toml  tiers.toml  policy.toml  stages.toml  schedule.toml
  state/                             state_dir (repo.toml [paths], default "state")
    kads.db  (+ -wal, -shm)          SQLite: the only source of truth
    kads.pid                         pid file of the running `kads run`
    config-last-good.json            last config that validated (startup fallback)
    exports/                         TSV copies appended on accept (see section 7)
    runs/                            per-attempt run folders (runs_dir, default "runs")
    backups/kads-backup-<stamp>/     `kads backup` and the backup job
    logs/stages/                     stage command logs
```

Worktrees are created under `repo.worktree_root`. The repository checkout is `repo.path`. The train merges
into `repo.train.worktree` (default: the repo path).

---

## 2. Command reference

### Config and init

| Command | What it does |
| --- | --- |
| `kads init [--force] [--template classic\|code-review\|minimal]` | Write an example config into the home, then validate. Never deletes. `--force` overwrites existing files. `classic` (default) is `examples/zene`; `code-review` and `minimal` are whole pipeline instances under `examples/pipelines/`. The templates are copies embedded at build time. |
| `kads config check` | Load and validate every config file. Errors give file:line:col. |

### Lanes and policies (hand edits are the truth; these commands edit the TOML with comments kept)

| Command | What it does |
| --- | --- |
| `kads lane list [--json]` | All lanes with enabled state. |
| `kads lane show <NAME>` | One lane in full, with the models it resolves to. |
| `kads lane enable <NAME>` / `kads lane disable <NAME>` | Set `enabled`. |
| `kads lane set <NAME> KEY=VALUE ...` | Set fields. Values are TOML literals; anything that is not one is a string. A value that fails validation exits 1 and leaves the file unchanged. |
| `kads lane add <NAME> (--pairing P \| --model M [--effort E]) [--account A]` | Add a new disabled lane. |
| `kads lane remove <NAME>` | Remove a lane. |
| `kads lane clone <SRC> <NEW>` | Copy a lane under a new name; the copy is disabled. |
| `kads lane test <NAME> [--json] [--timeout-s N]` | Smoke-test a lane before enabling it: one trivial read-only prompt through each side of the lane's exact runner (adapter, command, jail, account, model, effort); a pairing tests its lead and its worker alone, a lane with no runner tests its roles' agents. PASS needs exit 0 and the answer `KADS-LANE-OK`; a FAIL prints the precise reason and the log tail. Exit 0 all pass, 1 a failure, 2 no such lane. Real model calls (a few thousand tokens per side); runs under `<home>/<state_dir>/lane-test/`. |
| `kads policy list [--json]` | Named policies and their state. |
| `kads policy enable <NAME>` / `kads policy disable <NAME>` | Set `enabled` on a policy. |
| `kads policy explain <NAME>` | A policy and the lanes it blocks right now. |

### Units (queue items)

| Command | What it does |
| --- | --- |
| `kads unit add <ID> --kind bug\|claim\|feature\|port\|integration\|test-fix\|doctor --title T [--tier T] [--pct P] [--priority 50] [--urgent]` | Add an operator unit (queued). |
| `kads unit list [--status S] [--lane L] [--json]` | List units, optionally filtered. |
| `kads unit show <ID>` | Same as `kads why --unit <ID>`. |
| `kads unit set-status <ID> <STATUS> --reason R` | Set a unit's status. Recorded as an operator action. The reason is required. |

### Explain (read-only except `plan --record`)

| Command | What it does |
| --- | --- |
| `kads why [LANE] [--all] [--json]` | Per lane: would start, running, or blocked, with the first failing gate, the numbers, when it clears and the config key to change. `--all` includes disabled lanes. |
| `kads why --unit <ID> [--json]` | One unit: its state, tier, pct, holding lane, advisory account pin, failover account, dependencies, and which lanes could take it, with the reason for each. |
| `kads why --train [--json]` | The merge train: last train, lock, what is due, and what clears it. |
| `kads slots [--json]` | Global counts, slot groups with their members and holders, and per-lane occupancy. |
| `kads plan [--json] [--record]` | The starts one dispatch tick would make. Without `--record` it writes nothing. With `--record` it stores the tick's gate results and appends one `dispatch` event. It starts no session. |
| `kads log [--since D\|T] [--until D\|T] [--lane L] [--unit U] [--kind K] [--limit 100] [--json]` | Audit events, newest last. `--limit 0` means all. |
| `kads status [--json] [--view-model]` | Queue counts, running sessions, lane and account state, recent events. `--view-model` prints the view model pretty. The field-by-field match with the old Zene Status JSON is not finished (milestone M8). |
| `kads status --panel` | One JSON line for a desktop panel widget: `headline {text, level, sub}` (`KADS · 6 working · 2435 ready · 6 acc/24h · train ok · use 66%`; `KADS · stopped` / `stale` without a running supervisor; `KADS · DRAINING · …` (level warn) while the supervisor drains for a restart or stop; `KADS · RED · …` when health is red), `attention` (warn/bad = needs the owner; info = working agents, queue, train, usage), and `panel` (the numbers as data plus a `tooltip`). Prints JSON with level bad and exits 0 even when the store cannot be read. The KDE widgets and their reader `kads-bar` (with a `status --view-model` fallback and per-command timeouts) are in `ui/plasma/`; the reader is installed at `~/.local/share/kads/bin/kads-bar`. |
| `kads agents [--json] [--recent 8]` | Every agent working now: phase (`dispatched`, `preparing`, `running`, `reviewing`), unit, lane, model, harness, account, elapsed, tokens and cost so far; then the last finished with their outcome. Sees the supervisor's dispatched sessions that have no session row yet (claim, prepare build). |
| `kads health [--json]` | One verdict. GREEN only when dispatch ticked recently, every enabled schedule job ran within its interval, no lane failed its last 3 sessions in a row, nothing is stuck (a prepare past its timeout, a claim with no session, a train lock over 6 h, an open stall, a job run over 1 h), the config on disk is the live one, the store passes its integrity check, the quota windows that block on staleness are fresh and, on btrfs, metadata headroom and unallocated space are above their floors (D-163). Exit 0 green, 1 red, 3 DRAINING (below). Each red line carries its fix. The same line heads `kads status`. `--json` has `green`, `state` (`green`, `draining`, `red`), `line` and `checks`. |
| `kads tui [--refresh 15s]` | Terminal view with tabs Overview, Work, Resources, Activity and Why. Keys: Tab, Left, Right or 1-5 switch tabs; `r` refreshes; `q` quits. |

`KADS_RESOURCES=ram=<GB>,disk=<GB>,gaming=<0|1>,psi=<%>,slice_high=<GB>,slice_anon=<GB>,btrfs_meta=<GB>,btrfs_unalloc=<GB>,net=<0|1>` pins the
host readings that the floor and admission gates use (available RAM, free disk on `disk_path`, gaming
session, memory PSI `some avg60`, the sessions slice's `MemoryHigh` and anonymous memory, and the btrfs
metadata headroom and unallocated space of D-163; one btrfs pin alone reads the other as 1000 GB). Any subset works; readings left out are
probed live. This is a test and diagnostic aid, so `plan`, `why` and `slots` can be reproduced on any
host, for example `KADS_RESOURCES=ram=64,disk=500,gaming=0 kads why`. An invalid value is ignored as a
whole, with `KADS_RESOURCES ignored: <reason>` logged to stderr once, and the live probes are used.
Do not set it for a live queue: `plan --record` stores gate results computed from the pinned values.

### Quota and accounts

| Command | What it does |
| --- | --- |
| `kads quota show [--json]` | Per account: admission verdict, latest samples per window, active blocks. |
| `kads quota sample <ACCOUNT> <WINDOW> <PCT> [--resets RFC3339]` | Record one operator-entered sample (source `operator`). Window: `five_hour`, `seven_day`, `rolling`, `weekly`, `monthly`. |
| `kads quota probe` | Run every configured probe once and apply each sample it returns. |
| `kads account list` | Accounts from `accounts.toml`. |
| `kads account block <ACCOUNT> --until <RFC3339\|DUR> --reason R` | Manual block until a time (`6h`, `2d`, or RFC 3339). The time must be in the future. |
| `kads account unblock <ACCOUNT> [--kind limit\|infra\|reserve\|identity\|manual]` | Clear blocks. Without `--kind`: limit, infra, reserve and manual. Identity blocks clear only with `--kind identity`, after the profile is fixed. Exits 1 when nothing matches. |
| `kads account verify <ACCOUNT>` | Check the account's config dir and identity, as a session start would. Starts nothing. |

### Supervisor

| Command | What it does |
| --- | --- |
| `kads run [--once]` | Run the supervisor: apply config edits, handle control requests, run due schedule jobs, dispatch sessions, send pipeline notices. `--once` runs one cycle, waits for the sessions it started, then exits. |
| `kads stop [--queue] [--drain]` | Ask the running supervisor to stop. It starts nothing new and exits when its threads (trains, jobs, thread-mode sessions) finish. Session units keep running and the next `kads run` adopts them (D-115); `--drain` waits for them too. With no running supervisor it prints why, queues nothing and exits 1. `--queue` queues the stop for the next `kads run`. |
| `kads reload` | Ask the running supervisor to reload config at its next cycle. |

The supervisor also stops on SIGINT or SIGTERM, with the same "finish running threads, then exit"
behaviour; session units are left running for the next supervisor. There is no command that kills
sessions immediately.

**Session units (D-115).** Under systemd with `[sessions] mode = "unit"` (the default) every session is
its own unit `kads-s-<id>.service` in `kads-sessions.slice`: `systemctl --user list-units 'kads-s-*'`
lists them, `journalctl --user -u kads-s-<id>` and `<state>/sessions/<id>/session-run.log` hold their
output, `<state>/sessions/<id>/outcome.json` how they ended. A supervisor restart or binary update does
not wait for them (its own train and job threads still finish first), a crash does not lose them, and the
next supervisor adopts them ("adopted running session unit ..."). To stop one session: `systemctl --user
stop kads-s-<id>`; the supervisor collects it as lost and releases its unit. Rollback: `[sessions] mode =
"thread"` (or `KADS_SESSIONS_MODE=thread` in the unit) and restart; units already running are still
adopted and collected.

**Draining.** A restart (`systemctl --user restart kads-zene.service` sends SIGTERM) or `kads stop` drains:
the supervisor writes kv `supervisor.draining` (its pid, when, `signal` or `kads stop`) once, and while
that pid lives `kads health` reads `DRAINING: restart or stop in progress, N sessions left (since HH:MM)`,
exit 3, instead of red for the stopped tick and schedule jobs; every other check still counts, and a
drain past 2 h is red (a session may be stuck: `kads agents`). The marker is deleted when the supervisor
exits and at the next start; a marker whose process is gone is ignored.

**Cycle cost (D-105).** An idle supervisor (no sessions, nothing due but dispatch and review) should
use about 1% of one core and read almost nothing from `kads.db`. To see where a cycle's time goes, start
a supervisor with `KADS_CYCLE_PROFILE=1`: each cycle prints one stderr line (the journal, under systemd)
with every phase's wall time, the loop thread's CPU time and the bytes it read, for example
`dispatch=111ms/86cpu/37KB stalls=95ms/73cpu/13KB health=40ms/19cpu/13KB`. Off by default; it changes
nothing else. Without a restart, `/proc/<pid>/task/<pid>/stat` (fields 14+15, CPU ticks) and
`/proc/<pid>/io` (`rchar`) sampled over a minute give the same totals for the loop thread.

### Train, autopilot, doctor, backup, CI

| Command | What it does |
| --- | --- |
| `kads train run [--dry-run] [--force]` | Run the merge train once. `--dry-run` takes no lock and writes nothing. `--force` runs even when the train is not due. |
| `kads autopilot on` / `kads autopilot off` | Clear or set the autopilot off switch. While set, an autopilot pass does nothing. |
| `kads autopilot run` | One autopilot pass now; prints what it did. |
| `kads doctor [--json]` | Health rules over config and store. Exit 1 when any finding is bad. Rules are listed in section 8. |
| `kads doctor migrate-stuck [--dry-run \| --apply] [--json]` | D-118. Moves the units the legacy import left with no automatic way out, once: batched and claimed waits to queued, `legacy outcome` units to queued with their imported budget rows reset, budgets spent only by imported sessions reset and queued, accepted units already in the fix base to integrated (missing heads reported only), plus the autopilot's settle moves. Dry run by default; one `unit_status` event per unit (actor `migrate-stuck`) and one `ledger` event per reset; a second run moves nothing. |
| `kads prove [FILE] [--show] [--json]` | Prove the automation's rules by visiting every state they can reach (D-86): nothing gets stuck, no two rules contradict, and every written law holds; a broken law prints the shortest run that breaks it. With no FILE it proves the live configuration (written as a flow) and the home's `flows.toml`. `--show` prints the flow and stops. Exit 1 when anything is broken or a flow does not compile. Guide: `spec/FLOWS.md`. |
| `kads flow status [--db FILE] [--json]` | The flow that drives the supervisor (D-97): its mode (`[flow] drive` in `flows.toml`: `off`, `shadow`, `on`), what each process, state, counter and variable is bound to, how many real units are in each flow state, decisions compared with the engine's since start, disagreements and faults, the last five, and every real state the flow does not describe. `--db` reads a copy of the store (`sqlite3 kads.db ".backup copy.db"`) instead of the instance's. Exit 1 when the flow is broken, disagrees, faulted, or leaves real state undescribed. `kads health` shows the same as the `flow` check: amber for shadow disagreements, red when `on` and the flow cannot be evaluated. `kads why` names the flow rule and the false condition when the flow holds a dispatch (gate `flow`). |
| `kads worktree gc [--dry-run] [--pressure] [--all] [--json]` | The worktree garbage collector once (D-104, `[worktree_gc]` in CONFIG.md): strips build directories of resting and idle units and removes the worktrees of final units and of old `kads-*` directories no unit names. Prints each directory acted on (`--all`: kept ones too) with its unit, class, action, size, outcome and reason, then the run folders pruned (D-164: run, unit, status, files, size, outcome), then bytes freed and free disk before and after. `--dry-run` measures and writes nothing; `--pressure` uses disk-pressure mode (idle age 0 for builds). Refuses (exit 1) without `--dry-run` while `[worktree_gc] enabled = false`. Exit 1 when an action failed. |
| `kads backup <OUT_DIR>` | Snapshot trains, members, accepted ledger and events into `OUT_DIR`. Secret-scanned: a finding deletes the snapshot and fails. |

CI is on (owner 2026-11-17): the `ci` schedule job (`ci-watch`, every 5m) submits the promoted fix base,
pushes each train candidate when `[ci] push_on` lists `candidate`, and polls the runs. Pushes go only to
`ci/*` branches and `v*-test*` tags on the `product` remote (`[ci] remote`), never `main`, `origin` or a force.
With `[ci] submit_after_fixes = true` (D-152, off by default) neither push is made while a CI failure unit
from an earlier run is still open; the `ci-watch` line then reads `submit: skipped: waiting for N CI fix(es)
from <sha12> to merge: ...` and `kads why --train` shows a `ci fixes first:` line. Trains run as before.
`[ci] submit_after_fixes_mode = "any"` (D-153) re-runs CI as soon as one fix of the latest failing round is
merged (`waiting for 1 of N CI fix(es) ...` until then).

**Cutover:** the Python `zene-train-ci.timer` and `zene-train-backup.timer` must be stopped at cutover so two
pushers do not race. Do not stop them here; stop them in the cutover step only.

### Stages, benchmark, digest, notify

| Command | What it does |
| --- | --- |
| `kads stage list` | Stages with schedule and last run. |
| `kads stage run <NAME>` | Run one stage now, through the same gates a schedule uses. |
| `kads bench [--since D\|T] [--markdown]` | Model benchmark over the classic fix attempts. Read-only. For every pipeline's runs (roles, agents, prompt variants, tiers) use `kads stats`. |
| `kads stats [--since D\|T] [--by role\|agent\|variant\|lane] [--json]` | Outcome analytics over the runs, decisions and units: attempts, outcomes, review acceptance, rounds to accept, cost per accepted unit, decision accuracy, and `tiers.toml` suggestions. Read-only; suggestions are printed, never written. |
| `kads stats --usage [--since 7d] [--json]` | Usage rates per account and per model: sessions, failed, tokens per hour and in 24 h, cost per hour and in 24 h, accepts and accept rate, cost per accept; each quota window's burn in %/h over 6 h with when it runs out (or that it resets first); prepaid budgets with spend, $/day and days left. |
| `kads digest [--since D\|T] [--weekly]` | Print the digest (default window 1 day; `--weekly` 7 days). Sends nothing. |
| `kads notify [--check] [TEXT]` | With `--check`, send one test line through the configured notify command. Default text: `kads notify test`. |
| `kads telegram serve \| once \| check` | Owner chat over the Telegram bot (D-181, `[telegram]` in policy.toml). `serve` long-polls until killed (user unit `kads-telegram.service`); `once` does one non-blocking poll and answer pass; `check` validates the config, the credentials file (never printed) and the trigger, and calls `getMe`. |

### Import

| Command | What it does |
| --- | --- |
| `kads import-legacy <QWEN_DIR> [--dry-run] [--json]` | Import the Python `qwen/` state into the store. Read-only on the source. Idempotent: an unchanged source is a no-op. `--dry-run` prints the report and writes nothing. It also seeds the two train ledgers (D-64): the version ledger from `TRAIN-VERSIONS.json` (only while the store holds no version history) and the repair queue from `merge/SOL-REPAIRS.json` (a row is inserted only when its id is new). Both run whether or not the main fingerprint changed. |

Requires that `kads init` has been run for the home (the import loads the config first).

---

## 3. Answering "why is nothing running?"

Work through these in order. Each step narrows the question. Lane and gate names are the real ones
(`kads-dispatch` engine, gate list in `crates/kads-dispatch/src/engine.rs:26-40`).

1. **Is the supervisor up?**
   `kads status` shows the running sessions and the recent events. The pid file is
   `$H/state/kads.pid`. The supervisor status line reads it and reports `supervisor: running as pid N`,
   or a stale pid file when that pid is not a live `kads run` (the check reads `/proc/<pid>/cmdline`).

2. **Is anything wrong with the config or the store?**
   `kads doctor`. A bad finding gives exit 1. Each finding has a `fix` line. Start with `config`,
   `limit-clearing` and `quota-stale`, which explain most idle states.

3. **Which lane is blocked, and by what?**
   `kads why`. Each enabled lane prints one of:
   - `WOULD START <unit> on <account>`: it starts at the next tick;
   - a running line for an active session;
   - `BLOCKED at <gate>`, followed by `why:` (the numbers), `clears:` (a time or condition) and
     `change:` (the file and key to edit).
   Disabled lanes are summarised in one `disabled:` line at the end. `kads why <LANE>` shows one lane.
   The first gate that fails is the one reported. The lane's own conditions come first (`enabled`,
   `pause_window`, `policy_hold`, `sweep_gate`, `slot_group`, `max_open`, the account and quota gates,
   rests, `model_slots`, `schedule_block`, `queue_has_work_for_tiers`, `claim_conflict`) and the shared
   capacity gates last (`global_cap`, `account_cap`, `outside_ceiling`, `band_capacity`, `band_floor`,
   `review_backlog`, `build_pool`, `memory_pressure`, `memory_budget`, `ram_floor`, `disk_budget`,
   `disk_floor`), so a full cap is named only when nothing else holds the lane (P0-2, D-137;
   `CONFIG.md` "Gates" has the full order). With `[admission]` on, `kads why` starts with the memory
   budget's arithmetic and `kads slots` adds the headroom, PSI, disk, account caps and each lane's reserve.

4. **Is it a slot?**
   `kads slots`. Each slot group lists its members and whether it is free or held. The per-lane table
   shows `max_open`, `running`, `planned`, `held_in_review` and `occupancy`. A lane's occupancy counts
   running and planned sessions, and counts units held in review only when that lane sets
   `holds_slot_in_review = true`.

5. **Is it a unit?**
   `kads why --unit <ID>` shows the unit's state (`dispatchable`, `waiting`, `held`, ...), tier, pct,
   holding lane, account pin, failover account, dependencies, and then each lane that could take it with
   the reason. A line `no enabled lane accepts kind bug` means the kind filter is the cause, not the
   queue.

6. **Is it the queue?**
   A lane can show `BLOCKED at queue_has_work_for_tiers` with a `why:` like
   `queue has 3198 ready units, 0 match tiers [sonnet-high] (kind ok 188, tier 0, ...)`. Read the
   parenthesis: it counts units by kind, tier, urgency, pct, dependencies and holds. A count of 0 in the
   tier column means no ready unit carries a tier the lane accepts.

7. **Is it the merge train?**
   `kads why --train` shows the last train, the lock, what is due and what clears it.

8. **What happened, and when?**
   `kads log --since 20h --kind dispatch` lists dispatch decisions. Other useful kinds: `supervisor`
   (start, stop, cycle failures, notices), `config_rejected`, `config_change`, `limit`, `quota_sample`,
   `failover`, `doctor`, `train`, `verdict`, `unit_status`. Add `--lane L` or `--unit U` to narrow it.

### Worked examples: the two 2026-11-16 incidents

These are the failures the design was built to make visible (DESIGN section 13). The Python system
showed them only as a silent idle lane. Each example gives what the KADS output looks like, the fix,
and the test that pins the behaviour. The text of the `why` lines is taken from the code
(`crates/kads-dispatch/src/engine.rs:371-420`); the sample lines are not copied from a live run.

**A. A one-slot group held through review.**
The incident: a slot group shared by two lanes stayed occupied while a unit waited in review, so no
other lane in the group could start even though no session was running.

*What shows up.* A lane in the group shows:

```
hard-lane   BLOCKED at slot_group
  why:    slot_group 'hard' held by duet-features unit Q050-494 in review since <time>
  change: lanes.toml: lane 'duet-features' holds_slot_in_review = false (or remove slot_group from 'hard-lane')
```

The word `in review` means the holder is a unit awaiting review. The `running` form of the same message
means a session is active.

*Why it is now rare.* `holds_slot_in_review` defaults to `false` (decision D-01), and every lane in the
example config sets it explicitly. With `false`, a unit in review does not count toward the group. So
this gate fires only for a running session, or for a holder that has set the flag to `true`.

*Fix.*
- If the holder's flag is `true` and it should not be: `kads lane set <HOLDER> holds_slot_in_review=false`.
- If the two lanes should run in parallel: `kads lane set <LANE> slot_group=""`.
- If the holder is running: wait for it to finish, or `kads stop` the supervisor (it finishes sessions
  first). Do not kill it by name.

*Tests.* `crates/kads-dispatch/tests/engine.rs` `incident_group_slot_not_held_through_review` and
`incident_group_slot_held_when_configured`; `tests/explain.rs` `incident_why_names_the_holder_and_the_fix`.

**B. A stale personal pin and a limit on the personal account.**
The incident: a sticky pin sent work-lane jobs to the personal account, which was out of usage, and the
limit had no clearing path.

*What shows up.* A pinned unit prints the pin as advisory:

```
account_pin      personal (advisory only, not used for routing)
failover_account -
```

The pin never routes work. A lane is always tried on its own configured account. A lane that is
blocked by the personal account names it in its gate:

```
<lane on personal>   BLOCKED at quota_window
  why: account personal ... limit ...
```

A lane on `work` is not blocked by a personal limit (test `personal_limit_never_blocks_work_lane`).
The only time a unit's pin matters for dispatch is after an explicit failover: a unit on a failover
account is held to that account's verdict, and the gate says so
(`unit <ID> is on failover account <ACCOUNT>: ...`).

*The 2026-11-16 shadow data.* The personal account carries a `limit` block imported from the legacy
`CLAUDE-LIMIT-UNTIL` flag (seven_day at 100%, until 2026-11-19 03:00Z). With the example config, no
enabled lane runs on personal, so the block affects only disabled lanes and `why` output. Work
lanes were admitted at 5-hour 27% against the 40% brake (`spec/SHADOW-2026-11-16.md`, observation 2).

*Fix and clearing.*
- A `limit` that names a window clears when a newer sample of the same account and window is below the
  limit threshold (`limit_pct`, default 100). For the personal seven-day window, that means a new
  `CLAUDE-USAGE.personal.json` reading, or `kads quota probe`.
- A `limit` clears on its `until` time.
- To clear it now: `kads account unblock personal --kind limit`. It exits 1 if there is no limit block.
- `kads doctor` reports `limit-clearing` as bad when a limit is more than 7 days out and no probe covers
  that account. Add a `[[window]]` with a probe in `quotas.toml`, or unblock.

*Tests.* `crates/kads-quota/tests/quota.rs` `newer_sample_clears_limit_older_does_not`,
`expired_limit_is_cleared`, `older_sample_does_not_clear_limit`; `crates/kads-dispatch/tests/gates.rs`
`stale_pin_incident`, `failover_pin_blocks_when_pinned_account_is_limited`, `personal_limit_never_blocks_work_lane`.

---

## 4. Quota and limit handling

**Where samples come from.**
- Probes in `quotas.toml` (`[[probe]]`). Three kinds (decision D-04): `file` reads a JSON status file
  written by another program; `command` runs a program that prints JSON windows; `session_log` parses
  rate-limit events from session logs. There is no built-in OAuth or HTTP probe, because KADS does not
  read credential stores.
- The `quota-probe` schedule job (example: every 10 minutes) runs them. `kads quota probe` runs them
  once now.
- `kads quota sample <ACCOUNT> <WINDOW> <PCT>` records a reading by hand (source `operator`).

**The dependency to keep in mind.** The example probes read `qwen/CLAUDE-USAGE.personal.json` and
`qwen/CLAUDE-USAGE.work.json`. Those files are written by the Python usage monitor. While they are the
probe source, the usage monitor must keep writing them, or the work account goes stale (see stale data
below). `spec/CUTOVER.md` treats this as a precondition.

**Staleness.** Each window has `stale_after_s` (example default 900) and `on_stale`:
- `assume_limited`: a stale or missing sample blocks the window's lanes. This is the default.
- `assume_ok`: lanes start on the old number. The example sets this for the personal windows, to match
  the Python pipeline, which never checked personal freshness.
- `kads doctor` reports `quota-stale` as a warning, with the effect: for example
  `quota work five_hour: latest sample is 16m old (stale after 900s); on_stale = assume_limited, so lanes on work are blocked`.

**Brakes.** A window's `brake_pct`, or the account's `brake_five_hour_pct` in `accounts.toml`, stops
starting non-urgent work once the window reaches that percentage. Urgent lanes still pass. A time-boxed
`[[account.period]]` overrides the brake inside its interval. The work account is braked at 40% in the
example.

**Limits.** A sample at or above the limit (`limit_pct`, default 100) creates a `limit` block for that
window. Clearing:
1. A newer sample of the same account and window below the limit clears it (logged).
2. Its `until` time passes.
3. `kads account unblock <ACCOUNT> --kind limit` (operator).
A `limit` with no window clears only at `until` or by the operator. A `limit` more than 7 days out with no
probe for that account is a bad doctor finding (rule `limit-clearing`).

**Manual and other blocks.** `kads account block <ACCOUNT> --until 6h --reason "..."` sets a `manual`
block. `infra` and `reserve` blocks exist as kinds; the reserve gate is off in the example
(`[reserve] enabled = false`). An `identity` block (`kads doctor` rule `identity`, bad) means the profile
is wrong. Run `kads account verify <ACCOUNT>`, fix the profile, then `kads account unblock <ACCOUNT> --kind identity`.

**Failover.** `accounts.toml` `[[failover]] from = "personal" to = "work"` is a one-way edge.
- It applies only when `from` is not admitted. Each unit that moves records `failover_account`, and
  the dispatch event for the start records `via failover`, and a `failover` event is logged.
- Rework of that unit stays on the target only while the lane's configured account is still `from`.
- Nothing rotates back automatically. Work never returns to personal on its own.
- An advisory account pin on a unit is never used for routing (decision D-02).

**Refusals.** A session refused by a usage limit is not an attempt: the unit returns unchanged and
no budget or round is spent (principle P-05; tests `limit_is_not_an_attempt_and_leaves_the_unit_unchanged`
and `a_limited_diagnostic_is_not_an_attempt_and_leaves_the_unit_unchanged`, in `crates/kads-job/tests/`).
The design (DESIGN section 4.3) prefers the structured API error where the CLI provides it, with text
matching as a fallback and `0 tokens, rc != 0, refused within seconds` classified as `Refused`.
Text such as a build log that mentions a rate limit is not a limit (tests `codex_build_log_mentioning_rate_limit_is_not_a_limit`,
`opencode_run_limit_text_with_rc_zero_is_not_a_limit`, in `crates/kads-adapters/tests/adapters.rs`).

**Stale-data failure modes to watch for.**
- A probe file that stops updating: the window goes stale and `assume_limited` blocks its lanes after
  `stale_after_s`. `kads doctor` shows it as `quota-stale`. The fix is the probe source, not KADS.
- A probe that returns a malformed reading: `parse_probe_json_both_shapes` covers the two shapes in the
  code. A 401 from an upstream usage endpoint leaves the file old, which is the stale case above.

---

## 5. Notifications

Configured in `policy.toml`:

```toml
[notify]
command = ["notify-me"]        # the text is the last argument; no shell
min_severity = "pipeline"      # info | digest | pipeline
```

`kads notify --check "text"` sends one test line through the command. Use it after any change to the
notify command.

**Pipeline notices.** Sent at once. Generated by:
- escalations (`kads-job` escalate),
- stage failures (`kads-stages` runner),
- autopilot alerts (`kads-train` autopilot).

The supervisor sends at most five per cycle; the rest wait for the next cycle. The notify command gets
30 seconds. On the first start of a home, the supervisor sets its cursor to the newest notice and sends
nothing, so an old log is not replayed. A failed send is recorded as a `notify failed` event.

**Digest.** Severity `digest`. The `digest` schedule job (example: daily at 09:00) builds the digest for
the period since the last one (default one day) and sends it through the same command. The pipeline
hook never sends digest-severity events. `kads digest` prints one without sending.

**Doctor findings are not sent.** A `doctor` run that finds bad items records a `doctor` event
(`kads log --kind doctor`). It does not send a notice, and the digest does not list doctor findings
(`crates/kads-cli/src/supervisor.rs:783-790`, `crates/kads-stages/src/digest.rs`). If a bad doctor
finding must reach the owner, that is a gap to close before cutover (see `spec/CUTOVER.md`, risks).

---

## 6. Logs, events and state

- **Events** live in the `events` table of `kads.db`. The table is append-only: update and delete are
  blocked by triggers (`crates/kads-store/src/migrations.rs:34-36`). Every dispatch decision, session start
  and end, verdict, config change (with diff), quota sample, limit, failover, operator action and notice
  is an event. `kads log` reads them.
- **Config changes** are events too: `config_change` carries the diff; `config_rejected` carries the
  errors while the previous config stays live.
- **Session run folders** are under `state/runs/`: `brief.md` and `fix-template.md` are written for every
  attempt; `pre-leftover.patch` is written when a worktree had uncommitted edits, which are saved and then
  reverted (`crates/kads-job/src/run.rs`).
- **Train logs** are written under `runs/train/<timestamp>` (`crates/kads-train/src/train.rs:622-626`).
  The base directory those paths are joined to was not checked in this packet.
- **Stage logs** are under `state/logs/stages/`.
- **Backups** are under `state/backups/kads-backup-<stamp>/`. Each one is secret-scanned; a finding deletes
  that snapshot and fails the job.
- **The pid file** `state/kads.pid` is created by `kads run` and removed on exit. A pid file that names a
  process that is not a `kads run` is stale and is replaced.
- **Last good config** `state/config-last-good.json` is written each time a config validates. If the live
  files are rejected at startup, the supervisor starts on this copy and records the rejection.
- **Read aids (D-105).** Opening the store for writing creates, when missing, a one-row `units_version`
  table with three triggers on `units` (a counter every unit insert, update and delete raises), an index
  `idx_quota_samples_latest` and two event indexes `idx_events_kind_id`, `idx_events_kind_at`. They are
  not a numbered migration: the schema version is unchanged, so an older binary still opens the store
  (it keeps the counter and the indexes current and ignores them). Rolling back needs nothing; to remove
  them by hand: `DROP TRIGGER units_version_ins; DROP TRIGGER units_version_upd; DROP TRIGGER
  units_version_del; DROP TABLE units_version; DROP INDEX idx_quota_samples_latest; DROP INDEX
  idx_events_kind_id; DROP INDEX idx_events_kind_at;` (a current binary recreates them at its next open).

---

## 7. Accepted-work exports

Every accepted unit appends one line to a TSV export, after the database commit (`crates/kads-job/src/review_job.rs:552-553`):

| File | Holds |
| --- | --- |
| `state/exports/ACCEPTED.tsv` | fix-lane accepts |
| `state/exports/FEATURES-ACCEPTED.tsv` | feature accepts |
| `state/exports/CI-ACCEPTED.tsv` | CI-sourced accepts (CI off today) |
| `state/exports/REJECTIONS.jsonl` | rejections, with the evidence |

The database is the truth; these files are for reading and for manual merges. They are also the
reconciliation source if the Python train has to run again after a KADS period (`spec/CUTOVER.md`, rollback).

---

## 8. Health rules (`kads doctor`)

Findings are sorted bad first. Exit 1 means at least one bad finding. Rules and what they flag:

| Rule | Severity | Meaning |
| --- | --- | --- |
| `config` | warn | A validation warning from the config loader. |
| `stage-graph` | warn or bad | Two enabled producers for one output (warn). A policy that waits on a signal with no enabled producer (bad). Any other graph problem (bad). |
| `limit-clearing` | bad | A limit more than 7 days out, with no probe for that account. |
| `quota-stale` | warn | A window with no sample, or a sample older than `stale_after_s`, with its effect. |
| `policy-expiry` | warn | A policy past its `expires` date, or an unreadable `expires`. |
| `ci` | bad | CI enabled without a `push_policy`. |
| `identity` | bad | An account with an identity block. |
| `doctor-pending` | warn | A train doctor request is pending. |
| `dependencies` | warn | Units waiting on dependencies that do not exist. |
| `lane-ready` | info | Per enabled fix lane: why it is or is not ready (same engine as `why`). |
| `slot-group` | info | Slot group membership. |
| `no-exit` | warn | D-118. Units nothing will move: the legacy import's batched and claimed waits, `legacy outcome ...` driver-error/no-result/escalated units, budgets spent only by imported sessions, units in a status no KADS code writes, a waiting unit with nothing to wait for, a port-pending unit with no port unit. Fix: `kads doctor migrate-stuck --dry-run`, then `--apply`. |
| `stuck` | warn or info | D-118. Units in a status longer than its exit should take (the table `exit_of` in `crates/kads-cli/src/stuck.rs`: status, mechanism, hours). Warn for an automatic exit that did not fire, info for statuses a person decides (parked, held, human-queue). |
| `accepted-in-base` | warn or info | D-118. Accepted units whose latest accepted head is already an ancestor of the current fix base (not yet marked integrated), with heads missing from the repo listed. Fix: migrate-stuck class `already-integrated`; promoted trains mark them from D-118 on. Info when git cannot answer. |
| `review-coverage` | bad or warn | D-119. Units waiting for review, and enabled fix lanes, with no enabled review lane of another model family (D-107); warn for a fix lane with exactly one such reviewer. The family rule always binds (D-107); `[review.diversity]` has no effect. Silent with no review lane at all (`flow-proof` says so). |
| `flow-proof` | warn | The live configuration written as a flow (D-86) has a broken check other than dead rule or dead state, or the translation has a note (a step nothing runs, a gate nothing satisfies), or it could not be written as a flow. Run `kads prove` for the shortest run. |

---

## 9. Disk and resources

- **`target/`** budget is about 8 GB (DESIGN section 11). At the time of writing it measured 8.3 GB:
  `debug/` 6.4 GB and `gui/` 1.9 GB (growing during the GUI build). Prune with `cargo clean -p <crate>`
  when it grows past the budget.
- **Run folders** (`state/runs/`) are pruned by the `worktree-gc` job (D-164): folders of final units
  untouched for `[worktree_gc] runs_keep_days` (14) keep their small text artefacts (JSON, `*.md`, logs
  and patches up to 1 MiB) and lose everything else (multi-GB test logs, bun `.so` caches, build output,
  core files). Preview: `kads worktree gc --dry-run` prints a `run folders` table. **Repair checkouts**
  under `[repair] trees_dir` (D-180) go in the same run when `[worktree_gc] repair_trees_keep_hours` is set: idle that
  long, clean, not in review, and every own commit in the fix base or on a recorded repair branch (`repair trees` table). Deletion is direct
  (`std::fs`), so `df` shows the space at once. **Backups** (`state/backups/`) still have no retention in
  code; measure first, then remove old ones yourself.
- **Btrfs: `df` is not the whole story** (D-163). On btrfs, `df` can show tens of GB free while every
  byte of the device is allocated to chunks; then metadata cannot grow, renames and git ref writes fail
  with ENOSPC and writes crawl (2026-11-24). KADS reads `/sys/fs/btrfs/<uuid>/allocation` and stops new
  starts when metadata headroom is under `btrfs_metadata_floor_gb` (2) or unallocated space under
  `btrfs_unallocated_floor_gb` (5): `kads why` shows `btrfs_floor`, `kads health` is red with the numbers.
  Fix: `sudo btrfs balance start -dusage=50 -dlimit=10 /home` (repeat, or raise `-dusage`, until
  `kads health` is green); check with `sudo btrfs filesystem usage /home`.
- **On this machine `rm` moves files to the trash** (`mavis-trash`). A trashed directory does not free
  space until the trash is purged on purpose. Check `df` after any removal.
- **Per-unit worktrees** (`<worktree_root>/kads-<unit>`, ~3 GB each with `build/`) are freed by the
  `worktree-gc` job (D-104, hourly in the zene instance) and on demand by `kads worktree gc`. Preview first:
  `kads worktree gc --dry-run --all`. When free disk falls under `disk_floor_gb + [worktree_gc]
  pressure_margin_gb` the job runs before the next dispatch (at most every `pressure_every`) and strips
  builds with no idle age. It never removes a live unit's tree, a dirty tree, or anything not named
  `kads-*`; actions are `housekeeping` events in `kads log`. It deletes directly (not through the trash),
  so `df` shows the space at once.
- **Session starts are gated by floors** in `repo.toml [resources]`: `ram_floor_gb` (example 6), a higher
  `ram_floor_gaming_gb` (12) while `gaming_command` (`gamemoded -s`) reports a game, and `disk_floor_gb`
  (40) on `disk_path`. The `disk_floor` gate in `why` shows the number. The merge train also postpones
  when free disk on the train worktree is below `disk_floor_gb`, or a btrfs floor is broken (`disk_block` in
  `crates/kads-train/src/train.rs`), before its first git write.
- **A unit worktree that is not a worktree** (D-161; the 2026-11-24 `kads-3503` incident: only `build/`,
  no `.git`, so git climbed to the program repository around it and `git stash -u` took the owner's
  files). Every git wrapper refuses a mutating command (stash, reset, clean, checkout, merge, commit,
  worktree, ...) unless the directory holds `.git` and is its own `rev-parse --show-toplevel`, and sets
  `GIT_CEILING_DIRECTORIES` to the directory's parent (`crates/kads-adapters/src/gitsafe.rs`). When a
  unit's worktree directory exists but is not a worktree, the next start moves it to
  `<worktree_root>/.kads-broken/<name>-<UTC stamp>` (never deleted; `worktree gc` does not touch it),
  runs `git worktree prune` in the repository and makes the worktree again (`housekeeping` event, the
  unit is not blamed). Look in `.kads-broken/` for leftovers and remove them by hand.
- **Machine failures are not the unit's** (D-162). A worktree, git or prepare failure whose text (or
  `prepare.log`) names `No space left on device`, `Disk quota exceeded`, `couldn't set 'refs`, an
  `index.lock: File exists`, `Read-only file system` or `Cannot allocate memory` puts the unit back where
  it was claimed from (not `blocked-build`, no attempt counted) and sets the infra hold: gate
  `infra_hold` in `kads why` stops every lane's new starts for 10 min, doubled when it happens again
  within 2 h of the last hold ending, at most 2 h (rest target `infra`, kv `infra.hold`). One pipeline
  notice per hold. A worktree's `index.lock` older than 10 min with no live `git` process in that
  worktree is removed before the fix step's git commands (`housekeeping` event).
- **A dirty train worktree** (D-168; 2026-11-24: under ENOSPC a failed train's `git checkout <base>`
  rewrote the files but not HEAD or the index, and four trains postponed `train worktree not clean`
  for 9 hours). A train that finds its worktree dirty on a train branch (`[branches] train`, also
  `-attempt-*`) or a detached head saves `dirty.patch`, `status.txt`, `untracked.txt` and `head.txt`
  under `<runs_dir>/train/dirty-<stamp>/`, then `reset --hard`, `clean -fd` (not `-x`: `build/`
  stays), checks out the fix base, writes a `train worktree cleaned` event naming the patch and runs.
  Below the disk or btrfs floor it cleans nothing. Any other branch (a person may work there), or a
  git step that fails, postpones with a reason starting `train worktree not clean` that says why.
  `kads health` check `train_worktree`: amber for one such postponement, red with a notice for two in a
  row or one older than the train's `every`; the fix names the worktree. A failed or aborted train
  whose switch back to the fix base did not verify keeps `train.attempt` (with `left`), so the next
  train's crash recovery saves and cleans it. To clean by hand: `git -C <train worktree> status`, keep
  what matters, `git reset --hard && git clean -fd && git checkout <fix base>`.

---

## 10. Safety notes

- **Never kill an unverified PID.** Print what the PID is first (`ps -o pid,pgid,stat,cmd -p <PID>`) and
  confirm it is the process you mean. Signalling the wrong PID, a parent in particular, can take down far
  more than the intended session.
- **KADS kills only the process groups it spawned.** Every adapter and check child starts in its own
  group (`process_group(0)`), and the group is signalled with `kill(-pgid)`: SIGTERM, then SIGKILL after a
  grace period (`crates/kads-adapters/src/adapter.rs:115-181`, `:425-430`). Stage commands follow the same
  rule (`crates/kads-stages/src/runner.rs:167`, `:235-239`). Nothing is killed by name.
- **There is no kill-now command.** `kads stop`, SIGINT and SIGTERM all mean "start nothing new and finish
  what is running". A hung session needs an owner decision: find its process group from the run folder,
  confirm it, then signal the group yourself.
- **Never push from here.** KADS does not push. If a branch appears on a remote, the cause is outside KADS.
- **Do not run `kads run` alongside the Python loops** on the same repo. There are two train locks: KADS
  uses the `train.lock` key in its database, and the Python uses `merge/train.lock` (flock). They do not
  see each other. `spec/CUTOVER.md` sets the order that prevents overlap.
- **Do not edit `$H/state/kads.db` by hand.** Use the commands. Migrations are versioned, and the append-only
  triggers are part of the audit story.

---

## 10a. The flow drives the supervisor (D-97)

`flows.toml` can be the thing the supervisor runs from, so that what `kads prove` proves is what happens.
`[flow] drive = "off"` (the default) keeps it a checked description. Roll out in this order:

1. `drive = "shadow"`: the engine decides exactly as before; for every dispatch start, every outcome
   route, every train start and promotion and every sweep start the flow's answer is computed beside it.
   A difference is an event `flow_disagreement` (a fault is `flow_fault`), counted in `kads flow status`.
   Look at `kads flow status` and `kads log --kind flow_disagreement` until it shows none over real work.
2. Where they differ, decide which is wrong and fix that one: the flow rule (`flows.toml`) or the engine.
3. `drive = "on"`: the flow decides. A dispatch no bound rule allows is not started (`kads why` shows
   the rule and the condition that is false). An outcome follows the flow rule whose `when` holds. If the
   flow cannot be evaluated the engine's decision stands, the fault is recorded and `kads health` is red
   until it is fixed.

The change from shadow to on is one line in `flows.toml`: `drive = "shadow"` -> `drive = "on"` (the
supervisor applies it at the next config reload). Back: set it to `shadow` or `off`. Details and the
binding syntax: `spec/FLOWS.md`, "Driving the supervisor".

## 10b. Difficulty bands (D-95)

The Zene instance runs five fix duets in three difficulty bands (`policy.toml` `[[band]]`, lanes name one with `band`): top (`duet-top-opus-haiku`, `duet-top-opus-deepseek`), medium (`duet-mid-sonnet-haiku`, `duet-mid-sonnet-deepseek`), bottom (`duet-low-deepseek-haiku`), with `max_concurrent = 3`. Each unit is in exactly one band: by kind (CI is top, a port is medium), else tier, else difficulty `pct` (below 0.35 bottom, below 0.65 medium, else top), else medium. Inside a band the order is `[ranking]`.

Slots: one running session per band when every band has work. A band with nothing it can start lends its free slot, nearest band first (bottom lends to medium then top, medium to top then bottom, top to medium then bottom), so with no easy work the system runs two medium and one top. A band whose lanes are all blocked (account at its limit, lane resting, RAM) lends too. A running session is never stopped; when work returns the share comes back as sessions finish. A lane only takes units of its own band, except that, after `[bands].takeover_after` (30m) with no start possible in an easier band, a lane of a harder band may take that band's units. `kads why <lane>` prints a `band:` line (slots, running, lent and borrowed) and the gate `band_capacity` names who lent or borrowed a slot; `kads why --unit` prints the unit's band and the signal that put it there; `kads agents` shows `lane [band]`. To change the split: `share` per band (2 top, 1 medium, 1 bottom needs `max_concurrent = 4`), `kads lane disable` for a lane, or remove the `[[band]]` tables to return to the plain single queue.

## 11. Watching it, and what keeps it safe (stream/observe, 2026-11-18)

**What is working.** `kads agents` (or the `running sessions` block of `kads status`, the TUI Work tab and
the GUI Work view). A session the supervisor has dispatched but whose thread is still claiming the unit
or building its tree has no session row; the supervisor publishes those each cycle to the kv key
`supervisor.in_flight` (with its pid), and every other process counts them while that pid lives, so
`status`, `why`, `slots`, `plan`, the GUI and MCP's `kads_why` agree with the supervisor's caps.
Tokens and cost so far come from the run folder (the OpenCode event stream, a duet's `calls.jsonl`).

**Health.** `kads health`; the supervisor sends one notice, with the fix, when the set of red checks a
person must act on changes (config rejected, store corrupt, a lane failing in a row, something stuck, a
job late or hung, a blocking quota window stale). The health chips `Merge train`, `Hosted CI` and
`Task prep` read the schedule jobs (`train`, `ci` plus `[ci] enabled`, `import-new`).

**Machine.** Sampled once a minute: load, RAM, swap, free disk on each filesystem that matters (disk
path, worktree root, the store, the train worktree), running builds and the supervisor's process tree.
`kads status` shows the current values and the last hour; kv `machine.history` keeps 24 h at one point
per 5 minutes. The `disk_floor` gate now uses the lowest of the disk path and the worktree root. Floors
stop NEW starts only (`kads why` names the numbers); nothing ever stops running work.

**Prepaid budgets.** `accounts.toml [[budget]]` (account, usd, since, price_input, price_output,
warn_pct). Spend is the sessions' reported cost, else tokens at the budget's prices (OpenCode Go
reports $0). At the budget the account gets a manual block keyed to the `monthly` window (an
operator's own manual block is never touched): its lanes stop with "prepaid budget reached: ..." in
`kads why`; one notice at `warn_pct` and one at 100%. Raising `usd` lifts the block next cycle.

**Fail-safes.**
- Two supervisors on one home: the pid file is backed by an exclusive `flock` on `kads.pid.lock`; the
  second refuses with the holder's pid; the kernel drops the lock when the first dies.
- The store: `PRAGMA quick_check` at start; a corrupt or unopenable store stops the start with the fix
  (restore `state/backups/kads-db-<stamp>.db`) and one notice. A `VACUUM INTO` snapshot is taken at the
  first start of each day; the 3 newest are kept.
- Config that fails on reload: the last good config stays live (as before); kv `config.rejected` makes
  the health red until a good config is applied.
- Panics: a panic in a cycle, a schedule job or a session thread is caught and recorded; the loop goes
  on, the thread's slot is freed, and a session thread's claim and running rows are released as lost.
- Hung jobs: every schedule job except train and sweep (which have their own threads) runs on a thread;
  the loop waits 3 minutes (`KADS_JOB_WAIT_S` overrides, for tests), then leaves it running, does not
  start it again until it ends, and reports it when it does. Over an hour it is a red health check.
- Clock jumps: a job's last run stamped more than 2 minutes in the future is ignored, so setting the
  clock back does not hold a job until the clock catches up.
- A supervisor that died: the next start releases at once what the dead one held: in-flight claims
  (dispatched or preparing, no session row) go back to where they waited, its running session rows are
  lost (a pid reused by the new supervisor counts as dead), the train lock and running sweeps whose
  owner is gone are released. Each writes an event. The `autopilot` job releases a dead owner's train
  lock or sweep too. A unit the live supervisor is still preparing is never released as stuck, however
  long its prepare build takes (before this, a prepare over `session_lost_after` lost its claim).
- systemd (`spec/cutover.sh`): `Type=notify`, `WatchdogSec=20min` (the loop pings every cycle and while
  it waits for sessions at stop), `StartLimitBurst=5` in 15 min so a refusing start is not retried for
  ever. Install the binary from this branch before this unit: an older binary never sends READY=1.
