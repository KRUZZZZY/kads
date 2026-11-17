# Lane z8a2-sweepfix: Terra sweep gate fidelity (D-60)

## Decision entry (for spec/DECISIONS.md; not edited in this lane)

| ID | Decision | Why | Status |
|---|---|---|---|
| D-60 | Three fidelity fixes to the D-57 Terra gate. (a) The waiting rule is the Python `terra_priority.snapshot()` rule: with no kv record for a kind, a SUMMARY on disk satisfies it and a missing SUMMARY makes it wait; a `running` or `error` record waits; a `failed` record is done only with a SUMMARY written after its start; a `complete` record needs its SUMMARY when `[sweep_gate].summary` is set. (b) The expression language has a `starts_with` operator: a case-sensitive string prefix, false for a non-string or missing operand. The instance `item_filter` is the Python `is_terra` rule, `unit.cluster starts_with "gui-" or unit.angle == "gui-sweep"`; `unit.terra` is no longer in it. (c) Every dispatch view (the tick, `kads rank`, the `kads-ui` status snapshot, the MCP `why` tool) loads its world through `kads_train::sweep::dispatch_world`, which sets the `sweep_exclusive` signal exactly as the tick does. | (a) With the D-57 rule a policy with no kv records stopped all dispatch, although the Python runner had left the SUMMARY files on disk. (b) The instance could not express the Python rule and relied on an importer flag. (c) The status view showed lanes as runnable that the tick refused, because only the tick set the signal. | proposed (lead to confirm) |

## Changes (all under WORK)

- `crates/kads-core/src/expr.rs`: `CmpOp::StartsWith`, keyword `starts_with`, eval arm, three unit tests.
- `crates/kads-train/src/sweep.rs`: waiting rule rewritten to the PY rule (no-record branch only checks the
  SUMMARY; record branch unchanged in meaning); new `dispatch_signal` and `dispatch_world`.
- `crates/kads-train/Cargo.toml`: new dependency `kads-dispatch` (no cycle: dispatch depends on core, store, quota only).
- `crates/kads-ui/Cargo.toml`: new dependency `kads-train` (no cycle: train does not depend on ui).
- `crates/kads-cli/src/dispatch_cmds.rs`: `tick` and `rank` load through `dispatch_world` (the inline signal code moved out of `tick`).
- `crates/kads-ui/src/snapshot.rs`: `snapshot()` loads through `dispatch_world`; `World` import dropped.
- `crates/kads-mcp/src/tools.rs`: MCP `why` loads through `dispatch_world`; `World` import dropped.
- `instances/zene/policy.toml`: `[sweep_gate].item_filter` set to the PY rule; the Gap comment replaced.
- `CONFIG.md`: grammar and operator bullet for `starts_with`; `[sweep_gate].item_filter` and `.summary` rows updated.

## Existing tests

No existing test was changed. Checked: every existing terra_gate test that reaches the waiting rule has a
record for the kind (env() and train_store() always record), so none encoded "no record = waiting" in a way
the new rule breaks. The one that touches a missing summary (`test_missing_sweep_blocks_even_with_no_bugs_yet`,
`test_a_sweep_that_never_wrote_its_summary_still_waits`) keeps its meaning under the PY rule.

## Tests added (12)

- `crates/kads-core/src/expr.rs` (unit tests):
  - `starts_with_is_a_case_sensitive_string_prefix`
  - `starts_with_on_a_non_string_or_missing_name_is_false`
  - `starts_with_combines_with_the_other_operators`
- `crates/kads-train/tests/terra_gate.rs` (PY waiting-rule cases):
  - `test_no_marker_with_a_summary_is_not_waiting`
  - `test_no_marker_and_no_summary_is_waiting`
  - `test_running_marker_with_an_old_summary_is_waiting`
  - `test_failed_marker_with_an_old_summary_is_waiting_not_done`
  - `test_complete_marker_with_a_summary_is_not_waiting`
- `crates/kads-dispatch/tests/sweep_gate.rs` (instance item filter, PY rule):
  - `a_gui_cluster_is_a_terra_finding_under_the_python_rule`
  - `a_cluster_that_only_contains_gui_or_differs_in_case_is_not_terra`
  - `a_gui_sweep_angle_is_terra_under_the_python_rule_without_a_cluster`
- `crates/kads-ui/tests/snapshot.rs` (visibility):
  - `status_snapshot_shows_the_sweep_gate_refusal_while_exclusive`

## TEST-PORT and TRACEABILITY

No row changed. The new tests cover PY cases that have no `def test_` of their own in
`qwen/test_terra_priority.py` (the waiting rule is inside `snapshot()`), so no TEST-PORT row becomes fully
covered. No count line changed. Count delta per section: none.

## Red checks

- Visibility: with `snapshot.rs` temporarily reverted to a bare `World::load`, `status_snapshot_shows_the_sweep_gate_refusal_while_exclusive`
  fails (`left: "quota_window"`, `right: "sweep_gate"`). The file was restored and compared byte-for-byte.
- Waiting rule: not run in red. Under the old code a kind with no record always waits, so
  `test_no_marker_with_a_summary_is_not_waiting` fails by construction; this was reasoned, not executed.

## Commands and results

- `cargo test --workspace --no-fail-fast` (log `target/w-test2.out`): EXIT=101 because of the one known
  lane-only failure. Totals: 1101 passed, 1 failed. The failure is `kads-mcp` `socket_round_trip_handshake_then_messages`
  (`path must be shorter than SUN_LEN`), which LANE-RULES names as lane-only; not touched.
  The same count with the 12 new tests removed is 1090, matching the lead's stated lane-start count.
- `cargo test --workspace` without `--no-fail-fast` (log `target/w-test1.out`): stops at the same kads-mcp binary, EXIT=101.
- `cargo clippy --workspace --all-targets -- -D warnings` (log `target/w-clippy.out`): EXIT=0.
- `cargo test -p kads-cli --test parity` (log `target/w-parity.out`): EXIT=0, 2 passed. `spec/parity/` not changed.
- Shadow config check: `cp -r instances/zene target/tmp/shadow-<ts>`, then `target/debug/kads --home <shadow> config check`:
  `config ok (de1e217ef3b7)`, EXIT=0. It also printed seven warnings about lanes and tiers with no enabled lane
  and a `max_open 0` note on `train-sol`. None names the sweep gate, and none came from this change as far as the
  diff shows; not compared against a base run.

## Not verified or assumed

- The item filter's `unit.cluster` depends on the store's unit data carrying `cluster`. `bug_row` in
  `kads-cli/src/import.rs` sets `u.data = row.clone()` (line 605), so a bug-inventory row with `cluster` keeps it.
  Whether the Terra queue (`research/reviews/terra-gui/queue`) is imported at all, and with which fields, is not verified.
- `unit.terra` was dropped from the filter because the PY `is_terra` has no such flag (PY sets `terra_priority` on
  queue rows, not `terra`). If the owner wants data.terra units kept as Terra findings, add it back as one more `or` term.
- The ranking term `terra` still reads `data.terra`; that is unchanged.
- `World::load` callers in `kads-job` (`pipeline.rs:504`, `subagent.rs:94`) were not changed. They judge pipeline steps,
  not lane starts; not checked further.
- The shadow config check did not run a real tick on a populated store, so the gate's live behaviour on the instance is
  covered only by the unit and snapshot tests, not by a run against the instance data.
