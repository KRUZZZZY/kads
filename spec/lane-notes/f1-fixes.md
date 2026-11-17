# Lane f1-fixes: notes

Lead packet items 1-3 (freshen skip, configure args, duet review history). Decision D-70 below.

## D-70 (proposed, for the lead to confirm)

| ID | Decision | Why | Status |
| --- | --- | --- | --- |

| D-70 | Three small fixes from the f1 packet. (1) `[train] freshen_skip_merged` (bool, default false, `TrainCfg` in `kads-core/src/config/repo.rs`) is the skip of D-67: a fix branch a train already merged is not freshened again. It is its own key, independent of `[train.freshness]`; the freshness table no longer gates the skip. `kads-job/src/run.rs` `attempt()` reads it; `merged_by_train` is unchanged. The zene instance sets it `true`, citing PY `qwen/qwenfix.py:1162` (freshen) and `:1178` (the merge-subject check that skips a merged branch). Absent or false: unchanged behaviour. (2) `[train.handoff].configure_args` (`Vec<String>`, default empty) gives the configure options inline, one `-D...` argument per entry. `kads-train/src/handoff.rs` `configure_command` uses it when set, else reads `configure_file` as before. Setting both is refused, and a non-`-D` entry is refused, in `kads-core/src/config/validate.rs` `handoff_configure`. The zene instance sets `configure_args` (58 entries, copied 2026-11-17 from PY `qwen/FIX-CMAKE-ARGS`, checked equal to the file's `-D` lines) and comments out `configure_file`. (3) `instances/zene/prompts/duet-lead-review.md` renders `duet.history` (the packet history before this packet, one line each, or `(none yet)`) only when `duet.lead_resumed` is not set. `kads-job/src/duet.rs` `review()` now puts `history` on the review turn's duet object (the final turn already had it). PY gave the history to a fresh lead only, in its lead-context (`duet/duet.py:194-199`). | (1) The D-67 skip was gated on `[train.freshness]`, so the freshness forecast and the skip could not be set apart; PY `freshen()` skips always, and the owner decision left open in TEST-PORT is now settled by the knob being explicit and off by default. (2) The live Python checkout is retired after cutover, so the instance must not read `FIX-CMAKE-ARGS` at run time; the inline form keeps the same configure line. (3) A fresh lead had no packet history on review turns (D-65 note); the resumed guard matches PY, so a resumed lead does not see it twice. | proposed (lead to confirm) |

## Changes

- `crates/kads-core/src/config/repo.rs`: `TrainCfg.freshen_skip_merged` (default false); `HandoffCfg.configure_args` (default empty).
- `crates/kads-core/src/config/validate.rs`: `handoff_configure()` called from `repo()`: refuses `configure_file` with `configure_args` together, and a `configure_args` entry not starting with `-D`.
- `crates/kads-job/src/run.rs`: the freshen skip reads `cfg.repo.train.freshen_skip_merged`; `freshness_skip_on` removed. The `git_as` doc line, which had been sitting above `freshness_skip_on`, is back above `git_as`.
- `crates/kads-train/src/handoff.rs`: `configure_command` uses `configure_args` when set.
- `crates/kads-job/src/duet.rs`: `review()` inserts `history` into the review duet object.
- `instances/zene/repo.toml`: `[train] freshen_skip_merged = true` with a PY-citing comment; `[train.handoff]` `configure_args = [...]` (58 entries, dated comment, source named), `configure_file` commented out.
- `instances/zene/prompts/duet-lead-review.md`: history block guarded by `duet.lead_resumed is not defined`; header comment updated.
- `CONFIG.md`: rows for `[train].freshen_skip_merged` (replaces the `[train.freshness] (freshen)` row), `[train.handoff].configure_args`, and the `configure_file` row now says it is refused with `configure_args`.

## Tests added or changed

- `crates/kads-job/tests/run_fix.rs`
  - `py_freshen_previously_merged_skipped`: now sets `train.freshen_skip_merged = true` instead of `[train.freshness]`. Same assertions.
  - `py_freshen_previously_merged_needs_the_knob`: unchanged (absent config, base merged in).
  - NEW `py_freshen_skip_is_independent_of_the_freshness_table`: `[train.freshness]` enabled, skip off, base is merged in.
- `crates/kads-train/tests/handoff.rs`
  - NEW `inline_configure_args_give_the_same_configure_line_as_the_file`: file with comments, indented lines and a line with spaces versus the same options inline; equal configure command, starts with the expected prefix, ends `-DWANT_WASM=OFF`.
- `crates/kads-core/tests/handoff_configure.rs` (NEW file, 4 tests): `inline_args_load_in_order_and_absent_means_empty`, `configure_file_alone_still_loads`, `configure_file_and_configure_args_together_are_refused`, `an_inline_entry_that_is_not_a_d_option_is_refused`.
- `crates/kads-job/tests/duet.rs`
  - NEW `a_fresh_lead_review_shows_the_packet_history_and_a_resumed_one_does_not`, using the shipped `instances/zene` templates through the helper `shipped_review_prompts`. Fresh lead: brief present, `(none yet)` on packet 1, packet P1's line on packet 2. Resumed lead (plan turn carries a session id): no brief, no history, on both reviews. The resumed case also proves the resume state the test relies on, because `<brief>` is absent only when the lead is resumed.
- `crates/kads-core/tests/config_doc.rs`: `CONFIG_FIELDS` gains `configure_args` and `freshen_skip_merged` (the doc guard lists every serde field).

## Count deltas (TEST-PORT / TRACEABILITY)

None. No count or summary line changed. `spec/TEST-PORT.md` was not edited.

Rows the lead may want to update by hand (row text, not a GAP status, so left alone per the lane rules):
- `spec/TEST-PORT.md` line 285, `py_freshen_previously_merged_skipped` row: its caveat says "with `[train.freshness]` enabled" and "KADS skips only with the knob, pending the owner decision". It now reads `[train] freshen_skip_merged`, and D-70 settles the decision.
- `spec/TEST-PORT.md` line 73 (freshen gap note): "Owner decision on whether a train-merged branch may still take the base" is answered by D-70 and the instance's `freshen_skip_merged = true`.

## Observations, not changed

- The two skip rules are not the same test. KADS (`merged_by_train`) asks whether an accepted head of the branch is an ancestor of the fix base. PY (`qwenfix.py:1178`) asks whether the fix base log has a `Merge <branch> ` commit. They can disagree, for example when the train merged a head that has no accepted row, or when the merge commit has another subject. Not changed here (out of scope for the packet); worth a look if the lead wants PY parity on this rule.
- The built-in review text (`REVIEW_TEMPLATE` in `duet.rs`) does not render history. Only the shipped template does, as the packet asked.

## Verification

Run from WORK. See the final report for exit codes and totals.

- `cargo test --workspace --no-fail-fast` (log target/w-workspace-test2.out): EXIT=101. Totals 1305 passed, 1 failed. The one failure is kads-mcp `socket_round_trip_handshake_then_messages` ("path must be shorter than SUN_LEN"), the known lane-only failure. Not fixed.
- `cargo clippy --workspace --all-targets -- -D warnings` (log target/w-clippy.out): EXIT=101, stopped at kads-cli lib test: `runners.rs:250` "items after a test module". `runners.rs` is byte-identical to base/, so this is pre-existing.
- `cargo clippy -p kads-core -p kads-train -p kads-job --all-targets -- -D warnings` (log target/w-clippy2.out): EXIT=101. The only lint is `kads-job/src/subagent.rs:286` (`unnecessary_lazy_evaluations`), a file identical to base/. No lint in the files this lane changed.
- Shadow config check: `target/debug/kads --home target/tmp/shadow-1794883766 config check` prints `config ok (843c0c9fd92d)`, EXIT=0. Warnings only (tiers and roles with no enabled lane).
- Targeted test binaries (config_doc, handoff_configure, handoff, run_fix, duet): all pass (1 + 4 + 15 + 18 + 12).
- Not verified: the rendered review prompt was checked by test assertions, not by reading a full rendered prompt. The PY-vs-KADS skip rule difference is noted, not tested.
