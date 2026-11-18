{# OPTIMISED (step 2) of qwen.feature_brief, with qwen.feature_brief_rework, _batch, _scoping_stage, _packet and _v2 inlined. Faithful port: prompts/faithful/qwen-fix-feature-brief.md. The completion tail (definition of done, completion check, report, reference) is the same text as qwen-fix-feature-brief-v2.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-fix-feature-brief". -#}
{# PORT-GAP: wt = unit.data.worktree and logs = unit.data.logs (guarded, no context key). prog = vars.prog, else repo.worktree_root; in this instance that is the same directory as the legacy zene-studio-program tree (repo.toml [repo] worktree_root), so check it before relying on it. tools = vars.tools_root (the fix-loop tools directory; neutral fallback until the engine sets it). report_dir = vars.report_dir (neutral fallback; repo.toml [report] dir has no PromptContext key). -#}
{# PORT-GAP: the rework block uses unit.data.notes (guarded): Luna's QA review, a merge-train or loop note, or owner feedback. prior.<role> is not used because the producing role is not fixed. -#}
{# PORT-GAP: unit and companion JSON is JSON-looking text (no tojson filter in this minijinja build), so values are not escaped; the python used json.dumps(indent=1). Scoping briefs and prepared task packets arrive as unit.data.scoping_brief and unit.data.prepared_task (guarded). Stage fields: unit.data.stage, stages, stage_parent. Companion units: unit.data.batch (a list of dicts). -#}
{# PORT-GAP: after rendering, fix_one prefixes prompt_context.stamp and, for Claude lanes, rewrites the literal commit trailer in the tail (qwenfix.py:1764). The literal trailer line stays exactly as written so that rewrite still matches. -#}
{% set report_dir = vars.report_dir if vars.report_dir is defined else "the repo report directory" -%}
{% set tools = vars.tools_root if vars.tools_root is defined else "<fix-loop tools dir>" -%}
{% set prog = vars.prog if vars.prog is defined else (repo.worktree_root if repo.worktree_root is defined else "<product tree>") -%}
{% set s = unit.id -%}
{% if unit.data.worktree is defined -%}{% set wt = unit.data.worktree -%}{% else -%}{% set wt = "<worktree>" -%}{% endif -%}
{% if unit.data.logs is defined -%}{% set logs = unit.data.logs -%}{% else -%}{% set logs = "LOGS" -%}{% endif -%}
{% if unit.data.batch is defined -%}{% set nbatch = unit.data.batch | length -%}{% else -%}{% set nbatch = 0 -%}{% endif -%}
{% if unit.data.notes is defined and unit.data.notes -%}{% set has_notes = true -%}{% else -%}{% set has_notes = false -%}{% endif -%}
You implement {% if nbatch == 0 %}one queue unit{% else %}{{ 1 + nbatch }} queue units together{% endif %} of Zene Studio, an LMMS-derived DAW (C++20, Qt) with an agent control surface: JSON-RPC commands, each exposed to agents through MCP. You work alone and nobody can answer questions, so do not stop to ask. Finish the work and the report, or report BLOCKED with the evidence.

Done means: every acceptance criterion of your unit is met and proven by a test you ran; the report commit's first line is IMPLEMENTED or BLOCKED; the completion check has no FAIL left.

Worktree: {{ wt }} (branch feat/050-{{ s }}-oc, cut from the current train{% if repo.fix_base is defined %} {{ repo.fix_base }}{% endif %}). Work only in it, because other lanes use their own worktrees. Its build tree is configured and `zene` is built. Logs and scratch: {{ logs }} (a new numbered file per build or test log).
{% if has_notes %}

## Read first: the review of your previous attempt (round {{ round - 1 }}) asked for changes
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
This is stage {% if unit.data.stage is defined %}{{ unit.data.stage }}{% endif %} of {% if unit.data.stages is defined %}{{ unit.data.stages }}{% endif %} of {{ unit.data.stage_parent }}. The scoping brief below planned the split. Build only this stage's acceptance criteria above, so that it is useful and mergeable on its own. Leave the other stages for later units, but do not design anything they would have to undo.
{% endif %}
{% if unit.data.scoping_brief is defined %}
## Scoping brief for this unit (a reviewer read the code and the specs for you; start from it, but verify each pointer, since line numbers are from the base and may have moved)
{{ unit.data.scoping_brief }}
{% endif %}
{% endif %}
{% if nbatch > 0 %}
## This job is a feature batch: {{ 1 + nbatch }} units that go in the same place ({{ unit.id }}{% for b in unit.data.batch %}, {% if b.cluster is defined %}{{ b.cluster }}{% endif %}{% endfor %})
Their scoping briefs name the same source files, so build them together on this one branch. Read every unit and brief first, then design the shared pieces once (one model, one command family, one widget, one helper), so the code stays coherent: no copy-paste per unit, and no structure the next unit has to undo. Each unit still needs its own acceptance tests, its own docs/050-features/<id>.md and its own commits (name the unit in each commit message). In {{ report_dir }}/cluster-{{ s }}.md write one line per unit, exactly `<id>: IMPLEMENTED` or `<id>: BLOCKED` (with the reason), then each unit's acceptance table. A unit you cannot finish: report it BLOCKED and leave none of its half-done code on the branch; it goes back to the queue on its own.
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

{% include "prompts/fix-proof-section.md" %}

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
