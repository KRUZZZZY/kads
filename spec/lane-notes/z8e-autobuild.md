# Lane z8e-autobuild: notes for the lead

Packet: the owner's "autobuild" (the automatic build and bar machinery), ported as three pieces: the
build-slot pool, pause windows, and build-blocked revive by changed inputs. Decision D-66 below.

## Interpretation of "autobuild" (D-66)

Read as the brief's list (a)-(c) and the 2026-11-12 pause window:

- (a) The build-slot pool (`PY/bunny/jobserver.py`, `build_guard.py`): ported as a model plus config,
  gate and per-build environment. The make FIFO and the shims are external and stay so.
- (b) The hourly autopilot and (c) BAR-JOBS: already ported (`autopilot.rs`, `train.bar_jobs`). Not touched
  beyond the revive rule in (3) below.
- The pause window: `verification/autobuilder-evening-pause-20261112/pause_window.py` was read. It does
  NOT stop services. It runs `systemctl --user mask --runtime` on the listed services, stops the listed
  timers, and touches the `STOP-FIX`, `STOP-QA` and `STOP-TASK-PIPELINE` flags, so running jobs drain. It
  resumes at 21:00 by unmasking and removing the flags. The brief said "stops services/timers incl. CI";
  the script's real behaviour is recorded here, and the KADS mechanism follows the brief's `stops` list.
- The window is 2026-11-12, expired (today is 2026-11-17). It is in the instance as a disabled example.

## Decision D-66

| ID | Decision | Why | Status |
|---|---|---|---|
| D-66 | (1) `[build_pool]` in repo.toml (`BuildPoolCfg`): tokens, max_builds, max_jobs, min_free_gb, reserve_gb_per_token, nice; absent = no change. Validation refuses out-of-range values; Python clamped them. (2) A build is a fix-role session, a review session on a lane flagged `build`, or the merge train. The `build_pool` dispatch gate refuses a build when `max_builds` builds are running, planned this tick, or a merge train is running (`World.build_trains`, set by the supervisor). (3) Each build session gets `MAKEFLAGS=-j<n>` and `CMAKE_BUILD_PARALLEL_LEVEL=<n>`, n = 1 + tokens borrowed from the pool; the pool's target falls with free memory (PY formula). The merge train's bar still uses `train.bar_jobs`. (4) `[[pause_window]]` in schedule.toml: name, start, end, tz (UTC, local, +HH:MM, Europe/London), one-off `date` or `days`, `stops` (dispatch, train, ci, schedule:<job>), `enabled`, `note`. An active window that stops dispatch refuses every lane with gate `pause_window` (explain text names the window and its end). A stopped job or train reports `skipped` and uses up its due time. Nothing running is stopped. (5) `Europe/London` is the one named zone: the UK rule (EU since 1996) is hard-coded in `timeutil.rs`, an exception to D-07. (6) Blocked-build revive: a unit with a recorded `blocked_tree` is released when its tree's HEAD or `build/CMakeCache.txt` changes, not on a fix-base move (PY `issue_ledger.build_stamp`). A unit with no tree keeps the base-move revive. (7) Notify backends are not added (owner decision: Telegram needs secrets). | Owner's packet, "autobuild" as read above. KADS has no make FIFO, so the pool is a model with a fixed per-build `-j` and a dispatch gate; this is the honest part of the port. | proposed (lead to confirm) |

## Results

Baseline, before any edit (`cargo test --workspace --no-fail-fast`, `target/w-baseline-test.out`):
1164 passed, 15 failed (1179 in total). The brief's "1179 passing" counts the failures too. The 15 were
4 `kads-cli` doctor tests and 11 `kads-train` handoff tests, failing with `instance rejected: unknown field
duet_prompts` and similar. They passed on every later run, including after the edits, and I did not find the
cause. The kads-mcp socket test passed in that baseline run.

Final (after all edits, `target/w-test-final.out`): 1206 passed, 1 failed. The one failure is the known
lane-only `kads-mcp socket_round_trip_handshake_then_messages`, which I did not try to fix. Net +28 tests.

| Command | Exit |
|---|---|
| `cargo test --workspace --no-fail-fast` | 101 (only the known socket test) |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `cargo test -p kads-cli --test parity` | 0 (spec/parity not modified) |
| shadow: `kads --home <copy of instances/zene> config check` | 0, prints `config ok (de089e49527e)` |

`rustfmt --check` fails on the untouched baseline too (for example kads-adapters/src/adapter.rs), so no
formatting pass was done.

## Tests added

- `crates/kads-core/tests/build_pool.rs`: the three ported TokenTests (same inputs as Python), a not-ready pool
  lends nothing, the default values, absent table loads, valid table loads, bounds are validation errors.
- `crates/kads-core/tests/pause_windows.rs`: inside and outside the one-off window, a one-off date does not
  repeat, Europe/London BST boundary and the UTC contrast, recurring days, the stop filter, a disabled window
  is inert, validation (date and days, stops, bad times and zone, equal ends, expired warning).
- `crates/kads-core/src/buildpool.rs` (unit): target formula, fallback jobs, env values.
- `crates/kads-core/src/timeutil.rs`: no new inline tests (the zone is covered by pause_windows.rs).
- `crates/kads-dispatch/tests/build_pause.rs`: pause refuses with the window name and end; outside it starts;
  no table changes nothing; the pool admits max_builds and refuses the next; a running build or a merge train
  takes the slot; a running review session takes no slot.
- `crates/kads-train/tests/autopilot.rs`: `a_new_fix_base_alone_does_not_release_a_build_blocked_on_its_tree`
  (PY test_build_failure_waits_for_actual_changed_inputs), `a_source_commit_releases_a_build_blocked_unit_and_no_change_does_not`
  (PY test_source_change_unblocks_while_no_change_does_not, build-blocked kind), `a_unit_with_no_tree_keeps_the_base_move_revive`.

Fixture-only edits (no assertion changed): `build_trains: 0` added to the World literals in
kads-dispatch/tests (accounts, engine, explain, gates, pace, ranking, steps, sweep_gate) and kads-ui/tests/vm.rs
(2 literals). The World struct gained the field.

## Files changed (under WORK)

- kads-core: `src/buildpool.rs` (new), `src/lib.rs`, `src/timeutil.rs`, `src/config/repo.rs`, `src/config/schedule.rs`,
  `src/config/validate.rs`, `src/config/mod.rs`, `tests/build_pool.rs` (new), `tests/pause_windows.rs` (new)
- kads-dispatch: `src/engine.rs` (GATES: `pause_window` after `enabled`, `build_pool` after `global_cap`; two gates),
  `src/position.rs` (`session_builds`), `src/explain.rs` (clears text), `src/world.rs` (`build_trains`), tests as above
- kads-job: `src/ledger.rs` (`build_stamp`, `git_head`), `src/run.rs` (hold stamp from the tree; `blocked_tree`)
- kads-train: `src/autopilot.rs` (revive by build stamp), `tests/autopilot.rs` (3 tests)
- kads-cli: `src/supervisor.rs` (pool state, `update_build_pool`, pause skips, train admission, env on build
  sessions, reap returns tokens), `src/runners.rs` (`BuildEnvRunner`), `src/dispatch_cmds.rs` (`tick_with`),
  `src/schema.rs` (keys `build_pool`, `pause_window`)
- `CONFIG.md`: `[build_pool]` section, `[[pause_window]]` rows and validation, Europe/London note, `build` flag, `nice` in the parsed-only appendix
- `instances/zene/repo.toml`: `[build_pool]` with the Python values. `instances/zene/schedule.toml`: the disabled 2026-11-12 `[[pause_window]]`
- `spec/TEST-PORT.md`: 9 table rows changed (see below). `spec/TRACEABILITY.md`: F-041 to PARTIAL; F-036 evidence and notes.
- `LANE-NOTES.md` (new, this file)

## TEST-PORT rows

Changed, table rows only:
- COVERED (4): `test_build_failure_waits_for_actual_changed_inputs`; `TokenTests` x3 (the model; the FIFO is external).
- NOT-APPLICABLE (5, marked "EXTERNAL" in the reason): the five `RealBuildTests`. The legend has no EXTERNAL class,
  so I used NOT-APPLICABLE with the prefix. The lead may prefer a new class.
- GAP kept (1): `test_source_change_unblocks_while_no_change_does_not`. Its build-blocked kind is covered by a new
  test, but the Python test is about a blocked-diagnostic, which KADS releases on a timer (F-037).
- test_notify rows: unchanged, GAP (Telegram and webhook are an owner decision, and the secrets are needed).

Summary counts were not touched, per the rules. Deltas for group D (build limits and workflow), if the lead
wants them recorded: COVERED +4, NOT-APPLICABLE +5, GAP -9. Totals: COVERED 85 to 89, NOT-APPLICABLE 80 to 85,
GAP 241 to 232. The bullet list of "[GAP] ... -> missing" lines near TEST-PORT.md:1122-1162 was not changed, so
it is stale for these 9 rows.

## Deviations and risks (please read)

1. LIVE INSTANCE THROTTLE. `instances/zene/repo.toml` now has `[build_pool]`. Under the brief's rule, every fix
   session is a build, so the gate caps fix sessions at `max_builds` = 2. The instance's global `max_concurrent`
   is 5 (`policy.toml`). Live concurrency would fall from 5 to 2. If the Python slots gated only the make runs
   (`build_guard`), this is wrong. Recommend the lead confirm the rule or comment the table out before merge.
2. The pool is a model. KADS has no make FIFO, so tokens are never drawn by an external make. The per-build `-j`
   is fixed from the pool. The FIFO and the jobserver stay external (F-041 PARTIAL).
3. Blocked-build stamp: KADS blocks a build only when a worktree cannot be made. The stamp is the tree HEAD plus
   the CMakeCache only when `blocked_tree` exists and has a HEAD; otherwise it is the base SHA as before. Edge case:
   a worktree-failed hold on a stale directory that has a HEAD now releases on tree change, not on base move.
   Units blocked before this change have no `blocked_tree`, so they behave as before.
4. `World.build_trains` is set only by the supervisor's dispatch (`tick_with`). `kads why` and the UI call `tick`
   with 0, so they do not show a running train as a held build slot. The store records a train only on finish.
5. The merge-train bar takes its parallelism from `[train].bar_jobs`, not from the pool. `nice` is parsed only.
6. `reap` (which now returns borrowed tokens) runs in `run()` after each cycle, and in `update_build_pool`. I did not
   change that structure, so `running` is pruned only there.
7. Not directly tested: the supervisor wiring (`update_build_pool`, `BuildEnvRunner`, the job pause skip, and the
   train pool-full skip). These are covered only indirectly by the gate and model tests. Listed as a gap in the
   TRACEABILITY F-041 row.
8. CONFIG.md's time-zone line changed: Europe/London is now accepted (only that named zone). Quiet-hours `tz`
   accepts it too, as a side effect (`parse_zone`).
9. An enabled one-off pause window whose date has passed gives a validation warning. The instance's example is
   disabled, so no warning.

## Not done

- No Telegram, webhook or ntfy backends (owner decision; the test_notify rows stay GAP).
- No commits, no push, no network, no real model calls, nothing run from zene-bunny-fix, and no read of the
  sb-config or token files. The product tree was not touched.
- Shadow runs only: `kads config check` on a copy. No `kads run`.
