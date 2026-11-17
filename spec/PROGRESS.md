# KADS Rust rewrite — progress log

## 2026-11-16 — M0, M1, M2 (and M3 core)

**Team.** Lead (Opus) designs and reviews. Haiku workers implement in narrow packets. Owner-directed; see `spec/DECISIONS.md` (D-01 onward; the file's header says entries marked accepted were confirmed by the maintainer on 2026-11-16).

**M0 — DONE.**
- Workspace of 10 crates (`Cargo.toml`, `crates/`): kads-adapters, kads-cli, kads-core, kads-dispatch, kads-job, kads-quota, kads-stages, kads-store, kads-train, kads-ui. Five of them (adapters, job, stages, train, ui) are one-line `lib.rs` stubs.
- kads-core (`crates/kads-core/src/`): closed enums (`model.rs`, e.g. `UnitStatus` with `in-qa` and `rework`), records (`records.rs`), timeutil (`timeutil.rs`), a policy expression language (`expr.rs`), a line diff (`diff.rs`), and config (`config/`): 10 TOML files (accounts, lanes, pairings, policy, providers, quotas, repo, schedule, stages, tiers). `deny_unknown_fields` is set on the config structs (e.g. `config/lanes.rs`, `config/quotas.rs`, `config/providers.rs`). Errors are reported as file:line:col, and cross-file validation with warnings is in `config/validate.rs`. The hot-reload watcher that keeps the last good config is `config/watch.rs`. The toml_edit editor that preserves comments is `config/edit.rs` (`apply_edit`, `write_atomic`).
- kads-store (`crates/kads-store/src/`): SQLite in WAL mode (`lib.rs`, the open path checks `journal_mode = wal`). Versioned migrations (`migrations.rs`, `MIGRATIONS`). Append-only events are enforced by `events_no_update` and `events_no_delete` triggers (`migrations.rs:34-36`). Tables: units, events, sessions, quota_samples, account_blocks, rests, gate_results (ring buffer, last 500 ticks), kv, accepted, reviews, ledger_events, checkpoints, holds, trains, train_members, control, lanes_runtime, config_snapshots.
- kads-cli (`crates/kads-cli/src/`): `init`, `config check`, `log`, `lane list|show|enable|disable|set|add|remove|clone` (`cli.rs`, `lane.rs`), `policy list|enable|disable|explain`, `status [--json]`. The global hidden `--now` clock flag (`cli.rs:22`) is used by the dispatch commands.

**M1 — DONE.**
- `import-legacy` (`crates/kads-cli/src/import.rs`): read-only on the source, idempotent through a source fingerprint, one transaction, golden test on a copied fixture (`crates/kads-cli/tests/import.rs`, `golden_summary`, `source_directory_is_byte_identical_after_import`). Real dry-run numbers are in the shadow packet below.
- Real import into the shadow home (not the live queue): 5861 units; 2504 accepted rows; 4 quota samples; 1 account block; 8313 ledger events. Full counts are in `spec/SHADOW-2026-11-16.md`.
- `status --json` exists but is NOT yet field-compatible with the old Zene Status view model. That is M8 work; see `spec/areas/09-status-view-model.md`.

**M2 — DONE (shadow mode only).**
- `kads-dispatch` (`crates/kads-dispatch/src/`): World snapshot; 15 named gates (16 since D-24) (`engine.rs:26-40`: enabled, policy_hold, slot_group, max_open, global_cap, review_backlog, account_available, account_brake, quota_window, provider_resting, schedule_block, ram_floor, disk_floor, queue_has_work_for_tiers, claim_conflict). Selection classes in order: own-held rework (`Class::Own`, label `own-rework`), orphan rework (`Class::Unowned`, `unowned-rework`), then queued (`Class::Queued`) (`engine.rs:89-101`). Prefer and block policies, failover (`via_failover`, `engine.rs:50`), and review diversity (`engine.rs:1097`, test `review_diversity_excludes_same_family_fixer`).
- `explain` (`crates/kads-dispatch/src/explain.rs`), with CLI `why`, `why --unit`, `why --json`, `slots`, and `plan` (shadow; `--record` stores the tick). `plan` without `--record` was verified to write nothing.
- Fake adapter: NOT yet built. It moved to M5 with the adapters (`kads-adapters` is still a stub).
- Shadow results (fixed clock 2026-11-16T17:42:20Z, imported state, nothing run): 2 starts (`duet-features` takes `Q050-503`, `duet-opus-deepseek` takes its own rework `Q050-498.1`). Full outputs and observations are in `spec/SHADOW-2026-11-16.md`.

**M3 — PARTIAL.**
- Done (`crates/kads-quota/src/`): admission per account per window (`admit.rs`, `admit`, `choose_account`); staleness via `on_stale` (test `missing_sample_is_stale_unless_assume_ok`); brake with dated periods (tests `period_override_and_full_window`, `active_period_wins_over_window_brake`); limits cleared by newer samples (`limits.rs`, `clear_limits`; tests `newer_sample_clears_limit_older_does_not`, `older_sample_does_not_clear_limit`, `expired_limit_is_cleared`); failover per D-02 (`choose_account_follows_d02`); autoscale factor (`autoscale.rs`, test `autoscale_factor_and_scale`); RAM, disk and gaming probes (`resources.rs`, test `gaming_check_and_ram_floor`); file, command and session_log probes (`probe.rs`: `FileProbe`, `CommandProbe`, `SessionLogProbe`; tests `file_probe_reads_and_parses`, `session_log_probe_keeps_last_per_window`, `parse_probe_json_both_shapes`). `CommandProbe` has no dedicated test.
- NOT yet: the probe scheduler inside `kads run`; `kads quota` and `kads account` commands; adapter-side account proof (M5); provider rests written on transient failures (M4/M5).

**DESIGN §13 regression tests (`spec/DESIGN.md` §13).**

Covered by a named test:
- One-slot group held through review (the 2026-11-16 incident): `crates/kads-dispatch/tests/engine.rs` `incident_group_slot_not_held_through_review`, `incident_group_slot_held_when_configured`; `tests/explain.rs` `incident_why_names_the_holder_and_the_fix`.
- Sticky or legacy account pin, and a limit with no clearing path: `tests/gates.rs` `stale_pin_incident`, `failover_pin_blocks_when_pinned_account_is_limited`; `crates/kads-quota/tests/quota.rs` `newer_sample_clears_limit_older_does_not`, `expired_limit_is_cleared`.
- Personal limit isolation: `tests/gates.rs` `personal_limit_never_blocks_work_lane`; `tests/quota.rs` `personal_limit_does_not_block_work`.
- Stale limit cleared: `tests/quota.rs` `older_sample_does_not_clear_limit`, `newer_sample_clears_limit_older_does_not`.
- Lane add or clone field loss (clone keeps slot_group): `crates/kads-cli/tests/cli.rs` `lane_clone_keeps_slot_group_and_is_disabled`, `lane_add_and_remove_round_trip`.
- Non-atomic writes (file left unchanged on a bad edit): `crates/kads-core/src/config/edit.rs` `write_atomic_replaces_contents`, `apply_edit_with_an_invalid_value_writes_nothing`; `crates/kads-cli/tests/cli.rs` `lane_set_with_an_invalid_value_exits_1_and_leaves_the_file_identical`.
- Split-parent dependency (the "26 units waiting on split parents" defect): `crates/kads-dispatch/tests/engine.rs` `split_parent_satisfies_dependency_only_when_all_children_integrated`.
- Non-ready packet verdict excluded: `tests/engine.rs` `non_ready_packet_verdict_is_excluded`. This covers `NeedsClarification` only.

Partial:
- CLI vs dispatcher divergence: `crates/kads-cli/tests/dispatch_cli.rs` `why_json_has_plan_and_world_summary`, `plan_json_parses`; `tests/explain.rs` `plan_json_has_a_fixed_shape`. These check output shape. No test proves `why` and `plan` share one engine.
- Limit flags and regex false positives; usage monitor 401: nearest is `parse_probe_json_both_shapes`. No false-positive test.

NOT covered yet:
- Prepared-packet hot loop ("Prepared packet changed after dispatch" retry). No test.
- Duet-only feature lanes ignoring the tier model. No test. (The shadow run shows the tier gate does work today, see the packet's observations.)
- Unchecked verdicts `NOT_A_BUG`, `ALREADY_DONE`: only `NeedsClarification` is tested (see above).
- Policy keys read by no code (`work_account_feature_downtime`, `claude_feature_ladder_during_terra`): M8 doctor.
- Sweep-file train deadlock and CI push despite stop: M6.
- Beam bypassing PATROL-HOLD and the usage gate; silent patrol slice failures: M7.
- negctl build-failure-as-red: M4.

**Test and clippy status (STEP 1, 2026-11-16).**
- `cargo test --workspace -j2`: exit 0. Log: `target/worker-logs/verify-test.log`. 157 passed, 0 failed.
  - kads-cli 35 (lib unit 1, `tests/cli.rs` 15, `tests/dispatch_cli.rs` 11, `tests/import.rs` 8)
  - kads-core 53 (lib unit 52, `tests/examples.rs` 1)
  - kads-dispatch 36 (`tests/engine.rs` 13, `tests/explain.rs` 9, `tests/gates.rs` 14)
  - kads-quota 17 (`tests/quota.rs`)
  - kads-store 16 (`tests/store.rs`)
  - kads-adapters, kads-job, kads-stages, kads-train, kads-ui: 0 (stubs)
  - Doc-test blocks reported 0 passed and 0 failed.
- `cargo clippy --workspace --all-targets -j2 -- -D warnings`: exit 0, zero warnings or errors. Log: `target/worker-logs/verify-clippy.log`.
- Disk: `target/` is 2.1 GB (after both runs). `/home` has 296 GB free of 950 GB (69% used).

**Known issues and open.**
- Legacy `batched` units import as Queued (375 legacy units). Concretely, 50 of the 52 queued feature units with no tier are `batched` imports with no packet verdict. No enabled lane can take them. See `spec/SHADOW-2026-11-16.md`.
- No unit is `in-qa` after import: the queue-status mapping never produces `InQa`, so `luna-qa` is idle in the shadow run.
- All 2963 queued bug units have `tier` NULL. Any bug lane with a tier list would report `tier_ok 0`. Bug lanes are disabled (BUG-HOLD), so this is latent until a bug lane is re-enabled.
- `why --unit` for a dispatchable rework bug says "lanes that could take it: (none)" with no reason. The real reason is that no enabled lane accepts `kind=bug`.
- The `slots` column labelled `running` counts this tick's planned starts, not running sessions.
- `status --json` is not field-compatible with the Zene Status view model (M8).
- Fake adapter not built (M5).
- Cargo.lock is untracked. At packet time `git status` showed the whole workspace (`Cargo.toml`, `crates/`, `spec/`, `examples/`, `ui/`, `.cargo/`, `.gitignore`) as untracked (`??`).
- Worker scratch writes outside `zene-queue` happened in packets 1b, 2, 1d and 6c, and were deleted. Per the lead's brief, the lead has tightened the worker briefs.

## 2026-11-16 (late) — M4..M9 build-out and status

**Status by milestone** (M0-M3 as recorded above; M4-M9 as assessed at the end of this packet).
- **M0 — DONE.** Workspace of 10 crates with core, store and config (see the entry above).
- **M1 — DONE.** Store, events and CLI skeleton, as recorded above.
- **M2 — DONE (shadow mode only).** The shadow run is recorded in `spec/SHADOW-2026-11-16.md`; nothing has run live.
- **M3 — PARTIAL.** Admission, staleness, limits and failover are tested (`crates/kads-quota/tests/quota.rs`, 17 tests). Not built: the probe scheduler inside `kads run`, and the `kads quota` and `kads account` commands.
- **M4 — DONE on the fake adapter.** run_job, checks, negctl (D-06), review, rework, ledger and diagnostic have passing tests (`crates/kads-job/tests/`, 104 tests in kads-job); no real model was involved.
- **M5 — PARTIAL.** The claude, opencode and codex adapters and duet have tests (`crates/kads-adapters/tests/adapters.rs`, `crates/kads-job/tests/duet.rs`), but the fixtures are assumed and unverified against the real CLIs; no real model call was made.
- **M6 — PARTIAL.** Train, gates, ports, doctor, CI-off, backup and autopilot are built and tested (`crates/kads-train/tests/`, 41 tests). Not built: bisect, crash analysis, union driver, version ledger, Terra sweep gate and cohort wait.
- **M7 — PARTIAL.** The stages runtime, contract and graph, and the benchmark and digest, are built and tested (`crates/kads-stages/tests/`, 42 tests). The finder, triage and classifier remain external Python helpers (DESIGN §7) and have not been run.
- **M8 — PARTIAL.** The TUI, view model, doctor and docs exist and are tested (`crates/kads-ui/tests/`, 20 tests; `crates/kads-cli/tests/view_model.rs`). The Rune window (`gui/`, 18 tests) builds but has never been opened; there is no web view (D-22).
- **M9 — NOT DONE.** `spec/CUTOVER.md` is written; the cutover has not been executed.

**Changes in this packet.**
- Doctor job (`crates/kads-cli/src/supervisor.rs`, `doctor_job`): one pipeline notice when the set of bad findings changes (kv `doctor.last_bad`); test `doctor_bad_findings_are_noticed_once_per_distinct_set`. This closes CUTOVER R-9 for notices; the digest still omits doctor findings.
- import-legacy (`crates/kads-cli/src/import.rs`, `flags_and_blocks`): writes kv `fix_base` only when it is absent or `fix_base.source` is `import`. kads-train sets `fix_base.source` = `kads` on promotion (`crates/kads-train/src/train.rs`). Test `reimport_does_not_overwrite_a_fix_base_kads_promoted`. A home whose `fix_base` was written by an import before this change has no `fix_base.source`, so a re-import will not update it until that key is set to `import`.
- `spec/DECISIONS.md`: D-20 to D-25 added (threads not tokio; import writes no TOML; no `kads web`; Rune path dependency; the 16th gate `model_slots`; review rounds and watchdog defaults).
- Gate count corrected to 16 in `README.md`, `OPERATIONS.md` (gate list now includes `model_slots`) and `spec/PROGRESS.md` (history kept, "16 since D-24" added). `examples/zene/policy.toml` no longer lists `train` and `flag` as expression roots (they are not in `KNOWN_ROOTS`).
- `spec/TRACEABILITY.md`: F-018 is DONE (test `long_running_session_gets_one_notice_and_is_not_killed`); F-092 and F-093 cite the `model_slots` tests; F-220 to F-222 note that `gui/` exists, builds and is unit-tested but is not visually verified; the DESIGN §13 rows for the hot loop, the sweep-file deadlock and the unread policy keys now cite tests. Recount: 243 rows, DONE 110, PARTIAL 69, DEFERRED 57, DROPPED 7.

**Test and clippy status (2026-11-16 late).**
- `cargo test --workspace -j2`: exit 0. 502 passed, 0 failed, 0 ignored; doc-test blocks 0. Log: `target/worker-logs/final-workspace-test.log`.
  - kads-adapters 67, kads-cli 86 (lib unit 4; `tests/cli.rs` 15, `tests/dispatch_cli.rs` 11, `tests/import.rs` 12, `tests/ops.rs` 24, `tests/supervisor.rs` 14, `tests/view_model.rs` 6), kads-core 55, kads-dispatch 47, kads-job 104, kads-quota 17, kads-stages 42, kads-store 23, kads-train 41, kads-ui 20. The `kads` binary has 0 tests.
- `cargo clippy --workspace --all-targets -j2 -- -D warnings`: exit 0. Log: `target/worker-logs/final-workspace-clippy.log`.
- `gui/` (separate workspace, kads-gui): `cargo test -j2` exit 0, 18 passed. `cargo clippy --all-targets -j2 -- -D warnings` exit 0. Logs: `target/worker-logs/final-gui-test.log`, `target/worker-logs/final-gui-clippy.log`.
- The gui build reads the Rune path dependency in `zene-studio-program/side-projects/zene-rune-prototype/vendor/rune` (D-23). Cargo reads it; nothing there was written.
- Disk: `target/` is 9.7 GB (`target/debug` 6.9 GB, `target/gui` 2.8 GB, and 45 MB of `shadow-home`). `/home` has 291 GB free of 950 GB (69% used).

**Open issues (from `spec/CUTOVER.md` section 8, R-1..R-20).**
- R-1 Two trains at once: KADS locks in its own database, Python takes a flock on `merge/train.lock`, and neither sees the other. Open until the Python train is stopped (CUTOVER step 2).
- R-2 Work-lane usage data comes only from the Python usage monitor; stopping it blocks work lanes after `stale_after_s`. Open.
- R-3 A changed import re-upserts every unit row from the source, so running it after KADS has advanced undoes that progress. Partly fixed here: the `fix_base` overwrite is guarded; the unit upsert is not.
- R-4 The KADS and Python fix bases diverge after the first KADS promotion. KADS now marks its base `fix_base.source` = `kads`, but `qwen/FIX-BASE` is still not written; Phase 3 checks it. Open.
- R-5 A missing train list file is read as an empty list, silently. Open.
- R-7 No Terra sweep-marker gate exists in KADS, so a train after cutover can promote without the Terra sweep. Open.
- R-10 Python timers (`zene-train-ci`, `zene-train-backup`) push branches despite the owner's stop. KADS never pushes; the timers must be stopped (CUTOVER step 3). Open.
- R-12 Work with no taker: 2963 queued bugs have no tier and no percentile, and bug lanes are off. Open (CUTOVER decisions D-2 and D-3).
- Decided here, not yet recorded as closed: R-15 (threads, D-20), R-16 (import writes no TOML, D-21), R-17 (no `kads web`, D-22).

**Process notes.**
- Lead and worker setup: the lead's brief set the packet; this worker edited only inside `zene-queue/`, and its logs are in `target/worker-logs/`. No commits were made, and nothing was pushed or run as a service.
- The worker made no `/tmp` writes in this packet. Earlier packets made some `/tmp` scratch writes, which were deleted.
- The worker logs named in the brief were deleted from `gui/`, and `gui/*.log` was added to `zene-queue/.gitignore`.

## R0 — design review (2026-11-16)

- Inventory: `spec/areas/11-r0-inventory.md`, 228 rows and 27 numbered behaviours in section 2. The brief counted 26; D-27 numbers its replacement plan 1-26 and does not map one-to-one onto section 2.
- Decisions D-26 to D-36 are recorded in `spec/DECISIONS.md`.
- Parity baseline frozen in `spec/parity/` (nine classic read outputs). The store is `target/parity/kads.db` (git-ignored); its SHA-256 is recorded in `spec/parity/README.md` and is the `BASELINE_SHA256` checked by `crates/kads-cli/tests/parity.rs`.
- `KADS_RESOURCES` pins the host readings for the parity test (`ram=64,disk=500,gaming=0`).
- Test TMPDIR moved to `target/tmp` (`.cargo/config.toml` `[env]`). Cargo does not create that directory; `README.md` "Build and test" says to `mkdir -p` it.
- Checks: `cargo test --workspace -j2` exit 0, 508 passed, 0 failed (log `target/worker-logs/r0-workspace-test.log`). `cargo test -p kads-cli --test parity -j2` exit 0, 2 passed.
- Status: R0 DONE.

## R1 — config model (2026-11-16)

- Structs: `crates/kads-core/src/config/agents.rs`, `roles.rs`, `pipeline.rs`, `sandboxes.rs`. The four files are optional and load with the others (`ROLE_FILES`, `config/mod.rs`).
- Embedded classic default: `crates/kads-core/src/config/classic.toml` (roles `fix`, `review`, `integrate`; pipeline `classic`; `[status_map]`).
- Lane translation (D-28): `roles` on lanes (`config/lanes.rs`); `ConfigSet::lane_roles` (`config/mod.rs`) keeps the legacy `role = "fix"|"review"` reading when `roles` is absent.
- Graph validation: `crates/kads-core/src/config/validate.rs` (`pipeline_graph`, `role_checks`). Tests: `crates/kads-core/tests/pipeline_validate.rs`, `crates/kads-core/tests/roles_validate.rs`.
- Reserved `next` keys `exhausted`, `children-done` and `*` are accepted on any step (`RESERVED_NEXT_KEYS`, `validate.rs`); their targets are still checked. Documented in `CONFIG.md`, Roles model.
- JSON Schema subset (D-32): `crates/kads-core/src/jsonschema.rs`.
- Materialise-classic (D-37): `crates/kads-cli/src/roles_cmds.rs` (`commit_classic`). Test `first_role_add_on_a_classic_home_materialises_the_classic_pair` in `crates/kads-cli/tests/roles_cli.rs`.
- CLI: `kads role`, `kads agent`, `kads step`, `kads pipeline` (`crates/kads-cli/src/cli.rs`); `kads config schema`; `kads config check --explain-legacy` (prints the lane translation).
- Store migration 2 (D-29): `crates/kads-store/src/migrations.rs` `MIGRATION_2` adds unit columns `pipeline`, `step`, `state`, `parent` and tables `runs`, `run_children`, `decisions`, `channel_records`, `session_tokens`.
- Deferred: nothing listed for R1.
- Status: R1 DONE.

## R2 — engine core (2026-11-16)

- Dispatch over served steps: `crates/kads-dispatch/src/position.rs` holds the predicates (`position`, `serves_step`, `waiting_at_served_step`, `waiting_at_served_review`, `held_in_review_like`, `counts_as_work`, `counts_as_review`). `engine.rs` and `explain.rs` both call them. Classic positions are derived through `[status_map]`.
- Router: `crates/kads-job/src/pipeline.rs`. `enter` evaluates the step's `when` (false takes `else`) and applies `max_rounds` (over the bound takes `next["exhausted"]`, else holds). `advance` routes by outcome, then `next["*"]`. `emit_children` fans out to the `@<channel>` step (D-30). `check_join` completes a joining parent with `children-done`, else completes it. `submit` creates a unit from a manual trigger. `operator_move` backs `kads unit move`, which refuses classic units. Tests: `crates/kads-job/tests/pipeline.rs`.
- Expression roots `channel`, `run`, `prev`, `now` and `step` are in `KNOWN_ROOTS` (`crates/kads-core/src/expr.rs`) and resolved in `crates/kads-dispatch/src/expr_ctx.rs`.
- `kads why --unit` for a pipeline unit (`crates/kads-dispatch/src/explain.rs`, `render_unit`): the header reads `pipeline <p> · step <s> · state <st>`, the lane list shows lanes serving the step, and refusals name the step and state. `kads why` appends the step section from `crates/kads-cli/src/pipeline_cmds.rs` (`step_section`). Classic output is unchanged.
- `kads unit list`: the status cell for a pipeline unit is `<step>:<state>` via `unit_status_cell` (`crates/kads-cli/src/dispatch_cmds.rs`). The call site in `unit_list` (`crates/kads-cli/src/ops_cmds.rs`) still prints the classic status and is not yet switched.
- View model (`crates/kads-ui/src/viewmodel.rs`): no change. It shows no per-unit status column.
- Deferred:
  - `[global] max_by_kind` cap (D-27 item 12): the TODO is at `crates/kads-dispatch/src/engine.rs:544`. Lanes of kinds other than work and review are uncapped.
  - `check_join` is not called automatically. Only `pipeline.rs` and its tests call it; the R4 runner must call it when a parent's children settle.
  - Classic steps still run the built-in engines `builtin:fix` and `builtin:review` (D-34).
- Tests: `cargo test --workspace -j2` exit 0, 695 passed, 0 failed (log `target/worker-logs/r1-r2-workspace-test.log`). `cargo clippy --workspace --all-targets -j2 -- -D warnings` exit 0 (log `target/worker-logs/r1-r2-workspace-clippy.log`).
- Parity: `cargo test -p kads-cli --test parity -j2` exit 0, 2 passed. The baseline store is present and its SHA-256 matches. Frozen outputs for `plan`, `slots`, `why`, `why --unit` are unchanged (log `target/worker-logs/r1-r2-parity.log`).
- Status: R2 DONE, with the deferred items above.

## R3 — prompts and dossier (2026-11-16)

- Prompt composition and rendering: `crates/kads-core/src/prompt.rs` (`compose_detailed`, `render_composition`). A session prompt is built from files under the config directory: the agent's prompt files, then the role's prompt file chosen by `variant`, then the step's part. Rendering uses minijinja with strict undefined (D-31). Tests: `crates/kads-core/tests/prompt.rs`.
- Prompt provenance: `track_prompt_changes` in `crates/kads-job/src/dossier.rs`. A prompt edit between two runs changes the prompt SHA in the run record (`a_prompt_edit_between_runs_changes_the_prompt_sha_in_the_run_record`, `crates/kads-job/tests/agent_run.rs`).
- Dossier: `crates/kads-job/src/dossier.rs`. `RunWriter` writes one directory per step attempt: `record.json`, `prompt.md`, `output.json`, `session.log`, `evidence/`, `diff.patch`, `children/`. The store's run tables (D-29) hold the same run. Tests: `crates/kads-job/tests/dossier.rs`.
- The classic fix brief (`crates/kads-job/src/brief.rs`) is unchanged and is not used by the generic runner.
- Exercised on real files: prompt composition, rendering and the dossier run against temporary config directories. No adapter is involved.
- Exercised only on the fake adapter: the dossier contents of a session's run, because the session output comes from `FakeAdapter` scripts (`crates/kads-job/tests/agent_run.rs`).
- Deferred: nothing listed for R3.
- Status: R3 DONE.

## R4 — generic agent runner, decisions, subagents (2026-11-16)

- Generic runner: `crates/kads-job/src/agent_run.rs`. `run_step` claims a unit at its step by one compare-and-set, gates work and integrate sessions through the ledger, and routes a decide child that a sibling already decided without a session (D-38). `attempt` renders the prompt, runs the session loop (one retry for invalid output when `on_invalid = retry_once`, one retry for an unfounded review rejection), checks the output, applies it by the role's kind, applies the fallback, and routes through `pipeline::advance`. `run_turn` writes the session row, the ledger row and the events, and issues and revokes the session token. The supervisor calls `run_step` at `crates/kads-cli/src/supervisor.rs:756`.
- Agent selection (D-39): `select_agent` in `agent_run.rs`. A role that names `agents` selects among them (`ladder`, `round-robin`, `cheapest-available`, `expr`) whatever the lane runner is. The lane runner (`lane:<name>`) is used only for a role that names no agents.
- Findings from a scan (this change): a scan that submitted findings through `kads_finding_submit` gets its children from those channel records (`pipeline::adopt_channel_records`, `crates/kads-job/src/pipeline.rs`). The answer's `findings` array is not emitted a second time. A scan with no MCP submissions emits its answer's findings as before (`pipeline::emit_children`, D-30). Submitted findings count as found when the outcome is chosen (`check_output`, `submitted`). This rule is not in DECISIONS; it is recorded here.
- Fan-out join (this change, DESIGN section 13): a parent waiting for its children (`data.join`) is not dispatchable. `waits_for_children` in `crates/kads-dispatch/src/position.rs` is excluded from `waiting_at_served_step` and `waiting_at_kind`, `run_step` refuses it, and `kads why` names the reason (`explain.rs`). Tests: `a_fan_out_parent_waiting_for_its_children_is_not_taken` (`crates/kads-dispatch/tests/steps.rs`) and `a_scan_parent_waiting_for_its_children_is_dispatched_once` (`crates/kads-cli/tests/agentic.rs`).
- Decide roles: `crates/kads-job/src/decide.rs` (owner decisions, D-38 bulk decisions, fallbacks). Tests: `crates/kads-job/tests/decide.rs`.
- Subagents: `crates/kads-job/src/subagent.rs`. `kads_subagent_call` must name a subagent configured on the parent agent, checks its `when`, `max_calls` and `budget.tokens`, and runs it as a child run (`run_children`, `children/NN-<name>` in the dossier). Tests: the partner tests in `crates/kads-cli/tests/agentic.rs`.
- Adapter arguments (this change): `SessionRequest.extra_args` (`crates/kads-adapters/src/types.rs`) carries the MCP config arguments to the CLI. Each adapter appends them through `with_extra_args` (`crates/kads-adapters/src/lib.rs`): claude, opencode, codex and the `command` adapter. Before the template's trailing stdin marker `-`, when there is one. The MCP config's `args_not_passed` note is gone.
- Exercised only on the fake adapter: every generic-runner test (`agent_run.rs`, `decide.rs`, `agentic.rs`, `generic_run.rs`). The providers in those tests are `adapter = "fake"`. The real claude, opencode, codex and `command` adapters are exercised only against `sh` scripts and synthetic stream fixtures (`crates/kads-adapters/tests/adapters.rs`, `runner.rs`). No real CLI was started.
- ASSUMED (unverified against the real harnesses, as in the adapter module headers): the stream-JSON, step-finish and log shapes that the four adapters parse, and the output of `luna-exec` and `haiku-exec`.
- Deferred:
  - Subagent sessions get no MCP token. `subagent.rs` issues none, and a child run has no `KADS_SESSION`.
  - `parallel` mode is a single call. `SubagentMode::Parallel` is treated like `delegate` for write access; no fan-out exists.
  - Subagent prompts are not templated. `render_prompt` in `subagent.rs` joins the raw prompt files, then the task and the inputs as JSON. No minijinja.
  - `[mcp]` rate limits in `policy.toml`: no such config exists in `crates/kads-core`.
  - The `supervise`, `check` and `human` kinds are not run by the generic runner. `run_step` refuses them until R7.
  - Closed from R2: `check_join` is now called by `agent_run.rs` when a child settles.
- Tests: `cargo test --workspace -j2` exit 0, 806 passed, 0 failed (log `target/worker-logs/r3-r5-workspace-test.log`). The six new tests are: the join test in `kads-dispatch`, the join test `a_scan_parent_waiting_for_its_children_is_dispatched_once` in `kads-cli` `agentic.rs`, three `extra_args` adapter tests (claude, opencode, script) and the fake `extra_args` test. The dedupe assertions (2 channel records, both linked) were added to the existing test `scan_submits_findings_and_evidence_over_mcp_and_refuses_what_its_role_may_not_call`. Both new CLI assertions were confirmed to fail when their guard is disabled. `cargo clippy --workspace --all-targets -j2 -- -D warnings` exit 0 (log `target/worker-logs/r3-r5-workspace-clippy.log`). Parity: `cargo test -p kads-cli --test parity -j2` exit 0, 2 passed (log `target/worker-logs/r3-r5-parity.log`).
- Status: R4 DONE, with the deferred items above.

## R5 — MCP (2026-11-16)

- Server: `crates/kads-mcp/src/server.rs`. One request in, one reply out. Each request resolves its session token first. Each `tools/call` is checked against the role's allowlist, executed or refused, and audited as one event with actor `mcp:<agent>`. `registry.rs` lists the 14 tools (`kads_task_get`, `kads_finding_submit`, `kads_result_submit`, ...). `tools.rs` holds the handlers. `protocol.rs` is JSON-RPC 2.0 with `initialize`, `tools/list` and `tools/call`; `PROTOCOL_VERSION` is `2025-06-18`. `transport.rs` serves newline-delimited JSON over stdio (one child process per session) and over a unix socket (the first line is a `{"token": ...}` handshake).
- Tokens: `crates/kads-store/src/token.rs`. Only the SHA-256 is stored. A token is single-run and expires. `run_turn` in `agent_run.rs` revokes it when the session ends. The table is `session_tokens` (migration 2, D-29).
- CLI: `crates/kads-cli/src/mcp_cmds.rs`. `kads mcp --stdio` (token in `KADS_SESSION`), `kads mcp --socket PATH`, and `kads mcp tools`, which prints the table that `spec/mcp-tools.md` is generated from.
- Per-CLI config writers: `crates/kads-adapters/src/mcp_config.rs`. Claude gets `.mcp.json` and `--mcp-config <file>`. OpenCode gets `opencode.json` through `OPENCODE_CONFIG`. Codex gets `codex-config.toml` named by `KADS_CODEX_MCP_CONFIG`. Files are written mode 0600 into the run directory, never into the repository. The arguments now reach the CLI through `SessionRequest.extra_args` (R4 entry).
- Audit: out-of-scope calls are refused and audited (`scan_submits_findings_and_evidence_over_mcp_and_refuses_what_its_role_may_not_call`, `crates/kads-cli/tests/agentic.rs`).
- Tests: `crates/kads-mcp/tests/mcp.rs` (in-process client), `crates/kads-adapters/tests/mcp_config.rs` (file shapes), `crates/kads-cli/tests/mcp_cli.rs` (a real `kads mcp --stdio` child process), `crates/kads-cli/tests/agentic.rs` (the fake scans and fixes through the server).
- Exercised for real: the server, its registry, token handling and audit, over a real child process's stdin and stdout. The MCP client is a test client or the fake, never a real CLI.
- ASSUMED, UNVERIFIED (D-33). The protocol version `2025-06-18` is from memory. The formats are from memory: Claude's `.mcp.json` `mcpServers` map and the `--mcp-config` flag; OpenCode's `opencode.json` `mcp` map (`type: "local"`, `command` array, `environment`, `enabled`) and the `OPENCODE_CONFIG` variable; Codex's `[mcp_servers.kads]` table. `KADS_CODEX_MCP_CONFIG` is read by nothing in this repository. The luna-exec wrapper must read it and pass the file to Codex, and that wrapper is outside this repository.
- Deferred: subagent sessions get no MCP token (see R4).
- Status: R5 DONE, with the unverified notes above.

## Acceptance packet (DESIGN-ROLES §13 items 1, 3, 9) — 2026-11-16

**What runs.** `examples/pipelines/code-review/` is the §0 flow: Luna scan, Clef decide, Opus+DeepSeek duet fix with a DeepSeek partner subagent, Luna review, Sonnet+DeepSeek integrate, Sol supervise. Config is in `agents.toml`, `roles.toml`, `pipeline.toml`, `prompts/`, `schemas/`, with `scenarios/happy-path.toml`.
- `kads sim examples/pipelines/code-review --scenario examples/pipelines/code-review/scenarios/happy-path.toml` (fake adapter, copied instance) completes in 8 ticks against a limit of 60. The scenario has an invalid decision (`child-404`, retried once, then `route:bug-medium` fallback) and a rejected-then-fixed round (child 1 rejected at `src/lib.txt:1`, fixed, accepted). Log of this packet's run: `target/worker-logs/sim.log`.
- Tests (`crates/kads-cli/tests/sim.rs`): A1 `the_happy_path_completes_with_a_rejected_then_fixed_round_and_a_fallback`; A3 `a_second_reviewer_added_with_kads_commands_runs_after_the_review` (`kads role add reviewer2` and `kads step add`, no Rust change); A9 `a_completed_happy_path_has_a_task_card_with_its_timeline_and_children`.
- Decisions: D-40 (a scan whose findings arrived over MCP counts as `done`; submitted records become the children), D-43 (lane hand-off between steps; returning to a step re-attaches its lane), D-44 (the diagnostic checkpoint guards generic work steps; the example raises it to 3, so a reject-then-fix loop with `max_rounds = 3` is not held).
- Engine fixes found by the sim:
  - Lanes were never released when a unit moved between steps (D-43).
  - Subagent worktree lookup: `parent_worktree` in `crates/kads-job/src/subagent.rs` resolves the parent's own run worktree first (sandbox record, then `data.worktree`, then `<unit>`).
  - SQLite write transactions: `crates/kads-store/src/lib.rs` `configure` documents that write transactions begin IMMEDIATE, because a DEFERRED transaction that reads then writes fails at once with SQLITE_BUSY_SNAPSHOT (517) and the busy timeout does not wait. Store writes use `transaction_with_behavior(Immediate)` (7 sites in `lib.rs`). The one remaining DEFERRED write, `crates/kads-cli/src/import.rs:367` (`apply`), now begins IMMEDIATE too (`Transaction::new_unchecked(.., TransactionBehavior::Immediate)`).
  - The one-off test failures under load were earlier attributed to this (lead's hypothesis) (UNVERIFIED). No record of those failures is in the repo, so the link is UNVERIFIED.
  - Fake adapter bare-JSON fencing: `crates/kads-adapters/src/fake.rs` (around line 304) fences a bare-JSON report so the MCP block cannot win the answer parse.
- `supervise` kind runs as ONE bounded session (`crates/kads-job/src/agent_run.rs:140`, "until R7"). The code comment calls it read-only; that is not separately verified. Long-lived supervision is R7.

**Acceptance status (DESIGN-ROLES §13).**

| # | Item | Status | Proving test(s) |
|---|---|---|---|
| 1 | code-review example; `kads sim` completes with a rejected-then-fixed round and an invalid decision that falls back | DONE | `sim.rs` `the_happy_path_completes_with_a_rejected_then_fixed_round_and_a_fallback` |
| 2 | Triage prompt change shows in the next render without restart; `kads prompt render` | DONE | `task_cli.rs` `prompt_render_follows_the_prompt_file_and_journals_the_change` |
| 3 | `kads role add reviewer2` plus one `[[step]]` runs, no Rust change | DONE | `sim.rs` `a_second_reviewer_added_with_kads_commands_runs_after_the_review` |
| 4 | Invalid decision JSON never wedges a unit (fallback, event, dossier entry) | DONE | `crates/kads-job/tests/decide.rs` `an_unknown_id_is_retried_once_then_the_route_fallback_is_applied_and_the_children_proceed`, `schema_invalid_twice_takes_the_fallback_too` |
| 5 | Subagent call accounted, capped (`max_calls`), recorded as a child run, shown in `kads task` | DONE | `agentic.rs` `a_fixer_calls_its_partner_under_max_calls_and_the_children_show_in_task` |
| 6 | MCP client submits findings and evidence and a result; out-of-scope tool refused and audited | DONE | `crates/kads-mcp/tests/mcp.rs` `out_of_scope_calls_are_refused_and_audited`; `agentic.rs` `scan_submits_findings_and_evidence_over_mcp_and_refuses_what_its_role_may_not_call` |
| 7 | Sandboxed session cannot write outside its worktree; attempt recorded; `kads sandbox test` passes here | DONE on this machine via bwrap (see R6) | `crates/kads-cli/tests/sandbox_cli.rs` `sandbox_test_passes_the_worktree_rw_profile_on_a_temp_instance`; `crates/kads-job/tests/sandbox_run.rs` `a_bwrap_run_records_its_denied_write_and_keeps_a_dirty_worktree` |
| 8 | Classic pipeline parity (`plan`/`slots`/`why`) unchanged | DONE (parity) | `crates/kads-cli/tests/parity.rs` `classic_parity_2026_11_16`, `frozen_parity_files_present` |
| 9 | `kads task <id> --md` reads as a card (scan to complete) | DONE | `sim.rs` `a_completed_happy_path_has_a_task_card_with_its_timeline_and_children`; `task_cli.rs` `task_md_is_a_task_card_with_a_numbered_timeline` |

**Sample card.** `examples/pipelines/code-review/sample-task-card.md` is regenerated from a fresh `--keep` sim run. Run dirs are home-relative (`state/runs/<unit>/01-scan`); `task_cmds.rs` `home_relative` strips the instance home (raw or canonical). Test `task_cli.rs` `task_md_is_a_task_card_with_a_numbered_timeline` asserts the relative form and the absence of the absolute home path. No `/home/` string remains in the card.

## R6 — sandboxes (2026-11-16) — DONE

- Backends (`crates/kads-adapters/src/sandbox.rs`):
  - `bwrap` (D-41): whole root read-only, or a system set plus `fs.read` when given; `fs.write` paths bound read-write; account config dirs bound read-only last; user, pid, ipc and uts unshared; network unshared for `deny`/`loopback`. `allowlist:` is recorded but not enforceable (doctor warns).
  - `haiku-exec` (D-41): delegates the write jail to the claude wrapper; `sandbox test` prints SKIP for it.
  - `none`: requires `unsandboxed = true` on the agent with a note (doctor rule, below).
  - `landlock`: DEFERRED (D-35); a session under it is held; test `landlock_is_refused_as_deferred_and_unknown_backends_fail`.
- Worktree lifecycle (`crates/kads-job/src/agent_run.rs` ~368-425): modes `fresh` and `detached` make a per-run worktree, removed after the run only when KADS recorded it (kv `worktree_key`); `reuse` (default with no profile) uses the unit's worktree; `none` runs in the run directory. An existing path KADS did not make holds the unit. Alternates check: `agent_run.rs` ~1061-1118 reads `objects/info/alternates` before removal. Test: `crates/kads-job/tests/sandbox_run.rs` `a_worktree_kads_did_not_make_is_never_removed`; also `a_fresh_worktree_is_made_for_the_run_removed_after_it_and_its_commits_stay_on_the_branch`. Note: `worktree.from` is not read yet (D-41); every mode starts from the fix base.
- Git inside the jail (D-42): the worktree's admin dir and the common dir's objects, refs, logs and packed-refs are bound read-write; config and hooks stay read-only (`git_write_paths`, `git_config_path`, `sandbox.rs` ~138-168). A jailed agent can write refs of other branches in the same repository (accepted). Tests: `sandbox.rs` `git_paths_bind_after_the_worktree_and_extra_ro_before_it`, `git_write_paths_names_the_admin_dir_and_the_shared_objects_refs_logs`; `sandbox_run.rs` `a_bwrap_fresh_worktree_commit_lands_on_the_unit_branch`.
- kads binary: bound read-only so the session's MCP server starts (D-42; `sandbox.rs` ~460 asserts the `--ro-bind` before the writable bind).
- Violations are best effort: `scan_violations` (`sandbox.rs` ~361) reads the session log for denied and read-only lines that name a path. Test `violations_come_from_denied_lines_that_name_a_path`. Recorded in the run record as `sandbox.violations`, checked by `a_bwrap_run_records_its_denied_write_and_keeps_a_dirty_worktree`.
- CLI: `kads sandbox list|show|test` (`crates/kads-cli/src/sandbox_cmds.rs`). Tests: `sandbox_cli.rs` `sandbox_list_and_show_name_the_profiles_and_their_agents`, `sandbox_test_skips_profiles_whose_backend_is_not_probed_here`, `sandbox_test_exits_1_for_an_unknown_profile`.
- Output on this machine (2026-11-16, `TMPDIR=target/tmp`; logs in `target/worker-logs/`):
  - `sandbox test worktree-rw` (exit 0): PASS write inside the worktree; PASS write into the repository outside the worktree refused; PASS write into `$HOME` refused; PASS network: only lo visible. "sandbox test: passed". One SKIP note: `fs.read` `.../instance/prompts` not present in the temp instance.
  - `sandbox test read-only-scan` (exit 0): PASS write inside the worktree refused (readonly worktree); PASS repository and `$HOME` writes refused; PASS network only lo. "sandbox test: passed".
- Doctor rules (`crates/kads-cli/src/doctor.rs` `sandbox_rule`, ~110-165): an agent on backend `none` without `unsandboxed` is bad; with it, a warning names the agent; `allowlist` net is warned; landlock is warned as deferred; a `bwrap` profile with `bwrap_check` failing is warned. Tests: `sandbox_cli.rs` `doctor_flags_a_none_backend_agent_that_is_not_marked_unsandboxed`, `doctor_warns_and_names_the_agent_when_a_none_backend_agent_is_unsandboxed`.
- Bug found (per the lead's brief): with a custom `fs.read` the repository stayed writable. Fixed by `--tmpfs /` followed by `--remount-ro /` after the binds (`sandbox.rs` ~284-289). Guard: unit test `a_system_fs_read_set_replaces_the_whole_root_bind` (argv level). Runtime proof: `sandbox test worktree-rw` uses a custom `fs.read` and its probe "write into the repository outside the worktree: refused" PASSES. The pre-fix behaviour is not verifiable here: the repository has no commits, so there is no history to diff against.

## Test, clippy and parity status (2026-11-16, fresh run)

- `cargo test --workspace -j2`: exit 0. 81 test-result blocks, 857 passed, 0 failed, 0 ignored. Log: `target/worker-logs/acc-test-workspace.log`.
- `cargo clippy --workspace --all-targets -j2 -- -D warnings`: exit 0, no warnings. Log: `target/worker-logs/acc-clippy.log`.
- `cargo test -p kads-cli --test parity -j2`: exit 0, 2 passed. Log: `target/worker-logs/acc-parity.log`.
- Disk: `target/` is 27 GB (DESIGN-ROLES §14 asks for ≤12 GB including the GUI; over the cap). `/home` has 273 GB free of 950 GB (71% used), above the 100 GB floor.
- Test that was changed in this packet: `crates/kads-cli/tests/task_cli.rs` `task_md_is_a_task_card_with_a_numbered_timeline` gained two assertions (home-relative run dir; no absolute home path). Its earlier assertions still hold.

## RELIABILITY — stall detection and self-recovery (2026-11-16)

Two decisions, both about the supervisor not needing a person to notice a fault and clear it by hand.

- REL-a (D-45, stall detection): a `stall` event and one notice when ready work and a free lane sit idle for `stall_after`; a `recovered` event and one notice when it clears; heartbeat ages in `kads status` and the view model.
- REL-b (D-46, self-recovery and outside usage), in this packet:
  - Every supervisor cycle, before dispatch, `reliability::recover` removes expired blocks, rests and holds with one event each, runs `clear_limits` (newer samples clear limits), re-verifies identity blocks every 15 minutes (cleared on a passing `check_account`; failures reported at most hourly), and warns once about a live session whose log is silent past twice its provider's `quiet_s`.
  - Session owners: every session row now records the kads process that runs it in `pid` (it was always NULL before). A running row whose owner is gone is finished `lost`, its ledger rows are cancelled, and its unit returns to its waiting position without an attempt; a second loss within 6 h holds the unit and sends one pipeline notice. A pipeline unit Running with no session row for `session_lost_after` returns to Waiting, and a held unit past `hold_until` is released.
  - Outside usage: a window rise above `external_usage_pct` between two samples that no KADS session on the account explains (none, or under 1000 tokens) records `external_usage` and a kv entry. A brake or limit on that window then names it in its reason (5 h for five_hour, 7 d for seven_day), so the stall reason names it too.
  - Fixes from the REL-a review: only a stale tick is bad in the view model (other heartbeats are warnings); `kads doctor` needs a pid file that names a live `kads run` for "supervisor not ticking", and reports a stale pid file as a warning; a brake on an account with no five_hour `[[window]]` is a warning ("can never fire").
- Tests: `crates/kads-cli/tests/reliability.rs` gains the acceptance scenario (quota brake on the only account, one ready unit, a free lane: stall, one notice, a fresh sample, the session starts, recovered; the reason names the outside usage), expired limit and rest removal with the lane starting, a lost session (not an attempt; the second loss holds and notifies), identity re-verification cadence and clearing, the brake-window doctor rule, the stale-pid and live-pid doctor cases, the heartbeat severities, and a silent live session warned once. Unit tests: a stuck pipeline unit released (`reliability.rs`), outside-usage detection and the explanation window (`kads-quota/tests/quota.rs`).
- One existing test was changed, not weakened: `supervisor.rs` `long_running_session_gets_one_notice_and_is_not_killed` wrote a session row with no pid, which REL-b now treats as lost after 30 minutes; its owner is now a live stand-in process, and its assertions are unchanged. The reliability test that wrote pid 4242 (a dead pid, which is now a stale pid file) now writes a dead pid for the warning case and a live `kads run` stand-in for the bad case.
- Limits: the owner's exact 135-ready scenario (19:01-21:00 brake stops; 17:34-19:00 nothing started) was not reproduced; the tests use a fake provider and a fixed clock. Liveness is read from `/proc` only (`/proc/<pid>/cmdline` must exist and name kads); a pid that the OS reuses for another kads command reads as alive, so a session whose owner died is not reconciled while that pid names a kads process. A session thread that panics leaves its row Running with a live owner, so it stays Running until its supervisor exits. Classic units Fixing with no session row (not pipeline) are not released by this packet. The hung-session path only warns; it kills nothing.
- Final run (REL-b): `cargo test --workspace -j2 --no-fail-fast`: exit 0, 876 passed, 0 failed (baseline before this packet: 865). `cargo clippy --workspace --all-targets -j2 -- -D warnings`: exit 0. Parity: `classic_parity_2026_11_16` and `frozen_parity_files_present` pass against `target/parity/kads.db` (the test's SHA-256 check passed; the store was not skipped).

## R7 — supervise, check and human roles (2026-11-16)

Decision: D-47 (supervise restarts, train actions off by default, notifier targets with quiet hours). This entry
records what the code does, checked against the source on 2026-11-16; it adds no new behaviour.

- **Check engines** (`crates/kads-job/src/check_run.rs`, header and dispatch ~188): a `check` role names its engine.
  `internal:submit_check` and `internal:negctl` run on a passing work or integrate result
  (`crates/kads-job/src/agent_run.rs` ~688-704, and `roles.rs:56` lists the names allowed in `checks`);
  `internal:score` assigns tiers from `pct` and writes a decision row with model `internal:score` (check_run.rs ~257;
  test `internal_score_assigns_tiers_from_pct_and_writes_a_decision`, `crates/kads-job/tests/check_human.rs`);
  `command` runs an argv that reads the stage contract (`kads_stages::contract`) on stdin and answers on stdout (test
  `a_command_check_that_passes_routes_pass_and_its_run_has_no_prompt`, same file).
- **Human steps and `kads resolve`**: a `human` role parks its unit and notifies once (test
  `a_human_step_holds_the_unit_and_notifies_once`). `kads resolve <unit> <outcome> [--note] [--list]` (`pipeline_cmds.rs`
  `resolve`) routes by the outcome the unit was parked with, records the person as the run's agent, and refuses any
  other outcome without writing (tests `resolve_routes_by_the_outcome_and_records_the_person_as_the_run_agent`,
  `resolve_refuses_an_outcome_the_unit_was_not_parked_with_and_writes_nothing`, `check_human.rs`). A unit held for a
  person is not resolved twice (`a_unit_held_for_a_person_is_not_resolved_twice`).
- **Classic stuck release** (`crates/kads-cli/src/reliability.rs`, `release_stuck_running` ~588): a pipeline unit
  Running with no live session row returns to Waiting without an attempt (test
  `a_pipeline_unit_stuck_in_running_goes_back_to_waiting_and_a_live_one_does_not`, ~760). A classic unit Fixing or
  Reviewing with no session is released by the same pass (test `a_classic_unit_stuck_in_fixing_or_reviewing_without_a_session_is_released`, ~813).
  The REL-b note above said classic units were not released; the later code and this test cover them.
- **Long-lived supervise** (`[role.supervise]`, `crates/kads-core/src/config/roles.rs` ~80-112; loop in
  `crates/kads-job/src/agent_run/supervise.rs`): a session is replaced when it answers `continue`, when it grows past
  `max_session_tokens` (default 254,000; test `compaction_replaces_a_session_that_exceeds_the_token_budget`,
  `crates/kads-job/tests/supervise.rs`), or when the watchdog stops it for a missed heartbeat (supervise.rs ~254-257).
  The replacement starts from a digest of the last session. Caps: `max_restarts_per_day` (default 5),
  `cost_ceiling_usd_per_day` (default 20.0), `max_sessions`. Reaching a cap holds the unit and notifies in category
  `ceiling` (test `a_restart_ceiling_of_one_holds_the_unit_and_notifies_once`, `supervise.rs`).
  A supervise step with no worktree that answers `done` completes (test `a_supervise_step_runs_one_session_with_no_worktree_and_completes_on_done`,
  `crates/kads-job/tests/agent_run.rs`).
- **Heartbeat is output silence, not `kads_progress`** (limitation). The heartbeat is the adapter watchdog's quiet
  window on the session's output (`crates/kads-adapters/src/adapter.rs` ~400-412, `StopReason::Quiet`). `kads_progress`
  (`crates/kads-mcp/src/registry.rs` ~42-44) is a one-line note shown in `kads tui`; it does not reset the watchdog,
  as far as the code shows. This is read from the source, not measured: a supervisor that works silently for longer
  than `heartbeat` is restarted even if it calls `kads_progress`.
- **Train actions over MCP are off by default**: `[actions] train` in `policy.toml` is empty unless listed, and a listed
  action needs a reason (`crates/kads-core/src/config/policy.rs` ~20-33). An action is refused without a configured
  hook and audited (test `train_action_is_refused_without_a_hook_and_audited`, `crates/kads-mcp/tests/mcp.rs`). An
  action never promotes by itself.
- **Notifier targets and quiet hours**: `[[notify.targets]]` route each category (`stall`, `recovered`, `human`, `train`,
  `ceiling`, `pipeline`; `policy.rs` ~267-285) to its own command; with no targets, one `command` receives all. In
  `schedule.toml`, `[quiet_hours]` (`crates/kads-core/src/config/schedule.rs` ~9-14) sends only the `urgent` categories
  in its window; a `to` at or before `from` crosses midnight. Tests: `notify_check_runs_the_command_with_the_text_as_last_argument`
  (`crates/kads-cli/tests/ops.rs`). The quiet-hours table is named in `crates/kads-core/tests/config_doc.rs`, the CONFIG.md guard; no test here exercises the quiet window itself.
- **Limitations**: the heartbeat limit above; the quiet-hours window has no test of its own; R7 adds no new test, and
  the facts above rest on the existing tests named here.

## R8 — templates, sim, analytics (2026-11-16)

- **Templates** (`kads init --template classic|code-review|minimal`; `cli.rs`, `init.rs`, `templates.rs`). `classic`
  (default) is the `examples/zene` instance, unchanged. `code-review` is all 34 files of `examples/pipelines/code-review`
  (prompts, agents, schemas, scenarios included). `minimal` is the new `examples/pipelines/minimal` (21 files: one
  worker agent, roles `work` and `review`, `work -> review -> complete`, a rejection back to `work` with `max_rounds = 3`,
  and `scenarios/basic.toml`). The two pipeline tables are `include_str!` lists generated from the directories and
  checked against them by `embedded_tables_match_the_example_directories` (`templates.rs`). Existing files are kept
  unless `--force` (`init_keeps_existing_files_unless_forced`). Each template initialises a fresh home and `config check`
  exits 0 (`crates/kads-cli/tests/init_templates.rs`). `minimal` prints three warnings, "tier ... has no enabled lane": its
  `tiers.toml` is copied from code-review and its lanes name no tiers.
- **Every shipped pipeline passes its scenarios in CI**: `every_shipped_pipeline_passes_every_scenario`
  (`crates/kads-cli/tests/sim.rs`) runs `kads sim` for every directory under `examples/pipelines/` that has a `repo.toml`,
  against every `scenarios/*.toml` in it, and requires exit 0. Shipped now: `code-review` (`happy-path`,
  `limits-and-timeouts`) and `minimal` (`basic`).
- **New sim expectations** (`crates/kads-cli/src/sim.rs`): `[expect.not_attempt_runs] <role> = N` counts runs whose
  outcome is `limit`, `refused`, `transient`, `stalled`, `cancelled`, `identity` or `driver-error`; `invalid_outputs = N`
  counts runs whose record has `output_errors`, which stays after a retry that then succeeds. Both fail the scenario when
  short (`short_not_attempt_and_invalid_output_counts_fail_the_scenario`).
- **`limits-and-timeouts.toml`** (code-review): the first scan answer is prose and its retry (on_invalid = retry-once,
  inside the same run) is valid; the triage falls back twice on a bad child id; child 1's first fix hits a usage limit
  (`until` four ticks on) and is retried with no round spent; the first review stalls, is not an attempt, runs again
  after the model's rest (30 ticks, 1800 s, the default limited rest of the simulated providers). Expectations: parent done, one child complete, decision fallback, min runs, one not-attempt
  fix and one review, two invalid outputs. The run takes 37 of 90 ticks.
- **Engine change needed by that scenario**: a generic step's stalled session was recorded as state `killed`, so it read as
  an attempt-like cap kill. `agent_run.rs` `generic_state` now records `stalled` for `Outcome::Stalled`. The classic
  engines keep `state_name` (`killed`), which the classic metrics read (`crates/kads-stages/tests/metrics.rs`); classic
  behaviour is unchanged. Parity (`classic_parity_2026_11_16`) still passes.
- **Analytics** (`crates/kads-stages/src/analytics.rs`; `kads stats [--since DUR] [--by role|agent|variant|lane] [--json]`,
  `crates/kads-cli/src/stats.rs`). Read-only, over finished runs (a running run is left out). Per group: runs, attempts
  (not-an-attempt excluded), outcome histogram, review acceptance as accept over (accept + reject) with n, tokens, cost,
  mean duration. Also: review acceptance by prompt variant, rounds to accept per tier (work-kind attempts before a unit's
  first review accept), cost per accepted unit (units at complete: total run cost over their count), decision accuracy by
  tier (the `kads decisions --report` figures, now computed by `analytics::decision_accuracy`, which `task_cmds.rs`
  calls), and `tiers.toml` suggestions. Every figure is printed with its n.
- **Suggestions only**: a tier whose mean rounds to accept is above 1.5 gets its `below` cut suggested 0.05 lower; one
  below 1.1 with n >= 10 gets it 0.05 higher. The rule is `analytics::suggestions` (tests in
  `crates/kads-stages/tests/analytics.rs`). Nothing writes a file; `stats_refuses_an_unknown_grouping_and_writes_nothing`
  also checks that `tiers.toml` is untouched.
- **Benchmark**: `kads bench` stays, for the classic fix attempts. Its help text, `OPERATIONS.md` and the
  `kads-stages` benchmark header now point to `kads stats` for pipeline runs.
- **Deviation, not changed**: the decision accuracy "mean rounds" (inherited from `kads decisions --report`) counts every
  work or integrate run of a completed child, including runs that were not attempts. Rounds to accept counts attempts only.
  On the limits scenario the same child reads 3.00 in decision accuracy and 1.00 in rounds to accept. Changing the report
  would change its output, so it is left as it is; this should be decided.
- **Limits**: the fake adapter scripts no token usage, so every token and cost figure in the scenario output is zero; the
  cost and token columns were exercised only for their arithmetic. The `minimal` instance uses one agent for both roles,
  as the packet asked; a real instance would give review its own agent.

## R9 — UI, docs, cutover amendments (2026-11-17)

Written from the R9 packet and checked against the tree on 2026-11-17. The items marked UNVERIFIED were not confirmed in that pass.

- **View model** (`crates/kads-ui/src/viewmodel.rs`): additive keys `kads.pipeline`, `kads.roles`, `kads.recent_runs` and `kads.awaiting_human`. Tests: `ui/tests/vm.rs` `kads_object_carries_the_pipeline_roles_runs_and_awaiting_humans`.
- **TUI** (`crates/kads-ui/src/tui.rs`): Pipeline and Tasks tabs. Tasks lists recent runs; Enter opens the unit's task card in text form. Tests on a ratatui TestBackend: `ui/tests/vm.rs` `pipeline_tab_shows_the_steps_with_counts_and_the_roles`, `tasks_tab_lists_recent_runs_and_the_footer_names_the_keys`.
- **Rune window** (`gui/`): Pipeline and Tasks tabs (`gui/src/views/pipeline.rs`, tab set in `gui/src/main.rs`, extraction in `gui/src/data.rs`). Built and unit-tested (21 passing on 2026-11-17). NOT opened on screen; not visually verified.
- **ROLES.md** (`ROLES.md`, 753 lines, "Add a role in five minutes" tutorial). The R9 packet says every command in it was run. This pass did not re-run them, so that claim is UNVERIFIED here.
- **CUTOVER.md Amendment R** (`spec/CUTOVER.md` line 16): exists, marked NOT EXECUTED, dated 2026-11-16. Not edited in this pass.
- **Doctor on real state** (`spec/DOCTOR-REAL-2026-11-16.md`): `kads doctor` exit 1, 20 findings (1 bad, 7 warn, 12 info). The bad one: `terra-priority` waits on `signal.terra_exclusive`, which no enabled stage produces, so it can never fire. Fixes made in `crates/kads-cli/src/doctor.rs` only: the `lane-ready` hint now follows the gate; the `config` hint names a file only when the warning does. Misleading output left for other files: imported accepted rows carry `at: now` (`import.rs`); the accepted count has two sources (`kads-ui/src/text.rs` against `viewmodel.rs`); a stale quota sample at 100% gives "Needs you" with no staleness qualifier; a heartbeat that never beat reports `stale: false`; three queue counts with no explanation. The R9 packet records these as fixed; see the list below for what this pass confirmed.
- **Real trial** (`spec/REAL-TRIAL.md`): written, NOT run. On 2026-11-17 the stale sentence in section 1.4 that said `sandboxes.toml` deferred bwrap to R6 was removed (the file's line 3 already says bwrap is implemented, D-41/D-42). Section 8 still carries the same stale remark (its bullet "The sandbox file says bwrap is 'not implemented until R6'"); left as it was, because this pass changed one sentence only.
- **Fixes found by running the docs** (the R9 packet's list; the status column is this pass's check):
  - Sandbox self-test passing falsely under `/tmp`: probe paths under the masked `/tmp` are refused (`check_not_under_masked_tmp`, `crates/kads-adapters/src/sandbox.rs:195`, applied at :209-212). Confirmed in code.
  - `role add human` and `role add` with an engine or command: `roles_cli.rs` `role_add_human_writes_a_valid_human_role_and_refuses_an_agent_or_an_engine`, `role_add_takes_an_engine_and_a_command_and_stays_valid`. Confirmed by test names.
  - `role show` outcomes: `roles_cli.rs` `role_show_and_list_report_the_outcomes_the_output_schema_declares`. Confirmed by test name.
  - Broken pipe: no handling found in `crates/kads-cli/src` or `crates/kads-ui/src` by grep. UNVERIFIED.
  - Command template expansion (`{model}` and friends): `crates/kads-adapters/src/template.rs` is used by `script.rs`, `opencode.rs` and `lib.rs`. Code present; no test name checked in this pass.
  - `opencode --format json`: the default tail is `--format json` (`crates/kads-adapters/src/opencode.rs:27`). Confirmed in code.
  - Extra-args placement: `with_extra_args` in `crates/kads-adapters/src/lib.rs`, from R4. Not re-checked.
  - Command-adapter MCP contract: `crates/kads-adapters/tests/mcp_config.rs` `command_writes_a_private_server_entry_and_names_it_in_the_environment`. Confirmed by test name.
  - Imported accepted timestamps: the `at: now` line the doctor report cites (`import.rs:1210`) no longer matches the file; the fix could not be confirmed. UNVERIFIED.
  - Stale-quota attention wording: `viewmodel.rs` computes stale samples (~lines 390-420); the wording change was not confirmed. UNVERIFIED.
  - Single accepted-24h source: the `v24` section takes `counts.accepted_24h` from `UnitCounts` (`viewmodel.rs` ~526-546, ~577). Confirmed in code.

## Status at end of R phase (2026-11-17)

Checks run from `zene-queue` with `-j2`; logs in `target/worker-logs/` (`r9-*.log`, `r9-*.exit`). Exit codes are unpiped.

| Check | Command | Exit | Result |
|---|---|---|---|
| Workspace tests | `cargo test --workspace -j2 --no-fail-fast` | 0 | 955 passed, 0 failed, 0 ignored (89 result blocks) |
| Clippy | `cargo clippy --workspace --all-targets -j2 -- -D warnings` | 0 | no warnings; the run finished from cache (no sources changed since the last clippy run), so it re-checked nothing |
| Parity | `cargo test -p kads-cli --test parity -j2` | 0 | 2 passed; the baseline DB was present and the log has no skip message |
| kads binary | `cargo build -p kads-cli --bin kads -j2` | 0 | built |
| Sim: code-review happy-path | `target/debug/kads sim examples/pipelines/code-review --scenario examples/pipelines/code-review/scenarios/happy-path.toml` | 0 | after 8 ticks; `sim: ok` |
| Sim: code-review limits-and-timeouts | same, `scenarios/limits-and-timeouts.toml` | 0 | `sim: ok` |
| Sim: minimal basic | `target/debug/kads sim examples/pipelines/minimal --scenario examples/pipelines/minimal/scenarios/basic.toml` | 0 | `sim: ok` |
| GUI tests | `cd gui && cargo test -j2` | 0 | 21 passed, 0 failed |
| GUI clippy | `cd gui && cargo clippy --all-targets -j2 -- -D warnings` | 0 | no warnings |

The sims ran with `TMPDIR` set to `target/tmp`. The gui build shares `zene-queue/target` (the root `.cargo/config.toml` sets `target-dir`), so `gui/target` does not exist.

- Disk: `du -sh target` = 34G. That is over the DESIGN-ROLES section 14 cap of 12 GB (which includes the GUI).
- Free disk: `/home` has 267G free of 950G (72% used), above the 100 GB floor.
- TRACEABILITY (243 F-rows): DONE 113, PARTIAL 67, DEFERRED 56, DROPPED 7. MUST rows PARTIAL 51, DEFERRED 28. Re-scored on 2026-11-17: F-146, F-232 and F-237 moved to DONE; F-235 moved from DEFERRED to PARTIAL; F-187's note was corrected (a worktree removal now exists, R6). Every test name in the F-row and DESIGN-ROLES tables was checked against the source (379 file-qualified references, 0 missing).
- DESIGN-ROLES (97 rows, sections 1-11, 13, and RELIABILITY items 1-5 plus the D-46 outside-usage row): DONE 60, PARTIAL 31, DEFERRED 6, DROPPED 0.
  - DEFERRED: native `.claude/agents` subagents (§2.2); inline `decide:` in `when` (§5.5, D-35); landlock backend (§9, D-35); `limits` enforcement (§9); schedule, event and git triggers (§10.1); config snapshot id per run (§10.7).
  - PARTIAL (the main gaps): the `input` filter, the role `timeout` kill, the `[mcp]` rate config, the `context_cap`, the pipeline `version` on runs, `config_snapshot` (always null), the train as a pipeline step (`internal:train` is named but not dispatched), the expression fallback, the quiet hours and per-category notifier targets (untested), `needs.account`, the subagent `when`, `budget`, `verify` and `scout` modes, and the per-CLI MCP config formats (unverified against the real CLIs, D-33).
- Not verified in this pass: the real CLIs (claude, opencode, codex, luna, haiku) were not run; no model was called; the owner's 135-ready stall scenario was not reproduced; the Rune window was not opened on screen; `kads sandbox test` was not re-run here (its pass is recorded in R6 and the sandbox_cli tests).

## Phase Z — Zene instance (2026-11-17)

The Zene instance (`instances/zene/`) is the KADS configuration that would replace the Python pipeline. It is a shadow: nothing has been run against the owner's state, and cutover is not started (see `spec/CUTOVER.md` Amendment Z). The packet notes are in `target/lanes/notes/` (outside WORK). The Z-numbers below follow `spec/RESUME-2026-11-17.md`; a few packets have no Z-number in any source and are marked so.

| Phase | What | Packets | Decisions |
|---|---|---|---|
| Z1 | Instance from `LANES.json`: 24 lanes 1:1, instance tiers, classic status map so imported units keep their steps | Z1 (instance and status map) | D-51, D-52 |
| Z2 | Prompts: `[prompt_vars]`, `{% include %}`, builtin fix and review briefs from prompt files; prompts not yet wired to roles | W1a (Z2c prompt packet), W1b (duet prompts) | D-55, D-61 |
| Z3 | Duets: pairings as agents with a partner subagent (14 pairings), pairing-level duet prompts | W1c (pairings) | D-65 |
| Z4 | Cheapest capable lane first: `cost_rank`, `any_tier` | Z4 | D-49 |
| Z5 | Explicit ranking `[ranking]`, `kads rank` | Z5 | D-48 |
| Z6 | No per-lane caps: `max_open = 0`, `kads doctor` rule `per-lane-caps` | Z6 | D-50 |
| Z7 | Non-train Python test ports and the account and session rules | G4 (test ports), W4 (accounts; no Z-number in any source), G1-G3 (test ports, see below) | D-56, D-67 to D-69 |
| Z8 | Train, CI and autobuild: Terra gate, Sol repairs, bar hardening, hand-off, CI policies, build pool | Z8a, Z8a2, Z8b, Z8b2, Z8b3, Z8c, Z8d, Z8e | D-57 to D-60, D-62 to D-64, D-66 |
| Z9 | Docs: TEST-PORT and TRACEABILITY counts, this section, CUTOVER amendment Z, `spec/ZENE-INSTANCE.md`, one sim attempt | this packet | none (no decision) |

Packets (one or two lines each; the decision is in `spec/DECISIONS.md`):
- **W2 (D-53)**: `[[trigger]].step` (a unit from `kads submit` enters the step named); the autopilot OOM flag read from the store (`last_train_oom`, heuristic `is_oom_kill`; systemd oom-kill is not visible); `[[provider]].unverified` shown by doctor as info.
- **W3 (D-54)**: generic `[[pace]]` per account, the port of `qwen/luna_pace.py` (`kads-quota/src/pace.rs`, gate `pace`). The instance pairs codex with `unpaced = ["review"]` (LUNA-QA-UNPACED). The pace needs the codex weekly sample that W4 added (below); none has been observed yet.
- **W4 (D-56)**: session accounts resolved for every lane: the lane's account, else the picked agent's, else the provider default. Added the `json-file` quota probe kind and the instance's `codex-weekly` probe (`instances/zene/quotas.toml`, reading `~/.local/share/codex-banked-reset/state.json`, field names from `usage_monitor.py`). The state file was not opened, and the `~` expansion has no test.
- **W1a (D-55)**: `[prompt_vars]` exposed as `vars.<key>`; `{% include %}` resolved against the config directory (absolute paths and `..` refused); builtin fix and review briefs from `prompt` files. Several shipped prompts are not wired (W1a section 4).
- **W1b (D-61)**: `[[agent]].duet_prompts`, a read-only lead, adapter prompts and the run record. The live duet reads `runner.pairing`, so the agent-level prompts are inert on the instance (W1b deviation 1).
- **W1c (D-65)**: `[pairing.<name>].duet_prompts`. The agent table replaces the pairing table as a whole. `agents/duet-context.md` is not wired (three reasons in the W1c notes).
- **Z8a (D-57)**: Terra as a generic sweep gate `[sweep_gate]`: exclusive dispatch after train 26, required fixes first, a train postponed (not failed) while a Terra finding or sweep is open. The instance's old disabled policy is replaced by the table.
- **Z8a2 (D-60)**: three fidelity fixes to the Terra gate: the Python waiting rule (a SUMMARY on disk satisfies a kind with no record), `failed` and `running` records, and the `starts_with` expression operator.
- **Z8b (D-58)**: verified train repairs: table `repairs` (migration 3), `[repair]` config, structured checks, the queue, verify, apply and promotion steps. Sol's `handle()` session is not ported.
- **Z8b2 (D-63)**: the train failure hand-off to the supervise step and the postponed-streak watch (`[train.handoff]`, on in the instance). The `urgent` action is accepted and ignored.
- **Z8b3 (D-64)**: repair checks run jailed (`[repair] sandbox = "worktree-rw"`), and the Python ledgers seed KADS through `import-legacy`. `[repair] enabled = false` on the instance. The jail has not run under bwrap.
- **Z8c (D-59)**: bar judging (`judge_bar`), contained train commands (`sh_contained`, session kill), an RSS budget, OOM halving once per kill, the display-version ledger and the train record. The instance's version seed is commented out, so the first promotion is refused until `import-legacy` has run.
- **Z8d (D-62)**: hosted CI behind `[ci]` and two named policies (`ci-push`, `ci-watch`). On the instance both policies and `[ci]` are disabled. Nothing was pushed and no `gh` or `git` network call was made.
- **Z8e (D-66)**: `[build_pool]` model with its dispatch gate, the blocked-build stamp, and the merge train as a build. The instance has it commented out (OFF). The jobserver stays external (F-041 PARTIAL).
- **G1 (D-67)**: conflict forecast and the freshness gate, `[train.freshness]` (`kads-train/src/forecast.rs`). Off on the instance.
- **G2 (D-68)**: log-content loop detector `[reliability.loop_guard]` (on in the instance with `action = "log"`) and the scope guard `[scope_guard]` (on, `fail = false`). F-141 and F-146 are DONE.
- **G3 (D-69)**: `[[negctl.submit_rules]]` (realtime, POSIX-absolute and GUI-drive rows, the instance's three PY rules); OpenCode free-route helpers (no caller yet); the duet fresh-lead digest.
- **G4 (no decision of its own)**: Rust tests for the PORT rows (27 new tests, `kads-job/tests/duet_port.rs` and others). 25 PORT rows became COVERED and 4 became GAP.
- **F1 (D-70)**: `[train] freshen_skip_merged` (default false, set true on the instance) is the skip of a train-merged branch, its own key. Settles the open owner question in TEST-PORT.
- **F2 (D-71)**: the dispatch claim uses the canonical identity of a unit (`canonical_unit`, as PY `issue_id`). The ledger's `issue_id` and the claim still differ on doubled `-port-port` suffixes (flagged for review).

Counts and tests:
- Workspace tests: 955 passed at phase start (R9 run). Final run of this packet, `cargo test --workspace --no-fail-fast` in the lane: 1347 passed, 1 failed, 1348 tests in all. The one failure is `kads-mcp` `socket_round_trip_handshake_then_messages` ("path must be shorter than SUN_LEN"), the known lane-only failure that LANE-RULES names; it passes in the root tree. Sum of 116 `test result:` blocks.
- Clippy: `cargo clippy --workspace --all-targets -- -D warnings` exit 0, no warnings.
- Parity: `cargo test -p kads-cli --test parity` exit 0 (2 passed). `spec/parity/` is byte-identical to the lane base.
- TEST-PORT (phase Z close): 454 rows, COVERED 220, PORT 0, NOT-APPLICABLE 85, DROPPED 16, GAP 133 (from 241 / 85 / 32 / 80 / 16 at phase start). Details in `spec/TEST-PORT.md`, "Changes 2026-11-17 (phase Z)".
- TRACEABILITY: 243 F-rows, DONE 114, PARTIAL 69, DEFERRED 53, DROPPED 7 (the R9 summary said 113/67/56/7). MUST PARTIAL 52, MUST DEFERRED 26. Phase Z section (24 decisions): DONE 10, PARTIAL 14.

Sim and shadow checks (lane, on copies; the instance directory was not run in place):
- `kads sim examples/pipelines/code-review --scenario .../happy-path.toml`: exit 0, `sim: ok` (8 ticks).
- `kads sim examples/pipelines/code-review --scenario .../limits-and-timeouts.toml`: exit 0, `sim: ok` (37 ticks).
- `kads sim examples/pipelines/minimal --scenario .../basic.toml`: exit 0, `sim: ok` (4 ticks).
- `kads sim` on the zene instance with a bug scenario: NOT RUN, see below. No file was kept.
- Shadow config: `kads --home <copy> config check` exit 0, `config ok (cb1d2d9854c9)`, 7 warnings (tiers bug, bug-easy, bug-urgent, bug-hard have no enabled lane; role integrate and patrol-scan are not served by an enabled lane; train-sol max_open 0 against max_sessions 1).
- Shadow doctor: exit 0, `doctor: 29 finding(s): 0 bad, 11 warn, 18 info`. The per-lane cap finding is `[info] per-lane-caps: no per-lane caps: every enabled lane has max_open 0, no slot_group, and no model slot limit; only the [global] caps apply`. The 4 quota-stale warnings are expected on an empty shadow (no quota samples yet). The doctor made no network call.
- Shadow `kads plan`: exit 0, `0 starts`, nothing written.
- Shadow `kads why`: exit 0, 24 lanes, 0 would start; all 8 enabled lanes are `BLOCKED at sweep_gate` (see the Terra finding below).
- Doc-only fixes in this packet: the F-215 row's unescaped `|` in a code span (TRACEABILITY); the F-103 and F-134 rows and the TEST-PORT Luna and Terra text, corrected where they described the codex probe or the submit rules as missing (the probe and the D-69 rules are in the instance). No code, no DECISIONS.md, no parity file changed.

Why the zene instance sim could not run (no code changed):
- `kads sim` copies the instance and rewrites `accounts.toml` to hold only the agents' accounts (`crates/kads-cli/src/sim.rs` `rewrite_instance`, the `accounts` write). The instance's providers, quota probes, pace and default accounts name `personal`, `work`, `codex` and `opencode-go`, which are then undefined. The simulated instance does not validate: `providers.toml:24`, `:45`, `quotas.toml:19-41`, `policy.toml:95`.
- The built-in `fix` and `review` roles run on the lanes' own models, not on `[[agent]]` entries, and the sim gives every provider an empty fake script. The scenario cannot script them.
- Every bug lane on the instance is disabled (`haiku-bugs`, `haiku-bugs-2`, `urgent-*`, `sonnet-escalated`, `duet-bugs`), so a bug has no lane to start on even with a working sim.
- The scenario file was written, run, and removed because it did not run (`instances/zene` is unchanged). `examples/pipelines/code-review/scenarios/happy-path.toml` is the model for a future one.

Findings from the shadow and the notes (not fixed here; see CUTOVER Amendment Z):
- Terra gate: `kads why` blocks every lane at `sweep_gate` on an empty store. The buttons sweep has no `SUMMARY.md` for `050/m0-train-35` (`terra-pilot/buttons/runs/m0-train-35` has no SUMMARY; the session sweep has one). The gate reproduces the Python hold, and it needs an owner decision (record the sweep or accept the gap).
- Clef: the `clef` lane is `enabled = true` and runs `clef-run`, a command that does not exist in the repository. Its provider is marked unverified; doctor reports that as info only.
- Duet lanes: `RESUME-2026-11-17.md` disabled five duet lanes in the Python `LANES.json` at the 01:35 pause. The instance's `lanes.toml` still has `enabled = true` on `duet-features`, `duet-opus-deepseek`, `duet-deepseek-haiku`, `duet-sonnet-deepseek` and `duet-sonnet-haiku`.
- Pending legacy repairs: the seven `pending` rows in `merge/SOL-REPAIRS.json` (read, not run) all name base `fa4a5f2e785c73e32216931e33cdbe140c06647d` (train 35). Six are `ci-repair-*` rows from the hosted CI, which the owner stopped on 2026-10-29. The next train on that base would apply them once repairs are on.
