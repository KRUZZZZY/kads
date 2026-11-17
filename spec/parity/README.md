# Classic parity baseline, 2026-11-16

Frozen output of the classic dispatch read commands (`kads plan`, `kads slots`, `kads why`) for
the store imported from the legacy queue on 2026-11-16. The next phase must not change these
outputs. The parity test is `crates/kads-cli/tests/parity.rs`
(`classic_parity_2026_11_16` and `frozen_parity_files_present`).

The test pins resources via KADS_RESOURCES (`ram=64,disk=500,gaming=0`).

## What is here

| File | Command (global `--home <home> --now 2026-11-16T17:42:20Z`, `TZ=UTC`) |
| --- | --- |
| `plan.txt` | `kads plan` |
| `plan.json` | `kads plan --json` |
| `slots.txt` | `kads slots` |
| `slots.json` | `kads slots --json` |
| `why.txt` | `kads why` |
| `why-all.txt` | `kads why --all` |
| `why-duet-sonnet-deepseek.txt` | `kads why duet-sonnet-deepseek` |
| `why-unit-1247.txt` | `kads why --unit 1247` |
| `why-unit-Q050-498.1.txt` | `kads why --unit Q050-498.1` |

All nine commands exit 0. Files are stdout verbatim, no edits.

The baseline store is `target/parity/kads.db` (git-ignored; byte-identical to `target/parity-home/state/kads.db`). Its
SHA-256 is `885ef0eb3741a95756a89c042514e9b997f3714fe092732ce2c281ccd3d93b01`, which is the
`BASELINE_SHA256` constant in `crates/kads-cli/tests/parity.rs`. The test checks that hash first.

## How it was captured

1. `cargo build -p kads-cli -j2` (debug build, `target/debug/kads`).
2. `kads --home target/parity-home init` writes the example config (`config ok`).
3. `kads --home target/parity-home import-legacy /home/kruzzzzy/.local/share/zene-bunny-fix/qwen --json`
   imported at about 2026-11-16 19:21 UTC. Result: 5,861 units, source fingerprint
   `1ff26a1985cb0a1983b82f0231900c7884d49025dceb0b5cc082e59583b066f0`. The legacy directory is
   read only. Its contents change over time, which is why the test does not read it.
4. The nine commands above were run against `target/parity-home`. Re-running them gives
   byte-identical output (checked twice, once with `TZ=UTC` set).

The `--now` clock (17:42:20Z) is earlier than the import's wall-clock stamps (19:21 UTC). The
`why` lines that show `since` therefore read as negative ages, for example `(-1h38m ago)`. This is
deterministic and is part of the frozen baseline. Do not "fix" it.

## Baseline store

The store is `target/parity-home/state/kads.db` from step 3. It is 46,542,848 bytes (about 44 MiB),
over the 25 MB limit for `spec/parity/`, so it is not versioned here. Instead:

- Location: `target/parity/kads.db` (inside `target/`, which is git-ignored, so not version-controlled).
- SHA-256: `885ef0eb3741a95756a89c042514e9b997f3714fe092732ce2c281ccd3d93b01`

The parity test needs this file. Without it, `classic_parity_2026_11_16` prints
`parity baseline DB missing; skipped` and passes. `frozen_parity_files_present` always runs. The
test also accepts `spec/parity/kads-2026-11-16.db` if that file is ever added. It refuses any
database whose SHA-256 differs from the constant in `parity.rs`.

## Test procedure

For each case, the test:

1. runs `kads init` in a temp home, copies the baseline store to `<home>/state/kads.db`;
2. runs the same command with `--now 2026-11-16T17:42:20Z` and `TZ=UTC`, and requires exit 0;
3. normalises both the frozen file and the new stdout (rule below), then compares them.

## Normalisation (live host resources)

The CLI cannot pin host readings. `kads_ui::live_resources` reads `/proc/meminfo` (`MemAvailable`),
`statvfs` on `disk_path`, and runs the `gaming_command` from `repo.toml` (`gamemoded -s`). Those
values feed the `ram_floor` and `disk_floor` gates, and appear in `why --json` as the
`resources` object (not one of the nine captured commands).

Rule: any line containing one of `ram_floor`, `disk_floor`, `gb`, `ram_avail`, `disk_free`
(case-insensitive) has every run of digits, with an optional fraction, replaced by `<N>`, on both
sides before comparison. Every other line is compared exactly.

Status for the frozen baseline: no captured line contains a marker today, so the rule changes
nothing on the current outputs.

**Known flake source (not covered by the rule).** The frozen outputs are not fully independent of the
host. Lane `luna-qa` (enabled, `needs.ram_gb = 3.0`) gets past the `ram_floor` and `disk_floor`
gates against the live host, and is reported as `BLOCKED at queue_has_work_for_tiers`
(`plan.json`, `why-all.txt`). When the host has less than about 9 GB available RAM (6 GB floor plus
3 GB need), or a gaming session is detected (12 GB floor, so about 15 GB needed), the lane is blocked
at `ram_floor` instead. The frozen line would then change, and the test would fail. The rule does not
help here: it masks numbers, not the gate name. Host RAM at capture: `MemAvailable` 19.6 GB, so the
baseline holds only while the host keeps that headroom. The CLI has no way to pin resources
(`kads_ui::live_resources`, `kads-quota/src/resources.rs`). Fixing this needs a source change to pin
them for tests, which was out of scope for this capture. Until then, treat a parity failure that
names `ram_floor` or `disk_floor` as a host-resource difference, and check `MemAvailable` before
accepting it as a behaviour change.

Cost of the rule: it also hides floor values (for example `6.0 GB floor`) on marked lines. Text and
structure stay compared, but a change to a floor number on such a line will not fail the test.
Revisit this if a frozen line starts to carry a gate message.

## Re-blessing

Only with an explicit decision recorded in `spec/DECISIONS.md` (state the reason and the
behaviour change). Then:

1. Re-capture the nine files with the same commands, clock and `TZ=UTC`.
   If the store itself must change, redo steps 1 to 3 above and update the hash.
2. Update `BASELINE_SHA256` in `crates/kads-cli/tests/parity.rs` if the store changed, and copy the
   new store to `target/parity/kads.db`.
3. Run `cargo test -p kads-cli --test parity -j2`.

Never re-bless to make a failing test pass without a recorded decision. A failing parity test means
the classic read output changed.
