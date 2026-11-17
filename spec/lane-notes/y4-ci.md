# Lane y4-ci notes (CI back on, push guard, candidate pushes)

## Decision (for the lead to merge into spec/DECISIONS.md)

| ID | Decision | Why | Status |
| --- | --- | --- | --- |
| D-82 | Hosted CI is on again for the zene instance (owner 2026-11-17, supersedes the 2026-10-29 stop). (a) Push-target guard, fail closed, in code: `kads-core/src/config/policy.rs` `ci_push_refusal` and `ci_argv_refusal` run before any `[ci].command` and at config check (`validate.rs` `ci`, with sample values). A push is refused unless its destination is `ci/...` (short or `refs/heads/ci/...`) or a `refs/tags/v...-test...` tag with no `/`, never `main`/`master`; the argv may not hold `--force*`, `--mirror`, `--delete`, `--prune`, `--receive-pack`, `--exec`, `--repo`, a short-option cluster with `f` or `d`, a `+` or `:` refspec, or `origin`; every refspec destination must be allowed and one must be the reference; the remote is not `origin`, is the new `[ci] remote` when set (a `git push` names it; any other argv must contain it). Refusal is status `refused`, an event and a notice; nothing runs. (b) `[ci] push_on` (default `["promoted"]`, today's behaviour; the instance sets `["promoted", "candidate"]`). `candidate`: the train pushes its candidate sha after its merges and pending repairs (D-58 order) and before its bar (`kads-train/src/train.rs` step 9b, after the build loop), once per (train, sha), ref `ci/<train_short>-<sha12>`, without waiting for CI. It calls `ci::push_candidate` -> `submit_candidate`, which skips the train-lock check (the train holds the lock) and the fix-base check. Secret scan first, same as promoted. A failure is a note on the train, never an error. A dry run pushes nothing. The poll watches a candidate record (`CiRecord.candidate`, serde default false) while it is the last record, even when it is not the fix base. (c) Instance: `[ci] enabled = true`, `push_on`, `remote = "product"`; policies `ci-push` and `ci-watch` enabled with the owner note; schedule job `ci-watch` enabled (5m). The lead's 2026-11-17 timer notes are removed from both policy notes. | Owner decision 2026-11-17: CI back on, push `ci/*` and `v*-test*` to the product remote as often as possible, never main/origin/force, secret scan first, agents fix CI failures. A git-only guard would have let a config mistake push to main; the guard is in code so config cannot turn it off. Candidate pushes let CI fail before promotion, so urgent CI units appear sooner. | proposed (lead to confirm) |

## Files changed (against lane base)

- `crates/kads-core/src/config/policy.rs`: `CiCfg.push_on`, `CiCfg.remote`; `ci_destination_allowed`, `ci_refname_ok`, `ci_push_refusal`, `ci_argv_refusal`, `ci_fill`; module `ci_guard_tests` (14 tests).
- `crates/kads-core/src/config/validate.rs`: `ci()` checks `push_on` words, `remote` not origin, the sampled ref_template and command against the guard; imports; tests `ci_push_guard_refuses_bad_commands_and_refs_at_config_check`, `ci_push_on_takes_only_promoted_and_candidate`.
- `crates/kads-train/src/ci.rs`: `CiRecord.candidate`; `submit` (promoted, `push_on` gate) and `submit_candidate` both call `push_for` (guard, record, checkout, scan, push); `push_candidate` (train entry point, reads a dispatch world only when CI is on and `push_on` lists candidate); `refused` added to the notified statuses.
- `crates/kads-train/src/ci_watch.rs`: `poll` accepts a candidate record that is not the fix base.
- `crates/kads-train/src/train.rs`: `Opts.cfg`; step 9b calls `ci::push_candidate` after the build loop, before the bar; `use crate::ci`.
- `crates/kads-train/tests/ci_lane.rs`: 12 new tests (see below).
- `instances/zene/policy.toml`, `instances/zene/schedule.toml`: CI on (see D-82 (c)).
- `CONFIG.md`: `push_on`, `remote`, the push guard row; Submit bullet of the command contracts.
- `OPERATIONS.md`: CI paragraph rewritten; cutover note (stop `zene-train-ci.timer` and `zene-train-backup.timer` at cutover; not stopped here).

No file under `spec/parity/` changed. `spec/DECISIONS.md` not edited (D-82 above). No Python file touched.

## Tests added

kads-core `config::policy::ci_guard_tests` (unit): `ci_branches_and_v_test_tags_are_allowed`, `other_destinations_are_refused`, `a_plain_ci_push_is_allowed`, `a_destination_outside_ci_is_refused_before_argv`, `force_and_mirror_and_delete_are_refused`, `plus_and_colon_refspecs_are_refused`, `a_refspec_to_main_is_refused_even_with_a_ci_reference`, `origin_is_refused_as_the_remote`, `a_configured_remote_must_be_the_one_pushed_to`, `a_non_git_argv_must_name_the_configured_remote`, `a_push_that_never_names_the_reference_is_refused`, `receive_pack_and_exec_are_refused`, `an_empty_argv_is_refused`, `ci_fill_replaces_known_names_only`.

kads-core `config::validate` (config check): `ci_push_guard_refuses_bad_commands_and_refs_at_config_check`, `ci_push_on_takes_only_promoted_and_candidate`.

kads-train `tests/ci_lane.rs` (fake scripts, throwaway git repo): `a_candidate_is_pushed_once_per_sha_and_the_record_says_so`, `a_candidate_push_is_not_blocked_by_the_train_lock_the_train_holds`, `a_candidate_is_skipped_when_push_on_does_not_list_it_and_a_promoted_is_skipped_when_it_is_not_listed`, `a_promoted_push_still_happens_under_the_default_push_on`, `with_both_listed_the_promoted_step_does_not_push_the_same_sha_again`, `a_candidate_scan_failure_blocks_the_candidate_and_the_promoted_push_of_that_sha`, `a_candidate_push_failure_is_recorded_and_returns_normally`, `a_refused_destination_never_runs_the_scan_or_the_push`, `a_forced_push_argv_is_refused_before_any_command_runs`, `the_watch_follows_a_candidate_that_is_not_the_fix_base`, `a_promoted_record_that_is_no_longer_the_fix_base_is_not_watched`, `the_train_candidate_step_pushes_only_when_push_on_lists_candidate` (uses the instance config with the lab's fake commands).

Not covered by a test: the train-level call in `run_locked` step 9b itself (a full train run with CI on). Covered only through `push_candidate`, which the last test calls.

## Results (from WORK)

- `cargo test -p kads-core -p kads-train`: 469 passed, 0 failed (log `target/w-test1.out`; ci_lane alone 38 passed, `target/w-test2.out`).
- `cargo test --workspace`: EXIT=0, summed `test result:` 1376 passed, 0 failed (log `target/w-test-ws.out`). This includes `kads-cli --test parity` and the kads-mcp socket test, which did not fail in this lane run.
- `cargo clippy --workspace --all-targets -- -D warnings`: EXIT=0 (log `target/w-clippy.out`).
- Shadow `config check`: `target/tmp/shadow-1794935671`, prints `config ok (2023ead4dfc0)`, EXIT=0, with warnings only (log `target/w-config-check.out`). The warnings are old: lane train-sol max_open, tiers bug-easy/bug-urgent/bug have no enabled lane, roles integrate and patrol-scan not served.
- Shadow `kads --home <shadow> why --train` (log `target/w-why-train.out`): `ci: submit allowed (push policy ci-push active)`, `ci: watch allowed (watch policy ci-watch active)`, `ci run: nothing submitted`. Terra gate on for 050/m0-train-35 blocks the next train, so the shadow would not run one.

## Lane routing for CI units (read, not changed)

- A CI unit is `UnitKind::Bug`, `ci = true`, `urgent = true`, `priority = 0`, no `tier` (`ci_watch.rs` `queue_bug`).
- Kind check: `LaneKind::Bug` accepts Bug, and `LaneKind::Ci` accepts any `ci` unit (`kads-core/src/model.rs:121`). Ordering: `engine.rs:1625` puts `ci || urgent` first, so the ranking term is already first.
- Tier check: `engine.rs:1410` `tier_admits` with `tier = None` admits only a lane with no `tiers`, or with `urgent_only`, or with `max_pct`.
- **Result: no enabled lane that serves the `fix` role can take a CI unit.** The enabled fix-capable lanes are all `kind = "feature"` (`duet-features`, `duet-opus-deepseek`, `duet-deepseek-haiku`, `duet-sonnet-deepseek`, `duet-sonnet-haiku`), and a feature lane rejects a Bug. The only enabled lanes that accept a Bug are `luna-qa` (role `review`, a reviewer), `clef` (role `triage`) and `train-sol` (role `train-supervise`), each with `kind = "any"` and no tiers. None of them serves `fix`. The bug-capable fix lanes (`urgent-1`, `urgent-2`, `haiku-urgent`, `sonnet-urgent` with `urgent_only`, `haiku-bugs`, `haiku-bugs-2`, `duet-bugs`, `sonnet-escalated`) are all `enabled = false`. So a CI unit is queued and held until an urgent-bug lane is enabled. Per the brief, lanes were not changed. The lead should decide whether to enable `haiku-urgent` or `sonnet-urgent` (both `urgent_only`, which admits any urgent unit whatever its tier).

## Things the lead should check

1. A candidate record is watched while it is the last record, even after its train fails the bar and is never promoted. Its runs can keep queuing urgent CI units, and the poll keeps running a read-only `gh` call every 5 minutes until the next submit. This follows the brief ("watch its runs as for promoted trains") but may not be wanted.
2. The candidate sha is HEAD after the build loop. A build that fails with no revert left ends the train before the push, so such a train pushes no candidate.
3. Build reverts can move HEAD. The promoted push uses the promoted sha, so a candidate and the promoted tree can differ. Then both are pushed (different refs), which matches "once per candidate sha".
4. `why --train` does not print `push_on` or `remote`. The brief did not ask for it. Not added, so no existing why output changed.
5. Config check now errors on an unsafe `[ci].command` or `ref_template` even while `[ci] enabled = false`. The existing test `ci_with_known_placeholders_loads` (a `git push product` command with no remote) still passes.
6. Not verified: a live push, any real `gh` call, any real secret scan. All checks use fake scripts in temp dirs, and no git push was run.
