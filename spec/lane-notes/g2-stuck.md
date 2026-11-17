# Lane g2-stuck: notes for the lead

Packet: port the log-content loop detector (PY `qwen/stuck_detector.py`) and the scope guard (PY
`qwen/scope_guard.py`), with their tests. Decision D-68 below. No commits, no pushes, no model calls.

## D-68 entry (for WORK/spec/DECISIONS.md; not edited here)

| Decision | Why | Status |
|---|---|---|
| D-68 | Log-content loop detector and the scope guard, ported from `qwen/stuck_detector.py` and `qwen/scope_guard.py` (research/code-factories, 2026-10-25). (a) `[reliability.loop_guard]` (kads-core `LoopGuardCfg`; `enabled` false by default; the other keys have the PY defaults). `kads-adapters/src/loop_guard.rs` is the pure detector: normalisation (ANSI, hex, timestamps, whitespace), repeat, cycle and error-loop verdicts, a tail-only read, and `Watch`, which is off when disabled, reads the log at most once per `check_every_s`, and reports once per session. `adapter::run` polls it in its wait loop beside the output-silence watchdog. A verdict appends one `[kads] looks stuck` line to session.log. With `action = "stop"` it also sets `StopReason::LoopDetected`, which counts as an attempt, does not rest the model, and restarts the session in supervise, as a context cap does. (b) `[scope_guard]` (kads-core `ScopeGuardCfg`; off by default) adds one submit-check row, "patch stays inside the finding's scope", only when it has something to say: WARN, or FAIL with `fail = true`. Product files are the `[negctl]` product globs. Feature units are not checked. The helper is `kads-job/src/scope_guard.rs`. (c) The zene instance mirrors both Python knob files, which exist: STUCK-DETECTOR.json (enabled, action "log") and SCOPE-GUARD.json (enabled, fail false). `[scope_guard].max_product_lines` is 200, the same value as `[prompt_vars].scope_max_product_lines`. | Ports Python knobs as KADS config. The PY docstring records a looping session that the silence watchdog never stops, which burned usage for hours. Both features are off unless configured, so behaviour is unchanged when the keys are absent. | proposed (lead to confirm) |

## Files changed (against base/)

- Code: `crates/kads-core/src/config/policy.rs` (LoopGuardCfg, Reliability.loop_guard),
  `crates/kads-core/src/config/repo.rs` (ScopeGuardCfg, RepoFile.scope_guard),
  `crates/kads-core/src/config/validate.rs` (action must be log or stop; counts must be at least 1; one test),
  `crates/kads-adapters/src/loop_guard.rs` (new), `crates/kads-adapters/src/lib.rs`, `crates/kads-adapters/src/types.rs`
  (StopReason::LoopDetected, counts_as_attempt, Caps.loop_guard), `crates/kads-adapters/src/adapter.rs` (watch hook),
  `crates/kads-cli/src/runners.rs` (caps take the policy loop_guard),
  `crates/kads-job/src/scope_guard.rs` (new), `crates/kads-job/src/lib.rs`, `crates/kads-job/src/checks.rs`
  (SubmitInput.scope, the scope row), `crates/kads-job/src/run.rs`, `crates/kads-job/src/agent_run.rs`,
  `crates/kads-job/src/check_run.rs` (scope callers), `crates/kads-job/src/duet.rs` (accept list),
  `crates/kads-job/src/agent_run/supervise.rs` (restart on loop).
- Tests: `crates/kads-adapters/tests/loop_guard.rs` (new, 11), `crates/kads-job/tests/scope_guard.rs` (new, 7),
  `crates/kads-job/tests/checks.rs` (one literal gained `scope: None`; no assertion touched).
- Instance: `instances/zene/policy.toml` (`[reliability.loop_guard]` enabled, action log), `instances/zene/repo.toml` (`[scope_guard]` enabled, fail false, max_product_lines 200).
- Docs: `CONFIG.md` (rows for `[scope_guard]` and `[reliability.loop_guard]`), `spec/TEST-PORT.md` (18 rows), `spec/TRACEABILITY.md` (F-141, F-146 rows).
- Not touched: `spec/DECISIONS.md`, `spec/parity/`, all `base/`, other lanes.

## Tests added (names match the PY test names)

kads-adapters/tests/loop_guard.rs: test_progress_is_not_stuck, test_same_line_repeated_is_flagged,
test_timestamps_and_hashes_do_not_hide_a_loop, test_two_step_ping_pong, test_repeated_error_between_other_work,
test_short_lines_are_ignored, test_short_loop_below_threshold_is_fine, test_check_log_reads_only_the_tail,
test_off_without_knob, test_watch_reports_once_and_respects_interval,
test_run_session_stops_a_looping_session_only_when_action_is_stop (runs a real session through adapter::run with a shell script).

kads-job/tests/scope_guard.rs: test_off_or_no_finding_file_says_nothing, test_neighbourhood_is_in_scope,
test_wandering_patch_is_listed, test_files_named_in_the_report_are_allowed, test_large_patch, test_fail_mode,
test_row_appears_in_the_pre_submit_check_only_when_enabled (runs checks::submit_check on a temp git repo).

kads-core config/validate.rs: loop_guard_action_and_counts_must_be_sane (new, not a PY port).

## TEST-PORT count deltas (rows only; no count or summary line changed)

- qwen/test_stuck_detector.py: 11 rows GAP -> COVERED.
- qwen/test_scope_guard.py: 7 rows GAP -> COVERED.
- Stale summary text the lead should update (not changed, per LANE-RULES): TEST-PORT line 110 `stuck_detector.py (11: 0/0/0/0/11)`
  and line 149 `scope_guard.py (7: 0/0/0/0/7)`; the "Covers" paragraphs of both sections (they still say content detection
  and the scope row are not built); the bottom GAP index lines 730-731 (`[GAP] test_scope_guard.py::all 7 tests`,
  `[GAP] test_stuck_detector.py::all 11 tests`).
- TRACEABILITY summary line 289 (MUST rows DEFERRED, 28) still lists F-141; it is now 27.

## Commands and exit codes (from WORK)

- `cargo build --workspace --all-targets` (after the edits): EXIT=0 (target/w-build2.out), no warnings.
- `cargo test -p kads-adapters --test loop_guard`: EXIT=0, 11 passed (target/w-lg.out).
- `cargo test -p kads-job --test scope_guard`: EXIT=0, 7 passed (target/w-sg.out).
- An earlier `cargo test --workspace` (without --no-fail-fast, log since overwritten) stopped at kads-mcp with the known lane-only failure, so the rest of the workspace did not run in that pass.
- `cargo test --workspace --no-fail-fast`: EXIT=101, target/w-test-all.out. Summed "test result:" lines: **1231 passed, 1 failed**. The one failure is `kads-mcp` `socket_round_trip_handshake_then_messages`: "path must be shorter than SUN_LEN" (the known lane-only failure; not fixed). 1231 + 1 = 1232 total: the lane-start 1213 plus 19 new tests. The lane-start 1213 is consistent with 1212 passing plus the same known failure.
- `cargo test -p kads-cli --test parity`: EXIT=0, 2 passed (target/w-parity.out). `spec/parity/` unchanged.
- `cargo clippy --workspace --all-targets -- -D warnings`: EXIT=0 (target/w-clippy.out). One earlier lint in the new test was fixed before this run.
- Shadow config check: `S=target/tmp/shadow-<ts>; cp -r instances/zene $S; ./target/debug/kads --home $S config check` -> `config ok (d241858619b7)`, EXIT=0. It also prints lane/tier coverage warnings. I did not compare those with base.

## Open points for the lead

1. Stop routing: a stop is `Killed { LoopDetected }`, counted as an attempt and restarted in supervise. This mirrors ContextCap. PY says a stop "counts as a normal attempt" but does not say what replaces the session. Check the restart choice in supervise.rs. No test covers the supervise branch.
2. WARN rows do not reach the implementer. `run.rs` and `agent_run.rs` build the bounce text from `failures()` only, so with `fail = false` the scope row is in the stored result JSON but not in the bounce. PY's render text showed WARN rows too. This is the same as the other WARN rows. Changing it is a behaviour decision for the lead.
3. The scope product test uses the `[negctl]` product globs, not PY's hard-coded `src/ include/ plugins/` prefixes. The zene globs are equivalent (`src/**`, `include/**`, `plugins/**`).
4. Rule, as specified: "reports once per interval" was implemented as PY does. The verdict is reported once per session, and the log is read at most once per `check_every_s`.
5. The instance prompt `instances/zene/prompts/misc-scope-guard-notes.md` is a PORT-GAP file that KADS does not render. The detail text comes from Rust (`scope_guard::evaluate`). That file is unchanged.
6. Not verified: a real session on a live zene run; the loop guard only ran against shell scripts in tests. The scope guard only ran on temp repos, not on a real zene branch. The stop-path restart in supervise is untested.
7. The loop guard's default `enabled = true` is in the instance only (mirrors PY). The `kads init` example config (`examples/zene`) was not changed, so it stays off.
8. F-146 is marked DONE with the content rule added. F-141 is marked DONE. The lead should confirm both, since F-141 was a MUST that had been DEFERRED pending an owner decision.
