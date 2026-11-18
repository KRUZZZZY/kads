{# OPTIMISED (step 2) of qwen.fix_brief. Faithful port: prompts/faithful/qwen-fix-bug-brief.md. Inlined fragments (own legacy files, same text): qwen.fix_brief_rework, qwen.fix_brief_integration, qwen.fix_brief_job_notes, qwen.fix_brief_batch_head and qwen.fix_brief_batch_body, qwen.fix_brief_scoping, qwen.fix_brief_task_packet, qwen.rules. The lessons block at the end is the same text as qwen-fix-adaptive-feedback.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-fix-bug-brief". -#}
{# PORT-GAP (config wiring): vars.tools_root (the directory holding feature_check.py, submit_check.py and workflow_capture.py) and vars.report_dir (the repo report directory) are read from vars (repo.toml [prompt_vars], D-55; vars.report_dir comes from [report] dir). Without a [prompt_vars] tools_root the gate and completion-check commands cannot run as written. -#}
{# PORT-GAP: queue data (worktree, logs, branch, finding fields, batch, notes, where_to_start, scoping_brief, prepared_task, root_cause, resolved_path, evidence_level, lesson_categories) is unit.data.* and guarded, as in the faithful port. json.dumps is not reproduced (no tojson filter), so the finding blocks are JSON-looking text in fixed key order. -#}
{# PORT-GAP: the rework, integration and test-fix blocks are chosen from unit.data.integration and the notes prefix ("PORT JOB" / "TEST FIX JOB"); the notes prefixes must stay exactly as the merge train writes them. -#}
{# PORT-GAP: the repo-level "git merge" exception for freshen notes lives in qwen-fix-notes.md; the rules block here says so. -#}
{% set tools = vars.tools_root if vars.tools_root is defined else "<fix-loop tools dir>" -%}
{% set report_dir = vars.report_dir if vars.report_dir is defined else "the repo report directory" -%}
{% set s = unit.id -%}
{% if unit.data.worktree is defined -%}{% set wt = unit.data.worktree -%}{% else -%}{% set wt = "<worktree>" -%}{% endif -%}
{% if unit.data.logs is defined -%}{% set logs = unit.data.logs -%}{% else -%}{% set logs = "LOGS" -%}{% endif -%}
{% if unit.data.branch is defined -%}{% set branch = unit.data.branch -%}{% else -%}{% set branch = "bugs/qwen-" ~ unit.id -%}{% endif -%}
{% if unit.data.batch is defined -%}{% set nbatch = unit.data.batch | length -%}{% else -%}{% set nbatch = 0 -%}{% endif -%}
{% if unit.data.notes is defined and unit.data.notes -%}{% set has_notes = true -%}{% else -%}{% set has_notes = false -%}{% endif -%}
{% if unit.data.evidence_level is defined -%}{% set ev = unit.data.evidence_level -%}{% else -%}{% set ev = 0 -%}{% endif -%}
{% if unit.data.lesson_categories is defined -%}{% set cats = unit.data.lesson_categories -%}{% else -%}{% set cats = [] -%}{% endif -%}
You are fixing {% if nbatch == 0 %}one bug{% else %}{{ 1 + nbatch }} bugs{% endif %} in Zene Studio, a C++20 / Qt DAW (an LMMS fork). You work alone and nobody can answer questions, so do not stop to ask. Finish the procedure, or stop with NEEDS-CONTEXT or BLOCKED and the evidence.

Done means: every bug in this job has a verdict backed by evidence you saw this session (FIXED, ALREADY-FIXED, FALSE-POSITIVE, NEEDS-CONTEXT or BLOCKED); each real fix has a regression test that fails without the fix and passes with it; the completion check has no FAIL left.

Worktree: {{ wt }} (branch {{ branch }}). Work only inside it, because other lanes use their own worktrees. Its build tree, {{ wt }}/build, is configured and `zene` is built.
Log folder: {{ logs }}. Write every build and test log there as a new numbered file.
{% if unit.data.integration is defined and unit.data.integration %}

## Read first: accepted-patch integration on the pinned target
This is a new target checkout with the accepted source patch applied. It is not a QA rejection of that source, and earlier source commits need not be ancestors of this checkout. Use the exact source and target pins below and resolve their conflicts.
{% if has_notes %}{{ unit.data.notes }}{% endif %}
{% elif has_notes and (unit.data.notes[:8] == "PORT JOB" or unit.data.notes[:12] == "TEST FIX JOB") %}

## Read first: what this job is (filed by the merge train)
{{ unit.data.notes }}
{% elif has_notes %}

## Read first: Luna's QA review of your previous attempt (round {{ round - 1 }}) asked for changes
Your earlier commits are already on this branch. Address every point below, on top of them.
{{ unit.data.notes }}
{% endif %}

## The finding (from Luna's patrol; line numbers are historical)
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
 "earlier_attempts": [{% for rep in unit.data.report_evidence[:2] %}{% if not loop.first %}, {% endif %}{"verdict": "{% if rep.verdict is defined %}{{ rep.verdict }}{% endif %}", "note": "{% if rep.text is defined %}{{ rep.text[:600] }}{% endif %}"}{% endfor %}]{% endif %}{% if unit.data.prepared_task is defined %},
 "prepared_task": {{ unit.data.prepared_task }}{% endif %}
}
```
{% if nbatch > 0 %}

## {% if unit.data.root_cause is defined and unit.data.root_cause %}Root-cause group ({{ unit.data.root_cause }}): {{ 1 + nbatch }} bugs that likely share one cause{% else %}Same-file batch: {{ 1 + nbatch }} bugs in {% if unit.data.resolved_path is defined and unit.data.resolved_path %}{{ unit.data.resolved_path }}{% elif unit.data.file is defined %}{{ unit.data.file }}{% endif %}{% endif %}
{% if unit.data.root_cause is defined and unit.data.root_cause %}
An independent judge (Clef, measured about 80 % precise) found that these reports probably come from one shared defect: one function, helper, data structure or duplicated piece of logic. Find that shared cause first and fix it once, in the place all of them pass through. A shared helper is better than {{ 1 + nbatch }} local patches. A member that turns out not to share the cause: fix it separately here if it is small, otherwise report NEEDS-CONTEXT (it goes back to the queue).
{% endif %}
Fix every bug below in this one tree and build. The first is "The finding" above; the others follow. Treat each on its own: its own decision (REAL, ALREADY-FIXED or FALSE-POSITIVE), its own regression test that fails without its fix, and its own RED/GREEN proof (procedure step 4b, per bug). One commit per bug is best; name the cluster in each commit message.
In {{ report_dir }}/cluster-{{ s }}.md write one line per bug, exactly `<cluster>: <VERDICT>`, where VERDICT is FIXED, ALREADY-FIXED, FALSE-POSITIVE, NEEDS-CONTEXT or BLOCKED. Cover {{ unit.id }}{% for b in unit.data.batch %}, {% if b.cluster is defined %}{{ b.cluster }}{% endif %}{% endfor %}, and put each bug's evidence and commands under its line. A bug you cannot finish is NEEDS-CONTEXT or BLOCKED. It goes back to the queue without holding up the others.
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

## Scoping brief (a reviewer located this bug in the current code; verify it before relying on it)
{{ unit.data.scoping_brief }}
{% endif %}

## Where to start
{% if unit.data.where_to_start is defined %}{{ unit.data.where_to_start }}{% endif %}

## Definition of done (reviewers send fixes back for exactly these)
1. A decision with evidence: REAL, ALREADY-FIXED or FALSE-POSITIVE. A not-real verdict cites the code (file:line) or the intended contract that shows it. An "already fixed" claim without proof is sent back.
2. A deterministic regression test that fails without your fix and passes with it (procedure step 4b proves this). No wall-clock timing, sleeps or races in the test: inject timestamps, or use a test seam or a synchronisation hook instead.
3. The fix is at the cause and complete. Check every caller and every sibling of what you change (for a matching command family, the other path into the same function, the wider type the value flows into) and keep them consistent.
4. No collateral damage: old projects and saved data load exactly as before; a limit or check you add must not reject other callers that legitimately exceed it; behaviour outside the bug does not change.
5. Realtime, undo and commands: nothing new on the audio thread allocates, frees, locks, waits or logs; undo stays one honest step; do not add control commands for a bug fix (it moves the ControlCommandsSnapshot canary).
6. Registration and gates pass (procedure step 5).

## Procedure
1. Read the finding and the code it points at. Line numbers may have moved. Search with the fff tools (path = worktree) or `rg -n`, whose output is capped.
2. Decide: REAL, ALREADY-FIXED on this branch, or FALSE-POSITIVE. If it is not real, go to step 6 with the evidence.
3. Before editing, confirm that the regression target and its dependencies exist, and write the test matrix: normal path, failure, exhaustion and reconfiguration paths, audio-thread constraints, and supported-platform build requirements. If a prerequisite is missing, report the concrete missing capability instead of retrying the fix.
4. RED: write the regression test first, in the existing test file for the area if there is one. Build it and run it from build/tests, logging both. It must FAIL.
4. GREEN: make the smallest correct fix at the cause. Rebuild and rerun: the test must PASS, and the other tests in its `ctest -R` family must still pass. If you changed a header, rebuild every target that includes it.
4b. Prove the test catches the bug. Run `git diff -- <the product files you changed, not tests> > {{ logs }}/fix.patch && git apply -R {{ logs }}/fix.patch`, rebuild, and run your test: it must FAIL. Then run `git apply {{ logs }}/fix.patch`, rebuild, and run it: it must PASS. Record both commands and their EXIT codes. A test that passes without the fix is a wrong test: fix the test.
5. Gates: `python3 {{ tools }}/feature_check.py {{ wt }}`. It prints one PASS/FAIL table. Complexity and file-length fail only on items that are new in your files; they are red on the train on purpose. Save the table and the unpiped exit code.
6. Write {{ report_dir }}/cluster-{{ s }}.md. Its first line is the verdict (FIXED, ALREADY-FIXED, FALSE-POSITIVE, NEEDS-CONTEXT or BLOCKED). Then give the file:line evidence and the exact commands you ran with their EXIT codes. Copy them from your logs; never claim a result you did not see. Commit the report with the fix, naming cluster {{ unit.id }} in the message.
7. Leave `git status` clean. If you are stuck on a platform, design or concurrency question, report NEEDS-CONTEXT or BLOCKED and explain. Do not guess a fix or fake a result.
8. Run the completion check: `python3 {{ tools }}/submit_check.py {{ wt }} {{ unit.id }}`. Fix every FAIL and answer every "?" item in a `## Self-check` section of the report, with evidence. The loop runs the same check when your session ends, and it sends unfinished work straight back to you.

Evidence rule: before reporting progress, check each claim against a tool result from this session. Report only work you can point to evidence for, and say what is unverified. If a test fails, say so with its output. If a step was skipped, say that.

## Rules and reference (condensed from AGENTS.md and plans/CLAUDE-READ-FIRST.md; open those only to look something up)
Git
- Do not push, fetch, pull, merge, rebase, stash, switch, reset --hard, or rewrite history. The queue owns integration, and these commands can lose other people's work. One exception: a read-first note that tells you to run a specific `git merge` (the freshen note) is an instruction for this job; run exactly that merge.
- Stage explicit paths with `git add <paths>`, never `git add -A`, so that only your files enter a commit.
- Routine and allowed: builds, tests, editing inside the worktree, and commits on your branch.

Tests and gates
- Never weaken a test, assertion, gate or ratchet, and never re-anchor a gate. The train re-runs them, and a weakened check hides the defect. If you believe an existing check is wrong, do not edit it, unless the read-first note asks you to repair that test (the test-fix job); in every other case report NEEDS-CONTEXT or BLOCKED with the evidence. Your new regression test must fail before the fix and pass after it.
- Change only the buggy behaviour. Everything else stays exactly as it is.
- Do not add control commands for a bug fix.

Realtime (audio thread)
- Process and render code, play handles, mixer channels, and anything that runs per period: no allocation, no mutex, no logging, no allocating Qt calls. An allocation there causes audible dropouts.

Registration
- A new product file goes in tests/fork-sources.txt. An inherited file you change goes in tests/upstream-modifications.txt with a reason. Both go in the same commit, and the list file must end with a newline. The registration gate fails otherwise.
- Change a header's declaration (.h) and its definition (.cpp) together, and rebuild every target that includes the header.

Build and test
- Send all build and test output to the log folder, for example `cmake --build build --target zene <Test> > {{ logs }}/build-1.log 2>&1; echo EXIT=$?`. Never pipe a command whose exit code you report.
- Run ctest only from build/tests: `ctest -R <Test> --output-on-failure > {{ logs }}/test-1.log 2>&1; echo EXIT=$?`. Zero tests run is an error.
- Rebuild zene before believing a failure: stale binaries cause fake regressions.
- QT_QPA_PLATFORM=offscreen is already set. Never set LMMS_PLUGIN_DIR: it leaks into PluginScanCacheTest and fails that test for an unrelated reason.
- Never run pkill or pgrep -f. A pattern can match processes that are not yours.
- Scratch: /tmp is RAM, so never put scratch trees, extracted bases, build directories or copies there. Use $TMPDIR or the log folder, and delete your scratch when you are done.

Search and context
- Code: fff tools with path = worktree, or `rg -n` (capped). Logs: fff grep with path = log folder and one term (error, FAILED, Assertion). Do not read whole logs.
- Read only the functions you need, by line range, and keep command output short. Context is limited.

Gates and checks
- Before commit, run `python3 {{ tools }}/feature_check.py <worktree>` (all gates). New functions must have CCN <= 10, and no new file may be over 500 lines. Never change gate limits or baselines.

Facts
- C++20. Command arguments are schema-validated before the handler (ControlRegistry.cpp:251).
- SampleBuffer has no operator[]: use data() and size(). Use AudioEngine::baseSampleRate(), not sampleRate. Qt 6 has no QString::midRef: use mid. Channel types are ch_cnt_t. Q_ASSERT compiles out, so use QVERIFY in tests.
- Tests that play notes call NotePlayHandleManager::init(). Tests that drive commands call ControlRegistry::setReady(true).
- Mixer channels are an unbounded vector; there is no MAX_MIXER_CHANNELS.
- Local TSan does not run on this box. Reason about races in the design and say so.

By design (intended behaviour, not defects; do not change them): the append-only <z:provenance> save journal; undo coalescing with undone_commands; mastering.run's async ack; boolean params refusing fractions; the first save reporting reversible:false; empty tempo maps persisting; fx-id renumbering after removal; id:-1 replies to malformed wire lines. If a finding describes one of these, cite its AGENTS.md "Verified facts" entry as evidence.

{% include "prompts/fix-proof-section.md" %}

## Output
- The report file's first line is the verdict word alone, for example `FIXED`. Then the evidence and the commands with their EXIT codes.
- A batch report has one line per bug, for example `<cluster>: FIXED`.
- A precise BLOCKED is fine: first line `BLOCKED`, then the missing capability and the output that shows it.
- Unrelated problems you notice: do not fix them here. List them at the end of the report under `## Other findings`.
{% if ev >= 1 or cats | length > 0 %}

## Lessons from recent independent QA
{% set lessons = {"regression": "Before changing production code, run the regression on the original code and record the failing assertion. Then run the identical test after the fix. A test that passes both times is not regression proof.", "registration": "Check test source registration paths against the actual files. For a manifest-only fix, use the registration gate as RED/GREEN evidence; a passing ctest alone does not prove the registry defect.", "rebuild": "Build the affected test target before running ctest, and rebuild dependents of changed headers. Record the number of tests executed; zero tests is a failure.", "scope": "Follow the actual user-visible path and edge case in the finding. Change only that behavior. If the contract is unclear, report NEEDS-CONTEXT with evidence rather than inventing a behavior change.", "gates": "After the final edit run `python3 " ~ tools ~ "/feature_check.py <worktree>` and save its table and unpiped exit code. Complexity and file-length are red on the train on purpose: they fail only on items NEW in files you changed - fix the code for those, ignore the rest. Never change gate limits or baselines."} %}{% if ev >= 1 %}- Work in concrete steps: inspect the smallest relevant function, run a regression, edit, rebuild, verify, report, commit. Do not spend a whole turn repeating a plan; use tools to resolve uncertainty.
{% endif %}{% for cat in cats %}{% if cat in lessons %}- {{ lessons[cat] }}
{% endif %}{% endfor %}{% if ev >= 2 %}- The report must include an evidence table: exact RED command and exit code, exact GREEN command and exit code, affected-family test count, both gate exit codes, and the explicit files committed. If blocked, commit an honest BLOCKED report.
{% endif %}{% endif %}
