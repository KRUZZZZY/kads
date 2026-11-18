# Resume note: 2026-11-17 evening session (owner: "finish it off, get it working, DeepSeek lanes for testing")

Read after `spec/HANDOVER-2026-11-17.md`. Everything is committed in this repository (`git log`). The Python
pipeline was the live one when this note was first written. **CUTOVER WAS DONE on 2026-11-18 at 00:41 UTC; see
"Live since 2026-11-18" at the end, which overrides anything above that says otherwise.**

## Proved with real DeepSeek V4.1 Flash sessions (OpenCode Go, opencode 2.2.6, no Claude quota)
Trial: `spec/trial/mk-trial.sh` builds `~/kads-trial/{repo,home}` (scratch repo `statkit` with two planted bugs; the
home is `instances/zene` with `repo.toml` replaced, notices to a file, hosted CI off). `submit-median.sh`,
`submit-moving.sh`, `run-until.sh` drive it.
- Lane `deepseek-1`: submit -> worktree -> brief -> jailed session -> submit check -> negative control -> jailed
  review (`deepseek-qa`) -> ACCEPT -> `integrate:waiting`. Passed end to end (fix 2m19s, review 2m04s).
- Lane `duet-deepseek-deepseek` (DeepSeek lead + DeepSeek worker): passed end to end. 7 cycles, 16 calls,
  11.4 min, then checks, review by `deepseek-qa` (ACCEPT-NOTE), `integrate:waiting`.
- Merge train on the trial (`kads train run`): cut `trial/train-1`, merged both accepted branches, ran the bar,
  then FAILED with "bar output rejected: no ctest summary line (exit 0)". The bar judge reads ctest output and the
  trial bar is `python3 -m unittest`, so this is the trial's config, and the judge failing closed is right for
  Zene. The promote step has therefore NOT run for real.
- NOT yet run for real: train promote, a review that sends work back (rework loop), a feature unit
  (`spec/trial/submit-feature.sh` is ready), Claude (haiku-exec) and Codex (luna-exec) adapters, Clef.
- Tests after the last code change: the three tests that encoded the old holder and import rules were updated;
  the full suite was 1409/1412 before that and those three now pass. Clippy `-D warnings` clean. Re-run the
  whole suite once more before cutover.

## Defects the real runs exposed, all fixed (see `git log` for the list per commit)
submitted units written as `precheck`; untiered units refused; OpenCode answers never kept (every review was "no
verdict"); the QA brief missing all its computed values; lane-run sessions unjailed (D-73 `[[provider]].sandbox`,
profile `opencode-session`, OpenCode `--standalone`); a pairing lane gave its duet no context; a driver error
failed the unit for good (D-76); no worktree prepare step (D-74 `[commands] prepare`, `instances/zene/scripts/
prepare-tree.sh`); no session environment (D-75 `[session_env]`); a branch checked out by the Python pipeline
could not be worked (D-77); disabled lanes stranded their units (D-78); import treated batched/claimed units as
ready (52 units would have been restarted).

## The earlier build agents
The 17:03 cron of the previous context restarted the Opus lead and a Haiku worker in this same tree. They were
stopped at about 17:21 (TaskStop on acacb974f9b1a9a05 and a9f4e473e6d75d36c) because two writers on one tree
collided and the work account was at 97% weekly. What they had merged is kept and builds: Y1 Clef adapter
(`kads-adapters/src/clef.rs`, D-80), Y2 sweep gate advisory mode, Terra ranking by filter, `on_stale = "use_last"`
(D-81), Y4 CI on with a push guard (D-82). Their notes: `spec/lane-notes/y1-clef.md`, `y2-relax.md`, `y4-ci.md`.
D-72..D-82 are NOT yet written into `spec/DECISIONS.md`. Y5 (legacy repairs) was killed mid-way; nothing of it
landed (`target/lanes/y5-repairs` is its scratch). Y6 (usage trackers) not started.
`cargo test --workspace`: 1412 passed, 0 failed at 17:26 (before the last two commits; re-run).

## Shadow against the real queue (read-only import into `target/shadow2`)
`kads import-legacy` then `kads plan`: KADS's dispatchable features = the Python ready queue (135) + 6 in-flight
reworks, no extras, none missing. It would start Q050-492 on `deepseek-1` and Q050-498.1 on
`duet-deepseek-deepseek`.

## Before cutover (in order)
1. Finish the trial: duet result, `kads train run` on the trial, one rework round, one feature unit.
2. One real Zene unit in a COPY home with `kads run --once` while the Python fix loop is stopped for that unit
   only is not possible (shared queue). So: a supervised first live cycle IS the cutover. Do CUTOVER.md phase 2
   with `[global] max_concurrent = 1` first, watch one unit through prepare (cmake configure + build of zene in
   a fresh worktree, 20-60 min, several GB), session, checks and review, then raise it.
3. Unverified for Zene: `prepare-tree.sh` has never run; the jail's write list for a cmake build (ccache dir,
   jobserver fifo) is from reading the Python, not from a run; feature brief paths (`vars.tools_root`
   feature_check.py) rely on the Python checkout staying on disk; worktrees are never removed by KADS (disk).
4. Keep running after cutover: `zene-jobserver.service`, `zene-usage-monitor.timer` (KADS quota probes read its
   files), task preparation and Clef ranking (`zene-task-pipeline.service`) which feed the ready queue; KADS does
   not prepare tasks. A periodic `import-legacy` (idempotent) is the bridge for newly prepared tasks; not wired.
5. Git packed-refs: a jailed commit prints `Unable to create .../packed-refs.lock: Read-only file system`; the
   commit succeeds. Ref deletion inside the jail would fail.
6. Event times inside one fix or review use the tick's start time (cosmetic).

## Overnight plan (owner, 2026-11-17 ~17:45: "resume at midnight, leave me at least 50% of the five-hour window at 09:00, get kads working, build anything you need")
Usage rule: all Claude work stops by 04:00 local (a five-hour window that starts at midnight ends at 05:00, so
nothing after 04:00 can land in the window that covers 09:00); stop earlier if the five-hour figure passes 60%.
No Claude subagents. DeepSeek sessions are free to use. A session timer fires at 00:05 on 2026-11-18; it is
lost if the Claude session ends, in which case start from this section by hand.
Order of work:
1. `ListAgents`; stop stale builders. `cargo test --workspace` and clippy on the committed tree.
2. Trial: make the bar judge accept a configurable summary (or give the trial a ctest-shaped bar) so promote
   runs for real; run `submit-feature.sh`; force one rework round (plant a reviewer rejection or a failing check).
3. Zene prepare: run `instances/zene/scripts/prepare-tree.sh` by hand on one fresh worktree of the fix base
   (check free disk first, >100 GB); fix what breaks; then one jailed build inside the `opencode-session` profile.
4. Bridge for new tasks: a schedule job that runs `import-legacy` (idempotent) so newly prepared tasks appear.
5. Worktree cleanup after integrate (disk), and the packed-refs lock in the jail.
6. Only if 1-5 pass: cutover per `spec/CUTOVER.md` phase 2 with `[global] max_concurrent = 1`, DeepSeek lanes
   only, train job left off, CI as the instance has it; watch one unit through prepare, session, checks, review.
   If the first unit does not get through, roll back (unmask and start the Python units) and write down why.
7. Commit, update this note, one `notify-me` line.

## Live since 2026-11-18 00:41 UTC (owner 2026-11-18: "disable the Python train, focus purely on the Rust rewrite, have it running on Zene asap")
- `spec/cutover.sh` ran (log `~/.local/share/kads/cutover-20261118T004022Z.log`). KADS runs as the user unit
  `kads-zene.service` (`~/.local/bin/kads`, release build) on the home `~/.config/kads/zene`. Rollback:
  `spec/rollback.sh` (moves the home aside, restarts the Python loops; nothing is deleted).
- Python units stopped and disabled: zene-fix, zene-qa, and the timers autopilot, digest, daily-review,
  merge-train, train-watch, train-ci, train-backup, worker-views, control-snapshot, reset-reserve. Kept running:
  zene-jobserver, zene-usage-monitor.timer, zene-task-pipeline, zene-triage, zene-t3.
- Live settings that differ from `instances/zene`: `[global] max_concurrent = 1`; schedule job `merge-train` has
  `enabled = false`. Raise the first and remove the second once a live unit has gone through fix and review.
- DeepSeek is blocked 01:00-04:00 and 06:00-10:00 UTC on weekdays with a 45 min lead (the owner's peak-price rule,
  `providers.toml` `[[model.block]]`), so the first live session starts at 04:00 UTC. `kads why` says so.
- Proved before cutover, all with real DeepSeek sessions: trial train promote; a trial feature unit through
  duet, code review and feature verification; on the REAL Zene repo in an isolated home (`~/kads-zene-test`,
  `spec/trial/mk-zene-test.sh`): prepare (cmake configure + build), a 20 min jailed session with real builds and
  ctest, submit check, negative control, code review ACCEPT-NOTE.
- Fixed on the way: fixes kept branching from the configured base after a promotion (D-83); `import-new` bridge
  job for newly prepared tasks, every 10 min (D-84); merged units' KADS worktrees are removed (D-85); the jail
  denied git's `packed-refs.lock` and the ccache temp dir; a relative `--home` broke the jail's binds.
- Still not run for real: a review that sends work back (rework round); a real Zene train (dry run on the real
  state: would merge 2, 38 conflicts among the first 40 accepted branches); Claude and Codex adapters (their
  lanes are off); Clef adapter against the live endpoint; hosted CI push (on in the instance, never exercised).
- Left on disk from testing: branch `feat/050-feature-20261118000418-14fa-oc` and worktree
  `kads-feature-20261118000418-14fa` in the product checkout (the smoke unit; safe to remove), `~/kads-trial`,
  `~/kads-zene-test`.

## Live checks 2026-11-18 04:03 and 04:27 UTC

- 04:00 the peak block ended. `deepseek-1` ran a diagnostic on Q050-492 (approved, checkpoint 224, 6 min), then
  started the fix session at 04:06:51. The duet lane started Q050-498.1 (04:06:34) and Q050-401 (04:07:07).
  At 04:27 all three sessions were still running; nothing has reached checks or review yet, nothing is held.
- Fault found and fixed: a diagnostic on a pairing lane failed with "no unit context" (04:00:21). Commit `7cc649b`
  makes a read-only request run the lead alone. The binary is installed at `~/.local/bin/kads` but the service has
  NOT been restarted (it would kill three live sessions). Restart when no session is running.
- Open fault, not fixed: three fix sessions run although `[global] max_concurrent` is 1. Sessions seem not to count
  against the cap between dispatch and `session_start` (the prepare build). Look at `kads-dispatch` cap counting.
- `max_concurrent` left at 1 and the merge-train job left off: no live accept yet.
- Hosted CI: `ci/m0-train-35` build failed; KADS does not resubmit the same sha.

## 2026-11-18 morning and midday

- First live accepts: Q050-401 (04:53 UTC) and Q050-492 (05:11 UTC), both features, fix through review and
  feature verification. Q050-498.1 committed at 06:20 and went to review.
- 09:12 UTC: service restarted onto the duet diagnostic fix; `max_concurrent` raised to 3. Train job still off.
- D-86 built: `kads prove`, the flow language (`spec/FLOWS.md`, `examples/flows/terra-train.toml`), flows.toml
  proved at config load, live config proved by `kads prove` and `kads doctor`. Flows do not drive the supervisor.
- `sweep` job added (off; `[sweep_gate].commands` empty; gate still advisory).
- Concurrency cap fault fixed: a dispatched session held no slot until its session record was written, after the
  prepare build, so each tick started another (7 running with cap 3). The supervisor now counts dispatched
  sessions from dispatch on. Binary installed at `~/.local/bin/kads`; the service has NOT been restarted (sessions
  were running). Restart when idle: `systemctl --user restart kads-zene.service`.
- Open: enable the merge train (`kads prove` reports accepted work stuck at integrate); first live rework round;
  failed hosted build of `ci/m0-train-35`; Claude, Codex and Clef lanes unverified.

## 2026-11-18 afternoon: the owner's full list, built in four streams and merged

Owner's list (2026-11-18): Sol watching train and CI and repairing them, with its repairs reviewed; duets
Opus+Haiku, Opus+DeepSeek, Opus+GLM 5.3, DeepSeek+Haiku, GLM+GLM; any agent in any harness, interchangeable;
automatic pickup; Clef rank and dedupe on intake; Luna reviews; code sweeps; Terra UI sweep after a train;
automatic train; hosted CI on each train with failures reviewed then fixed; one queue; agents view; usage and
machine tracking; fail safe.

- Merged on master (1,560 tests pass, clippy clean): `stream/intake` (D-88..D-92), `stream/observe`,
  `stream/train`, `stream/harness`. Each stream's report is summarised in the session transcript; the
  worktrees are `~/kads-wt/{intake,observe,train,harness}` and the trial homes `~/kads-trials/*`.
- Queue review: 410 units parked as cut or duplicate (`spec/queue-review-2026-11-18.jsonl`).
- Deployed 12:13 UTC: binary and config installed on the live home (backup in
  `~/.local/share/kads/deploy-20261118T121240Z`, with the old binary and a store backup). Live choices:
  `max_concurrent = 3`; `[queue] mode = "single"`; merge-train job on; clef-pass on; lanes on: the five
  `duet-any-*`, `glm-1`, `luna-qa`, plus the stream/train lanes; `clef` lane off; patrol and terra-sweep
  jobs off; `[repair] enabled = false`; `luna-fix-off` still on; sweep gate advisory.
- `kads lane test` passed live for deepseek-1, glm-1, luna-qa, train-sol (after the sol-repair jail fix),
  duet-any-glm-glm, duet-any-opus-deepseek.
- 12:14 UTC: `kads stop` sent to the old supervisor; a background watcher starts the service when it exits.
- Not done: the new systemd unit (Type=notify, watchdog) from `spec/cutover.sh` is not installed; KADS does
  not pin the build after a promotion (the Terra sweep preflight waits for it); `[[budget]]` for OpenCode Go
  needs the real balance and prices; a model rests for every lane after one refused session; Codex web
  search still on; Opus+Haiku never ran as a full duet; no real Zene train yet.

## 2026-11-18 evening

- Merged and installed: stream/rest (D-93, D-94), stream/panel, stream/bands (D-95), stream/prompts
  (spec/STRUCTURE.md), stream/drive (D-97). 1,639 tests pass, clippy clean. Live config updated; flows.toml
  installed with `drive = "shadow"`.
- Owner decisions today: research is pulled by Haiku agents, coding by Opus or Sonnet agents; GLM off; no solo
  lanes; five band duet lanes (top Opus lead, medium Sonnet lead, bottom DeepSeek lead with Haiku high);
  Haiku xhigh elsewhere; KADS paused by pause window `owner-pause-2026-11-18` until 23:59 London.
- Panel: KADS widget at the left end of the top panel; the old Zene Status widget removed from the panel.
- A `kads stop` was sent at about 14:35 UTC; a watcher in the Claude session starts the service when the old
  supervisor exits. If that session is gone: `systemctl --user start kads-zene.service`.
- To watch after midnight: first real sessions on the band lanes (none has run a real unit); shadow
  disagreements (`kads flow status`; the flow does not describe bands yet); the proof check's ui_globs
  (`src/gui/**`) bouncing GUI fixes; the prevention job filing units; duet prompts not yet reworded.
