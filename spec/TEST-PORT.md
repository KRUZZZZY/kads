# TEST-PORT: Python test map (bunny-fix runtime) against KADS (zene-queue)

Date: 2026-11-17. Status: mapping, updated 2026-11-17 for the owner areas and for phase Z (see Changes 2026-11-17 and Changes 2026-11-17 (phase Z)). The counts and the index bullets were recomputed from the table rows at phase Z close. The Python tests were not run.

## Method

- Read-only. The Python test files were read in full and treated as specifications. No Python was run, no test suite was run, nothing was written under `/home/kruzzzzy/.local/share/zene-bunny-fix/`, and no `sb-config.yaml`, token or credential file, or `CLAUDE-USAGE-CACHE.*` file was opened.
- Rust side: the `#[test]` inventory was built from `crates/*/src` and `crates/*/tests` (955 test functions, scratch copy at `target/worker-logs/rust-test-inventory.txt`). A test was called COVERED only after its body was read. Name matches alone were not accepted.
- Implementation claims cite `file:line` where the worker opened the source. Claims marked "reported" come from a worker and were not re-checked here.
- Nothing was built or executed. No commits. `crates/` and `instances/` were not modified.

## Scope

Included: 55 live test files.
- 38 `qwen/test_*.py`
- `duet/test_duet.py`
- 7 `patrol/test_*.py`
- `status/test_train_status.py`
- 2 `terra-pilot/buttons/test_*.py`
- `bunny/test_build_limits.py`
- 5 `duet/eval/tasks/*/` fixtures (`test_intervals.py`, `test_units.py`, and 3 `test_hidden.py`)

Excluded:
- Backup and snapshot copies: `*-backup-*`, `*.bak*`, `*.before-*`, `cleanup-*/`, `crouton-switch-*/`, `audits/`, `duet/backups/`, `qwen/review-evidence-backups/`, `queue-repair-backup-*`, `account-failover-backup-*`.
- Per-run copies: `qwen/runs/**` (including `qwen/runs/*/logs/test_*.py`) and `qwen/gate-baselines/`.
- The product-tree copy under `dsh/home/base-tree/`. It holds 10 product test files (`plugins/NeuralAmp/tests` x3, `tools/mcp-zene-control/tests` x6, `tools/mmpz-git/tests` x1). These are Zene product tests, not runtime tests. Say if you want them mapped too.
- `clef-venv/` (third-party site-packages).

## Classes

- COVERED: a Rust test (`file::fn`) whose body asserts the same behaviour.
- PORT: KADS implements the behaviour (implementation cited) but no Rust test asserts it. A Rust test name is proposed.
- NOT-APPLICABLE: Python-only mechanics with no KADS equivalent by design (flock files, systemd unit text, Python import side effects, PID and STOP files, the haiku-exec wrapper internals, and so on). The reason cites DECISIONS or DESIGN.
- DROPPED: deliberately not carried over. The decision is cited (DECISIONS D-id, TRACEABILITY F-id marked DROP, or owner policy).
- GAP: KADS does not implement the behaviour. The worker searched for the concept and found nothing.

## Summary

| Group (worker fragment) | Files | Tests | COVERED | PORT | NOT-APPLICABLE | DROPPED | GAP |
|---|---|---|---|---|---|---|---|
| A: qwen, first 16 (account failover .. opencode free) | 16 | 110 | 75 | 0 | 20 | 2 | 13 |
| B: qwen, packet lifecycle .. terra priority | 13 | 112 | 63 | 0 | 16 | 3 | 30 |
| C: qwen train group + usage cache, and duet | 9 | 79 | 57 | 0 | 9 | 5 | 8 |
| D: workflow, status, terra buttons, build limits, duet eval fixtures | 10 | 89 | 23 | 0 | 31 | 3 | 32 |
| E: patrol | 7 | 64 | 2 | 0 | 9 | 3 | 50 |
| **Total** | **55** | **454** | **220** | **0** | **85** | **16** | **133** |

Note on counts: `test_freshen.py` and `test_review_sweep.py` have no `def test_` functions. The worker counted their check blocks as tests. The `test_review_sweep.py` count of 4 includes the `negctl helpers` and `TEST_TRIVIAL` check blocks.

## Changes 2026-11-17 (owner-area worker)

Engine fixes, each with a regression test that fails when the fix is removed (checked by mutation):
1. Failover pin at claim: `pin_failover_account` in kads-job/src/run.rs, called from `run_fix` after the claim. A start on a failover edge's target writes `unit.failover_account`. Test: kads-job/tests/run_fix.rs::a_start_through_a_failover_edge_pins_the_unit_to_the_target.
2. Focused test command: examples/zene/repo.toml `test_focused` gains `--no-tests=error`. Test: kads-core/tests/examples.rs::zene_example_focused_run_fails_when_no_test_matches. The parity gate (cargo test -p kads-cli --test parity) passes; commands are not in its plan or why output.
3. Legacy slot-group drain: `gate_slot_group` in kads-dispatch/src/engine.rs. Test: py_test_review_retains_group_and_legacy_multiple_holders_drain.
4. Probe refusal: `parse_windows` in kads-quota/src/probe.rs refuses used_pct outside 0..=100 and an empty windows list. Test: py_test_bad_usage_observation_is_refused.
5. Integration freshen skip: `attempt()` in kads-job/src/run.rs does not merge the fix base into a UnitKind::Integration unit. Test: py_freshen_integration_items_skipped.

New Rust tests: 17 (run_fix 4, engine 6, gates 2, quota 4, examples 1). No existing test was changed or weakened.

GAP rows left in the owner areas, as of phase Z close (this list replaces the pre-phase-Z list; each open row needs an owner decision or is over the 80-line budget):
- Account failover: 1 GAP, the resume reset, `previous_resume`, the dirty-resume record and the failover history on an account change (test_pinned_personal_rework...). Needs the resume design. The pin at claim is covered (see the owner-area list above).
- Lane groups: none left.
- Review diversity: 1 GAP, the same/cross-family audit (test_audit_counts...). Over budget; the owner decides whether it is a `kads stats` section.
- Stuck detector: none left (phase Z, D-68).
- Submit check: none as rows. F-134 stays PARTIAL for the touched-file, registration, docs and undo checks, which are not Rust checks.
- Queue categories (5), packet lifecycle (8), prompt context (4): unchanged, owner decisions as listed in the checklist.
- Luna pace: none left as rows. The instance has the `codex-weekly` json-file probe (phase Z, W4), but its state file has not been observed, so the pace is unverified on real data (F-103 PARTIAL).
- Conflict forecast: none left (D-67). The instance sets no `[train.freshness]`, so the gate is off.
- Scope guard: none left (D-68; F-141 DONE).
- Freshen: none left. The owner question on a train-merged branch is answered by D-70 (`[train] freshen_skip_merged`, default false; the instance sets it true).

## Changes 2026-11-17 (phase Z)

Counts recomputed from the per-file tables at phase Z close (lane z9-docs). The table rows are the source; the summary, the checklist counts and the index bullets above were brought into line with them.

- Totals: GAP 241 -> 133; COVERED 85 -> 220; PORT 32 -> 0; NOT-APPLICABLE 80 -> 85; DROPPED 16 (unchanged); 454 rows (unchanged).
- Starting point: the table as it stood before the phase-Z packets (a copy taken at 01:28 on 2026-11-17), which matches the summary lines in force before this paragraph (241 / 85 / 32 / 80 / 16). The figures GAP 246 and COVERED 80 quoted for this phase come from the Z8 inventory (01:20), which counted 246 GAP rows; the table had 241 at that time. This paragraph uses the table counts.
- Moves by packet, from the copies taken at each packet's start and end (each figure is the change across one packet). GAP -> COVERED unless stated:
  - Z8a, Terra sweep gate (D-57): test_terra_priority.py 22.
  - Z8b, Sol repair queue, verify and apply (D-58): test_merge_train_repairs_due.py 4 GAP -> COVERED and 1 PORT -> COVERED; test_train_sol_repairs.py 17.
  - Z8c, bar judging, contained commands, versions, backup (D-59): test_merge_train_runtime.py 4 (PORT -> COVERED 1), test_train_versions.py 6, test_train_backup.py 2, test_autopilot.py 1.
  - Z8b2, failure hand-off and postponed watch (D-63): test_train_failure_handoff.py 2, test_train_sol_prompt.py 1, test_train_watch_postponed.py 4.
  - Z8e, autobuild (D-66): test_workflow.py 1 and test_build_limits.py 3 GAP -> COVERED; test_build_limits.py 5 GAP -> NOT-APPLICABLE (the real-build tests need the external jobserver, F-041).
  - Z8a2 (D-60), Z8b3 (D-64), Z8d (D-62), W1a (D-55), W1b (D-61), W1c (D-65), W2 (D-53), W4 (D-56): no row changed (their packets add tests or code, and the rows they touch were already in the state recorded above).
  - G1, conflict forecast, merge freshness and freshen (D-67, D-70): test_conflict_forecast.py 7, test_merge_train_freshness.py 2 (PORT -> COVERED 1), test_freshen.py 1.
  - G2, stuck detector and scope guard (D-68): test_stuck_detector.py 11, test_scope_guard.py 7.
  - G3, submit rules, OpenCode free-route helpers, duet digest (D-69): test_opencode_free.py 5, test_submit_check.py 4, test_duet.py 2.
  - G4, Python-test ports, no decision of its own: PORT -> COVERED 25 and PORT -> GAP 4 (rows in test_priority_recovery.py, test_merge_train_runtime.py, test_parallel_workers.py, test_workflow.py and others; see the G4 lane notes).
  - F2, claim identity (D-71): test_workflow.py 1.
  - Not moved by phase Z: the Luna pace rows (D-54, W3) were already COVERED in the table at 01:28 (see the owner-area section above). F1 (D-70) changed a row caveat only.
- Remaining GAP by priority area (the z8 inventory's Part B grouping, applied to the 133 current GAP rows): Terra gate 10; Sol repair flow 4; train, merge-train, bar, gates, ports 31; hosted CI 0; autopilot, autobuild, jobserver, notify 4; everything else 34; triage helpers (patrol) 50. Total 133. Every GAP row was mapped by its file::test name in the inventory; 3 rows were mapped by file alone (merge_train_runtime, duet, patrol triage_new), because the inventory names them differently.

## Priority checklist (owner list)

Each item lists the Python files under it, with the current class counts (COV / PORT / NA / DROP / GAP), recomputed at phase Z close. The per-test rows are in the sections below. Items marked "phase Z" were moved by the packets named in the Changes paragraph above.

- [ ] **Merge train**
  - Files: `merge_train_freshness.py` (3: 3/0/0/0/0), `merge_train_runtime.py` (8: 7/0/0/0/1), `priority_recovery.py` (12: 2/0/4/0/6; worker labels it merge-train).
  - Total 23: COV 12, PORT 0, NA 4, DROP 0, GAP 7.
  - Phase Z: the freshness gate (D-67, G1); bar judging, rejection of truncated and zero-test bars, the contained command group kill and the RSS budget (D-59, Z8c; `kads-job/tests/contained.rs`).
  - GAP (7): TestFix units carry no worktree or pinned revision (`merge_train_runtime`); priority recovery's grant, acceptance and proof rules, idempotent recovery and the integration brief (6). F-182 and F-184 are DEFERRED.

- [ ] **Train watch / handoff / repairs / versions / backup**
  - Files: `autopilot.py` (7: 5/0/2/0/0), `merge_train_repairs_due.py` (6: 6/0/0/0/0), `train_backup.py` (7: 4/0/1/1/1), `train_failure_handoff.py` (6: 4/0/1/0/1), `train_sol_prompt.py` (1: 1/0/0/0/0), `train_sol_repairs.py` (21: 18/0/1/0/2), `train_versions.py` (6: 6/0/0/0/0), `train_watch_handoff.py` (4: 0/0/4/0/0), `train_watch_postponed.py` (8: 7/0/0/0/1).
  - Total 66: COV 51, PORT 0, NA 9, DROP 1, GAP 5.
  - Phase Z: the repair queue, verify, apply, promotion and the repairs-due rule (D-58, Z8b); the failure hand-off and the postponed streak (D-63, Z8b2); the version ledger and the backup evidence (D-59, Z8c); OOM halving once per kill (D-59(d)).
  - GAP (5): Sol's handle session and its same-session correction loop (2; only the queue, verify and apply steps are ported); the failure hand-off rebuild after exhaustion (1); the backup snapshot's pinned repair patch and CI status, which KADS does not store (1); a postponed job answered without a train checkout (1).

- [ ] **Account failover**
  - Files: `account_failover.py` (15: 11/0/2/1/1), `usage_cache.py` (7: 3/0/0/4/0; worker labels it account-failover).
  - Total 22: COV 14, PORT 0, NA 2, DROP 5, GAP 1.
  - Done 2026-11-17 (owner-area): when both accounts are limited the lane account is kept and nothing is pinned; a rejected seven-day sample holds the limit until its real reset; an undated rate event is dated by file mtime; bad usage observations are refused; a start through a failover edge pins `unit.failover_account` at claim (`kads-job/src/run.rs` `pin_failover_account`; test `kads-job/tests/run_fix.rs::a_start_through_a_failover_edge_pins_the_unit_to_the_target`).
  - GAP (1): the resume is not dropped on account change, and there is no previous_resume, dirty-resume record or failover history.
  - DROP (5): OAuth 429 fallback and usage-cache token reads (DECISIONS D-04: no token reads).

- [ ] **Lane groups**
  - File: `lane_groups.py` (7: 7/0/0/0/0). Done 2026-11-17 (owner-area): the four PORT rows, in `kads-dispatch/tests/engine.rs` (py_test_* names). Drain tie-break fixed in `gate_slot_group`.

- [ ] **Review diversity**
  - File: `review_diversity.py` (9: 5/0/3/0/1).
  - Done 2026-11-17 (owner-area): a family-less fixer is never excluded (`kads-dispatch/tests/gates.rs` py_test_unknown_is_never_the_same_family). The Python default (diversity off) is reversed by D-107: same-family review never runs (`same_family_review_is_excluded_with_diversity_off`).
  - GAP (1): the diversity audit report (same vs cross family accept and rework counts) is not in KADS. Owner decision: whether it belongs in `kads stats`.

- [ ] **Stuck detector**
  - File: `stuck_detector.py` (11: 11/0/0/0/0).
  - Phase Z (G2, D-68): the log-content loop detector (`kads-adapters/src/loop_guard.rs`, `[reliability.loop_guard]`). The instance enables it with `action = "log"`. F-146 is DONE. Action on a stop is an open point in the G2 notes.

- [ ] **Terra priority**
  - File: `terra_priority.py` (37: 29/0/5/0/3). The terra button tests (`terra-pilot/buttons`, 7 GAP) are in the other-areas list below.
  - Phase Z (Z8a, Z8a2; D-57, D-60): the sweep gate in `[sweep_gate]`, the waiting rule that reads SUMMARY files, activation after train 26, exclusive dispatch, and postponement at promotion. 22 rows moved.
  - GAP (3): the blocked-or-exhausted bug blocks the train (only the gate half is covered); only Terra companions in the priority jobs; batch companions claimed before another dispatch.
  - Not a test gap, but a cutover fact: nothing is Terra until an importer sets `data.terra` (none exists in KADS). On the instance, the buttons sweep has no SUMMARY.md for train 35, so the gate holds every lane (shadow `kads why`; CUTOVER amendment Z).

- [ ] **Submit check**
  - File: `submit_check.py` (4: 4/0/0/0/0).
  - Phase Z (G3, D-69): the realtime, POSIX-absolute and GUI-drive checks are config rows (`[[negctl.submit_rules]]`, `kads-job/src/checks.rs` `rule_hits`), with tests in `kads-job/tests/checks.rs` (test_realtime_flags_only_audio_context, test_posix_absolute, test_gui_drive). The rules are text heuristics on the added lines. F-134 stays PARTIAL.

- [ ] **Queue categories**
  - File: `queue_categories.py` (5: 0/0/0/0/5).
  - GAP: no category or owner-difficulty concept. Schema change; owner decision.

- [ ] **Packet lifecycle**
  - File: `packet_lifecycle.py` (8: 0/0/0/0/8).
  - GAP: no immutable packet store; CUTOVER P-3 needs the owner's written acceptance.

- [ ] **Prompt context**
  - File: `prompt_context.py` (4: 0/0/0/0/4).
  - GAP: no owner-context stamp in the prompts. Owner decision whether to add it to shipped prompts.

- [ ] **Luna pace / urgent**
  - Files: `luna_pace.py` (5: 5/0/0/0/0), `luna_urgent.py` (5: 5/0/0/0/0).
  - Total 10: COV 10, PORT 0, GAP 0.
  - Done 2026-11-17 (owner-area): an urgent-only lane ignores non-urgent units (`kads-dispatch/tests/engine.rs::py_test_ignores_ordinary_bugs_and_features`); Luna pacing as D-54 (`kads-quota/tests/pace.rs`, 5 tests). The instance has the `codex-weekly` json-file probe (W4), whose state file has not been observed (F-103 PARTIAL).

- [ ] **Config journal**
  - File: `config_journal.py` (6: 2/0/4/0/0). Mostly NOT-APPLICABLE; KADS keeps config history through `config_snapshots` and `config_change` events (D-35).

- [ ] **Conflict forecast**
  - File: `conflict_forecast.py` (7: 7/0/0/0/0).
  - Phase Z (G1, D-67): the forecast and the freshness gate in `[train.freshness]` (`kads-train/tests/conflict_forecast.rs`). Off unless the table sets `enabled`; the instance sets none. The GENERATED file list is the Python list, hard-coded.

- [ ] **Scope guard**
  - File: `scope_guard.py` (7: 7/0/0/0/0).
  - Phase Z (G2, D-68): `[scope_guard]` (`kads-job/tests/scope_guard.rs`). F-141 is DONE. The instance enables it with `fail = false`, as the Python knob. The neighbourhood rule uses the `[negctl]` product globs, not the Python prefixes.

- [ ] **Freshen**
  - File: `freshen.py` (4 checks: 4/0/0/0/0).
  - Done: clean merge, a conflict aborted and noted for the session (`kads-job/tests/run_fix.rs` py_freshen_clean_merge_ok, py_freshen_conflict_left_for_session_ok); the integration items skipped (py_freshen_integration_items_skipped, fixed 2026-11-17); the previously merged branch skipped (py_freshen_previously_merged_skipped), which is D-70's `[train] freshen_skip_merged`, default false, set true on the instance.

Other areas (not on the owner list), recomputed at phase Z close:
- Patrol triage helper (`patrol/`, 64 tests: COV 2, PORT 0, NA 9, DROP 3, GAP 50). The largest GAP block. TRACEABILITY F-051..F-080 mark the Clef/patrol triage as DEFERRED, and DESIGN section 7 keeps it as an external Python helper. Whether to port it is an owner decision. The Clef provider is unverified (see CUTOVER amendment Z).
- Workflow (`qwen/test_workflow.py`, 46: COV 20, PORT 0, NA 2, DROP 1, GAP 23). The GAP rows contain the integration queue and cohort wait (F-182..F-185), proof reuse (F-140), manifest housekeeping (F-144/F-203), batching (F-088/F-129), the workflow report (F-222/F-186), the build-slot jobserver (F-041) and GUI sweep dedupe and triage (CUTOVER R-7).
- Duet (`duet/test_duet.py`, 19: COV 14, PORT 0, NA 2, GAP 3). Phase Z moved four PORT rows to COVERED (G4, `kads-job/tests/duet_port.rs`) and two GAP rows (G3, D-69). GAP: Haiku tier pricing (needs per-request pricing fields), quiet-run output size, and the exec interface reading the pairing and resume.
- Followup sweep (7 GAP; CUTOVER R-7 says "no sweep gate"), OpenCode free (5 COV, 1 NA, 1 GAP: the non-zero-cost pause is per model, not for every OpenCode model), notify (4 COV, 2 NA, 3 GAP; only the command backend exists), model switch (1 COV, 8 NA, 1 DROP; DROP is F-228 live LANES.json check), parallel workers (4 COV, 1 DROP), cleanup regressions (3 COV, 1 NA), review sweep (1 COV, 3 GAP), rune profiles (2 NA), sol efficiency (2 NA, 2 DROP), status view (4 NA, 2 DROP, 2 GAP), terra buttons (`terra-pilot/buttons`, 7 GAP: dedupe 2, recurrence 5), build limits (3 COV, 5 NA; the five real-build tests need the external jobserver, F-041), duet eval fixtures (20 NA; benchmark fixtures, not runtime behaviour).
- The PORT class is empty at phase Z close: the 32 PORT rows at phase start are COVERED (25 from G4, and 1 each from Z8b, Z8c and G1) or GAP (4, from G4). The class stays in the legend.

## Verification notes

Verified by the coordinator (grep or file read, this session):
1. `examples/zene/repo.toml:33`: `test_focused = "ctest -R '{tests}' --timeout 600"`, with no `--no-tests=error`. Reported by the C worker as a real risk: a focused run that matches no tests could return rc 0, and the train's reversal confirmation would accept it. The line is verified. CTest's exit code on a no-match was not executed here.
2. `crates/kads-cli/src/supervisor.rs:892` calls `run_autopilot(store, set, now, &|| sha.clone(), false)`. The last argument is `last_train_oom`, so OOM bar-job halving never runs from this caller. The worker also reports `ops_cmds.rs:476` passes `false`. That call was not checked here.
3. `failover_account` is never assigned from a non-test source (`grep 'failover_account *='` found nothing in `crates/`). Verified.

Reported by workers, not re-verified:
- `kads-quota`: `should_poll` has no caller in `kads-cli` (worker B).
- `records.rs:130`: `issue_id` strips only one `-port` suffix, so a doubled `-port-port` would not map to the base issue (worker D).
- `test_review_sweep.py` is 4 check blocks, and `test_freshen.py` is 4 check blocks, not `def test_` functions (workers B and A).
- The COVERED rows were read against the Rust test bodies by the workers. The coordinator did not re-read them.

Text fixes applied to the fragments: pipe characters inside backtick code spans were escaped as `\|` so the Markdown table renders. No content was changed.

## Per-file sections

The sections below are the five worker fragments, in group order A to E. File paths are relative to `/home/kruzzzzy/.local/share/zene-bunny-fix/`. Each file section has a priority-area line, a count, and a table of `| Python test | Behaviour | Class | Rust test / reason |`. Each fragment ends with a PORT and GAP index.

## qwen/test_account_failover.py
Priority area: account-failover
Tests: 15 (defs)
Claude account selection, usage observation and the retry-selector rules. Covers: a pinned personal rework moving to the work account, brake and identity on work, staleness of old rate events, probe bounding and refusal of bad samples, and the rule that a pending retry belongs to its lane. KADS has the account choice (D-02) and the quota admission and limit logic. It does not carry the per-job failover history or the resume reset.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_pinned_personal_rework_moves_to_work_without_resetting_identity_or_budget | Personal-pinned rework fails over to work: item and round kept, resume dropped (old one saved as previous_resume), failover history recorded, resume marked dirty | GAP | Part fixed 2026-11-17: a start through the personal->work edge sets `unit.failover_account` when the unit is claimed (kads-job/src/run.rs `pin_failover_account`), tested by kads-job/tests/run_fix.rs::a_start_through_a_failover_edge_pins_the_unit_to_the_target. The account choice was already covered (kads-quota/tests/quota.rs::choose_account_follows_d02, kads-dispatch/tests/gates.rs::failover_starts_on_work_and_explains_why). Still GAP: the resume is not dropped on account change (kads-job/src/run.rs filters the resume by model only), no previous_resume, no dirty-resume record, no failover history list. grep: previous_resume, reserve_resume_dirty, account_failovers |
| test_unavailable_work_does_not_mutate_or_rotate_a_job | No admitted account: selection returns nothing and the job is unchanged | COVERED | kads-quota/tests/quota.rs::py_test_unavailable_work_does_not_mutate_or_rotate_a_job (both accounts limited: the lane account is kept, no failover, no pin). KADS returns the lane account with its Limit verdict, and the gates refuse the lane |
| test_healthy_personal_and_pinned_work_remain_on_their_accounts | Healthy lane account is kept; no failover record added | COVERED | kads-quota/tests/quota.rs::choose_account_follows_d02 (healthy, stale pin, via_failover false); kads-dispatch/tests/gates.rs::stale_pin_incident |
| test_work_brake_and_independent_identity_are_enforced | Work brake at 40% blocks, a newer low sample frees it; an identity clash makes work unavailable | COVERED | kads-quota/tests/quota.rs::brake_applies_to_non_urgent_only; kads-quota/tests/quota.rs::newer_sample_clears_limit_older_does_not; kads-adapters/tests/runner.rs::account_checks_refuse_before_spawn (identity); kads-cli/tests/reliability.rs::an_identity_block_is_checked_every_fifteen_minutes_and_clears_when_the_account_verifies |
| test_actual_weekly_reset_is_retained_instead_of_thirty_minute_polling | A rejected seven_day event sets a limit until its real reset time (more than a day out) | COVERED | kads-quota/tests/quota.rs::py_test_actual_weekly_reset_is_retained_instead_of_thirty_minute_polling (session-log probe, then apply_sample, then admit) |
| test_old_session_events_do_not_become_fresh_usage | An old observation keeps its own timestamp and is stale, so the account is not available | COVERED | kads-quota/tests/quota.rs::missing_sample_is_stale_unless_assume_ok (960 s old sample is Stale); kads-quota/tests/quota.rs::parse_probe_json_both_shapes (legacy observed_at is checked_at, not now) |
| test_bad_usage_observation_is_refused | Percent out of range, empty windows, or a boolean percent raise ValueError | COVERED | kads-quota/tests/quota.rs::py_test_bad_usage_observation_is_refused. Fixed 2026-11-17: kads-quota/src/probe.rs `parse_windows` refuses used_pct outside 0..=100 and an empty windows list (a boolean already failed) |
| test_monitor_failure_can_refresh_through_standard_cli_without_weakening_guard | When the OAuth usage read gets HTTP 429, fall back to a standard-CLI probe | DROPPED | DECISIONS D-04 (no built-in OAuth/HTTP probe, it would read an access token); CUTOVER.md D-11 (the Python monitor stays until a verified `command` probe replaces it) |
| test_probe_is_bounded_account_scoped_and_throttled | The CLI probe runs once with max-turns 1, no tools, account env, and a second call inside the throttle window is refused | NOT-APPLICABLE | KADS never builds the claude probe command; a `command` probe runs a configured program (no shell, 60 s timeout, kads-quota/src/probe.rs:19) per D-04. Throttling is covered by kads-quota/tests/quota.rs::should_poll_cases |
| test_session_log_timestamp_does_not_rejuvenate_an_old_rate_event | A rate event in a log with no usable timestamp is dated from the run record's start, not from now | COVERED | kads-quota/tests/quota.rs::py_test_session_log_timestamp_does_not_rejuvenate_an_old_rate_event. KADS dates it by the file mtime (kads-quota/src/probe.rs), not by the run record start; the mtime rule can still rejuvenate a rewritten log |
| test_current_session_quota_event_retains_real_reset_for_nested_duet | A current rate-limit event inside a nested duet call is kept with its real reset | COVERED | kads-adapters/tests/adapters.rs::claude_rejected_rate_limit_event_is_structured_with_until_and_window; kads-job/tests/run_fix.rs::limit_is_not_an_attempt_and_leaves_the_unit_unchanged (limit block for the account); kads-job/tests/duet.rs::worker_limit_after_a_commit_keeps_the_work (the duet returns the inner Outcome::Limit unchanged, duet.rs Halt::Stop) |
| test_failed_probe_never_fabricates_available_capacity | A failed probe leaves the account unavailable | COVERED | kads-quota/tests/quota.rs::missing_sample_is_stale_unless_assume_ok; kads-quota/tests/quota.rs::file_probe_missing_file_is_error (with on_stale assume_limited; the example personal config uses assume_ok, CUTOVER D-4) |
| test_pending_retry_cannot_be_replaced_by_a_fresh_entry_from_a_peer | A rework held by another lane is not taken by a peer | COVERED | kads-dispatch/tests/engine.rs::unit_held_by_other_lane_is_not_taken_but_orphan_rework_is |
| test_owner_keeps_the_original_retry_history | The owning lane gets its own rework back with its history | COVERED | kads-dispatch/tests/engine.rs::rework_first (class own-rework; history lives on the unit row) |
| test_accepted_job_cannot_be_restarted_from_an_obsolete_retry | A rework file left behind after acceptance is not restarted | NOT-APPLICABLE | The Python keeps rework/*.json and state/*.json that can disagree. KADS has one unit row in SQLite (D-12 style single store); an accepted unit is not in a dispatchable status |

## qwen/test_autopilot.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 7 (defs)
The hourly autopilot: reviving blocked-build units after a new train, leaving units with their own commits, one diagnostic retry after a cooldown, OOM-adaptive bar jobs, the service-down alert and the off switch. KADS has the same rules over the SQLite store (kads-train/src/autopilot.rs). It does no git work and no systemd checks.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_blocked_build_without_own_commits_moves_to_new_train_once_per_cap | Blocked-build unit with no commits is revived once the base moves, up to two times | COVERED | kads-train/tests/autopilot.rs::revives_when_base_moved_and_no_own_commits; kads-train/tests/autopilot.rs::revive_budget_of_two_is_respected. The tree-moves-to-the-new-train step is Python git mechanics (KADS merges the base at the next run, kads-job/src/run.rs:226) |
| test_tree_with_its_own_commits_is_left_alone | A unit whose tree has its own commits is not revived | COVERED | kads-train/tests/autopilot.rs::units_with_own_commits_are_left_alone |
| test_lane_tree_is_never_moved | The main repo tree on a train branch is never reset | NOT-APPLICABLE | KADS autopilot performs no git operations (grep git/checkout in kads-train/src/autopilot.rs finds only the own-commits flag at :252); it changes unit status only |
| test_failed_diagnostic_is_rerun_once_after_cooldown_but_a_verdict_is_kept | Failed diagnostic retried once after 6 h; real verdicts kept | COVERED | kads-train/tests/autopilot.rs::diagnostic_retry_once_after_six_hours_and_keeps_real_verdicts |
| test_train_oom_halves_ctest_jobs_once_per_kill_then_alerts_at_floor | OOM kill halves bar jobs once per distinct kill, alerts at the floor once per kill, the train reads the new value | COVERED | kads-train/tests/autopilot.rs::oom_halves_bar_jobs_to_the_floor_and_alerts. Halving and the floor alert are keyed on the id of the OOM-killed train row (kads-train/src/autopilot.rs OOM_HANDLED_KEY). The train reads the kv `train.bar_jobs` this sets (train.rs BAR_JOBS_KEY). The test was changed: one OOM row per kill, and a repeat run of the same kill halves and alerts nothing. |
| test_service_down_alerts_only_after_two_runs_and_once | A failed service alerts only after two runs, once | NOT-APPLICABLE | Reads systemd unit state; KADS has no systemd units, it supervises its own tasks (TRACEABILITY F-039). Stall alerts at most once a day are covered by kads-train/tests/autopilot.rs::stall_alerts_fire_and_repeat_at_most_once_a_day |
| test_off_switch | AUTOPILOT-OFF makes autopilot do nothing | COVERED | kads-train/tests/autopilot.rs::off_switch_does_nothing (kv autopilot.off replaces the file, F-035) |

## qwen/test_cleanup_regressions.py
Priority area: other:cleanup-regressions
Tests: 4 (defs)
Offline proofs for provider outages and jailed gate logging: gate logs stay inside the worktree, an infrastructure pause blocks even urgent dispatch, an infrastructure archive cancels the ledger attempt without resetting history, and an outage requeues the same round with the dirty tree kept.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_gate_logs_stay_inside_worktree_without_changing_gate_commands | feature_check writes every gate log under the worktree (jailed) and runs the unchanged gate commands | NOT-APPLICABLE | unverified: Python Landlock jail detail of feature_check.py. KADS bwrap profiles take explicit fs.write paths (D-41, D-42) and train gate logs go to the train log dir (kads-train/src/train.rs log_dir) |
| test_account_infrastructure_pause_blocks_even_urgent_dispatch | An INFRA block holds the account even for urgent lanes | COVERED | Covered by `kads-quota/tests/quota.rs::an_infra_block_holds_an_urgent_lane_too`. Was: kads-quota/src/admit.rs:241-263 (urgent lifts only the brake; Infra is checked before it). No test uses BlockKind::Infra. Propose `kads-quota/tests/quota.rs::an_infra_block_holds_an_urgent_lane_too` |
| test_infrastructure_archive_cancels_ledger_attempt_without_resetting_history | An infrastructure failure cancels the attempt and leaves the history; the gate still says run | COVERED | kads-job/tests/ledger.rs::give_back_returns_lost_rounds; kads-job/tests/ledger.rs::infrastructure_is_never_counted; kads-cli/tests/reliability.rs::a_lost_session_is_not_an_attempt_and_the_second_loss_holds_the_unit |
| test_outage_requeues_same_identity_and_round_with_dirty_tree_preserved | After an outage the same round is requeued with resume and account kept and the dirty tree untouched | COVERED | Covered by `kads-job/tests/run_fix.rs::a_transient_outage_keeps_round_resume_and_the_dirty_tree`. Was: kads-job/src/run.rs:140-155 (error path restores the unit to its previous status), run.rs settle_uncounted (limit and transient do not change round or resume; resume set only on a finished session). Dirty tree is left until the next run stashes it (run.rs:249-256). Propose `kads-job/tests/run_fix.rs::a_transient_outage_keeps_round_resume_and_the_dirty_tree` |

## qwen/test_config_journal.py
Priority area: config-journal
Tests: 6 (5 JournalTests + 1 AutopilotHookTests)
The CONFIG-JOURNAL: which knob files are watched, baseline then added/changed/removed entries with diffs, invalid JSON reported, dry run writes nothing, ignore list, and the autopilot hook that journals only when enabled. KADS replaces knob files with a fixed validated TOML set and journals every applied edit with a diff as a config_change event (DESIGN section 5).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_watched_files | Only knob files (not state, backups, big or md files) are watched | NOT-APPLICABLE | Knob-file classification is a Python directory-scan mechanic; KADS watches the fixed config set (kads-core/src/config/watch.rs, D-10) |
| test_baseline_then_changes | First run is a baseline; later adds, changes and removals are journaled with a diff | COVERED | kads-core/src/config/watch.rs::initial_load_and_quiet_poll; kads-core/src/config/watch.rs::valid_edit_is_applied_with_diff_then_invalid_edit_is_rejected_and_fixing_applies (diff text); supervisor writes the config_change event (kads-cli/src/supervisor.rs:439). TRACEABILITY P-09. Added and removed files do not exist in a fixed set |
| test_invalid_json_is_reported | An invalid knob file is reported | COVERED | kads-core/src/config/watch.rs::valid_edit_is_applied_with_diff_then_invalid_edit_is_rejected_and_fixing_applies; kads-cli/tests/supervisor.rs::rejected_edit_keeps_previous_config_and_dispatch_continues |
| test_dry_run_writes_nothing | A dry run of the journal writes no state | NOT-APPLICABLE | There is no journal-writer command to dry-run; `kads config check` is read-only |
| test_ignore_list | Named files can be excluded from the journal | NOT-APPLICABLE | Ignore list belongs to the knob-file scan; no equivalent needed for a fixed config set |
| test_hook_is_off_without_the_knob_and_logs_when_on | The autopilot journals config only when CONFIG-JOURNAL.json enables it | NOT-APPLICABLE | KADS journals always (DESIGN.md:123, TRACEABILITY P-09); there is no enable knob |

## qwen/test_conflict_forecast.py
Priority area: conflict-forecast
Tests: 7 (defs)
The freshness gate in conflict_forecast.py: per branch behind count, files overlapping base movement, files shared between waiting branches, generated registries ignored, ordering exposed branches first, an early-train trigger, and off-without-knob. In the live Python this gate is off (FRESHNESS-GATE.json is absent, area 05). KADS has only the merge-tree conflict forecast (F-147), a different feature. None of the freshness metrics exist in Rust.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_fresh_branch_has_no_overlap | A fresh branch reports behind 0, no overlap, shared 0 | COVERED | kads-train/tests/conflict_forecast.rs::test_fresh_branch_has_no_overlap (kads-train/src/forecast.rs forecast()) |
| test_base_moving_under_a_branch_is_seen_only_for_shared_files | Base moves: only branches touching the moved files show overlap | COVERED | kads-train/tests/conflict_forecast.rs::test_base_moving_under_a_branch_is_seen_only_for_shared_files |
| test_files_shared_between_waiting_branches | Files touched by two waiting branches are counted | COVERED | kads-train/tests/conflict_forecast.rs::test_files_shared_between_waiting_branches |
| test_generated_registries_are_not_counted | Generated registries (all-sources.txt) are ignored in overlap | COVERED | kads-train/tests/conflict_forecast.rs::test_generated_registries_are_not_counted (forecast.rs GENERATED, the Python pattern unchanged) |
| test_order_puts_exposed_first_and_is_stable | Exposed branches are merged first, order stable | COVERED | kads-train/tests/conflict_forecast.rs::test_order_puts_exposed_first_and_is_stable (forecast::order returns indices; the train permutes its rows, kads-train/src/train.rs step 5b) |
| test_early_due_needs_enough_stale_and_old_enough | Early train when enough stale branches and old enough | COVERED | kads-train/tests/conflict_forecast.rs::test_early_due_needs_enough_stale_and_old_enough; the wiring is kads-train/tests/train.rs::freshness_early_train_is_due_only_with_the_knob |
| test_knob_absent_means_off | No knob means the gate is off | COVERED | kads-train/tests/conflict_forecast.rs::test_knob_absent_means_off (analogue: the knob is a [train.freshness] table; absent or without enabled is off) |

## qwen/test_followup_sweep.py
Priority area: other:followup-sweep
Tests: 7 (6 queue_status/check checks + 1 run_sweep)
The follow-up sweep controller: queue_status says ready only when the queue is non-empty, nothing is parked or pending in QA or rework, and no legacy skipped item remains; check() waits for integration of an accepted fix; run_sweep runs one pinned pass then stops and triages. KADS has no sweep stage or gate (CUTOVER.md section 5 lists zene-followup-sweep as "Unknown, verify then decide"; R-7 "no sweep gate").

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_empty_queue_is_not_completion | An empty queue is not ready | GAP | Missing: sweep readiness gate. grep: sweep, armed, waiting-for-integration, legacy_unreviewed in crates/*/src (no sweep code; only the reliability "recovery sweep") |
| test_parked_bug_and_qa_block_completion | Parked bug or pending QA/rework blocks readiness | GAP | Same |
| test_skipped_attempt_is_not_a_resolved_bug | A skipped attempt counts as unreviewed legacy, not ready | GAP | Same |
| test_all_accepted_and_no_pending_is_ready | All accepted and nothing pending is ready | GAP | Same |
| test_unfinished_state_outside_current_queue_still_blocks | In-qa state outside the queue still blocks | GAP | Same |
| test_unintegrated_fix_blocks_launch | An accepted fix not yet on the train tip blocks launch (waiting-for-integration) | GAP | Same; closest is the stage graph doctor rule for a policy with no producer (kads-stages, TRACEABILITY row "Train blocked on sweep SUMMARY files") |
| test_run_is_one_pinned_pass_then_stop_and_triage | Sweep runs one pinned pass (--passes 1), STOP kept, triage once, then disarms | GAP | Same; CUTOVER.md:406 "No sweep gate (R-7)" |

## qwen/test_freshen.py
Priority area: freshen
Tests: 4 (check blocks, no def test_)
Style: one script with asserts. freshen() merges the fix base into a reused fix branch before the next round: clean merge applies; a conflict is left for the session with a freshen note and an unchanged HEAD; a branch the train already merged is skipped; integration items are skipped. KADS merges the base in before each fix and agent step.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| clean merge OK | Reused branch gets the base merged in, no freshen note | COVERED | kads-job/tests/run_fix.rs::py_freshen_clean_merge_ok (kads-job/src/run.rs attempt(), git merge --no-edit) |
| conflict left for session OK | On conflict the merge is aborted, HEAD unchanged, tree clean, a note names the file | COVERED | kads-job/tests/run_fix.rs::py_freshen_conflict_left_for_session_ok. The merge is aborted and the session is told in its brief; the note does not name the file and no freshen.txt is written (wording differs by design) |
| previously merged branch skipped | A branch the train already merged is not freshened again | COVERED | kads-job/tests/run_fix.rs::py_freshen_previously_merged_skipped (with `[train.freshness]` enabled) and py_freshen_previously_merged_needs_the_knob (absent: merged as before). Caveat: Python skips always; KADS skips only with the knob, pending the owner decision (the skip rule is the one the live PY freshen() uses) |
| integration items skipped | Integration units are not freshened | COVERED | kads-job/tests/run_fix.rs::py_freshen_integration_items_skipped. Fixed 2026-11-17: attempt() in kads-job/src/run.rs does not merge the fix base into a UnitKind::Integration unit |

## qwen/test_lane_groups.py
Priority area: lane-groups
Tests: 7 (4 lane_groups functions + 3 real-dispatch tests)
Concurrency groups for lanes: peers in a group exclude each other, review holders retain the group (with legacy multiple holders draining), idle pairings alternate, ungrouped lanes are independent, and the real dispatch block starts at most one lane per group, does not starve easy lanes, and keeps group caps under account failover. KADS has slot_group and holds_slot_in_review (D-01), which inverts the default.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_peers_exclude_each_other_but_other_groups_can_run | Same-group peer blocked; other groups free; three slots for three groups | COVERED | kads-dispatch/tests/engine.rs::py_test_peers_exclude_each_other_but_other_groups_can_run (a running hard-haiku refuses hard-deepseek with slot_group; easy and a medium lane start) |
| test_review_retains_group_and_legacy_multiple_holders_drain | A review holder keeps its group; with two legacy holders the first stays available and the second waits | COVERED | kads-dispatch/tests/engine.rs::py_test_review_retains_group_and_legacy_multiple_holders_drain. Fixed 2026-11-17: `gate_slot_group` (kads-dispatch/src/engine.rs) lets the first review holder in lane order continue; running peers still block |
| test_idle_pairings_alternate | After one pairing starts, the other is ordered first | COVERED | kads-dispatch/tests/engine.rs::py_test_idle_pairings_alternate (longest since last dispatch goes first, kads-dispatch/src/engine.rs evaluate) |
| test_ungrouped_lanes_keep_independent_slots | Lanes with no group never exclude each other | COVERED | kads-dispatch/tests/engine.rs::py_test_ungrouped_lanes_do_not_exclude_each_other |
| test_real_dispatch_starts_only_one_of_each_group | Five lanes in three groups, cap 3: one start per group | COVERED | kads-dispatch/tests/engine.rs::py_test_real_dispatch_starts_only_one_of_each_group (checks one start per group, on the Rust lane names) |
| test_real_dispatch_review_holders_do_not_starve_easy | Review holders in other groups do not block easy, medium, hard from starting | COVERED | kads-dispatch/tests/engine.rs::incident_group_slot_not_held_through_review (D-01 default: review does not hold the slot) |
| test_real_dispatch_falls_back_to_work_and_keeps_group_caps | With personal unavailable all starts go to work and record the failover; group caps hold | COVERED | kads-dispatch/tests/gates.rs::failover_starts_on_work_and_explains_why (account work, via_failover, failover_from personal). Group caps together with failover are not tested in one case |

## qwen/test_luna_pace.py
Priority area: luna-pace/urgent
Tests: 5 (defs)
Luna weekly-usage pacing: burn rate after a reset, level steps with a 30-minute guard and decay, reserve and "other fixers available", DeepSeek availability, and the cap that lowers but never raises and ignores a stale pace. Ported 2026-11-17 as the generic account pacing of D-54 (TRACEABILITY F-103, PARTIAL). The five tests are in `kads-quota/tests/pace.rs` with the Python inputs and expected values. `test_deepseek_available` is a re-expression: the Python availability was OpenCode Go rest or OpenDesign quota; KADS takes the accounts named in `[[pace]].others`, unavailable while admitted-blocked or their provider is rested. OpenDesign has no account in KADS, so its branch is not ported.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_burn_rate_measures_after_a_reset | Burn rate is measured over samples after the last weekly reset, none under an hour | COVERED | kads-quota/tests/pace.rs::test_burn_rate_measures_after_a_reset |
| test_steps_up_when_burning_too_fast_and_holds_otherwise | Pace level steps up on a high burn, holds inside the guard, steps down when slow | COVERED | kads-quota/tests/pace.rs::test_steps_up_when_burning_too_fast_and_holds_otherwise |
| test_reserve_and_other_fixers | Near the reserve the level goes to 4; fix factor 0 when DeepSeek has quota | COVERED | kads-quota/tests/pace.rs::test_reserve_and_other_fixers |
| test_deepseek_available | DeepSeek counts as available unless exhausted with a future reset | COVERED | kads-quota/tests/pace.rs::test_deepseek_available (re-expressed as others_available; see the section note) |
| test_cap_lowers_but_never_raises_and_ignores_stale | Cap only lowers; a stale or absent pace file leaves the ceiling; QA-unpaced keeps reviewers | COVERED | kads-quota/tests/pace.rs::test_cap_lowers_but_never_raises_and_ignores_stale |

## qwen/test_luna_urgent.py
Priority area: luna-pace/urgent
Tests: 5 (defs)
The urgent-only Luna fix slot (next_urgent_item): ignores ordinary bugs and features, takes a marked bug or a flagged row, skips attempted and claimed units, takes only its own rework, and leaves a Claude lane's rework alone. KADS expresses this as a lane with urgent_only (D-13).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_ignores_ordinary_bugs_and_features | Non-urgent bugs and features are not taken | COVERED | kads-dispatch/tests/engine.rs::py_test_ignores_ordinary_bugs_and_features |
| test_takes_a_marked_bug_and_a_flagged_row | An urgent unit is taken, even without a tier | COVERED | kads-dispatch/tests/engine.rs::untiered_bug_is_taken_by_an_urgent_only_lane_and_tiered_bugs_still_need_their_tier |
| test_skips_attempted_and_claimed | Attempted and claimed units are skipped | COVERED | kads-dispatch/tests/engine.rs::claim_conflict_when_candidate_taken_this_tick (claimed). Attempted maps to unit status: a unit past queued is not a fix candidate (single unit row) |
| test_rework_first_but_only_its_own | Its own rework comes first; another lane's non-urgent rework is not taken | COVERED | kads-dispatch/tests/engine.rs::rework_first; kads-dispatch/tests/engine.rs::unit_held_by_other_lane_is_not_taken_but_orphan_rework_is |
| test_leaves_a_claude_lanes_rework_alone | A rework held by another lane is left alone | COVERED | kads-dispatch/tests/engine.rs::unit_held_by_other_lane_is_not_taken_but_orphan_rework_is |

## qwen/test_merge_train_freshness.py
Priority area: merge-train
Tests: 3 (defs)
The freshness-gate hooks in merge_train.py: off without the knob, returns a reason and order when enabled, and a failing forecast never stops the train. KADS has no freshness gate. Its dry-run forecast skips a candidate on an error instead of stopping.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_off_without_knob | No knob file: gate returns (None, None) | COVERED | kads-train/tests/merge_train_freshness.rs::test_off_without_knob (forecast::gate with no or a disabled [train.freshness]) |
| test_gate_returns_reason_and_order_when_enabled | Enabled gate returns the "N waiting branches are stale" reason and a freshness order | COVERED | kads-train/tests/merge_train_freshness.rs::test_gate_returns_reason_and_order_when_enabled (real repository; the Python mocks are replaced by a 50-commit base movement and an explicit `now`) |
| test_a_failing_forecast_never_stops_the_train | A forecast error leaves the train going with the original order | COVERED | kads-train/tests/merge_train_freshness.rs::test_a_failing_forecast_never_stops_the_train (an unreadable repo path makes the forecast fail; the gate gives (None, None) and the order stays) |

## qwen/test_merge_train_repairs_due.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 6 (defs)
A verified repair (train_sol) must start a train even with no ordinary candidates, but stale or completed repairs and an empty queue must not, the Terra gate still blocks, and a dry run never enters build checks. KADS has no repair queue and no Terra gate (train.rs header: "no Terra gate"; CUTOVER R-7, D-1). The train is due on candidates only.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_pending_current_base_repair_starts_without_candidates | A pending repair on the current base starts a train with zero candidates | COVERED | D-58 port: kads-train/tests/repairs_due.rs::pending_current_base_repair_starts_without_candidates. Train-level: the real train on a temp repo promotes the repair with zero candidates (train.rs due logic, step 8a apply) |
| test_pending_repair_does_not_wait_for_ordinary_batch_threshold | A pending repair starts a train below the min_candidates threshold | COVERED | D-58 port: kads-train/tests/repairs_due.rs::pending_repair_does_not_wait_for_ordinary_batch_threshold. One candidate, min_candidates 2 |
| test_stale_and_completed_repairs_do_not_trigger_empty_train | Stale, promoted or superseded repairs do not start a train | COVERED | D-58 port: kads-train/tests/repairs_due.rs::stale_and_completed_repairs_do_not_trigger_empty_train. Other base, promoted, superseded: each NotDue |
| test_empty_queue_does_not_trigger_train | No candidates and no repairs: no train | COVERED | D-58 port: kads-train/tests/repairs_due.rs::empty_queue_does_not_trigger_train. Replaces the proposed kads-train/tests/train.rs::a_train_with_no_candidates_is_not_due |
| test_terra_gate_still_blocks_pending_repairs | The Terra gate holds the train even with pending repairs | COVERED | D-58 port: kads-train/tests/repairs_due.rs::terra_gate_still_blocks_pending_repairs. Terra gate half was already in terra_gate.rs; this adds the pending-repair half |
| test_dry_run_never_enters_build_checks | A dry run returns before disk and build checks | COVERED | kads-train/tests/train.rs::dry_run_forecasts_without_touching_git_or_state (Postponed "dry run: would merge...", no train branch, no lock, base unmoved) |

## qwen/test_merge_train_runtime.py
Priority area: merge-train
Tests: 8 (defs)
Merge-train runtime helpers: a test-fix job carries the worktree and pinned revision, parse_bar rejects truncated, zero-test and resource-tripped bars, accepts complete pass and failure summaries, and the sh() wrapper preserves exit codes, kills descendants on timeout and on normal exit, and fails a runaway-memory command.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_test_fix_job_has_the_worktree_required_by_the_driver | A test-fix job names the train worktree and the pinned revision | GAP | GAP: TestFix units carry no worktree or pinned revision (train.rs:1003 sets id, kind and title only). The queueing half is covered by kads-train/tests/train.rs::an_unpinned_new_failure_queues_one_testfix_unit; the worktree and revision fields need a design decision. Was: kads-train/src/train.rs:409 and :745 (ensure_testfix queues a TestFix unit `testfix-<name>`); no test asserts it. The worktree and revision fields are a driver detail (KADS creates the worktree at run, kads-job/src/run.rs:208). Propose `kads-train/tests/train.rs::an_unpinned_new_failure_queues_one_testfix_unit` |
| test_rejects_truncated_and_zero_test_bars | Empty output with rc 124, no summary with rc 0, "out of 0" with rc 0, summary with rc 124, failures with rc 8 and no list are all rejected | COVERED | kads-train/src/train.rs::bar_tests::test_rejects_truncated_and_zero_test_bars. `judge_bar` (train.rs) applies PY parse_bar: no summary, zero tests, timeout or resource exit, summary failed count vs parsed failures, and exit 0 exactly when none parsed. Not copied: PY's rc-in-(0,8) rule (KADS keeps rc 1 with failures, kads-train/tests/train.rs::new_bar_failure_is_pinned_by_reversal). |
| test_accepts_complete_pass_and_failure | A complete pass or a failure summary is parsed into the failing set | COVERED | kads-train/tests/train.rs::new_bar_failure_is_pinned_by_reversal (a `***Failed` line and summary); kads-train/tests/train.rs::happy_path_promotes_and_leaves_main_alone. KADS parses `Test #N: name ***Failed` lines, not the "The following tests FAILED" list |
| test_rejects_resource_trip_even_with_complete_summary | rc 125 with a complete passing summary is rejected | COVERED | kads-train/src/train.rs::bar_tests::test_rejects_resource_trip_even_with_complete_summary (exit 125 is refused whatever the summary says; `judge_bar`). |
| test_preserves_exit_code | The command wrapper returns the child exit code | COVERED | kads-job/tests/checks.rs::sh_reports_rc_and_appends_output (rc 3) |
| test_timeout_kills_descendant_in_separate_process_group | On timeout rc is 124, the log says TIMEOUT, and a descendant in its own process group is killed | COVERED | kads-job/tests/contained.rs::test_timeout_kills_descendant_in_separate_process_group. `sh_contained` (kads-job/src/checks.rs) puts the command in its own session and kills the session by /proc scan: Linux only. Asserts rc 124 and TRAIN COMMAND TIMEOUT. |
| test_normal_exit_kills_leftover_descendant | After a normal exit a leftover background child is killed | COVERED | kads-job/tests/contained.rs::test_normal_exit_kills_leftover_descendant. Leftovers of the session are killed after the shell exits; rc unchanged. |
| test_runaway_memory_is_a_failure | A command over ZENE_TRAIN_PROCESS_RSS_MB is killed as a RESOURCE FAILURE | COVERED | kads-job/tests/contained.rs::test_runaway_memory_is_a_failure (command level: rc 125, TRAIN RESOURCE FAILURE, pid and rss in the result). The budget source (`[train] process_rss_mb`, env ZENE_TRAIN_PROCESS_RSS_MB, kads-train/src/train.rs `rss_limit_mb`) is wired but not asserted by a test. |

## qwen/test_model_switch.py
Priority area: other:model-routing
Tests: 10 (defs)
Model routing and fallback effort. Most tests drive the external haiku-exec wrapper script (overload fallback to Opus medium, usage limits not falling back, partial tool sessions not replayed, disabled fallback). KADS only builds the command and env for that wrapper behind the Adapter trait (DESIGN section 8), so the wrapper's internal fallback is out of scope. The rest read the live LANES.json, a lane-add CLI and train_doctor model choices.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_direct_sonnet_preserves_explicit_model_and_effort | Wrapper passes Sonnet and high effort through to the ledger and session | NOT-APPLICABLE | haiku-exec wrapper internals (DESIGN section 8). Adapter env pass-through is tested by kads-adapters/tests/adapters.rs::claude_command_uses_default_tail_and_haiku_env |
| test_other_primary_models_keep_their_effort | Haiku and Opus keep their effort in the wrapper | NOT-APPLICABLE | Same |
| test_overload_fallback_uses_medium_and_records_actual_model | On an overload the wrapper retries on Opus at medium and records the real model | NOT-APPLICABLE | Wrapper-internal fallback. KADS classifies overload as Transient and rests the model (kads-adapters/tests/adapters.rs::claude_transient_hiccup_is_transient_except_rc_0_and_2, TRACEABILITY F-097) |
| test_explicit_sonnet_fallback_preserves_selected_effort | Explicit Sonnet fallback keeps its effort | NOT-APPLICABLE | Wrapper-internal |
| test_usage_limits_do_not_start_a_fallback | A usage-limit result stops with rc 2 and no fallback call | NOT-APPLICABLE | Wrapper-internal; the adapter side (limit line only on nonzero rc, rc 2 not transient) is kads-adapters/tests/adapters.rs::claude_regex_fallback_reads_haiku_exec_limit_line_only_when_rc_nonzero |
| test_partial_tool_session_is_not_replayed | A session that already used a tool is not replayed on fallback | NOT-APPLICABLE | Wrapper-internal |
| test_disabled_fallback_stays_disabled | An empty HAIKU_FALLBACK disables fallback | NOT-APPLICABLE | Wrapper-internal |
| test_live_lane_config_uses_sonnet_for_features_and_urgent_bugs | Live LANES.json routes sonnet-2 and sonnet-urgent to Sonnet high and sonnet-1 to Opus medium | DROPPED | TRACEABILITY F-228 (live-state tests DROP: environment-coupled, rewritten as hermetic tests) |
| test_lane_creation_preserves_explicit_model_and_effort | `lanes add` with model and effort keeps both | COVERED | kads-core/src/config/edit.rs::add_agent_sets_runner_and_account_and_keeps_comments (model and effort in the runner); kads-core/src/config/edit.rs::remove_and_set_agent_field (effort set, model kept); kads-cli/tests/cli.rs::lane_add_and_remove_round_trip |
| test_train_doctor_launches_opus_medium | The train doctor session launches with Opus at medium effort | NOT-APPLICABLE | Model and effort are config (agents.toml), not hard-coded; the doctor ladder is names from config (kads-train/src/doctor.rs:271, kads-train/tests/doctor_ci.rs::ladder_skips_tried_and_unavailable_rungs) |

## qwen/test_notify.py
Priority area: other:notify
Tests: 9 (defs)
The notify module: backend selection from NOTIFY.json, per-backend request (command, webhook, Telegram, ntfy, file, none), and failures never raising. KADS has the command backend only, with category routes (`[[notify.targets]]`) and quiet hours (TRACEABILITY F-030 PARTIAL: "No webhook, ntfy, file or several-at-once backends; Telegram works through the command").

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_no_knob_keeps_notify_me | With no knob the default is `notify-me <text>` | NOT-APPLICABLE | The default is config: examples/zene/policy.toml:119 sets `command = ["notify-me"]`; NotifyCfg::default has an empty command (kads-core/src/config/policy.rs:330-333). Empty command is tested by kads-cli/tests/ops.rs::notify_check_without_a_command_exits_one |
| test_unreadable_knob_falls_back_to_default | A broken knob file falls back to the default backend | NOT-APPLICABLE | A broken policy.toml edit is rejected and the previous config stays live (kads-core/src/config/watch.rs::valid_edit_is_applied_with_diff_then_invalid_edit_is_rejected_and_fixing_applies) |
| test_custom_command | A configured command runs as [command..., text] | COVERED | Covered by `kads-cli/tests/ops.rs::notify_command_arguments_come_before_the_text`. Was: kads-cli/src/supervisor.rs:1178-1192 (send_notice: program, args, then the text). kads-cli/tests/ops.rs::notify_check_runs_the_command_with_the_text_as_last_argument uses `true`, so it never checks argv. Propose `kads-cli/tests/ops.rs::notify_command_arguments_come_before_the_text` |
| test_webhook_posts_json_with_the_configured_field | Webhook backend posts JSON with the chosen field name | GAP | F-030 PARTIAL. grep: webhook, url_env, reqwest, http in kads-cli/src/supervisor.rs and ops_cmds.rs (no hits) |
| test_telegram_reads_token_and_chat_from_env | Telegram backend reads token and chat id from env and posts to the Bot API | GAP | Not built; Telegram goes through the notify command (F-030 note). KADS adapters never read tokens (D-04 spirit, F-013). grep: telegram, token_env |
| test_missing_env_fails_quietly | A backend whose env var is unset returns False and sends nothing | GAP | No env-driven backends (ntfy and the rest). grep: ntfy, topic_url_env |
| test_several_backends_and_one_failing | Several backends run; one bogus backend does not stop the file backend | COVERED | Covered by `kads-cli/tests/supervisor.rs::one_failing_notify_target_does_not_stop_the_other_targets`. Was: kads-cli/src/supervisor.rs:1135-1146 (route_notice loops over routes; a failed send is noted and the next route still runs). No test. Propose `kads-cli/tests/supervisor.rs::one_failing_notify_target_does_not_stop_the_other_targets` |
| test_none_backend_drops | Backend none sends nothing and reports success | COVERED | Covered by `kads-cli/tests/supervisor.rs::an_empty_notify_command_sends_nothing_without_error`. Was: kads-cli/src/supervisor.rs:1179-1181 (send_notice with an empty command returns Ok and spawns nothing). Propose `kads-cli/tests/supervisor.rs::an_empty_notify_command_sends_nothing_without_error` |
| test_command_failure_does_not_raise | A failing command is reported, not raised | COVERED | Covered by `kads-cli/tests/supervisor.rs::a_failing_notify_command_is_noted_and_the_cycle_continues`. Was: kads-cli/src/supervisor.rs:1143-1146 (Err from send_notice becomes a note event, the cycle goes on). Propose `kads-cli/tests/supervisor.rs::a_failing_notify_command_is_noted_and_the_cycle_continues` |

## qwen/test_opencode_free.py
Priority area: other:opencode-free
Tests: 7 (defs)
The OpenCode free-model harness: eligibility of zero-cost tool-capable models, an isolated profile with every auxiliary model pinned, catalog parsing and skipping bad records, provider errors kept out of the final answer, a nonzero-cost reading pausing all OpenCode models, and rate-limit fallback only when the tree is unchanged. KADS has an opencode adapter that takes configured models (F-102) and a manual retired flag (F-029 PARTIAL). It has no catalog discovery, no profile generation and no free-cost guard. This is the legacy Space Bunny / free-model route; no DECISIONS entry drops it, so the gaps are listed as GAP.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_paid_or_non_coding_models_are_refused | Only active, zero-cost, tool-capable models are eligible | COVERED | kads-adapters/tests/opencode_free.rs::test_paid_or_non_coding_models_are_refused (eligible() in kads-adapters/src/opencode_free.rs) |
| test_every_auxiliary_model_is_the_selected_free_model | The generated OpenCode profile pins model, small_model and every agent to the one model, whitelists the provider, denies task, sets the MCP cwd | COVERED | kads-adapters/tests/opencode_free.rs::test_every_auxiliary_model_is_the_selected_free_model (profile() in kads-adapters/src/opencode_free.rs) |
| test_catalog_filters_nonzero_cost | Catalog parsing drops models with nonzero cost | COVERED | kads-adapters/tests/opencode_free.rs::test_catalog_filters_nonzero_cost (parse_catalog()) |
| test_provider_errors_are_not_part_of_final_answer | Error events are excluded from the final text of an event stream | COVERED | kads-adapters/tests/opencode_free.rs::test_provider_errors_are_not_part_of_final_answer (text_from_events()) |
| test_catalog_skips_unverifiable_records_and_checks_identity | Bad metadata is skipped; a record whose id does not match its header is refused | COVERED | kads-adapters/tests/opencode_free.rs::test_catalog_skips_unverifiable_records_and_checks_identity (parse_catalog()) |
| test_nonzero_cost_pauses_even_when_cli_already_exited | A nonzero step cost on a free model kills the run, pauses all OpenCode models for an hour and records usage | GAP | Closest is the generic cost cap (kads-adapters/src/opencode.rs:159-165, Caps.cost_cap_usd); tests exist only for the Claude cost cap (kads-adapters/tests/adapters.rs::claude_cost_cap_kills_on_result). No free-model nonzero-cost pause. grep: nonzero cost, step_costs, paused_until |
| test_rate_limit_falls_back_only_if_tree_has_not_changed | On a rate limit the next free model is tried in the same call only when the tree is unchanged | NOT-APPLICABLE | No in-call model loop in KADS. A limit is a non-attempt, the model rests, and the next dispatch reuses the worktree with earlier commits (kads-job/tests/run_fix.rs::limit_is_not_an_attempt_and_leaves_the_unit_unchanged; kads-job/tests/run_fix.rs::a_second_run_reuses_the_worktree_and_keeps_earlier_commits; F-097). unverified: no test of fallback to a second model on the same lane |

### PORT and GAP index for this chunk
- [GAP] test_account_failover.py::test_pinned_personal_rework_moves_to_work_without_resetting_identity_or_budget -> part fixed 2026-11-17 (failover_account written at claim, kads-job/src/run.rs); still missing: resume reset, previous_resume, dirty-resume record, failover history
- [COVERED] test_account_failover.py::test_unavailable_work_does_not_mutate_or_rotate_a_job -> kads-quota/tests/quota.rs::py_test_unavailable_work_does_not_mutate_or_rotate_a_job
- [COVERED] test_account_failover.py::test_actual_weekly_reset_is_retained_instead_of_thirty_minute_polling -> kads-quota/tests/quota.rs::py_test_actual_weekly_reset_is_retained_instead_of_thirty_minute_polling
- [COVERED] test_account_failover.py::test_bad_usage_observation_is_refused -> kads-quota/tests/quota.rs::py_test_bad_usage_observation_is_refused (fixed 2026-11-17)
- [COVERED] test_account_failover.py::test_session_log_timestamp_does_not_rejuvenate_an_old_rate_event -> kads-quota/tests/quota.rs::py_test_session_log_timestamp_does_not_rejuvenate_an_old_rate_event
- [COVERED] test_autopilot.py::test_train_oom_halves_ctest_jobs_once_per_kill_then_alerts_at_floor -> kads-train/tests/autopilot.rs::oom_halves_bar_jobs_to_the_floor_and_alerts
- [COVERED] test_cleanup_regressions.py::test_account_infrastructure_pause_blocks_even_urgent_dispatch -> kads-quota/tests/quota.rs::an_infra_block_holds_an_urgent_lane_too
- [COVERED] test_cleanup_regressions.py::test_outage_requeues_same_identity_and_round_with_dirty_tree_preserved -> kads-job/tests/run_fix.rs::a_transient_outage_keeps_round_resume_and_the_dirty_tree
- [COVERED] test_conflict_forecast.py::test_fresh_branch_has_no_overlap -> kads-train/tests/conflict_forecast.rs::test_fresh_branch_has_no_overlap (kads-train/src/forecast.rs forecast())
- [COVERED] test_conflict_forecast.py::test_base_moving_under_a_branch_is_seen_only_for_shared_files -> kads-train/tests/conflict_forecast.rs::test_base_moving_under_a_branch_is_seen_only_for_shared_files
- [COVERED] test_conflict_forecast.py::test_files_shared_between_waiting_branches -> kads-train/tests/conflict_forecast.rs::test_files_shared_between_waiting_branches
- [COVERED] test_conflict_forecast.py::test_generated_registries_are_not_counted -> kads-train/tests/conflict_forecast.rs::test_generated_registries_are_not_counted (forecast.rs GENERATED, the Python pattern unchanged)
- [COVERED] test_conflict_forecast.py::test_order_puts_exposed_first_and_is_stable -> kads-train/tests/conflict_forecast.rs::test_order_puts_exposed_first_and_is_stable (forecast::order returns indices; the train permutes its rows, kads-train/src/train.rs step 5b)
- [COVERED] test_conflict_forecast.py::test_early_due_needs_enough_stale_and_old_enough -> kads-train/tests/conflict_forecast.rs::test_early_due_needs_enough_stale_and_old_enough; the wiring is kads-train/tests/train.rs::freshness_early_train_is_due_only_with_the_knob
- [COVERED] test_conflict_forecast.py::test_knob_absent_means_off -> kads-train/tests/conflict_forecast.rs::test_knob_absent_means_off (analogue: the knob is a [train.freshness] table; absent or without enabled is off)
- [GAP] test_followup_sweep.py::test_empty_queue_is_not_completion -> missing: follow-up sweep readiness gate ; grep: sweep, armed, waiting-for-integration, legacy_unreviewed
- [GAP] test_followup_sweep.py::test_parked_bug_and_qa_block_completion -> missing: sweep gate ; grep: sweep
- [GAP] test_followup_sweep.py::test_skipped_attempt_is_not_a_resolved_bug -> missing: sweep gate ; grep: legacy_unreviewed
- [GAP] test_followup_sweep.py::test_all_accepted_and_no_pending_is_ready -> missing: sweep gate ; grep: sweep
- [GAP] test_followup_sweep.py::test_unfinished_state_outside_current_queue_still_blocks -> missing: sweep gate ; grep: sweep
- [GAP] test_followup_sweep.py::test_unintegrated_fix_blocks_launch -> missing: waiting-for-integration launch gate ; grep: waiting-for-integration, sweep
- [GAP] test_followup_sweep.py::test_run_is_one_pinned_pass_then_stop_and_triage -> missing: pinned one-pass sweep runner ; grep: sweep, --passes
- [COVERED] test_freshen.py::clean merge OK -> kads-job/tests/run_fix.rs::py_freshen_clean_merge_ok
- [COVERED] test_freshen.py::conflict left for session OK -> kads-job/tests/run_fix.rs::py_freshen_conflict_left_for_session_ok
- [COVERED] test_freshen.py::previously merged branch skipped -> kads-job/tests/run_fix.rs::py_freshen_previously_merged_skipped (knob on; the skip is part of [train.freshness], knob absent is py_freshen_previously_merged_needs_the_knob) 
- [COVERED] test_freshen.py::integration items skipped -> kads-job/tests/run_fix.rs::py_freshen_integration_items_skipped (fixed 2026-11-17)
- [COVERED] test_lane_groups.py::test_peers_exclude_each_other_but_other_groups_can_run -> kads-dispatch/tests/engine.rs::py_test_peers_exclude_each_other_but_other_groups_can_run
- [COVERED] test_lane_groups.py::test_review_retains_group_and_legacy_multiple_holders_drain -> kads-dispatch/tests/engine.rs::py_test_review_retains_group_and_legacy_multiple_holders_drain (fixed 2026-11-17)
- [COVERED] test_lane_groups.py::test_idle_pairings_alternate -> kads-dispatch/tests/engine.rs::py_test_idle_pairings_alternate
- [COVERED] test_lane_groups.py::test_ungrouped_lanes_keep_independent_slots -> kads-dispatch/tests/engine.rs::py_test_ungrouped_lanes_do_not_exclude_each_other
- [COVERED] test_lane_groups.py::test_real_dispatch_starts_only_one_of_each_group -> kads-dispatch/tests/engine.rs::py_test_real_dispatch_starts_only_one_of_each_group
- [COVERED] test_luna_pace.py::test_burn_rate_measures_after_a_reset -> kads-quota/tests/pace.rs::test_burn_rate_measures_after_a_reset
- [COVERED] test_luna_pace.py::test_steps_up_when_burning_too_fast_and_holds_otherwise -> kads-quota/tests/pace.rs::test_steps_up_when_burning_too_fast_and_holds_otherwise
- [COVERED] test_luna_pace.py::test_reserve_and_other_fixers -> kads-quota/tests/pace.rs::test_reserve_and_other_fixers
- [COVERED] test_luna_pace.py::test_deepseek_available -> kads-quota/tests/pace.rs::test_deepseek_available (re-expressed as others_available; see the section note)
- [COVERED] test_luna_pace.py::test_cap_lowers_but_never_raises_and_ignores_stale -> kads-quota/tests/pace.rs::test_cap_lowers_but_never_raises_and_ignores_stale
- [COVERED] test_luna_urgent.py::test_ignores_ordinary_bugs_and_features -> kads-dispatch/tests/engine.rs::py_test_ignores_ordinary_bugs_and_features
- [COVERED] test_merge_train_freshness.py::test_off_without_knob -> kads-train/tests/merge_train_freshness.rs::test_off_without_knob
- [COVERED] test_merge_train_freshness.py::test_gate_returns_reason_and_order_when_enabled -> kads-train/tests/merge_train_freshness.rs::test_gate_returns_reason_and_order_when_enabled
- [COVERED] test_merge_train_freshness.py::test_a_failing_forecast_never_stops_the_train -> kads-train/tests/merge_train_freshness.rs::test_a_failing_forecast_never_stops_the_train (an unreadable repo path, not a mocked error)
- [COVERED] test_merge_train_repairs_due.py::test_pending_current_base_repair_starts_without_candidates -> kads-train/tests/repairs_due.rs::pending_current_base_repair_starts_without_candidates
- [COVERED] test_merge_train_repairs_due.py::test_pending_repair_does_not_wait_for_ordinary_batch_threshold -> kads-train/tests/repairs_due.rs::pending_repair_does_not_wait_for_ordinary_batch_threshold
- [COVERED] test_merge_train_repairs_due.py::test_stale_and_completed_repairs_do_not_trigger_empty_train -> kads-train/tests/repairs_due.rs::stale_and_completed_repairs_do_not_trigger_empty_train
- [COVERED] test_merge_train_repairs_due.py::test_empty_queue_does_not_trigger_train -> kads-train/tests/repairs_due.rs::empty_queue_does_not_trigger_train
- [COVERED] test_merge_train_repairs_due.py::test_terra_gate_still_blocks_pending_repairs -> kads-train/tests/repairs_due.rs::terra_gate_still_blocks_pending_repairs (the gate half is also kads-train/tests/terra_gate.rs)
- [GAP] test_merge_train_runtime.py::test_test_fix_job_has_the_worktree_required_by_the_driver -> TestFix units carry no worktree or pinned revision (train.rs:1003 sets id, kind and title only). The queueing half is covered by kads-train/tests/train.rs::an_unpinned_new_failure_queues_one_testfix_unit; the worktree and revision fields need a design decision.
- [COVERED] test_merge_train_runtime.py::test_rejects_truncated_and_zero_test_bars -> kads-train/src/train.rs::bar_tests::test_rejects_truncated_and_zero_test_bars
- [COVERED] test_merge_train_runtime.py::test_rejects_resource_trip_even_with_complete_summary -> kads-train/src/train.rs::bar_tests::test_rejects_resource_trip_even_with_complete_summary (exit 125 is refused whatever the summary says; judge_bar).
- [COVERED] test_merge_train_runtime.py::test_timeout_kills_descendant_in_separate_process_group -> kads-job/tests/contained.rs::test_timeout_kills_descendant_in_separate_process_group
- [COVERED] test_merge_train_runtime.py::test_normal_exit_kills_leftover_descendant -> kads-job/tests/contained.rs::test_normal_exit_kills_leftover_descendant
- [COVERED] test_merge_train_runtime.py::test_runaway_memory_is_a_failure -> kads-job/tests/contained.rs::test_runaway_memory_is_a_failure
- [COVERED] test_notify.py::test_custom_command -> kads-cli/tests/ops.rs::notify_command_arguments_come_before_the_text
- [GAP] test_notify.py::test_webhook_posts_json_with_the_configured_field -> missing: webhook backend (F-030 PARTIAL) ; grep: webhook, url_env, reqwest
- [GAP] test_notify.py::test_telegram_reads_token_and_chat_from_env -> missing: Telegram backend (only via the command) ; grep: telegram, token_env
- [GAP] test_notify.py::test_missing_env_fails_quietly -> missing: env-driven backends such as ntfy ; grep: ntfy, topic_url_env
- [COVERED] test_notify.py::test_several_backends_and_one_failing -> kads-cli/tests/supervisor.rs::one_failing_notify_target_does_not_stop_the_other_targets
- [COVERED] test_notify.py::test_none_backend_drops -> kads-cli/tests/supervisor.rs::an_empty_notify_command_sends_nothing_without_error
- [COVERED] test_notify.py::test_command_failure_does_not_raise -> kads-cli/tests/supervisor.rs::a_failing_notify_command_is_noted_and_the_cycle_continues
- [COVERED] test_opencode_free.py::test_paid_or_non_coding_models_are_refused -> kads-adapters/tests/opencode_free.rs::test_paid_or_non_coding_models_are_refused (eligible() in kads-adapters/src/opencode_free.rs)
- [COVERED] test_opencode_free.py::test_every_auxiliary_model_is_the_selected_free_model -> kads-adapters/tests/opencode_free.rs::test_every_auxiliary_model_is_the_selected_free_model (profile() in kads-adapters/src/opencode_free.rs)
- [COVERED] test_opencode_free.py::test_catalog_filters_nonzero_cost -> kads-adapters/tests/opencode_free.rs::test_catalog_filters_nonzero_cost (parse_catalog())
- [COVERED] test_opencode_free.py::test_provider_errors_are_not_part_of_final_answer -> kads-adapters/tests/opencode_free.rs::test_provider_errors_are_not_part_of_final_answer (text_from_events())
- [COVERED] test_opencode_free.py::test_catalog_skips_unverifiable_records_and_checks_identity -> kads-adapters/tests/opencode_free.rs::test_catalog_skips_unverifiable_records_and_checks_identity (parse_catalog())
- [GAP] test_opencode_free.py::test_nonzero_cost_pauses_even_when_cli_already_exited -> missing: free-model nonzero-cost kill and provider-wide pause ; grep: nonzero cost, step_costs, paused_until


## qwen/test_packet_lifecycle.py
Priority area: packet-lifecycle
Tests: 8 (defs)
Covers `feature_ladder.freeze_packet`: a prepared task packet is copied to an immutable, hash-keyed evidence store at dispatch, recovered from run archives after a usage-limit/free-limit/infrastructure archive, refused when damaged or tampered, and a missing original evidence holds the job as `blocked-diagnostic` without spending an attempt. KADS has no packet store, no hash pinning and no archive recovery: the only packet concept in Rust is the `packet_verdict` gate (`kads-core/src/records.rs:44`, `kads-dispatch/src/engine.rs:1155`). CUTOVER P-3 and TRACEABILITY (DESIGN section 13 row "Prepared packet changed after dispatch", PARTIAL) record that the prepared-packet mechanism has no Rust equivalent and that the hot-loop defect cannot recur because there is no code path; the owner is asked to accept that in writing. Preparation is external (DESIGN section 7). Grep run: `packet_hash|freeze_packet|StalePacket|PacketEvidence|task-packet` over crates/*.rs (no hits).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_quota_archive_and_same_round_reuse_preserve_pinned_evidence | After the run dir is archived (usage limit) and a new packet is prepared, re-freezing the original job still returns the original pinned packet | GAP | No immutable packet store; grep `packet_hash`, `freeze_packet` found nothing. CUTOVER P-3 |
| test_legacy_missing_or_overwritten_paths_recover_only_exact_archived_hash | A missing or overwritten task_packet path is recovered only from an archived packet whose hash matches exactly, for three archive kinds | GAP | No archive recovery of packets in KADS. CUTOVER P-3 |
| test_batched_companion_packet_recovers_after_run_archive | A batched companion packet is recovered from the archived run after the run directory moved | GAP | Neither batching (F-088 DEFERRED) nor packet recovery exists |
| test_damaged_immutable_store_is_never_silently_reused | A damaged evidence file for a hash raises an error rather than being reused | GAP | No evidence store |
| test_unrecoverable_frozen_packet_is_a_blocker_not_an_endless_ranking_retry | A frozen packet that cannot be recovered raises a blocker error, not a retry loop | GAP | No frozen-packet concept; the hot-loop cannot recur by construction (CUTOVER P-3) but the blocker is not implemented |
| test_mutable_queue_packet_race_still_retries_without_changing_expected_hash | A mutable queue packet that changed after ranking raises StalePacket and keeps the job's expected hash | GAP | No StalePacket check; TRACEABILITY says the duet has no prepared-packet step |
| test_corrupt_archived_packet_cannot_replace_pinned_evidence | An archived packet whose content hash does not match is rejected | GAP | No packet hash verification |
| test_missing_evidence_holds_job_without_deleting_rework_or_spending_attempt | PacketEvidenceError makes the runtime block the job as `blocked-diagnostic`, leave the rework file, not finish (no attempt spent) | GAP | `Gate::Blocked`/`hold` exist in `kads-job/src/ledger.rs:211-214` but nothing raises a packet-evidence hold (HoldReason::PacketEvidence was only in the area 04 design proposal) |

## qwen/test_parallel_workers.py
Priority area: other:session-slot-caps
Tests: 5 (defs)
Covers the driver's per-engine open-session slot arithmetic (cloud and local caps independent, a paused cloud cap does not stop the local worker, a reduced cap never cancels running sessions), a claimed bug never being assigned twice, and a local worker leaving reworks to cloud workers. In KADS the per-engine cap becomes per-model `slots` and `slots_by_kind` (gate `model_slots`) plus the per-tick claim set.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_cloud_and_local_caps_independent | Open slots = cap minus running sessions of that engine only; one engine being full does not use another's slots | COVERED | Covered by `kads-dispatch/tests/gates.rs::a_full_model_does_not_block_a_lane_on_another_model`. Was: `kads-dispatch/src/engine.rs:726-775` (gate_model_slots counts running+planned per model); only a single-model case is tested (`gates.rs::model_slots_counts_running_and_planned_sessions`). Proposed `kads-dispatch/tests/gates.rs::a_full_model_does_not_block_a_lane_on_another_model` |
| test_cloud_quota_pause_does_not_block_local_worker | A cloud engine with cap 0 or limited leaves the other engine's lanes free to start | COVERED | `kads-dispatch/tests/gates.rs::personal_limit_never_blocks_work_lane` (a limited personal account does not block a lane on the work account). Analogue: the Python cap-0 provider pause is an account/provider block in KADS |
| test_reduced_cap_does_not_cancel_existing_sessions | A cap lowered below the running count yields 0 open slots and cancels nothing | COVERED | Covered by `kads-dispatch/tests/gates.rs::a_model_over_its_slots_refuses_new_starts_and_cancels_nothing`. Was: `engine.rs:726-745` gate is start-only (`used >= slots` refuses, nothing is cancelled). Proposed `kads-dispatch/tests/gates.rs::a_model_over_its_slots_refuses_new_starts_and_cancels_nothing` |
| test_claimed_bug_is_not_assigned_twice | A unit claimed this tick is not picked by a second lane | COVERED | `kads-dispatch/tests/engine.rs::claim_conflict_when_candidate_taken_this_tick` (gate claim_conflict, "already claimed this tick by L1") |
| test_local_worker_can_leave_reworks_for_cloud_workers | `allow_rework=False` makes the local (qwen) worker take only fresh items while a cloud worker takes the rework | DROPPED | Qwen local worker pipeline is legacy (owner decisions 2026-10-08: Qwen disabled); no `allow_rework` knob in KADS. Lane `roles`/steps (D-28) are the config route if ever needed. No DECISIONS id names Qwen explicitly (unverified wording) |

## qwen/test_priority_recovery.py
Priority area: merge-train
Tests: 12 (defs)
Covers "priority recovery": an exact (source commit, target commit) pair gets one extra integration attempt without erasing history, accepted patches whose independent QA acceptance matches the exact commit are re-queued as integration jobs automatically and idempotently (exclusions kept), acceptance wakes the gated train through systemd, the session-log alias stays in an owned tree, the integration brief names the real branch, and a broad reversal is not presented as fix-specific negative-control proof. KADS has the ledger arithmetic (`extra_integration` parameter) but no caller sets it, no integration-job queue or priority-recovery stage (F-182, F-183, F-184 DEFERRED), and no integration brief.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_exact_pair_gets_one_more_attempt_without_erasing_history | At 2 of 2 integration sessions the gate is exhausted; a grant adds one run, then exhausted again; all 3 events kept | COVERED | `kads-job/tests/ledger.rs::integration_request_cap_is_two_plus_one_extra` covers the 2+1 arithmetic (`ledger.rs:211-222`). The grant record itself is not wired: `ledger::gate` callers always pass `extra_integration=false` (`agent_run.rs:173`, `run.rs:179`); see GAP on the next row |
| test_grant_cannot_follow_an_alias_to_a_different_target | The grant applies only to the exact (source, target) pair; an alias with another target stays exhausted | GAP | No per-pair grant record; grep `priority_recovery`, `extra_integr`, `recovery/accepted` found only the bool parameter in `ledger.rs:195` |
| test_overall_shared_budget_still_applies | With the grant, the total work-session budget still caps further runs | COVERED | Covered by `kads-job/tests/ledger.rs::the_extra_integration_grant_never_beats_the_total_work_session_cap`. Was: `ledger.rs:204-211` checks `max_new_sessions` before the integration branch, so it holds; only tested without the extra flag (`ledger.rs::eight_counted_sessions_exhaust_regardless_of_kind` in tests). Proposed `kads-job/tests/ledger.rs::the_extra_integration_grant_never_beats_the_total_work_session_cap` |
| test_independent_acceptance_must_match_exact_commit | `accepted_review(branch, commit)` returns a record only for an ACCEPT whose head_after equals the commit | GAP | No priority-recovery stage; grep `accepted_review`, `priority_recovery` (no hits). KADS train merges the accepted row's own head (`kads-train/src/train.rs:479-515`) but that is a different check |
| test_automatic_recovery_is_idempotent_and_keeps_exclusions | The recovery pass queues one integration job per accepted source, a second pass queues none, the exclude list is untouched | GAP | Integration queue not built (F-183 DEFERRED); grep `priority_recovery`, `integration_jobs`, `recover` (kads-train/kads-job): nothing |
| test_recovery_acceptance_wakes_the_gated_train | A recovery-flagged ACCEPT starts `zene-merge-train.service` via systemctl --user | NOT-APPLICABLE | systemd unit start is Python mechanics; KADS trains run from the supervisor schedule (D-05, D-12), no unit wake |
| test_claims_and_reworks_do_not_wake_the_train | REWORK or an ordinary ACCEPT never starts the train service | NOT-APPLICABLE | Same: no systemctl wake in KADS (D-12) |
| test_log_alias_is_owned_and_preserves_existing_evidence | `session_logs` makes the jail's logs symlink point into the owned tree and preserves an old logs dir as `logs.preserved-*` | NOT-APPLICABLE | Python haiku-exec jail symlink mechanics; KADS records run dirs in the store (D-29) and binds paths with bwrap (D-41) |
| test_existing_log_alias_cannot_escape_owned_tree | A pre-existing logs symlink pointing outside the tree is refused (RuntimeError) | NOT-APPLICABLE | Same mechanism; the nearest KADS guard is the MCP evidence path check (`kads-mcp/tests/mcp.rs::evidence_attach_writes_content_and_refuses_paths_outside_the_run`), a different surface |
| test_integration_brief_reports_actual_branch_and_accepted_source | The fix brief for an integration job names the real integration branch and "accepted-patch integration on the pinned target", with no stale QA text | GAP | No integration brief in `kads-job/src/brief.rs` (F-182/F-183 DEFERRED); grep `integration` in kads-job/src hits only ledger/agent_run/port |
| test_broad_reversal_cannot_be_presented_as_fix_specific_proof | `negctl_note` with a proof_base other than the target prints "INTEGRATION PROOF SCOPE" and never "MECHANICAL PROOF VALID" | GAP | No proof_base/proof_dir notion; negctl is `kads-job/src/checks.rs` (TestRed/BuildFailed/Passed, D-06). grep `proof_base`, `valid_proof`, `MECHANICAL PROOF` (no hits) |
| test_exact_target_proof_still_requires_content_validation | A proof at the exact target is noted only when its content validates | GAP | Same: no proof-directory validation |

## qwen/test_prompt_context.py
Priority area: prompt-context
Tests: 4 (defs)
Covers `prompt_context.stamp`: the owner-context sentence ("you are the owner and long-term maintainer ...") is prepended once and idempotently, and is applied in the Luna wrapper, the duet codex adapter and the OpenCode harness before dispatch. KADS has no stamp step; prompts are composed from agent, role and step files (`kads-core/tests/prompt.rs::composition_is_agent_then_role_then_step_extra`) and the shipped example config contains no such sentence. Grep run over crates, examples and spec: `owner_context|owner context|long-term maintainer|stamp(` found no stamp function (the phrase appears only in an unrelated import fixture).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_stamp_is_idempotent_and_keeps_prompt | stamp adds the sentence once, keeps the body, and a second stamp changes nothing | GAP | No stamp function or idempotent prefix in kads-core/kads-adapters. Could be carried as a line in the agent prompt file (config), but no such default exists |
| test_luna_wrapper_stamps_the_actual_codex_dispatch | The luna-exec wrapper's codex input contains the sentence and the task | GAP | The wrapper is outside KADS (tools/luna/luna-exec); KADS codex adapter (`kads-adapters/tests/adapters.rs::codex_command_default_tail_read_only_flag_and_luna_model`) builds argv only and adds no sentence |
| test_duet_codex_adapter_stamps_the_prompt_before_streaming | The duet codex adapter's streamed prompt contains the sentence | GAP | `kads-adapters` codex/duet path has no stamp (area 06 notes `prompt_context.stamp` applied first in every adapter) |
| test_opencode_harness_stamps_before_provider_dispatch | The OpenCode harness stdin contains the sentence and the task | GAP | Only a role prefix exists (`adapters.rs::opencode_read_only_prompt_gets_the_role_prefix_and_write_does_not`), not the owner-context sentence |

## qwen/test_queue_categories.py
Priority area: queue-categories
Tests: 5 (defs)
Covers owner-ranked queue categories (`FEATURE-CATEGORIES.json`, live category `rune-ui`, order 0, difficulty 3): a category unit sorts before ordinary P0 without reordering other work, owner difficulty 3 maps to the highest percentile and tier (`opus-xhigh`) and is flagged `owner-assigned`, it still needs preparation and dependencies, legacy specs keep their hash, and the real queue rebuild keeps Rune first without inventing a Clef rank. KADS has no category concept: import reads `TASK-DIFFICULTY.json` pct and the D-18 tier step but not `category`, `owner_difficulty` or `difficulty_score`; ordering is D-15 (urgent, priority, pct, age). Grep run: `category|owner_difficulty|owner-assigned|difficulty_score` in kads-core/src/records.rs, kads-cli/src/import.rs, kads-dispatch/src/engine.rs (only TASK_DIFFICULTY hits).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_category_is_before_ordinary_p0_without_reordering_other_work | A category unit with rank 999 sorts ahead of ordinary P0 and P1 units | GAP | No category ordering; D-15 order has no category term (`engine.rs:1218` urgent/ci then priority) |
| test_difficulty_three_is_preserved_and_routes_at_highest_percentile | `annotate` sets difficulty_score 3, pct 1, source owner-assigned; bad values (False, 0, 4, '3') raise | GAP | No owner-assigned difficulty or validation in import |
| test_owner_difficulty_does_not_skip_preparation_or_dependencies | A category unit is still awaiting-preparation, then waiting-for-dependency, then ready | GAP | Preparation status is not modelled (external helper); dependency waiting itself exists (`engine.rs::split_parent_satisfies_dependency_only_when_all_children_integrated`) but not for categories |
| test_legacy_specs_keep_their_existing_hash | `spec_hash` of an ordinary unit is unchanged; a category/difficulty spec hashes differently | GAP | No spec hash (packets/preparation not built, F-074/F-075 DEFERRED); would only matter for Python-compatible hashing |
| test_real_queue_rebuild_keeps_rune_first_and_does_not_fabricate_clef_rank | `_rebuild` puts Q050-505 first with difficulty_score 3, tier opus-xhigh, rank_method owner-assigned; TASK-DIFFICULTY.json untouched | GAP | Tier-from-percentile exists (`cli/tests/import.rs::untiered_feature_takes_its_tier_from_the_ladder_percentile`) but there is no category bypass, no owner difficulty, no queue rebuild |

## qwen/test_review_diversity.py
Priority area: review-diversity
Tests: 9 (defs)
Covers `review_diversity`: mapping model ids to families, the unknown-family rule, `reviewer_ok` in off, `require` and `prefer` (release after `max_wait_h`) modes, wait time from file age, the same/cross-family acceptance audit, and the fail-open `qwenfix.diversity_ok` hook. KADS implements the policy as `[review.diversity]` (`kads-core/src/config/policy.rs:191-201`, `kads-dispatch/src/engine.rs:1229-1250`) with the family declared per model in providers.toml (`kads-core/src/config/providers.rs:86`).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_families | `family()` infers openai/anthropic/deepseek/alibaba/unknown from model-id patterns | NOT-APPLICABLE | KADS reads the declared `family` field of each `[[model]]` (providers.rs:86); no name-pattern table. DESIGN: config over code |
| test_unknown_is_never_the_same_family | Two unknown-family models never count as the same family; a model and its codex alias do | COVERED | kads-dispatch/tests/gates.rs::py_test_unknown_is_never_the_same_family (a fixer with no declared family is never excluded under require, kads-dispatch/src/engine.rs same_family_excluded). Codex alias normalisation is Python-only |
| test_extra_table_extends_the_builtin_one | An extra family table overrides the builtin mapping | NOT-APPLICABLE | No mapping table; family is per-model config |
| test_off_by_default | Disabled config or a missing knob file allows every reviewer | COVERED | kads-dispatch/tests/gates.rs::py_test_off_by_default (policy.rs defaults enabled to false) |
| test_require_blocks_same_family_forever | In `require` mode a same-family reviewer never takes the review; a different family does | COVERED | `kads-dispatch/tests/gates.rs::review_diversity_excludes_same_family_fixer` (require half) |
| test_prefer_releases_after_the_wait | In `prefer` mode a same-family reviewer is held until `max_wait_h`, then released | COVERED | `kads-dispatch/tests/gates.rs::review_diversity_excludes_same_family_fixer` (prefer half: 1 h refused, 7 h started) |
| test_waited_hours_uses_file_age | Wait time comes from the file mtime; a missing file gives None | NOT-APPLICABLE | KADS uses the unit's `status_since`; no job files |
| test_audit_counts_pairs_and_outcomes | `audit` counts accept/rework by same vs cross family and per "family -> family" pair, skipping bad/empty records | GAP | Left GAP 2026-11-17: no same/cross-family audit in kads-stages or kads-cli (grep same_family, cross.family, reviewer_model found none). Building it needs the reviewer model joined to the unit's fixer run per review outcome in kads-stages/src/analytics.rs, which is over the 80-line budget. Owner decision: whether the report belongs in `kads stats` |
| test_diversity_ok_never_raises | The QA-loop hook returns True if the policy raises, and honours a `require` knob (same family blocked, other allowed) | COVERED | `gates.rs::review_diversity_excludes_same_family_fixer` for the require behaviour; the exception fail-open half is Python mechanics (the Rust predicate is pure) |

## qwen/test_review_sweep.py
Priority area: other:review-parsing-and-qa-fix-guards
Tests: 4 (check blocks: parse_verdict, TEST_TRIVIAL, negctl helpers, verify_qa_fix binary and trivial refusal)
A script (no `def test_`, plain asserts) with fixes from the 2026-10-25 Luna review sweep: strict last-block verdict parsing, detection of assertions that cannot fail, negctl helpers that read test names from a report and map ctest names to the real binary, and `verify_qa_fix` refusing binary files and can't-fail assertions before building anything.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| parse_verdict (check block) | Last verdict block wins; malformed last block, non-string or blank verdict, or no block gives None; a later non-verdict block does not hide an earlier verdict | COVERED | `kads-job/tests/review.rs::parse_takes_last_json_block`, `::parse_trailing_malformed_block_is_none_with_no_fallback`, `::parse_rejects_qa_error_blank_and_unknown` (parser `review.rs:60-72` also filters on `"verdict"`). Two assertions have no Rust test: non-string verdict (3) and a trailing non-verdict block (see PORT index) |
| TEST_TRIVIAL (check block) | `QVERIFY(true)`, `assert True`, `EXPECT_TRUE(true)` and similar are flagged as can't-fail; real assertions are not | GAP | `review.rs:464-491` (`weakening`) flags removed assertions and added skips only; grep `QVERIFY(true\|cannot fail\|trivial` in kads-job/src found nothing |
| negctl helpers (check block) | `report_tests` reads test names from `ctest -R '^(A\|B)$'` in a report; `test_executables` maps ctest names to binaries via CTestTestfile.cmake | GAP | negctl in KADS runs the configured test command (`checks.rs`); grep `CTestTestfile\|ctest -R\|report_tests\|test_executables\|add_test` over crates found nothing |
| verify_qa_fix binary / trivial-assert refusal (check block) | A QA-fix commit that weakens an assertion to `QVERIFY(true)` or adds a large binary is refused ("cannot fail", "binary") before any build | GAP | KADS `verify_small_fix` covers limits, protected files and weakening (`review.rs::small_fix_*`) but treats binary diff lines as zero lines (`review_job.rs:682`) and has no can't-fail or binary refusal |

## qwen/test_rune_profiles.py
Priority area: other:terra-gui-profiles
Tests: 2 (defs)
Covers `terra-pilot/session/session.py::profile_uses`: Terra GUI test profiles filter applicable cases by task id, and invalid or duplicate cases (unsafe profile name, no uses, duplicates, missing proof fields) cannot be counted as coverage. The module under test is the separate Terra GUI pilot tool, not the bunny-fix pipeline; KADS only models Terra as a policy and a (disabled) external stage producer.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_task_filter_selects_only_applicable_terra_cases | `profile_uses(path, task)` returns only cases whose task_ids include the task; an unknown task raises | NOT-APPLICABLE | Terra pilot/session tooling is external to KADS (CUTOVER R-7: Terra producer is an external stage; examples/zene/stages.toml `terra-snapshot` disabled; DESIGN section 7) |
| test_invalid_or_duplicate_cases_cannot_be_counted_as_coverage | Profile validation rejects `../unsafe`, empty uses, duplicate ids and cases without proof fields | NOT-APPLICABLE | Same: no Terra profile loader in KADS |

## qwen/test_scope_guard.py
Priority area: scope-guard
Tests: 7 (defs)
Covers `scope_guard`: compare the files a fix patch touches with the finding's files (neighbourhood: same dir, headers, matching tests, CMake, docs, plus files named in the report), list wandering files, warn on large product-line counts, FAIL in fail mode, and show a row in the pre-submit check only when enabled. TRACEABILITY F-141 "Scope guard" is DEFERRED ("Not built: submit_check does not compare touched files with the finding; needs an owner decision"). Grep run: `scope_guard|out_of_scope|finding_files|max_product_lines|stays inside|neighbourhood` over crates (only unrelated `product_lines` limits for small fixes at `review.rs:442`).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_off_or_no_finding_file_says_nothing | Disabled guard, or an item with no file, yields no verdict | COVERED | kads-job/tests/scope_guard.rs::test_off_or_no_finding_file_says_nothing |
| test_neighbourhood_is_in_scope | Same-dir files, headers, matching tests, CMake and docs are in scope | COVERED | kads-job/tests/scope_guard.rs::test_neighbourhood_is_in_scope |
| test_wandering_patch_is_listed | Files outside the neighbourhood are listed as out of scope | COVERED | kads-job/tests/scope_guard.rs::test_wandering_patch_is_listed |
| test_files_named_in_the_report_are_allowed | A file named in the report is allowed | COVERED | kads-job/tests/scope_guard.rs::test_files_named_in_the_report_are_allowed |
| test_large_patch | More than `max_product_lines` product lines gives WARN with "210 product lines" | COVERED | kads-job/tests/scope_guard.rs::test_large_patch |
| test_fail_mode | `fail: true` turns an out-of-scope patch into FAIL | COVERED | kads-job/tests/scope_guard.rs::test_fail_mode |
| test_row_appears_in_the_pre_submit_check_only_when_enabled | `submit_check.check` adds a "patch stays inside the finding's scope" WARN row only when the knob is on | COVERED | kads-job/tests/scope_guard.rs::test_row_appears_in_the_pre_submit_check_only_when_enabled |

## qwen/test_sol_efficiency.py
Priority area: other:sol-luna-delegation-efficiency
Tests: 4 (pytest functions; the third is parametrised over two exit codes)
Covers token-efficiency settings of the Sol train-unblocker session and the Luna delegation tools: `train_sol.codex_cmd` sets a tool-output token limit and a 254000 auto-compact limit on gpt-6.1-sol, every Sol turn (including corrections) carries the delegation policy once, `luna-task` preserves status, model and the full report while truncating stdout, and `luna-exec` applies only explicit context overrides (rejecting -1). KADS drops the Sol unblocker (CUTOVER.md:406 "No Sol"; Sol becomes a `supervise` role, D-47, whose session is compacted by `max_session_tokens`, tested in `kads-job/tests/supervise.rs::compaction_replaces_a_session_that_exceeds_the_token_budget`). `luna-exec`/`luna-task` are external scripts that KADS only invokes (CUTOVER.md:152).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_sol_limits_tool_output_without_changing_model_or_compaction | The Sol codex command carries `tool_output_token_limit=2500`, the thread id, `gpt-6.1-sol` and `model_auto_compact_token_limit=254000` | DROPPED | Sol train unblocker not carried over (CUTOVER.md:406 "No Sol"); replaced by the `supervise` role with `max_session_tokens` compaction (D-47). KADS codex adapter is non-resumable (`adapters.rs::codex_is_not_resumable_and_cannot_enforce_caps`) and sets no such flags |
| test_every_sol_turn_including_corrections_gets_delegation_policy | Initial, correction and postponed-train prompts all carry the working policy once, plus the owner sentence once | DROPPED | Same: no Sol session or turn-policy injection (CUTOVER.md:406; D-47) |
| test_luna_task_preserves_status_model_and_full_report | `luna-task` returns the worker's exit code, forces gpt-6-luna and the compact/output env, truncates stdout under 7000 chars but keeps the 8000-char report in a ledger folder | NOT-APPLICABLE | `qwen/luna-task` is a Python delegate wrapper outside KADS; KADS has no equivalent delegation CLI |
| test_luna_launcher_applies_only_explicit_context_overrides | `luna-exec` adds the token-limit flags only when the env vars are set, and exits on an invalid value | NOT-APPLICABLE | `tools/luna/luna-exec` is an external script invoked as a configured command; KADS only builds its argv and `LUNA_MODEL` (`adapters.rs::codex_command_default_tail_read_only_flag_and_luna_model`) |

## qwen/test_stuck_detector.py
Priority area: stuck-detector
Tests: 11 (defs)
Covers `stuck_detector`: log-content loop detection (same line repeated, timestamps and hashes normalised, two-step ping-pong cycle, repeated error between other work, short lines and short loops ignored, only the log tail read), the `Watch` object (off without knob, reports once, respects interval), and `qwenfix.run_session` killing a looping session only when the action is `stop`. TRACEABILITY F-146 is scored DONE, but with different mechanics: KADS detects output silence (`quiet_s` watchdog, warn once then adapter kill) and scheduler stalls (D-45, D-46) and explicitly "uses scheduler state and output silence, not log content". Content-based loop detection is not built. Grep run: `repeat|ping.?pong|error.loop|same line|identical line|stuck` over kads-adapters/src, kads-job/src and kads-cli/src/reliability.rs (only unrelated hits).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_progress_is_not_stuck | 100 distinct build-progress lines are not stuck | COVERED | kads-adapters/tests/loop_guard.rs::test_progress_is_not_stuck |
| test_same_line_repeated_is_flagged | A line repeated 15 times is a `repeat` verdict | COVERED | kads-adapters/tests/loop_guard.rs::test_same_line_repeated_is_flagged |
| test_timestamps_and_hashes_do_not_hide_a_loop | Lines differing only by timestamp/hash are normalised and flagged as repeat | COVERED | kads-adapters/tests/loop_guard.rs::test_timestamps_and_hashes_do_not_hide_a_loop |
| test_two_step_ping_pong | A two-line pattern repeated 7 times is a `cycle` ("2-line") | COVERED | kads-adapters/tests/loop_guard.rs::test_two_step_ping_pong |
| test_repeated_error_between_other_work | The same error line recurring between varied lines is an `error-loop` | COVERED | kads-adapters/tests/loop_guard.rs::test_repeated_error_between_other_work |
| test_short_lines_are_ignored | Very short lines (`}`, `ok`) never trigger | COVERED | kads-adapters/tests/loop_guard.rs::test_short_lines_are_ignored |
| test_short_loop_below_threshold_is_fine | Five repeats is below the threshold | COVERED | kads-adapters/tests/loop_guard.rs::test_short_loop_below_threshold_is_fine |
| test_check_log_reads_only_the_tail | `check_log` examines only `tail_bytes` of the log; a missing log gives None | COVERED | kads-adapters/tests/loop_guard.rs::test_check_log_reads_only_the_tail |
| test_off_without_knob | Without the knob file `Watch.poll()` is None | COVERED | kads-adapters/tests/loop_guard.rs::test_off_without_knob |
| test_watch_reports_once_and_respects_interval | With the knob on, the first poll reports, a later poll within the same session does not | COVERED | kads-adapters/tests/loop_guard.rs::test_watch_reports_once_and_respects_interval |
| test_run_session_stops_a_looping_session_only_when_action_is_stop | `action: stop` kills a looping session (rc 124); `action: log` observes only | COVERED | kads-adapters/tests/loop_guard.rs::test_run_session_stops_a_looping_session_only_when_action_is_stop (session runner adapter::run, not qwenfix.run_session) |

## qwen/test_submit_check.py
Priority area: submit-check
Tests: 4 (defs)
Covers the offline mechanical rejection checks in `submit_check.py` (2026-11-13): parsing added lines with their hunk context from a diff, flagging realtime-unsafe additions (mutex, emit) only inside audio-path functions, flagging POSIX absolute-path assumptions, and flagging GUI-driving test code. KADS `submit_check` (`kads-job/src/checks.rs:437-530`) checks commits, clean tree, report and verdict, Self-check section, a test added, and an external command; TRACEABILITY F-134 notes that "gates on touched files, registrations, GUI path, docs, realtime and undo are not Rust checks (only through the external command)". Grep run: `RT_CONTEXT|RT_BAD|POSIX_ABS|GUI_DRIVE|added_by_file|realtime` in kads-job/src (no content checks).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_hunk_context_and_added_lines | `added_by_file` returns added lines per file with the hunk's function context | COVERED | kads-job/tests/checks.rs::test_hunk_context_and_added_lines (added_by_file in kads-job/src/checks.rs) |
| test_realtime_flags_only_audio_context | Mutex and emit additions are flagged only in audio-path functions (2 hits; setLabel is not) | COVERED | kads-job/tests/checks.rs::test_realtime_flags_only_audio_context (zene instance rule realtime-audio-path) |
| test_posix_absolute | `startsWith('/')` flagged, `isAbsolute()` not | COVERED | kads-job/tests/checks.rs::test_posix_absolute (zene instance rule posix-absolute-path) |
| test_gui_drive | `QTest::mouseClick` and `->trigger()` flagged as GUI driving, `runAction("...")` not | COVERED | kads-job/tests/checks.rs::test_gui_drive (zene instance rule gui-drive) |

## qwen/test_terra_priority.py
Priority area: terra-priority
Tests: 37 (defs: 7 in `TerraSweepDeadlockCases`, 30 in `TerraPolicyTests`)
Covers `terra_priority`: Terra GUI findings (queue files under `research/reviews/terra-gui/queue`) get priority 1 and exclusive dispatch to the DeepSeek and Claude lanes, the train is blocked until every Terra finding has an accepted, contained fix and both sweeps (buttons, session) have finished, the sweep marker/SUMMARY.md deadlock cases (failed sweep with accepted fixes, sibling-duplicate coverage), required fixes cannot be cut from the train batch, reworks and QA keep their lanes, and activation and graceful-reload mechanics. KADS carries Terra only as a `prefer` policy with `unit.terra or unit.ci` (`kads-dispatch/src/engine.rs:1159`, D-14, examples/zene/policy.toml:88-99) and a doctor rule for a policy whose producer is disabled; the train has no Terra gate and no sweep input (`kads-train/src/train.rs:10` "no Terra gate"; CUTOVER R-7 and D-1 default "accept the loss of the Terra gate", not confirmed by the owner in the files read). Nothing sets `data.terra` on import (grep `terra` in kads-cli/src found only a schema term).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_failed_sweep_with_accepted_fixes_lets_the_fixing_train_run | A failed sweep blocks the train while the finding is open; once a fix is accepted the train may run and the fix is required | COVERED | kads-train/tests/terra_gate.rs::test_failed_sweep_with_accepted_fixes_lets_the_fixing_train_run (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_duplicate_finding_is_covered_by_an_accepted_sibling | A duplicate (same title/file/line) is satisfied by an accepted sibling, which is still required | COVERED | kads-train/tests/terra_gate.rs::test_duplicate_finding_is_covered_by_an_accepted_sibling (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_different_defect_is_not_a_sibling | A different line is not a sibling; the gate still blocks | COVERED | kads-train/tests/terra_gate.rs::test_different_defect_is_not_a_sibling (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_failed_sweep_without_findings_keeps_priority_but_not_the_train | A failed sweep with no findings leaves exclusive priority on, the gate open, `swept_failed` listed | COVERED | kads-train/tests/terra_gate.rs::test_failed_sweep_without_findings_keeps_priority_but_not_the_train (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_a_sweep_that_never_wrote_its_summary_still_waits | A failed marker with no SUMMARY.md keeps the gate waiting | COVERED | kads-train/tests/terra_gate.rs::test_a_sweep_that_never_wrote_its_summary_still_waits (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_a_sweep_that_reports_failures_with_a_fresh_summary_has_done_its_job | `sweep_run` with a fresh summary and rc 1 clears the gate and records `swept_failed` | COVERED | kads-train/tests/terra_gate.rs::test_a_sweep_that_reports_failures_with_a_fresh_summary_has_done_its_job (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_clean_sweeps_end_priority | Complete sweeps with no findings end exclusivity | COVERED | kads-train/tests/terra_gate.rs::test_clean_sweeps_end_priority (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_not_active_until_train26_is_promoted | Terra priority is inactive below train 26; sync does nothing and writes no STOP file | NOT-APPLICABLE | One-time rollout constant `activate_after_train=26` (F-231 DROPPED: one-time rollout); KADS activation is the policy's `enabled`/`when`; STOP files are D-12 |
| test_activates_at26_and_persists_for_future_trains | Enabled from train 26 onward including later trains | NOT-APPLICABLE | Same rollout constant |
| test_any_terra_finding_blocks_next_train_without_reviewed_fix | Any open Terra finding makes the train gate return "accepted fixes" | COVERED | kads-train/tests/terra_gate.rs::test_any_terra_finding_blocks_next_train_without_reviewed_fix (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_blocked_or_exhausted_bug_still_blocks_train | An unrunnable Terra bug still blocks the train | GAP | Partial, stays GAP: the gate half is kads-train/tests/terra_gate.rs::test_blocked_or_exhausted_bug_still_blocks_train. The dispatch half (next_job refusing an unrunnable bug, `runnable`) is not ported; the engine refuses non-Terra work while exclusive (kads-dispatch/tests/sweep_gate.rs), but no exhausted-bug case exists. |
| test_accepted_fix_can_start_validation_before_it_is_published | An accepted but unpublished fix lets the train run and is listed as required | COVERED | kads-train/tests/terra_gate.rs::test_accepted_fix_can_start_validation_before_it_is_published (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_qa_confirmed_nonbug_is_resolved_but_model_claim_is_not | A CONFIRM verdict resolves a finding only when contained | COVERED | kads-train/tests/terra_gate.rs::test_qa_confirmed_nonbug_is_resolved_but_model_claim_is_not (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_reviewed_published_fixes_release_ordinary_work | Published (contained) fixes end exclusivity and open the gate | COVERED | kads-train/tests/terra_gate.rs::test_reviewed_published_fixes_release_ordinary_work (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_missing_sweep_blocks_even_with_no_bugs_yet | A missing session SUMMARY blocks the gate with no findings | COVERED | kads-train/tests/terra_gate.rs::test_missing_sweep_blocks_even_with_no_bugs_yet (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_new_running_sweep_invalidates_old_summary | A `running` marker overrides an older summary | COVERED | kads-train/tests/terra_gate.rs::test_new_running_sweep_invalidates_old_summary (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_failed_sweep_does_not_satisfy_gate | `sweep_run` rc 1 without a summary keeps the gate blocked | COVERED | kads-train/tests/terra_gate.rs::test_failed_sweep_does_not_satisfy_gate (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_completed_sweep_releases_gate_when_no_findings | A completed sweep releases the gate | COVERED | kads-train/tests/terra_gate.rs::test_completed_sweep_releases_gate_when_no_findings (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_gate_includes_all_required_fixes_past_old_batch_limit | `select_candidates` keeps all 3 required fixes past `MAX_MERGES` (2) | COVERED | kads-train/tests/terra_gate.rs::test_gate_includes_all_required_fixes_past_old_batch_limit (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_priority_fixes_cannot_be_cut_behind_features | Required fixes come first when the batch limit is 1 | COVERED | kads-train/tests/terra_gate.rs::test_priority_fixes_cannot_be_cut_behind_features (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_missing_or_old_accepted_candidate_is_refused | A required fix absent or at a different commit raises | COVERED | kads-train/tests/terra_gate.rs::test_missing_or_old_accepted_candidate_is_refused (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_reverted_or_excluded_fix_cannot_be_promoted | `merged_gate` refuses promotion without the required branch or with it excluded | COVERED | kads-train/tests/terra_gate.rs::test_reverted_or_excluded_fix_cannot_be_promoted (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_deepseek_and_claude_get_terra_at_priority_one | During the campaign DeepSeek and Claude lanes get the Terra finding as priority 1 | COVERED | `kads-dispatch/tests/gates.rs::prefer_policy_filters_non_exempt_lane` (a non-exempt lane takes only `unit.terra or unit.ci` units). Not asserted: forced priority 1, and the importer never sets `data.terra` (unverified end to end) |
| test_local_and_luna_do_not_take_ordinary_work | Qwen (local) and Luna engines get no ordinary job during the campaign | NOT-APPLICABLE | Engine-name rule of the legacy Qwen/Luna loops; Luna fix is already blocked by policy `luna-fix-off` (examples/zene/policy.toml:80-86, generic block test `gates.rs::policy_holds`), Qwen is legacy |
| test_reworks_precede_new_findings_and_stay_on_their_lane | A rework is chosen before new findings and only by its own lane | COVERED | `kads-dispatch/tests/engine.rs::rework_first` and `::unit_held_by_other_lane_is_not_taken_but_orphan_rework_is` |
| test_claimed_findings_are_not_dispatched_twice | A finding already claimed is not dispatched again | COVERED | `kads-dispatch/tests/engine.rs::claim_conflict_when_candidate_taken_this_tick` |
| test_terra_qa_keeps_its_claude_lane_open | A lane with a Terra unit pending QA takes no new Terra finding | COVERED | Covered by `kads-dispatch/tests/engine.rs::a_lane_with_holds_slot_in_review_takes_no_new_work_while_its_unit_is_in_qa`. Was: `kads-dispatch/src/engine.rs:463-480` (gate_max_open counts units in review when `holds_slot_in_review`, D-01); tests cover slot_group only (`engine.rs::incident_group_slot_held_when_configured`). Proposed `kads-dispatch/tests/engine.rs::a_lane_with_holds_slot_in_review_takes_no_new_work_while_its_unit_is_in_qa` |
| test_normal_and_feature_reworks_are_left_queued | A non-Terra rework or feature rework file is left untouched while a Terra finding is dispatched | COVERED | Covered by `kads-dispatch/tests/gates.rs::prefer_policy_leaves_non_terra_reworks_queued`. Was: The prefer filter applies to every class including own reworks (`engine.rs:1159`); the test uses queued units only. Proposed `kads-dispatch/tests/gates.rs::prefer_policy_leaves_non_terra_reworks_queued` |
| test_only_terra_companions_are_in_priority_jobs | A rework batch keeps only Terra companions | GAP | Batching is not built (F-088 DEFERRED; `batch_of` is display-only in records.rs); grep `batch` in kads-dispatch/src and kads-job/src: no dispatch use |
| test_sync_requests_one_graceful_reload_at_activation | At activation `sync` writes STOP-FIX/STOP-QA once | NOT-APPLICABLE | STOP files replaced by the SQLite control table (D-12); config hot reload is `kads reload`/watch (D-10) |
| test_ordinary_integration_selector_is_not_called_during_terra_campaign | The ordinary integration job selector is not consulted during the campaign | COVERED | Covered by `kads-dispatch/tests/gates.rs::prefer_policy_filters_integration_units_too`. Was: The prefer filter covers integration-kind units too (`engine.rs:1135` `lane.kind.accepts` then `1159`); no test with an Integration unit. Proposed `kads-dispatch/tests/gates.rs::prefer_policy_filters_integration_units_too` |
| test_claude_feature_selector_is_repurposed_to_terra | The Claude feature lane takes the Terra finding instead of feature work during the campaign | COVERED | `kads-dispatch/tests/gates.rs::prefer_policy_filters_non_exempt_lane` (non-exempt lanes refuse non-Terra units). Lane flag `terra_downtime` is the exemption |
| test_deepseek_feature_slots_become_bug_slots_only_after_activation | DeepSeek feature session slots turn into bug slots only once Terra priority is active | NOT-APPLICABLE | `slot_range` over MULTI-SESSION.json is OpenCode slot-index mechanics; KADS has static `slots_by_kind` (`gates.rs::model_slots_by_kind_refuses_a_kind_with_limit_zero`) plus the dynamic `prefer` policy (D-14) |
| test_force_and_no_cohort_wait_cannot_bypass_terra_gate | `merge_train.run(force, no_cohort_wait)` still postpones with "Terra priority" and runs no git | COVERED | kads-train/tests/terra_gate.rs::test_force_and_no_cohort_wait_cannot_bypass_terra_gate (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_new_finding_before_promotion_blocks_the_train | A finding that appears before promotion makes `merged_gate` refuse | COVERED | kads-train/tests/terra_gate.rs::test_new_finding_before_promotion_blocks_the_train (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_sweep_exception_records_failure | An exception in a sweep records a failed marker and keeps the gate blocked | COVERED | kads-train/tests/terra_gate.rs::test_sweep_exception_records_failure (D-57 sweep gate; ported with the same inputs and expectations; git answered by a table, as in the Python mock) |
| test_batch_companions_are_claimed_before_another_dispatch | Companions of a batched rework are added to the claimed set before the next dispatch | GAP | Batching not built (F-088 DEFERRED) |

### PORT and GAP index for this chunk
- [unmatched] test_packet_lifecycle.py::all 8 tests -> missing: immutable hash-keyed packet store, archive recovery, StalePacket/PacketEvidenceError hold (packet preparation is external; CUTOVER P-3) ; grep: packet_hash, freeze_packet, StalePacket, PacketEvidence, task-packet
- [COVERED] test_parallel_workers.py::test_cloud_and_local_caps_independent -> kads-dispatch/tests/gates.rs::a_full_model_does_not_block_a_lane_on_another_model
- [COVERED] test_parallel_workers.py::test_reduced_cap_does_not_cancel_existing_sessions -> kads-dispatch/tests/gates.rs::a_model_over_its_slots_refuses_new_starts_and_cancels_nothing
- [GAP] test_priority_recovery.py::test_grant_cannot_follow_an_alias_to_a_different_target -> missing: exact-pair integration grant record (and the wiring that sets `extra_integration`; test_exact_pair_gets_one_more_attempt is COVERED only for the arithmetic) ; grep: priority_recovery, extra_integr, recovery/accepted
- [COVERED] test_priority_recovery.py::test_overall_shared_budget_still_applies -> kads-job/tests/ledger.rs::the_extra_integration_grant_never_beats_the_total_work_session_cap
- [GAP] test_priority_recovery.py::test_independent_acceptance_must_match_exact_commit -> missing: accepted_review exact-commit lookup / priority-recovery stage ; grep: accepted_review, priority_recovery
- [GAP] test_priority_recovery.py::test_automatic_recovery_is_idempotent_and_keeps_exclusions -> missing: automatic integration-job recovery (F-183 DEFERRED) ; grep: priority_recovery, integration_jobs, recover
- [GAP] test_priority_recovery.py::test_integration_brief_reports_actual_branch_and_accepted_source -> missing: integration brief (F-182/F-183 DEFERRED) ; grep: integration in kads-job/src
- [GAP] test_priority_recovery.py::test_broad_reversal_cannot_be_presented_as_fix_specific_proof -> missing: negctl proof_base/proof scope note ; grep: proof_base, valid_proof, MECHANICAL PROOF
- [GAP] test_priority_recovery.py::test_exact_target_proof_still_requires_content_validation -> missing: proof-directory content validation ; grep: proof_dir, valid_proof
- [GAP] test_prompt_context.py::test_stamp_is_idempotent_and_keeps_prompt -> missing: owner-context stamp ; grep: owner_context, long-term maintainer, stamp(
- [GAP] test_prompt_context.py::test_luna_wrapper_stamps_the_actual_codex_dispatch -> missing: owner-context in codex dispatch ; grep: same
- [GAP] test_prompt_context.py::test_duet_codex_adapter_stamps_the_prompt_before_streaming -> missing: owner-context in duet codex adapter ; grep: same
- [GAP] test_prompt_context.py::test_opencode_harness_stamps_before_provider_dispatch -> missing: owner-context in opencode harness ; grep: same
- [GAP] test_queue_categories.py::test_category_is_before_ordinary_p0_without_reordering_other_work -> missing: category ordering term (D-15 has none) ; grep: category, owner_difficulty
- [GAP] test_queue_categories.py::test_difficulty_three_is_preserved_and_routes_at_highest_percentile -> missing: owner-assigned difficulty + validation ; grep: owner_difficulty, owner-assigned, difficulty_score
- [GAP] test_queue_categories.py::test_owner_difficulty_does_not_skip_preparation_or_dependencies -> missing: preparation status for category units ; grep: category, awaiting-preparation
- [GAP] test_queue_categories.py::test_legacy_specs_keep_their_existing_hash -> missing: spec hash ; grep: spec_hash
- [GAP] test_queue_categories.py::test_real_queue_rebuild_keeps_rune_first_and_does_not_fabricate_clef_rank -> missing: category bypass and owner difficulty in import/queue rebuild ; grep: category, owner_difficulty
- [COVERED] test_review_diversity.py::test_unknown_is_never_the_same_family -> kads-dispatch/tests/gates.rs::py_test_unknown_is_never_the_same_family
- [COVERED] test_review_diversity.py::test_off_by_default -> kads-dispatch/tests/gates.rs::py_test_off_by_default
- [GAP] test_review_diversity.py::test_audit_counts_pairs_and_outcomes -> missing: same/cross-family accept/rework audit ; grep: same_family, cross.family, reviewer_model in kads-stages/kads-cli/kads-ui
- [unmatched] test_review_sweep.py::parse_verdict (residue) -> kads-job/review.rs:60-72 -> proposed kads-job/tests/review.rs::parse_ignores_a_trailing_non_verdict_block_and_a_non_string_verdict
- [unmatched] test_review_sweep.py::TEST_TRIVIAL -> missing: can't-fail assertion detection (QVERIFY(true), assert True ...) ; grep: QVERIFY(true, cannot fail, trivial
- [unmatched] test_review_sweep.py::negctl helpers -> missing: report test-name extraction and ctest-name-to-binary map ; grep: CTestTestfile, ctest -R, report_tests, test_executables, add_test
- [unmatched] test_review_sweep.py::verify_qa_fix binary / trivial-assert -> missing: refusal of binary files and can't-fail assertions in a QA fix ; grep: binary, cannot fail, trivial in kads-job/src
- [unmatched] test_scope_guard.py::all 7 tests -> missing: scope guard (F-141 DEFERRED) and the submit_check scope row ; grep: scope_guard, out_of_scope, finding_files, max_product_lines, stays inside
- [unmatched] test_stuck_detector.py::all 11 tests -> missing: log-content loop detection (repeat, cycle, error-loop), Watch, stop/log action ; grep: repeat, ping-pong, error-loop, same line, identical line, stuck
- [unmatched] test_submit_check.py::all 4 tests -> missing: diff-hunk parsing, realtime-context, POSIX-absolute and GUI-drive submit checks (F-134 PARTIAL) ; grep: RT_CONTEXT, RT_BAD, POSIX_ABS, GUI_DRIVE, added_by_file, realtime
- [GAP] test_terra_priority.py::test_blocked_or_exhausted_bug_still_blocks_train (partial: gate half COVERED by kads-train/tests/terra_gate.rs) -> missing: dispatch-side refusal of an unrunnable Terra bug (`ledger.runnable` in next_job) ; grep: runnable, exhausted
- [unmatched] test_terra_priority.py::test_only_terra_companions_are_in_priority_jobs, test_batch_companions_are_claimed_before_another_dispatch -> missing: same-file batching of companions (F-088 DEFERRED) ; grep: batch in kads-dispatch/src, kads-job/src
- [COVERED] test_terra_priority.py::test_terra_qa_keeps_its_claude_lane_open -> kads-dispatch/tests/engine.rs::a_lane_with_holds_slot_in_review_takes_no_new_work_while_its_unit_is_in_qa
- [COVERED] test_terra_priority.py::test_normal_and_feature_reworks_are_left_queued -> kads-dispatch/tests/gates.rs::prefer_policy_leaves_non_terra_reworks_queued
- [COVERED] test_terra_priority.py::test_ordinary_integration_selector_is_not_called_during_terra_campaign -> kads-dispatch/tests/gates.rs::prefer_policy_filters_integration_units_too
- [COVERED] test_terra_priority.py::test_deepseek_and_claude_get_terra_at_priority_one -> kads-dispatch/tests/gates.rs::prefer_policy_filters_non_exempt_lane (a non-exempt lane takes only unit.terra or unit.ci units). Not asserted: forced priority 1, and the importer never set...


## qwen/test_train_backup.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 7 (defs)
Covers train_backup.py: a snapshot of train records, CI evidence and unmerged repair patches, compressed and secret-scanned, then published append-only to a private git remote. KADS (kads-train/src/backup.rs:1-5) keeps only a local four-file JSON snapshot (trains, members, accepted, last 1000 events), secret-scans it, deletes it on any finding, and pushes nothing (DESIGN section 9, line 159). Evidence logs, repair patches, CI status, automation copy and the git publish step have no KADS counterpart.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_snapshot_pins_source_failure_evidence_and_unmerged_repair_patch | Snapshot holds the promoted sha, CI status, a patch for the unmerged repair, only this train's bar log, a copy of the automation, no provider files, no .github | GAP | Partly. The promoted sha and this train's bar log are pinned by kads-train/tests/train_record.rs::test_snapshot_pins_source_and_failure_evidence (different name, so this row stays GAP). Not built: CI status (KADS keeps no CI status in this tree) and the unmerged repair patch (no repair table in kads-store migrations). |
| test_compression_is_reproducible_and_original_bytes_can_be_verified | Evidence is gzip'd with mtime 0, indexed with sha256 of the uncompressed bytes, and round-trips | COVERED | kads-train/tests/train_record.rs::test_compression_is_reproducible_and_original_bytes_can_be_verified. gzip mtime 0, sha256 of the original bytes in evidence-index.json, round trip and a tamper check. Local record only; nothing pushed. |
| test_scan_failure_prevents_git_staging_commit_and_push | A scan failure aborts publish before any git staging, commit or push | COVERED | kads-train/tests/doctor_ci.rs::backup_with_a_planted_secret_is_refused_and_leaves_no_snapshot (refused, error carries no secret text, no snapshot dir left). Git staging/push half is NOT-APPLICABLE: KADS never pushes (backup.rs:4-5) |
| test_unchanged_snapshot_is_identical_despite_poll_timestamp | Rebuilding an unchanged snapshot gives byte-identical files even though the CI poll time changed | NOT-APPLICABLE | Needed so the git publish can be idempotent. KADS writes a new timestamped directory each run (backup.rs:68) and has no git publish. unverified: byte determinism of the JSON files is neither required nor tested |
| test_missing_validation_history_fails_closed | A TRAIN-VERSIONS ledger with no promotion history makes the snapshot fail | COVERED | kads-train/tests/train_record.rs::test_missing_validation_history_fails_closed (no [train.versions], or an empty ledger: refused, nothing written). |
| test_real_scanner_allows_only_proof_hashes_in_repair_records | The real scanner passes a sha256 proof digest in a repair record but still blocks a ghp_ token | COVERED | Covered by `kads-train/tests/doctor_ci.rs::a_sha256_digest_in_a_json_field_is_not_a_finding`. Was: secret_scan blocks ghp_ (doctor_ci.rs::secret_scan_reports_locations_not_secrets) but no test asserts a bare sha256 digest in a JSON field is not a finding; patterns in backup.rs:18-26 do not match bare hex, so it should pass. Propose kads-train/tests/doctor_ci.rs::a_sha256_digest_in_a_json_field_is_not_a_finding |
| test_real_git_publish_is_append_only_and_unchanged_snapshot_is_idempotent | Real git publish to a bare remote is append-only, idempotent when unchanged, never force-pushes | DROPPED | Backup publishing is deliberately local-only: DESIGN.md:159 (CI pushes off by default; "the Python's live timer that pushes despite a stop order is a bug not to reproduce") and backup.rs:4-5 ("Nothing is pushed"); spec/areas/05-merge-train-ci-terra.md:224 notes the 5-minute backup push as a violation of the 2026-10-29 stop |

## qwen/test_train_failure_handoff.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 6 (defs)
Covers merge_train.execute_train and fail(): when rebuilds are exhausted, or an unexpected exception escapes, the latest failure is handed to Sol's persistent session exactly once, and normal failures, successful rebuilds and dry runs hand off nothing. KADS records every verdict once (train.rs:119-141) and only feeds a diagnosis-only doctor after a streak of 2 (doctor.rs note_failure); nothing hands a failed or aborted train to a supervising agent session.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_exhausted_rebuilds_handoff_latest_failure_once | Two RebuildWithout rebuilds then exhaustion: one handoff naming the next train, base, last reason and the bar log | GAP | Partly covered: one handoff of a failed train naming its train, base, reason and bar log is kads-train/tests/handoff.rs::a_failed_train_is_handed_off_once_with_its_reason_and_bar_log. Not covered: KADS has no rebuild-without loop (no RebuildWithout in kads-train/src; a build revert or max_reverts ends in one Failed verdict), so the two rebuilds and the exhaustion path have no counterpart yet |
| test_unexpected_exception_handoffs_once | A RuntimeError inside the train hands off once with the message | COVERED | kads-train/tests/handoff.rs::an_unexpected_error_inside_the_train_hands_off_once_with_its_message (an error inside run_locked is an Aborted verdict; the hand-off is made once and carries the message) |
| test_successful_rebuild_does_not_report_failure | A train that succeeds after a rebuild reports no failure | COVERED | Covered by `kads-train/tests/train.rs::a_promoted_train_after_a_revert_leaves_no_doctor_streak`. Was: train.rs:728-729 clears the doctor streak on Promoted; kads-train/tests/train.rs::broken_build_reverts_last_merge shows Promoted after a revert but asserts nothing about the streak. Propose kads-train/tests/train.rs::a_promoted_train_after_a_revert_leaves_no_doctor_streak |
| test_normal_failure_is_not_reported_twice | A failure already reported inside run() is not reported again by the wrapper | NOT-APPLICABLE | Python has two reporting layers (inner fail() and the execute_train wrapper). KADS returns one TrainVerdict and settles the doctor once (train.rs:119-141) |
| test_failed_dry_run_does_not_queue_repair | A dry run that errors queues nothing | COVERED | Covered by `kads-train/tests/train.rs::a_dry_run_that_errors_never_extends_the_doctor_streak`. Was: train.rs:136 skips settle_doctor for dry runs; kads-train/tests/train.rs::dry_run_forecasts_without_touching_git_or_state covers only a successful dry run. Propose kads-train/tests/train.rs::a_dry_run_that_errors_never_extends_the_doctor_streak |
| test_failure_uses_enabled_sol_handoff | fail() calls train_sol.note_failure when Sol is enabled | COVERED | kads-train/tests/handoff.rs::a_failed_train_is_handed_off_once_with_its_reason_and_bar_log (handoff on: one train-watch unit at the configured step, and no doctor streak); ::with_the_handoff_off_the_doctor_ladder_takes_the_failure_and_no_unit_is_made (off: the doctor streak, no unit) |

## qwen/test_train_sol_prompt.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 1 (def)
Covers train_sol.brief: the persistent Sol session is told (owner update 2026-11-05) that it may edit, build and submit repairs, gets a repair/targets answer shape and the build parallelism and CMake flags read from the build cache.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_persistent_session_is_authorized_to_edit_build_and_submit_repairs | Brief drops "may build nothing here", includes OWNER UPDATE 2026-11-05, "repair", "targets", -j12 and -DWANT_WASM=ON from CMakeCache | COVERED | kads-train/tests/handoff.rs::the_persistent_session_is_authorized_to_edit_build_and_submit_repairs: the failure hand-off's unit rendered by the instance's train-supervise dispatcher (instances/zene/prompts/train-supervise-brief.md, then train-sol-unblocker.md). Caveat, not part of this row: the prompt grants repair authority that the sol-train agent does not have (sandbox read-only-scan, tools without an edit or build action) and [repair] enabled = false in instances/zene/repo.toml |

## qwen/test_train_sol_repairs.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 21 (defs)
Covers train_sol.py: Sol's verified repair commits (queue_repair, verify_repair, apply_repairs, promoted_repairs, supersession), structured ctest checks that must match at least one test, rebuilding before testing, session continuity, and exclusions routed as port jobs. KADS has no repair queue at all: the supervise role is non-editing and the train has no apply-repairs step (grep: repair, supersede, apply_repairs, cherry-pick in kads-train/src and kads-job/src found nothing). Only the exclusion to port-job path exists (via the doctor).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_verified_repair_is_preserved_and_queued | A verified repair is committed on top of the failed head, recorded pending with base and source head, tree left clean | COVERED | D-58 port: kads-train/tests/repair.rs::verified_repair_is_preserved_and_queued |
| test_next_train_gets_only_repair_not_failed_candidate | The next train applies the repair commit, not the failed candidate's features | COVERED | D-58 port: kads-train/tests/repair.rs::next_train_gets_only_repair_not_failed_candidate. Applies via repair::apply on a fresh branch (the train calls the same step) |
| test_failed_verification_does_not_queue_and_keeps_work | A repair that fails verification is not queued, work stays in the tree | COVERED | D-58 port: kads-train/tests/repair.rs::failed_verification_does_not_queue_and_keeps_work. Failure is a fake runner exit 1 at the first gate, not a raised mock |
| test_source_change_requires_targeted_ctest | A source-file repair with no targeted ctest check is refused | COVERED | D-58 port: kads-train/tests/repair.rs::source_change_requires_targeted_ctest |
| test_zero_test_matches_are_an_error | The ctest check command uses --no-tests=error, cwd build/tests, -j1 | COVERED | D-58 port: kads-train/tests/repair.rs::zero_test_matches_are_an_error. ctest argv from repair::ctest_command, the same argv verify runs |
| test_command_is_structured_and_cannot_be_shell_text | A model-supplied check of kind shell/gate or empty regex is rejected | COVERED | D-58 port: kads-train/tests/repair.rs::command_is_structured_and_cannot_be_shell_text |
| test_existing_declarations_supported_but_gate_rules_not_rewritten | A repair may add upstream-modification declarations but touching gate rules is refused ("gate enforcement") | COVERED | D-58 port: kads-train/tests/repair.rs::existing_declarations_supported_but_gate_rules_not_rewritten |
| test_conflicting_repair_aborts_cleanly_and_is_retained | A repair that conflicts on the next train aborts the apply, tree clean, repair stays pending | COVERED | D-58 port: kads-train/tests/repair.rs::conflicting_repair_aborts_cleanly_and_is_retained. Error text names "preserved"; the train turns it into an aborted attempt (train.rs step 8a) |
| test_promoted_repair_is_not_applied_again | After promotion the repair is marked promoted and never re-applied | COVERED | D-58 port: kads-train/tests/repair.rs::promoted_repair_is_not_applied_again. mark_promoted takes the applied ids; Python marked every pending row on the base |
| test_wrong_base_does_not_apply_old_repair | A repair recorded for another base is not applied | COVERED | D-58 port: kads-train/tests/repair.rs::wrong_base_does_not_apply_old_repair. Other base commit given directly, not a mocked git |
| test_repair_after_failed_check_includes_all_corrections | A second queue after a failed check includes every correction, based on the source head | COVERED | D-58 port: kads-train/tests/repair.rs::repair_after_failed_check_includes_all_corrections |
| test_same_model_effort_and_session_are_preserved | codex_cmd keeps thread id, gpt-6.1-sol, medium effort, compact limit 254000 | NOT-APPLICABLE | Python command-line constants for one codex invocation. KADS takes model/effort from providers/agents TOML; the nearest persistent-session behaviour is kads-job/tests/supervise.rs::compaction_replaces_a_session_that_exceeds_the_token_budget. Note: CodexAdapter is not resumable (kads-adapters/tests/adapters.rs::codex_resume_request_returns_not_resumable), so a resumed Sol thread is not possible there |
| test_checkout_preserves_existing_repair_tree | A new repair checkout leaves an earlier unfinished repair tree untouched | COVERED | D-58 port: kads-train/tests/repair.rs::checkout_preserves_existing_repair_tree. git worktree add only; Python also seeded submodules (not ported) |
| test_source_verification_rebuilds_before_running_ctest | Source verification runs submodule/prep, cmake --build with the named targets at -j12, then ctest | COVERED | D-58 port: kads-train/tests/repair.rs::source_verification_rebuilds_before_running_ctest. Command order gate, gate, cmake -j12, ctest asserted on a fake runner |
| test_failed_build_does_not_run_stale_test_binary | A failed build stops before ctest | COVERED | D-58 port: kads-train/tests/repair.rs::failed_build_does_not_run_stale_test_binary |
| test_actual_zero_test_ctest_is_rejected | Real ctest with a regex matching nothing exits non-zero | COVERED | D-58 port: kads-train/tests/repair.rs::actual_zero_test_ctest_is_rejected. Real ctest (installed at /usr/bin/ctest) |
| test_handle_commits_verified_model_edits_and_restarts_train | handle() commits the model's verified edits, queues the repair, and starts the train service | GAP | D-58 partial: queue, verify and apply exist (kads-train/src/repair.rs). The Sol job handler (brief, model session, JSON parse, systemctl restart) is not ported; the lane does no model calls |
| test_failed_verification_returns_to_same_session_for_correction | A failed verification is fed back into the same session and a corrected repair is queued | GAP | D-58 partial: a failed queue keeps its work and a corrected queue includes it (repair.rs queue; repair.rs tests). The same-session model loop is not ported |
| test_conflicting_pending_repair_can_be_replaced_without_deleting_history | A repair with supersedes=[id] marks the old one superseded and keeps its branch | COVERED | D-58 port: kads-train/tests/repair.rs::conflicting_pending_repair_can_be_replaced_without_deleting_history |
| test_invalid_supersession_never_replaces_existing_repair | Superseding an unknown or non-pending id is refused, file unchanged | COVERED | D-58 port: kads-train/tests/repair.rs::invalid_supersession_never_replaces_existing_repair. Also asserts HEAD unchanged: refused before any commit (Python committed first) |
| test_exclusions_use_the_accepted_cluster_for_custom_branch_names | An excluded branch with a custom name is ported under its accepted cluster | COVERED | kads-train/tests/doctor_ci.rs::apply_diagnosis_queues_a_port_and_marks_the_original (unit found by its branch field, port unit carries original/source_branch, original goes PortPending, unknown branch changes nothing); doctor.rs:231-239 maps branch to unit without name patterns |

## qwen/test_train_versions.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 6 (defs)
Covers train_versions.py: the append-only TRAIN-VERSIONS ledger that gives each promoted train a display version (repairs bump the revision, feature delivery starts the next train and resets it), is idempotent, refuses relabelling or skipping a base, and gives no version to an unpromoted or wrong-sha train. DESIGN section 9 (line 159) says versioning is preserved, but train.rs:9-10 states "no version ledger" and no code in crates has it.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_repairs_advance_revision_only | A CI-bug fix train moves 0.4.21.1 to 0.4.21.2-alpha, kind maintenance | COVERED | kads-train/tests/versions.rs::test_repairs_advance_revision_only (ledger in kv `train.versions`, kads-train/src/versions.rs; promotion hook in train.rs). |
| test_feature_delivery_starts_next_train_and_resets_revision | A Q050- feature starts 0.4.22.0-alpha with feature_items | COVERED | kads-train/tests/versions.rs::test_feature_delivery_starts_next_train_and_resets_revision. |
| test_manual_feature_lanes_are_counted | A feat/050-L02 branch counts as a feature train (label 22.0) | COVERED | kads-train/tests/versions.rs::test_manual_feature_lanes_are_counted. |
| test_repeated_promotion_is_idempotent | Promoting the same train/sha twice returns the same row, history length 2 | COVERED | kads-train/tests/versions.rs::test_repeated_promotion_is_idempotent. |
| test_cannot_relabel_existing_commit_or_skip_a_promoted_base | A changed sha or a missing base raises and leaves the ledger untouched | COVERED | kads-train/tests/versions.rs::test_cannot_relabel_existing_commit_or_skip_a_promoted_base. |
| test_unpromoted_or_wrong_sha_has_no_version | current() raises for an unpromoted train or a different sha | COVERED | kads-train/tests/versions.rs::test_unpromoted_or_wrong_sha_has_no_version. |

## qwen/test_train_watch_handoff.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 4 (defs)
Covers train_watch.main: a systemd merge-train service that failed without writing a verdict is detected from service state, pinged, and handed to Sol once (not when already reported, already seen, or in dry run). KADS runs the train in-process on the supervisor thread (kads-cli/src/supervisor.rs:520-545) and records every outcome as a train row plus event, so service-state polling and WATCH.json dedupe do not exist. The missing handoff itself is tracked in test_train_failure_handoff.py.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_unreported_service_failure_reaches_sol | A failed service with no NOT PROMOTED line newer than its start queues note_failure naming the next train and merge-train.log | NOT-APPLICABLE | systemd Result/ExecMainStatus polling and log-time comparison are Python mechanics; area 05 "What may be simplified" (spec/areas/05-merge-train-ci-terra.md:257-262: one supervisor loop, structured events instead of log parsing). KADS records aborts directly (train.rs:843-866). Handoff gap: see test_train_failure_handoff.py |
| test_reported_failure_is_not_queued_twice | A failure already reported in the log is not queued again | NOT-APPLICABLE | Dedupe against log timestamps; KADS writes one verdict row per attempt |
| test_seen_run_is_not_queued_twice | A run id already in WATCH.json is not queued again | NOT-APPLICABLE | WATCH.json state file and systemd monotonic timestamps; no KADS equivalent needed (control/kv state, D-12) |
| test_dry_run_does_not_queue_sol | Watch in dry mode queues nothing | NOT-APPLICABLE | No watcher process; train dry-run skips doctor bookkeeping (train.rs:136) |

## qwen/test_train_watch_postponed.py
Priority area: train-watch/handoff/repairs/versions/backup
Tests: 8 (defs; the 3 PostponedStreakTests tests are inherited and re-run by RepeatBlockTests under pytest; note unittest.main() sits before RepeatBlockTests, so a direct script run skips that class)
Covers train_watch.postponed_streak (a train postponed for hours pings the owner once per streak), repeat_block_streak (same NOT PROMOTED reason across trains), and Sol's postponed job (note_postponement, handle_postponed). KADS returns Postponed verdicts with a reason and a clearing condition (train.rs:161-241, shown by `kads why --train`) but computes no postponement streak, sends no 6 h owner alert and has no postponed supervisor job. Its doctor streak does ignore postponements and normalise failure signatures.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_streak_starts_at_the_first_postponement_after_the_last_real_run | Streak start = first postponement after the last promotion; newest reason reported | COVERED | kads-train/tests/handoff.rs::streak_starts_at_the_first_postponement_after_the_last_real_run. Postponed and not-due attempts are Train events with `train_verdict` (train.rs record_attempt), since trains rows hold real runs only; the streak is kads-train/src/watch.rs postponement_streak |
| test_no_streak_after_a_real_run | A non-postponement line after a postponement ends the streak | COVERED | kads-train/tests/handoff.rs::no_streak_after_a_real_run (a later real run, a trains row, ends it) |
| test_nothing_to_merge_ends_a_streak | A "no train due" line ends the streak | COVERED | kads-train/tests/handoff.rs::nothing_to_merge_ends_a_streak (a not_due attempt ends it) |
| test_note_postponement_queues_a_postponed_job_for_the_next_train | Sol receives a postponed job for the next train with the hours | COVERED | kads-train/tests/handoff.rs::a_postponed_train_past_the_threshold_is_told_once_and_its_next_train_handed_off (watch tick: one owner notice, one postponed unit for 050/m0-train-28 with its hours in data.why, and no repeat) |
| test_note_failure_still_ignores_postponements | A failure reason containing "postponed" queues nothing | COVERED | kads-train/tests/doctor_ci.rs::streak_two_triggers_request_postponed_does_not_count_promotion_clears (a postponed reason is ignored and leaves the streak at one); doctor.rs:68 |
| test_a_postponed_job_is_answered_without_a_train_checkout | Sol answers a postponed job with owner_decision and the owner gets a "Needs you" notice, no checkout | GAP | Partly built, not covered: the postponed brief renders (kads-train/tests/handoff.rs::a_postponed_hand_off_renders_the_postponed_brief), and a non-empty owner_decision in a supervise answer sends a "Needs you" notice (kads-job/src/agent_run/supervise.rs, run_supervised). No test runs a supervise session on a postponed unit, and "answered without a train checkout" is not asserted |
| test_same_reason_with_different_hashes_counts_as_a_streak | Repeated NOT PROMOTED with the same reason but different hashes/trains counts 3 | COVERED | kads-train/tests/doctor_ci.rs::signature_strips_shas_numbers_and_paths plus streak_two_triggers_request_postponed_does_not_count_promotion_clears (abc1234 and def5678 form one streak). Caveat: the Rust consumer is the doctor (threshold 2), not an owner alert; the count value 3 is not asserted |
| test_a_different_reason_or_a_promotion_ends_it | A different reason or a promotion in between ends the streak | COVERED | kads-train/tests/doctor_ci.rs::a_different_signature_restarts_the_streak and ...promotion_clears (note_promoted deletes the streak) |

## qwen/test_usage_cache.py
Priority area: account-failover
Tests: 7 (defs)
Covers claude_accounts.read_usage/refresh: a shared 5-minute file cache over the Anthropic OAuth usage endpoint, honouring 429 Retry-After (floor 300 s), refusing stale readings, preserving measurement time, and surfacing auth errors. KADS has no built-in OAuth or HTTP probe by design (D-04): usage arrives as samples from command, file or session-log probes and is stored per account and window.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_two_consumers_share_one_request | Two reads inside the window make one HTTP fetch | DROPPED | DECISIONS D-04 (no OAuth/HTTP probe, it would read an access token). Consumers share by construction: samples live in the store (kads-quota/tests/quota.rs::quota_view_loads_from_store) |
| test_429_reuses_recent_observation_and_honors_retry | On 429 a recent reading is reused and retry_at = now + max(300, Retry-After) | DROPPED | D-04. kads-quota/src/probe.rs:291 should_poll has a retry_at gate, but grep shows no caller passes one |
| test_stale_usage_does_not_allow_guard_to_continue | A reading older than 600 s after a failed refresh is an error, no hammering | COVERED | kads-quota/tests/quota.rs::missing_sample_is_stale_unless_assume_ok (Admit::Stale) and kads-dispatch/tests/gates.rs::stale_sample_blocks_at_quota_window (lane refused with "7200s old"). Threshold is config, not the fixed 600 s |
| test_refresh_preserves_measurement_time | refresh() stores the cached reading with its original checked_at and does not fetch | COVERED | kads-quota/tests/quota.rs::parse_probe_json_both_shapes (legacy shape: observed_at is checked_at, never now) |
| test_readings_are_shared_for_five_minutes | Age 299 s reuses the cache, age 300 s refetches | COVERED | kads-quota/tests/quota.rs::should_poll_cases (poll_s 300). Caveat: boundary differs (Rust: exactly poll_s old does not repoll; Python refetches at 300), and no kads-cli caller of should_poll was found: unverified how often the supervisor probes |
| test_zero_retry_after_still_waits_five_minutes | Retry-After 0 still gives a 300 s retry floor | DROPPED | D-04 (no HTTP 429 handling in KADS) |
| test_auth_failures_are_not_hidden | HTTP 401 propagates rather than being hidden | DROPPED | D-04 (no HTTP probe). Probe failures are returned as errors (quota.rs::file_probe_missing_file_is_error) |

## duet/test_duet.py
Priority area: other:duet
Tests: 19 (defs; two are parametrized: 4 quota messages and 2 provider-resting cases)
Offline tests of the duet: a scripted fake adapter drives lead plan, worker packets, lead review and lead final in a throwaway git repo, plus OpenCode/DeepSeek-harness adapter limit handling, pairing resolution, Haiku tier pricing, the quiet-run helper and the lead prompt testing rules. KADS has the loop in kads-job/src/duet.rs with six hermetic tests (kads-job/tests/duet.rs); several behaviours are implemented but untested, and the fresh-lead digest, tier pricing, quiet-run and prompt testing rules are absent.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_deepseek_profile_pins_the_tested_provider | run_opencode passes DUET_DSH_PROVIDER=opencode-go to the stream | NOT-APPLICABLE | Python DSH bridge env (opencode_free module); KADS selects provider by providers.toml/agents config. unverified: no D-id records this |
| test_pinned_provider_is_applied_inside_harness_bridge | The embedded _OPENCODE script restricts provider weights to the pinned one | NOT-APPLICABLE | Same: exec of an embedded Python script against opencode_free.dsh_provider_weights |
| test_opencode_quota_is_a_limit_not_an_empty_reply | Four quota messages (insufficient_balance, GoUsageLimitError, FreeUsageLimitError, "Provider usage limit:") with rc 101 give a limit (rc 2), not transient | COVERED | kads-adapters/tests/adapters.rs::opencode_limit_regex_only_when_rc_nonzero and opencode_run_limit_text_with_rc_zero_is_not_a_limit; impl opencode.rs:80-90,182. Caveat: tests assert insufficient_balance, coding_plan_exhausted and "OpenCode Go usage limit reached" only |
| test_opencode_transport_error_stays_transient | A "503 temporarily unavailable" failure is transient, not a limit | COVERED | kads-adapters/tests/adapters.rs::opencode_transient_as_in_claude (limit vs transient split). Caveat: transient_re (kads-adapters/src/lib.rs:79) lists overloaded, 529, ECONNRESET, ETIMEDOUT, socket hang up, not 503 |
| test_successful_opencode_reply_can_discuss_quota_errors | rc 0 reply that mentions insufficient_balance is not a limit | COVERED | kads-adapters/tests/adapters.rs::opencode_run_limit_text_with_rc_zero_is_not_a_limit |
| test_duet_does_not_launch_a_resting_deepseek_provider | A resting DeepSeek provider is not launched (exit 103, no model call), also for a session pinned to a resting provider | COVERED | kads-dispatch/tests/gates.rs::rests_and_retirement_hold_the_lane (provider and model rests hold the lane, expired rest does not). The in-bridge, session-pinned facet is Python mechanics |
| test_full_loop_writes_report_summary_and_session | Plan, two worker packets, reviews, final report; summary counts; lead resumes, workers fresh; review prompt carries diff and handoff; one ledger line | COVERED | kads-job/tests/duet.rs::two_packets_then_report (roles order, summary.json fields, usage sums, lead resume, fresh workers, out.md, commit count). Not asserted: review prompt contents (see PORT sub-check), session_out file and runs.jsonl ledger (Python-only files) |
| test_review_packets_go_first_and_keep_queue_false_drops_the_plan | A review's new packets run first; keep_queue false drops the old queue | COVERED | Covered by `kads-job/tests/duet_port.rs::review_packets_run_first_and_keep_queue_false_drops_the_queue`. Was: Implemented in kads-job/src/duet.rs:459-475 (queue.clear, push_front); no test. Propose kads-job/tests/duet.rs::review_packets_run_first_and_keep_queue_false_drops_the_queue |
| test_bad_json_is_retried_once | A non-JSON plan reply is retried once and the valid retry is used | COVERED | Covered by `kads-job/tests/duet_port.rs::a_bad_plan_reply_is_retried_once_and_the_valid_retry_is_used`. Was: duet.rs:605-640 (json_retries); tests/duet.rs::lead_plan_not_json_twice_is_a_driver_error covers only the retry-then-fail path. Propose kads-job/tests/duet.rs::a_bad_plan_reply_is_retried_once_and_the_valid_retry_is_used |
| test_usage_limit_stops_with_exit_2_and_the_limit_line | A worker limit stops the run, outcome usage-limit, limit line surfaced | COVERED | kads-job/tests/duet.rs::worker_limit_after_a_commit_keeps_the_work (Outcome::Limit, summary outcome usage-limit). Exit code 2 and stdout line are Python CLI mechanics |
| test_lead_quota_stops_before_json_retry | A limit on the lead's first call stops before any JSON retry | COVERED | Covered by `kads-job/tests/duet_port.rs::a_lead_limit_stops_before_the_json_retry`. Was: duet.rs:620-625 (accept() before the retry loop); no test with a lead limit. Propose kads-job/tests/duet.rs::a_lead_limit_stops_before_the_json_retry |
| test_cycle_limit | max_cycles stops the loop with a "cycle limit" reason and still reports | COVERED | kads-job/tests/duet.rs::cycle_limit_stops_after_one_packet |
| test_fresh_lead_gets_the_digest | A non-resumable lead's review prompt carries the brief, plan summary and a "fresh session" note | COVERED | kads-job/tests/duet.rs::test_fresh_lead_gets_the_digest (review template digest; duet.rs review()) |
| test_extract_json | Last fenced block wins, bare object in prose is found, no JSON gives None | COVERED | Indirectly via kads-job/tests/duet.rs::two_packets_then_report (PLAN_FENCED with prose before, REVIEW_NEXT bare object after prose) and lead_plan_not_json_twice_is_a_driver_error (no JSON); duet.rs:965 takes the last top-level object. "Last of two fenced blocks" is not asserted |
| test_pairing_resolution | A named pairing resolves lead/worker profiles with effort and cap; inline LEAD+WORKER@effort spec; unknown pairing exits | COVERED | kads-core/src/config/mod.rs::lane_models_resolves_pairing_and_solo and kads-core/src/config/validate.rs::lane_referencing_unknown_pairing_is_an_error. Inline `A+B@max` grammar has no KADS equivalent (pairings are TOML only; unverified: no D-id) |
| test_haiku_tier_pricing | Per-request price uses the over-100K context tier; Opus 1M output tokens cost 20.0 | GAP | kads-adapters/src/lib.rs:54-62 price_usd is flat per token and says "Context-size tiers are not modelled here"; Price (kads-core/src/config/providers.rs:92) has no tier fields. Flat rate maths is covered by adapters.rs::price_usd_charges_cache_writes_at_the_cache_write_rate. grep: tier, long_context in kads-adapters/src found nothing |
| test_quiet_run_keeps_output_small | The quiet-run wrapper prints only the error tail (<10 lines) and writes the full log to 001-build.log in DUET_LOG_DIR | GAP | No quiet-run equivalent; spec/areas/06-duet-adapters-status-ui.md:524,678 marks quiet-run unread. grep: quiet-run, quiet_run, DUET_LOG_DIR over spec and crates found only the area-06 mentions |
| test_exec_interface_reads_pairing_and_resume | The exec wrapper reads HAIKU_MODEL/HAIKU_RESUME/HAIKU_SESSION_OUT, resumes the lead with a "A new round" note and writes the session file | GAP | GAP: The "A new round" note is not implemented (no such text in duet.rs). The resume passthrough is covered by kads-job/tests/duet_port.rs::a_resume_id_goes_to_the_lead_plan_call; the env-var wrapper is NOT-APPLICABLE (Python mechanics). Was: Resume passthrough implemented at kads-job/src/duet.rs:423 (req.resume into the plan call) and the lead session id is returned (SessionResult.session_id, tested in two_packets_then_report), but no test passes a resume id. Propose kads-job/tests/duet.rs::a_resume_id_goes_to_the_lead_plan_call. Env-var interface is Python mechanics (NOT-APPLICABLE); the "A new round" note is not implemented (grep: "new round" in duet.rs found nothing) |
| test_lead_prompts_carry_testing_rules | lead-plan.md and lead-review.md both tell the lead that tests passing with the change reversed are not proof | COVERED | kads-job/tests/duet.rs::test_lead_prompts_carry_testing_rules (instances/zene/prompts/duet-lead-plan.md, duet-lead-review.md) |

### PORT and GAP index for this chunk
- [GAP] qwen/test_train_backup.py::test_snapshot_pins_source_failure_evidence_and_unmerged_repair_patch -> partly: source pin and bar-log evidence in kads-train/tests/train_record.rs::test_snapshot_pins_source_and_failure_evidence; missing: CI status (no CI status store in KADS) and the unmerged repair patch (no repair table)
- [COVERED] qwen/test_train_backup.py::test_compression_is_reproducible_and_original_bytes_can_be_verified -> kads-train/tests/train_record.rs::test_compression_is_reproducible_and_original_bytes_can_be_verified
- [COVERED] qwen/test_train_backup.py::test_missing_validation_history_fails_closed -> kads-train/tests/train_record.rs::test_missing_validation_history_fails_closed
- [COVERED] qwen/test_train_backup.py::test_real_scanner_allows_only_proof_hashes_in_repair_records -> kads-train/tests/doctor_ci.rs::a_sha256_digest_in_a_json_field_is_not_a_finding
- [GAP] qwen/test_train_failure_handoff.py::test_exhausted_rebuilds_handoff_latest_failure_once -> partly: one hand-off naming train, base, reason and bar log (kads-train/tests/handoff.rs::a_failed_train_is_handed_off_once_with_its_reason_and_bar_log); missing: the rebuild-without loop (no RebuildWithout in kads-train/src)
- [COVERED] qwen/test_train_failure_handoff.py::test_unexpected_exception_handoffs_once -> kads-train/tests/handoff.rs::an_unexpected_error_inside_the_train_hands_off_once_with_its_message
- [COVERED] qwen/test_train_failure_handoff.py::test_successful_rebuild_does_not_report_failure -> kads-train/tests/train.rs::a_promoted_train_after_a_revert_leaves_no_doctor_streak
- [COVERED] qwen/test_train_failure_handoff.py::test_failed_dry_run_does_not_queue_repair -> kads-train/tests/train.rs::a_dry_run_that_errors_never_extends_the_doctor_streak
- [COVERED] qwen/test_train_failure_handoff.py::test_failure_uses_enabled_sol_handoff -> kads-train/tests/handoff.rs::a_failed_train_is_handed_off_once_with_its_reason_and_bar_log
- [COVERED] qwen/test_train_sol_prompt.py::test_persistent_session_is_authorized_to_edit_build_and_submit_repairs -> kads-train/tests/handoff.rs::the_persistent_session_is_authorized_to_edit_build_and_submit_repairs (brief text only; the sol-train agent has no edit or build authority, see the row above)
- [COVERED] qwen/test_train_sol_repairs.py::test_verified_repair_is_preserved_and_queued -> kads-train/tests/repair.rs::verified_repair_is_preserved_and_queued
- [COVERED] qwen/test_train_sol_repairs.py::test_next_train_gets_only_repair_not_failed_candidate -> kads-train/tests/repair.rs::next_train_gets_only_repair_not_failed_candidate
- [COVERED] qwen/test_train_sol_repairs.py::test_failed_verification_does_not_queue_and_keeps_work -> kads-train/tests/repair.rs::failed_verification_does_not_queue_and_keeps_work
- [COVERED] qwen/test_train_sol_repairs.py::test_source_change_requires_targeted_ctest -> kads-train/tests/repair.rs::source_change_requires_targeted_ctest
- [COVERED] qwen/test_train_sol_repairs.py::test_zero_test_matches_are_an_error -> kads-train/tests/repair.rs::zero_test_matches_are_an_error
- [COVERED] qwen/test_train_sol_repairs.py::test_command_is_structured_and_cannot_be_shell_text -> kads-train/tests/repair.rs::command_is_structured_and_cannot_be_shell_text
- [COVERED] qwen/test_train_sol_repairs.py::test_existing_declarations_supported_but_gate_rules_not_rewritten -> kads-train/tests/repair.rs::existing_declarations_supported_but_gate_rules_not_rewritten
- [COVERED] qwen/test_train_sol_repairs.py::test_conflicting_repair_aborts_cleanly_and_is_retained -> kads-train/tests/repair.rs::conflicting_repair_aborts_cleanly_and_is_retained
- [COVERED] qwen/test_train_sol_repairs.py::test_promoted_repair_is_not_applied_again -> kads-train/tests/repair.rs::promoted_repair_is_not_applied_again
- [COVERED] qwen/test_train_sol_repairs.py::test_wrong_base_does_not_apply_old_repair -> kads-train/tests/repair.rs::wrong_base_does_not_apply_old_repair
- [COVERED] qwen/test_train_sol_repairs.py::test_repair_after_failed_check_includes_all_corrections -> kads-train/tests/repair.rs::repair_after_failed_check_includes_all_corrections
- [COVERED] qwen/test_train_sol_repairs.py::test_checkout_preserves_existing_repair_tree -> kads-train/tests/repair.rs::checkout_preserves_existing_repair_tree
- [COVERED] qwen/test_train_sol_repairs.py::test_source_verification_rebuilds_before_running_ctest -> kads-train/tests/repair.rs::source_verification_rebuilds_before_running_ctest
- [COVERED] qwen/test_train_sol_repairs.py::test_failed_build_does_not_run_stale_test_binary -> kads-train/tests/repair.rs::failed_build_does_not_run_stale_test_binary
- [COVERED] qwen/test_train_sol_repairs.py::test_actual_zero_test_ctest_is_rejected -> kads-train/tests/repair.rs::actual_zero_test_ctest_is_rejected
- [GAP] qwen/test_train_sol_repairs.py::test_handle_commits_verified_model_edits_and_restarts_train -> missing: Sol job handler that commits and queues a repair ; grep: handle, repair
- [GAP] qwen/test_train_sol_repairs.py::test_failed_verification_returns_to_same_session_for_correction -> missing: repair correction loop in one session ; grep: repair
- [COVERED] qwen/test_train_sol_repairs.py::test_conflicting_pending_repair_can_be_replaced_without_deleting_history -> kads-train/tests/repair.rs::conflicting_pending_repair_can_be_replaced_without_deleting_history
- [COVERED] qwen/test_train_sol_repairs.py::test_invalid_supersession_never_replaces_existing_repair -> kads-train/tests/repair.rs::invalid_supersession_never_replaces_existing_repair
- [COVERED] qwen/test_train_versions.py::test_repairs_advance_revision_only -> kads-train/tests/versions.rs::test_repairs_advance_revision_only
- [COVERED] qwen/test_train_versions.py::test_feature_delivery_starts_next_train_and_resets_revision -> kads-train/tests/versions.rs::test_feature_delivery_starts_next_train_and_resets_revision
- [COVERED] qwen/test_train_versions.py::test_manual_feature_lanes_are_counted -> kads-train/tests/versions.rs::test_manual_feature_lanes_are_counted
- [COVERED] qwen/test_train_versions.py::test_repeated_promotion_is_idempotent -> kads-train/tests/versions.rs::test_repeated_promotion_is_idempotent
- [COVERED] qwen/test_train_versions.py::test_cannot_relabel_existing_commit_or_skip_a_promoted_base -> kads-train/tests/versions.rs::test_cannot_relabel_existing_commit_or_skip_a_promoted_base
- [COVERED] qwen/test_train_versions.py::test_unpromoted_or_wrong_sha_has_no_version -> kads-train/tests/versions.rs::test_unpromoted_or_wrong_sha_has_no_version
- [COVERED] qwen/test_train_watch_postponed.py::test_streak_starts_at_the_first_postponement_after_the_last_real_run -> kads-train/tests/handoff.rs::streak_starts_at_the_first_postponement_after_the_last_real_run
- [COVERED] qwen/test_train_watch_postponed.py::test_no_streak_after_a_real_run -> kads-train/tests/handoff.rs::no_streak_after_a_real_run
- [COVERED] qwen/test_train_watch_postponed.py::test_nothing_to_merge_ends_a_streak -> kads-train/tests/handoff.rs::nothing_to_merge_ends_a_streak
- [COVERED] qwen/test_train_watch_postponed.py::test_note_postponement_queues_a_postponed_job_for_the_next_train -> kads-train/tests/handoff.rs::a_postponed_train_past_the_threshold_is_told_once_and_its_next_train_handed_off
- [GAP] qwen/test_train_watch_postponed.py::test_a_postponed_job_is_answered_without_a_train_checkout -> partly: the postponed brief renders (kads-train/tests/handoff.rs::a_postponed_hand_off_renders_the_postponed_brief); missing: a supervise session run on the postponed unit, the "Needs you" notice from its owner_decision (kads-job/src/agent_run/supervise.rs), and the no-checkout assertion
- [COVERED] duet/test_duet.py::test_review_packets_go_first_and_keep_queue_false_drops_the_plan -> kads-job/tests/duet_port.rs::review_packets_run_first_and_keep_queue_false_drops_the_queue
- [COVERED] duet/test_duet.py::test_bad_json_is_retried_once -> kads-job/tests/duet_port.rs::a_bad_plan_reply_is_retried_once_and_the_valid_retry_is_used
- [COVERED] duet/test_duet.py::test_lead_quota_stops_before_json_retry -> kads-job/tests/duet_port.rs::a_lead_limit_stops_before_the_json_retry
- [GAP] duet/test_duet.py::test_exec_interface_reads_pairing_and_resume -> The "A new round" note is not implemented (no such text in duet.rs). The resume passthrough is covered by kads-job/tests/duet_port.rs::a_resume_id_goes_to_the_lead_plan_call; the env-var wrapper is NOT-APPLICABLE (Python mechanics).
- [COVERED] duet/test_duet.py::test_full_loop_writes_report_summary_and_session -> kads-job/tests/duet.rs::two_packets_then_report (roles order, summary.json fields, usage sums, lead resume, fresh workers, out.md, commit count). Not asserted: review prompt contents (see...
- [COVERED] duet/test_duet.py::test_opencode_quota_is_a_limit_not_an_empty_reply -> kads-adapters/tests/adapters.rs::opencode_limit_regex_only_when_rc_nonzero and opencode_run_limit_text_with_rc_zero_is_not_a_limit; impl opencode.rs:80-90,182. Caveat: tests assert insuff...
- [COVERED] duet/test_duet.py::test_fresh_lead_gets_the_digest -> kads-job/tests/duet.rs::test_fresh_lead_gets_the_digest (review template digest; duet.rs review())
- [GAP] duet/test_duet.py::test_haiku_tier_pricing -> missing: context-tier pricing (lib.rs:55 says not modelled) ; grep: tier, long_context in kads-adapters/src
- [GAP] duet/test_duet.py::test_quiet_run_keeps_output_small -> missing: quiet-run output-bounding helper ; grep: quiet-run, quiet_run, DUET_LOG_DIR
- [COVERED] duet/test_duet.py::test_lead_prompts_carry_testing_rules -> kads-job/tests/duet.rs::test_lead_prompts_carry_testing_rules (instances/zene/prompts/duet-lead-plan.md, duet-lead-review.md)


## qwen/test_workflow.py
Priority area: other:workflow
Tests: 46 (defs)
The workflow regression suite for the issue ledger (session budget, checkpoint and diagnostic gate, holds, port-alias identity), focused integration requests (queue, defer, activate, apply, cohort wait), proof reuse and manifest housekeeping, batching, the workflow report, Luna session capture and resume, and a few controller and merge-train glue checks. KADS has the ledger, diagnostic, hold and port-unit parts (kads-job ledger/diagnose, kads-train port) with good tests. It does not build the integration-job queue, cohort wait, proof reuse, manifest regeneration, batching, the workflow report or Codex/Luna resume (TRACEABILITY F-088, F-129, F-140, F-144, F-182..F-184, F-203, F-222 are DEFERRED). Rust paths below are relative to zene-queue/crates.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_ports_share_identity_and_checkpoint_budget | `-port` aliases map to one issue id; port work shares the checkpoint budget; a diagnostic plan is approved once and a repeated plan is refused | COVERED | kads-job/tests/ledger.rs::port_aliases_share_one_ledger + ::checkpoint_cycle_and_diagnostic_budget + kads-core/src/records.rs::issue_ids. Caveat: records.rs:130-136 strips only ONE `-port\d*` suffix, so the doubled `new-p12-34-port-port` of the Python test would map to `new-p12-34-port`; KADS cannot create a doubled suffix (kads-train/src/port.rs:17-21 builds the id from issue_id) but a legacy imported id could carry one (unverified) |
| test_global_budget_cannot_reset_by_port_model_or_checkpoint | 8 counted sessions across aliases/kinds exhaust the issue and the unit is held as exhausted | COVERED | kads-job/tests/ledger.rs::eight_counted_sessions_exhaust_regardless_of_kind + kads-job/tests/run_fix.rs::exhausted_budget_holds_the_unit_before_any_session (status Exhausted) |
| test_quota_cancelled_attempts_do_not_consume_budget | cancelled (quota/limit) sessions never count; the gate still runs | COVERED | kads-job/tests/ledger.rs::cancelled_sessions_never_count |
| test_build_failure_waits_for_actual_changed_inputs | a blocked-build unit stays blocked when only an unrelated new train lands; it is released only when real build inputs (CMakeCache, config) change | COVERED | kads-train/tests/autopilot.rs::a_new_fix_base_alone_does_not_release_a_build_blocked_on_its_tree (D-66). The stamp is kads-job/src/ledger.rs::build_stamp: the unit tree's HEAD and build/CMakeCache.txt, read from the tree recorded in `blocked_tree`. Not ported: the Python FIX-CMAKE-ARGS file and toolchain stat paths, which are machine paths. A unit with no tree keeps the base-move revive (kads-train/tests/autopilot.rs::a_unit_with_no_tree_keeps_the_base_move_revive). |
| test_source_change_unblocks_while_no_change_does_not | a blocked unit becomes runnable only after a new source commit in its tree | GAP | The build-blocked kind is covered: kads-train/tests/autopilot.rs::a_source_commit_releases_a_build_blocked_unit_and_no_change_does_not (D-66). The Python test uses a blocked-diagnostic unit, and KADS releases a diagnostic block on a timer (F-037, kads-train/src/autopilot.rs retry_blocked_diagnostics), not on a source change. That half stays GAP. |
| test_canonical_claim_prevents_two_aliases_running | a claim on the canonical issue stops its `-port` alias from running at the same time | COVERED | kads-dispatch/tests/engine.rs::test_canonical_claim_prevents_two_aliases_running (U1 running on A, U1-port queued, B free: nothing starts and B's claim_conflict names U1 (lane A); U1-port starts once U1 stops). The rule is kads-dispatch/src/engine.rs `canonical_unit` (strips doubled `-port` suffixes as PY does) and `alias_holder` (D-71). Also kads-dispatch/tests/engine.rs::canonical_unit_strips_every_port_alias_like_py and kads-dispatch/tests/explain.rs::why_names_the_running_alias_that_holds_the_claim. Caveat: the ledger's `kads_core::records::issue_id` still strips one suffix only (used by the ledger, unchanged); PY's `\d` is Unicode, the Rust rule takes ASCII digits |
| test_selector_skips_blocked_job_and_does_other_work | a blocked-build job is skipped and the next queued job is chosen | COVERED | Covered by `kads-dispatch/tests/engine.rs::a_blocked_build_unit_is_skipped_and_the_next_queued_unit_starts`. Was: blocked-build maps to `hold:held` (classic.toml:60) and class_of only picks units waiting at a served step (kads-dispatch/src/engine.rs:1038-1052, position.rs:24). Propose kads-dispatch/tests/engine.rs::a_blocked_build_unit_is_skipped_and_the_next_queued_unit_starts |
| test_build_block_preserves_job_and_round | a build/tree-prep failure writes blocked-build, keeps the round, and records no implementation session | COVERED | Covered by `kads-job/tests/run_fix.rs::a_worktree_failure_holds_blocked_build_keeps_the_round_and_counts_no_session`. Was: kads-job/src/run.rs:205-224 (one retry of ensure_worktree, then ledger::hold BlockedBuild with the base stamp, before any ledger::start). F-120/F-121 are PARTIAL with no test. Propose kads-job/tests/run_fix.rs::a_worktree_failure_holds_blocked_build_keeps_the_round_and_counts_no_session |
| test_diagnostic_must_supply_changed_plan_and_tests | a retry plan without root cause/why/tests is refused and the gate stays at diagnostic | COVERED | kads-job/tests/ledger.rs::plan_validation_rejects_each_short_field (and checkpoint_cycle_and_diagnostic_budget for the unchanged gate) |
| test_diagnostic_uses_read_only_and_preserves_job | the diagnostic session is read-only, keeps the job's notes and round, and approving the plan reopens the gate | COVERED | kads-job/tests/diagnose.rs::the_diagnostic_session_is_read_only + ::a_new_retry_plan_is_approved_and_the_gate_runs_again |
| test_integration_request_is_idempotent_and_pinned | queueing the same accepted patch twice leaves one identical request pinned to the target; no new `-port` identity | COVERED | kads-train/tests/doctor_ci.rs::queue_port_twice_keeps_one_port_unit (one port unit per issue, target_base recorded). Caveat: KADS pins a base ref name, not a commit, and the port unit IS named `<issue>-port` (F-181 PARTIAL); the second queue updates target_base instead of staying byte-identical |
| test_integration_waits_until_validated_target_activated | a deferred integration request is invisible until the validated target is activated, then pinned to it | GAP | No integration queue, defer or activate (F-183 DEFERRED); the port unit is Queued at once (port.rs:48-83). grep: defer, activate, next_job, integration-pending, target_commit |
| test_real_three_way_conflict_only_touches_owned_tree | applying an accepted patch onto a newer train in a separate worktree leaves the conflict only in the owned tree and records allowed files | GAP | Only a merge-tree forecast exists (kads-train/src/train.rs ~537); no apply in an integration worktree (F-182 DEFERRED). grep: integration-evidence, allowed_files, worktree add --detach, apply |
| test_accepted_integrations_do_not_repeat_implementation_diagnosis | an integration request skips the implementation-checkpoint diagnostic; two integration sessions exhaust it | COVERED | kads-job/tests/ledger.rs::integration_request_cap_is_two_plus_one_extra |
| test_manifest_updates_are_deterministic_and_scoped | housekeeping registers new/changed files in fork-sources, upstream-modifications and regenerates all-sources, committing once, idempotent | GAP | F-144, F-145, F-203, F-212 DEFERRED ("nothing regenerates registries"). grep: fork-sources, upstream-modif, all-sources, housekeep |
| test_dirty_work_is_not_committed_by_housekeeping | housekeeping never commits or touches uncommitted work | GAP | No housekeeping exists (same F-144/F-212). grep: housekeep, fork-sources |
| test_proof_reuse_survives_docs_only_commit_but_not_code_changes | a negctl proof is reused after a docs-only commit and invalidated by code, parser or build-input change | GAP | F-140 DEFERRED (proof reuse not built). grep: proof_key, valid_proof, artifact_hash, reused |
| test_build_inputs_and_missing_artifacts_invalidate_proof | a stored proof is invalid when an artifact is missing/changed or the build cache changes | GAP | Same as above, F-140. grep: proof_key, artifact_hashes, valid_proof |
| test_luna_context_capture_is_per_session | the Luna session id is parsed from session.log into luna-session.json per run | GAP | The codex adapter is not resumable and captures no session id (kads-adapters/src/codex.rs:6-8, 46-48; F-114 notes Codex is not resumable). grep: luna-session, capture_luna, session id |
| test_report_deduplicates_ports_and_separates_claims | the workflow report counts one source fix per issue (ports deduped) and counts claims separately, with delivery state | GAP | WORKFLOW-STATUS.json/report is not written (F-222 DEFERRED, F-186 PARTIAL, F-130 PARTIAL). The digest splits fixes/features/claims by kind (kads-stages/src/digest.rs:90-94) but no test feeds a claim and nothing dedupes ports. grep: delivered, source_fixes, claims_closed, WORKFLOW-STATUS |
| test_controller_setup_failure_does_not_escalate_models | a tree-prep failure blocks the build and does not escalate to a stronger model; the round is kept | COVERED | Covered by `kads-job/tests/run_fix.rs::a_worktree_failure_never_escalates_the_ladder`. Was: kads-job/src/run.rs:205-224 holds BlockedBuild and returns FixOutcome::Held before any escalation (escalate runs only on no-commit paths). Propose kads-job/tests/run_fix.rs::a_worktree_failure_never_escalates_the_ladder |
| test_controller_luna_resume_command_is_persistent | a Luna rework resumes the persistent session: `resume <sid>`, no `--ephemeral`, `-C` before `resume` | GAP | Codex adapter has `resumable() == false` and a resume request returns NotResumable (kads-adapters/tests/adapters.rs::codex_resume_request_returns_not_resumable asserts the absence). grep: luna-resume, resume, ephemeral in kads-adapters/src/codex.rs |
| test_admission_requires_diagnosis_before_third_implementation | after 2 implementation attempts the third attempt runs the diagnostic and starts no fix session | COVERED | Covered by `kads-job/tests/run_fix.rs::a_third_implementation_waits_for_a_diagnostic_and_starts_no_session`. Was: kads-job/src/run.rs:195-201 (Gate::Diagnostic sets needs_diagnostic, returns FixOutcome::DiagnosticNeeded before any session); the gate itself is tested (ledger.rs) and diagnose.rs starts from the flag, but no test drives run_fix into DiagnosticNeeded. Propose kads-job/tests/run_fix.rs::a_third_implementation_waits_for_a_diagnostic_and_starts_no_session |
| test_actual_session_gets_one_finished_ledger_event | one real session leaves exactly one finished implementation ledger event with its minutes | COVERED | kads-job/tests/run_fix.rs::happy_path_reaches_qa_with_a_proven_negctl (new_sessions 1, one session row done, one SessionStart event). Minutes are not asserted |
| test_merge_train_defers_integration_without_new_port_identity | a train conflict queues one integration request under the issue identity, no extra rework `-port` file, and the branch is excluded from the train | COVERED | kads-train/tests/train.rs::merge_conflict_puts_second_unit_port_pending + kads-train/tests/doctor_ci.rs::queue_port_twice_keeps_one_port_unit. Deviation: KADS makes a `<issue>-port` unit by design (shares the issue ledger, F-181 PARTIAL) |
| test_claim_only_completion_does_not_demand_new_regression | a claim closed with a report and no product change needs no new test | COVERED | kads-job/tests/checks.rs::claim_closure_needs_no_test (+ ::claim_closure_with_a_product_change_still_needs_a_test) |
| test_vendor_sources_are_not_registered_as_product_code | vendor/ files are never added to fork-sources or all-sources | GAP | Manifest handling is not built (F-144/F-203). grep: vendor, fork-sources, all-sources |
| test_maintenance_gate_dispatches_no_new_work | the WORKFLOW-MAINTENANCE flag makes the selector hand out nothing | NOT-APPLICABLE | Hold-file mechanic: legacy flags are only imported (kads-cli/src/import.rs:56-70); KADS uses policy holds and kv switches (D-14, TRACEABILITY F-005); the policy block gate is tested in kads-dispatch/tests/gates.rs::policy_holds |
| test_reverted_accepted_patch_is_reapplied_from_original_patch_base | a regression request for a reverted patch is re-applied from the patch's original base | GAP | No integration apply or source_base record (F-182, F-224 DEFERRED). grep: source_base, revert, reapply |
| test_pre_model_preparation_exception_blocks_instead_of_spinning | an exception before any model call blocks the unit as blocked-build so the loop does not spin | GAP | unverified: run_fix errors propagate with `?` (kads-cli/src/supervisor.rs:848-860) and are not converted to BlockedBuild; the only spin guard found is lost-session handling (kads-cli/src/reliability.rs:447-486). F-176 PARTIAL. grep: DriverError, blocked-build, restore_lost |
| test_migration_preserves_active_and_committed_port_work | the one-time workflow migration keeps active/committed port work and only converts clean ones | DROPPED | F-230 DROPPED (migration script replaced by `kads import-legacy`, areas/07); importer tests are kads-cli/tests/import.rs but cover a different behaviour |
| test_batch_reservations_reach_dispatcher_claim_set | a batch's member issues are reserved in the dispatcher claim set | GAP | No batching (F-088 DEFERRED; records.rs batch_of is display only). grep: batch, batch_of, reservations |
| test_batch_usage_is_shared_and_each_issue_keeps_its_budget | one session's minutes are split across batch members, each with its own ledger and shared session_group | GAP | F-129 DEFERRED. grep: batch, session_group in kads-job |
| test_report_recovers_historical_accepted_batch_members | the report recovers accepted batch members from historical QA records | GAP | F-186 PARTIAL (batches and companion patches not built) and F-222 DEFERRED. grep: batch_verdicts, session_minutes |
| test_train_waits_for_integration_cohort_before_building | the train does not build while accepted integrations are unsettled | GAP | "no cohort wait" in kads-train/src/train.rs header; F-184 DEFERRED. grep: unsettled, cohort |
| test_accepted_lower_tier_feature_can_integrate_on_enabled_claude_lane | an integration of a lower-tier feature is taken by an enabled higher-tier Claude lane (tier rewritten) | GAP | F-185 PARTIAL: only the generic tier gate (kads-dispatch/tests/engine.rs::tier_mismatch_is_explained); the port unit carries no tier and nothing rewrites it (port.rs:48-70). grep: feature_tier, integration, tiers |
| test_manual_numbered_feature_port_recovers_its_specification | a port of a numbered feature (`Q050-114-port10`) recovers its spec from the queue file | NOT-APPLICABLE | Queue-file lookup is Python mechanics; KADS keeps the spec on the unit in SQLite and the port unit copies title and branch from it (kads-train/src/port.rs:61-69); alias to issue mapping is records.rs::issue_ids. unverified: no D-id states this |
| test_usage_limit_pause_does_not_block_the_issue | a usage-limit stop is cancelled, not an attempt, and does not block the issue | COVERED | kads-job/tests/run_fix.rs::limit_is_not_an_attempt_and_leaves_the_unit_unchanged + kads-job/tests/ledger.rs::cancelled_sessions_never_count |
| test_integration_build_failure_requeues_in_place | an integration build failure requeues the request in the integration queue (no rework copy) and blocks | GAP | No separate integration queue (F-183 DEFERRED). grep: integration-pending, _integration_path, requeue |
| test_mechanical_bounce_is_not_the_one_correction | a mechanical (submit/negctl) session does not count as an implementation attempt toward the checkpoint | COVERED | Covered by `kads-job/tests/ledger.rs::a_mechanical_session_counts_toward_the_cap_but_not_the_checkpoint`. Was: kads-job/src/ledger.rs:159-160 counts only kind='implementation' for impl_since_checkpoint (mechanical is in COUNTED_SQL, line 20, for the total cap only). Propose kads-job/tests/ledger.rs::a_mechanical_session_counts_toward_the_cap_but_not_the_checkpoint |
| test_activation_failure_keeps_request_pending_and_continues | a failure activating one deferred request leaves it pending and activates the others | GAP | No activate step (F-183 DEFERRED). grep: activate, defer, integration-pending |
| test_integration_cohort_has_a_cap_and_needs_a_runnable_lane | the cohort wait is capped in hours and ignores features with no open Claude lane (overdue list) | GAP | F-184 DEFERRED, F-185 PARTIAL. grep: unsettled, overdue, FEATURES-ON, queued_at |
| test_held_transition_is_logged_once | a hold writes one held-log row per status transition (blocked-build, then budget-exhausted) | COVERED | kads-job/tests/ledger.rs::hold_sets_status_and_writes_one_holds_row (and kads-job/tests/run_fix.rs::exhausted_budget_holds_the_unit_before_any_session for the exhausted transition) |
| test_integration_outside_patch_files_are_named | files an integration changed outside the accepted patch are listed | GAP | No integration apply or evidence (F-182). grep: outside_patch, allowed_files |
| test_manifest_recipe_uses_the_header_block_only | the manifest regeneration recipe is read only from the header comment block | GAP | F-203 DEFERRED. grep: manifest_recipe, Regenerate with |
| test_feature_spec_recovery_skips_blank_queue_lines | queue-file reading tolerates blank lines | COVERED | Covered by `kads-cli/tests/import.rs::blank_lines_in_a_legacy_jsonl_queue_are_skipped`. Was: kads-cli/src/import.rs:574 and :1215 skip blank lines; F-204 PARTIAL "no test feeds a blank line". Propose kads-cli/tests/import.rs::blank_lines_in_a_legacy_jsonl_queue_are_skipped |

## status/test_train_status.py
Priority area: other:status-view
Tests: 8 (defs)
Derives the Zene Status "merge train" state word (Idle, Building, Train agent working, Stuck, Unknown) from `systemctl show` output for the merge-train and train-Sol units plus the SOL-QUEUE.jsonl file. In KADS the status view model returns the `train` object as an empty neutral value (state "", level off), asserted as empty by ui/tests/vm.rs; there is no systemd or Sol layer.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_running_train_is_building | a train service that is activating shows "Building" | GAP | kads-ui/src/viewmodel.rs:14-15, 506-517 (`empty_train`: state ""), asserted empty at kads-ui/tests/vm.rs:277; KADS has a `train.lock` kv but no derived state word. F-220 PARTIAL. grep: Building, train_state, train.state, empty_train |
| test_running_sol_is_working_even_after_train_failed | a running Sol agent unit shows "Train agent working" even if the train unit failed | DROPPED | No Sol in KADS (spec/CUTOVER.md:406 "No Sol"; train doctor replaces it, F-205/F-208). unverified: CUTOVER text only, no D-id |
| test_failed_train_without_agent_is_stuck | a failed train with no repair agent shows "Stuck" | GAP | No train failure state in the view model (viewmodel.rs:506); train failure is only recorded as events/doctor streak (kads-train/src/doctor.rs). grep: Stuck, train_state |
| test_queued_repair_without_worker_is_stuck | a queued SOL-QUEUE entry with no worker shows "Stuck" | DROPPED | Sol repair queue does not exist in KADS (spec/CUTOVER.md:406 "No Sol"). unverified: CUTOVER text only |
| test_stale_current_job_does_not_look_active | a stale `current` entry in SOL.json is not evidence of a live agent, state is "Idle" | NOT-APPLICABLE | Stale Sol state-file mechanic; no such file in KADS (SQLite store, D-12 style control state) |
| test_active_exited_service_does_not_look_building | a systemd unit `active (exited)` is not "Building" | NOT-APPLICABLE | systemd unit SubState parsing; KADS runs one `kads run` supervisor, schedules in schedule.toml (DESIGN.md:37-38, D-05) |
| test_service_bus_unavailable_is_unknown_not_stuck | a systemctl timeout gives "Unknown", not "Stuck" | NOT-APPLICABLE | systemctl probing is Python-only; KADS reads its own store, not the user bus (DESIGN.md:37-38, area 09 marks systemd as an adapter "A") |
| test_absent_transient_sol_unit_does_not_hide_running_train | a missing transient Sol unit (rc 4) does not hide a running train | NOT-APPLICABLE | Transient systemd Sol unit; no equivalent (CUTOVER.md:406) |

## terra-pilot/buttons/test_dedupe.py
Priority area: other:terra-buttons
Tests: 2 (defs)
Covers the GUI button-sweep finding dedupe: a finding is a duplicate of a queued one only when title, file, line and revision all match. This is the Terra GUI-sweep pipeline (sweep.py), which concerns finding intake, not Terra priority scheduling. KADS has no GUI sweep (spec/CUTOVER.md:406 and R-7: "No sweep gate"); the only `duplicate_of` in KADS is the decide-step triage field.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_same_defect_same_revision_is_a_duplicate | same title, file, line, revision returns the existing cluster id | GAP | KADS has no GUI-sweep intake or finding dedupe. spec/CUTOVER.md:406, :547 (R-7). grep: sweep, duplicate_of (only kads-job/src/decide.rs:169, an unrelated decide-step field), duplicate |
| test_other_line_revision_or_missing_location_is_not | a different line, revision, empty file or line 0 is not a duplicate | GAP | Same as above |

## terra-pilot/buttons/test_recurrence.py
Priority area: other:terra-buttons
Tests: 5 (defs)
Covers `stage_triage` of the GUI button sweep: a failed control is triaged by Luna into queue rows (urgent ones too); a finding fixed in an earlier train recurs as a new finding at a new revision while the same revision is idempotent; unperformed actions stay incomplete; a failed or verdict-less triage keeps the pending findings and reports the blocker. Not about Terra priority gating. KADS has no GUI sweep or sweep triage stage, so none of this is built.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_prior_train_finding_does_not_hide_recurrence_and_same_revision_is_idempotent | a recurrence at a new revision is queued as a new cluster (and urgent); re-running the same revision is a no-op with one triage call | GAP | No sweep triage stage; the stage runner (kads-stages) is generic and not wired to a sweep. spec/CUTOVER.md:406, R-7. grep: stage_triage, sweep, recurrence, revision, triage-pending |
| test_old_duplicate_control_does_not_hide_new_revision | an old duplicates.jsonl entry for the control does not suppress a finding at a new revision | GAP | Same; no duplicates file or revision keying. grep: duplicates.jsonl, control_id |
| test_unperformed_action_remains_incomplete_instead_of_queued_bug | a control that was not exercised is not queued as a bug and Luna is not called | GAP | Same; no sweep results/verdicts model. grep: not-exercised, results.jsonl, verdicts.jsonl |
| test_failed_triage_keeps_pending_findings_and_reports_the_blocker | a triage call that exits 75 raises, keeps triage-pending, and leaves the queue unchanged | GAP | The nearest KADS behaviour is "a failed or unparsable stage run stores nothing and is logged" (kads-stages/tests/stages.rs::ok_false_and_unparsable_output_are_failures_that_store_nothing, F-081 PARTIAL), which is not the sweep pending-file contract. grep: triage-pending, rc 75 |
| test_missing_triage_verdict_cannot_silently_consume_a_failure | a triage answer with no JSON verdict raises "missing verdict" and keeps the finding pending | GAP | Same analogy only (contract.rs::missing_or_bad_result_is_an_error covers a different classifier contract, F-083 PARTIAL); no sweep pending findings. grep: missing verdict, triage-pending |

## bunny/test_build_limits.py
Priority area: other:build-limits
Tests: 8 (defs)
Covers the build-slot jobserver and command shims: a FIFO token pool that never refills while borrowed, retires returning tokens under pressure and drains a legacy surplus; real recursive GNU make builds capped at 6 jobs and 2 root admissions at nice 19; the cmake shim overriding parallel flags and MAKEFLAGS; the shared make pool working inside the Claude write jail; and the no-server fallback of -j3. KADS has no build-slot jobserver or shims (F-041 DEFERRED, CUTOVER.md:401 "Not built"); only RAM and disk floors gate session starts.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| TokenTests::test_borrowing_never_causes_refill | borrowed tokens are never refilled by repeated updates | COVERED | kads-core/tests/build_pool.rs::test_borrowing_never_causes_refill (D-66). Same inputs; the model's counter stands in for the make FIFO, which stays external (F-041 PARTIAL). |
| TokenTests::test_pressure_retires_returning_tokens_and_waits_until_idle_to_grow | under pressure returning tokens are retired; the pool grows only when idle | COVERED | kads-core/tests/build_pool.rs::test_pressure_retires_returning_tokens_and_waits_until_idle_to_grow (D-66). Model, as above. |
| TokenTests::test_restart_drains_legacy_surplus_until_idle | a restart drains an over-full legacy pool until idle | COVERED | kads-core/tests/build_pool.rs::test_restart_drains_legacy_surplus_until_idle (D-66). Model, as above. |
| RealBuildTests::test_recursive_builds_share_six_jobs_and_two_admissions | three recursive make builds share 6 jobs and at most 2 root admissions, low priority | NOT-APPLICABLE | EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). KADS-side admission is the `build_pool` gate (kads-dispatch/tests/build_pause.rs::the_build_pool_admits_max_builds_and_refuses_the_next). |
| RealBuildTests::test_recursive_builds_stay_bounded_without_jobserver | without a server the shim still bounds recursive builds | NOT-APPLICABLE | EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). |
| RealBuildTests::test_cmake_shim_preserves_target_and_overrides_parallel_environment | the cmake shim keeps `--target` and overrides --parallel/-j and CMAKE_BUILD_PARALLEL_LEVEL with a jobserver MAKEFLAGS | NOT-APPLICABLE | EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). |
| RealBuildTests::test_shared_make_pool_works_inside_claude_write_jail | the shared make pool and FIFO work inside the Claude write jail | NOT-APPLICABLE | EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). |
| RealBuildTests::test_no_server_fallback_overrides_excessive_parallelism | with no server, build_guard forces MAKEFLAGS=-j3 and CMAKE_BUILD_PARALLEL_LEVEL=3 | NOT-APPLICABLE | EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). The values are asserted on the KADS side, not the shim: kads-core/tests/build_pool.rs::the_default_pool_gives_each_build_three_jobs_under_no_pressure. |

## duet/eval/tasks/intervals/repo/test_intervals.py
Priority area: other:duet-eval-fixture
Tests: 2 (defs)
A duet eval task fixture: visible tests for a benchmark sample program (`intervals.merge`), not pipeline behaviour. One grep (intervals, ringbuffer, lufs_offset, eval/tasks over crates/src, crates/tests, DESIGN, DECISIONS, TRACEABILITY) found no Rust counterpart; spec/areas/06 line 263 and 679 only note `duet/eval/` exists, unread.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_merge_basic | merge([[1,3],[2,6],[8,10]]) == [[1,6],[8,10]] | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_merge_unsorted_input | unsorted input is sorted before merging | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |

## duet/eval/tasks/intervals/hidden/test_hidden.py
Priority area: other:duet-eval-fixture
Tests: 5 (defs)
Hidden grading tests of the `intervals` benchmark task (unsorted, touching, contained, no mutation, empty). Not pipeline behaviour.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_unsorted | unsorted intervals merge correctly | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_touching | touching intervals [1,2],[2,3] merge to [1,3] | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_contained | a contained interval is absorbed; total_length sums merged lengths | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_no_mutation | merge does not mutate its input | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_empty | empty input gives [] and length 0 | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |

## duet/eval/tasks/ringbuffer/hidden/test_hidden.py
Priority area: other:duet-eval-fixture
Tests: 5 (defs)
Hidden grading tests of the `ringbuffer` benchmark task (capacity validation, FIFO with overwrite and drop count, empty errors, clear and wraparound, snapshot copy). Not pipeline behaviour.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_bad_capacity | capacity 0, -1, 2.5, "3" raises ValueError | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_fifo_and_overwrite | pushing past capacity overwrites the oldest and counts dropped | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_empty_errors_and_bool | empty buffer is falsy and pop/peek raise IndexError | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_clear_keeps_dropped_and_wraparound | clear keeps the dropped count; wraparound stays consistent | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_snapshot_is_a_copy | snapshot returns a copy | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |

## duet/eval/tasks/units/repo/test_units.py
Priority area: other:duet-eval-fixture
Tests: 2 (defs)
Visible tests of the `units` benchmark task (dB and gain conversion). Not pipeline behaviour.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_round_trip | gain_to_db(db_to_gain(-6.0)) is -6.0 | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_silence | format_db(gain_to_db(0)) == "-inf dB" | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |

## duet/eval/tasks/units/hidden/test_hidden.py
Priority area: other:duet-eval-fixture
Tests: 6 (defs)
Hidden grading tests of the `units` benchmark task (lufs_offset validation, format_db formatting, CLI text and JSON output anywhere in argv, lufs command, usage errors with exit 2). Not pipeline behaviour.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_lufs_offset | lufs_offset returns the difference and rejects NaN/inf | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_format_db | format_db signs, precision and -inf formatting | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_cli_text_unchanged_shape | CLI text output for to-gain and to-db 0 unchanged | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_cli_json_anywhere | --json accepted at any argv position and gives gain/db (null db for silence) | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_cli_lufs | lufs command prints +6.0 dB and a JSON object with --json | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |
| test_cli_errors | bad CLI usage exits 2 with usage text and no traceback | NOT-APPLICABLE | duet eval task fixture, not pipeline behaviour |

### PORT and GAP index for this chunk
- [COVERED] qwen/test_workflow.py::test_canonical_claim_prevents_two_aliases_running -> kads-dispatch/tests/engine.rs::test_canonical_claim_prevents_two_aliases_running (D-71; the claim covers the -port alias through engine.rs `alias_holder`).
- [COVERED] qwen/test_workflow.py::test_selector_skips_blocked_job_and_does_other_work -> kads-dispatch/tests/engine.rs::a_blocked_build_unit_is_skipped_and_the_next_queued_unit_starts
- [COVERED] qwen/test_workflow.py::test_build_block_preserves_job_and_round -> kads-job/tests/run_fix.rs::a_worktree_failure_holds_blocked_build_keeps_the_round_and_counts_no_session
- [COVERED] qwen/test_workflow.py::test_controller_setup_failure_does_not_escalate_models -> kads-job/tests/run_fix.rs::a_worktree_failure_never_escalates_the_ladder
- [COVERED] qwen/test_workflow.py::test_admission_requires_diagnosis_before_third_implementation -> kads-job/tests/run_fix.rs::a_third_implementation_waits_for_a_diagnostic_and_starts_no_session
- [COVERED] qwen/test_workflow.py::test_mechanical_bounce_is_not_the_one_correction -> kads-job/tests/ledger.rs::a_mechanical_session_counts_toward_the_cap_but_not_the_checkpoint
- [COVERED] qwen/test_workflow.py::test_feature_spec_recovery_skips_blank_queue_lines -> kads-cli/tests/import.rs::blank_lines_in_a_legacy_jsonl_queue_are_skipped
- [COVERED] qwen/test_workflow.py::test_build_failure_waits_for_actual_changed_inputs -> kads-train/tests/autopilot.rs::a_new_fix_base_alone_does_not_release_a_build_blocked_on_its_tree (D-66). The stamp is kads-job/src/ledger.rs::build_stamp: the unit tree's HEAD and build/C...
- [GAP] qwen/test_workflow.py::test_source_change_unblocks_while_no_change_does_not -> missing: release on unit-tree source change ; grep: runnable, blocked_stamp, revive_blocked_builds
- [GAP] qwen/test_workflow.py::test_integration_waits_until_validated_target_activated -> missing: integration defer/activate (F-183) ; grep: defer, activate, next_job, integration-pending, target_commit
- [GAP] qwen/test_workflow.py::test_real_three_way_conflict_only_touches_owned_tree -> missing: integration worktree apply (F-182) ; grep: integration-evidence, allowed_files, worktree add --detach
- [GAP] qwen/test_workflow.py::test_manifest_updates_are_deterministic_and_scoped -> missing: manifest/registry housekeeping (F-144/F-145/F-212) ; grep: fork-sources, upstream-modif, all-sources, housekeep
- [GAP] qwen/test_workflow.py::test_dirty_work_is_not_committed_by_housekeeping -> missing: housekeeping ; grep: housekeep, fork-sources
- [GAP] qwen/test_workflow.py::test_proof_reuse_survives_docs_only_commit_but_not_code_changes -> missing: proof reuse (F-140) ; grep: proof_key, valid_proof, artifact_hash, reused
- [GAP] qwen/test_workflow.py::test_build_inputs_and_missing_artifacts_invalidate_proof -> missing: proof key and artifact hashes (F-140) ; grep: proof_key, artifact_hashes, valid_proof
- [GAP] qwen/test_workflow.py::test_luna_context_capture_is_per_session -> missing: Luna/codex session id capture ; grep: luna-session, capture_luna, session id
- [GAP] qwen/test_workflow.py::test_report_deduplicates_ports_and_separates_claims -> missing: workflow report (F-222/F-186) ; grep: delivered, source_fixes, claims_closed, WORKFLOW-STATUS
- [GAP] qwen/test_workflow.py::test_controller_luna_resume_command_is_persistent -> missing: codex resume (adapter not resumable) ; grep: luna-resume, resume, ephemeral
- [GAP] qwen/test_workflow.py::test_vendor_sources_are_not_registered_as_product_code -> missing: manifest handling ; grep: vendor, fork-sources, all-sources
- [GAP] qwen/test_workflow.py::test_reverted_accepted_patch_is_reapplied_from_original_patch_base -> missing: integration apply/source_base (F-182/F-224) ; grep: source_base, revert, reapply
- [GAP] qwen/test_workflow.py::test_pre_model_preparation_exception_blocks_instead_of_spinning -> missing (unverified): conversion of a pre-session error into blocked-build ; grep: DriverError, blocked-build, restore_lost
- [GAP] qwen/test_workflow.py::test_batch_reservations_reach_dispatcher_claim_set -> missing: batching (F-088) ; grep: batch, batch_of, reservations
- [GAP] qwen/test_workflow.py::test_batch_usage_is_shared_and_each_issue_keeps_its_budget -> missing: batch ledger (F-129) ; grep: batch, session_group
- [GAP] qwen/test_workflow.py::test_report_recovers_historical_accepted_batch_members -> missing: batch recovery/report (F-186/F-222) ; grep: batch_verdicts, session_minutes
- [GAP] qwen/test_workflow.py::test_train_waits_for_integration_cohort_before_building -> missing: cohort wait (F-184) ; grep: unsettled, cohort
- [GAP] qwen/test_workflow.py::test_accepted_lower_tier_feature_can_integrate_on_enabled_claude_lane -> missing: integration tier rewrite (F-185) ; grep: feature_tier, integration, tiers
- [GAP] qwen/test_workflow.py::test_integration_build_failure_requeues_in_place -> missing: integration queue (F-183) ; grep: integration-pending, _integration_path, requeue
- [GAP] qwen/test_workflow.py::test_activation_failure_keeps_request_pending_and_continues -> missing: integration activate (F-183) ; grep: activate, defer, integration-pending
- [GAP] qwen/test_workflow.py::test_integration_cohort_has_a_cap_and_needs_a_runnable_lane -> missing: cohort cap/overdue (F-184/F-185) ; grep: unsettled, overdue, FEATURES-ON, queued_at
- [GAP] qwen/test_workflow.py::test_integration_outside_patch_files_are_named -> missing: integration evidence (F-182) ; grep: outside_patch, allowed_files
- [GAP] qwen/test_workflow.py::test_manifest_recipe_uses_the_header_block_only -> missing: manifest recipe (F-203) ; grep: manifest_recipe, Regenerate with
- [GAP] status/test_train_status.py::test_running_train_is_building -> missing: derived train state in the view model (viewmodel.rs:506 empty_train) ; grep: Building, train_state, train.state, empty_train
- [GAP] status/test_train_status.py::test_failed_train_without_agent_is_stuck -> missing: train Stuck state in the view model ; grep: Stuck, train_state
- [GAP] terra-pilot/buttons/test_dedupe.py::test_same_defect_same_revision_is_a_duplicate -> missing: GUI-sweep finding dedupe (CUTOVER R-7) ; grep: sweep, duplicate_of, duplicate
- [GAP] terra-pilot/buttons/test_dedupe.py::test_other_line_revision_or_missing_location_is_not -> missing: GUI-sweep finding dedupe ; grep: sweep, duplicate_of
- [GAP] terra-pilot/buttons/test_recurrence.py::test_prior_train_finding_does_not_hide_recurrence_and_same_revision_is_idempotent -> missing: sweep triage stage ; grep: stage_triage, sweep, recurrence, triage-pending
- [GAP] terra-pilot/buttons/test_recurrence.py::test_old_duplicate_control_does_not_hide_new_revision -> missing: duplicates file keyed by revision ; grep: duplicates.jsonl, control_id
- [GAP] terra-pilot/buttons/test_recurrence.py::test_unperformed_action_remains_incomplete_instead_of_queued_bug -> missing: sweep results model ; grep: not-exercised, results.jsonl
- [GAP] terra-pilot/buttons/test_recurrence.py::test_failed_triage_keeps_pending_findings_and_reports_the_blocker -> missing: sweep pending-findings file ; grep: triage-pending, rc 75
- [GAP] terra-pilot/buttons/test_recurrence.py::test_missing_triage_verdict_cannot_silently_consume_a_failure -> missing: sweep pending-findings file ; grep: missing verdict, triage-pending
- [COVERED] bunny/test_build_limits.py::TokenTests::test_borrowing_never_causes_refill -> kads-core/tests/build_pool.rs::test_borrowing_never_causes_refill (D-66). Same inputs; the model's counter stands in for the make FIFO, which stays external (F-041 PARTIAL).
- [COVERED] bunny/test_build_limits.py::TokenTests::test_pressure_retires_returning_tokens_and_waits_until_idle_to_grow -> kads-core/tests/build_pool.rs::test_pressure_retires_returning_tokens_and_waits_until_idle_to_grow (D-66). Model, as above.
- [COVERED] bunny/test_build_limits.py::TokenTests::test_restart_drains_legacy_surplus_until_idle -> kads-core/tests/build_pool.rs::test_restart_drains_legacy_surplus_until_idle (D-66). Model, as above.
- [NOT-APPLICABLE] bunny/test_build_limits.py::RealBuildTests::test_recursive_builds_share_six_jobs_and_two_admissions -> EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). KADS-side ad...
- [NOT-APPLICABLE] bunny/test_build_limits.py::RealBuildTests::test_recursive_builds_stay_bounded_without_jobserver -> EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL).
- [NOT-APPLICABLE] bunny/test_build_limits.py::RealBuildTests::test_cmake_shim_preserves_target_and_overrides_parallel_environment -> EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL).
- [NOT-APPLICABLE] bunny/test_build_limits.py::RealBuildTests::test_shared_make_pool_works_inside_claude_write_jail -> EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL).
- [NOT-APPLICABLE] bunny/test_build_limits.py::RealBuildTests::test_no_server_fallback_overrides_excessive_parallelism -> EXTERNAL: the machine make and cmake shims and the make FIFO run outside KADS (Claude write jail). KADS does not run make. Kept out of KADS by decision (D-66, F-041 PARTIAL). The values a...


## patrol/test_bug_difficulty_direct.py
Priority area: other:patrol-triage
Tests: 4 (defs)
Offline tests for `bug_difficulty_direct.py`, the Clef difficulty scorer that writes BUG-RANK-DIRECT.json: five typed questions in one request, a 0..1 score where `n_simple` is inverted, and an error on a missing answer. KADS only consumes the resulting percentile (import.rs:1037 `bug_rank_pct`, tested at kads-cli/tests/import.rs:298-328); the scorer is a deferred external helper (TRACEABILITY F-073 MAY, F-074 DEFERRED; DESIGN section 7). All four tests are therefore GAP.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_five_questions_one_request | one post carries exactly the five QUESTIONS; n_hard is read back | GAP | missing: Clef difficulty question set and its single-request client. F-074 DEFERRED (external helper, DESIGN section 7) |
| test_score_is_zero_for_easy_and_one_for_hard | all-hard answers score 1.0, all-easy 0.0 | GAP | missing: the difficulty score formula. F-073/F-074 DEFERRED |
| test_simple_fix_answer_is_inverted | a higher `n_simple` lowers the score | GAP | missing: score formula. F-074 DEFERRED |
| test_missing_answer_raises | a reply lacking one question raises KeyError, no default | GAP | missing: typed-answer validation for classifier replies (kads-job decide validates decision JSON, a different layer: decide.rs:198-231). F-074 DEFERRED |

## patrol/test_bug_urgency.py
Priority area: other:patrol-triage
Tests: 13 (defs)
Offline tests for `bug_urgency_sort.py` and `clef_client.py`: the Clef HTTP wire body and jsonl cache, nine urgency questions in one request, a path prior that flags tests and vendored code, a weighted score, percentile ranking with group max, and a digest-guarded score journal. KADS dispatch honours an `urgent` flag (engine.rs:1171 order: urgent, priority, pct, created_at) but nothing computes urgency from findings: no `urgency` identifier exists in crates (only an unrelated comment at expr_ctx.rs:94). Classifier provider is a command adapter (script.rs), not HTTP.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_post_fn_gets_the_wire_body | Clef request body is {model:"clef-flash", state, questions} | NOT-APPLICABLE | HTTP wire body replaced by the `command` adapter contract (`clef-run {model}`, script.rs:1-40; adapters.rs:889 asserts argv expansion); DESIGN section 7, REAL-TRIAL 3.6 |
| test_cache_survives_reload_and_never_rewrites | append-only jsonl cache reloads, 2 puts = 2 lines | NOT-APPLICABLE | helper-private cache file; KADS keeps decisions and artifacts in SQLite (store/tests/runs.rs decisions; D-12 state model) |
| test_nine_questions_one_request | one request with the nine urgency questions; noul/score/choice reduced to features | GAP | missing: urgency question set. grep: urgency, noul_top, score5, choice4, path_low in crates/*/src and tests found nothing |
| test_path_prior_flags_tests_and_vendored_code | tests/, 3rdparty/, asio paths get path_low=1 | GAP | missing: path prior. grep: path_low, 3rdparty, vendored, urgency found nothing |
| test_missing_answer_is_an_error_not_a_default | a reply without `n_rt` raises | GAP | missing: urgency feature extraction. grep: n_rt, urgency found nothing |
| test_score_orders_urgent_above_minor_and_penalises_tests | weighted sum ranks urgent > minor > test file | GAP | missing: urgency scoring. F-086 note: likely-open-first and severity rules not in the Rust order (TRACEABILITY F-086) |
| test_weights_file_roundtrip_and_fallback | weights.json loads; missing file falls back to defaults | GAP | missing: weights file. grep: weights, load_weights, urgency found nothing |
| test_percentile_is_insertion_position | percentile = insertion position, ties split | GAP | missing: percentile computation (Rust only reads a stored pct: records.rs:23, import.rs:1020 pct_map). grep: percentile, insertion in crates/*/src |
| test_group_takes_max_member_and_members_inherit_its_pct | root-cause group scores as its max member; members share its pct | GAP | missing: group ranking. F-077 root-cause families DEFERRED |
| test_pct_counts_a_new_bug_among_stored_ones | a new bug is ranked against stored scores | GAP | missing: incremental ranking. F-074/F-075 DEFERRED |
| test_resume_skips_scored_bugs | journal reload keeps scored rows so they are not rescored | NOT-APPLICABLE | helper-private scores.jsonl journal; KADS persists per-unit state in SQLite (D-12 store model) |
| test_digest_change_refuses_to_mix_scores | a different model digest refuses to append to the journal | GAP | missing: model-digest provenance. F-080 DEFERRED (TRACEABILITY) |
| test_rescore_keeps_old_journal_and_starts_new | --rescore renames the old journal to scores.<digest>.jsonl and starts fresh | NOT-APPLICABLE | helper-private journal file mechanics; no equivalent file in KADS (SQLite state) |

## patrol/test_classify.py
Priority area: other:patrol-triage
Tests: 1 (defs)
One end-to-end test of `classify.py` against a fake HTTP decision endpoint and a throwaway git repo: one request per representative finding (four realness questions) plus one `same` request per repeat, resume without new calls, byte-identical outputs on rerun, and a refusal to mix when the frozen findings change. The realness classifier, disposition rules and input-hash provenance are deferred external helper work (F-070, F-071, F-072, F-080).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_individual_decisions_resume_and_frozen_inputs | per-finding decisions, repeat pairs, REPORT.md count, rerun makes zero calls, changed findings file exits non-zero ("Refusing to mix") | GAP | missing: realness classifier, repeat pairing, resume by frozen input. F-070/F-071/F-072/F-080 DEFERRED. grep: classify, realness, still_present, false_positive, Refusing to mix found nothing in crates |

## patrol/test_dedup.py
Priority area: other:patrol-triage
Tests: 8 (defs)
Offline tests for embedding dedup (`dedup.cluster`, `band_pairs`) and its gold-set scorer (`dedup_eval.score`): same-pass and cross-file findings never merge, the cosine band defers to a judge, the newest pass is the representative, and precision/recall/B-cubed with bridge pairs. Embedding dedup and calibration are deferred (F-064..F-069). KADS merges only by an LLM-supplied merge pair applied in decide.rs (merge pairs checked for self-merge and double merge only, decide.rs:198-231; the later child is merged into the earlier one, decide.rs:330), with no same-pass, same-file or cosine rule.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_same_pass_findings_are_never_merged | findings from one pass never share a cluster | GAP | missing: same-pass guard. F-066 DEFERRED; grep: same pass, pass_no, cluster, cosine in crates/*/src found nothing |
| test_findings_in_different_files_are_never_merged | identical text in different files stays split | GAP | missing: same-file rule. F-064 DEFERRED |
| test_band_uses_the_judge_and_edges_use_cosine | inside the 0.84-0.94 band the judge probability decides; above the band cosine merges | GAP | missing: cosine bands plus judge. F-065 DEFERRED |
| test_band_pairs_skip_same_pass_and_out_of_band | band pair list excludes same-pass and out-of-band pairs | GAP | missing: band pair selection. F-065 DEFERRED |
| test_representative_is_the_latest_pass | the cluster representative is the newest pass | GAP | missing: representative choice. F-068 DEFERRED (decide.rs:330 keeps the earlier child, the opposite policy) |
| test_perfect_prediction_scores_one | perfect clustering gives precision, recall, B-cubed F1 = 1.0 | GAP | missing: dedup gold-set scorer. F-069 DEFERRED |
| test_false_merge_and_miss_are_counted | a false merge and a missed pair count as fp=1, fn=1 | GAP | missing: dedup scorer. F-069 DEFERRED |
| test_bridge_pairs_are_not_scored | pairs through a two-defect bridge report are excluded (strict) or may join either group (multilabel) | GAP | missing: dedup scorer bridge handling. F-069 DEFERRED |

## patrol/test_difficulty.py
Priority area: other:patrol-triage
Tests: 6 (defs)
Bookkeeping tests for `difficulty.py`, the 2026-10-06 resumable difficulty router: parsing Luna report sections, the easy/hard/needs_context label rule (easy needs high easy score, low hard score, high context and resolved source), and sharding queue files by 50. KADS tiers units through the decide role (decide.rs) or the internal pct score (check_human.rs::internal_score_assigns_tiers_from_pct_and_writes_a_decision); the label rule and file shards do not exist.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_report_sections_keep_multiline_verdict_evidence | `### Cluster N` sections parse with multiline evidence; Verdict line extracted | NOT-APPLICABLE | parsing of a finished Luna markdown report; KADS takes structured channel records (D-30; pipeline.rs `emit_children`, F-057 strict finding parser DEFERRED) |
| test_easy_requires_context_and_resolved_source | easy only when easy high, hard low, context >= threshold and source resolved; else needs_context | GAP | missing: easy/needs_context label rule. F-073 MAY / F-074 DEFERRED. grep: needs_context, label, context in crates/*/src found nothing relevant |
| test_conflicting_or_incomplete_answers_never_route_easy | empty answers give needs_context; easy and hard both high gives hard | GAP | missing: label rule. F-073 DEFERRED |
| test_hard_suggestion_retains_missing_context | hard=.9 with low context still labels hard | GAP | missing: label rule. F-073 DEFERRED |
| test_queue_shards_do_not_duplicate_or_drop_items | 74 items shard to 50+24 in order; fewer decisions removes stale shards | NOT-APPLICABLE | queue jsonl shard files; KADS queue is units in SQLite (D-12 state model; DESIGN section 2 no queue files) |
| test_hard_with_sufficient_context_remains_hard | hard=.9 with context=.95 labels hard | GAP | missing: label rule. F-073 DEFERRED |

## patrol/test_retriage_v2.py
Priority area: other:patrol-triage
Tests: 4 (defs)
Pure-function tests for `retriage_v2.py`, the re-triage of open bugs: still-present probability thresholds map to already_fixed_likely / stale_check / open, new rows beat old, and refresh order is unseen first then lowest probability among untouched. Re-triage of open items is deferred (F-076).

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_thresholds | p<=0.25 already_fixed_likely, <=0.5 stale_check, else open; None is open | GAP | missing: re-triage action thresholds. F-076 DEFERRED; grep: already_fixed, stale_check, retriage, still_present found nothing in crates |
| test_missing_or_malformed_answer_is_none | absent or non-numeric still_present gives None | GAP | missing: re-triage answer parsing. F-076 DEFERRED |
| test_new_rows_win_over_old_and_unanswered_rows_are_ignored | newer re-triage row replaces older; rows without answers are skipped | GAP | missing: re-triage merge. F-076 DEFERRED |
| test_refresh_order_unseen_first_then_lowest_and_untouched_only | queue order: unseen, then lowest p, skipping touched and gone ids, capped | GAP | missing: refresh ordering. F-076 DEFERRED |

## patrol/test_triage_new.py
Priority area: other:patrol-triage
Tests: 28 (defs)
Offline tests for `triage_new.py`, the Luna-patrol triage watcher: pass state from STATUS.md, a GPU lease handshake with the Qwen fixer and Strata, new cluster ids, atomic queue writes, linking repeats to five known sources, Luna-versus-Clef difficulty bookkeeping, Clef pair judgements in the cosine band, and resume, digest and dry-run guards. KADS defers the triage algorithm (F-064..F-080), does not act on `[[stage]].needs.gpu` (parsed only; doctor.rs:399), and keeps queue state in SQLite. Two behaviours do exist in KADS and lack tests: collision-free child ids and atomic file replace.

| Python test | Behaviour | Class | Rust test / reason |
|---|---|---|---|
| test_finished_superseded_running_and_abandoned | pass state from STATUS.md: finished, superseded by a later pass, running, abandoned when patrol dead | GAP | missing: pass status file and state machine. F-062 DEFERRED; grep: pass_states, superseded, abandoned in crates found nothing |
| test_patrol_alive_reads_pid_and_command_line | patrol.pid of a dead or non-patrol process means not alive | NOT-APPLICABLE | PID-file and /proc cmdline mechanics; KADS runs stages from `kads run` with a SQLite control table (D-12); own stale-pid handling is tested at cli/tests/supervisor.rs::stale_pid_file_is_replaced_and_removed_on_exit |
| test_no_live_fixer_proceeds_and_withdraws_request | with no live fixer the lease takes GPU, writes then removes GPU-REQUEST | GAP | missing: GPU lease. `[[stage]].needs.gpu` is parsed but not acted on (core/config/stages.rs:41, doctor.rs:399; DESIGN section 7 names a GPU handshake). grep: GPU-REQUEST, GpuLease, needs.gpu |
| test_missing_fix_pid_means_free | no fix.pid counts as GPU free | GAP | missing: GPU lease (same as above) |
| test_live_fixer_waits_for_fresh_gpu_free | with a live fixer the lease waits for a fresh GPU-FREE, ignoring a stale one | DROPPED | the waiting party is the Qwen fixer on Strata; Qwen pipeline is legacy (owner decisions 2026-10-08, 2026-10-24 in memory). unverified: no D-id; no Strata/Qwen text in DECISIONS, DESIGN or DESIGN-ROLES |
| test_released_on_exception_and_on_sigterm_handler | lease releases its request on an exception and on SIGTERM | GAP | missing: GPU lease release path (needs.gpu unread, doctor.rs:399) |
| test_standalone_strata_is_stopped_then_restarted_and_clef_unloaded | a hand-started Strata is stopped, Clef used, then Strata restarted | DROPPED | Strata/Qwen is the legacy local fixer. unverified: no D-id; legacy per owner decisions 2026-10-08 |
| test_with_a_live_fixer_the_lease_leaves_strata_to_the_fixer | with a live fixer the lease does not stop/start Strata, only unloads Clef | DROPPED | Strata/Qwen is the legacy local fixer. unverified: no D-id |
| test_never_deletes_someone_elses_request | release leaves a GPU-REQUEST written by another owner | GAP | missing: GPU lease ownership check (needs.gpu unread, doctor.rs:399) |
| test_new_ids_cannot_collide_with_integer_or_review_ids | new cluster ids skip taken ids and never look like ints or review- ids | COVERED | Covered by `kads-job/tests/pipeline.rs::child_ids_skip_ids_already_taken (the skip-taken half; KADS ids are <parent>.<n> in one id space, so the int and review- forms have no counterpart)`. Was: kads-job/src/pipeline.rs:336-342 (`attach_child` loops until `get_unit` is None); only sequential ids are asserted (kads-job/tests/pipeline.rs:289). Proposed `kads-job/tests/pipeline.rs::child_ids_skip_ids_already_taken` |
| test_atomic_write_keeps_old_content_on_failure | a failed rename leaves the old file and no temp file; a later write succeeds | GAP | GAP: write_atomic has no fault injection; the rename-failure path (kads-core/src/config/edit.rs:520-531) cannot be forced without root-dependent permissions. Only the success path is tested (edit.rs::write_atomic_replaces_contents). Was: kads-core/src/config/edit.rs:520 `write_atomic` (removes the tmp on error); only the success path is tested (edit.rs:768). Proposed `kads-core/src/config/edit.rs::write_atomic_failure_keeps_old_file_and_leaves_no_temp` (the Python target is a queue file, KADS has none, so this is the nearest equivalent) |
| test_link_scores_unjudged_band_pairs_with_band_default | an unjudged in-band pair links only with band_default=1.0; low judged p blocks | GAP | missing: band linking. F-065/F-067 DEFERRED |
| test_luna_difficulty_field_text_fallback_and_absent | Luna's difficulty read from the field, else the text line, else empty | GAP | missing: Luna difficulty rating. grep: luna_difficulty, difficulty: in crates found nothing. F-073 DEFERRED |
| test_difficulty_agree_only_on_decided_ratings | agree/disagree only when both sides are decided | GAP | missing: Luna-vs-Clef agreement. F-073 DEFERRED |
| test_clef_text_drops_only_lunas_difficulty_line | the classifier sees the finding without Luna's difficulty line | GAP | missing: classifier input shaping. F-070 DEFERRED |
| test_scope_string_still_matches_difficulty_v2 | a constant in triage_new.py appears in difficulty_v2.py source | NOT-APPLICABLE | cross-file source-text consistency check inside the Python helpers; no KADS counterpart (DESIGN section 7 keeps helpers external) |
| test_repeats_of_every_known_source_are_dropped_not_queued | repeats of frozen cluster, inventory item, fixer cluster and duplicate flag join their cluster; false positive dropped; two new clusters queued | GAP | missing: repeat linking across five sources and dispositions. F-067/F-071/F-079 DEFERRED. grep: join_sources, joined_cluster, likely_false_positive found nothing |
| test_queue_items_carry_the_inventory_fields | queued item carries cluster, lane, revision, answers and context hashes; COUNTS.json | GAP | missing: triage output files. F-079/F-080 DEFERRED |
| test_rerun_resumes_and_skips_done_work | rerun does zero model calls and leaves decisions.jsonl unchanged | GAP | missing: resumable triage journal. F-080 DEFERRED. Nearest KADS behaviour is idempotent re-decision: kads-job/tests/decide.rs::a_child_already_past_the_decision_is_neither_retiered_nor_merged |
| test_unfinished_run_is_ignored_and_redone_without_new_clef_calls | rows of a run that never completed are ignored; rerun reuses journalled answers | NOT-APPLICABLE | file-journal crash recovery; KADS decisions are applied in one SQLite transaction (decide.rs::a_valid_decision_sets_tiers_and_merges_in_one_transaction; semantic_violations_are_all_reported_and_write_nothing); D-12 store model |
| test_luna_difficulty_is_carried_but_clef_routes | Luna rating recorded per finding but Clef routes; agreement tally in COUNTS.json | GAP | missing: Luna-vs-Clef tally. F-073/F-079 DEFERRED |
| test_c_repeat_of_a_cluster_from_an_earlier_new_pass | a later repeat of an earlier new cluster joins it; queue unchanged | GAP | missing: repeat of new cluster. F-067 DEFERRED |
| test_band_pair_is_judged_by_clef_and_journalled | in-band pair is judged by a `same` question and written to pair-judgements.jsonl; tie goes to lower id | GAP | missing: Clef pair judge. F-065 DEFERRED |
| test_d_fixer_cluster_mapped_to_a_known_id_marks_that_cluster | a fixer-held cluster mapped to a known id marks that cluster with all sources | GAP | missing: known-cluster source merge. F-067 DEFERRED |
| test_clef_error_stops_the_run_and_records_nothing | a classifier HTTP 500 aborts the run; pass not marked triaged; queue empty; lease released | COVERED | kads-stages/tests/stages.rs::ok_false_and_unparsable_output_are_failures_that_store_nothing (a failed stage run stores no outputs and sets `stage.<name>.last_error`); stage level only, the helper internals (TRIAGED-PASSES, lease exit) stay Python |
| test_changed_model_digest_is_refused | a different Clef digest than the journal exits | GAP | missing: digest provenance. F-080 DEFERRED |
| test_running_pass_is_not_triaged | a pass still running is not triaged | GAP | missing: pass state gate. F-062 DEFERRED |
| test_dry_run_writes_nothing | triage dry run creates no output directory | GAP | missing: triage helper dry run. F-076 DEFERRED (the import dry run is separate: kads-cli/tests/import.rs::dry_run_writes_nothing) |

### PORT and GAP index for this chunk
- [GAP] patrol/test_bug_difficulty_direct.py::test_five_questions_one_request -> missing: difficulty question set and client ; grep: difficulty, n_hard, BUG-RANK, QUESTIONS
- [GAP] patrol/test_bug_difficulty_direct.py::test_score_is_zero_for_easy_and_one_for_hard -> missing: difficulty score formula ; grep: n_hard, n_simple, difficulty
- [GAP] patrol/test_bug_difficulty_direct.py::test_simple_fix_answer_is_inverted -> missing: difficulty score formula ; grep: n_simple
- [GAP] patrol/test_bug_difficulty_direct.py::test_missing_answer_raises -> missing: typed-answer validation for classifier replies ; grep: n_conc, KeyError, QUESTIONS
- [GAP] patrol/test_bug_urgency.py::test_nine_questions_one_request -> missing: urgency question set ; grep: urgency, noul_top, score5, choice4
- [GAP] patrol/test_bug_urgency.py::test_path_prior_flags_tests_and_vendored_code -> missing: path prior ; grep: path_low, 3rdparty, vendored
- [GAP] patrol/test_bug_urgency.py::test_missing_answer_is_an_error_not_a_default -> missing: urgency feature extraction ; grep: n_rt, urgency
- [GAP] patrol/test_bug_urgency.py::test_score_orders_urgent_above_minor_and_penalises_tests -> missing: urgency scoring ; grep: urgency, severity
- [GAP] patrol/test_bug_urgency.py::test_weights_file_roundtrip_and_fallback -> missing: weights file ; grep: weights, load_weights
- [GAP] patrol/test_bug_urgency.py::test_percentile_is_insertion_position -> missing: percentile computation ; grep: percentile, insertion
- [GAP] patrol/test_bug_urgency.py::test_group_takes_max_member_and_members_inherit_its_pct -> missing: root-cause group ranking ; grep: root_cause, group, rank_units
- [GAP] patrol/test_bug_urgency.py::test_pct_counts_a_new_bug_among_stored_ones -> missing: incremental ranking ; grep: rank_units, percentile
- [GAP] patrol/test_bug_urgency.py::test_digest_change_refuses_to_mix_scores -> missing: model digest provenance ; grep: digest, Refusing to mix
- [GAP] patrol/test_classify.py::test_individual_decisions_resume_and_frozen_inputs -> missing: realness classifier, repeat pairing, frozen-input resume ; grep: classify, realness, still_present, false_positive, Refusing to mix
- [GAP] patrol/test_dedup.py::test_same_pass_findings_are_never_merged -> missing: same-pass guard ; grep: same pass, pass_no, cosine
- [GAP] patrol/test_dedup.py::test_findings_in_different_files_are_never_merged -> missing: same-file rule ; grep: cosine, cluster
- [GAP] patrol/test_dedup.py::test_band_uses_the_judge_and_edges_use_cosine -> missing: cosine bands plus judge ; grep: cosine, band
- [GAP] patrol/test_dedup.py::test_band_pairs_skip_same_pass_and_out_of_band -> missing: band pair selection ; grep: band_pairs, cosine
- [GAP] patrol/test_dedup.py::test_representative_is_the_latest_pass -> missing: representative from newest pass ; grep: representative
- [GAP] patrol/test_dedup.py::test_perfect_prediction_scores_one -> missing: dedup gold-set scorer ; grep: bcubed, pair_precision, dedup_eval
- [GAP] patrol/test_dedup.py::test_false_merge_and_miss_are_counted -> missing: dedup gold-set scorer ; grep: bcubed, pair_precision
- [GAP] patrol/test_dedup.py::test_bridge_pairs_are_not_scored -> missing: dedup scorer bridge handling ; grep: bridges, multilabel
- [GAP] patrol/test_difficulty.py::test_easy_requires_context_and_resolved_source -> missing: easy/needs_context label rule ; grep: needs_context, label, context
- [GAP] patrol/test_difficulty.py::test_conflicting_or_incomplete_answers_never_route_easy -> missing: label rule ; grep: needs_context
- [GAP] patrol/test_difficulty.py::test_hard_suggestion_retains_missing_context -> missing: label rule ; grep: needs_context
- [GAP] patrol/test_difficulty.py::test_hard_with_sufficient_context_remains_hard -> missing: label rule ; grep: needs_context
- [GAP] patrol/test_retriage_v2.py::test_thresholds -> missing: re-triage action thresholds ; grep: already_fixed, stale_check, retriage
- [GAP] patrol/test_retriage_v2.py::test_missing_or_malformed_answer_is_none -> missing: re-triage answer parsing ; grep: still_present, retriage
- [GAP] patrol/test_retriage_v2.py::test_new_rows_win_over_old_and_unanswered_rows_are_ignored -> missing: re-triage merge ; grep: retriage, refresh_order
- [GAP] patrol/test_retriage_v2.py::test_refresh_order_unseen_first_then_lowest_and_untouched_only -> missing: refresh ordering ; grep: refresh_order, retriage
- [GAP] patrol/test_triage_new.py::test_finished_superseded_running_and_abandoned -> missing: pass status state machine ; grep: pass_states, superseded, abandoned
- [GAP] patrol/test_triage_new.py::test_no_live_fixer_proceeds_and_withdraws_request -> missing: GPU lease (needs.gpu parsed but unread, doctor.rs:399) ; grep: GPU-REQUEST, GpuLease, needs.gpu
- [GAP] patrol/test_triage_new.py::test_missing_fix_pid_means_free -> missing: GPU lease ; grep: GPU-REQUEST, needs.gpu
- [GAP] patrol/test_triage_new.py::test_released_on_exception_and_on_sigterm_handler -> missing: GPU lease release path ; grep: GPU-REQUEST, needs.gpu
- [GAP] patrol/test_triage_new.py::test_never_deletes_someone_elses_request -> missing: GPU lease ownership check ; grep: GPU-REQUEST, needs.gpu
- [COVERED] patrol/test_triage_new.py::test_new_ids_cannot_collide_with_integer_or_review_ids -> kads-job/tests/pipeline.rs::child_ids_skip_ids_already_taken (the skip-taken half; KADS ids are <parent>.<n> in one id space, so the int and review- forms have no counterpart)
- [GAP] patrol/test_triage_new.py::test_atomic_write_keeps_old_content_on_failure -> write_atomic has no fault injection; the rename-failure path (kads-core/src/config/edit.rs:520-531) cannot be forced without root-dependent permissions. Only the success path is tested (edit.rs::write_atomic_replaces_contents).
- [GAP] patrol/test_triage_new.py::test_link_scores_unjudged_band_pairs_with_band_default -> missing: band linking ; grep: band_default, link, cosine
- [GAP] patrol/test_triage_new.py::test_luna_difficulty_field_text_fallback_and_absent -> missing: Luna difficulty rating ; grep: luna_difficulty
- [GAP] patrol/test_triage_new.py::test_difficulty_agree_only_on_decided_ratings -> missing: Luna-vs-Clef agreement ; grep: difficulty_agree
- [GAP] patrol/test_triage_new.py::test_clef_text_drops_only_lunas_difficulty_line -> missing: classifier input shaping ; grep: clef_text
- [GAP] patrol/test_triage_new.py::test_repeats_of_every_known_source_are_dropped_not_queued -> missing: repeat linking and dispositions ; grep: join_sources, joined_cluster, likely_false_positive
- [GAP] patrol/test_triage_new.py::test_queue_items_carry_the_inventory_fields -> missing: triage output files ; grep: COUNTS.json, realness_context_sha256
- [GAP] patrol/test_triage_new.py::test_rerun_resumes_and_skips_done_work -> missing: resumable triage journal ; grep: TRIAGED-PASSES, decisions.jsonl
- [GAP] patrol/test_triage_new.py::test_luna_difficulty_is_carried_but_clef_routes -> missing: Luna-vs-Clef tally ; grep: luna_vs_clef_difficulty, luna_difficulty
- [GAP] patrol/test_triage_new.py::test_c_repeat_of_a_cluster_from_an_earlier_new_pass -> missing: repeat of new cluster ; grep: new-triage-pass, joined_cluster
- [GAP] patrol/test_triage_new.py::test_band_pair_is_judged_by_clef_and_journalled -> missing: Clef pair judge ; grep: pair-judgements, same
- [GAP] patrol/test_triage_new.py::test_d_fixer_cluster_mapped_to_a_known_id_marks_that_cluster -> missing: known-cluster source merge ; grep: qwen-fixer, join_sources
- [GAP] patrol/test_triage_new.py::test_changed_model_digest_is_refused -> missing: digest provenance ; grep: digest, model_digest
- [GAP] patrol/test_triage_new.py::test_running_pass_is_not_triaged -> missing: pass state gate ; grep: pass_states, TRIAGED-PASSES
- [GAP] patrol/test_triage_new.py::test_dry_run_writes_nothing -> missing: triage helper dry run ; grep: dry_run in the triage helper (import dry run is separate)

### Unmatched index bullets (phase Z close)

These bullets name no single table row, so their tags were not changed to a table status. Each is kept as written, marked `[unmatched]`, and the table status is given here:
- `test_packet_lifecycle.py::all 8 tests`: table 8 GAP.
- `test_review_sweep.py::parse_verdict (residue)`: table has one COVERED check block of the four; the residue (non-string verdict, trailing non-verdict block) has no row.
- `test_review_sweep.py::TEST_TRIVIAL`, `negctl helpers`, `verify_qa_fix binary / trivial-assert`: table 3 GAP check blocks.
- `test_scope_guard.py::all 7 tests`: table 7 COVERED (G2, D-68). The bullet text predates phase Z.
- `test_stuck_detector.py::all 11 tests`: table 11 COVERED (G2, D-68). The bullet text predates phase Z.
- `test_submit_check.py::all 4 tests`: table 4 COVERED (G3, D-69). The bullet text predates phase Z.
- `test_terra_priority.py::test_only_terra_companions_are_in_priority_jobs, test_batch_companions_are_claimed_before_another_dispatch`: table 2 GAP.
