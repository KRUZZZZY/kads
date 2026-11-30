# KADS cutover runbook (M9)

> **Historical (added 2026-11-30):** the cutover was carried out on 2026-11-18; the "NOT EXECUTED" status
> lines below describe the document as written before then.

**Status: NOT EXECUTED.** Written 2026-11-16 from DESIGN section 12 (M9), DECISIONS, PROGRESS, the shadow
packet (`spec/SHADOW-2026-11-16.md`), the as-built reference `spec/areas/05-merge-train-ci-terra.md` section 5
(the systemd units, read as knowledge only), the code, and the example config. This packet started, stopped,
enabled, disabled and installed nothing. It wrote no config, no database rows and no files outside
`zene-queue/`. Every step below is for the owner to run, in the order given. Where a step depends on a
value that was not read here, the text says so.

Notation: `$H` is the KADS home, `~/.config/kads/zene`. `$QWEN` is the Python state directory,
`~/.local/share/zene-bunny-fix/qwen`. `$K` is the installed `kads` binary. `$P` is an owner-chosen parity
folder outside this repository (no tool in this packet creates it).

---

## Amendment R (roles/pipelines), 2026-11-16

**Status: NOT EXECUTED.** Added 2026-11-16 after the R phase (`spec/DESIGN-ROLES.md`, decisions D-26 to D-47).
This amendment changes no step of sections 0 to 9 and starts, stops and writes nothing. The owner runs
everything below by hand.

**What it changes, and what it does not.**

- The classic pipeline is the embedded default (D-26; CONFIG.md, "Roles model"). A home with no `roles.toml`
  and no `pipeline.toml` runs the classic flow, so the phases in sections 0 to 7 apply unchanged. The classic
  lanes do not change by this amendment.
- The roles model adds files (`agents.toml`, `roles.toml`, `pipeline.toml`, `sandboxes.toml`) and reliability
  features (D-45, D-46, D-47). `ROLES.md` describes them. This amendment enables none of them.
- D-37: the first role or step edit on a classic home writes the classic `roles.toml` and `pipeline.toml` to
  disk, byte-identical in dispatch, and applies the edit on top. The two files must be given together. Rolling
  back a pipeline edit means removing both, which returns the home to the embedded default.

**New prerequisites.** They sit beside P-1 to P-12 in section 1 and are checked before phase 1 starts. The
ones marked "blocks phase 2" must hold before the switch.

- **P-13. Doctor findings from the real state are resolved or accepted. Blocks phase 2.** Read
  `spec/DOCTOR-REAL-2026-11-16.md`, section "What it says about the live pipeline", and run `kads doctor` on the
  instance. The findings at writing were:
  - `terra-priority` is enabled, but its only producer, stage `terra-snapshot`, is disabled. Either the owner
    enables and wires a producer, or runs `kads policy disable terra-priority` (decision D-1).
  - `duet-opus-deepseek` is blocked at `model_slots`. The classic template sets `slots_by_kind = { feature = 0 }`
    (`examples/zene/providers.toml:89`). If the DeepSeek features are meant to run on KADS, that line changes;
    otherwise the lane is disabled.
  - The import left 445 units with neither a tier nor a percentage. Three duet lanes are blocked at
    `queue_has_work_for_tiers`, which the tier mapping may explain. Check it against `tiers.toml`.
  - Three units (`Q050-025`, `Q050-236`, `Q050-403`) depend on ids that do not exist. Their `depends_on` is corrected.

  The owner accepts in writing any finding that stays.
- **P-14. Reliability sweep understood. Before phase 2.** Stall detection (D-45) and self-recovery (D-46) run on
  every supervisor cycle. Read `ROLES.md`, section "Reliability", and the thresholds in `CONFIG.md`
  (`[reliability].stall_after`, `[reliability].session_lost_after`).
- **P-15. Every pipeline in use passes its checks. Blocks phase 2 if a pipeline is used.** `kads config check`
  is clean for the instance, and `kads sim <instance dir> --scenario <file>` passes for each scenario that ships
  with it. The shipped code-review example passed both of its scenarios when checked on 2026-11-16.
- **P-16. Sandbox self-check passes for each profile in use. Blocks the first unit under that profile.** Run
  `kads sandbox test <profile>` with `TMPDIR` set to a directory under the repository's `target/tmp`. With the
  default temp directory the check fails for a reason the test itself causes (`ROLES.md`, "Sandboxes").

**Shadow period additions (phase 1).** Keep the phase 1 checks in section 3, and add these once a day:

- `kads log --kind stall --since 24h`. Each `stall` event names the free lanes and their blocking gates. A stall
  with no clear gate is an owner question, and it goes in the daily parity note.
- The heartbeat ages in `kads status` (tick, session, accept, train, quota). A stale tick while the supervisor
  pid file exists is bad, and `kads doctor` reports it.
- A lost session (D-46) has status `lost` and returns its unit to its waiting step without an attempt. Read the
  unit's trail with `kads log --unit <unit>`. A unit lost twice within 6 h is held, with a notice.

**New optional phase: "Pipeline trial" (between phases 1 and 2).** The owner runs one supervised unit through the
code-review pipeline by hand, before any switch of the classic lanes. The runbook is `spec/REAL-TRIAL.md`. It
starts real model sessions, so its section 3 gate (the CLI formats, unverified under D-33) is recorded first.
The trial uses its own home (`~/.config/kads/trial`), so the classic home is not touched. Its abort and rollback
steps are `spec/REAL-TRIAL.md` section 7. Nothing in the trial moves a classic lane. Phase 2 does not require the
trial; whether it should is an owner decision.

**Rollback.** Section 7 applies unchanged. For the roles model, also remove the pipeline files described above,
and stop any `kads run` started from a trial home.

---

## Amendment Z (2026-11-17): what must happen before the Zene instance replaces the Python pipeline

**Status: NOT EXECUTED.** This amendment lists the steps and blockers that remain after phase Z. Each row names its source (a lane note under `target/lanes/notes/`, a decision, a config comment, or a shadow check run on 2026-11-17). Rows marked **Owner** need an owner decision before the step can be taken. Nothing here was run against the owner's state; the shadow results are from a copy of `instances/zene`. The `kads` commands in the "Check" column were run on a shadow.

### Z.1 Blockers and steps

| # | Step or blocker | Current state (source) | Owner? |
|---|---|---|---|
| Z-1 | **Seed the ledgers with `import-legacy`.** The version ledger is seeded from `TRAIN-VERSIONS.json`; the repairs table from `merge/SOL-REPAIRS.json`. Until the import has run, the first promotion is refused (safe failure). The import is a one-time write, as R-3 says. | `instances/zene/repo.toml` `[train.versions]` comment; D-64; `z8c-bar.md` deviation 6; `z8b3-repairjail.md` open item 5. | No, but run once, in phase 1 (R-3). |
| Z-2 | **Check the 7 pending legacy repairs before the import.** All seven `pending` rows in `merge/SOL-REPAIRS.json` (read, not run; 24 promoted, 46 superseded) name base `fa4a5f2e785c73e32216931e33cdbe140c06647d` (train `050/m0-train-35`). Six are `ci-repair-*` rows from the hosted CI; one is a Sol repair. The next train on that base applies pending repairs once repairs are on. The base commit was not checked against the product repo (lane rule). | `z8b3-repairjail.md` open item 5; the JSON, read on 2026-11-17. | **Owner:** confirm the base is the intended fix base; keep, supersede or drop the six CI repairs. |
| Z-3 | **CI repairs are not bridged.** An accepted CI repair is a kv record only; it does not reach the repairs table, so a train does not apply it by itself. The six pending `ci-repair-*` rows in Z-2 come from the Python side. | `z8d-ci.md` deviation 2. | **Owner** (decide whether CI repairs should be queued at all, given Z-4). |
| Z-4 | **Repairs stay off until three things hold.** (a) A real jailed check passes: run `kads sandbox test worktree-rw`, then one real jailed check in a scratch worktree. The jail has never run under bwrap; the tests assert the argv only. (b) `worktree-rw` exposes `~/.local/zene-deps`, or the `PKG_CONFIG_PATH` and `LD_LIBRARY_PATH` lines in `[repair.env]` go. (c) `sol-train` gets a sandbox that can edit repair trees; today it is `read-only-scan`, so Sol cannot edit one. Also not ported: Sol's `handle()` session and its correction loop; submodule seeding in `checkout`; profile `limits` are not enforced anywhere. | `instances/zene/repo.toml` `[repair]` comment (`enabled = false`); `z8b3-repairjail.md` open items 1-4; `z8b-sol.md` gaps; `z8b2-handoff.md` deviation 1. | **Owner:** the sol-train sandbox (the owner's 2026-11-05 decision says Sol may edit, build and submit repairs; the instance does not yet allow it). |
| Z-5 | **Clef has no adapter.** The Python POSTs `{model: clef-flash, state, questions}` to `<host>/v1/systemone` and reads typed answers (`patrol/classify.py:74-92`). KADS's `ollama-local` provider runs `clef-run {model}`, a wrapper that is not in the repository. The provider is marked unverified; `kads doctor` reports that as info only. The `clef` lane is `enabled = true`, so a shadow tick that reaches it would call a command that does not exist. | `instances/zene/providers.toml` lines 52-57; `instances/zene/agents.toml` line 289; D-53(c); doctor `unverified-provider`. | **Owner:** write the adapter, or disable the `clef` lane until the contract is verified. The patrol stage stays off (PATROL-DISABLED). |
| Z-6 | **Confirm the CI stop, and the Python timers.** `[ci] enabled = false`, the `ci-push` and `ci-watch` policies are disabled, and schedule job `ci-watch` is disabled. The Python `zene-train-ci.timer` and `zene-train-backup.timer` were reported enabled, with `ci/` refs pushed on 2026-11-15 and 2026-11-16. This packet did not check the systemd state. Enabling `ci-push` or `ci-watch` with an empty `blocks` scope would block every lane (`z8d-ci.md` deviation 8); both policies use a flag no lane carries. | `policy.toml` `[ci]` and `[[policy]]`; `schedule.toml`; D-62; R-10; the 2026-10-29 owner stop (`CUTOVER` D-8). The 2026-11-15 and 2026-11-16 pushes come from the lead's report, not from this packet. | **Owner:** confirm the stop, and stop `zene-train-ci.timer` and `zene-train-backup.timer` (D-8). |
| Z-7 | **Pace needs a codex weekly sample.** The instance has the `codex-weekly` json-file probe (`instances/zene/quotas.toml`) reading `~/.local/share/codex-banked-reset/state.json`, with field names from `usage_monitor.py` lines 198-199. The file has not been observed, so the field names are unverified. With no sample, the Luna pace stays inert. Reviewer pacing is off by design (LUNA-QA-UNPACED). | `instances/zene/quotas.toml` line 40-48; `w4-accounts.md` section "Instance: codex weekly probe"; F-103 PARTIAL. | No. Observe the file's shape once (read only), then `kads quota` should show the sample. |
| Z-8 | **Terra gate: data and the current base.** Nothing is Terra until an importer sets `data.terra` (the item filter is `unit.terra or unit.angle == "gui-sweep"`; no importer exists). The gate is enabled with `activate_after_train = 26`, and the current base is `050/m0-train-35`. On the shadow, `kads why` blocks all 8 enabled lanes at `sweep_gate`: the buttons sweep has no `SUMMARY.md` for train 35 (the session sweep has one). Python train 35 is held on the same files (RESUME-2026-11-17). | `z8a-terra.md` deviation 3 and "Operational warning"; `instances/zene/policy.toml` `[sweep_gate]`; shadow `kads why` 2026-11-17. | **Owner:** record the buttons sweep for train 35 (`kads train sweep <base> buttons complete`, after the sweep has run), or accept the hold, or set `[sweep_gate] enabled = false` (D-1, option b). |
| Z-9 | **Build pool is OFF.** `[build_pool]` is commented out. The machine jobserver (`zene-jobserver.service`) stays external and keeps the cap of two root makes. As a KADS gate, `max_builds = 2` would cap fix sessions at two, because each fix session is a build (`z8e-autobuild.md` deviation 1). The per-build `-j` is not drawn from a pool. | `instances/zene/repo.toml` lines 321-330; D-66; `z8e-autobuild.md` deviations 1-2. | **Owner:** confirm the machine jobserver stays the only build cap (D-66). |
| Z-10 | **`configure_args` is inline.** The Python `FIX-CMAKE-ARGS` file is no longer read at run time; the configure line is in `repo.toml` (`configure_args`). The legacy `configure_file` key is refused together with it. The Python checkout can be retired without losing the `-D` options. | `instances/zene/repo.toml` line 141-143 and 203-204; D-70(2); `z8b2-handoff.md` deviation 2 (the earlier read-at-run-time problem, now fixed). | No. Re-check the inline args against `FIX-CMAKE-ARGS` before retiring the Python checkout. |
| Z-11 | **OOM halving sees only KADS-recorded OOM bars.** The flag reads the newest `trains` row, failed with reason "bar killed for memory". A systemd `oom-kill` of the Python train unit is invisible to KADS. The heuristic is `is_oom_kill` (exit 137, or "out of memory" in the log with no test failure parsed). | D-53(b); `kads-cli/src/supervisor.rs` passes the flag from the store. | No. Keep the Python OOM watch until the first KADS train has run. |
| Z-12 | **OpenCode free-route helpers have no caller.** The catalogue parse, eligibility and profile functions are pure. No production path fetches the catalogue or refuses a paid model for a lane. | `g3-misc.md` "Partial or not done"; D-69(b). | No (not on the cutover path while no OpenCode lane is enabled). |
| Z-13 | **WARN submit rows do not reach the implementer.** The bounce text is built from failing rows only, so a `fail = false` scope row (WARN) is in the stored result but not in the bounce. The same applies to the other WARN rows. | `g2-stuck.md` open point 2. | No; a code change (the Python showed WARN rows). |
| Z-14 | **`duet-context.md` is unwired, and the live duet ignores agent prompts.** `agents/duet-context.md` has three reasons it cannot be wired (W1c notes). The live duet reads `runner.pairing`, so the 14 `duet-*` agents' `duet_prompts` are inert (W1b deviation 1). The read-only lead's bwrap run is not executed. | `w1c-pairing.md` "Unwired"; `w1b-duet.md` deviations 1 and 4. | No; the fresh-session digest is the PY behaviour that is still missing (`w1c-pairing.md`). |
| Z-15 | **Lanes enabled in `lanes.toml` do not match the Python pause.** The five duet lanes (`duet-features`, `duet-opus-deepseek`, `duet-deepseek-haiku`, `duet-sonnet-deepseek`, `duet-sonnet-haiku`) were set `enabled: false` in `qwen/LANES.json` at the 01:35 pause (RESUME-2026-11-17). The instance still has them `enabled = true`, which predates the pause. | `spec/RESUME-2026-11-17.md`; `instances/zene/lanes.toml`. | **Owner:** decide which lanes run before the shadow is used. |
| Z-16 | **Quota samples are missing on the shadow, and work lanes block without them.** The `work` account is `on_stale = assume_limited`, so work lanes are blocked until a sample exists. The shadow doctor shows four `quota-stale` warnings for this reason (on an empty copy). | `instances/zene/quotas.toml`; doctor `quota-stale`. | No. Phase 1 needs real samples (the shadow cannot provide them). |
| Z-17 | **Config keys parsed but not acted on.** Doctor lists eight: `[[model]].paid`, `[[model]].shared_channel`, `[[tier]].below`, `[commands].test`, `[paths].legacy_dir`, `[product].language`, `[product].realtime_rule`, `[profile.<name>].provider`. Each is accepted and ignored. | `kads doctor` info `unread-keys` (shadow 2026-11-17); `CONFIG.md` appendix. | No. |
| Z-18 | **Doubled `-port-port` identity differs.** The ledger's `issue_id` keeps one `-port`; the dispatch claim (`canonical_unit`) strips all of them, as the Python does. The two agree on single-suffix ids. | `f2-claim.md` "Known differences"; D-71. | No; flagged for review. |
| Z-19 | **Freshen skip rule differs from the Python.** KADS's skip asks whether an accepted head is an ancestor of the fix base; the Python asks whether the base log has a `Merge <branch>` commit. They can disagree. The instance sets `freshen_skip_merged = true`. | `f1-fixes.md` observations; D-70(1). | **Owner:** confirm the rule, or accept the difference. |
| Z-20 | **Loop guard stop path is untested.** The loop guard is on with `action = "log"`. A stop is counted as an attempt and restarts the session; the restart path in `supervise.rs` has no test. The scope guard uses the `[negctl]` product globs, not the Python prefixes. | `g2-stuck.md` open points 1 and 3, and "Not verified" 6. | No. Keep `action = "log"` until the stop path is tested. |
| Z-21 | **The zene instance cannot be simulated.** `kads sim` rewrites `accounts.toml` to the agents' accounts only, so the instance does not validate in a sim. The built-in fix and review roles run on lane models, which a sim cannot script. Every bug lane is disabled, so a bug has no lane. The shipped `examples/pipelines/code-review` sims all pass. | `PROGRESS.md` Phase Z, "Why the zene instance sim could not run"; `crates/kads-cli/src/sim.rs` `rewrite_instance`. | No. A sim needs a code change (owner's call on priority). |

### Z.2 Open owner decisions from phase Z

These need an answer before phase 1 of section 3. Each one is also in the table above.

| ID | Decision | Rows | Default in this runbook |
|---|---|---|---|
| Z-D1 | The six `ci-repair-*` rows and the one Sol repair on `050/m0-train-35`: keep, supersede or drop. | Z-2, Z-3 | Pending (not applied while repairs are off). |
| Z-D2 | Sol's sandbox: allow edits to repair trees (a sandbox change), or keep read-only. | Z-4 | Read-only; repairs off. |
| Z-D3 | Clef: write an adapter, or disable the `clef` lane. | Z-5 | Enabled (unverified). Change this before any shadow tick. |
| Z-D4 | CI: confirm the stop; stop the two Python timers. | Z-6 | Off in KADS; the timers are as the owner left them. |
| Z-D5 | Terra: record the train-35 buttons sweep, accept the hold, or disable the gate. | Z-8 | Gate on; every lane held. |
| Z-D6 | Build cap: the machine jobserver is the only build cap. | Z-9 | `[build_pool]` off. |
| Z-D7 | Which lanes run (the five duet lanes). | Z-15 | Enabled as in `lanes.toml`. |
| Z-D8 | Freshen skip rule: confirm, or accept the difference. | Z-19 | `freshen_skip_merged = true`. |

---

## 0. What cutover means

Today the Python loop in `$QWEN` and its ~20 user units run the pipeline. Cutover moves these to one
supervisor, `kads run`: fix and QA dispatch, review, rework, the merge train, quota admission, the usage
view, autopilot, digest and notifications. The move happens in four phases:

- **Phase 0**: build KADS, write its config (`kads init`), review every file.
- **Phase 1**: shadow. KADS computes what it would start from imported state and records it; the Python
  keeps running. At least three days, with a daily parity note.
- **Phase 2**: switch-over. The owner stops the Python units in a fixed order, runs a final import, installs
  one user unit that runs `kads run`, and starts it.
- **Phase 3**: verify for 24 hours (first fix, review and accept; a dry-run train before any real train).

A rollback path is in section 7.

Out of scope for this runbook: the finder, triage and classifier helpers (they stay Python behind
`kads-stages`, DESIGN section 7), CI (off by policy), and the GUI window (`gui/`, not built here).

---

## 1. Preconditions

Each precondition needs an explicit owner decision or check before phase 1 starts. Items marked **blocks
phase 2** must hold before the switch.

| ID | Precondition | How to check | State at writing |
| --- | --- | --- | --- |
| P-1 | Build, tests and clippy are green on the commit to be cut. **Blocks phase 2.** | `cargo test --workspace -j2`; `cargo clippy --workspace --all-targets -j2 -- -D warnings`. | The last recorded run (157 passed) predates the current tree (`spec/PROGRESS.md`). Re-run required. |
| P-2 | The milestones are complete, or each open MUST row is accepted by the owner. **Blocks phase 2.** | `spec/TRACEABILITY.md` summary. | At reading: DONE 109, PARTIAL 70, DEFERRED 57, DROPPED 7. MUST rows: 29 DEFERRED and 53 PARTIAL. The DEFERRED MUST IDs are F-041, F-051, F-052, F-053, F-057, F-058, F-059, F-060, F-061, F-064, F-065, F-066, F-067, F-070, F-071, F-072, F-074, F-075, F-076, F-079, F-080, F-082, F-088, F-098, F-141, F-182, F-183, F-184, F-235. The PROGRESS log (M0-M2 done, M3 partial) is older than the code in the tree. The owner confirms which milestones count as done. |
| P-3 | Each DESIGN section 13 defect has a regression test, or it cannot recur by construction. **Blocks phase 2.** | `spec/TRACEABILITY.md` section "DESIGN section 13". | Three defects have no test: the prepared-packet hot loop, the beam bypass, and the sweep-file train deadlock. The first two have no code path in KADS. The third has no sweep input in KADS (see R-7). The owner accepts these three in writing. |
| P-4 | `kads config check` is clean, and `kads doctor` exits 0 or each bad finding is accepted. **Blocks phase 2.** | `$K --home $H config check`; `$K --home $H doctor`. | Expected from code, not run here: with the shipped example, `terra-priority` is enabled while its producer `terra-snapshot` is disabled. That gives a bad `stage-graph` finding (`examples/zene/policy.toml`, `examples/zene/stages.toml:35-43`, `crates/kads-cli/src/doctor.rs:111-135`), so `doctor` exits 1. Decision D-1. |
| P-5 | Import works on the current Python state, and its report matches the shadow packet's shape. | `$K --home $H import-legacy $QWEN --dry-run --json`, then the same without `--dry-run` into a **scratch** home. | Counts will differ from `spec/SHADOW-2026-11-16.md` because the Python state moves. Compare fields, not numbers. |
| P-6 | The train's list files point at the Python's files. **Blocks phase 2.** | Read `repo.toml [train]` (section 2, step 0.3). Run `$K train run --dry-run` and compare its candidate list with the Python's view of the same base. | Not met by the example as shipped. See R-5. |
| P-7 | Owner decisions D-1 to D-12 (section 8) are recorded. Each one blocks the phase named in its row. | Owner note. | Open. |
| P-8 | Python state is readable and unchanged, and no Python train is running. **Blocks phase 2.** | `systemctl --user is-active zene-merge-train.service` shows inactive. A non-blocking probe of `$QWEN/merge/train.lock` shows it is free. | Not checked here. |
| P-9 | The notify command works. | `$K --home $H notify --check "KADS preflight"` shows the line reach the owner. | Not run. |
| P-10 | Disk: free space is above `repo.toml [resources] disk_floor_gb` (example 40), and `target/` is within its budget (about 8 GB). | `df -h /home`; `du -sh <zene-queue>/target`. | At writing `target/` was 8.3 GB (`debug/` 6.4 GB, `gui/` 1.9 GB). Prune before the cutover build. |
| P-11 | The files KADS probes for usage are still being written, and will keep being written. **Blocks phase 2.** | Read `$QWEN/CLAUDE-USAGE.personal.json` and `$QWEN/CLAUDE-USAGE.work.json` (their `checked_at` moves). | Required by the example probes. See R-2. |
| P-12 | The service environment matches the test rules the Zene workspace needs. **Blocks the first KADS train.** | Owner check of `QT_QPA_PLATFORM=offscreen` and `LMMS_PLUGIN_DIR` unset, in the unit (section 4.1). | KADS sets neither. See R-6. |

---

## 2. Phase 0: build and init (owner)

**0.1 Build and install the binary.**

```sh
cd ~/Documents/AI_KOS_PROJECT/projects/zene-queue
cargo build -p kads-cli -j2
install -m 0755 target/debug/kads ~/.local/bin/kads     # owner choice; the unit in 4.1 runs this copy
```

A copy outside `target/` means `cargo clean` cannot remove the running binary.

**0.2 Init the real home.**

```sh
$K --home ~/.config/kads/zene init
```

This writes the ten files in the table below, then validates them. It never deletes. Existing files are
skipped; `--force` overwrites them, so do not use it on a home you have edited. The files are the copy of
`examples/zene` embedded at build time. If you change `examples/zene`, rebuild before running `init` again,
or edit the home files directly.

**0.3 Review each file.** Edit the home copies, not the examples.

| File | What to check or change before phase 1 |
| --- | --- |
| `repo.toml` | `[repo] path` is the product checkout. The example says `zene-studio-program/zene-cachyos`; confirm that is the checkout the Python train merges into (the owner's CachyOS note says so). `[repo] fix_base` must equal the Python's current base, read from `$QWEN/FIX-BASE` (owner). The example value (`050/m0-train-35`) is a snapshot, not a value to keep. `[train] baseline_file`, `exclude_file`, `first_file` are resolved relative to the product checkout (R-5): set them to absolute paths of the Python's files (`$QWEN/merge/...`) or copy them, as decided. `[resources]` floors. `[paths] legacy_dir` stays absolute. |
| `accounts.toml` | `personal`: `config_dir = "~/.claude"` with `allow_default_dir = true`, as the example says. `work`: `config_dir` must be the live profile directory; confirm it. The `[[account.period]]` block is expired; keep it as a record or delete it. `opencode-go` and `codex` have no config dir to check. |
| `quotas.toml` | Probe paths point at `$QWEN/CLAUDE-USAGE.*.json` (R-2). `on_stale` for personal windows is `assume_ok` (parity with the Python, which never checked personal freshness). Decision D-4. |
| `providers.toml` | The `haiku-exec` and `luna-exec` command paths under `zene-studio-program/tools/` exist. Model ids, effort and price tables are current. |
| `pairings.toml`, `tiers.toml` | Tier names match the legacy ones. The legacy tier `sonnet` is `sonnet-high` here (`lanes.toml` header). |
| `lanes.toml` | 21 lanes; 6 enabled: `duet-features`, `duet-opus-deepseek`, `duet-deepseek-haiku`, `duet-sonnet-deepseek`, `duet-sonnet-haiku`, `luna-qa`. Compare the enabled set and tiers with the Python `$QWEN/LANES.json` (check P6). Each lane sets `holds_slot_in_review = false` explicitly; keep it that way. |
| `policy.toml` | `bugs-hold` is disabled in the example, and its note is dated. Confirm the bug decision with the owner before enabling any bug lane (D-2). `terra-priority` is enabled with no producer; see D-1. `luna-fix-off` (review only) is enabled; confirm. `[ci] enabled = false`: keep. `[notify] command = ["notify-me"]`. |
| `schedule.toml` | Jobs: `dispatch` and `review` (every 15 s), `quota-probe` (10 m), `train` (3 h), `autopilot` (1 h), `digest` (09:00), `doctor` (1 h), `backup` (6 h, local only), `ci-watch` (disabled), `benchmark` (06:00). Set the `merge-train` job to `enabled = false` until phase 3 (section 6.3). |
| `stages.toml` | `patrol-finder`, `triage` and `terra-snapshot` are disabled and point at Python helpers. `submit-check`, `negctl` and `benchmark` are enabled. Each stage that stays disabled needs a decision (section 5). |

**0.4 Validate and record.**

```sh
$K --home ~/.config/kads/zene config check
$K --home ~/.config/kads/zene lane list
$K --home ~/.config/kads/zene policy list
$K --home ~/.config/kads/zene stage list
$K --home ~/.config/kads/zene doctor          # exit code and every finding go in the parity folder
```

Write the output to `$P/phase0/`. The config check must be clean. The doctor result is expected to show
the D-1 finding until the owner decides it.

---

## 3. Phase 1: shadow period (at least 3 days, owner)

**Rules for this phase.**
- `kads run` is not running anywhere. `systemctl --user is-active kads-zene.service` must report inactive
  or the unit must not exist.
- The Python loop runs unchanged, and no Python unit is edited.
- Allowed KADS commands: `import-legacy` (read-only on `$QWEN`), `plan` (with or without `--record`),
  `why`, `slots`, `quota show`, `quota probe` (writes KADS rows only), `account list`, `account verify`,
  `lane list`, `policy list`, `stage list`, `doctor`, `log`, `digest` (print only), `train run --dry-run`,
  `notify --check`.
- Not allowed in this phase: `kads run`, `kads train run` without `--dry-run`, `kads stop` and `kads reload`
  (no supervisor to address), `kads account block` and `unblock`, `kads lane enable|disable|set`,
  `kads policy enable|disable`, `kads unit add|set-status`. Each of these changes what the shadow compares.

**Cadence** (run by hand from a terminal or a one-off script under the owner's scratch area; do not create
timers for this in phase 1):

- Every 30 minutes during the working day:
  ```sh
  $K --home $H import-legacy $QWEN --json > $P/import-$(date +%FT%H%M).json
  $K --home $H plan --record --json > $P/plan-$(date +%FT%H%M).json
  $K --home $H why --json > $P/why-$(date +%FT%H%M).json
  $K --home $H slots --json > $P/slots-$(date +%FT%H%M).json
  ```
  `import-legacy` is idempotent: an unchanged source is a no-op (`report.changed = false`). When the
  Python state has changed, it re-imports every unit (R-3). That is acceptable in phase 1 because nothing
  in KADS is taking decisions, but it means phase 1 must never be followed by a KADS run that has state
  from before the last import.
- Once a day: `doctor --json`, `quota show --json`, `log --since 24h --json`, and `train run --dry-run`
  (read its output; it takes no lock and writes nothing).

**Python-side evidence** (read-only; the owner reads these to compare):
- Dispatch and session activity: `$QWEN/logs/fix.log` and `$QWEN/logs/qa.log` (one line per message, area 01
  section 2.8). Session folders with `record.json` (model, started, tier) and `session.log`
  (area 01 sections 2.6 and 4.8). The run-folder location is not pinned in the area notes; confirm it
  before phase 1 starts (R-19).
- Quota and flags: `$QWEN/CLAUDE-USAGE.<account>.json`, `$QWEN/CLAUDE-LIMIT-UNTIL`,
  `$QWEN/CLAUDE-BRAKE-UNTIL[.<account>]`. Other flags the importer reads: `PATROL-HOLD`, `FEATURES-ON`,
  `LUNA-FIX-URGENT-ONLY`, `FIX-BASE`. The fixture list is in `crates/kads-cli/tests/fixtures/legacy-qwen/`.
- Train: `$QWEN/logs/merge-train.log` (`train postponed: ...`, `no train due`, `NOT PROMOTED`, area 05
  section 1).

**Parity checks.** Each check states what is compared, how, and the pass rule. A failing check is either
fixed in KADS or written into the decision list (section 8) with a date.

| ID | Compare | How | Pass rule |
| --- | --- | --- | --- |
| P1 | Starts | For each tick: the `(lane, unit)` pairs in `plan --record --json` against Python sessions that began in the same tick window (`record.json` started, lane mapped through `LANES.json`). Allow one tick of slack. | Equal, or each difference is in the expected-differences list with its reason. |
| P2 | Idle explained | For each enabled lane that is idle in Python during a tick, the `why` line for that lane. Map Python reasons to gates: limit, brake → `account_available`, `account_brake`, `quota_window`; slot → `slot_group`, `max_open`; no work → `queue_has_work_for_tiers`; hold → `enabled`, `policy_hold`. | Every idle lane has a KADS block of a matching class. No KADS block on a lane Python ran. |
| P3 | No phantom work | For each KADS start: the unit's status, tier and pct (`why --unit`). KADS must not pick units the Python would not start: untiered units with no pct, batched units, units waiting on split parents, held, parked, deferred or escalated units. | Zero. Any hit is a bug to fix before phase 2. |
| P4 | Quota view | For each account and window and each tick: `quota show` admission against `CLAUDE-USAGE.<acct>.json` (`checked_at`, `usage`) and the `CLAUDE-LIMIT-UNTIL` and `CLAUDE-BRAKE-UNTIL` flags. Include staleness. | Same verdict, or the difference is explained by the stale rule (`on_stale`). |
| P5 | Slots | KADS `slots` running and planned counts against Python sessions whose `session.log` (or `logs/**`) was written in the last 45 minutes (the Python's quiet rule, area 01 section 4.8). | Equal, with the same caveat for planned starts. |
| P6 | Config | KADS enabled lane set and tiers against `$QWEN/LANES.json`; `features_on` against `FEATURES-ON`; `bugs-hold` against the Python bug hold; `luna-fix-off` against `LUNA-FIX-URGENT-ONLY` and the Luna cap; base against `FIX-BASE` (`kv fix_base`). | Equal. Any difference is a config change before phase 2. |
| P7 | Train | `why --train` and `train run --dry-run` against the Python train log: the same postponement reason, the same due decision, the same candidate list for the same base. | Equal, or each difference is explained. The Python's own `--dry-run` may be run by the owner to compare candidates; its writes are not verified (area 05). |
| P8 | Accepts | New rows in the Python `ACCEPTED.tsv` and `FEATURES-ACCEPTED.tsv` against KADS accepted rows. | **Not testable in shadow.** KADS reviews nothing in phase 1. Test it in phase 3. |

**Daily parity note.** One note per day in `$P/`. Template:

```
# Parity note YYYY-MM-DD (owner)
- kads binary: sha256 of the installed copy; zene-queue commit
- import: changed? fingerprint; units; counts by status
- ticks recorded: count; first and last time
- P1 starts: agree n, differ n (lane, unit, Python tick, KADS tick, reason)
- P2 idle: explained n, unexplained n (lane, Python reason, KADS gate)
- P3 phantom starts: n (unit, why)
- P4 quota: agree n, disagree n (account, window)
- P5 slots: agree / disagree
- P6 config: agree / disagree (key)
- P7 train: postponement reason agree? due agree? dry-run candidates equal?
- doctor: bad n (finding and owner acceptance)
- decisions taken today: expected none in phase 1
```

**Exit criteria for phase 2.** At least three consecutive days with zero unexplained differences in P1 to
P7; P-1 to P-12 met; decisions D-1 to D-12 recorded; the parity folder complete.

---

## 4. Phase 2: switch-over (owner runs these, in this order)

### 4.0 Pre-flight (read-only)

1. Record the live units and timers:
   ```sh
   systemctl --user list-units --all 'zene-*' 'codex-*' 'kads*'
   systemctl --user list-timers --all
   ```
   Some timers exist only in the live manager (`zene-train-ci`, `zene-reset-reserve`,
   `zene-control-snapshot`, `zene-worker-views`; area 05 section 5). Their definitions were not read here.
2. Read each unit to be stopped, to confirm what this runbook assumes: `systemctl --user cat <unit>`.
3. Transient units started by the Python (`zene-train-sol`, `zene-gui-sweep-<train>`,
   `zene-gui-session-<train>`) appear in `list-units`. Stop any that are running only after the owner agrees
   (section 5).
4. Sessions: confirm which Python sessions are running (`session.log` modified in the last 45 minutes).
   **Do not stop a unit while a session it runs is active.** Stopping a unit kills its cgroup, which takes
   the session with it. Wait for the session, or decide with the owner.
5. Train: `zene-merge-train.service` must be inactive. If a train is mid-run, wait for it to finish. Do not
   kill it (`OPERATIONS.md` section 10, safety notes).
6. Terra stop files: check whether `$QWEN/STOP-FIX` and `$QWEN/STOP-QA` exist. The Python's Terra sync
   writes them on activation, and their removal is not verified (area 05, pitfall 5). They stop the Python
   loops only. KADS does not read them as stops (DECISIONS D-12). If they are present, decide whether they
   stay for rollback safety.
7. Re-run `$K --home $H import-legacy $QWEN --dry-run` and `$K --home $H doctor` one last time. Save both.

### 4.1 The steps

**Step 1. Stop starting new Python work.** For each unit, `stop` first, so it does not restart, then
`disable`, so it does not start at login.

```sh
systemctl --user stop zene-fix.service     && systemctl --user disable zene-fix.service
systemctl --user stop zene-qa.service      && systemctl --user disable zene-qa.service
systemctl --user stop zene-scope.service   && systemctl --user disable zene-scope.service
```

`zene-fix` and `zene-qa` are `Restart=always`; `stop` prevents the restart.

**Step 2. Stop the Python merge train timer.** Do not stop `zene-merge-train.service` if it is active.

```sh
systemctl --user stop zene-merge-train.timer && systemctl --user disable zene-merge-train.timer
```

**Step 3. Stop the Python watchers and alerts, last among the pipeline units,** so the owner keeps alerts
while the switch happens.

```sh
systemctl --user stop zene-train-ci.timer     && systemctl --user disable zene-train-ci.timer
systemctl --user stop zene-train-backup.timer && systemctl --user disable zene-train-backup.timer
systemctl --user stop zene-autopilot.timer    && systemctl --user disable zene-autopilot.timer
systemctl --user stop zene-digest.timer       && systemctl --user disable zene-digest.timer
systemctl --user stop zene-train-watch.timer  && systemctl --user disable zene-train-watch.timer
```

- `zene-train-ci` is the timer that submits CI pushes despite the owner's stop (area 05 section 3, pitfall 10).
  It is live-only; check it exists before stopping it.
- `zene-train-backup` is **not** in the brief's list. It pushes `ci/train-records` to origin on every run
  (area 05 section 4, pitfall 10). This runbook stops it; decision D-8.
- The KADS digest replaces `zene-digest`; both sending would duplicate the digest.

**Step 4. The usage monitor: do not stop it yet.**

`zene-usage-monitor.timer` is on the brief's list. This runbook keeps it running. KADS's example probes read
`$QWEN/CLAUDE-USAGE.<account>.json`, which only the Python usage monitor writes (R-2). Stopping it turns the
work window stale, and the default `assume_limited` then blocks every work lane after `stale_after_s`
(900 s in the example). Stop it only after a replacement probe has been verified (decision D-11), and then
as the last pipeline step: `systemctl --user stop zene-usage-monitor.timer`.

**Step 5. Final import, with no Python session running and every unit in step 1 to 3 inactive.**

```sh
$K --home ~/.config/kads/zene import-legacy $QWEN --json > $P/cutover-import.json
```

Check that `changed` is true and the unit counts are plausible against the last phase-1 import. This is the
last import the runbook allows. **After the first KADS promotion, never run `import-legacy` again** (R-3,
R-4). It would reset the train base to the Python's `FIX-BASE` and overwrite every unit row.

**Step 6. Verify KADS is ready, before it can start anything.**

```sh
$K --home ~/.config/kads/zene doctor            # exit 0, or the findings accepted in D-1 and D-5
$K --home ~/.config/kads/zene plan              # the starts you expect, and no others
$K --home ~/.config/kads/zene why               # every enabled lane: a start, or a reason that clears
$K --home ~/.config/kads/zene notify --check "KADS cutover: preflight"
```

If `plan` shows a start you did not expect, stop here and fix the config (lane enablement, account, tier)
before going on. Keep the merge-train job disabled.

**Step 7. Install the one user unit.** The file below is a sample. It is not installed by this packet.

```ini
# ~/.config/systemd/user/kads-zene.service    (SAMPLE: owner installs; not installed here)
[Unit]
Description=KADS supervisor (Zene instance)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/kads --home %h/.config/kads/zene run
# kads stop, SIGINT and SIGTERM all mean "start nothing new, finish running sessions, exit 0".
# Restart only after a crash.
Restart=on-failure
RestartSec=30
# Signal only the supervisor on stop. Sessions run in their own process groups and finish on their own;
# SIGKILL reaches the rest of the cgroup only after TimeoutStopSec.
KillMode=mixed
TimeoutStopSec=6h                  # owner to choose; sessions can run for hours
Environment=PATH=%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin
Environment=LANG=en_GB.UTF-8
# Environment=QT_QPA_PLATFORM=offscreen     # R-6: confirm the rule for the Zene test environment
# MemoryHigh= and MemoryMax=                # owner to set (D-10); the Python units have caps, values not read here

[Install]
WantedBy=default.target
```

Then, owner: `systemctl --user daemon-reload` and `systemctl --user enable kads-zene.service` (enable, do
not start yet).

**Step 8. Start KADS.**

```sh
systemctl --user start kads-zene.service
$K --home ~/.config/kads/zene status
$K --home ~/.config/kads/zene log --since 10m --kind supervisor
journalctl --user -u kads-zene.service -n 100 --no-pager
```

The log should show a supervisor event reading `supervisor started (loop) as pid N`. The merge-train job
stays disabled.

---

## 5. Units outside the brief's stop list (owner decisions)

These keep running after step 4 unless the owner decides otherwise. Each one either writes state KADS does
not read, or has no KADS equivalent, so each needs a decision. The defaults below mean "keep running, as it
is today, and record the decision". They are not recommendations to stop anything.

| Unit | What it does (area 05 section 5) | KADS equivalent | Default here |
| --- | --- | --- | --- |
| `zene-patrol.service` | Bug patrol; restarted by the Python promote unless `PATROL-DISABLED` exists (present at review). | `patrol-finder` stage (disabled in the example). Finder helpers are DEFERRED (F-051 to F-062). | Keep. Decide D-7. |
| `zene-triage.service` | Luna triage watcher (clef venv). | `triage` stage (disabled; Python path). Triage helpers DEFERRED (F-064 to F-080). | Keep. Decide D-7. |
| `zene-jobserver.service` | Build-slot jobserver for Python builds. | Not built (F-041 DEFERRED). | Keep while Python builds run. Decide D-7. |
| `zene-daily-review.timer` | Daily review agent at 17:00; edits Python pipeline prompts and checks. | Not built (F-225 DEFERRED). | Decide D-7. Leaving it running keeps editing the Python side. |
| `codex-banked-reset.timer` | Banked-reset watcher. | No equivalent found. | Decide D-7. |
| `zene-reset-reserve`, `zene-control-snapshot`, `zene-worker-views` (timers, live only) | Not read here. | Unknown. | Run `systemctl --user cat` on each, then decide. |
| `zene-followup-sweep*` | Follow-up sweep; the repo copy has no schedule. | Unknown. | Verify, then decide. |
| Transient `zene-train-sol`, `zene-gui-sweep-<train>`, `zene-gui-session-<train>` | Sol unblocker and Terra sweeps, started by the Python train. | No Sol. No sweep gate (R-7). | Let any running one finish. Do not start new ones. |

---

## 6. Phase 3: verification (first 24 hours, owner)

### 6.1 Checklist

Run at +0, +1 hour, +6 hours and +24 hours.

- `systemctl --user status kads-zene.service` is active.
- `kads status`: running sessions and queue counts look as expected.
- `kads why`: every enabled lane is running, or blocked with a reason that clears. Any block with no clearing
  path is a bug or a config error. Fix it before the next tick.
- `kads slots`: group holders are the expected ones.
- `kads doctor`: exit 0, or only the findings accepted in D-1 and D-5.
- `kads log --since 1h --kind supervisor` and `--kind config_rejected`: no `cycle failed`, no `cannot start`,
  no rejected config.
- `kads quota show`: no unexpected limit. Every stale window is explained (R-2).
- No Python fix or QA session is running (`session.log` modified time). No Python unit has fired
  (`systemctl --user list-timers --all`).
- Notifications: one pipeline notice reaches the owner once, not twice.
- Product remote (owner, read-only): no new `ci/*` branch appeared after the switch.

### 6.2 First fix, review and accept on a low-risk lane

- Choose one unit the owner has already looked at. Prefer a feature in the smallest enabled tier (the
  example enables features only; bug lanes are off). Do not pick a Terra or CI item.
- Follow it: `kads why --unit <ID>` (state), `kads log --unit <ID>` (dispatch, session start and end,
  verdict, `unit_status` to `accepted`).
- Check the run folder under `state/runs/` for the brief, the submit check and the negative-control
  record.
- Check that the accept wrote one line to `state/exports/FEATURES-ACCEPTED.tsv` after the database commit.
- Features take two independent reviews (DESIGN section 1; `policy.toml` `review.two_stage_features`). Confirm
  both happened.
- In the product checkout: the fix is on its branch, and nothing was pushed.
- Compare the verdict with what the owner would have decided. Record the result in the parity folder.

### 6.3 Merge train: dry-run first, then one real train

1. `$K --home ~/.config/kads/zene train run --dry-run`. It takes no lock and writes nothing. Read the
   candidates, the exclusions, the first-list units, the due decision and the gate rows. Compare them with
   the Python log for the same base (R-5).
2. `$K --home ~/.config/kads/zene why --train` shows what is due and what clears it.
3. Only with the owner's approval, and only when no Python train is active and the Python train timer is
   stopped: set `enabled = true` for the `merge-train` job in `schedule.toml` (the file is hot-reloaded),
   or run `$K --home ~/.config/kads/zene train run` once by hand.
4. After a real train: the train branch `050/m0-train-N` exists in the product checkout; the gate table,
   bar result and promotion are in the log; `why --train` shows the new base; nothing was merged to `main`.
   KADS does not write `$QWEN/FIX-BASE` (R-4).

### 6.4 Build environment

The first KADS bar runs with the unit's environment (section 4.1). Compare its failing-test list with
`merge/baseline-failures.txt` (read through the path decided in step 0.3). A list that is much longer than
the Python's means the environment differs (R-6).

### 6.5 Disk

Check `df` and the size of `target/`, `state/runs/` and `state/backups/` after the first train (R-8).

---

## 7. Rollback

**When to roll back.** Any unexplained start or push; a quota block that stops all work for more than an
hour with no clearing path; a bad train promotion that cannot be fixed in an hour; doctor findings that
cannot be fixed in an hour; loss of the owner's notifications.

**Steps.**

**R1. Stop KADS from taking new work.**
```sh
$K --home ~/.config/kads/zene stop          # graceful: starts nothing, finishes sessions, exits
```
or `systemctl --user stop kads-zene.service` once no session is running. With `KillMode=mixed`, a stop
signals only the supervisor. If a session must be ended now, that is an owner decision: identify its
process group from the run folder, confirm it, then signal the group yourself. KADS has no kill-now command.

**R2. Disable the KADS unit.** `systemctl --user disable kads-zene.service`.

**R3. Reconcile KADS-side work before the Python restarts.**

- (a) **Train base.** KADS keeps its base in its own database. A KADS promotion sets it (`train.rs:457`), and
  `qwen/FIX-BASE` is not touched. Read the last promoted train from `$K ... why --train` and
  `$K ... log --kind train --since <cutover>`. Then set `$QWEN/FIX-BASE` to that base (owner edit, after a
  backup of the file). Otherwise the Python builds its next train from the old base. Check that the
  `050/m0-train-N` branches KADS created are what the Python expects: the Python renames an existing
  branch to `-attempt-<epoch>` (`merge_train.py:805-806`).
- (b) **Accepted work.** Each accepted unit was appended to `$K`'s `state/exports/ACCEPTED.tsv`,
  `FEATURES-ACCEPTED.tsv` or `CI-ACCEPTED.tsv` (`crates/kads-job/src/review_job.rs:552-553`). The Python
  train builds its candidates from `$QWEN/ACCEPTED.tsv` and `FEATURES-ACCEPTED.tsv` (area 05 section 1,
  step 4). For each row in the KADS export that is not in the Python file (match by branch and sha), the
  owner appends it by hand, after backing up the Python file. Review the appended rows.
- (c) **Units KADS moved.** Units in rework, escalated, held, parked or budget-exhausted state in KADS are
  unknown to the Python queues. List them with `$K ... unit list --json` and decide each one. Expect some
  duplicated work.
- (d) **Run folders and logs** under `state/runs/` and `state/logs/` are kept as the record.

**R4. Re-enable the Python units, in reverse order of section 4.1.** Start the watchers first, so alerts
return immediately:

```sh
systemctl --user enable --now zene-train-watch.timer
systemctl --user enable --now zene-digest.timer
systemctl --user enable --now zene-autopilot.timer
systemctl --user enable --now zene-merge-train.timer
systemctl --user enable --now zene-scope.service
systemctl --user enable --now zene-qa.service
systemctl --user enable --now zene-fix.service
```

Do **not** re-enable `zene-train-ci.timer` unless the CI push policy has been decided. Leaving it off is the
safe default. Re-enable `zene-train-backup.timer` only if its push is decided too. If `STOP-FIX` or
`STOP-QA` are present and should not be, remove them (owner). Re-enable `zene-usage-monitor` only if it was stopped.

**R5. Verify.** `systemctl --user list-timers --all`; the Python logs advance; `$K ... status` shows KADS
stopped.

**R6. Python state integrity.** KADS never wrote into `$QWEN`: import is read-only, and a test checks that
the source directory is byte-identical after import (`source_directory_is_byte_identical_after_import`).
KADS did write into the product checkout (train branches, merges, gate runs) and into `$H`. Check the
checkout for leftover train branches and for a worktree left mid-merge (`git status` in the checkout).

**R7. Write the rollback note.** Reason, times, what was reconciled, what was left for the owner.

---

## 8. Risks and open owner decisions

### 8.1 Risks

| ID | Risk | Evidence | Mitigation in this runbook, or needed action |
| --- | --- | --- | --- |
| R-1 | Two trains at once. KADS takes its lock from its own database; the Python takes a flock on `merge/train.lock`. The two do not see each other. | `crates/kads-train/src/train.rs:35` (`train.lock`), `:126`; area 05 section 1 (flock). | Step 2 stops the Python train timer before any KADS train. Never run `kads train run` (without `--dry-run`) while the Python train unit is active. |
| R-2 | Usage data for work lanes comes from a file only the Python usage monitor writes. Stopping the monitor blocks work lanes after `stale_after_s`. | `examples/zene/quotas.toml` probe paths; area 03 (`CLAUDE-USAGE.<acct>.json`, `checked_at`). D-04: KADS reads no credential. | Step 4 keeps the monitor running. Stop it only after a verified replacement probe (D-11). |
| R-3 | A changed import overwrites state. It sets `kv fix_base` from the Python `FIX-BASE`, and upserts every unit row from the source. Running it after KADS has advanced anything undoes that progress. | `crates/kads-cli/src/import.rs:1331-1332` (`fix_base`), `:366-370` (`apply`, upsert loop). | Import in phase 1 and once in step 5. Never after the first KADS promotion or accept. |
| R-4 | The KADS base and the Python base diverge after the first KADS promotion. | `train.rs:457` (kv `fix_base` on promote); `qwen/FIX-BASE` not written. | Rollback R3(a). Phase 3 checks that `qwen/FIX-BASE` is unchanged by KADS. |
| R-5 | Train list files resolve relative to the product checkout. A missing file is read as an empty list, silently. Empty exclude and baseline lists would merge branches that should be held, and count known failures as regressions. | `crates/kads-train/src/train.rs:482-487` (exclude, first, relative to `repo.repo.path`), `:385-387` (baseline), `:985-1000` (missing file → empty). The Python lists live under `qwen/merge/` (area 05 section 6). | Step 0.3 sets absolute paths or copies the files. P-6: a dry run must match the Python candidate list. |
| R-5b | Gate baseline. The Python compares gate results with `merge/gates-last.json`. KADS keeps its gate rows in `kv` (`train.rs:435`) and does not read that file. The first KADS train has no last-good gate baseline. | `train.rs:435`; area 05 section 1, step 17. | Decision D-9. |
| R-6 | Environment. The Python train sets `unset LMMS_PLUGIN_DIR`, offscreen Qt, and the dependency and ccache paths (`merge_train.py:57-59`, `ENV_SH`). KADS code sets none of these (a search of `kads-train`, `kads-job` and `kads-adapters` found none). The workspace's test rules require offscreen Qt and no exported `LMMS_PLUGIN_DIR`. | Area 05 section 1; the zene workspace test notes. | Set the variables in the unit (section 4.1), after the owner confirms the rule. Check the first bar (6.4). |
| R-7 | Terra priority. The example policy prefers Terra work while `signal.terra_exclusive` is set. Its producer is disabled and points at the Python `terra_priority.py`. KADS has no sweep-marker gate, so a train after cutover can promote without the Terra sweeps the Python waited for. The knobs `work_account_feature_downtime` and `claude_feature_ladder_during_terra` are inert in Python (area 05 section 2) and absent in KADS. | `examples/zene/policy.toml:88-99`; `examples/zene/stages.toml:35-43`; area 05 section 2; DESIGN section 6. | Decision D-1 and D-6. |
| R-8 | Disk. `target/` is at its budget (8.3 GB at writing). Run folders and backups have no retention in code. On this machine `rm` only moves files to the trash, so space is not freed until the trash is purged. | `spec/DESIGN.md` section 11; `OPERATIONS.md` section 9. | Prune before the cutover build. Check `df` after the first train. |
| R-9 | Doctor findings do not reach the owner. A bad `doctor` run records a `doctor` event and sends nothing; the digest does not list doctor findings. | `crates/kads-cli/src/supervisor.rs:783-790`; `crates/kads-stages/src/digest.rs` (no doctor reference). | Decision D-5: daily manual check in the parity note until a notice exists (a code change, not in this packet). |
| R-10 | Pushes from Python timers. `zene-train-ci` submits `ci/*` branches, and `zene-train-backup` pushes `ci/train-records`, both on timers, despite the owner's stop. | Area 05 section 3, section 4, pitfall 10. | Step 3 stops both. KADS never pushes (`crates/kads-adapters/tests/no_push.rs`). |
| R-11 | Integration. The Python's focused integration jobs, cohort wait and port queue are not fully built. The KADS train excludes conflicting branches (it does not apply them in an integration worktree). Accepted fixes may wait longer. | TRACEABILITY F-182 (DEFERRED), F-184 (DEFERRED). | Decision D-6. |
| R-12 | Work with no taker. In the shadow run, 51 queued features have no tier and no percentile, and all 2963 queued bugs have no percentile and no tier. Bug lanes are off. | `spec/SHADOW-2026-11-16.md` observations 4 and 5, and the re-run. | Decisions D-2 and D-3. |
| R-13 | Stale STOP files. `STOP-FIX` and `STOP-QA` may remain after the Python's Terra sync. They have no meaning for KADS and can leave the Python loops stopped on a rollback. | Area 05 section 7, pitfall 5. | Pre-flight item 6. |
| R-14 | Personal windows use `assume_ok`, so a stale personal sample does not block. If the source stops updating, the personal account is trusted indefinitely. | `examples/zene/quotas.toml`. | Decision D-4. |
| R-15 | Supervisor concurrency. The design says tokio (DESIGN section 2). The built supervisor uses plain threads. | `crates/kads-cli/src/supervisor.rs:1-10`. | Not a cutover blocker. Record in `spec/DECISIONS.md` (not done here). |
| R-16 | `import-legacy` writes no TOML. DESIGN section 5 says it writes the TOML configs; the code writes only the store. The lanes, accounts and quotas are authored by hand from the examples. | `crates/kads-cli/src/import.rs` (no TOML writes). | Step 0.3 is manual. Record in `spec/DECISIONS.md` (not done here). |
| R-17 | No `kads web` command. DESIGN section 10 names it; the code has no axum module. | `spec/TRACEABILITY.md` method section. | Not needed for cutover. The TUI is the terminal surface. |
| R-18 | Session kills. There is no kill-now command. A hung session needs the owner to signal its process group. | `OPERATIONS.md` section 10. | Owner procedure in R1. |
| R-19 | Python run-folder and log locations are not pinned in the area notes (area 01 section 2.6 says "outside slice"). Phase 1 parity needs them. | `spec/areas/01-dispatcher-core.md` section 2.6. | Owner confirms the locations before phase 1 starts. |
| R-20 | The builder did not read the Python state for this packet. The current `FIX-BASE`, the merge lists and the lane flags were not read (one access attempt was refused; section 9), so their values are left for the owner. | This packet's scope. | Owner fills in the values in steps 0.3 and 0.4. |

### 8.2 Open owner decisions

Each decision blocks the phase named in its row. The default is the state the runbook assumes if no
decision is recorded.

| ID | Decision | Options | Blocks | Default in this runbook |
| --- | --- | --- | --- | --- |
| D-1 | Terra. | (a) keep the Python `terra_priority.py` as a stage producer (keeps `qwen/` alive); (b) disable the `terra-priority` policy; (c) build a producer in KADS. | Phase 0 (doctor exit), R-7. | (b): disable the policy, so the doctor is clean. Accept the loss of the Terra gate. |
| D-2 | Null bug pct. A bug with no pct is ranked 0.50 (DECISIONS D-15), so `haiku-bugs` (`max_pct` 0.35) refuses it. | Rank 0.50 as now, or refuse. | Any bug lane enabled. | No bug lanes enabled. |
| D-3 | Batched legacy units map to Queued (current) or Held. | Queued (unreachable without a tier), or Held (explicit). | Throughput; R-12. | Unchanged (Queued), flagged in the parity note. |
| D-4 | Personal `on_stale`. | `assume_ok` (parity, the example) or `assume_limited` (fail closed). | P4 and R-14. | `assume_ok`. |
| D-5 | Doctor alerts. | Manual daily check in the parity note, or a notice for bad findings (a code change). | Phase 3 checklist; R-9. | Manual daily check. |
| D-6 | Integration. | Accept KADS's exclude-and-report model, or wait for F-182 and F-184. | Phase 3; R-11. | Accept, with a note. |
| D-7 | Units outside the brief's list (section 5). | Stop each, or keep it running. | Step 4. | Keep running, unchanged, and record each decision. |
| D-8 | CI and backup pushes. | Keep the CI policy off (recommended); keep `zene-train-backup` stopped (recommended, it pushes). | Step 3; R-10. | Off, and stopped. |
| D-9 | Gate baseline on the first KADS train. | Seed the baseline from `merge/gates-last.json` (needs a change in KADS), or accept a first train without a baseline. | Phase 3; R-5b. | Accept, with a note. |
| D-10 | Unit resource settings: `TimeoutStopSec`, `MemoryHigh`, `MemoryMax`. | Owner values. | Step 7. | Placeholders in the sample unit. |
| D-11 | Usage probe. | Keep the Python monitor (default), or replace it with a verified `command` probe (DECISIONS D-04). | Step 4; R-2. | Keep the monitor. |
| D-12 | Recording the two deviations (R-15, R-16) in `spec/DECISIONS.md`, and the phase-1 start date. | Owner note. | Phase 1. | Not recorded yet. |

---

## 9. What this packet did not do

- No `kads run`, `kads stop`, `kads reload`, `kads train run` (other than help), `kads import-legacy` or
  `kads init` was run against the owner's state. Only `--help` was run, to capture the command list.
- No `systemctl` command was run. No unit was installed, enabled, disabled, started or stopped.
- No file was written under `~/.config/kads`, under `~/.local/share/zene-bunny-fix`, or in the product trees.
- No git commit or push.
- No Python code was run. The Python state was not read for this packet, with one exception: an attempt to
  list and read `$QWEN/FIX-BASE` and `$QWEN/merge/` was refused by the permission system, and nothing was
  returned. The brief forbids touching that tree, so no further attempt was made. Values that depend on it
  are left for the owner (R-20).
- No model call and no network call.
