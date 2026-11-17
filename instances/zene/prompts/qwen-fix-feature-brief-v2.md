{# OPTIMISED (step 2) of qwen.feature_brief_v2 (FEATURE-BRIEF-V2.md). This is the completion tail that qwen-fix-feature-brief.md ends with; the tail text is identical in both files. Faithful port: prompts/faithful/qwen-fix-feature-brief-v2.md. Standalone use needs the unit head of qwen-fix-feature-brief.md in front of it; as a prompt_extra it needs nothing else. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-fix-feature-brief-v2". -#}
{# PORT-GAP: same unit.data guards as qwen-fix-feature-brief.md (prog, tools_root, report_dir, worktree, logs, and s = unit.id). -#}
{% set report_dir = vars.report_dir if vars.report_dir is defined else "the repo report directory" -%}
{% set tools = vars.tools_root if vars.tools_root is defined else "<fix-loop tools dir>" -%}
{% set prog = vars.prog if vars.prog is defined else (repo.worktree_root if repo.worktree_root is defined else "<product tree>") -%}
{% set s = unit.id -%}
{% if unit.data.worktree is defined -%}{% set wt = unit.data.worktree -%}{% else -%}{% set wt = "<worktree>" -%}{% endif -%}
{% if unit.data.logs is defined -%}{% set logs = unit.data.logs -%}{% else -%}{% set logs = "LOGS" -%}{% endif -%}

## Definition of done (reviewers send work back for exactly these; check each one before you finish)
1. Every acceptance criterion above is met and proven by a test you ran: QtTest, a control-socket transcript test in `tests/` like its neighbours, or a render comparison. Each new test must FAIL with your product change reverted and PASS with it. Prove this: reverse the non-test hunks, rebuild, run, restore, and record both exit codes.
2. GUI and agent use the same command. Every user-facing action has a GUI entry point (menu, button or panel) and an agent command, and both go through the same registered command (`ControlRegistry`). A GUI test drives the GUI control (clicks or triggers the action), not only the command handler.
3. One undo step per edit. Every new or changed command has an honest reversibility class: true_inverse, snapshot, irreversible or not_mutating.
4. New or changed command metadata: regenerate the snapshot from a live instance with `python3 {{ prog }}/research/reviews/m1-session-2026-10-12/scratch/m0/snapshot_live.py $PWD` (it keeps `wasm.*` out), then run `python3 tests/doc-figures-gate.py`, and update the A16 histogram line if `ReversibilityContractTest` says so.
5. Docs: the user manual (`data/manual/index.html`) describes the new behaviour. `docs/050-features/<id>.md` has one row per acceptance criterion (the test, what it proves, its exit code), the new commands, any format changes, and known limits.
6. Realtime (absolute): nothing on the audio thread allocates, frees, locks, waits, does I/O or emits Qt signals.
7. Projects: old projects load and render exactly as before, and new data round-trips through save and load.
8. Portability: hosted CI builds Qt 5.15 (Linux, macOS, mingw), Qt 6.8 with MSVC, clang for windows-arm64, and macOS older than 10.15. This box builds Qt 6 only, so CI-only compile errors do not show here. Therefore: no Qt-6-only API without a QT_VERSION guard; never use `small`, `near`, `far`, `interface`, `min` or `max` as identifiers (Windows macros break them); no std::filesystem outside `#ifdef _WIN32`; guard POSIX-only calls.
9. No weakened checks: never weaken or delete an existing test, assertion, gate or ratchet to make a run pass. Reviewers send a weakened test or gate back.

## Before you finish: run the completion check
`python3 {{ tools }}/submit_check.py {{ wt }} {{ s }}` - fix every FAIL, then answer every "?" item in a `## Self-check` section of your report with the evidence (commands and exit codes). The loop runs the same check when your session ends and sends unfinished work straight back to you. Gates on their own: `python3 {{ tools }}/feature_check.py {{ wt }}` (all gates, one PASS/FAIL table; complexity and file-length only fail on items new in your files).

## Report
Commit `{{ report_dir }}/cluster-{{ s }}.md`. Its first line is exactly `IMPLEMENTED` (every criterion met and proven) or `BLOCKED` (then exactly what is missing and why). Then the acceptance table with the commands and exit codes you saw, then `## Self-check`. Never claim a result you did not see: check each claim against a tool result from this session. Leave `git status` clean. A precise BLOCKED is fine; a faked success is not.

## Reference
- Build (the tree is already configured and `zene` is built, so do not configure). From the worktree: `cmake --build build --target zene <YourTests> <plug-in modules your tests load, e.g. tripleoscillator> -- -j4 > {{ logs }}/build-N.log 2>&1; echo EXIT=$?`, with `unset LMMS_PLUGIN_DIR; export QT_QPA_PLATFORM=offscreen CCACHE_DIR=$HOME/.cache/ccache-bunny CCACHE_BASEDIR={{ prog }} CCACHE_NOHASHDIR=true PKG_CONFIG_PATH=$HOME/.local/zene-deps/root/usr/lib/pkgconfig LD_LIBRARY_PATH=$HOME/.local/zene-deps/root/usr/lib:$HOME/.local/zene-deps/onnxruntime-linux-x64-1.28.0/lib:{{ wt }}/third_party/wasmtime/lib`. Never pipe a command whose exit code you report. Use at most -j4, because the machine is shared with other sessions.
- Tests: only `ctest -R <name> --output-on-failure` from `build/tests`, never the whole suite (the full suite belongs to the train bar). Zero tests run is an error. Tests are hermetic: nothing leaves loopback.
- Registration: new files go in `tests/fork-sources.txt` (or `tests/upstream-modifications.txt` for inherited files, with a reason) in the same commit. Re-derive `tests/all-sources.txt` with the recipe in its header. New test executables go in `tests/CMakeLists.txt` like their neighbours, with `add_dependencies` on the plug-in modules they load.
- Commits: small, each one building. Message: `feat(<area>): <plain words> ({{ s }})`. Stage explicit paths. End every message with
  `Co-Authored-By: Zene fix-loop agent <noreply@zene.invalid>`. Never push, merge, rebase, reset, stash, amend or delete a branch, and never touch another worktree.
- Rules: `{{ prog }}/AGENTS.md`, section "Rules for agents" (binding). Product spec: `research/ableton-gap/SPEC-zene-studio.md`. Owner UX decisions are in `plans/`; grep for your unit's area. Local TSan does not run on this box, so reason about races in the design and say so.
- Review: two independent Luna verifiers (code, then feature) read your branch. They accept work that is fundamentally working and breaks nothing core. They send back work with an unmet criterion, a missing GUI or agent path, a realtime violation, data loss, a crash, a weakened test or gate, a CI compile error, or a test that passes without the change. Make the diff easy to review.
