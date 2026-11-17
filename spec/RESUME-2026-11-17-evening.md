# Resume note: 2026-11-17 evening session (owner: "finish it off, get it working, DeepSeek lanes for testing")

Read after `spec/HANDOVER-2026-11-17.md`. This session ran the first real model sessions under KADS. State is in git
(`git log` in this directory; the first commit is the tree as it was at the pause).

## What was proved with real sessions (trial, scratch repo, no Claude quota)
- Trial: `spec/trial/mk-trial.sh` builds `~/kads-trial/{repo,home}` (statkit, two planted bugs; the home is
  `instances/zene` with only `repo.toml` replaced). `spec/trial/submit-median.sh`, `submit-moving.sh`,
  `run-until.sh` drive it.
- A real DeepSeek V4.1 Flash session (OpenCode Go, opencode 2.2.6) fixed the median bug through lane `deepseek-1`:
  worktree, brief, session, submit check, negative control, in-qa (52 s).
- The real review ran but its verdict was not read. Fixed since; re-run in progress when this note was written.

## Defects found by the real run and fixed
1. A unit from `kads submit` was written with status `precheck` (first status of the `fix:waiting` group in map
   order) and no lane took it. `StatusMap::status_for` now prefers the plain status of a group.
2. An untiered unit was refused by every lane. `any_tier` lanes now take untiered units.
3. The OpenCode adapter never kept the model's answer, so every review was "no parsable verdict". It now keeps the
   text of the last message.
4. The ported QA brief got none of its computed values (fixer label, fixer verdict, branch base, range text,
   review kind, fix brief path, report dir). The engine now supplies them; the templates read them.
5. Built-in fix and review sessions ran with NO jail (the reviewer wrote into the worktree). New key
   `[[provider]].sandbox` (D-73) wraps every lane-run session of a provider in a bwrap profile;
   `opencode-session` profile added; OpenCode runs `--standalone` so its tools are inside the jail.

## Instance changes (owner decisions of 2026-11-17)
- DeepSeek lanes added and enabled: `deepseek-1`, `duet-deepseek-deepseek` (pairing `deepseek-deepseek`),
  `deepseek-qa`. The five Claude duet lanes and `luna-qa` are disabled for the test period.
- `[sweep_gate] enabled = false` (Terra is a ranking term only). `[[pace]]` and the codex weekly probe removed.

## Known gaps still open (in priority order)
1. No worktree prepare step: the Python `prepare_tree` configures cmake and builds `zene` before a session
   (`qwen/qwenfix.py:1119`). KADS only runs `git worktree add`. Needs `[commands] prepare` + a Zene script.
2. The trial home sends real notifications (`[notify] command = notify-me`) and its `ci` task touched the real
   `zene-ci-submit` path. mk-trial must blank both.
3. Duet (DeepSeek + DeepSeek) not yet run for real. Rework loop, accept, train not yet run for real.
4. Event timestamps inside one fix use the tick's start time (cosmetic).
5. Phase Y items not started: Clef adapter, CI on, legacy repairs rebase, usage tracker evaluation, cutover.
6. `cargo test --workspace` after these changes: one stale assertion fixed; re-run needed.
