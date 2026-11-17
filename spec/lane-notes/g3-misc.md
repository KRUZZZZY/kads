# LANE-NOTES: g3-misc

Lane g3-misc ports three PY test groups: submit-check pattern rules, the OpenCode free-model catalogue,
and the duet lead digest and testing rules. Haiku tier pricing is not ported.

## Decision (for DECISIONS.md, D-69)

| D-69 | Submit-check pattern rules, OpenCode free-route helpers, duet fresh-lead digest. (a) `[[negctl.submit_rules]]` (`kads-core` `config/repo.rs`, `SubmitRule`, `RuleMode`) carries the PY realtime, POSIX-absolute and GUI-drive checks as configurable rows; `kads-job/src/checks.rs` parses the -U0 diff (`added_by_file`), runs `rule_hits` and adds the rows (`rule_items`) for feature units. The Zene instance (`instances/zene/repo.toml`) carries PY's three rules; with none configured no rows are added. F-134 stays PARTIAL: touched-file gates, registrations, docs and undo are still not Rust checks. (b) `kads-adapters/src/opencode_free.rs` ports PY `eligible`, `parse_catalog`, `profile` and `text_from_events`. A step_finish without a token record now counts as a step, so its cost reaches the cost cap. A `Killed` CostCap with cap 0.0 rests the model for `NONZERO_COST_REST_S` (3600 s) in `run.rs`. (c) The duet lead review call of a fresh (non-resumed) lead carries the plan summary and the packet history (`digest`), rendered by the shipped `instances/zene/prompts/duet-lead-review.md`. The built-in review template is unchanged. Haiku tier pricing is not ported. |

## Count deltas (spec/TEST-PORT.md; summary lines not changed)

- qwen/test_opencode_free.py: 5 rows GAP -> COVERED (test_paid_or_non_coding_models_are_refused, test_every_auxiliary_model_is_the_selected_free_model, test_catalog_filters_nonzero_cost, test_provider_errors_are_not_part_of_final_answer, test_catalog_skips_unverifiable_records_and_checks_identity). Row test_nonzero_cost_pauses_even_when_cli_already_exited stays GAP (see below).
- qwen/test_submit_check.py: 4 rows GAP -> COVERED (all four).
- duet/test_duet.py: 2 rows GAP -> COVERED (test_fresh_lead_gets_the_digest, test_lead_prompts_carry_testing_rules). test_haiku_tier_pricing stays GAP.
- Net: 11 rows GAP -> COVERED.

## Partial or not done (why)

- test_nonzero_cost_pauses_even_when_cli_already_exited stays GAP. KADS covers the stop (cost cap 0 stops on the first nonzero step, drain after exit included). The pause is per model (rest 3600 s on the model), not for all OpenCode models as in PY. KADS does not write PY's `opencode-*-usage.json` record.
- test_haiku_tier_pricing (GAP): tier pricing needs Price tier fields (`kads-core/src/config/providers.rs`) and per-request pricing. `price_usd` is only called on session totals (`kads-adapters/src/claude.rs:158`).
- test_rate_limit_falls_back_only_if_tree_has_not_changed (PY, not in the brief's six): not ported.
- OpenCode helpers are pure functions with no caller yet. No production path fetches the catalogue or refuses a paid model for a lane. `ALLOWED` mirrors PY's allowlist as a constant, not as config.
- Built-in REVIEW_TEMPLATE (duet.rs, pinned by the sha test at duet.rs:~1288) has no digest. Only the shipped template path gets it. The pin is unchanged.
- Submit rule regexes are compiled at submit time, not by `config check`. A bad pattern makes a FAIL row ("rule X: bad line pattern").
- The `[[negctl.submit_rules]]` keys are listed in CONFIG.md and in `CONFIG_FIELDS` (kads-core/tests/config_doc.rs), which gained 10 names.

## Test edits (no assertion changed)

- kads-job/tests/checks.rs: helpers `cfg()` and `submit()` gained the new fields (`submit_rules: Vec::new()` / `&[]`).
- kads-core/tests/config_doc.rs: `CONFIG_FIELDS` gained submit_rules, include_comments, hint, kinds, mode, context, label, fail (coverage only).
