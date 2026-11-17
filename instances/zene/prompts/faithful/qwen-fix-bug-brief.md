{# PORT qwen.fix_brief from prompts/legacy/qwen/qwen.fix_brief.txt #}
{# FRAGMENTS INLINED HERE (own legacy files, no separate port): qwen.fix_brief_rework (the FIRST block for a QA rework), qwen.fix_brief_integration, qwen.fix_brief_job_notes (the FIRST block for a merge-train PORT JOB / TEST FIX JOB), qwen.fix_brief_batch_head and qwen.fix_brief_batch_body (the batch block and its per-bug lines), qwen.fix_brief_scoping and qwen.fix_brief_task_packet (the scoping brief and the verified task packet sections). Each is in its own legacy file under prompts/legacy/qwen/. #}
{# PORT-GAP: runtime paths with no context key. wt = unit.data.worktree (guarded, python has no default); logs = unit.data.logs (guarded; python's own default is the string LOGS); branch = unit.data.branch (guarded; python default is bugs/qwen-<slug of cluster>, or `git symbolic-ref HEAD` of the worktree for an integration job). slug() replaces every character outside A-Za-z0-9_.- by '-': the port uses unit.id unchanged. #}
{# PORT-GAP: module constants with no context key, kept literal: ROOT (qwen/ directory with feature_check.py and submit_check.py) and REPORT_DIR (docs/qwen-fixes-2026-10; repo.toml [report].dir is the nearest key but `repo` is only the [repo] section). #}
{# PORT-GAP: unit.data.* fields below are queue-item fields (batch, root_cause, resolved_path, file, line, text, clef_tier, difficulty, members, report_evidence, task_packet) and are all guarded. json.dumps() output cannot be reproduced: the minijinja build has no tojson filter (features = builtins, serde), so the finding is written as a JSON-looking block without escaping and in a fixed key order; the Python dumps compact(item), and for a batch companion the whole item (the port prints only cluster, title, file, line, text, clef_tier, difficulty). The KADS side would need the json feature or a pre-rendered unit.data.finding_json. #}
{# PORT-GAP: where_to_start(item, wt) (a +-30 line code excerpt of the finding's file from the current tree plus the ctest names that cover it) and the scoping brief file research/reviews/bug-briefs/<slug>.md (feature_scope.py, read-only Luna) are dynamic data blocks made by the engine; they come in as unit.data.where_to_start and unit.data.scoping_brief (guarded). The prepared task packet (feature_ladder.read(item[task_packet])) comes in as unit.data.prepared_task (printed as the value's own text, not json.dumps indent=1). #}
{# PORT-GAP: the rework block is chosen in python from three cases (integration job, merge-train PORT JOB / TEST FIX JOB notes, review notes). The context has no flag for them: unit.data.integration (guarded) selects the first, a notes text starting with 'PORT JOB' or 'TEST FIX JOB' the second, anything else the third. unit.data.notes is the notes text: it is Luna's QA rework text (qwenfix.py:3048-3049 qa-rework-notes), the merge-train TEST FIX JOB text (merge_train.py:598-606), the integration-job text (integration_jobs.py:44-54), or a loop note (escalation, freshen, pre-review bounce, proof check, no-commit retry); prior.<role> is not used because the producing role is not fixed. #}
{# PORT-GAP: the RULES block is hand-written condensed text, not an injected rules file, so it stays literal here (not {{ rules }}). Verbatim copy: legacy/qwen/qwen.rules.txt. #}
{# PORT-GAP: adaptive.feedback() reads ~/.local/share/strata-monitor/tuning.json live (adaptive.settings(): lesson_categories = at most 5 of the LESSONS keys, evidence_level 0-2). The context has no key for it, so the two values are read from unit.data.lesson_categories and unit.data.evidence_level (guarded, default none/0); the KADS side would need to copy them from the tuning file (or a [rules]-like file) into the unit data before render. The LESSONS dict is the module constant adaptive.LESSONS, kept literal. Python emits nothing when there are no lines. #}
{# PORT-GAP: after rendering, the loop still prefixes prompt_context.stamp (OWNER_CONTEXT, see agents/ owner-context port if any) and, for Claude lanes, rewrites the commit trailer (qwenfix.py:1764). Neither is part of this template. #}
{% set root = "/home/kruzzzzy/.local/share/zene-bunny-fix/qwen" %}
{% set report_dir = "docs/qwen-fixes-2026-10" %}
{% set s = unit.id %}
{% if unit.data.worktree is defined %}{% set wt = unit.data.worktree %}{% else %}{% set wt = "<worktree>" %}{% endif %}
{% if unit.data.logs is defined %}{% set logs = unit.data.logs %}{% else %}{% set logs = "LOGS" %}{% endif %}
{% if unit.data.branch is defined %}{% set branch = unit.data.branch %}{% else %}{% set branch = "bugs/qwen-" ~ unit.id %}{% endif %}
{% if unit.data.batch is defined %}{% set nbatch = unit.data.batch | length %}{% else %}{% set nbatch = 0 %}{% endif %}
{% if unit.data.notes is defined and unit.data.notes %}{% set has_notes = true %}{% else %}{% set has_notes = false %}{% endif %}
You are fixing {% if nbatch == 0 %}ONE bug{% else %}{{ 1 + nbatch }} bugs{% endif %} in Zene Studio (C++20 / Qt DAW, LMMS fork). You work alone.
Worktree: {{ wt }}  (branch {{ branch }}). Work ONLY inside it. Its build tree {{ wt }}/build is configured and `zene` is built.
LOG FOLDER: {{ logs }}   (write every build/test log here as a NEW numbered file; search it with fff grep)
{% if unit.data.integration is defined and unit.data.integration %}
## FIRST: accepted-patch integration on the pinned target
This is a new target checkout with the accepted source patch applied. It is not
a QA rejection of that source, and earlier source commits need not be ancestors
of this checkout. Use the exact source/target pins below and resolve their conflicts.
{% if has_notes %}{{ unit.data.notes }}{% endif %}
{% elif has_notes and (unit.data.notes[:8] == "PORT JOB" or unit.data.notes[:12] == "TEST FIX JOB") %}
## FIRST: what this job is (filed by the merge train - read it before the finding below)
{{ unit.data.notes }}
{% elif has_notes %}
## FIRST: Luna's QA review of your previous attempt (round {{ round - 1 }}) asked for changes
Your earlier commits are already on this branch. Address every point below, on top of them.
{{ unit.data.notes }}
{% endif %}
## The finding (from Luna's patrol; historical line numbers)
```json
{
 "cluster": "{{ unit.id }}",
 "title": "{{ unit.title }}"{% if unit.data.file is defined %},
 "file": "{{ unit.data.file }}"{% endif %}{% if unit.data.line is defined %},
 "line": "{{ unit.data.line }}"{% endif %}{% if unit.data.text is defined %},
 "text": "{{ unit.data.text }}"{% endif %}{% if unit.data.clef_tier is defined %},
 "clef_tier": "{{ unit.data.clef_tier }}"{% endif %}{% if unit.data.difficulty is defined %},
 "difficulty": "{{ unit.data.difficulty }}"{% endif %}{% if unit.data.members is defined and unit.data.members | length > 1 %},
 "reported_times": {{ unit.data.members | length }}{% endif %}{% if unit.data.report_evidence is defined and unit.data.report_evidence | length > 0 %},
 "earlier_attempts": [{% for ev in unit.data.report_evidence[:2] %}{% if not loop.first %}, {% endif %}{"verdict": "{% if ev.verdict is defined %}{{ ev.verdict }}{% endif %}", "note": "{% if ev.text is defined %}{{ ev.text[:600] }}{% endif %}"}{% endfor %}]{% endif %}{% if unit.data.prepared_task is defined %},
 "prepared_task": {{ unit.data.prepared_task }}{% endif %}
}
```
{% if nbatch > 0 %}
{% if unit.data.root_cause is defined and unit.data.root_cause %}
## THIS JOB IS A ROOT-CAUSE GROUP ({{ unit.data.root_cause }}): {{ 1 + nbatch }} bugs that likely share ONE underlying cause
An independent judge (Clef, measured ~80 % precise) found these reports probably come from one shared defect - one
function, helper, data structure or duplicated piece of logic. FIRST find that shared cause and fix it ONCE, in the
place all of them go through (a shared helper is better than {{ 1 + nbatch }} local patches). A member that turns out NOT to
share it: fix it separately here if it is small, otherwise report it NEEDS-CONTEXT (it goes back to the queue).
{% else %}
## THIS JOB IS A SAME-FILE BATCH: {{ 1 + nbatch }} bugs in {% if unit.data.resolved_path is defined and unit.data.resolved_path %}{{ unit.data.resolved_path }}{% elif unit.data.file is defined %}{{ unit.data.file }}{% endif %}
{% endif %}
Fix every bug below in this one tree and build (the first is "The finding" further down). Treat each on its own:
its own decision (REAL / ALREADY-FIXED / FALSE-POSITIVE), its own regression test that FAILS without its fix, its own
RED/GREEN proof (step 4b, per bug). One commit per bug is best; name the cluster in each commit message.
In {{ report_dir }}/cluster-{{ s }}.md put ONE LINE PER BUG, exactly `<cluster>: <VERDICT>` (VERDICT = FIXED / ALREADY-FIXED /
FALSE-POSITIVE / NEEDS-CONTEXT / BLOCKED) for {{ unit.id }}{% for b in unit.data.batch %}, {% if b.cluster is defined %}{{ b.cluster }}{% endif %}{% endfor %}, each followed by its evidence and commands. A bug
you cannot finish is NEEDS-CONTEXT or BLOCKED - it goes back to the queue without holding up the others.
{% for b in unit.data.batch %}
### Also in this batch: {% if b.cluster is defined %}{{ b.cluster }}{% endif %}
```json
{
 "cluster": "{% if b.cluster is defined %}{{ b.cluster }}{% endif %}",
 "title": "{% if b.title is defined %}{{ b.title }}{% endif %}"{% if b.file is defined %},
 "file": "{{ b.file }}"{% endif %}{% if b.line is defined %},
 "line": "{{ b.line }}"{% endif %}{% if b.text is defined %},
 "text": "{{ b.text }}"{% endif %}{% if b.clef_tier is defined %},
 "clef_tier": "{{ b.clef_tier }}"{% endif %}{% if b.difficulty is defined %},
 "difficulty": "{{ b.difficulty }}"{% endif %}
}
```
{% endfor %}
{% endif %}
{% if unit.data.prepared_task is defined %}
## Verified task packet (problem and constraints; choose your own fix)
{{ unit.data.prepared_task }}
{% elif unit.data.scoping_brief is defined %}
## Scoping brief (a reviewer located this bug in the current code for you; verify before relying on it)
{{ unit.data.scoping_brief }}
{% endif %}
## Where to start
{% if unit.data.where_to_start is defined %}{{ unit.data.where_to_start }}{% endif %}

## Definition of done (reviewers send fixes back for exactly these)
1. A decision with evidence: REAL, ALREADY-FIXED or FALSE-POSITIVE. A not-real verdict cites the code (file:line) or the
   intended contract that shows it - an unproven "already fixed" is sent back.
2. A deterministic regression test that FAILS without your fix and PASSES with it (step 4b proves it). No wall-clock
   timing, sleeps or races in the test: inject timestamps, use a test seam or a synchronisation hook instead.
3. The fix is at the cause and complete: check every caller and every sibling of what you change (the matching command
   for many items, the other path into the same function, the wider type the value flows into) and keep them consistent.
4. No collateral damage: old projects and saved data load exactly as before; a limit or check you add must not hit other
   callers that legitimately exceed it; behaviour outside the bug does not change.
5. Realtime, undo and commands: nothing new on the audio thread allocates, frees, locks, waits or logs; undo stays one
   honest step; do not add new control commands for a bug fix.
6. Registration and gates pass (step 5).

## Procedure
1. Read the finding and the code it points at (line numbers may have moved). Search with the fff tools (path={{ wt }}) or
   `rg -n` (output is capped).
2. Decide: is it REAL, ALREADY-FIXED on this branch, or a FALSE-POSITIVE? If not real, skip to step 6 with the evidence.
3. Before editing, confirm the regression target/dependency exists and write one complete test matrix: normal path,
   failure/exhaustion/reconfiguration paths, audio-thread constraints, and supported-platform build requirements.
   If a prerequisite is absent, report the concrete missing capability instead of repeatedly attempting a fix.
   Write the regression test first (an existing test file for that area if one exists). Build it and run it from
   build/tests, logging both to the LOG FOLDER - it must FAIL (RED).
4. Make the smallest correct fix at the cause. Rebuild and rerun: it must PASS (GREEN), and the other tests in that
   ctest -R family must still pass. If you changed a header, rebuild every target that includes it.
4b. PROVE THE TEST CATCHES THE BUG: `git diff -- <the product files you changed, not tests> > {{ logs }}/fix.patch && git apply -R {{ logs }}/fix.patch`,
   rebuild, run your test: it must FAIL. Then `git apply {{ logs }}/fix.patch`, rebuild, run: it must PASS. Record both
   commands and EXIT codes. If it passes without the fix, the test is wrong: fix it.
5. Gates: `python3 {{ root }}/feature_check.py {{ wt }}` - one PASS/FAIL table (complexity and file-length only fail on items new
   in your files; they are red on the train on purpose).
6. Write {{ report_dir }}/cluster-{{ s }}.md: first line the verdict FIXED / ALREADY-FIXED / FALSE-POSITIVE / NEEDS-CONTEXT /
   BLOCKED, then the file:line evidence and the exact commands you ran with their EXIT codes (copy them; never claim a
   result you did not see). Commit it with the fix, message naming cluster {{ unit.id }}.
7. Leave `git status` clean. If you are stuck (platform, design or concurrency question), report NEEDS-CONTEXT or
   BLOCKED and explain - never guess a fix or fake a result.
8. Run the completion check: `python3 {{ root }}/submit_check.py {{ wt }} {{ unit.id }}`. Fix every FAIL and answer every "?"
   item in a `## Self-check` section of the report with the evidence. The loop runs the same check when your session
   ends and sends unfinished work straight back to you.

## Rules and reference (condensed from AGENTS.md + plans/CLAUDE-READ-FIRST.md; open those only to look something up)
GIT: never push/fetch/pull/merge/rebase/stash/switch/reset --hard or rewrite history. `git add <explicit paths>` only.
TESTS: never weaken a test, assertion, gate or ratchet. Your regression must FAIL before the fix and PASS after.
  Change only the buggy behaviour (behaviour-preserving otherwise).
REALTIME: on audio-thread paths (process/render, play handles, mixer channels, anything per period):
  no allocation, no mutex, no logging, no allocating Qt calls.
NEW FILES: register product-new files in tests/fork-sources.txt; inherited files you change in
  tests/upstream-modifications.txt with a reason (the file must end with a newline). Same commit.
HEADERS: change declaration (.h) and definition (.cpp) together; rebuild every target that includes it.
BUILD/TEST: send ALL build and test output to a new file in your LOG FOLDER (given above), e.g.
  `cmake --build build --target zene <Test> > LOGS/build-1.log 2>&1; echo EXIT=$?`, and search logs with the
  fff grep tool (path = LOG FOLDER, one term: error, FAILED, Assertion), never by reading whole logs.
  Run ctest ONLY from build/tests (`ctest -R <Test> --output-on-failure > LOGS/test-1.log 2>&1; echo EXIT=$?`);
  0 tests run = error.
  Rebuild zene before believing a failure (stale binaries cause fake regressions).
  Env: QT_QPA_PLATFORM=offscreen is set; never set LMMS_PLUGIN_DIR. Never pkill/pgrep -f.
GATES before commit: `python3 ~/.local/share/zene-bunny-fix/qwen/feature_check.py <worktree>` (all gates; new
  functions CCN <= 10, no new file over 500 lines). Never re-anchor a gate.
COMMANDS: do not add new control commands for a bug fix (it moves the ControlCommandsSnapshot canary).
API TRAPS: SampleBuffer has no operator[] (use data()/size()); AudioEngine::baseSampleRate() not sampleRate;
  Qt6 has no QString::midRef (use mid); channel types are ch_cnt_t; Q_ASSERT compiles out - use QVERIFY in tests.
TEST HELPERS: tests that play notes call NotePlayHandleManager::init(); tests driving commands call
  ControlRegistry::setReady(true).
FACTS: C++20. Command args are schema-validated before the handler (ControlRegistry.cpp:251).
  Mixer channels are an unbounded vector (no MAX_MIXER_CHANNELS).
BY DESIGN - never "fix": append-only <z:provenance> save journal; undo coalescing + undone_commands;
  mastering.run async ack; boolean params refuse fractions; first save reports reversible:false;
  empty tempo maps persist; fx-id renumbering after removal; id:-1 replies to malformed wire lines.
SCRATCH: /tmp is RAM - never put scratch trees, extracted bases, build dirs or copies there. Use $TMPDIR (on disk) or
  your LOG FOLDER, and delete your scratch when done.
SEARCH: use the fff tools for code (path = your worktree) and for logs (path = LOG FOLDER).
CONTEXT: read only the functions you need (line ranges, not whole files); keep command output short.
{% if unit.data.evidence_level is defined %}{% set ev = unit.data.evidence_level %}{% else %}{% set ev = 0 %}{% endif %}{% if unit.data.lesson_categories is defined %}{% set cats = unit.data.lesson_categories %}{% else %}{% set cats = [] %}{% endif %}{% set lessons = {"regression": "Before changing production code, run the regression on the original code and record the failing assertion. Then run the identical test after the fix. A test that passes both times is not regression proof.", "registration": "Check test source registration paths against the actual files. For a manifest-only fix, use the registration gate as RED/GREEN evidence; a passing ctest alone does not prove the registry defect.", "rebuild": "Build the affected test target before running ctest, and rebuild dependents of changed headers. Record the number of tests executed; zero tests is a failure.", "scope": "Follow the actual user-visible path and edge case in the finding. Change only that behavior. If the contract is unclear, report NEEDS-CONTEXT with evidence rather than inventing a behavior change.", "gates": "After the final edit run `python3 ~/.local/share/zene-bunny-fix/qwen/feature_check.py <worktree>` and save its table and unpiped exit code. Complexity and file-length are red on the train on purpose: they fail only on items NEW in files you changed - fix the code for those, ignore the rest. Never change gate limits or baselines."} %}{% if ev >= 1 or cats | length > 0 %}
## Lessons from recent independent QA
{% if ev >= 1 %}- Work in concrete steps: inspect the smallest relevant function, run a regression, edit, rebuild, verify, report, commit. Do not spend a whole turn repeating a plan; use tools to resolve uncertainty.
{% endif %}{% for cat in cats %}{% if cat in lessons %}- {{ lessons[cat] }}
{% endif %}{% endfor %}{% if ev >= 2 %}- The report must include an evidence table: exact RED command and exit code, exact GREEN command and exit code, affected-family test count, both gate exit codes, and the explicit files committed. If blocked, commit an honest BLOCKED report.
{% endif %}{% endif %}
