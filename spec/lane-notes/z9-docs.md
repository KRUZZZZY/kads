# Lane z9-docs: phase Z docs (2026-11-17)

Files changed (vs `../base`): `spec/TEST-PORT.md`, `spec/TRACEABILITY.md`, `spec/PROGRESS.md`, `spec/CUTOVER.md` (Amendment Z), and the new `spec/ZENE-INSTANCE.md`. No product code, no `spec/DECISIONS.md`, no `spec/parity/`, no `instances/` file changed. No tests added.

Count deltas, TEST-PORT (rows, per section; the summary and checklist lines were recomputed):
- Totals: GAP 241 -> 133, COVERED 85 -> 220, PORT 32 -> 0, NOT-APPLICABLE 80 -> 85, DROPPED 16.
- Per section, the moves are listed in "Changes 2026-11-17 (phase Z)" in `spec/TEST-PORT.md`.

TRACEABILITY: F-rows recounted (DONE 114, PARTIAL 69, DEFERRED 53, DROPPED 7; MUST PARTIAL 52, MUST DEFERRED 26). Phase Z section added (24 decisions: DONE 10, PARTIAL 14). F-134 row updated for D-69; F-215 row pipes escaped.

Commands (from WORK, exit codes unpiped; logs in target/):
- `cargo test --workspace --no-fail-fast` -> EXIT 101; 1347 passed, 1 failed (`kads-mcp socket_round_trip_handshake_then_messages`, the known lane-only SUN_LEN failure). Log `target/w-test-final.out`.
- `cargo clippy --workspace --all-targets -- -D warnings` -> EXIT 0. Log `target/w-clippy-final.out`.
- `cargo test -p kads-cli --test parity` -> EXIT 0 (2 passed). `diff -rq spec/parity ../base/spec/parity` identical.
- Shadow `kads --home <copy> config check` -> EXIT 0, `config ok (cb1d2d9854c9)`.
- Shadow `kads doctor` -> EXIT 0, `doctor: 29 finding(s): 0 bad, 11 warn, 18 info`.
- Shadow `kads plan` -> EXIT 0, 0 starts. Shadow `kads why` -> EXIT 0.
- `kads sim` on examples/pipelines/code-review (happy-path, limits-and-timeouts) and examples/pipelines/minimal (basic) -> EXIT 0 each.
- `kads sim` on a copy of instances/zene with a bug scenario -> EXIT 1 (the copy does not validate: sim rewrites accounts.toml). The scenario file was removed.

Not verified or skipped: the real zene repo was not read (`kads why --train`, `kads train` not run); no real model, no network; `kads sandbox test` not run; the owner's Python state was read only for two data files (`merge/SOL-REPAIRS.json`, the terra-pilot folder names); the systemd state of the Python timers was not checked.
