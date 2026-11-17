{# PORT qwen.feature_brief_v2 from prompts/legacy/qwen/qwen.feature_brief_v2.txt #}
{# PORT-GAP: {PROG} is the module constant PROG (the zene-studio-program tree; repo.path is the nearest context key but is not guaranteed to be that tree), kept as unit.data.prog guarded with the literal path as default. {WT} = unit.data.worktree and {LOGS} = unit.data.logs (the run logs directory), both guarded, no context key. {ID} = unit.id. #}
{# PORT-GAP: {TRAILER} stays the literal text "Zene fix-loop agent <noreply@zene.invalid>" exactly as python replaces it; fix_one later rewrites the whole `Co-Authored-By: ...` trailer for Claude lanes (qwenfix.py:1764), a text transform of the rendered brief that the template cannot do. The Python also needs the placeholders in this static file to be single-brace; they were converted here with the same mapping. #}
{# PORT-GAP: the commands in the Reference section (snapshot_live.py, submit_check.py, feature_check.py under ~/.local/share/zene-bunny-fix/qwen/, CCACHE_DIR=$HOME/.cache/ccache-bunny, ...) are kept literal; they are program/pipeline paths, not context keys. #}
{# PORT-GAP: an identical copy of this text is inlined at the end of qwen-fix-feature-brief.md (generated from the same source); the role prompt list is for variants, not concatenation, so the feature brief must carry it. Step 2 should keep one copy. #}
{% if unit.data.prog is defined %}{% set prog = unit.data.prog %}{% else %}{% set prog = "/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program" %}{% endif %}
{% if unit.data.worktree is defined %}{% set wt = unit.data.worktree %}{% else %}{% set wt = "<worktree>" %}{% endif %}
{% if unit.data.logs is defined %}{% set logs = unit.data.logs %}{% else %}{% set logs = "LOGS" %}{% endif %}
## Definition of done (reviewers send work back for exactly these; check each before you finish)
1. **Every acceptance criterion** above is met and proven by a test you ran (QtTest, a control-socket transcript test in
   `tests/` like its neighbours, or a render comparison). Each new test FAILS with your product change reverted and
   PASSES with it - prove it (reverse the non-test hunks, rebuild, run, restore) and record both exit codes.
2. **GUI and agent, the same command.** Every user-facing action has a GUI entry point (menu, button, panel) AND an agent
   command, both going through the same registered command (`ControlRegistry`). A GUI test actually drives the GUI
   control (click / trigger the action), not only the command handler.
3. **One undo step per edit**, and every new or changed command has an honest reversibility class
   (true_inverse / snapshot / irreversible / not_mutating).
4. **New or changed command metadata:** regenerate the snapshot from a live instance
   (`python3 {{ prog }}/research/reviews/m1-session-2026-10-12/scratch/m0/snapshot_live.py $PWD`; it keeps `wasm.*` out),
   then `python3 tests/doc-figures-gate.py`, and update the A16 histogram line if `ReversibilityContractTest` says so.
5. **Docs:** the user manual (`data/manual/index.html`) describes the new behaviour; `docs/050-features/<id>.md` has one
   row per acceptance criterion (test, what it proves, exit code), new commands, format changes, known limits.
6. **Realtime (absolute):** nothing on the audio thread allocates, frees, locks, waits, does I/O or emits Qt signals.
7. **Projects:** old projects load and render exactly as before; new data round-trips through save/load.
8. **Portability:** hosted CI builds Qt 5.15 (Linux/macOS/mingw), Qt 6.8 + MSVC, clang windows-arm64, macOS < 10.15: no
   Qt-6-only API without a QT_VERSION guard, never `small`/`near`/`far`/`interface`/`min`/`max` as identifiers, no
   std::filesystem outside `#ifdef _WIN32`, guard POSIX-only calls.

## Before you finish: run the completion check
`python3 ~/.local/share/zene-bunny-fix/qwen/submit_check.py {{ wt }} {{ unit.id }}` - fix every FAIL, then answer every "?" item in a
`## Self-check` section of your report with the evidence (commands and exit codes). The loop runs the same check when
your session ends and sends unfinished work straight back to you. Gates on their own:
`python3 ~/.local/share/zene-bunny-fix/qwen/feature_check.py {{ wt }}` (all gates, one PASS/FAIL table; complexity and
file-length only fail on items new in your files).

## Report
Commit `docs/qwen-fixes-2026-10/cluster-{{ unit.id }}.md`: first line exactly `IMPLEMENTED` (every criterion met and proven) or
`BLOCKED` (then exactly what is missing and why); then the acceptance table with the commands and exit codes you saw;
then `## Self-check`. Never claim a result you did not see. Leave `git status` clean. A precise BLOCKED is fine; a
faked success is not.

## Reference
- **Build** (the tree is already configured and `zene` built; do not configure): from the worktree,
  `cmake --build build --target zene <YourTests> <plug-in modules your tests load, e.g. tripleoscillator> -- -j4 > {{ logs }}/build-N.log 2>&1; echo EXIT=$?`
  with `unset LMMS_PLUGIN_DIR; export QT_QPA_PLATFORM=offscreen CCACHE_DIR=$HOME/.cache/ccache-bunny CCACHE_BASEDIR={{ prog }} CCACHE_NOHASHDIR=true PKG_CONFIG_PATH=$HOME/.local/zene-deps/root/usr/lib/pkgconfig LD_LIBRARY_PATH=$HOME/.local/zene-deps/root/usr/lib:$HOME/.local/zene-deps/onnxruntime-linux-x64-1.28.0/lib:{{ wt }}/third_party/wasmtime/lib`.
  Never pipe a command whose exit code you report. At most -j4 (the 30 GB box runs other sessions).
- **Tests:** only `ctest -R <name> --output-on-failure` from `build/tests`, never the whole suite; 0 tests run is an error.
  Tests are hermetic: nothing leaves loopback.
- **Registration:** new files in `tests/fork-sources.txt` (or `tests/upstream-modifications.txt` for inherited files,
  with a reason) in the same commit; re-derive `tests/all-sources.txt` with the recipe in its header; new test
  executables in `tests/CMakeLists.txt` like their neighbours, with `add_dependencies` on plug-in modules they load.
- **Commits:** small, each building; `feat(<area>): <plain words> ({{ unit.id }})`; stage explicit paths; end every message with
  `Co-Authored-By: Zene fix-loop agent <noreply@zene.invalid>`. Never push, merge, rebase, reset, stash, amend or delete a branch; never touch another
  worktree.
- **Rules:** `{{ prog }}/AGENTS.md` "Rules for agents" (binding); product spec `research/ableton-gap/SPEC-zene-studio.md`;
  owner UX decisions in `plans/` (grep the unit's area). Local TSan does not run on this box: reason about races in the
  design and say so.
- **Review:** two independent Luna verifiers (code, then feature) read your branch. They accept work that is
  fundamentally working and breaks nothing core; they send it back for an unmet criterion, a missing GUI or agent path,
  a realtime violation, data loss, a crash, a weakened test or gate, a CI compile error, or a test that passes without
  the change. Make the diff easy to review.
