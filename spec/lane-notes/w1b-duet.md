# Lane w1b-duet: notes for the lead

## Decision D-61 (for WORK/spec/DECISIONS.md; not edited in the lane)

| Decision | Why | Status |
|---|---|---|
| D-61 | Duet prompts, read-only lead, adapter prompts, run record. (a) `[[agent]].duet_prompts` (`kads-core` `config/agents.rs`, `DuetPrompts`) names minijinja files for the duet's plan, review, retry, final and worker turns. A pairing runner renders a named file with the unit's `PromptContext` and a `duet` object set for that turn (`brief`, `max`, `packet`, `packet_id`, `worktree`, `handoff`, `worker_stopped`, `commits`, `diff_stat`, `dirty`, `diff`, `queue`, `reason`, `plan`, `notes`, `git_log`, `git_status`, `history`, and the flags `lead_resumed`, `lead_stopped`, `lead_readonly`, set only when they hold). `vars.max_packets_per_plan` and `vars.worker_max_requests` are the duet's limits for that render. A turn with no key keeps the built-in text, byte for byte (`duet::tests`). (b) A duet lead's turns bind the worktree read-only under bwrap (`sandbox::wrap_read_only_worktree`; its git admin paths read-only too). The worker keeps the writable binding. The lead's prompts include `agents/duet-lead-readonly.md` when `duet.lead_readonly` holds (read-only lead, or an OpenCode lead, as PY's prefix). (c) `[[role]].prompt_by_adapter` (`kads-core` `config/roles.rs`) lists prompt files appended after the role's prompt when the session's adapter kind (the runner's name) matches. It applies to a `builtin:fix` brief and to a generic role's session. The Zene fix role lists the Claude trailer and the Claude run note for `claude`. (d) `fix-template.md` in a run folder lists the prompt files when a `builtin:fix` role prompt composed the brief (`brief::fix_template_record`); without one it is the placeholder template as before. | The ported duet prompts used `unit.data.*` keys no engine set; the built-in duet ignored agent prompts. PY ran opencode leads read-only by prefix and the KADS lead could write its worktree under bwrap. The Claude trailer and run note were never reached by the fix brief, and the run record showed the placeholder. | proposed (lead to confirm) |

## Files changed (WORK only; base is `ROOT/target/lanes/w1b-duet/base`)

- `crates/kads-core/src/config/agents.rs`: `DuetPrompts`, `Agent.duet_prompts`, parse test.
- `crates/kads-core/src/config/roles.rs`: `Role.prompt_by_adapter`, parse test.
- `crates/kads-core/src/config/validate.rs`: existence check for both new key families; duet files rendered in strict mode with every `duet` key set; role `prompt_by_adapter` files rendered like role prompts.
- `crates/kads-core/src/prompt.rs`: `PromptContext.duet` (`{}` by default; the documented-keys test lists it), `duet_sample`, `DUET_STRING_KEYS`, `append_adapter_parts`.
- `crates/kads-adapters/src/types.rs`, `lib.rs`: `DuetInput`, `SessionRequest.duet` (`None` in every existing literal).
- `crates/kads-adapters/src/sandbox.rs`: `wrap_read_only_worktree`; the `bwrap` builder takes a read-only flag; a duplicate chdir `--ro-bind` is no longer emitted when a read-only bind already covers the worktree (same mount).
- `crates/kads-job/src/duet.rs`: `DuetTemplates`, `DuetRunner.templates`, `prompt_text` (template or built-in), `duet_object`, `lead_readonly`, lead sandbox prefix, `Work.stopped`, retry text (template, with `lead_stopped` when the lead was killed).
- `crates/kads-job/src/agent_run.rs`, `agent_run/supervise.rs`: adapter parts appended to the composed prompt; lead read-only prefix; `Turn.duet` carries `DuetInput`.
- `crates/kads-job/src/brief.rs`: `FixBrief.adapter` and `FixBrief.model`; `fix_composition`; `fix_template_record`; `unit.data.model` set for the brief.
- `crates/kads-job/src/run.rs`: writes `fix_template_record`; passes the runner's name and model to the brief.
- `crates/kads-cli/src/runners.rs`: `build_agent_runner` (agent duet prompts); `build_runner_for` unchanged in behaviour.
- `crates/kads-cli/src/supervisor.rs`: generic start uses `build_agent_runner`.
- `crates/kads-job/src/diagnose.rs`, `review_job.rs`, `subagent.rs`: `duet: None`.
- Test literals only (new field): `crates/kads-adapters/tests/{adapters,no_push,runner,sandbox}.rs`, `crates/kads-job/tests/{duet,builtin_brief}.rs`.
- `instances/zene/agents.toml`: `duet_prompts` on all 14 `duet-*` agents; comment rewritten (the "another packet wires them" line is gone).
- `instances/zene/roles.toml`: fix role `prompt_by_adapter = { claude = [...] }`.
- `instances/zene/prompts/duet-lead-plan.md`, `duet-lead-review.md`, `duet-lead-retry.md`, `duet-lead-final.md`: `unit.data.*` to `duet.*`, read-only include, `duet.history` for the packet history.
- `instances/zene/agents/duet-worker.md`, `agents/duet-lead-readonly.md`: keys and comments updated.
- `instances/zene/prompts/qwen-claude-trailer.md`: now appended, so it says it replaces the Zene trailer above; the model name comes from `unit.data.model` or the agent.
- `instances/zene/prompts/fix-brief.md`, `qwen-fix-claude-run-note.md`: comments only.
- `CONFIG.md`: rows for `[[agent]].duet_prompts` and `[[role]].prompt_by_adapter`; `duet` in the context table; D-61 notes.

## Tests added (15)

- `kads-core` `config::agents::tests::duet_prompts_are_optional_and_name_their_turns`
- `kads-core` `config::roles::tests::prompt_by_adapter_names_the_files_for_each_adapter_kind`
- `kads-adapters` `sandbox::tests::a_read_only_worktree_binds_it_and_its_git_paths_read_only_and_leaves_the_rest_alone` (checks the generated bwrap argv; bwrap is not run)
- `kads-adapters` `sandbox::tests::a_read_only_worktree_is_refused_for_a_backend_that_binds_no_worktree`
- `kads-job` `duet::tests::built_in_turn_texts_are_byte_identical_to_the_recorded_text` (SHA-256 of each built-in template, recorded from the base copy)
- `kads-job` `duet::tests::fill_leaves_unknown_placeholders_and_inserted_text_alone`
- `kads-job` `tests/duet.rs`: `instance_templates_get_the_brief_packet_queue_and_limits`, `a_retry_template_replaces_the_answer_text_in_both_session_modes`, `lead_turns_run_under_the_lead_prefix_and_worker_turns_under_the_request_prefix`, `an_opencode_lead_is_read_only_by_its_prompt_and_keeps_the_request_prefix`, `the_shipped_instance_prompts_render_for_every_turn` (renders the real `instances/zene` files)
- `kads-job` `tests/builtin_brief.rs`: `a_claude_session_gets_its_adapter_prompts_after_the_role_prompt_and_others_do_not`, `the_run_record_lists_the_prompt_files_of_the_session_and_the_placeholder_without_one`, `a_prompt_by_adapter_file_that_is_missing_is_refused_at_load`
- `kads-job` `tests/run_fix.rs`: `a_role_prompt_is_recorded_by_its_files_and_its_adapter_prompt_is_appended` (through `run_fix`: `brief.md` and `fix-template.md` in the run folder)

`tests/run_fix.rs` `fixture_with` now writes non-TOML extras to the config directory (only TOML was passed before; no existing caller passes anything else).

No count or summary line in `spec/` changed. `spec/TEST-PORT.md` and `spec/TRACEABILITY.md` are unchanged. `spec/parity/` is unchanged (`diff -rq` against base is empty).

## Deviations and gaps the lead must decide

1. **The live duet does not read agents.** The duet runner is built only from a `runner.pairing`. In the Zene instance the 14 `duet-*` agents use `runner = { model = ... }` with a partner subagent (`pairing_agent` in `kads-core` `config/mod.rs`), so their `duet_prompts` are inert. The live duet lanes (`lanes.toml` `runner.pairing`, built by `build_runner(lane)`) receive no prompts and still use the built-in templates. To make the ported prompts run live, the keys need to sit on `[pairing.<name>]` (pairings.toml) or on the lane, and the runner builder needs to read them there. I did not do that because the brief names agents.toml. A one-table change, but it changes live behaviour, so it needs an owner decision.
2. "Four Zene duet agents": the instance has 14 `duet-*` agents, not four. I wired all 14 with the same table.
3. **Trailer is appended, not rewritten.** PY rewrote the literal `Co-Authored-By: Zene fix-loop agent` line of the brief in place (`qwenfix.py:1764`). KADS appends the Claude trailer after the brief, and the appended text says it replaces the Zene line above. The Zene line stays in the brief body, so the model sees both, with the override last.
4. **Read-only lead is not run.** The bwrap argv is checked in a unit test; bwrap is not executed. Whether the lead's `git` commands run inside the jail with the admin paths bound read-only is unverified.
5. **Built-in duet text does not get the readonly include.** The built-in templates are unchanged; only instance templates include `duet-lead-readonly.md`. So an OpenCode lead on the built-in path has no read-only text, as before this packet.
6. **`lead_stopped`** is set on any `Killed` outcome of the failed lead reply (PY `res.killed`), which includes context and cost caps.
7. **Worker cap.** `vars.worker_max_requests` is the duet's `[limits].worker_max_requests`, which is also the cap KADS applies; a profile's `max_requests` is not read here (unchanged).
8. **`kads prompt render` cannot render a duet turn.** The CLI has no duet context, so duet prompts are checked only by `kads config check` (strict render with every key set) and by the tests above. `builtin:fix` previews (`brief::preview_builtin`) pass an empty adapter, so `kads prompt render` does not show the Claude parts. Not changed.
9. **Agent duet path not exercised end to end.** `build_agent_runner` and the supervisor's generic start have no test; the duet prompt wiring is covered by `tests/duet.rs` through `DuetRunner` directly. The generic-path `DuetInput` (`agent_run.rs`) is covered only by compilation.
10. **Lead role text.** `agents/duet-lead.md` reaches a lead only through the composed prompt of a generic agent (`duet.brief`). On the lane path it does not reach the lead, as before this packet.
11. `agents/duet-context.md` is not wired: no agent lists it, and nothing reads it. Its `unit.data.*` keys are unchanged.

## Commands and results (WORK, lane rules)

- `cargo check --workspace --all-targets`: EXIT=0 (`target/w-check1.out`).
- `cargo test --workspace --no-fail-fast`: EXIT=101, one failure: `kads-mcp` `socket_round_trip_handshake_then_messages`, panic "path must be shorter than SUN_LEN" (the known lane-only failure; not touched). Totals across all test binaries: 1116 passed, 1 failed (1117 total; 1102 at lane start + 15 new). Log: `target/w-test-ws2.out`. `kads-cli --test parity` passes (`classic_parity_2026_11_16`, `frozen_parity_files_present`).
- `cargo clippy --workspace --all-targets -- -D warnings`: EXIT=0 (`target/w-clippy.out`).
- Shadow config check: `S=target/tmp/shadow-<epoch>`, `cp -r instances/zene $S`, `./target/debug/kads --home $S config check` prints `config ok (57d7d5280572)`, EXIT=0. It also prints seven warnings about lanes and tiers with no enabled lane and one about `train-sol` max_open; these are not from this packet, and I did not compare them with the base.
- Negative shadows (throwaway copies): a `duet.nope` reference in `duet-lead-plan.md` is reported for each of the 14 agents (`undefined variable duet.nope`); a missing `duet-lead-final.md` is reported as "prompt file not found" for each agent.
- `kads prompt render` for a duet unit: not possible (see deviation 8).
