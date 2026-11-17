# Lane y2-relax: notes for the lead

Scope: owner decisions of 2026-11-17 (Terra as a ranking preference, not a hold; no Luna pacing; stale quota must not hard-block). Packet steps 1 to 6 of the brief. Edits are in this lane's WORK copy only.

## 1. Sweep gate mode (`[sweep_gate].mode`)

- `kads-core/src/config/policy.rs`: `SweepGateCfg.mode: String`, default `"enforce"`; `advisory()` helper; consts `SWEEP_MODE_ENFORCE` / `SWEEP_MODE_ADVISORY`.
- `kads-core/src/config/validate.rs` `sweep_gate()`: any other value is an error (checked even when the gate is off).
- `kads-cli/src/schema.rs`: the `mode` key is listed.
- Dispatch (`kads-dispatch/src/engine.rs`):
  - `sweep_exclusive()` is now enforce-only; `sweep_would_hold()` is the signal in either mode. Advisory never refuses, never prefers Terra over exempt units, and never filters candidates (`sweep_refusal`, `prefer_terra_over_exempt` are off).
  - `sweep_advisory_line()` puts `sweep_gate (advisory): Terra exclusive would hold this lane: <reason>` into the lane's GateResult evidence under `advisory`. It is omitted when the lane's pick is a Terra or exempt unit.
  - `kads why` (`explain.rs` `lane_block`, via `advisory_text`) prints it as one line. `kads plan` (`kads-cli/src/dispatch_cmds.rs`) prints `<lane>: <line>` for each lane that has one.
  - The enforce refusal text is now the shared const `SWEEP_HOLD_REASON`; enforce output is unchanged.
- Train (`kads-train/src/sweep.rs`, `train.rs`):
  - `Snapshot.advisory`, set from the mode. The state (open, required, waiting, reason) is still computed.
  - `select_candidates` is now `order_candidates` plus the enforce wrapper. `select_candidates_advisory` keeps the same order (required Terra fixes first) and writes a missing or wrong-commit required fix to the train notes.
  - `train.rs`: the step-1b postponement becomes a note under advisory. `sweep_hold()` (step 8b and step 12) does the same for the merged gate.
  - `sweep_why_lines` marks the gate `(advisory)` and says `does not hold the next train; enforce would hold it: <reason>`.
  - The train log is the train's notes, which land in the `train ... promoted` event. A postponement that would have happened is recorded there. A train that is postponed for another reason does not write notes.

## 2. Terra ranking term

- `kads-dispatch/src/rank.rs` `term_key(Terra)`: `data.terra` OR (`[sweep_gate].enabled`, any mode, and `item_filter` matches). The filter is read over `unit.*` only, through a new `expr_ctx::unit_fact(cfg, unit, field)` free function (the unit half of `EvalCtx`, now shared). A `lane.*` reference does not match, as in kads-train `is_terra`.
- Without an enabled `[sweep_gate]` the term is exactly the old `data.terra` read.
- Cost: `Expr::parse` runs per unit per call of the Terra term. Not measured.

## 3. Stale quota: `on_stale = "use_last"`

- `kads-core/src/model.rs` `OnStale::UseLast` ("use_last"). `kads-core/src/config/quotas.rs` is unchanged (it already takes `OnStale`).
- `kads-quota/src/admit.rs` `admit()`: under `use_last` the latest sample is used whatever its age. `assume_limited` and `assume_ok` are unchanged.
- No sample at all under `use_last`: no verdict (`continue`), the same as `assume_ok`. This is my reading; the owner text does not cover it. Flagged for the lead.
- `stale_used_note(cfg, view, account, window, now)`: `stale sample (age Xm) used as last known` when the window is `use_last` and its sample is stale. The dispatch `gate_account_brake` and `gate_quota_window` texts append it (`kads-dispatch/src/engine.rs` `verdict_text`). `kads status` / `kads ops` explain text is not changed.
- `kads-cli/src/doctor.rs` `quota-stale` names the `use_last` effect (and the no-sample case).
- Admit variant shapes are unchanged (the existing tests construct `Brake` and `Limit` by value).
- CONFIG.md rows: `[defaults].on_stale`, `[[window]].on_stale`, the gate 10 row.

## 4. Instance edits (`WORK/instances/zene`)

- `policy.toml`:
  - `[global]` max_reviews comment rewritten as asked.
  - `[[pace]]` table and its comment block deleted (the whole block through `others = ["opencode-go"]`). No `[[pace]]` table remains.
  - `[ranking]` terra comment fixed (no longer says the gate makes them exclusive).
  - `[sweep_gate]`: header comment updated, `mode = "advisory"` added with a comment, `note` replaced with the owner 2026-11-17 text. The old note is kept as a comment line marked "Previous note (history, enforce mode...)".
- `quotas.toml`: `codex-weekly` `[[probe]]` and its comment block deleted. `on_stale = "use_last"` on both `work` `[[window]]`s, with a comment quoting the owner decision.
- Docs: `CONFIG.md` (on_stale rows, new `[sweep_gate].mode` row, the `[ranking]` terra text, the gate 3 and gate 10 rows, a note that the instance has no `[[pace]]`). `spec/ZENE-INSTANCE.md` "Pacing" section rewritten. `OPERATIONS.md` had no pace or codex-weekly reference. Pace code and tests are untouched.
- `spec/DECISIONS.md` is not edited (D-81 is below).
- Shadow `config check`: `config ok (024a495cb4f2)`.
- Shadow `doctor`: `doctor: 29 finding(s): 0 bad, 11 warn, 18 info`, exit 0. No pace or probe finding. The four `quota-stale` warnings are the work and personal windows with no sample in a fresh shadow (expected). Work shows the new `use_last` text.

## 5. Gate review (table; nothing changed in this step)

"ON" is the state in the instance file as written. Class: SAFETY = quota, limits, floors, credentials, sandbox, budgets or rounds that stop runaway cost. ROUTING = owner model or lane routing. ORDERING = only decides order or batching.

Dispatch gates, in `GATES` order (`kads-dispatch/src/engine.rs`):

| Gate | Where | Refuses when | ON in instance | Class |
|---|---|---|---|---|
| enabled | engine.rs:352 | the lane has `enabled = false` | 8 lanes on (duet-features, duet-opus-deepseek, duet-deepseek-haiku, duet-sonnet-deepseek, duet-sonnet-haiku, luna-qa, clef, train-sol); the rest off | ROUTING |
| pause_window | engine.rs:364 | an active `[[pause_window]]` with `stops` dispatch | OFF (one table, `enabled = false`, expired 2026-11-12) | ROUTING |
| policy_hold | engine.rs:399-441 | `[global].features_on` false for feature lanes; `lane.when` false or unparsable; an active `effect = "block"` policy | features_on = true (no block). `luna-fix-off` ON (openai-codex, fix role; exempt train-sol, patrol). `bugs-hold`, `work-after-personal`, `ci-push`, `ci-watch` OFF | ROUTING (luna-fix-off is the owner's Luna review-only rule) |
| sweep_gate | engine.rs:442 (sweep_refusal / prefer_terra_over_exempt in fix_survivors and review survivors) | enforce-only now: exclusive while the Terra gate is open, a lane without a Terra or exempt unit | OFF in effect: `mode = "advisory"` (never refuses) | ORDERING |
| slot_group | engine.rs:568 | another lane holds the same slot_group | OFF: no lane sets slot_group | ORDERING |
| max_open / max_new_units | engine.rs:636 | lane holds max_open sessions, or max_new_units reached | OFF: every lane max_open 0 (unlimited); no max_new_units | SAFETY (parallel-session limit) |
| global_cap | engine.rs:671 | `[global].max_concurrent` (5) reached for fix lanes; `[global].reserved` slots held back; `max_reviews` (3) reached for review lanes | ON (max_concurrent 5, max_reviews 3); reserved OFF (empty) | SAFETY (concurrency) |
| build_pool | engine.rs:378 | `[repo.build_pool]` builds in use reach max_builds | OFF: repo.toml has no build_pool | SAFETY (resource) |
| review_backlog | engine.rs:732 | the review backlog caps fix starts (autoscale factor) | ON (`[autoscale]` enabled, backlog_slow 12, backlog_hold 24) | ORDERING (trades fix starts for review throughput) |
| account_available | engine.rs:870 | account verdict Unknown, Disabled, Identity or Manual | ON as a rule; no account is disabled. Identity and Manual come from runtime blocks | SAFETY (credentials and identity) |
| account_brake | engine.rs:884 | account verdict Brake (five_hour at or over brake_pct) | ON: work brake 40 (standing; the 2026-11-10 period has ended); personal brake 100 (OFF) | SAFETY (quota) |
| quota_window | engine.rs:898 | verdict Limit (sample at or over limit_pct), Stale, Infra or Reserve; a failover-pinned unit not admitted | Limit ON (100%). Stale: work is `use_last` (no age refusal, D-81); personal `assume_ok`. Reserve OFF (`enabled = false`) | SAFETY (quota) |
| pace | engine.rs:959 | Luna pace level caps a scan or fix start | OFF: no `[[pace]]` table (removed 2026-11-17). The code remains | SAFETY (quota pacing), now removed from the instance |
| provider_resting | engine.rs:1062 | model retired, or a runtime rest on the model or its provider | Retired: none. Rests are runtime (set after failures) | SAFETY (stops retry churn and spend) |
| model_slots | engine.rs:1093 | model `slots` in use | OFF: every model slots 0 | SAFETY (resource) |
| schedule_block | engine.rs:1146 | model `block` window (days, hours, tz, lead) | ON for opencode-go/deepseek-v4.1-flash: Mon-Fri 01:00-04:00 and 06:00-10:00 UTC, lead 45 min ("double price") | SAFETY (cost) |
| ram_floor | engine.rs:1184 | RAM available minus floor minus planned is under the lane's need; fails closed if RAM cannot be read | ON: ram_floor_gb 6, gaming 12 | SAFETY (resource) |
| disk_floor | engine.rs:1212 | free disk under `[resources].disk_floor_gb` | ON: 40 GB | SAFETY (resource) |
| queue_has_work_for_tiers | engine.rs:1249 | no unit passes the lane's filters: tiers, kind, urgent_only, max_pct, deps, packet readiness, claims, policies, any_tier | Always active when a lane has no unit. Lane filters ON: `tiers` on every lane, `urgent_only` (haiku-urgent, sonnet-urgent), `max_pct` (haiku-bugs 0.35, haiku-bugs-2 0.5, duet-bugs 0.5). `any_tier` ON for every lane | ROUTING (tiers, kind, urgent, pct, any_tier); deps and packet readiness are ORDERING |
| claim_conflict | engine.rs:1314 | the unit is claimed by another lane, directly or through its canonical alias (D-71) | ON whenever a claim exists | ORDERING (decides which lane takes a unit; prevents a double claim) |

Other dispatch filters that remove units without a gate row:
- `prefer` policies (`prefer_refusal`, engine.rs:559): none in the instance. OFF.
- Review diversity (`[review.diversity]`): `enabled = false`. OFF. (ORDERING if turned on.)
- `fix_survivors` / `select_review` filters (`same_family`, deps, packet readiness, pct): ORDERING.

Outside the dispatch GATES list (they refuse at job or train time):

| Refusal | Where | Refuses when | ON in instance | Class |
|---|---|---|---|---|
| per-unit budgets (`ledger::gate`) | kads-job/src/ledger.rs:191-234; called at kads-job/src/run.rs:182 and agent_run.rs:145 | `max_new_sessions` 8 per unit, diagnostic budget, BlockedBuild/BlockedDiagnostic status | ON: `[budgets].enabled = true` | SAFETY (budgets stop runaway cost) |
| rounds | kads-job/src/run.rs:507-509; review_job.rs:421-423 | bug rounds past `max_rounds_bug` (2), feature rounds past `feature_max_rounds` (2): escalation | ON | SAFETY (rounds) |
| train: lock | kads-train/src/train.rs:715-730 | another train holds the lock | runtime | SAFETY |
| train: sweep gate | train.rs:188, 393, 528 | enforce: waiting, open, or missing required fix | advisory: notes only | ORDERING (now advisory) |
| train: worktree not clean | train.rs:194 | train worktree dirty | runtime | SAFETY |
| train: batching | train.rs:214, 228 | nothing to merge; fewer than `min_candidates` (25) and oldest waited under `max_wait_h` (24 h) | ON | ORDERING (batching: a train waits for 25 candidates or 24 h). Lead to decide |
| train: `max_merges` 40 | train.rs (candidate cut) | more candidates than 40 | ON | ORDERING |
| train: disk floor | train.rs:239 | free disk under `disk_floor_gb` (40) | ON | SAFETY |
| train: build revert cap | train.rs:407 | build still broken after `max_reverts` (6) | ON | SAFETY (stops churn) |
| freshness forecast | kads-train forecast (`[train.freshness]`) | early train or ordering only, never a refusal | absent: OFF | ORDERING |

Items the lead should decide (ORDERING, ON): review_backlog (autoscale), claim_conflict (as a dedupe), train batching (25 candidates / 24 h), train `max_merges` cut, the deps and packet-readiness filters. Items that look like owner-routing but are not in the owner's list: `features_on` (true), lane `tiers` and `max_pct` filters.

## 6. Decision D-81 (for spec/DECISIONS.md; not edited here)

| ID | Decision | Why | Status |
|---|---|---|---|
| D-81 | Owner 2026-11-17: Terra must not block everything; the Terra gate becomes a ranking preference, Luna pacing is dropped, and stale quota must not hard-block. (a) `[sweep_gate].mode = "enforce" \| "advisory"` (default enforce; other values refused). Advisory never refuses: dispatch is not exclusive and does not prefer Terra over exempt units, so ordinary work runs; the lane's pick or refusal carries an `advisory` line (`sweep_gate (advisory): Terra exclusive would hold this lane: ...`) shown by `kads why` and `kads plan`. A train is not postponed for sweeps or open findings and `merged_gate` does not refuse; what enforce would have done goes to the train notes. Required Terra fixes still go first (`select_candidates_advisory`); a missing or wrong-commit required fix is a note. `kads why --train` marks the gate advisory. (b) The ranking term `terra` is true for `data.terra` OR, when `[sweep_gate]` is enabled (any mode), the `item_filter` matches, evaluated over `unit.*` (`rank.rs`, `expr_ctx::unit_fact`). With no sweep gate the term is unchanged. (c) `[defaults]`/`[[window]]` `on_stale = "use_last"` (`OnStale::UseLast`): a stale sample's numbers are used as if fresh for the limit and brake; staleness alone never blocks; no sample is no verdict; dispatch text adds `stale sample (age Xm) used as last known`. `assume_limited` and `assume_ok` are unchanged. (d) Instance: `mode = "advisory"` on `[sweep_gate]`; `[[pace]]` table removed; `codex-weekly` probe removed; `on_stale = "use_last"` on both work windows. The pace code and its tests stay. | Owner decision 2026-11-17 (Terra not a hold; no Luna pacing; quota-stale not hard). Enforce mode stays available, so the D-57/D-60 behaviour is one config line away. | proposed (lead to confirm) |

## 7. Test port and counts

- `spec/TEST-PORT.md`: no rows changed. No count or summary line changed. `spec/TRACEABILITY.md`: no change. `spec/parity/`: no change (`diff -rq` against base is empty).
- New tests (17):
  - kads-core lib, `config/validate.rs`: `sweep_gate_mode_is_enforce_or_advisory`.
  - kads-quota `tests/quota.rs`: `stale_sample_under_the_limit_is_admitted_under_use_last`, `stale_sample_over_the_limit_still_limits_under_use_last`, `stale_sample_over_the_brake_still_brakes_under_use_last`, `assume_limited_still_blocks_a_stale_sample`, `use_last_stale_note_names_the_age_and_only_when_stale`.
  - kads-train `tests/terra_gate.rs`: `test_advisory_select_puts_required_terra_fix_first_and_notes_a_missing_one`, `test_advisory_gate_reports_its_state_but_is_not_a_hold_for_the_train`, `test_advisory_train_is_not_postponed_for_an_open_terra_finding`.
  - kads-dispatch `tests/sweep_gate.rs`: `advisory_admits_a_non_terra_fix_while_exclusive_with_the_info_line`, `advisory_admits_a_non_exempt_feature_on_a_personal_lane`, `advisory_has_no_info_line_when_the_pick_is_terra_or_exempt`, `advisory_keeps_terra_as_a_ranking_preference_not_a_hold`, `advisory_is_not_exclusive_so_a_non_exempt_lane_with_only_non_terra_work_starts`, `enforce_refusals_carry_no_advisory_line`, `terra_rank_term_reads_the_item_filter_when_the_sweep_gate_is_configured`, `terra_rank_term_is_data_terra_alone_without_an_enabled_sweep_gate`.
- No existing test assertion was changed or removed. Two existing test files gained content: `tests/config_doc.rs` (the list of known keys gains `mode`, one line) and appended tests at the end of `tests/sweep_gate.rs`, `tests/terra_gate.rs`, `tests/quota.rs`, and the kads-core validate test module.

## 8. Commands and results (WORK, exit codes unpiped via `; echo EXIT=$?`)

- `cargo build -p kads-cli`: EXIT=0.
- `cargo test -p kads-quota --test quota -p kads-train --test terra_gate -p kads-dispatch --test sweep_gate`: EXIT=101 at first (one wrong expectation in my own test, then one `Vec<AcceptedRow>` equality with `Utc::now()` timestamps in my own test). Both fixed in the new tests. `terra_gate` rerun: EXIT=0, 35 passed.
- `cargo test --workspace --no-fail-fast` (log `target/w-test-workspace.out`): EXIT=101. Summed `test result:` passed=1364, failed=1. The one failure is the known lane-only `kads-mcp socket_round_trip_handshake_then_messages` ("path must be shorter than SUN_LEN"), not touched. Total 1365 = 1348 (lane start) + 17 new.
- `cargo test -p kads-cli --test parity`: EXIT=0, 2 passed.
- `cargo clippy --workspace --all-targets -- -D warnings` (log `target/w-clippy.out`): EXIT=0.
- Shadow `kads --home <shadow> config check`: EXIT=0, `config ok (024a495cb4f2)`. Shadow: `WORK/target/tmp/shadow-1794935584`.
- Shadow `kads --home <shadow> doctor`: EXIT=0, `doctor: 29 finding(s): 0 bad, 11 warn, 18 info`.

## 9. Not verified or assumed

- The advisory line through the real CLI on a live store was not run (no store, no exclusive signal in a shadow). Its rendering (`lane_block`, the `plan` loop) is compiled but not asserted by a test.
- Train notes for advisory are written to the train's `w.notes` and reach the promoted event. Tests assert the verdict and the candidate selection, not the notes text in the store.
- The advisory line wording ("would hold this lane") is approximate when the lane's pick is non-Terra but enforce would have picked a Terra survivor instead.
- The Terra term parses the filter per call (no cache). Cost not measured.
- `use_last` with no sample: no verdict (my reading, see section 3).
- `kads status` / `kads ops` explain text does not show the stale note; only dispatch gate texts do.
- In advisory the Terra preference comes only from the `[ranking]` terra term (instance position 3). The exclusive-only preference is off. Lead to confirm this is the intended ranking behaviour.
- I did not run `kads why`/`plan` on the instance (shadow or live); the doctor and config check are the only instance-level runs.
