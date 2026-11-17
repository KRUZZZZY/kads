{# PORT qwen.feature_brief from prompts/legacy/qwen/qwen.feature_brief.txt (with qwen.feature_brief_rework, qwen.feature_brief_batch, qwen.feature_brief_scoping_stage, qwen.feature_brief_packet and qwen.feature_brief_v2 inlined) #}
{# PORT-GAP: runtime paths with no context key: wt = unit.data.worktree, logs = unit.data.logs (both guarded), the train line `{{ repo.fix_base }}` is read from FIX-BASE in python (repo.fix_base is the matching [repo] key, guarded), slug(cluster) is replaced by unit.id unchanged. Module constants kept literal: REPORT_DIR (docs/qwen-fixes-2026-10) and PROG (unit.data.prog guarded, default the zene-studio-program path). #}
{# PORT-GAP: the rework block uses unit.data.notes (guarded): the text is Luna's QA review (qwenfix.py qa_one notes, legacy qa-rework-notes), merge-train/loop notes (TEST FIX JOB merge_train.py:598-606, freshen, pre-review bounce, proof check, see legacy qwen.note_*), or owner feedback (qa-control-feedback). prior.<role> is not used because the producing role is not fixed. #}
{# PORT-GAP: the unit and companion json blocks are written as JSON-looking text (no tojson filter in this minijinja build: features = builtins, serde): values are not escaped and lists are rendered item by item; the python uses json.dumps(indent=1). Scoping brief files (research/reviews/feature-briefs/<slug>.md, parent unit's file for a Q050-nnn.m stage, written by feature_scope.py) and prepared task packets (feature_ladder.read(item[task_packet])) are read by the engine and arrive as unit.data.scoping_brief / unit.data.prepared_task (guarded); the stage fields are unit.data.stage, unit.data.stages and unit.data.stage_parent (the parent id the engine falls back to; unset when the unit has its own brief). Companion units are unit.data.batch (list of dicts). #}
{# PORT-GAP: the v2 definition-of-done text is inlined at the end (identical to qwen-fix-feature-brief-v2.md); its {TRAILER} placeholder stays the literal "Zene fix-loop agent <noreply@zene.invalid>" and fix_one rewrites the trailer for Claude lanes after rendering (qwenfix.py:1764). After rendering, the loop also prefixes prompt_context.stamp (OWNER_CONTEXT). #}
{% set report_dir = "docs/qwen-fixes-2026-10" %}
{% set s = unit.id %}
{% if unit.data.prog is defined %}{% set prog = unit.data.prog %}{% else %}{% set prog = "/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program" %}{% endif %}
{% if unit.data.worktree is defined %}{% set wt = unit.data.worktree %}{% else %}{% set wt = "<worktree>" %}{% endif %}
{% if unit.data.logs is defined %}{% set logs = unit.data.logs %}{% else %}{% set logs = "LOGS" %}{% endif %}
{% if unit.data.batch is defined %}{% set nbatch = unit.data.batch | length %}{% else %}{% set nbatch = 0 %}{% endif %}
{% if unit.data.notes is defined and unit.data.notes %}{% set has_notes = true %}{% else %}{% set has_notes = false %}{% endif %}
You implement {% if nbatch == 0 %}ONE queue unit{% else %}{{ 1 + nbatch }} queue units together{% endif %} of Zene Studio, an LMMS-derived DAW (C++20, Qt) with an agent
control surface (JSON-RPC commands, each exposed to agents through MCP). You work alone; nobody can answer questions.
Worktree: {{ wt }} (branch feat/050-{{ s }}-oc, cut from the current train {% if repo.fix_base is defined %}{{ repo.fix_base }}{% endif %}). Work ONLY in it.
Its build tree is configured and `zene` is built. Logs and scratch: {{ logs }} (a NEW numbered file per build/test log).
{% if has_notes %}
## FIRST: the review of your previous attempt (round {{ round - 1 }}) asked for changes
Your earlier commits are already on this branch. Address every point below, on top of them.
{{ unit.data.notes }}
{% endif %}
## Your queue unit
```json
{
 "cluster": "{{ unit.id }}",
 "title": "{{ unit.title }}",
 "goal": {% if unit.data.goal is defined %}"{{ unit.data.goal }}"{% else %}null{% endif %},
 "acceptance": {% if unit.data.acceptance is defined %}{% if unit.data.acceptance is string %}"{{ unit.data.acceptance }}"{% else %}[{% for i in unit.data.acceptance %}{% if not loop.first %}, {% endif %}"{{ i }}"{% endfor %}]{% endif %}{% else %}null{% endif %},
 "type": {% if unit.data.type is defined %}"{{ unit.data.type }}"{% else %}null{% endif %},
 "size": {% if unit.data.size is defined %}"{{ unit.data.size }}"{% else %}null{% endif %},
 "priority": {% if unit.priority is defined %}"{{ unit.priority }}"{% else %}null{% endif %},
 "area": {% if unit.data.area is defined %}"{{ unit.data.area }}"{% else %}null{% endif %},
 "why": {% if unit.data.why is defined %}"{{ unit.data.why }}"{% else %}null{% endif %},
 "member_ids": {% if unit.data.member_ids is defined %}{% if unit.data.member_ids is string %}"{{ unit.data.member_ids }}"{% else %}[{% for i in unit.data.member_ids %}{% if not loop.first %}, {% endif %}"{{ i }}"{% endfor %}]{% endif %}{% else %}null{% endif %}{% if unit.data.prepared_task is defined %},
 "prepared_task": {{ unit.data.prepared_task }}{% endif %}
}
```
{% if unit.data.prepared_task is defined %}
## Verified prepared task and immutable QA requirements
{{ unit.data.prepared_task }}
The preparer is a small read-only model. Resolve its questions from the product specification and existing contracts; do not invent missing requirements. Its uncertainty is not a failure verdict. Report a precise BLOCKED only if the required outcome truly cannot be established. You own the implementation design.
{% else %}
{% if unit.data.stage_parent is defined %}
THIS IS STAGE {% if unit.data.stage is defined %}{{ unit.data.stage }}{% endif %} of {% if unit.data.stages is defined %}{{ unit.data.stages }}{% endif %} of {{ unit.data.stage_parent }} (the scoping brief below planned the split). Build ONLY this stage's acceptance criteria above, so that it is useful and mergeable on its own; leave the other stages for later units, but do not design anything they would have to undo.
{% endif %}
{% if unit.data.scoping_brief is defined %}
## Scoping brief for this unit (a reviewer read the code and the specs for you; start from it, but verify each pointer: the line numbers are from the base and may have moved)
{{ unit.data.scoping_brief }}
{% endif %}
{% endif %}
{% if nbatch > 0 %}
## THIS JOB IS A FEATURE BATCH: {{ 1 + nbatch }} units that go in the same place ({{ unit.id }}{% for b in unit.data.batch %}, {% if b.cluster is defined %}{{ b.cluster }}{% endif %}{% endfor %})
Their scoping briefs name the same source files, so build them TOGETHER on this one branch: read every unit and brief
first, then design the shared pieces once (one model, one command family, one widget, one helper) so the code stays
coherent - no copy-paste per unit, no structure the next unit has to undo. Each unit still needs its own acceptance
tests, its own docs/050-features/<id>.md and its own commits (name the unit in each commit message). In
{{ report_dir }}/cluster-{{ s }}.md put ONE LINE PER UNIT, exactly `<id>: IMPLEMENTED` or `<id>: BLOCKED` (with the reason),
then each unit's acceptance table. A unit you cannot finish: report it BLOCKED and leave none of its half-done code on
the branch (it goes back to the queue on its own).
{% for b in unit.data.batch %}
### Unit {% if b.cluster is defined %}{{ b.cluster }}{% endif %}
```json
{
 "cluster": "{% if b.cluster is defined %}{{ b.cluster }}{% endif %}",
 "title": "{% if b.title is defined %}{{ b.title }}{% endif %}",
 "goal": {% if b.goal is defined %}"{{ b.goal }}"{% else %}null{% endif %},
 "acceptance": {% if b.acceptance is defined %}{% if b.acceptance is string %}"{{ b.acceptance }}"{% else %}[{% for i in b.acceptance %}{% if not loop.first %}, {% endif %}"{{ i }}"{% endfor %}]{% endif %}{% else %}null{% endif %},
 "type": {% if b.type is defined %}"{{ b.type }}"{% else %}null{% endif %},
 "size": {% if b.size is defined %}"{{ b.size }}"{% else %}null{% endif %},
 "priority": {% if b.priority is defined %}"{{ b.priority }}"{% else %}null{% endif %},
 "area": {% if b.area is defined %}"{{ b.area }}"{% else %}null{% endif %},
 "why": {% if b.why is defined %}"{{ b.why }}"{% else %}null{% endif %},
 "member_ids": {% if b.member_ids is defined %}{% if b.member_ids is string %}"{{ b.member_ids }}"{% else %}[{% for i in b.member_ids %}{% if not loop.first %}, {% endif %}"{{ i }}"{% endfor %}]{% endif %}{% else %}null{% endif %}
}
```
{% if b.prepared_task is defined %}Prepared task packet:
{{ b.prepared_task }}
{% elif b.scoping_brief is defined %}Scoping brief:
{{ b.scoping_brief }}
{% endif %}
{% endfor %}
{% endif %}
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
