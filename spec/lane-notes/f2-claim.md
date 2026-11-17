# Lane f2-claim notes

Lane: f2-claim. Packet: the dispatch claim covers the `-port` alias (PY `qwen/test_workflow.py::test_canonical_claim_prevents_two_aliases_running`).

## Decision entry (for spec/DECISIONS.md, lead to merge)

| ID | Decision | Why | Status |
|---|---|---|---|
| D-71 | The dispatch claim is kept under the canonical identity of a unit, as PY `qwen/issue_ledger.py` `issue_id` computes it. (a) `kads-dispatch/src/engine.rs` `canonical_unit` strips every trailing `-port` / `-port<digits>` alias, doubled ones too (`X-port-port` -> `X`), then maps any char outside `[A-Za-z0-9_.-]` to `-`. (b) `alias_holder` names another unit with the same canonical identity that holds the claim: a start planned earlier this tick, a running session (`World.running`), or a unit whose status is running (Fixing, Reviewing, Negctl). A candidate with such a holder is claimed, so `pick_first_unclaimed` skips it and the lane's `claim_conflict` gate reports it: "all N candidates already claimed through its alias U1 (lane A), running" (evidence key `alias_holders`, present only when set). (c) `kads why --unit U1-port` adds an `alias claim` row naming the holder and its lane (`explain.rs`). No config key: the rule is fixed. Configs with no aliases produce the same plans, gates and funnel counts. `kads_core::records::issue_id`, which the ledger uses, is unchanged; it still strips one `-portN` only. | Python refused a second alias while the issue lock was held (`L.runnable` checks `busy(item)`), so KADS could start U1-port on lane B beside U1 on lane A (probe: starts [(B, U1-port)]). The KADS claim was per unit id only. | proposed (lead to confirm) |

## Files changed

- `crates/kads-dispatch/src/engine.rs`: `Outcome::Claimed` gains `aliases`; `gate_claim_conflict` text and evidence; `pick_first_unclaimed` and `pick_fix`/`select_review` take `World`; new `claimed_now`, `canonical_unit`, `strip_port_alias`, `AliasHolder`, `alias_holder`; funnel `claimed` count uses `claimed_now`.
- `crates/kads-dispatch/src/explain.rs`: `alias claim` row in `render_unit_opts`; imports `alias_holder`, `canonical_unit`.
- `crates/kads-dispatch/tests/engine.rs`: `test_canonical_claim_prevents_two_aliases_running`, `canonical_unit_strips_every_port_alias_like_py`; import of `canonical_unit`.
- `crates/kads-dispatch/tests/explain.rs`: `why_names_the_running_alias_that_holds_the_claim`.
- `spec/TEST-PORT.md`: one table row (line 957) and one bullet (line 1115) GAP -> COVERED. No count or summary line changed.
- `LANE-NOTES.md` (new, this file).

## Count deltas (not applied to the summary lines, per LANE-RULES)

- `spec/TEST-PORT.md` section `## qwen/test_workflow.py` (summary line 159: `46: COV 12, PORT 7, NA 2, DROP 1, GAP 24`): COV +1 (13), GAP -1 (23).
- Chunk index at line 1114 (`PORT and GAP index`): one `[GAP]` bullet became `[COVERED]`.

## PY-to-Rust mapping

- PY `L.claim` (flock on issue_id) held during a run, and `L.runnable` refuses while `busy(item)` -> Rust `alias_holder` over planned starts, running sessions and running-status units.
- PY test first half (claim held: alias not runnable) -> `test_canonical_claim_prevents_two_aliases_running` first block (U1 running on A, B refuses U1-port).
- PY test second half (claim released: runnable again) -> second block (U1 stopped, U1-port starts). The PY test checks the original item; the Rust test checks the alias. The behaviour asserted is the same: release lets the unit run.

## Known differences and open points

- Two canonical functions now exist: `kads_core::records::issue_id` (one suffix, ledger) and `engine::canonical_unit` (PY rule, claim). They agree on single-suffix ids. They differ on doubled suffixes (`new-p12-34-port-port`): PY and `canonical_unit` give `new-p12-34`, the ledger gives `new-p12-34-port`. Unifying them would change ledger identity, so this is left for the lead to decide. Also noted in TEST-PORT row 952 (already there).
- Digits: PY `\d` matches Unicode digits; `strip_port_alias` takes ASCII digits only. Unit ids are ASCII in practice (`[A-Za-z0-9_.-]` after sanitising, which the rule also applies after stripping).
- Stale running status: a unit left in Fixing/Reviewing/Negctl with no running session would block its alias until the supervisor reconciles it (`kads-cli/src/reliability.rs` already does this for Fixing units). PY's flock was released by the OS when a process died; the Rust check depends on the status being reconciled. Not changed here.
- Review candidates (`select_review`) use the same check, so an InQa alias is also refused while its sibling runs. This follows PY's lock (the review ran under the lock too) but is a wider effect than the packet named; flagged for review.
- Cost: `alias_holder` scans `w.units` for running statuses per candidate (status is checked before the canonical compare). Not measured on a large store.

## Verification so far

- Baseline before edits: `cargo test -p kads-dispatch --no-run` exit 0 (log `target/w-baseline-build.out`).
- After edits: `cargo test -p kads-dispatch` exit 0, all suites ok, new tests listed in `target/w-dispatch-1.out`.
- Mutation check: with `alias_holder` forced to `None` (env-gated, restored afterwards, `cmp` confirmed), `test_canonical_claim_prevents_two_aliases_running` fails at tests/engine.rs:364 (`plan.starts.is_empty()`), log `target/w-mutant.out`.

## Finish checks (from WORK)

- `cargo test --workspace` (plain, stops at first failing binary): exit 101, log `target/w-workspace-test.out`; not a full count.
- `cargo test --workspace --no-fail-fast`: exit 101, log `target/w-workspace-test2.out`. 116 test binaries, 1347 passed, 1 failed. Total 1348 = the lane-start count (1345 per the brief) + 3 new tests. The one failure is the known lane-only `kads-mcp` `socket_round_trip_handshake_then_messages` (SUN_LEN, mcp.rs:753), reported, not fixed. Note: LANE-RULES.md says 1012 at lane start; the brief says 1345. The lane did not run a full baseline, so the pass count before the edits is not measured here.
- `cargo test -p kads-cli --test parity`: both tests ok (`classic_parity_2026_11_16`, `frozen_parity_files_present`) in the no-fail-fast run. `diff -rq base/spec/parity work/spec/parity`: identical.
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0, log `target/w-clippy.out`.
- Shadow config check: `cargo build -p kads-cli` exit 0; copied `instances/zene` to `target/tmp/shadow-1794884834` and ran `target/debug/kads --home <shadow> config check`: exit 0, prints `config ok (cb1d2d9854c9)` (log `target/w-config-check.out`; warnings about train-sol max_open, bug tiers and no enabled lane are pre-existing config warnings, not checked against base).
- Changed files versus `base/` (diff -rq, excluding target): the four `.rs` files above, `spec/TEST-PORT.md`, and this file. Cargo.lock unchanged. No DECISIONS.md, TRACEABILITY.md or CONFIG.md edits (no config key added).

## Not verified

- No real `kads why` run against a store with a live running alias (the shadow instance has no running alias). The why path is verified by the test `why_names_the_running_alias_that_holds_the_claim` only.
- No timing measurement of `alias_holder` on a large store.
- The stale-Fixing behaviour (a unit left in Fixing blocks its alias until reconciled) is reasoned from `reliability.rs`, not tested.
