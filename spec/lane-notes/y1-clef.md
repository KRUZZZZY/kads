# Lane y1-clef: Clef as a KADS adapter (packet notes)

Lane: `y1-clef`. WORK: `ROOT/target/lanes/y1-clef/work`. Decision: D-80 (below, for `spec/DECISIONS.md`; not written there).

## Decision D-80

| ID | Decision | Why | Status |
|---|---|---|---|
| D-80 | Clef is adapter `clef`, not a command. `kads-adapters/src/clef.rs` makes one HTTP/1.1 request per session (std::net, no new crate) to the provider's `url` (default `http://127.0.0.1:11434/v1/systemone`), body `{"model", "state", "questions"}` as PY `patrol/clef_client.py:36` builds it. The session prompt must be the JSON object `{"state", "questions"}`; anything else is `DriverError` before any network call. The session text is the response's `answers` object, accepted only when its keys are exactly the question keys and each answer has its type's value (`noul` in [0,1], `score` in [0, criteria-1], `choice` probabilities keyed by the criteria in [0,1]). Before the POST, `GET /api/tags` must list the model (unless `check_model = false`). Retries: `retries` total POSTs (default 4), sleep `retry_backoff_s * n` (default 3), timeout `timeout_s` (default 300). Every failure after the retries, and a missing model or a down server, is `Outcome::Transient` (infrastructure: never an attempt, never a verdict). Non-loopback hosts need `allow_remote = true`; https is refused. The trait gains `Adapter::run_in_process` (default None), which `kads_adapters::run` calls after the account check; no other adapter changes. The `clef` agent runs in profile `in-process` (backend none, worktree none), so no worktree is made. The triage role is NOT wired: its output is a triage decision, which Clef answers cannot produce by config (see "Triage" below). | The instance's `clef-run` command was never built; the legacy pipeline reaches Clef over HTTP (PY `patrol/clef_client.py:34-53`, `patrol/classify.py:74-92`, `qwen/task_pipeline.py:210`). A command adapter cannot carry the typed answers or the key check. | proposed (lead to confirm) |

## Files changed (against `base/`)

- `crates/kads-adapters/src/clef.rs` (new): the adapter, the request/answer checks, the HTTP helper (chunked bodies decoded, response capped at 16 MB).
- `crates/kads-adapters/src/adapter.rs`: `run_in_process` default hook; `run()` calls it after `effective_account`.
- `crates/kads-adapters/src/lib.rs`: `pub mod clef`, re-exports, `adapter_for("clef")` (defaults).
- `crates/kads-adapters/tests/clef.rs` (new): 15 tests, loopback fake server.
- `crates/kads-core/src/config/providers.rs`: provider keys `url`, `retries`, `retry_backoff_s`, `timeout_s`, `check_model`, `allow_remote` (all `Option`, skipped when absent on save), PY default consts, `parse_clef_url`, `is_loopback_host`, `Provider::has_clef_keys`; 3 unit tests.
- `crates/kads-core/src/config/validate.rs`: `clef` in `ADAPTERS`; clef-key validation; clef-only keys refused on other adapters; 1 test (`clef_provider_keys_are_validated`).
- `crates/kads-cli/src/runners.rs`: `"clef"` arm in `model_parts` (`ClefAdapter::for_provider`).
- `crates/kads-cli/src/schema.rs`: the six keys in the provider schema.
- `crates/kads-cli/src/doctor.rs`: test change (see below).
- `instances/zene/providers.toml`: `ollama-local` is `adapter = "clef"` with the PY defaults; `unverified` and the `clef-run` command removed; clef-flash comment.
- `instances/zene/sandboxes.toml`: new profile `in-process` (backend none, worktree none, net loopback).
- `instances/zene/agents.toml`: clef `sandbox = "in-process"` (was `read-only-scan`, which makes a detached worktree per run); UNVERIFIED comments removed.
- `instances/zene/lanes.toml`: UNVERIFIED comment replaced by one line citing PY `clef_client.py`.
- `CONFIG.md`: provider rows, adapter enum, validation rules, new "Adapter clef" section.
- `spec/REAL-TRIAL.md`: the "Clef contract (unverified)" section is replaced by "Clef contract" (PY contract with file:line, the KADS adapter, outcomes, the owner's manual curl check, what is not verified); the ollama table row and the 3.6 heading now point there.

Not changed: `spec/DECISIONS.md`, `spec/parity/` (unchanged, verified against base), `spec/TEST-PORT.md`, `spec/TRACEABILITY.md` (no rows needed: the Clef behaviour is new, not a port of a GAP row), `kads-adapters/tests/adapters.rs` (its `clef-run` strings are a generic command-adapter example, not the provider).

## Tests

- New, `crates/kads-adapters/tests/clef.rs` (15): `success_returns_the_answers_and_posts_the_request_body`, `key_mismatch_is_retried_then_infrastructure`, `http_500_is_retried_and_the_second_attempt_succeeds`, `out_of_range_noul_is_never_returned_as_an_answer`, `bad_prompts_are_refused_before_any_network_call` (9 prompts, check_model on), `write_sessions_and_sandbox_prefixes_are_refused_before_any_network_call`, `a_missing_model_is_infrastructure_and_no_post_is_made`, `a_server_that_is_down_is_infrastructure`, `a_listed_model_with_a_tag_passes_the_check_and_then_posts`, `check_model_false_skips_the_tags_call`, `a_cancelled_session_makes_no_call`, `a_non_loopback_host_is_refused_unless_allow_remote` (settings only, no connection), `provider_defaults_are_the_py_defaults`, `check_answers_checks_each_type_and_the_keys`, `parse_request_accepts_surrounding_whitespace_and_rejects_extra_keys`.
- New, `crates/kads-core/src/config/providers.rs` `clef_url_tests` (3): `parses_the_py_default_endpoint`, `defaults_port_and_path_and_refuses_https`, `loopback_check_is_by_name_or_literal`.
- New, `crates/kads-core/src/config/validate.rs` (1): `clef_provider_keys_are_validated`.
- CHANGED (not weakened): `crates/kads-cli/src/doctor.rs` `unverified_provider_is_an_info_finding`. It loaded the instance, whose provider no longer has a note, so it would fail. It now sets the note on `ollama-local` in the test and asserts the same message prefix. `without_the_unverified_key_there_is_no_unverified_finding` is unchanged.
- Parity: `cargo test -p kads-cli --test parity` exit 0 (2 passed); `spec/parity/` unchanged against base.

## Commands and results (from WORK, exit codes unpiped to logs)

- `cargo build -p kads-cli`: EXIT=0 (`target/w-build2.out`).
- Shadow config check: `S=target/tmp/shadow-<ts>`, copy of `instances/zene`, `./target/debug/kads --home $S config check`: EXIT=0, prints `config ok (89217a97ff7f)`. New warning: `sandbox in-process has backend none, so it isolates nothing` (by design; the other warnings are unchanged in kind).
- `cargo test -p kads-adapters --test clef`: EXIT=0, 15 passed.
- `cargo test -p kads-core`: EXIT=0 (152 unit plus integration suites, all ok).
- `cargo test -p kads-cli --test parity`: EXIT=0.
- `cargo test --workspace --no-fail-fast` (needed: without it cargo stops at the first failing binary): EXIT=101, 119 binaries, summed `test result:` passed=1366 failed=1. The one failure is the KNOWN LANE-ONLY `kads-mcp` `socket_round_trip_handshake_then_messages` ("path must be shorter than SUN_LEN"), reported not fixed. Baseline at lane start was 1348; 1348 + 19 new = 1367 = 1366 + 1.
- `cargo clippy --workspace --all-targets -- -D warnings`: EXIT=0.

## Triage (step 5): not wired, engine work needed

Config-only wiring is not possible, so the `triage` role is left as it was (`fallback = "route:bug"`, agents `clef`, lane `clef` enabled, no units reach it because patrol-scan is disabled).

- The role is `kind = "decide"` with output `schemas/triage-decision.json`: `items[]` (one per pending child: `id`, `difficulty` 0..1, `tier`, `priority`, `duplicate_of`, `rationale`) and `merge[]` (pairs). `kads-job/src/decide.rs` `plan()`/`check_decision()` check this against the owner's children.
- Clef answers are `{question: answer}` objects. A role prompt that renders the PY questions would produce an `answers` object that fails the triage schema, so every finding would fall back to `route:bug`. That is a silent misrouting, so it is not built.
- What is missing for a real triage path (all Python-only today, `patrol/triage_new.py`):
  1. Mapping Clef answers to items: realness via `classify.disposition` (`classify.py:56-69`) gives the class; the difficulty questions (`difficulty_v2.QUESTIONS`, `triage_new.py:820`) and the pairwise ranking (`qwen/task_pipeline.py:230-233`) give `difficulty`/order; nothing in KADS maps these to `tier` or `priority`.
  2. Duplicates: the same-defect check (`triage_new.py:734`) needs embeddings from ollama `nomic-embed-text` (not Clef; KADS has no embedding call) and Clef on a cosine band (LO..HI), with average linkage, which KADS does not implement.
  3. Many calls per decision: a decide role is one session, one POST. Realness, difficulty and same-defect run per cluster and per pair, so the engine needs an in-process multi-request loop (possible now that `run_in_process` exists) with a per-question cache (PY `clef_client.Cache`, `clef_client.py:56`, append-only JSONL). KADS has no such cache.
  4. Gating: `autoscale.gaming()` and the GPU lease (`triage_new.GpuLease`, `triage_new.py:277`; used at `task_pipeline.py:244-245`) are Python-only.
  5. Pinned revision: triage asks about the code at the revision the pass read (`triage_new.py` docstring step 3). No KADS equivalent is wired to the Clef call.
  6. The `clef` agent lists `tools` (`kads_task_get`, `kads_findings_list`, `kads_decision_submit`) that the adapter cannot use (no MCP). They are inert; the decision would have to come back as the answers text.
- The instance stage `triage` (`stages.toml`, kind `triage`, disabled) still runs `triage_new.py` through a command. That is the Python path and stays so.

## Interpretations and deviations (please confirm)

1. `retries` = total POST attempts (4), as PY `clef_client.post(retries=4)` does. The brief said "retry up to retries (default 4)"; read as total.
2. Two PY posters disagree. `clef_client.post` (4 attempts, 3 s, retries HTTP errors) is used here. `classify.post` (`classify.py:74-92`: 3 attempts, 2 s, raises at once on HTTP errors with no retry) is what `triage_new.py:393-395` calls, so the triage path in PY uses the other rule. The key check follows `classify.post`. The owner must pick one retry rule; the adapter has the values as settings.
3. Out-of-range `noul`: the brief lists "bad values" under retry, and the test list says "refused". Implemented as: never returned as an answer; it is retried like any bad response and ends as infrastructure. The test name says so.
4. Bad prompt or a write session: outcome `DriverError` ("a bad request from our side"), not `Refused` (`Refused` means the provider refused). Unit status is then `driver-error` in `agent_run`. Flag if the owner wants a softer status.
5. Infrastructure = `Outcome::Transient`. It is not an attempt and it gets the provider's `rest_s` (default 900 s) in the existing settlement.
6. `score` answer: any number in [0, criteria-1] is accepted (not only an integer). `classify.py` compares the score with 1.5, 2 and 3, so fractions are plausible. Not observed on the real server.
7. `choice` criteria may be an object (PY ranking uses `{"A": ..., "B": ...}`) or an array of labels.
8. The session prompt must have exactly the keys `state` and `questions`; extra top-level keys are refused.
9. Sandbox: `in-process` is backend `none`. A profile with a sandbox prefix is refused for clef, so a future bwrap profile cannot be silently ignored.
10. `enforces_caps()` is false for clef: no tokens or requests are reported, so `context_cap`, `max_requests` and `cost_cap_usd` cannot be enforced. The instance's clef model sets none.
11. `session.log` gets one line per attempt, never the prompt or the state (the findings are in the state).
12. MSRV 1.80: `Option::is_none_or` (1.82) is not used. `Option::is_ok_and` (1.70) is used.
13. `CONFIG.md` and the validator say clef keys are refused on other adapters; the instance has none on other providers.

## Not verified

- The real Clef server was NOT called (per the brief). The manual check is in `spec/REAL-TRIAL.md`, "Clef contract".
- The real score answer shape, keep-alive and timeouts under load, and the GPU-busy behaviour (PY's `gaming()` gate is not ported).
- `kads triage` / a decide session with clef end to end: not run (patrol is disabled, and the role cannot be fed; see above).
- `lanes.toml` clef still `enabled = true`; unchanged by this packet. The owner's call.
- Other `clef-run` mentions left in WORK on purpose: the generic command-adapter tests in `crates/kads-adapters/tests/adapters.rs` (argv placeholders, not the provider) and the doc example in `crates/kads-adapters/src/script.rs:33-34`.
