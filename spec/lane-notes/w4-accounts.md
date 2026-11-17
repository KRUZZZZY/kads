# Lane w4-accounts: session accounts, json-file quota probe, codex weekly probe

Lane brief: resolve the account a session runs under when the lane has none of its own; a
`json-file` quota probe; the codex weekly probe on the Zene instance; a doctor finding for lanes
whose sessions run under no account. Decision D-56 is below, for the lead to copy into spec/DECISIONS.md.

## Decision entry (for spec/DECISIONS.md)

| ID | Decision | Why | Status |
|---|---|---|---|
| D-56 | Session accounts. A session's account is resolved the same way for every lane: (1) the lane's own `account`; else (2) the `account` of the agent the lane's role picks for the unit (agents.toml; a lane's own runner is the implicit agent `lane:<name>`; a pairing agent uses its lead's model); else (3) the `default_account` of the provider that serves that agent's model (a pairing's lead model). `ConfigSet::resolve_session_account` / `session_account` (kads-core `config/mod.rs`) implement it. Where it applies: the dispatch gates `account_available`, `account_brake`, `quota_window` and `pace` judge it; the Start and its run record carry it (`Start.account`, set from the engine's pick); the job's failover pin reads it; the supervisor's generic start falls back to it. A lane with its own account is judged exactly as before. A lane without one is judged on the account of the unit it would start: the engine picks the agent with `select_agent`, now in `kads_dispatch::select` (moved from `kads-job`, same code). With no unit picked, every account the lane's agents may run under is judged. A refusal on a lane without its own account names the account and its source, e.g. `(account codex from agent sol-train)`. The `json-file` quota probe (`[[probe]]` kind `json-file`: `path`, `account`, `window`, and `used_pointer` or `remaining_pointer` (used = 100 - remaining), optional `resets_at_pointer` as epoch seconds or an RFC 3339 string with a zone). A missing file, pointer or bad value is a probe error and makes no sample; `observed_at` is the file's mtime. Doctor rule `lane-account` (info): an enabled lane whose sessions resolve to no account at all. | Lanes without `account` (for example train-sol, clef) and generic-role sessions were never admitted by quota, never paced, and their Start had no account, although their agents named one. The Luna pace needed a weekly figure for codex, and no probe read one. | builder |

## Changes by file (under WORK)

- `crates/kads-core/src/config/quotas.rs`: `Probe` gains `window`, `used_pointer`, `remaining_pointer`, `resets_at_pointer` (kind `json-file` only).
- `crates/kads-core/src/config/validate.rs`: `json-file` in PROBE_KINDS; `json_file_probe` checks path, account, window, one pointer, pointers start with `/`; the json-file keys are refused on other kinds.
- `crates/kads-core/src/config/mod.rs`: `AccountSource`, `SessionAccount`, `ConfigSet::resolve_session_account`, `session_account`, `lane_agents`, private `runner_model`.
- `crates/kads-quota/src/probe.rs`: `JsonFileProbe`, pointer and reset parsing, `~/` expansion, wired in `build_probes`. `lib.rs` exports `JsonFileProbe`.
- `crates/kads-dispatch/src/select.rs` (new): `select_agent`, moved from `crates/kads-job/src/agent_run.rs`. `lib.rs` registers the module.
- `crates/kads-dispatch/src/engine.rs`: `account_verdicts`, `lane_primary`, `picked_agent`, `lane_choice`, `account_source_note`, `side_accounts(cfg, lane, primary)`; account refusal reasons (`account_available`, `account_brake`, `quota_window`, `pace`) get the source note only on lanes without their own account.
- `crates/kads-job/src/agent_run.rs`: `select_agent` re-exported from kads-dispatch; unused imports removed.
- `crates/kads-job/src/run.rs`: `pin_failover_account` reads `session_account(lane, None)` instead of `lane.account`.
- `crates/kads-cli/src/supervisor.rs`: `generic_pick` falls back to `session_account(lane, agent)`, then the agent's own account when no lane.
- `crates/kads-cli/src/doctor.rs`: rule `lane-account` (`lane_account_rule`), added to `collect`.
- `instances/zene/quotas.toml`: probe `codex-weekly` (see below). No `[[window]]` added for codex.
- `CONFIG.md`: lanes `account` row; `[[probe]]` rows for `window`, `used_pointer`, `remaining_pointer`, `resets_at_pointer`; probe validation list; a `json-file` paragraph; a **Session accounts (D-56)** section.
- New tests: see the test list below.

## Instance: codex weekly probe

`instances/zene/quotas.toml`: probe `codex-weekly`, kind `json-file`, path `~/.local/share/codex-banked-reset/state.json`, account `codex`, window `seven_day`, `remaining_pointer = "/last_usage/weekly_remaining_percent"`, `resets_at_pointer = "/last_usage/weekly_resets_at"`, every 10m. The field names and units come from `~/.local/share/zene-bunny-fix/qwen/usage_monitor.py`: line 198-199 (`last_usage`, `weekly_remaining_percent`, used = 100 - remaining) and line 210 (`weekly_resets_at` passed to `luna_pace.step`, which computes `hours_left = (reset_ts - now) / 3600`, so it is epoch seconds). The comment in the probe cites those lines. state.json was not opened.

Choices I made that the lead should check:

1. **`seven_day`, not `weekly`.** The brief said "window weekly". `WindowKind::Weekly` is a different kind; `step_paces` reads `WindowKind::SevenDay` only, so `weekly` would never drive the pace. The probe uses `seven_day`.
2. **No `[[window]]` for codex.** A window would make admission read the codex weekly sample: at 100% it would block codex lanes (`luna-qa`, `train-sol`), and a stale sample would block them too if `on_stale` stayed `assume_limited`. That is an owner decision, so I did not add one. Samples are stored and `step_paces` stores the pace without a window. If the owner wants codex weekly to gate admission, the window is `account = "codex"`, `window = "seven_day"`, `probe = "codex-weekly"`, `on_stale = "assume_ok"`.
3. **`observed_at` is the file mtime**, not `now`. The Python watcher rewrites state.json each minute; if it stops, the sample goes stale and the pace is dropped after `[[pace]].stale` (1 h). With `now`, a dead watcher would look fresh forever.
4. **Missing fields are errors.** The Python reads `weekly_remaining_percent` with a default of 100, which would mean "0 used" when the field is absent. The probe refuses instead.

## Effect on the live instance (what changes at runtime)

- `train-sol` (lane, no account; role train-supervise, agent `sol-train`, account `codex`) is now admitted against codex and its Start carries `codex`. codex has no windows, so admission still says ok unless a codex limit block exists. Before this change its run already used codex (`generic_pick` fell back to the agent's account), so the session itself did not change.
- `clef` (lane, no account; agent `clef`, account `ollama-local`): same story. No windows, so admission ok; the Start now names `ollama-local`.
- `luna-qa` (account codex): unchanged. Its review is unpaced by LUNA-QA-UNPACED.
- Pace on codex: once `codex-weekly` samples land, `step_paces` stores a codex pace. Its only effect in the gates is on codex fix starts (`fix_only_when_others_out` etc.). The instance has no live codex fix lane (`patrol` is disabled and its agent `luna-patrol` is codex, so it is not reached either), so no live start changes.
- If the state file is missing, the `quota-probe` job logs `quota probe 'codex-weekly' failed: cannot read ...` each tick (10 min). No sample, no pace, no block.
- `duet-sol-luna` is declared in agents.toml but no lane or role uses it, so it is unaffected. The brief's examples "duet-sol-luna, sol-train, luna-patrol" are, on this instance: `sol-train` (train-sol lane, reached), `luna-patrol` (patrol lane, disabled, not reached), `duet-sol-luna` (unused).

## Behaviour when every lane has an account

Unchanged by construction: `resolve_session_account` returns the lane's account first; `account_verdicts` and `side_accounts` take the same inputs; `account_source_note` returns an empty string for a lane with an account, so reasons are byte-identical. `cargo test -p kads-cli --test parity` passes (`classic_parity_2026_11_16`). `WORK/spec/parity/` was not touched.

## Not changed (deliberately, to keep scope)

- `lane_view` for policy expressions (`kads-dispatch/src/expr_ctx.rs:87,230`, `kads-cli/src/policy.rs:136`) still reads `lane.account`. A policy with `blocks = { accounts = [...] }` therefore does not see a lane whose account comes from its agent. The instance's only such policy (`work-after-personal`) is disabled. Follow-up if it is ever enabled.
- Subagent accounts (`kads-job/src/subagent.rs:123`) still use the subagent model's provider default, not the parent agent's account. Unchanged.
- The `kads why` / `kads plan` JSON `GateResult.account` stays `None` on refusals (as before). The account is named in the refusal reason instead.
- TEST-PORT.md and TRACEABILITY.md: no rows changed.

## Tests added

- `crates/kads-core/tests/session_account.rs` (6): lane wins over agent and provider; lane without account takes the agent's; agent without account takes its provider's default; pairing agent resolves through the lead model; implicit `lane:<name>` and no-account cases; `lane_agents` fallback.
- `crates/kads-core/tests/quota_json_probe.rs` (4): a complete json-file probe is accepted; account, window and one-pointer rules; pointers start with `/`; json-file keys refused on other kinds.
- `crates/kads-quota/tests/json_probe.rs` (11): remaining 70 gives used 30 with the ISO reset; epoch reset; fractional epoch; used_pointer; missing file is an error; missing pointer is an error; bad percent is an error; bad reset is an error (including zone-less ISO); non-JSON is an error; the configured probe through `build_probes` feeds `step_paces`, which stores a codex pace; a probe error stores no sample and no pace.
- `crates/kads-dispatch/tests/accounts.rs` (6): lane without account starts under its agent's account, and a limit on it blocks with the source note; lane with its own account keeps it (lane wins); provider-default fallback with its source note; pace gate applies to a codex agent on a lane without an account (and `kads why` text names it); no pace table leaves the start unchanged; a codex sample without a window does not block.
- `crates/kads-cli/src/doctor.rs` (2): `lane_account_names_a_lane_no_account_reaches` (info, exact message); `lane_account_is_silent_when_every_lane_resolves_one` (instance).

## Verification

Commands run from WORK (exit codes unpiped to the logs):

- `cargo test --workspace --no-fail-fast` → `target/w-test2.out`, EXIT=101. Totals: 1040 passed, 1 failed (1012 at lane start + 29 new tests = 1041 total). The failure is `kads-mcp` test `socket_round_trip_handshake_then_messages` (see below).
- `cargo clippy --workspace --all-targets -- -D warnings` → `target/w-clippy.out`, EXIT=0, no warnings.
- `cargo test -p kads-cli --test parity` → passes (inside the workspace run).
- Shadow config check: `rm -rf target/tmp/shadow && cp -r instances/zene target/tmp/shadow && ./target/debug/kads --home target/tmp/shadow config check` → `config ok (c4182bedb8aa)`, with the same 7 warnings as a shadow copy of the base instance (`target/w-config-check-base.out`), so none is new. Log: `target/w-config-check.out`.

### Failing test: kads-mcp `socket_round_trip_handshake_then_messages`

It panics at `crates/kads-mcp/tests/mcp.rs:753` with `path must be shorter than SUN_LEN`. The test binds a Unix socket at `CARGO_TARGET_TMPDIR/mcp-rt.sock`, which is compile-time: `…/w4-accounts/work/target/tmp/mcp-rt.sock` is 112 bytes, over the 107-byte limit. The baseline most likely passed because the kads-mcp test binary was a pre-seeded artifact built at the shorter ROOT path (`…/zene-queue/target/tmp`, 84 bytes; the baseline build printed no `Compiling` lines, and another pre-seeded `mcp-*` binary embeds that path). This is inferred from the binary strings, not observed directly. My changes to kads-job and kads-dispatch forced kads-mcp to rebuild here, and the rebuilt binary embeds the WORK path. I did not touch kads-mcp. I could not confirm a pass from this WORK path without building outside WORK (not allowed), so this is unverified-green and the lead should run that one test from a shorter target path before merging.

## Not verified

- The `~/` expansion in `JsonFileProbe` (`expand_home`, kads-quota) has no test. The probe reads the path it is given, and the `build_probes` test uses an absolute path.
- No test on the real state.json (not opened, by instruction). The field names were checked against usage_monitor.py only.
- `kads plan` / `kads why --unit` were not run on a shadow with units, because submitting units to the shadow was not set up. The refusal text is covered by the dispatch tests and `render_why` in `accounts.rs`.
- The `kads-job` `select_agent` tests (`crates/kads-job/tests/agent_run.rs`) pass through the re-export; they were in the workspace run.
- The `lane-account` doctor finding on a config with no accounts at all is not tested beyond the instance cases.
