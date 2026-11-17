# Lane z8d-ci: hosted CI port (decision D-62)

## Decision row (for spec/DECISIONS.md; the lead adds it there)

| D-62 | Hosted CI, ported from `qwen/train_ci.py`, behind named policies. (a) Config: `[ci]` keeps `enabled` and `push_policy` (submit, the only pushing step) and adds `watch_policy` (poll, read-only), `secret_scan`, `command`, `runs_command`, `failed_log_command`, `run_log_command`, `infra_markers`, `ref_template`, `worktree`, `public_ref`, `branch_prefix`, `required_runs`. Every command is an argv with no shell and placeholders from `CI_PLACEHOLDERS` (kads-core `config/policy.rs`); the validator refuses any other `{name}`. Owner stop 2026-10-29: the instance ships `enabled = false` and both named policies `ci-push` and `ci-watch` disabled, with the owner note. (b) Submit (`kads-train/src/ci.rs`): once per (train, sha) for the fix base only, never while the train lock is held. Order: checkout at the sha, secret scan (non-zero, spawn error or empty argv means no push), fix-base recheck, push. The attempt is recorded before any command runs, and a failed attempt is not retried for that sha. Outcome in kv `ci.status`. (c) Watch (`ci_watch.rs`): reads `runs_command` JSON (`workflow_runs[]`, shape in CONFIG.md), classifies each failed run once (kv `ci.handled.<run>:<attempt>`) as infrastructure (notify, no unit) or needs-reproduction (one urgent Bug unit, `ci = true`, `urgent = true`, priority 0, id `ci-` + 16 hex of SHA-256 over run name and failure lines). Green is `passed` only with nonzero ctest totals in the green runs' logs; otherwise `unverified-green`, with a notice. (d) Accepted CI repairs (`ci_repair.rs`): a local ref `fix/ci-repair-<unit>-<head12>` on the pinned source, recorded in kv `ci.repair.<unit>`. Nothing is pushed or queued for the train. A repair that touches gate enforcement is refused by the shared `repair::gate_enforcement_paths` rule. (e) Gates: `[ci] enabled` gates all steps and a disabled config runs no command. `push_policy` gates submit, `watch_policy` gates poll, and the accepted-repair step needs `enabled` only. A step blocked by its gate reports `skipped: <reason>`. The supervisor's `ci` job uses `ci::job_summary`, and `kads why --train` shows the submit and watch gates, the last attempt and the local repairs. KADS never runs `git push` itself. The configured `[ci] command` is the one push, and it runs without `no_push_env` (see deviations). |

## Files changed (relative to the lane base)

- `crates/kads-core/src/config/policy.rs`: `CiCfg` (new keys, `Default`), `CI_PLACEHOLDERS`, `placeholders_in`.
- `crates/kads-core/src/config/validate.rs`: `ci()` check (unknown placeholders are errors; an undefined push or watch policy warns); called from the validator sequence.
- `crates/kads-core/tests/config_doc.rs`: the new `[ci]` field names added to `CONFIG_FIELDS`.
- `crates/kads-train/src/ci.rs`: rewritten. Gates, rendering, submit, record, `job_summary`, `why_lines`, `policy_active`. `submit_ci` keeps its signature and its test behaviour.
- `crates/kads-train/src/ci_watch.rs` (new): poll, classify, signature, verdict, ctest evidence, unit queueing.
- `crates/kads-train/src/ci_repair.rs` (new): accepted CI repairs.
- `crates/kads-train/src/repair.rs`: `gate_enforcement_paths` factored out of `queue` (same rule, same message).
- `crates/kads-train/src/lib.rs`, `crates/kads-train/src/train.rs`: module wiring; `why_train` now prints `ci::why_lines`.
- `crates/kads-cli/src/supervisor.rs`: the `ci` job calls `ci::job_summary`. The disabled text is unchanged.
- `crates/kads-cli/src/ops_cmds.rs`, `crates/kads-mcp/src/tools.rs`: `why --train` passes the real named-policy closure (it passed `|_| false` before).
- `crates/kads-train/tests/ci_lane.rs` (new): 26 tests.
- `instances/zene/policy.toml`: `[ci]` filled in, `ci-push` and `ci-watch` added (disabled).
- `CONFIG.md`: `[ci]` rows for every key, and a new section "Hosted CI command contracts".

`instances/zene/schedule.toml` is unchanged (`ci-watch` stays `enabled = false`).

## Tests added

- `kads-train/tests/ci_lane.rs`, 26 tests, all passing: the disabled config runs no command; push active and watch inactive submits and does not poll; scan failure means no push (`scan-failed`); an empty `secret_scan` fails closed; once per (train, sha); a failed push is not retried; no submit while the lock is held; a dirty checkout is refused and kept; one urgent unit per signature across polls and new attempts; infrastructure queues nothing and notifies; a green verdict without ctest evidence is `unverified-green`; zero-total evidence is unverified and a nonzero total is `passed`; green with no `run_log_command` is unverified; running; runs of other branches are ignored; accepted repair gives a local ref and no push, decided once; a gate-file repair is refused and makes no ref; a metadata file is not gate enforcement; placeholder rendering and refusal; `runs_command` parsing; classification; signature; verdict; ctest totals; `why` lines; the job summary text.
- `kads-core/src/config/validate.rs` (module `tests`): `ci_placeholders_outside_the_list_are_errors`, `ci_with_known_placeholders_loads`.

Every external command in the lane tests is a fake shell script in a temp dir that logs its call. Git runs on a throwaway repository, as `kads-train/tests/repair.rs` already does.

## Count deltas

- `spec/TEST-PORT.md`: no rows changed, no counts changed.
- `spec/TRACEABILITY.md`: no rows changed (F-213 still reads correctly: policy-gated, runs an operator command).
- `spec/parity/`: unchanged (not in the diff).

## Deviations and decisions for the lead

1. **The push command is not run under `no_push_env`.** `submit_ci` used to apply `kads_adapters::no_push_env()` to the operator command. That env rewrites every push URL to a blocked one, so a configured `git push` could never succeed. The push command now runs without it. The policy gate and the secret scan are what stop a push. Please confirm this is the intended reading of the invariant.
2. **Accepted CI repairs are a kv record only.** PY `queue_verified_repair` also wrote a row into the train repairs table, which the next train applies. This lane does not bridge to `repair::queue` or `apply`, so a CI repair does not reach a train by itself. Decide whether it should.
3. **No zene-specific code-path filter.** PY skipped repairs whose paths were outside `src/`, `include/`, `plugins/`, `tests/`, `.github/`, `CMakeLists.txt` or `cmake/`. That list is Zene-specific, so it is not in KADS. Any head that differs from the pinned source gets a local ref, unless it touches gate enforcement. A head equal to the source is `no-change`.
4. **No `git fetch product main`.** PY fetched before the scan. KADS reads `public_ref` as it stands. Whoever keeps that ref current must do it outside KADS.
5. **Status names beyond the brief.** `submitting`, `push-failed`, `blocked`, `obsolete`, `waiting-for-actions`, `incomplete` and `unverified-green` are added to the brief's list. CONFIG.md defines each one.
6. **A failed attempt is terminal for its (train, sha).** PY retried on any exception. Clear kv `ci.status` to retry.
7. **Green verification covers every green run with ctest output**, not only the `build` run as in PY. A log with no ctest output is ignored. If no green run prints ctest output, or every total is zero, the verdict is `unverified-green`.
8. **Named policies and the lane blocks.** A `[[policy]]` with an empty `blocks` scope matches every lane (`Scope::matches_all` is true on empty). Enabling `ci-push` or `ci-watch` as written would therefore block all dispatch. Both policies use `blocks = { flags = ["ci-gate-only"] }`, a flag no lane carries, so they block nothing. Checked on a shadow (see below).
9. **The instance `worktree`** is PY's `zene-ci-submit` path. Nothing in this lane creates or touches it. If submit is ever enabled, KADS would run `git worktree add --detach` in the repo path.
10. **Gitleaks config** is read from PY's `qwen/gitleaks.toml` by path. It is not opened by this lane.
11. **Notices** are Notify events with category `pipeline`. The `[notify]` hook delivers them. They go out for scan, push and checkout refusals, each new urgent CI bug, infrastructure failures, and a green that becomes `unverified-green`.

## Verified and not verified

- Verified by test: every gate and every step in the brief's list 7 (see the test list above), using fakes and a throwaway git repo.
- Verified by running the binary: `kads --home <shadow> config check` prints `config ok`. `kads why --train` on a shadow of the shipped instance shows `ci: submit blocked: CI is disabled (policy.toml [ci] enabled = false)` and `ci: watch blocked: ...`. On a shadow with `[ci] enabled = true` and `ci-push` enabled, it shows `ci: submit allowed (push policy ci-push active)` and `ci: watch blocked: CI watching needs the policy ci-watch ... to be active`.
- **Not verified:** the supervisor loop was not run. A shadow with lanes enabled would start real model sessions, and the lane rules forbid that. The `ci` job is covered by `job_summary` tests and by compiling the supervisor. Decision 8 is verified: `kads why` over all 24 lanes prints byte-identical output on a shadow with `ci-push` enabled and on one with it disabled (timestamps stripped). Not verified: a real `gh`, a real `gitleaks`, a real `git push`, and a live CI run.
