# Lane z8a-terra: LANE-NOTES

Port of the Terra priority gate (`qwen/terra_priority.py`, `qwen/TERRA-PRIORITY.json`) into KADS as the
config-driven `[sweep_gate]`, with its Python tests.

## Decision

Entry for `spec/DECISIONS.md` (not edited here; same table format as the last row there):

| ID | Decision | Why | Status |
|---|---|---|---|
| D-57 | Terra priority is a generic, config-driven sweep gate: `[sweep_gate]` in policy.toml (`enabled`, `activate_after_train`, `kinds`, `item_filter`, `exclusive_exempt`, `summary`, `note`). Once the fix base is train N >= `activate_after_train`, every unit matching `item_filter` is a Terra finding. The next train waits until each Terra finding has an accepted fix contained in the base and each sweep kind has a completed record for the base; the train picks required fixes first and refuses a promotion that lacks one (a train-level postponement, not a failure). While the gate is exclusive, dispatch starts only Terra units and units matching `exclusive_exempt`. Sweep state is kv `sweep.<train>.<kind>` (running, complete, failed, error); `kads train sweep` records by hand and `kads train sweep-run` runs a command and records it. The instance's old disabled `[[policy]] terra-priority` is replaced by the table. `examples/zene` is unchanged. | Owner rule in TERRA-PRIORITY.json: after train 26 every Terra finding is fixed and accepted before the next train, with completed sweeps and every required fix included; ordinary work paused while Terra work exists; two 2026-11-10 allowances (Claude feature ladder; work-account feature spare capacity). The old policy could never fire: its signal producer was not ported (D-52, doctor finding). | proposed (lead to confirm) |

## Files changed (against base/)

- `crates/kads-core/src/config/policy.rs`: `SweepGateCfg` (serde default: off, activate 26, kinds buttons + session, item_filter `unit.terra`), `PolicyFile.sweep_gate`, const `SWEEP_EXCLUSIVE_SIGNAL = "sweep_exclusive"`.
- `crates/kads-core/src/config/validate.rs`: `sweep_gate()` check (activation not negative; kinds plain words and unique; when enabled: kinds non-empty, item_filter present and parsing, exclusive_exempt parsing). New test `sweep_gate_checks_its_expressions_kinds_and_activation`.
- `crates/kads-core/tests/config_doc.rs`: the six new field names added to the guard list (strengthens it).
- `crates/kads-train/src/sweep.rs` (new): `Containment` trait (`GitContainment` for production), `snapshot`, `gate_reason`, `select_candidates`, `merged_gate`, `record_manual`, `sweep_run`, `write_record`, `exclusive_for_dispatch`, `UnitCtx`.
- `crates/kads-train/src/train.rs`: header line 9-10 rewritten (no "no Terra gate"); `TrainCtx.sweep` field; gate check at step 1b (before the worktree check, force included); `select_candidates` replaces `take(max_merges)` only when the gate is on; `merged_gate` after the merge loop and again before promote; activation recorded once at promote; `why_train` gains `terra gate:` lines when enabled. `read_list`, `fix_base` made `pub(crate)`; `current_fix_base` added.
- `crates/kads-train/src/lib.rs`: `pub mod sweep`; re-export `current_fix_base`.
- `crates/kads-train/tests/train.rs`: one `TrainCtx` literal gets `sweep: None` (no assertion changed).
- `crates/kads-train/tests/terra_gate.rs` (new): 27 tests.
- `crates/kads-dispatch/src/engine.rs`: `"sweep_gate"` in `GATES` after `policy_hold`; `gate_sweep`, `sweep_refusal`, `prefer_terra_over_exempt` (exempt units dropped when a Terra unit survives for the lane); applied in `fix_survivors` and `select_review`.
- `crates/kads-dispatch/src/explain.rs`: description for `sweep_gate`.
- `crates/kads-dispatch/tests/sweep_gate.rs` (new): 11 tests.
- `crates/kads-cli/src/cli.rs`: `TrainCmd::Sweep` and `TrainCmd::SweepRun` (`kads train sweep <train> <kind> <status>`; `kads train sweep-run <train> <kind> -- <cmd...>`).
- `crates/kads-cli/src/ops_cmds.rs`: `train()` dispatches to `train_run` or the sweep commands; `TrainCtx` gets `sweep`.
- `crates/kads-cli/src/supervisor.rs`: auto-train `TrainCtx` gets `sweep`.
- `crates/kads-cli/src/dispatch_cmds.rs`: `tick()` sets the `sweep_exclusive` signal on the world when the gate is enabled (so why, plan, slots, supervisor all see it).
- `crates/kads-cli/src/schema.rs`: `sweep_gate` keys in the policy schema.
- `CONFIG.md`: `[sweep_gate]` key rows; gate table gains row 3 `sweep_gate` and renumbers 3-16 to 4-17 ("all 17"); TERRA-PRIORITY.json mapping row updated.
- `instances/zene/policy.toml`: old `[[policy]] terra-priority` removed; `[sweep_gate]` added (enabled true, activate 26, kinds buttons/session, `item_filter = 'unit.terra or unit.angle == "gui-sweep"'`, `exclusive_exempt = 'unit.kind == "feature" and (lane.account == "work" or lane.difficulty_ladder)'`, summary path to the Python terra-pilot SUMMARY.md, owner note). Ranking comment updated.
- `instances/zene/README.md`: one sentence on Terra priority.
- `spec/TEST-PORT.md`: row changes only (see below).

Not changed: `spec/DECISIONS.md`, `spec/parity/`, `spec/TRACEABILITY.md` (no F-row covers Terra; F-105 and D-14 are generic prefer-policy rows, unchanged), `instances/zene/stages.toml` (the disabled `terra-snapshot` stage still says it is waiting for a port; its comment is stale but harmless), `examples/zene/*`.

## Deviations from the brief (and why)

1. **Summary-only satisfaction dropped.** Python counts a sweep as done when `SUMMARY.md` exists even with no marker. The brief says a missing record is waiting, and the owner rule says "completed sweeps", so KADS requires a recorded `complete`. Tests `setUp` records completes instead of only writing summaries. Consequence: see "Operational warning" below.
2. **Summary path is a config template** (`[sweep_gate].summary`, `{train}` and `{kind}`). The brief did not list it; it is needed to keep the Python rules that a complete sweep needs its SUMMARY and a failed sweep is done only with a fresh SUMMARY.
3. **Item filter has no prefix test.** The expression language cannot say "cluster starts with gui-". The instance uses `unit.terra or unit.angle == "gui-sweep"`; an importer must set `data.terra = true` on gui-* clusters. No importer exists in KADS, so nothing is Terra until one does.
4. **Exemptions use flags, not names.** `lane.difficulty_ladder` (opus-1, sonnet-2, opus-2) is the Claude feature ladder. `lane.account == "work"` is the work-account allowance. The engine takes an exempt unit only when no Terra unit survives for that lane.
5. **Gap, owner decision needed:** Python's `next_job` gives no Terra job to `difficulty_ladder` lanes. KADS cannot express "this lane may not take Terra", because Terra is always admitted, so ladder lanes can take Terra fixes in KADS. This is more permissive for Claude work, not a relaxation of the next-train gate. Needs a lane-scoped exclusion if the owner wants the Python behaviour.
6. **CI urgent items (`unit.ci`) are not in the gate.** The Python old policy and `next_job` add open urgent CI items. Not ported.
7. **Dispatch gate text is generic** ("Terra priority: ordinary work is paused ...") because dispatch reads only the signal, not the snapshot. The exact PY texts are used by the train gate (`gate_reason`).
8. **Signal is set only in `dispatch_cmds::tick`.** Callers that call `World::load` and `evaluate` directly (kads-ui `snapshot.rs`, kads-mcp `tools.rs`) do not see the signal, so their views can show lanes as not exclusive while dispatch refuses them. Not changed here.
9. **Activation** is one kv record `sweep_gate.activated` plus an event, written at the first promotion at or after activation. No STOP files, no drain (the brief's point 5).
10. **Postponement, not failure.** A postponed merged gate (required fix missing or reverted) returns `Postponed`, as the gate reason does. The Python code's exact return path was not read.
11. **Test `test_not_active_until_train26_is_promoted` and `test_activates_at26...` are ported but their TEST-PORT rows stay NOT-APPLICABLE.** Only GAP rows change under the lane rules.
12. **`sweep_run` takes an argv**, not a function: spawn failure or a signal kill is `error` and returns an error; any other exit is `complete` (0) or `failed` (returns the code).

## Operational warning (read before enabling on the live instance)

With the instance config, `kads why --train` on a shadow copy reads `fix base 050/m0-train-35`, which is active. No sweep records exist in the store, so both kinds are waiting and **every lane is refused at `sweep_gate`** (checked on the shadow: `duet-deepseek-haiku BLOCKED at sweep_gate`). Ordinary dispatch stops until someone records completed sweeps for the current base with `kads train sweep <base> buttons complete` (and `session`), or runs them with `kads train sweep-run`. Python would have counted an existing `SUMMARY.md` as done (deviation 1). The lead should decide before the instance is used live: either record sweeps, or allow the summary-only fallback.

## Port status: test rows

Python `qwen/test_terra_priority.py`:
- Of the 37 Python test functions in this file, 25 have a Rust twin with the same name in `crates/kads-train/tests/terra_gate.rs`, with the same inputs and expectations (22 of them flip GAP to COVERED; 3 are partial or NOT-APPLICABLE, see below). Not ported here: 12. Of those, `test_deepseek_and_claude...`, `test_reworks...`, `test_claimed...`, `test_claude_feature...` are dispatch tests already COVERED elsewhere; `test_local_and_luna...`, `test_deepseek_feature_slots...`, `test_sync_requests...` are NOT-APPLICABLE; `test_terra_qa...`, `test_normal_and_feature...`, `test_ordinary_integration...` are PORT rows (proposed dispatch tests, not in this packet); `test_only_terra_companions...`, `test_batch_companions...` are batching (F-088, not built).
- TEST-PORT section `## qwen/test_terra_priority.py`: COVERED 4 -> 26 (+22, each a `kads-train/tests/terra_gate.rs` test). GAP 25 -> 3 (-22). Still GAP: `test_blocked_or_exhausted_bug_still_blocks_train` (partial: gate half only), `test_only_terra_companions_are_in_priority_jobs` and `test_batch_companions_are_claimed_before_another_dispatch` (batching not built, F-088).
- `## qwen/test_merge_train_repairs_due.py`: `test_terra_gate_still_blocks_pending_repairs` stays GAP (partial: gate half in `terra_gate.rs`; Area 2 repair queue absent). Row reason text updated. Index bullets (lines ~465 and ~733) updated to match.
- Section summary/count lines and the `Summary` table: unchanged, as the rules require.

Counts per section, for the lead to reconcile: Terra section COVERED +22, GAP -22. Repairs section GAP 0 change.

## Tests added

- `crates/kads-train/tests/terra_gate.rs` (27): 25 with Python names from `test_terra_priority.py` (the 22 COVERED names, including `test_force_and_no_cohort_wait_cannot_bypass_terra_gate` as a real `run_train` with force; plus `test_not_active_until_train26_is_promoted`, `test_activates_at26_and_persists_for_future_trains`, and `test_blocked_or_exhausted_bug_still_blocks_train`, which is partial); 1 with a Python name from `test_merge_train_repairs_due.py` (`test_terra_gate_still_blocks_pending_repairs`, partial); and 1 non-PY end-to-end test `test_accepted_terra_fix_is_merged_before_the_base_moves` (a real train on a fixture repo: the required fix merges and the train promotes with it).
- `crates/kads-dispatch/tests/sweep_gate.rs` (11): `no_sweep_gate_table_changes_nothing`, `a_disabled_sweep_gate_changes_nothing`, `exclusive_blocks_a_non_terra_fix`, `exclusive_allows_a_terra_fix`, `angle_marker_is_a_terra_finding_too`, `exclusive_allows_an_exempt_feature_when_no_terra_is_available`, `exempt_feature_waits_while_a_terra_unit_is_available_to_its_lane`, `a_claude_ladder_lane_is_exempt_for_features`, `exempt_does_not_admit_bugs`, `not_exclusive_lets_ordinary_work_run`, `a_queued_non_terra_unit_is_refused_at_the_gate`.
- `crates/kads-core/src/config/validate.rs`: `sweep_gate_checks_its_expressions_kinds_and_activation` (1).

## Commands and results (WORK, exit codes unpiped to logs in target/)

- `cargo build --workspace` (w-build1.out): EXIT 0, 0 warnings.
- `cargo test -p kads-train --test terra_gate` (w-terra3.out): EXIT 0, 27 passed.
- `cargo test -p kads-dispatch --test sweep_gate` (w-disp4.out): EXIT 0, 11 passed.
- `cargo test --workspace --no-fail-fast` (w-ws3.out): EXIT 101 (one failure, below). Summed `test result:` over all binaries: **1050 passed, 1 failed (1051 run)**. Lane baseline was 1012 tests; 1051 = 1012 + 39 new (27 + 11 + 1). No existing test was edited except one `TrainCtx` literal and a guard list in `config_doc.rs`.
- The one failure: `kads-mcp` `socket_round_trip_handshake_then_messages`, panic "path must be shorter than SUN_LEN". Known lane-only failure per LANE-RULES (the lane path is too long for a unix socket). Not fixed.
- `cargo test -p kads-cli --test parity` (w-parity.out): EXIT 0, 2 passed. `spec/parity/` unchanged.
- `cargo clippy --workspace --all-targets -- -D warnings` (w-clippy3.out): EXIT 0. (One redundant-closure finding fixed earlier in `engine.rs`.)
- Shadow config check: `./target/debug/kads --home target/tmp/shadow-check2 config check` prints **`config ok (2e6ab8a0e3dd)`** (the shadow was made with `cp -r instances/zene target/tmp/shadow-check2`).
- CLI smoke on shadow `target/tmp/shadow-sweep`: `train sweep ... complete` recorded; `train sweep ... bogus` refused (exit 1); `train sweep-run ... -- sh -c 'exit 3'` recorded failed and returned 3; `train sweep-run ... -- /nonexistent/xx` recorded error and returned 1; `why --train` printed the terra gate lines; `why` showed the sweep_gate refusals.

## Not verified / skipped

- Not run against a real `zene-cachyos` repo, real Terra queue, or real sweeps. The gate's containment in production is `git merge-base` against the configured repo path; tested only with a fixture repo and the mocked table.
- `kads train sweep-run` uses argv and inherits stdio; Python's sweep runner details (systemd units, MemoryHigh) are not ported.
- The `kads` binary was rebuilt via the workspace test run. A standalone rebuild after the last schema edit was not separately run; the workspace run covers it.
- The earlier shadow copy at `target/tmp/shadow` was not refreshed. A safety check blocked the `rm -rf` in LANE-RULES' shadow recipe, so I used new shadow directories (`shadow-sweep`, `shadow-check2`) with `cp -r` only. Nothing was deleted.
- `kads doctor` was not run on the new config; the stage-graph finding that the old policy caused should be gone (the policy is removed), but not checked.
- The two Python knobs `work_account_feature_downtime` and `claude_feature_ladder_during_terra` are not read by any code, as before; their meaning is in `exclusive_exempt`.
