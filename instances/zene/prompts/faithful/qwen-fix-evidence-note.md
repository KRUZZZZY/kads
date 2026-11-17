{# PORT qwen.review_hooks_author_note from prompts/legacy/qwen/qwen.review_hooks_author_note.txt #}
{# PORT-GAP: appended by python to EVERY fix/feature brief (qwenfix.py:1783) and to the OpenCode resume brief (qwenfix.py:1740), after the f-string returned by fix_brief/feature_brief. The role prompt list holds variants, not parts, so this text is NOT inlined into the other ports; the KADS side would wire it as the fix step's prompt_extra (or the composition would have to append it). #}
{# PORT-GAP: folder = run_dir/workflow-evidence (unit.data.evidence_folder, guarded; python makes the run directory); the init command is built in python with shlex.join from the module constant ROOT (the qwen/ directory, kept literal), the worktree (unit.data.worktree), the evidence base commit (unit.data.evidence_base: the integration target commit, the CI source sha or the merge-base with FIX-BASE) and the unit slug (unit.id). shlex quoting is not reproduced. #}
{% set root = "/home/kruzzzzy/.local/share/zene-bunny-fix/qwen" %}{% if unit.data.evidence_folder is defined %}{% set folder = unit.data.evidence_folder %}{% else %}{% set folder = "<run dir>/workflow-evidence" %}{% endif %}{% if unit.data.worktree is defined %}{% set wt = unit.data.worktree %}{% else %}{% set wt = "<worktree>" %}{% endif %}{% if unit.data.evidence_base is defined %}{% set base = unit.data.evidence_base %}{% else %}{% set base = "<base>" %}{% endif %}{% set command = "python3 " ~ root ~ "/workflow_capture.py init " ~ folder ~ " --repo " ~ wt ~ " --base " ~ base ~ " --label " ~ unit.id %}
## Reachable workflow proof and prevention
Read the program's plans/REVIEW-EVIDENCE.md. For the affected behaviour, map user intent to
the real widget/command, state transition and observable assertion. Reuse the existing Qt
or control harness. A handler call does not prove GUI wiring; a screenshot does not prove
audio correctness, undo or realtime safety. Use artifacts appropriate to the claim.
After your final source changes are committed, you can capture a reusable evidence bundle
outside git at {{ folder }}. Start with `{{ command }}` (add --build and --binary for the actual
build inputs), then use `python3 {{ root }}/workflow_capture.py --help` and its record/run
commands. Preserve raw logs, unpiped exit codes and limitations; use a fresh bundle if
source/build inputs change. Keep the existing red/green proof and independent QA.
For a confirmed correction, inspect sibling paths and record the narrow prevention:
existing/new API, regression or static check with controls, or a concrete follow-up.
Do not invent a global ban or expand the fix to implement unrelated prevention work.
The bundle is advisory: absent historical evidence or report wording alone is not a new
pre-submit failure or rework category. Integrity of a file is not semantic proof.

