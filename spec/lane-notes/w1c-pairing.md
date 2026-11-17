# Lane notes: w1c-pairing

## Decision D-65 (for spec/DECISIONS.md, lead to add)

| # | Decision | Why | Status |
|---|---|---|---|
| D-65 | Pairing duet prompts. (a) `[pairing.<name>].duet_prompts` (`kads-core` `config/pairings.rs`, the same `DuetPrompts` table as `[[agent]].duet_prompts`) names the minijinja turn files a duet of that pairing renders. `kads-cli` `runners::duet_templates` picks the table: the agent's own `duet_prompts` when it names one (the whole table, not key by key), else the pairing's; a duet with neither keeps the built-in text. Lane runners (`build_runner`, the lanes that take `runner.pairing`) and agent runners both reach it. (b) `validate::pairings` checks each file exists and renders in strict mode with every `duet` key set (as D-61 does for agents), and runs for the classic default set too. (c) The Zene instance sets the five files the duet-* agents name on all 14 pairings of `pairings.toml`. (d) Profiles do not take it: a profile is a model, and `haiku-high` is the worker of five pairings and the lead of one. (e) `agents/duet-context.md` stays unwired (see below). | The pairing-based duet lanes built their runner without the instance prompts, so the built-in templates were what ran; the lead decided the ported prompts must run there. A profile-level table would give a lead's plan turn to a worker role. | proposed (lead to confirm) |

## Changes (WORK only)

- `crates/kads-core/src/config/pairings.rs`: `Pairing.duet_prompts` (`#[serde(default)]`).
- `crates/kads-core/src/config/validate.rs`: `pairings()` runs `prompt_files` and a strict render (`duet_sample`) on each pairing's `duet_prompts`. Messages: `pairing '<p>' duet_prompts: prompt file ... not found` and `template error in pairing '<p>' duet_prompts.<key>: ...`.
- `crates/kads-cli/src/runners.rs`: new `pub fn duet_templates(cfg, pairing, agent_prompts)`; `build_runner_with` uses it in place of the agent-only table. Behaviour with no table is unchanged (`None`).
- `crates/kads-cli/src/schema.rs`: `duet_prompts` added to the pairing key table, and to the agent key table (D-61 left it out of the agent table).
- `instances/zene/pairings.toml`: a `duet_prompts = {...}` line after the `worker` key of all 14 `[pairing.*]` entries (same five files as the duet-* agents); header comment.
- `instances/zene/agents.toml`: header comment updated (the agents' `duet_prompts` are inert because their runner is a model; the pairing's table now carries the same files for lanes).
- `CONFIG.md`: `[pairing.<name>].duet_prompts` row, a validation bullet, and a sentence in the "Duet prompts" bullet.
- `LANE-NOTES.md`: this file (new).

## Tests added (6)

- `kads-core` `config::pairings::tests::pairing_duet_prompts_are_optional_and_name_their_turns`: parses the table, absent key is empty, unknown key `lead` is rejected.
- `kads-core` `config::validate::tests::pairing_duet_prompts_must_exist_and_render`: a good file loads; a missing file and a template with an unknown name are each reported with the pairing name.
- `kads-cli` `runners::tests::a_pairings_duet_prompts_apply_when_the_agent_names_none`: the instance's `opus-haiku` gives the plan, final and worker files, with or without an empty agent table.
- `kads-cli` `runners::tests::an_agents_duet_prompts_override_the_pairings_as_a_whole`: an agent's table replaces the pairing's; the pairing's `review` is not merged in.
- `kads-cli` `runners::tests::a_pairing_without_duet_prompts_keeps_the_built_in_text`: with no table on the pairing or the agent, `duet_templates` is `None`; an unknown pairing is `None`.
- `kads-cli` `runners::tests::a_pairing_with_duet_prompts_renders_the_plan_template_with_the_brief`: renders the instance `prompts/duet-lead-plan.md` with `duet.brief` set and checks the brief appears in the output.

The byte-identical built-in text is covered by the existing `kads-job` hash test (`duet::tests::built_in_turn_texts_are_byte_identical_to_the_recorded_text`), which is unchanged; the new `None` test shows a pairing without a table reaches that text.

## Test counts (TEST-PORT)

No TEST-PORT rows changed, so no count deltas. No TRACEABILITY rows changed.

## Commands and results

- `cargo test -p kads-core -p kads-cli --lib`: EXIT=0, 41 + 139 passed.
- `cargo test --workspace --no-fail-fast` (log `WORK/target/w-pairing-ws.out`): EXIT=101 (the one known failure). Totals: 1168 passed, 1 failed. The failure is `kads-mcp` `socket_round_trip_handshake_then_messages`, "path must be shorter than SUN_LEN" (lane-only, as LANE-RULES says). Count check: 1163 baseline + 6 new = 1169 = 1168 + 1.
- `cargo test -p kads-cli --test parity`: EXIT=0, 2 passed. `spec/` and `spec/parity/` are unchanged (`diff -rq base/spec work/spec` is empty).
- `cargo clippy --workspace --all-targets -- -D warnings` (log `WORK/target/w-pairing-clippy.out`): EXIT=0.
- Shadow config check: `S=WORK/target/tmp/shadow-1794882469` (copy of `instances/zene`), `WORK/target/debug/kads --home $S config check` printed `config ok (2aecf8380cd9)`, EXIT=0. The check also printed seven warnings (lane `train-sol` max_open, four tiers with no enabled lane, two roles not served). None is about duet prompts; I did not compare them against base.
- Negative check, on a second shadow `WORK/target/tmp/shadow-neg-*` with `prompts/duet-lead-review.md` renamed: EXIT=1, and each of the 14 pairings is reported with `prompt file ... not found`. The validation is live on the instance.

## Unwired: `agents/duet-context.md`

Not wired, for three reasons:
1. Its gate is `unit.data.lead_resumed is not defined`. KADS never sets that key; D-61 sets `lead_resumed` on the `duet` object only. So the block would print on resumed turns too.
2. It reads `channel.duet_history`. `channel` is built from role output targets (`kads-core/src/prompt.rs:131`), so KADS never sets `duet_history`; the packet history would always be "(none yet)".
3. An agent's prompt list is composed once per step and becomes `duet.brief` for every turn of the duet. A digest listed there cannot be switched by the lead's resume state, and it would repeat the brief.

The fresh-session brief itself is covered: `duet-lead-review.md` and `duet-lead-final.md` put `duet.brief` in when `duet.lead_resumed` is absent. Gap, not fixed here: the PY fresh-session digest also gave the plan summary and the packet history. `duet-lead-review.md` does not render `duet.history` (only the final report does), so a fresh lead session on a review turn does not see the packet history. Lead to decide whether to add `duet.history` to the review template.

## Deviations from the brief

- The brief allowed the table on a profile "if pairings have shared profiles". I put it on the pairing only (see D-65 (d)).
- The agent table overrides the pairing's table as a whole, not key by key. This is the simplest rule and matches "the agent path"; a per-key merge was not built.
- The `kads-core` check for pairings runs in `pairings()`, not `prompt_templates()`. `prompt_templates` is skipped for the classic default set, so a check there would not cover a pairing in a config without roles and pipeline files. The agent check from D-61 is still in `prompt_templates` and so still skips the classic set; I did not change that.
- Schema: `duet_prompts` added to the agent table too (D-61 omitted it). Not asked for; it is one table.

## Known cosmetic limit

A bad file shared by several pairings is reported on the first identical line (`pairings.toml:94` for all 14 in the negative check). The message names the pairing, so it is traceable.

## Not verified

- The duet run itself was not exercised end to end with a lane. The render test uses the instance plan template with `duet.brief` set, and the validation runs the same render. No model call was made.
- Whether the fresh-session brief fallback is enough for the review and final turns is a judgment from reading the templates, not a run.
