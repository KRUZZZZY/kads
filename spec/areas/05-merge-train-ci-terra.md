# 05 - Merge train, CI, Terra priority, watchers and timers (as-built)

Scope: `~/.local/share/zene-bunny-fix/qwen/` (read-only review, 2026-11-16) and its systemd units. Paths below are relative to `qwen/` unless absolute. "Live" means the unit exists in the user systemd manager (`systemctl --user cat`) but may not be in the repo's `systemd/` copy. Anything not read is marked unverified.

## 1. Train lifecycle (`merge_train.py`)

**Entry points.** `zene-merge-train.service` (oneshot, `ExecStart=merge_train.py`, `TimeoutStartSec=12h`) runs from `zene-merge-train.timer`. Manual flags: `--force`, `--dry-run`, `--no-cohort-wait` (`merge_train.py:1024-1027`). Mutual exclusion is `merge/train.lock` via `flock` LOCK_EX|LOCK_NB; a second run prints "already running" and exits 0 (`merge_train.py:1030-1036`).

**Constants** (`merge_train.py:47-59`):
- `MIN_CANDIDATES = 25`: a train is due when at least 25 accepted commits are waiting.
- `MAX_WAIT_H = 24`: or when the oldest waiting branch is older than the base age (`age_h`) by > 24 h (line 766-767 checks `age_h > MAX_WAIT_H` where `age_h` is the age of `FIX-BASE`).
- `MAX_MERGES = 40`: oldest 40 per train (lines 778-781).
- `COHORT_MAX_WAIT_H = 24`, `MAX_REVERTS = 6`, `MIN_FREE_GB = 40`.
- `ENV_SH` (line 57-59): `unset LMMS_PLUGIN_DIR`, offscreen Qt, deps paths, ccache dir.

**Trigger sequence in `run()`** (`merge_train.py:724-908`), in order:
1. Read `FIX-BASE` and derive `train-N+1`, branch `050/m0-train-N+1` (lines 725-728).
2. `activate_terra_integrations(base)` pins required Terra integration requests to the base (lines 730-731; skipped on dry run).
3. Cohort wait: `integration_jobs.unsettled(COHORT_MAX_WAIT_H)` lists accepted patches still in focused integration. Under Terra exclusivity the list is filtered to Terra items (lines 733-735). Overdue items are logged and do not hold (736-737). If any remain and `--no-cohort-wait` is not set, the run logs "train postponed: keep <base> pinned while N accepted patches finish" and returns 0 (lines 738-743). `integration_jobs` is not in this slice (unverified internals).
4. `candidates(base)` (`merge_train.py:182-197`): reads `FEATURES-ACCEPTED.tsv` and `ACCEPTED.tsv` (rows: cluster, branch, sha). Skips branches in `merge/MERGE-EXCLUDE.txt`, clusters that have a port job queued in `state/` or `rework/` (`*-port.json`), and commits already ancestors of the base.
5. Terra gate: `terra_priority.gate(base)` (line 745). Non-empty result prints "train postponed: ..." and returns 0 (lines 746-748). See section 2.
6. "No train due" logic (lines 760-769). With zero candidates and no pending repairs and no force, it logs "no train due (nothing to merge)" and returns 0. Otherwise it returns "no train due" unless one of: force, repairs (`train_sol.pending_repairs`), `pending_integrations` (any file in `integration-pending/`), freshness early-train reason, `len(cands) >= 25`, or `age_h > 24`.
7. Ordering: `merge/MERGE-FIRST.txt` clusters go first, stable within group (lines 772-777). Then the oldest-40 cut (lines 778-781; skipped when Terra is enabled). Terra selection via `select_candidates` (lines 782-783). Freshness reordering only if the freshness gate is enabled (784-785).
8. Disk: if free space on `PROG` < 40 GB, notify and return **1** (lines 786-789). Note the return code differs from the other postponements (0).
9. Worktree guard (lines 790-800): if `zene-cachyos` is on an unpromoted `050/m0-train-N[-attempt-K]` branch and the tree is clean, switch back to the base (OOM-kill recovery). If the tree is still dirty or not on the base, return **1** (lines 798-800).
10. `dry_run(base, cands)` (lines 200-213): `git merge-tree --write-tree` per candidate against a running synthetic tip. Result: clean, docs-only conflicts (files all matching `DOC_ONLY`, lines 53-54), or code conflicts. Code conflicts go to `port_job` (lines 803-804), which queues an integration request in `integration_jobs` and adds the branch to `MERGE-EXCLUDE.txt` (lines 217-248).
11. Branch creation: an existing `050/m0-train-N` is renamed to `...-attempt-<epoch>` (lines 805-806). Then `git switch -c new base`.
12. Merge loop (lines 808-816): `merge --no-ff --no-edit`; docs-only items use `-X ours`. Merges use `gitm()` attributes: union driver, add/add driver, `regen` driver (lines 88-93). A failed merge aborts and calls `port_job`. The commit message carries `Co-Authored-By: Claude Opus 5.5` (line 811).
13. `train_sol.apply_repairs(base, new)` (line 819), then `terra_priority.merged_gate` (line 820-822).
14. Build loop (lines 824-833): `cmake --build build -j10` plus `nam_harness nam_profile rt_alloc_probe`. On failure `pin_build_error` names a culprit merge; `revert_merge` it and retry, up to `MAX_REVERTS`.
15. Snapshot and figures: `snapshot_and_figures(train)` (line 834; lines 252-321) regenerates the control snapshot, canary, A16 histogram and all-sources; returns ids and groups.
16. Bar (lines 836-892): `ctest -j{bar_jobs()} --timeout 900` from `build/tests`. `bar_jobs()` reads `merge/BAR-JOBS` (default 8). Failures are compared to `merge/baseline-failures.txt`. Each new failure is re-run solo (lines 850-852). Persistent failures are attributed: `merges_touching` the test source reverts the first culprit (lines 856-868). Otherwise `examine()` (line 871) may bisect (budget `BISECT_PER_RUN = 2`, line 374 and 837) and crash analysis (`gdb_run`, `pin_crash`) runs. A confirmed culprit is reverted via `revert_confirmed`. Unpinned failures go to `add_to_baseline` plus `test_job` (lines 881-887). Crashes with no pinned merge call `test_job(..., "crash")` and fail the train (lines 888-890).
17. Gates (lines 894-906): `bash tests/run-all-gates.sh`. Gate rows are parsed with `^\s*(\d+)\s+\S+\s+(PASS|FAIL|SKIP)\s*$`. Accepted exit codes are 0, 1, 3 (line 898). The train fails if any gate present in `merge/gates-last.json` is missing now, or if any gate that PASSed last time now FAILs, excluding gate `1` (line 900). Results are written to `gates-last.json` only after this check passes (line 903). Note: a gate that is new and FAILs is not blocked.
18. Terra `merged_gate` again (lines 904-906), then `promote()`.

**Promotion** (`promote`, lines 926-991), in order:
- `train_versions.promoted(new, base, HEAD, merged)` (line 928). It appends a ledger row to `TRAIN-VERSIONS.json` (`train_versions.py:36-61`). It raises `ValueError` when the recorded last train is not `base`, or when an existing train row has a different sha. The exception is not caught in `promote` and reaches `execute_train` (see section 7).
- `train_doctor.note_promoted()` and `train_sol.promoted_repairs(base, new)` (lines 930, 932).
- `FIX-BASE` is written to `new` (line 934). This is the commit point for "promoted".
- `terra_priority.sync(new)` (line 935): on the first promotion at or after `activate_after_train`, it touches `STOP-FIX` and `STOP-QA` and writes `TERRA-PRIORITY-STATE.json` (`terra_priority.py:155-164`).
- `integration_jobs.activate(new)` pins pending integrations to the new base (lines 937-943).
- Writes `research/reviews/<train>-<date>/STATUS.md` in the product repo (lines 945-954).
- Restarts `zene-patrol` unless `PATROL-DISABLED` exists (lines 955-958). `PATROL-DISABLED` is **present** at review time, so no restart.
- Starts `zene-train-backup.service` with `--no-block` (lines 961-964).
- `pin_latest.pin(new)` updates the taskbar build (lines 965-969). Unverified: `pin_latest` is not in this slice.
- GUI sweep and session: unless `GUI-SWEEP-OFF` exists, `systemd-run --user` starts transient units `zene-gui-sweep-<train>` and `zene-gui-session-<train>` (MemoryHigh 4G, MemoryMax 6G) running `terra-pilot/buttons/sweep.py run --train <new>` and `terra-pilot/session/session.py run --train <new>` (lines 971-986). `GUI-SWEEP-OFF` is absent at review time, so both are enabled. The sweep is detached; `promote` does not wait for it.
- Notify (lines 990-991).

**Failure** (`fail`, lines 911-923): logs `NOT PROMOTED`, notifies, switches to the base, then:
- If `train_sol.enabled()` (= `SOL-QUEUE-OFF` absent, `train_sol.py:72-73`): `train_sol.note_failure`.
- Else `train_doctor.note_failure`.
- Both skip reasons containing "merge conflict" or "postponed" (`train_sol.py:113-114`, `train_doctor.py:89-90`).

**Recovery wrapper** `execute_train` (lines 994-1020): up to two `run()` attempts. `RebuildWithout` restarts from the base. Any other exception logs "train aborted", aborts merge/revert/cherry-pick, switches to the base, and calls `fail`. `--dry-run` returns 1 without calling `fail`.

**Postponement reasons and how each clears** (all log lines in `logs/merge-train.log`):

| Log text | Source | Cleared by |
|---|---|---|
| `keep <base> pinned while N accepted patches finish focused integration` | line 741 | Each integration completes, or after `COHORT_MAX_WAIT_H` (24 h, `unsettled()`). Overdue ones log "not waiting for ..." and stop holding. |
| `Terra priority: waiting for completed buttons/session sweeps` | `terra_priority.gate`, line 191 | A sweep marker of the base reaching `complete`, or a fresh `SUMMARY.md` with a failed marker (section 2). |
| `Terra priority: N findings still need accepted fixes` | line 193 | Accepted fixes for each open Terra finding, contained in the base. |
| `Terra fixes accepted but unavailable for this train` (RuntimeError) | `select_candidates`, line 208 | Not a postponement: it propagates out of `run()` and becomes "train aborted" then `fail` (see pitfalls). |
| `only N GB free - train postponed` | line 787, returns 1 | Freeing disk. Notifies. |
| `zene-cachyos is not a clean checkout` | line 799, returns 1 | Cleaning or switching the worktree. |
| `no train due` / `no train due (nothing to merge)` | lines 760-769 | Accumulating work. Not a postponement. |

`train_watch.py` reads the "train postponed" lines (section 4).

**Versioning.** Development version strings are computed in `train_versions.py` (`identity()`, `current()`) from the milestone and the stage (default `alpha`). A feature train advances `feature_train` when the merged set contains a `Q050-` item or a `feat/050-` branch (lines 30-33, 45-48). A maintenance train advances `revision`. Unverified: the milestone values live in `TRAIN-VERSIONS.json`, not read here. `train_ci.py` and `train_backup.py` both read the ledger.

## 2. Terra priority policy (`terra_priority.py`, `TERRA-PRIORITY.json`)

**Activation.** `enabled()` (lines 38-41) is true when `TERRA-PRIORITY.json` `enabled` is true and the base train number is `>= activate_after_train` (26). `FIX-BASE` is `050/m0-train-35` at review time, so Terra policy is on. `TERRA-PRIORITY-STATE.json` records the one-time drain (`activated: true`, base `050/m0-train-26`, at 2026-11-06).

**What counts as a Terra item.** `items()` (lines 48-56) reads every JSONL line in `research/reviews/terra-gui/queue/*.jsonl`, forcing `priority=1, terra_priority=True`. `is_terra()` (line 44-45) also matches `cluster` starting with `gui-` or `angle == 'gui-sweep'`.

**Snapshot** (`snapshot()`, lines 101-135) classifies each Terra item:
- `required`: an accepted fix (in `ACCEPTED.tsv` with decision in `ACCEPT`, `ACCEPT-NOTE`, `ACCEPT-FIXED`, `CONFIRM`, lines 16 and 59-65), whose commit is not an ancestor of the base, and whose branch is not in `MERGE-EXCLUDE.txt`.
- Satisfied: accepted and already contained in the base (skip).
- `open`: no accepted fix yet. A duplicate whose sibling (same title, file and line) has an accepted, non-excluded fix counts as satisfied (`covered_by_sibling`, lines 83-98; added after a train-28 deadlock, per its comment).
- Sweep state, keyed on the base's suffix (`m0-train-N`), from `terra-sweeps/<suffix>-<kind>.json` with kind `buttons` and `session` (lines 122-133):
  - marker `failed` AND `SUMMARY.md` newer than the marker's `started` timestamp: `swept_failed`. Does not block the gate; keeps `exclusive` true.
  - marker not `complete`, OR `SUMMARY.md` missing: `waiting`. Blocks the gate.
  - marker `complete` with a summary: fine.
- `exclusive = open or required or waiting or swept_failed` (line 134).

**What `gate()` blocks** (lines 188-194): any `waiting` sweep, then any `open` finding. `required` fixes do not block the gate by themselves; `merged_gate` (lines 214-221) blocks promotion if a required branch is missing from the merged set.

**What is prioritised.**
- `select_candidates` (lines 197-211): required branches first, then the rest up to `MAX_MERGES`. If a required branch is absent or a different commit, it raises.
- `next_job` (lines 224-321): the dispatcher uses it. It returns no job when not exclusive (line 228) or when the engine is not `opencode` and no lane is given (lines 229-230). It adds open CI-urgent items (`CI-BUG-QUEUE.jsonl`, `urgent` and `ci_source_sha`) to the open order (lines 232-243). It returns nothing for lanes with `difficulty_ladder` set (lines 244-245), and for lanes that have a pending Terra QA record (lines 246-250). It picks integrations and rework first, then fresh open items (lines 251-268). Lane `bug_role` `easy` / `escalation`, `urgent_only` and `bug_queue.max_pct` filters apply (lines 285-292). Models come from `deepseek_models()` (lines 310-316), which prepends `terra_models` from `OPENCODE-FREE.json`.
- Claude-tier items are dropped unless they are integrations and `additional_models()` is non-empty (lines 304-309).

**The knobs in `TERRA-PRIORITY.json`:**
- `work_account_feature_downtime: true` and `claude_feature_ladder_during_terra: true`: **not read by any code in `qwen/`** (grep of the directory finds them only in the JSON). Their intent is enforced indirectly. The Claude feature ladder is excluded from Terra by the `difficulty_ladder` check (`terra_priority.py:244-245`). Whether the work-account downtime rule is enforced anywhere else is unverified.
- `policy` and `authorized` strings are documentation only (no code reads them).

**Current state (review time).** `FIX-BASE` = train-35. The last log lines (`logs/merge-train.log`, 11-16 10:06 to 16:06) read "train postponed: Terra priority: waiting for completed buttons sweeps", roughly every 3 h. Terra summaries for train-35 are absent at both `~/.local/share/terra-pilot/{buttons,session}/runs/m0-train-35/SUMMARY.md`. Both markers `terra-sweeps/m0-train-35-{buttons,session}.json` have status `failed`, written 11-16 03:04 and 11-15 ~21:00. By the code above, both should be `waiting`. The log names only `buttons`. That discrepancy is unverified.

**Deadlock risk (concrete).** The train cannot advance past any base whose sweep does not finish with a summary:
- No marker (the `systemd-run` in `promote()` failed): `waiting` forever (`not summary.exists()`).
- Marker `running` after a killed process: `waiting` forever (line 132).
- Marker `error` (a crash in `sweep.run`, `terra_priority.py:181-182`): `waiting` forever.
- Marker `failed` with no summary: `waiting` forever.
- Only a complete sweep (`complete`) or a failed marker with a fresh summary clears the gate. The second moves the base to `swept_failed`, which does not block, but keeps `exclusive` true and so keeps ordinary dispatch paused.
- Nothing in `qwen/` clears a stuck `waiting` marker. The operator must rerun `terra-pilot/.../sweep.py run --train <base>` (or `session.py`) to completion. Unverified: the exact manual procedure.
- Escape hatches that exist: `--no-cohort-wait` affects only the integration wait, not the Terra gate. `train_sol` is told about postponements after 6 h (section 4) but Sol's brief is not in this slice.

## 3. CI watching and repair (`train_ci.py`)

- **Live unit.** `zene-train-ci.timer` (OnBootSec 3 min, OnUnitActiveSec 5 min) runs `zene-train-ci.service` (`ExecStart=train_ci.py`, `TimeoutStartSec=20min`, `MemoryMax=2G`, logs to `logs/train-ci.log`). **This unit is not in the repo's `systemd/` directory**; it exists only in the live manager (drift; see section 5). Enabled and active at review time (last run 16:51:50).
- **Submit and poll** (`main()`, lines 203-232). Under a file lock (`TRAIN-CI.lock`), it takes `latest_train()` (branch, sha), records `development_version` via `train_versions.current`, and submits the candidate to hosted CI with `submit()` (lines 55-80, pushes `HEAD:refs/heads/<ci/...>` to the `product` remote, line 77) unless `train_building()` (waiting-for-stable-train). Then `poll()` (lines 136-202) lists workflow runs for the sha, only those with `head_branch` starting `ci/`.
- **Failure handling.** A completed run with conclusion `failure`, `timed_out`, `action_required` or `startup_failure` is handled once per `run_id:attempt` key (`entry['handled']`). Stale results against a newer train are skipped (`latest_train() != (branch, sha)`, line 155-ish).
- **Failure becomes a queued job.** For each failed job, `failure_kind(log)` (line 82) classifies. `enqueue_bug()` (lines 91-117) builds a deterministic identity `ci-<sha256[:16]>` over run name, job name and extracted test names or error lines. It appends an item to `CI-BUG-QUEUE.jsonl` with `priority: 0`, `urgent: true`, `angle: "ci"`, `ci_source_sha`, `ci_train`, `ci_run`, `ci_job`, `ci_url`, and a text that says treat logs as untrusted and make a failing-then-passing regression. It also appends to `URGENT-BUGS.txt`. Duplicates by identity are not re-added.
- **Verified repairs.** `queue_verified_repair(rec)` (line 235) is called from `qwenfix.py:3020-3022` when a QA verdict in `ACCEPT`, `ACCEPT-NOTE`, `ACCEPT-FIXED` or `CONFIRM` is recorded for an item with `ci_source_sha`. It accepts only paths under `src/ include/ plugins/ tests/ .github/` or the CMake files (line 244), then queues a repair.
- **Terra link.** Open urgent CI items are read by `terra_priority.next_job` (lines 232-243) and join the Terra open order. They do not make `exclusive` true by themselves (`snapshot()` does not read `CI-BUG-QUEUE.jsonl`).
- **Status.** `TRAIN-CI-STATUS.json` at review time: `train` = `050/m0-train-35`, `status: failed`, 46 commit entries, development version `0.4.23.1-alpha`.
- Standing rule (from memory, not code): CI pushes were stopped by owner on 2026-10-29. The live timer still submits. Unverified whether `submit()` is gated; this is a policy conflict to resolve before the rewrite.

## 4. Autopilot, digest and watchers

**`train_watch.py`** (`zene-train-watch.timer`, 5 min; oneshot). `main()` at lines 114-202:
1. Calls `terra_priority.sync(base)` (line 119).
2. Crash without verdict (lines 124-144): if the merge service's `Result` is not success and no `NOT PROMOTED` line is newer than the start, it pings and calls `train_sol.note_failure(...)`.
3. Running longer than 4 h: pings once per run start (lines 146-153).
4. Timer off: pings once (lines 155-161).
5. Base change: "back up" ping when down since (lines 163-169).
6. Postponed >= 6 h (`POSTPONED_ALERT_H`, line 30): pings, then `train_sol.note_postponement` once per streak (lines 176-186).
7. Same `NOT PROMOTED` reason 3 times in a row (`REPEAT_BLOCKS`, line 29) pings once (lines 188-196). Reason is normalised by stripping hashes and numbers (lines 101-102).
8. Kicks the Sol worker if work is queued and no worker runs (lines 198-200).
State is in `merge/WATCH.json`. `ping()` calls `notify_backend.send` (via `merge_train.notify`).

**`autopilot.py`** (`zene-autopilot.timer`, hourly, `RandomizedDelaySec=120`, `Persistent`). `run()` at lines 201-226:
- Returns immediately if `AUTOPILOT-OFF` exists. Absent at review time.
- `priority_recovery.recover()` (not in slice).
- Ledgers: `blocked-build` triggers `revive_build` (lines 82-112; only trees named `zene-qwen-*` or `zene-feat-*`, lines 32 and 85; max 2 revivals per `DEFAULTS`); `blocked-diagnostic` triggers `retry_diagnostic` (lines 114-134; after 6 h, once).
- `tune_train` (lines 140-161): if the merge service's `Result` is `oom-kill`, halves `merge/BAR-JOBS` (floor 2) and writes the value; at the floor it notifies that a person is needed.
- `watch_services` (lines 163-171): `zene-fix` or `zene-qa` inactive across two checks triggers a notify.
- `watch_trains` (lines 174-184): no promotion for more than 72 h (`stall_alert_h`) notifies at most once per 24 h.
- `journal_config`.
- Settings come from `WORKFLOW.json` key `autopilot` (lines 37-40).

**`digest.py`** (`zene-digest.timer`, daily 09:00, `Persistent`). Builds the owner digest from events since the last run (`events()`, lines 17-30) and workflow lines (lines 38-71, including `blocked` and `budget-exhausted` statuses). `weekly_scorecard()` (line 73) is stored in `DIGEST-WEEK.json` only without `--print` (line 88). Sends through the `notify` module. `--print` shows it without sending.

**`train_backup.py`** (`zene-train-backup.timer`, `OnUnitInactiveSec=5 min`). `publish()` (line 193): copies a snapshot of train records and CI evidence, runs a secret scan (`scan`, line 162; gitleaks is invoked), commits to a local clone and pushes `origin HEAD:refs/heads/ci/train-records` (line 218). `build_snapshot` raises `ValueError` on empty history (line 68). Result in `TRAIN-BACKUP-STATUS.json` (status `backed-up`, train-35 at 16:50). It also pushes to GitHub on each run, which conflicts with the 2026-10-29 "no CI pushes" rule (see section 7). The backup is started by `promote()` as well.

**`conflict_forecast.py`**: freshness gate, read only from `FRESHNESS-GATE.json`. The file is **absent**, so `config()` returns `enabled: false` (lines 48-54, defaults 37-40). Nothing from it runs.

## 5. systemd units (user manager)

Repo copies: `~/.local/share/zene-bunny-fix/systemd/` (25 files). Live manager (`systemctl --user list-timers`) also has timers not in the repo (`zene-train-ci`, `zene-reset-reserve`, `zene-control-snapshot`, `zene-worker-views`). Their definitions are not in this slice (unverified except `zene-train-ci`).

| Unit | Type | Trigger / interval | Purpose | Dependencies / limits |
|---|---|---|---|---|
| `zene-merge-train.timer` | timer | OnBootSec 30 min, OnUnitActiveSec 3 h, Persistent | runs train | - |
| `zene-merge-train.service` | oneshot | timer | `merge_train.py`; PATH; LANG en_GB; WorkingDirectory `zene-cachyos`; TimeoutStartSec 12 h | - |
| `zene-train-watch.timer` | timer | OnBootSec 3 min, 5 min after last start | watcher | - |
| `zene-train-watch.service` | oneshot | timer | `train_watch.py`; TimeoutStartSec 120 s | - |
| `zene-train-ci.timer` | timer (live only) | OnBootSec 3 min, 5 min after last start | CI submit and poll | - |
| `zene-train-ci.service` | oneshot (live only) | timer | `train_ci.py`; TimeoutStartSec 20 min; MemoryMax 2G | After network-online |
| `zene-train-backup.timer` | timer | OnBootSec 5 min, 5 min after last finish | backup | - |
| `zene-train-backup.service` | oneshot | timer | `train_backup.py`; TimeoutStartSec 15 min; MemoryMax 2G | After network-online |
| `zene-autopilot.timer` | timer | hourly, RandomizedDelaySec 120 s | `autopilot.py` | Persistent |
| `zene-autopilot.service` | oneshot | timer | `autopilot.py` | - |
| `zene-digest.timer` | timer | daily 09:00 | `digest.py` | Persistent |
| `zene-digest.service` | oneshot | timer | `digest.py` | - |
| `zene-daily-review.timer` | timer | daily 17:00 | daily review (Sonnet; not in slice) | - |
| `zene-daily-review.service` | oneshot | timer | `daily_review.py`; MemoryHigh 3G, MemoryMax 4G | - |
| `zene-usage-monitor.timer` | timer | OnBootSec 2 min, 10 min | usage monitor | - |
| `zene-usage-monitor.service` | oneshot | timer | `usage_monitor.py` | - |
| `codex-banked-reset.timer` | timer | OnBootSec 30 s, 60 s | banked reset watcher | - |
| `zene-fix.service` | service | always (Restart=always, RestartSec 30) | `qwenfix.py fix` | After network-online |
| `zene-qa.service` | service | always (Restart=always, RestartSec 30) | `qwenfix.py qa` | After network-online |
| `zene-scope.service` | service | on-failure, RestartSec 120 | `feature_scope.py --ahead 120 --workers 2 --bugs-ahead 12` | - |
| `zene-triage.service` | service | on-failure, RestartSec 120 | Luna triage watcher (clef venv) | - |
| `zene-jobserver.service` | service | always, RestartSec 5 | `bunny/jobserver.py` | - |
| `zene-patrol.service` | service | restarted by `promote()` unless `PATROL-DISABLED` | bug patrol | `PATROL-DISABLED` present |
| `zene-followup-sweep*.service/timer` | service/timer | timer has no OnCalendar/OnUnitActiveSec lines in repo copy | follow-up sweep | unverified |
| Transient `zene-train-sol` | systemd-run | started by `train_sol.kick()` | GPT 6.1 Sol unblocker | MemoryMax 10G |
| Transient `zene-gui-sweep-<train>` | systemd-run | started by `promote()` | buttons sweep | MemoryHigh 4G, MemoryMax 6G |
| Transient `zene-gui-session-<train>` | systemd-run | started by `promote()` | session sweep | MemoryHigh 4G, MemoryMax 6G |

Timer state at review: all of the above listed in `list-timers` are enabled. `zene-merge-train` last fired 16:06:47 and is due 19:06.

## 6. Knobs

| File | Key | Effect |
|---|---|---|
| `merge_train.py` constants 47-52 | `MIN_CANDIDATES` 25, `MAX_MERGES` 40, `MAX_WAIT_H` 24, `COHORT_MAX_WAIT_H` 24, `MAX_REVERTS` 6, `MIN_FREE_GB` 40 | Due rule, batch size, cohort hold, revert budget, disk floor |
| `merge/BAR-JOBS` | file, default 8 | ctest `-j` for the bar; halved by autopilot after OOM |
| `merge/MERGE-EXCLUDE.txt` | file | Branches never merged; port jobs add to it |
| `merge/MERGE-FIRST.txt` | file, read live | Clusters moved to the front of the train |
| `merge/baseline-failures.txt` | file | Known failing tests; new ones are the only ones that block |
| `merge/gates-last.json` | file, written on success | Baseline for "gates that passed now fail" |
| `FIX-BASE` | file | The validated base; train-N derives from it |
| `TERRA-PRIORITY.json` | `enabled`, `activate_after_train` 26 | Terra policy switch and threshold |
| `TERRA-PRIORITY.json` | `work_account_feature_downtime`, `claude_feature_ladder_during_terra` | Documentation only (not read by code) |
| `TERRA-PRIORITY-STATE.json` | `activated` | One-time drain already done; `sync` is then a no-op |
| `terra-sweeps/<train>-<kind>.json` | `status` (running/complete/failed/error) | Sweep gate input |
| `FRESHNESS-GATE.json` | `enabled`, `order`, `early_train`, `min_stale`, `min_behind`, `min_overlap_files`, `min_wait_h` | Freshness gate; **absent**, so off |
| `SOL-QUEUE-OFF` | flag file | Disables Sol; `fail()` falls back to doctor. Absent |
| `PATROL-DISABLED` | flag file | Patrol not restarted after promotion. Present |
| `GUI-SWEEP-OFF` | flag file | Disables sweep and session after promotion. Absent |
| `AUTOPILOT-OFF` | flag file | Disables autopilot. Absent |
| `STOP-FIX`, `STOP-QA` | flag files | Written by `terra_priority.sync` on activation; absent at review |
| `PAUSE-AFTER-CURRENT.json` | file | Present; the fix/QA loops read it (not in slice) |
| `WORKFLOW.json` key `autopilot` | ints: `max_auto_revives`, `diagnostic_retry_after_h`, `max_auto_diagnostic_retries`, `stall_alert_h`, `bar_jobs_default`, `bar_jobs_floor` | Autopilot limits (`autopilot.py:33-40`) |
| `train_sol.py` constants 53-62 | `MODEL` gpt-6.1-sol, `EFFORT` medium, `COMPACT_AT` 254000, `TIMEOUT_S` 90 min, `MAX_EXCLUDE` 3 | Sol session behaviour |
| `train_doctor.py` constants 39-44 | `STREAK` 2, `SESSION_TIMEOUT_S` 75 min, `FREE_MODELS`, `LADDER` (opus, muse, sol, free, strata) | Doctor ladder when Sol is off (ladder logic only partly read) |
| `merge/WATCH.json` | watcher state | Ping de-duplication |

## 7. Pitfalls visible in code

1. **Exception escapes the postponement path.** `select_candidates` raises `RuntimeError` when a required Terra fix is unavailable (`terra_priority.py:208`). Called at `merge_train.py:783` inside `run()`, it becomes "train aborted" in `execute_train` and then `fail()`, which pages and queues Sol. It is a missing-input condition, not a failure. It is not logged as a postponement, so `train_watch` will not count it toward the 6 h postponement alert.
2. **`promoted()` ValueError after gates.** `train_versions.promoted` (line 928) runs before `FIX-BASE` is written. A version-base mismatch aborts the promotion after the merges and gates have passed. `FIX-BASE` stays unchanged, and the next run renames the branch to `-attempt-<ts>`.
3. **Pending integrations force a train.** `pending_integrations` is in the "no train due" guard (line 766), so any file in `integration-pending/` skips the early return. A train can then run with zero candidates (no merges, but still a full build, bar and gates).
4. **Two different return codes for postponement.** Disk and dirty-tree postponements return 1 (`merge_train.py:789, 800`); the Terra and cohort postponements return 0 (lines 743, 748). A supervisor that treats non-zero as a crash will ping; `train_watch` also looks for the text, not the code.
5. **Terra activation touches STOP files.** `sync()` writes `STOP-FIX` and `STOP-QA` (`terra_priority.py:160-161`) on the first activation. Who removes them is not in this slice (unverified). If they persist, the fix and QA loops stay stopped.
6. **Two knobs are inert.** `work_account_feature_downtime` and `claude_feature_ladder_during_terra` appear in JSON only.
7. **Marker written after exception only for BaseException.** `sweep_run` marks `error` (line 182) but a process killed without an exception leaves `running`, which blocks forever (line 132).
8. **Sweep is fire-and-forget.** `promote()` starts the GUI sweep by `systemd-run` and does not record success except in the notify text (lines 975-986). The Terra gate is the only place that sees its result.
9. **Live CI timer not in repo.** `zene-train-ci.timer` exists only in the user manager. A rebuild from `systemd/` silently drops CI polling.
10. **CI and backup push policy.** `train_ci.submit` pushes `ci/*` (line 77) and `train_backup` pushes `ci/train-records` (line 218) on a 5-minute timer, despite the 2026-10-29 owner stop. Unverified whether the owner's rule has been implemented elsewhere.
11. **`re.search(...).group(1)` on `FIX-BASE`** (lines 726, 997) crashes with AttributeError if `FIX-BASE` does not match `train-N`. Caught by `execute_train`, but `run()` called directly does not catch it.
12. **Freshness gate exists but is off** (`FRESHNESS-GATE.json` absent). Its `early_train` path is silently absent from the due rule.
13. **Lock is per-train, not per-branch.** `merge/train.lock` only serialises runs; a `fail()` from one run leaves `FIX-BASE` and the switch to the base to the next run.

## 8. Rust requirements

**Design.** One supervisor binary (say `zene-supervisor`) replaces the systemd timers and oneshot services for the train family: merge train, watch, CI, backup, autopilot and digest. Keep the long-running service units (`fix`, `qa`, `scope`, `triage`, `jobserver`) under systemd or the same supervisor; that is outside this section.

**`train` module.** Types:
- `TrainState` (load and persist `FIX-BASE`, `TRAIN-VERSIONS.json`, `TERRA-PRIORITY*.json`, `WATCH.json`, `merge/gates-last.json`). Persisted atomically (temp file plus rename, as the Python does).
- `Candidate { cluster, branch, sha }`, read from `ACCEPTED.tsv` and `FEATURES-ACCEPTED.tsv`.
- `Verdict` enum: `Promoted{train, sha}`, `NotDue`, `Postponed{reason, code}`, `Failed{reason}`, `Aborted{err}`. Use distinct variants instead of return codes 0/1 (pitfall 4).

**Stage list** (each stage returns `Result<Next, Verdict>`):
1. `Due`: cohort wait, Terra gate, due rule, MERGE-FIRST ordering (lines 730-785).
2. `Select`: candidates, Terra selection, exclude lists, MAX_MERGES.
3. `Preflight`: disk floor, clean worktree, switch to base, dry run, port-job routing.
4. `Merge`: create branch, `--no-ff` merges, doc-only `-X ours`, port jobs on conflict, `apply_repairs`, Terra merged gate.
5. `Build`: build targets; pin culprit; revert; retry up to `MAX_REVERTS`.
6. `Bar`: ctest with `bar_jobs`, baseline comparison, solo re-run, attribution, revert, bisect (budget 2), crash handling.
7. `Gates`: run gates through the `Gate` trait below; compare with `gates-last.json`.
8. `Promote`: version ledger (must be first; it can fail), `FIX-BASE`, Terra sync, integration activation, status file, backup trigger, pin latest, spawn sweep and session.
9. `Fail`: notify, switch to base, hand to Sol or doctor.

**Gate interface.**
```rust
pub trait Gate {
    fn name(&self) -> &str;             // e.g. "1", "4", the gate id printed by run-all-gates
    fn command(&self) -> Command;       // e.g. bash tests/run-all-gates.sh (one shared run)
    fn pass(&self, out: &GateOutput) -> GateStatus; // Pass | Fail | Skip, parsed from ^\s*(\d+)\s+\S+\s+(PASS|FAIL|SKIP)\s*$
}
```
Pass criteria, as implemented:
- The run's exit code is 0, 1 or 3 (line 898).
- Every gate in `gates-last.json` appears in this run (line 898).
- No gate that PASSed last time is FAIL now (line 900). Gate `1` is excluded.
- Only after these pass is `gates-last.json` replaced (line 903).
Note that the single `run-all-gates.sh` run produces all rows, so the trait is one run with a per-row check. Do not model per-gate processes.

**Terra gate** is a separate trait `PriorityGate { fn block(&self, base) -> Option<Reason> }` with the sweep-marker logic in section 2 as its only input. Keep the markers as files for now.

**What may be simplified.**
- Replace the ~20 systemd units with one supervisor loop: a timer per task (interval, jitter, `Persistent` via a stored last-run time), a lock file per task, and `Restart` for long-running ones.
- Drop the `systemd-run` transient units for Sol and sweeps; run them as supervised child tasks with memory caps (cgroup via `systemd-run` or `prctl` if still needed).
- Delete the dead paths: `train_ci.main` if CI stays stopped, the `-attempt-` branch renaming (keep only the clean-tree restart), and the doctor ladder if Sol is always on.
- Make the knobs real or delete them: `work_account_feature_downtime` and `claude_feature_ladder_during_terra` should be either enforced in the dispatcher or removed from the JSON.
- Replace the `re.search(...)`-based log parsing in `train_watch.py` (`postponed_streak`, `repeat_block_streak`, `last_log`) with structured events. The rewrite should write an event log (`{kind, train, code, reason, at}`) and derive the alerts from it.
- Replace `flock` on `merge/train.lock` with an advisory lock held by the supervisor, and keep the same single-writer rule for `FIX-BASE`.

**Behaviour to keep exactly.** The commit point is the `FIX-BASE` write. Gates compare against last-good state. `required` Terra fixes must be contained in the train before promotion. Sweeps must reach a summary before the next train, and a stuck sweep must be visible as a postponement with a reason and an alert after 6 h.
