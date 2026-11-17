# Lane z8b3-repairjail: lane notes

Decision entry for the lead to merge into `spec/DECISIONS.md` (not edited in this lane).

## Decision D-64

| # | Decision | Why | Status |
|---|---|---|---|
| D-64 | Train repairs run jailed, Sol can queue them over MCP, and the Python ledgers seed KADS. (a) `[repair] sandbox` names a `sandboxes.toml` profile (instance: `worktree-rw`). When set, every repair check (the prep commands, the target build and the ctest, and the always-run gates) runs as `env -i <bwrap prefix> sh -c 'cd <dir> && <argv>'`: `repair::jailed_runner` builds the prefix with `kads_adapters::sandbox::wrap`, the repair worktree is the profile's writable worktree (its git admin paths and config bound as the session wrapper does), the network follows the profile, and the environment is the profile's `env.allow` names taken from the host, `[repair.env]`, `TMPDIR` (the jail's temp dir) and the no-push variables. When unset, `repair::check_runner` returns the unchanged `ShellRunner`. (b) `[repair] enabled = true` requires a sandbox (`validate.rs` refuses it otherwise); the instance sets both. The profile must be bwrap and write `{worktree}`. (c) A train action `repair-queue` (`[actions] train`) takes the `kads train repair-queue` spec as args (`base`, `train`, `source_head`, `worktree`, `repair`). It is refused unless listed, refused while `[repair] enabled` is false, and refused unless `worktree` is a checkout under `[repair] trees_dir`. It runs the same `repair::queue` with the same runner as the CLI, and the hook audits every call. (d) `kads import-legacy` seeds the version ledger from `TRAIN-VERSIONS.json` (a seed row from the file's `baseline`/`baseline_sha` at feature 0 revision 0, then one row per history entry; the row words are checked against their numbers; only while the store holds no history) and the repair queue from `merge/SOL-REPAIRS.json` (a row is inserted only when its id is new; `supersedes` is the reverse of `superseded_by`). Both run outside the main fingerprint, so a re-run writes nothing and the main import is unchanged. (e) `[train.versions]` is uncommented in the instance without a seed. | D-58 left the checks unjailed, so `enabled` stayed false. Python ran them in `tools/haiku/jail.py`. The owner (2026-11-05) wants Sol to edit, build and submit repairs; the action is the only route that does that without a shell. The seed was the one hand step left for the version ledger. | proposed (lead to confirm) |

## Test count delta

Lane start 1163 passing (lead). Added 26 tests, all passing:

- `kads-train/tests/repair_jail.rs` (new, 6): the worktree bound writable, the chdir, the network per profile, the command line (env -i, TMPDIR, repair env, no-push, cd and argv quoting), the environment allowlist, and unset/unknown profile handling.
- `kads-train/tests/versions.rs` (+4, module `legacy_import`): empty ledger takes the rows and promote continues; a populated ledger is kept; dry run writes nothing; a broken chain is refused and writes nothing.
- `kads-store/src/repairs.rs` (+1): `import_leaves_stored_rows_alone_and_inserts_only_new_ids`.
- `kads-core/src/config/validate.rs` (+5): enabled without sandbox; unknown profile; profile must write the worktree under bwrap; a valid enabled repair loads; `repair-queue` is a declared action.
- `kads-cli/src/mcp_cmds.rs` (+4): refused unless listed; refused while repairs are off; queued with a fake runner; a worktree outside `trees_dir` refused.
- `kads-cli/tests/import_ledgers.rs` (new, 6): both ledgers seeded and a second import changes nothing; dry run; a non-chaining history skipped with reason; words that disagree skipped; an unknown repair status skips the repair file; absent files are not errors.

Test binaries: totals `cargo test --workspace --no-fail-fast`: 1188 passed, 1 failed. The failure is the known lane-only `kads-mcp` `socket_round_trip_handshake_then_messages` (SUN_LEN). 1163 + 26 = 1189 total, which matches.

## Doc changes

- `CONFIG.md`: `[repair].sandbox`, `[repair].env`, `[repair].enabled` (the sandbox rule), `[actions].train` (`repair-queue`), `[train.versions]` (seeded by import), and the import note in the legacy mapping section.
- `OPERATIONS.md`: `import-legacy` row says it seeds both ledgers.
- `spec/mcp-tools.md`: regenerated with `kads mcp tools --write-doc` (two lines: the `kads_train_action` description now lists `repair-queue`). Also updated in `kads-mcp/src/registry.rs`.
- `instances/zene/repo.toml` and `policy.toml`: comments explain the rules.

## Verification

- `cargo test --workspace --no-fail-fast`: 1188 passed, 1 failed (known SUN_LEN).
- `cargo test -p kads-cli --test parity`: exit 0 (2 passed). `spec/parity/` not changed.
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0.
- Shadow config check: copied `instances/zene` to `target/tmp/shadow-<ts>`, `kads --home <shadow> config check` printed `config ok (b2db0dc3ce94)` and exit 0. Its warnings (lane train-sol max_open, tiers with no enabled lane, roles not served) are about lanes and tiers, not the repair code.
- Not run: `kads sandbox test`, any real bwrap execution, `kads import-legacy` against the live `qwen/` directory, and any product-tree command. The jail is unit-tested as a built command line only; nothing was executed under bwrap.

## Open items for the lead (not done here)

1. **Jail not executed.** The prefix and the `sh -c` line are asserted in tests but never run under bwrap. Run `kads sandbox test worktree-rw` in a shadow, then one real check in a scratch worktree, before enabling the repair queue.
2. **Dependency paths are inert.** PY's `repair_env` sets `PKG_CONFIG_PATH` and `LD_LIBRARY_PATH` to `~/.local/zene-deps`. `worktree-rw` does not expose that directory, so the variables point at paths the jail cannot read. Either a repair profile adds that read path, or those two lines come out. PY's `LD_LIBRARY_PATH` also held `{WT}/third_party/wasmtime/lib` (per worktree). That cannot be written as static config and is not included.
3. **Not mirrored from PY's jail:** `CCACHE_DIR` and `CCACHE_TEMPDIR` (KADS sets no ccache), `~/.codex` (write access for the Codex session, not needed by checks) and `TRAIN_WT/build` (PY's train build directory was writable inside the jail; the KADS repair build dir is inside the repair worktree, so it is not needed).
4. **Profile `limits` are not enforced anywhere** (no reader of `Sandbox.limits` in `kads-adapters`, `kads-job` or `kads-cli`). This predates D-64. Repair checks are bounded only by `check_timeout_s`.
5. **Pending legacy repairs.** The import brings in 7 `pending` rows (base commits in `merge/SOL-REPAIRS.json`). The next train on the same fix base will apply them. Check that their base commits are the intended ones before running `import-legacy` on the live instance. 24 are `promoted` and 46 `superseded`.
6. **Legacy row mapping.** `base_name` is empty (the Python queue never recorded it). `source` (null or `independently-reviewed-ci-agent`) is dropped. `checks` is stored as the Python proof objects, which differ in shape from the KADS argv proofs. `evidence` and `feature_merge_evidence` are kept on the version rows.
7. **Seed row.** The seed row is built from the file's `baseline` and `baseline_sha`, at feature 0 revision 0 (`0.4.0.0-alpha`). The file has no history row for it. This is my reading of the chain.
8. **Policy expiry (my choice).** `[actions]` sets `expires = "2026-12-31"` and an `owner_note` citing the owner's 2026-11-05 decision. Owner's date to confirm.
9. **Enabling is a live change.** `[repair] enabled = true` with `repair-queue` listed means a Sol session can queue jailed repairs as soon as this merges. The rule in the comment is enforced by validation.
10. **`ImportReport` gained a `ledgers` object.** `kads import-legacy --json` output gains that key. No parity test covers it.
11. **Not changed:** `spec/DECISIONS.md` (D-64 is here instead), `spec/TEST-PORT.md`, `spec/TRACEABILITY.md`, `spec/parity/`. `spec/DECISIONS.md` D-58 still says "no jail (see Gaps)"; that is superseded by D-64 and needs the lead's edit.
