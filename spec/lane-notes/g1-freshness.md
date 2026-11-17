# LANE-NOTES: g1-freshness (builder, 2026-11-17)

## Decision entry (for DECISIONS.md, not edited here)

| D-67 | Conflict forecast and freshness gate, ported from `qwen/conflict_forecast.py` (`[train.freshness]`, kads-train `forecast.rs`). Read-only git per waiting candidate: commits the fix base moved past its merge base (`behind`), files both that movement and the candidate changed (`overlap`), files shared with other waiting candidates (`shared_with`), and age from the commit time. Off when the table is absent or `enabled` is false (absent = no behaviour change). `early_train`: a train is due before `min_candidates`/`max_wait_h` when `min_stale` branches are stale (`behind >= min_behind`, `overlap >= min_overlap_files`) and the oldest waited `min_wait_h`; `order`: candidates after the `max_merges` cut merge most exposed first (stable). A failing forecast is a note, never a refusal. `kads why --train` shows `due: yes, freshness: <reason>` and a `freshness: on (...)` line only when enabled. Freshen (kads-job `attempt()`): with the knob on, a branch one of whose accepted heads is already in the fix base is not freshened again (the Python skip). The skip is gated on the same knob, so absent config is unchanged; PY skips always, and the owner decision on that is still open (TEST-PORT). | Port of the PY freshness gate (research/code-factories, 2026-10-25) with the absent-knob-is-off rule; the PY knob file `qwen/FRESHNESS-GATE.json` is absent, so the zene instance sets no `[train.freshness]`. | builder |

## Files changed (relative to base/)

- crates/kads-core/src/config/repo.rs: `TrainCfg.freshness: Option<FreshnessCfg>` (serde default None), new `FreshnessCfg` (deny_unknown_fields, default: enabled false, order true, early_train true, min_stale 5, min_behind 30, min_overlap_files 1, min_wait_h 3.0).
- crates/kads-train/src/forecast.rs (new): Candidate, Forecast, forecast(), exposure, is_stale, order(), early_due(), gate(), order_indices(). Generated-file pattern is the Python GENERATED regex, unchanged.
- crates/kads-train/src/lib.rs: `pub mod forecast;`.
- crates/kads-train/src/train.rs: run_locked step 3b (gate and early-due in the due rule), step 5b (order after the max_merges cut), why_train due line and freshness line, `candidate_of` helper.
- crates/kads-job/src/run.rs: `freshness_skip_on`, `merged_by_train`; `attempt()` freshen condition.
- CONFIG.md: rows for `[train.freshness]` and its keys, and the freshen note.
- spec/TEST-PORT.md: table and list rows only (see below). No count or summary line changed.
- LANE-NOTES.md (new).
- Tests: crates/kads-train/tests/conflict_forecast.rs (new), crates/kads-train/tests/merge_train_freshness.rs (new), crates/kads-train/tests/train.rs (one test appended, existing tests untouched), crates/kads-job/tests/run_fix.rs (two tests appended).
- NOT changed: instances/zene/repo.toml (PY knob file absent), spec/DECISIONS.md, spec/parity/*, spec/TRACEABILITY.md, examples/.

## Tests added (13)

kads-train/tests/conflict_forecast.rs (7, Python names): test_fresh_branch_has_no_overlap, test_base_moving_under_a_branch_is_seen_only_for_shared_files, test_files_shared_between_waiting_branches, test_generated_registries_are_not_counted, test_order_puts_exposed_first_and_is_stable, test_early_due_needs_enough_stale_and_old_enough, test_knob_absent_means_off.
kads-train/tests/merge_train_freshness.rs (3, Python names): test_off_without_knob, test_gate_returns_reason_and_order_when_enabled, test_a_failing_forecast_never_stops_the_train. The third was not in the packet list; it is in TEST-PORT as PORT, so it is included.
kads-train/tests/train.rs (1, new name): freshness_early_train_is_due_only_with_the_knob. Wiring check: NotDue without the knob, the dry run reached with it, and the why_train lines.
kads-job/tests/run_fix.rs (2, new names): py_freshen_previously_merged_skipped (knob on), py_freshen_previously_merged_needs_the_knob (knob absent: base merged as before).

## TEST-PORT deltas (rows only; summary lines are NOT updated, so they are now stale)

- Conflict forecast (qwen/test_conflict_forecast.py): 7 GAP -> 7 COVERED. Section counts in the checklist ("0/0/0/0/7") and the "GAP (7)" bullet are now stale.
- Merge train freshness (qwen/test_merge_train_freshness.py): 2 GAP -> COVERED, 1 PORT -> COVERED. Checklist bullet "Merge train" (GAP 12, PORT 4 for the whole merge-train group) and the per-file count "3: 0/1/0/0/2" are now stale: the file is 3 COVERED.
- Freshen (qwen/test_freshen.py): 1 GAP -> COVERED ("previously merged branch skipped"). Checklist bullet "GAP: 1 check" is now stale. The COVERED row carries the caveat that the skip is knob-gated.

## Assumptions and open points

- Freshen skip is knob-gated (`[train.freshness].enabled`). The live PY freshen() skips always, and TEST-PORT lists the skip as an open owner decision. If the owner says "always", drop the `freshness_skip_on` condition in kads-job/src/run.rs and update the two tests.
- `test_knob_absent_means_off` maps the PY file-absent rule onto a TOML table: absent table, or a table without `enabled`, is off. Marked COVERED as the analogue; it is not the same input kind.
- Forecast git calls: about five git processes per candidate per run (merge-base, rev-list, two diffs, show), run in the train worktree. PY does the same. Not measured on a real backlog.
- The GENERATED pattern is the Python list, hard-coded. It is not read from `train.generated_files`, which for zene names other files.
- Early-due uses commit age for `min_wait_h` (PY does the same); `accepted.at` is not used.
- A forecast on an unreadable repo is an error here; the Python code silently treated failed git calls as empty. The tests use a missing directory, not a mock.
- Not verified: an end-to-end train on the real zene repo (no run against the product worktree); `kads why --train` on the real instance (it reads the product worktree). The early-train path is verified only in dry-run mode.
