# Lane z8b2-handoff: notes for the lead

## Decision D-63 (for spec/DECISIONS.md; not edited here)

| ID | Decision | Why | Status |
|---|---|---|---|
| D-63 | The train failure hand-off and the train watch, ported from `qwen/train_sol.py` (note_failure, note_postponement, brief, postponed_brief), `qwen/train_watch.py` (postponed_streak, repeat_block_streak, the running alert) and `qwen/merge_train.py` (fail, execute_train). (a) `[train.handoff]` (kads-core `HandoffCfg`: `enabled` default false, `step` default `train-watch`, `configure_file`). A failed or aborted train (not a merge conflict or a postponement, as note_failure) is handed once to the supervise step as a unit of trigger `train-watch` with `data.job = "failure"` (kads-train/src/handoff.rs). Dedupe key `train.handoff.failure.<train>.<trains row id>` (an abort before the train branch existed uses the time). While the hand-off is on, the doctor ladder does not run (settle in kads-train/src/train.rs), as the Python SOL-QUEUE. (b) Postponements and no-run verdicts are written as Train events with `train_verdict` (`postponed` / `not_due`) and their reason, because `trains` holds real runs only. The streak is `watch::postponement_streak`: postponed events after the newest `trains` row, ended by a `not_due` event. (c) `[train.watch]` (kads-core `WatchCfg`; absent = no alerts, no postponed hand-off): running alert (lock older than `running_alert_h`), repeat refusal (`repeat_blocks` failed or aborted rows with the same `doctor::signature`), postponed alert (`postponed_alert_h`, and with the hand-off on, one `postponed` unit per next train). Each alert is a pipeline-severity Notify event sent once per occurrence (kads-train/src/watch.rs, scheduled as task `train-watch`). (d) The brief: the role prompt is the dispatcher `prompts/train-supervise-brief.md`, routing on `unit.data.job` to `train-sol-unblocker.md` or `train-sol-postponed.md`. The unblocker names `unit.data.train`. (e) A supervise answer with a non-empty `owner_decision` sends one "Needs you" notice (kads-job/src/agent_run/supervise.rs); `supervise.json` gains the optional `owner_decision` and `urgent` properties. (f) Flake fix: sweep `started` is stored at full precision and compared with the SUMMARY mtime with `>=`, as Python does; the test sets the SUMMARY mtime explicitly. (g) `pipeline::submit_at` names the entry step. | Owner 2026-11-03 and 2026-11-13 (Sol queue, postponed hand-off); the packet of z8b2-handoff. Off unless the instance turns it on (the instance has it on). | proposed (lead to confirm) |

## Files changed (all under WORK)

- crates/kads-core/src/config/repo.rs: `TrainCfg.handoff`, `TrainCfg.watch`, `HandoffCfg`, `WatchCfg` (+ Default impls).
- crates/kads-core/src/config/validate.rs: `train-watch` added to the job task list.
- crates/kads-core/tests/config_doc.rs: CONFIG_FIELDS gained six names (handoff, configure_file, watch, running_alert_h, repeat_blocks, postponed_alert_h).
- CONFIG.md: rows for `[train.handoff]` and `[train.watch]`.
- crates/kads-job/src/pipeline.rs: `submit` now delegates to `submit_at(..., step: Option<&str>)`.
- crates/kads-job/src/agent_run/supervise.rs: "Needs you" notice on a non-empty owner_decision.
- crates/kads-train/src/handoff.rs (new): failure and postponed hand-off, brief data (ports of `brief()` inputs), configure line, killed_tests, named_files, log_tail. Two unit tests.
- crates/kads-train/src/watch.rs (new): postponement_streak, tick (running, postponed, repeat alerts).
- crates/kads-train/src/train.rs: settle replaces settle_doctor (attempt events, hand-off, doctor fallback); record_attempt, last_train_id, train_attempts, next_train_name.
- crates/kads-train/src/sweep.rs: `ts_precise` (nanosecond stamp) for the run's `started`.
- crates/kads-train/src/lib.rs: `pub mod handoff; pub mod watch;`.
- crates/kads-cli/src/supervisor.rs: schedule task `train-watch` calls `kads_train::watch::tick`.
- crates/kads-train/tests/handoff.rs (new): 14 tests (below).
- crates/kads-train/tests/terra_gate.rs: `test_failed_sweep_does_not_satisfy_gate` sets the SUMMARY mtime explicitly one hour back.
- instances/zene/repo.toml: `[train.handoff]` (enabled, step, configure_file) and `[train.watch]` (4.0, 3, 6.0).
- instances/zene/schedule.toml: job `train-watch`, every 5m.
- instances/zene/roles.toml: train-supervise prompt is the dispatcher.
- instances/zene/prompts/train-supervise-brief.md (new dispatcher).
- instances/zene/prompts/train-sol-unblocker.md: `{{ unit.id }}` replaced by `{{ train }}` (set from unit.data.train, unit.id as fallback).
- instances/zene/prompts/train-sol-postponed.md: answer block gains `"outcome": "done"`.
- instances/zene/schemas/supervise.json: optional `owner_decision` and `urgent`.
- spec/TEST-PORT.md: row statuses changed as below. No count or summary line changed.
- LANE-NOTES.md (new).

## Tests added (kads-train/tests/handoff.rs)

1. a_failed_train_is_handed_off_once_with_its_reason_and_bar_log (real failing train; unit data; doctor off; dedupe)
2. with_the_handoff_off_the_doctor_ladder_takes_the_failure_and_no_unit_is_made
3. an_unexpected_error_inside_the_train_hands_off_once_with_its_message (missing worktree; Aborted)
4. a_merge_conflict_or_a_postponement_is_never_handed_off
5. streak_starts_at_the_first_postponement_after_the_last_real_run
6. no_streak_after_a_real_run
7. nothing_to_merge_ends_a_streak
8. a_postponed_train_past_the_threshold_is_told_once_and_its_next_train_handed_off
9. a_running_train_past_its_threshold_is_flagged_once
10. the_same_refusal_three_times_in_a_row_is_flagged_once
11. a_different_refusal_or_a_promotion_ends_the_repeat_run
12. without_a_watch_table_nothing_is_told_and_nothing_is_handed_off
13. the_persistent_session_is_authorized_to_edit_build_and_submit_repairs (render of the instance dispatcher)
14. a_postponed_hand_off_renders_the_postponed_brief

Plus two unit tests in handoff.rs: killed_tests_are_the_started_ones_without_a_result, shell_word_quotes_only_what_needs_it.

## TEST-PORT row changes (per section; summary lines untouched)

- qwen/test_train_failure_handoff.py: GAP 3 -> 1. COVERED +2: test_unexpected_exception_handoffs_once, test_failure_uses_enabled_sol_handoff. test_exhausted_rebuilds_handoff_latest_failure_once stays GAP (partly covered; no rebuild-without loop in KADS).
- qwen/test_train_sol_prompt.py: GAP 1 -> COVERED 1.
- qwen/test_train_watch_postponed.py: GAP 5 -> 1. COVERED +4: test_streak_starts..., test_no_streak_after_a_real_run, test_nothing_to_merge_ends_a_streak, test_note_postponement_queues.... test_a_postponed_job_is_answered_without_a_train_checkout stays GAP (partly covered).
- qwen/test_train_watch_handoff.py: unchanged (NOT-APPLICABLE rows).
- Net: 10 GAP rows changed; 7 now COVERED, 3 remain GAP (one of them, test_exhausted..., and the postponed-answer row are partial).

## Deviations and gaps (read before merging)

1. **Sol's authority is not what the prompt says.** The brief (ported, and now asserted by the render test) tells the session it may edit, build and submit repairs. The sol-train agent is `sandbox = "read-only-scan"` with tools that include no edit or build action, and `[repair] enabled = false` in instances/zene/repo.toml. The render test proves the text, not the authority. Do not turn repairs on until the sandbox and tools match the brief.
2. **`configure_file` reads the Python checkout** (`~/.local/share/zene-bunny-fix/qwen/FIX-CMAKE-ARGS`), read-only, at run time. It must move into the instance (or be copied) before the Python pipeline is retired, or the configure line silently loses its -D options.
3. **Brief data not ported exactly:** `files` uses an extension match on the excerpt (PY td.named_files not ported); `error_excerpt` is the last 40 lines (PY td.excerpt not ported); `history` is always empty (KADS keeps supervise memory in its session digest, not in unit data); `log_tail` is the last 25 Train events, not merge-train.log; `worktree` is the trees_dir (or a "no repair checkout" note while [repair] is off) and nothing creates a checkout.
4. **`urgent` is accepted by the schema and ignored by KADS.** The postponed brief still says the Sol session may mark bug clusters urgent. KADS has no such action; this is a gap.
5. **The delegation policy is not appended.** The PY sends train-sol-delegation-policy.md with every turn; the KADS sol-train agent has no prompt field for it, so it is not wired.
6. **Repeat-refusal and running alerts** count KADS rows and the in-process lock, not log lines; the thresholds are the Python constants. The running alert can only fire while the supervisor is alive, which is the same condition the Python watch had.
7. **The sweep gate is off in the new tests** (tests call `instance()` with `policy.sweep_gate.enabled = false`), so the terra_state path of the postponed hand-off is compiled and not exercised by a test.
8. **Events per attempt:** every 3 h train tick that postpones or finds nothing due now writes one Train event. Volume is small; `kads why` output and parity files are unchanged by this (no why_train change).
9. **Flake:** the reproduction was the same-millisecond race (a SUMMARY written just before the run compared against a millisecond-truncated start). Fixed in code (nanosecond start) and in the test (explicit mtime). The failure was seen once in a full run (per the packet); I did not reproduce it on demand.
10. **Known-lane-only failure** (kads-mcp socket SUN_LEN): see the test results section in the final report.
