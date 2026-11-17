# g4-port lane notes

## Scope
Ported Python test behaviour into Rust tests for the PORT rows of `spec/TEST-PORT.md`. No product
code changed. No decision entry (D-71) is needed, and `spec/DECISIONS.md` was not touched.

The brief said 28 PORT rows. `grep -n "| PORT |"` finds 29 table rows (the 30th match is the Summary
header). All 29 were worked. Four PORT bullets that have no table row were left alone:
`test_rejects_resource_trip_even_with_complete_summary` (line 468), `test_review_sweep.py::parse_verdict`
(726), and the two duet sub-check bullets at 937-938 (not in this packet).

## Row results (29)
COVERED (25):
- test_account_infrastructure_pause_blocks_even_urgent_dispatch: kads-quota/tests/quota.rs::an_infra_block_holds_an_urgent_lane_too
- test_outage_requeues_same_identity_and_round_with_dirty_tree_preserved: kads-job/tests/run_fix.rs::a_transient_outage_keeps_round_resume_and_the_dirty_tree
- test_custom_command: kads-cli/tests/ops.rs::notify_command_arguments_come_before_the_text
- test_several_backends_and_one_failing: kads-cli/tests/supervisor.rs::one_failing_notify_target_does_not_stop_the_other_targets
- test_none_backend_drops: kads-cli/tests/supervisor.rs::an_empty_notify_command_sends_nothing_without_error
- test_command_failure_does_not_raise: kads-cli/tests/supervisor.rs::a_failing_notify_command_is_noted_and_the_cycle_continues
- test_cloud_and_local_caps_independent: kads-dispatch/tests/gates.rs::a_full_model_does_not_block_a_lane_on_another_model
- test_reduced_cap_does_not_cancel_existing_sessions: kads-dispatch/tests/gates.rs::a_model_over_its_slots_refuses_new_starts_and_cancels_nothing
- test_overall_shared_budget_still_applies: kads-job/tests/ledger.rs::the_extra_integration_grant_never_beats_the_total_work_session_cap
- test_terra_qa_keeps_its_claude_lane_open: kads-dispatch/tests/engine.rs::a_lane_with_holds_slot_in_review_takes_no_new_work_while_its_unit_is_in_qa
- test_normal_and_feature_reworks_are_left_queued: kads-dispatch/tests/gates.rs::prefer_policy_leaves_non_terra_reworks_queued
- test_ordinary_integration_selector_is_not_called_during_terra_campaign: kads-dispatch/tests/gates.rs::prefer_policy_filters_integration_units_too
- test_real_scanner_allows_only_proof_hashes_in_repair_records: kads-train/tests/doctor_ci.rs::a_sha256_digest_in_a_json_field_is_not_a_finding
- test_successful_rebuild_does_not_report_failure: kads-train/tests/train.rs::a_promoted_train_after_a_revert_leaves_no_doctor_streak
- test_failed_dry_run_does_not_queue_repair: kads-train/tests/train.rs::a_dry_run_that_errors_never_extends_the_doctor_streak
- test_review_packets_go_first_and_keep_queue_false_drops_the_plan: kads-job/tests/duet_port.rs::review_packets_run_first_and_keep_queue_false_drops_the_queue
- test_bad_json_is_retried_once: kads-job/tests/duet_port.rs::a_bad_plan_reply_is_retried_once_and_the_valid_retry_is_used
- test_lead_quota_stops_before_json_retry: kads-job/tests/duet_port.rs::a_lead_limit_stops_before_the_json_retry
- test_selector_skips_blocked_job_and_does_other_work: kads-dispatch/tests/engine.rs::a_blocked_build_unit_is_skipped_and_the_next_queued_unit_starts
- test_build_block_preserves_job_and_round: kads-job/tests/run_fix.rs::a_worktree_failure_holds_blocked_build_keeps_the_round_and_counts_no_session
- test_controller_setup_failure_does_not_escalate_models: kads-job/tests/run_fix.rs::a_worktree_failure_never_escalates_the_ladder
- test_admission_requires_diagnosis_before_third_implementation: kads-job/tests/run_fix.rs::a_third_implementation_waits_for_a_diagnostic_and_starts_no_session
- test_mechanical_bounce_is_not_the_one_correction: kads-job/tests/ledger.rs::a_mechanical_session_counts_toward_the_cap_but_not_the_checkpoint
- test_feature_spec_recovery_skips_blank_queue_lines: kads-cli/tests/import.rs::blank_lines_in_a_legacy_jsonl_queue_are_skipped
- test_new_ids_cannot_collide_with_integer_or_review_ids: kads-job/tests/pipeline.rs::child_ids_skip_ids_already_taken (skip-taken half only; see below)

GAP (4):
- test_test_fix_job_has_the_worktree_required_by_the_driver: TestFix units carry no worktree or pinned revision (kads-train/src/train.rs:1003 sets id, kind, title). The queueing half is covered by kads-train/tests/train.rs::an_unpinned_new_failure_queues_one_testfix_unit. Whether a test-fix job should name a worktree and pinned revision is a design decision.
- test_exec_interface_reads_pairing_and_resume: the "A new round" note is not implemented (no such text in duet.rs). The resume passthrough is covered by duet_port.rs::a_resume_id_goes_to_the_lead_plan_call. The env-var wrapper is NOT-APPLICABLE (Python mechanics).
- test_canonical_claim_prevents_two_aliases_running: a real KADS gap, not a test gap. Probe (scratch test, removed): with U1 Fixing on lane A and U1-port queued, lane B's evaluate starts `("B", "U1-port")`. The claim does not cross the -port alias. Not built.
- test_atomic_write_keeps_old_content_on_failure: write_atomic (kads-core/src/config/edit.rs:520) has no fault injection. The rename-failure path cannot be forced without root-dependent permissions, and the success path is the only one tested (edit.rs::write_atomic_replaces_contents).

Note on test_new_ids: KADS child ids are `<parent>.<n>` in one id space, so the Python "never look like ints or review- ids" assertions have no counterpart. Only the skip-taken behaviour is ported.

## Per-section deltas (table rows; summary lines not edited)
| Section | PORT | COVERED | GAP |
|---|---|---|---|
| qwen/test_cleanup_regressions.py | -2 | +2 | 0 |
| qwen/test_merge_train_runtime.py | -1 | 0 | +1 |
| qwen/test_notify.py | -4 | +4 | 0 |
| qwen/test_parallel_workers.py | -2 | +2 | 0 |
| qwen/test_priority_recovery.py | -1 | +1 | 0 |
| qwen/test_terra_priority.py | -3 | +3 | 0 |
| qwen/test_train_backup.py | -1 | +1 | 0 |
| qwen/test_train_failure_handoff.py | -2 | +2 | 0 |
| duet/test_duet.py | -4 | +3 | +1 |
| qwen/test_workflow.py | -7 | +6 | +1 |
| patrol/test_triage_new.py | -2 | +1 | +1 |
| **Total** | **-29** | **+25** | **+4** |

The Summary table and the count lines in `TEST-PORT.md` were not edited. They are now stale by these
deltas and need the lead to reconcile them. The Changes/Priority sections were not edited either.

## New tests (27, all in existing files except duet_port.rs)
- kads-quota/tests/quota.rs: an_infra_block_holds_an_urgent_lane_too
- kads-job/tests/run_fix.rs: a_transient_outage_keeps_round_resume_and_the_dirty_tree; a_worktree_failure_holds_blocked_build_keeps_the_round_and_counts_no_session; a_worktree_failure_never_escalates_the_ladder; a_third_implementation_waits_for_a_diagnostic_and_starts_no_session
- kads-job/tests/duet_port.rs (new file, as asked; the other lane's three duet tests are not here): review_packets_run_first_and_keep_queue_false_drops_the_queue; a_bad_plan_reply_is_retried_once_and_the_valid_retry_is_used; a_lead_limit_stops_before_the_json_retry; a_resume_id_goes_to_the_lead_plan_call
- kads-job/tests/ledger.rs: the_extra_integration_grant_never_beats_the_total_work_session_cap; a_mechanical_session_counts_toward_the_cap_but_not_the_checkpoint
- kads-job/tests/pipeline.rs: child_ids_skip_ids_already_taken
- kads-dispatch/tests/gates.rs: a_full_model_does_not_block_a_lane_on_another_model; a_model_over_its_slots_refuses_new_starts_and_cancels_nothing; prefer_policy_leaves_non_terra_reworks_queued; prefer_policy_filters_integration_units_too
- kads-dispatch/tests/engine.rs: a_blocked_build_unit_is_skipped_and_the_next_queued_unit_starts; a_lane_with_holds_slot_in_review_takes_no_new_work_while_its_unit_is_in_qa
- kads-cli/tests/supervisor.rs: one_failing_notify_target_does_not_stop_the_other_targets; an_empty_notify_command_sends_nothing_without_error; a_failing_notify_command_is_noted_and_the_cycle_continues
- kads-cli/tests/ops.rs: notify_command_arguments_come_before_the_text
- kads-cli/tests/import.rs: blank_lines_in_a_legacy_jsonl_queue_are_skipped
- kads-train/tests/train.rs: a_promoted_train_after_a_revert_leaves_no_doctor_streak; a_dry_run_that_errors_never_extends_the_doctor_streak; an_unpinned_new_failure_queues_one_testfix_unit
- kads-train/tests/doctor_ci.rs: a_sha256_digest_in_a_json_field_is_not_a_finding

No existing test was changed, weakened or deleted.

## Stale artifact in the pre-seeded target (read this)
The first full run failed 8 kads-cli lib tests (doctor::*, runners::*) with "instance rejected:
unknown field submit_rules". The cause was a stale test binary. `target/debug/deps/kads_cli-c8d13401e2656235`
embeds `CARGO_MANIFEST_DIR` from ROOT (`.../zene-queue/crates/kads-cli`), so the tests read ROOT's
`instances/zene/repo.toml`, which has `[[negctl.submit_rules]]`. WORK's copy does not. Cargo did not
rebuild it because `env!("CARGO_MANIFEST_DIR")` is not a tracked input. Fix in this lane only: `find crates -name '*.rs' -exec touch {} +`, then rebuild.
Files using `env!("CARGO_MANIFEST_DIR")` (24 in the copy; full list: `grep -rl 'env!("CARGO_MANIFEST_DIR")' crates`) include kads-cli/src/runners.rs, kads-cli/src/doctor.rs, kads-job/tests/duet.rs and kads-train/tests/autopilot.rs. The lead should not trust a pre-seeded target for these.

## Commands and exit codes (all run from WORK)
- `cargo test --workspace --no-run` (first build, before the stale fix): EXIT=0 (target/w-build0.out).
- Targeted runs, each EXIT=0: quota (target/w-t1.out), run_fix (w-t2, w-t10), train (w-t3), doctor_ci (w-t4), supervisor (w-t5), ops notify_ (w-t6), gates (w-t7), engine (w-t8), ledger (w-t9), duet_port (w-t11), pipeline child_ids (w-t12), import blank_lines (w-t13).
- `cargo test --workspace` (after the touch): EXIT=101 at the first failing binary, the known lane-only failure: kads-mcp `socket_round_trip_handshake_then_messages`, `path must be shorter than SUN_LEN`. Not fixed, per LANE-RULES.
- `cargo test --workspace --no-fail-fast` (final): EXIT=101. Totals over 116 result lines: passed 1325, failed 1 (that same known kads-mcp test). Log: target/w-test-full.out.
- `cargo test -p kads-cli --test parity`: passes as part of the workspace run (`classic_parity_2026_11_16`, `frozen_parity_files_present`). `diff -rq base/spec/parity work/spec/parity` is empty.
- `cargo clippy --workspace --all-targets -- -D warnings`: EXIT=101 on a pre-existing lint that is not from this lane: `items_after_test_module` at crates/kads-cli/src/runners.rs:250. runners.rs is byte-identical to base (target/w-clippy.out).
- `cargo clippy --workspace --all-targets -- -D warnings -A clippy::items_after_test_module`: EXIT=0 (target/w-clippy2.out). This checks the new test code with that one lint allowed. The lead should decide whether to fix runners.rs (product code, outside this packet).
- Shadow config check: `S=target/tmp/shadow-<epoch>; cp -r instances/zene $S; ./target/debug/kads --home $S config check` printed `config ok (340e77bb202f)`, EXIT=0.

Count arithmetic: base has 1299 tests (1298 passing plus the known lane failure). This lane adds 27 tests, so the total is 1326 (1325 passing plus the same known failure). The brief's "1299 passing" appears to count the known failure as passing.

## Not verified
- Tests were not run in ROOT (only in the lane copy), per the rules.
- The duet, dispatch and run_fix tests use scripted FakeAdapters and throwaway git repositories. No real model calls, no network.
