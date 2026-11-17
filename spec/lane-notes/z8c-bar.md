# Lane z8c-bar: notes for the lead

Packet: train-testing pieces from the PY bunny-fix runtime (A bar and command runtime, B OOM
dedupe, C version ledger, D evidence record). Everything is local. Nothing pushed, no commits.

## Decision D-59 (for spec/DECISIONS.md; not edited here)

| D-59 | Merge-train runtime hardening, ported from PY merge_train and train_versions and train_backup. (a) The bar is judged by `judge_bar` (kads-train/src/train.rs): no ctest summary, zero tests, a timeout or resource exit code, a summary whose failed count differs from the parsed failures, or an exit code that disagrees with the parsed failures, all refuse the bar. Failures are parsed from the per-test lines and from ctest's closing list. (b) Train commands (build, bar, focused test, gates) run through `sh_contained` (kads-job/src/checks.rs): the command gets its own session; on timeout or after the shell exits, every process left in that session is killed (rc 124 with `TRAIN COMMAND TIMEOUT`, or the shell's rc). Linux only; elsewhere it is plain `sh`. (c) A per-process resident-memory budget, `[train] process_rss_mb` (0 = off), overridable by `ZENE_TRAIN_PROCESS_RSS_MB`: a process over it kills the session, rc 125, `TRAIN RESOURCE FAILURE`, and the train fails as RESOURCE FAILURE. (d) The OOM halving and floor alert are keyed on the id of the OOM-killed train row (kv `autopilot.bar_oom_train`), so one kill halves once and alerts once. (e) A display-version ledger (kads-train/src/versions.rs, kv `train.versions`) records each promotion under `[train.versions]`; feature clusters or branches advance the feature number, other promotions bump the revision; it advances only from the promoted base and never relabels a commit; it is off when the table is absent. (f) `train_record` (kads-train/src/backup.rs) writes a local record: the ledger, per promoted train its row, its sha, and its bar log gzip'd with mtime 0 and indexed by SHA-256 of the original bytes; it fails closed without ledger history. Nothing is pushed. |

(Table format is `| D-id | decision |`. The last row in spec/DECISIONS.md at this lane's start was D-57; D-59 is the number the brief gave, so D-58 may be pending in another lane. Check before merging.)

## Files changed (under WORK)

- crates/kads-job/src/checks.rs: `sh_contained`, `Contained`, `RESOURCE_RC`, `RESOURCE_MARK`, `TIMEOUT_MARK`, `TIMEOUT_RC` made pub. `sh` unchanged.
- crates/kads-job/tests/contained.rs (new): 4 tests.
- crates/kads-train/src/train.rs: bar section uses `judge_bar`; `run_fresh` takes an RSS budget and returns `Contained`; `failing_tests` also reads the closing list; `rss_limit_mb`; version hook before any status moves; `last_oom_train_id`; record details gain `logs`; `bar_tests` module (3 tests).
- crates/kads-train/src/gate.rs: `CommandGate` is a struct with `with_rss_mb`; runs through `sh_contained`.
- crates/kads-train/src/autopilot.rs: `adapt_bar_jobs` keyed on the OOM train id (`OOM_HANDLED_KEY`).
- crates/kads-train/src/versions.rs (new), src/lib.rs (`pub mod versions`, exports of `train_record`, `verify_train_record`, `TrainRecordReport`).
- crates/kads-train/src/backup.rs: `train_record`, `verify_train_record`, gzip, index, walk, helpers.
- crates/kads-train/tests/versions.rs (new): 7 tests. tests/train_record.rs (new): 3 tests. tests/autopilot.rs: one test changed (see below). tests/train.rs: 2 tests appended (16 version hook).
- crates/kads-core/src/config/repo.rs: `TrainCfg.process_rss_mb`, `TrainCfg.versions`, `VersionsCfg`, `VersionSeed`.
- crates/kads-core/tests/config_doc.rs: new field names in CONFIG_FIELDS.
- CONFIG.md: rows for the new keys.
- Cargo.toml (workspace): `flate2 = "1"`. crates/kads-train/Cargo.toml: `flate2`, `sha2`. Cargo.lock updated by cargo (flate2 and its crc32fast, miniz_oxide, adler2 added). Cargo.lock is in WORK and will show in the diff.
- instances/zene/repo.toml: `process_rss_mb = 6144`; a commented `[train.versions]` block (see below).
- spec/TEST-PORT.md: rows and index bullets for the ported tests (per-file sections and index bullets only; no count or summary line changed).

## Test changed (flag for the lead)

crates/kads-train/tests/autopilot.rs::oom_halves_bar_jobs_to_the_floor_and_alerts. The old test called run_autopilot three times with `oom = true` and no new train row, and expected a halving each time. That is the behaviour the packet asked to remove (one kill must halve once). The test now inserts one OOM-killed train row before each halving run (helper `oom_kill`), keeps every original expectation (8->4, 4->2 with the alert, 2->2 with the alert, no OOM no change), and adds two assertions: a repeat run of the same kill changes nothing and alerts nothing. Nothing was weakened, but the test's inputs changed, so please review it.

## Deviations from PY (deliberate)

1. Bar rule: PY accepts only exit 0 or 8. KADS keeps its existing `new_bar_failure_is_pinned_by_reversal` test (exit 1 with a summary and a failing line), so the exit code is not fixed to 0/8. The rule is: not 124/125; summary present; total > 0; summary failed count == parsed failures; exit 0 exactly when none parsed.
2. Failure names: the closing "The following tests FAILED" list is parsed too, as PY does. This also names ctest timeouts, which the per-line regex never matched. Previously a timeout-only failure was "bar exited rc N with no failing test parsed"; now it is a named failure that goes through baseline, focused rerun and reversal. This is a behaviour change on the failure path; it is the PY behaviour.
3. Containment: PY also fails a command as RESOURCE FAILURE when a member is orphaned mid-run. KADS does not: the orphan rule races with whether `sh` execs the command, and the packet only required killing leftovers after the shell exits. Leftovers are killed silently; rc is the shell's.
4. Containment is by session (`setsid`, /proc scan), not by process group. A descendant that calls setsid itself escapes, as in PY.
5. Gates now run contained too (the packet said "the train's commands"). Gate timeouts and leftovers are killed the same way. The RSS budget also applies to gates and to the build; a resource kill during the build counts as a broken build (it can revert a merge), as a non-zero build exit already does.
6. Version seed: the zene instance block is commented out. PY's live TRAIN-VERSIONS.json was read only for its first 40 lines (format). The owner's current promoted train and sha are not known to this lane, and without a seed the first promotion is refused, which would stop trains. Enable the block with a verified seed.
7. Train record is a separate function (`train_record`), not a change to `backup()`. `backup()` is called by kads-cli and its tests; changing it would change behaviour for instances without `[train.versions]`. No CLI command calls `train_record` yet.
8. Train record gaps: no CI status (KADS has no per-commit CI status store in this tree) and no repair patch (no repair table in kads-store migrations). The record says so in its doc comment. TEST-PORT keeps `test_snapshot_pins_source_failure_evidence_and_unmerged_repair_patch` as GAP with that reason.
9. Evidence: only `bar.log` per train (PY: all files with the train prefix). Trains recorded before this change have no `logs` key in `trains.json` details, so they have no evidence entry (missing stays missing).
10. Non-Linux: `sh_contained` falls back to plain `sh` with no budget. This is documented in the function.

## TEST-PORT count deltas (per section; the summary table was not edited)

- qwen/test_merge_train_runtime.py: GAP to COVERED 4 (test_rejects_truncated_and_zero_test_bars, test_timeout_kills_descendant_in_separate_process_group, test_normal_exit_kills_leftover_descendant, test_runaway_memory_is_a_failure); PORT to COVERED 1 (test_rejects_resource_trip_even_with_complete_summary).
- qwen/test_train_versions.py: GAP to COVERED 6.
- qwen/test_train_backup.py: GAP to COVERED 2 (test_compression..., test_missing_validation_history_fails_closed); test_snapshot_pins... stays GAP (partial).
- qwen/test_autopilot.py: GAP to COVERED 1 (test_train_oom_halves...).

Not moved: test_accepts_complete_pass_and_failure already had a COVERED row, pointing at kads-train/tests/train.rs::new_bar_failure_is_pinned_by_reversal. The bar_tests unit test of the same name now asserts it directly; the row note was not edited.

## Results

- cargo build/test of the workspace: `cargo test --workspace --no-fail-fast` log `target/w-test-workspace.out`: 1108 passed, 1 failed. The failure is `kads-mcp socket_round_trip_handshake_then_messages`, "path must be shorter than SUN_LEN" (the known lane-only failure; not fixed).
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0 (log `target/w-clippy.out`).
- `cargo test -p kads-cli --test parity`: exit 0; spec/parity not changed.
- Shadow config check: `config ok (68d0198c4398)`, exit 0. It also prints 7 warnings about lanes and tiers (train-sol max_open, empty tiers, unserved roles). Those come from lanes.toml and tiers, which this packet did not touch.
- New tests: 19 (contained 4, bar_tests 3, versions 7, train_record 3, and 2 version-hook integration tests appended to kads-train/tests/train.rs: a_promoted_train_records_its_display_version, a_refused_version_stops_the_promotion_before_the_fix_base_moves). Baseline 1090 + 19 = 1109 = 1108 passed + 1 failed.
