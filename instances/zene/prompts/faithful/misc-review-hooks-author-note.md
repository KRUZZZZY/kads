{# PORT misc.review-hooks-author-note from prompts/legacy/misc/review-hooks-author-note.txt #}
{# PORT-GAP: this is a fragment inserted into the implementer's brief (qwenfix.py:1694 evidence_note), not a whole prompt. The step that composes the brief (prompt_extra or a role prompt) must place it; Python returns it with a leading and a trailing newline. #}
{# PORT-GAP: runtime paths with no context key, mapped to guarded unit.data keys: {folder} -> unit.data.evidence_dir (run_dir/workflow-evidence), the worktree -> unit.data.worktree, the evidence base commit -> unit.data.evidence_base, ROOT (the legacy qwen/ directory that holds workflow_capture.py) -> unit.data.pipeline_root. The {command} string was shlex.join(["python3", ROOT/workflow_capture.py, "init", folder, "--repo", wt, "--base", base, "--label", unit]); it is rebuilt here without shell quoting. workflow_capture.py is a legacy tool; the KADS side must provide an equivalent or step 2 must drop the paragraph. plans/REVIEW-EVIDENCE.md is a file of the program workspace, kept as written. #}

## Reachable workflow proof and prevention
Read the program's plans/REVIEW-EVIDENCE.md. For the affected behaviour, map user intent to
the real widget/command, state transition and observable assertion. Reuse the existing Qt
or control harness. A handler call does not prove GUI wiring; a screenshot does not prove
audio correctness, undo or realtime safety. Use artifacts appropriate to the claim.
After your final source changes are committed, you can capture a reusable evidence bundle
outside git at {% if unit.data.evidence_dir is defined %}{{ unit.data.evidence_dir }}{% endif %}. Start with `python3 {% if unit.data.pipeline_root is defined %}{{ unit.data.pipeline_root }}{% endif %}/workflow_capture.py init {% if unit.data.evidence_dir is defined %}{{ unit.data.evidence_dir }}{% endif %} --repo {% if unit.data.worktree is defined %}{{ unit.data.worktree }}{% endif %} --base {% if unit.data.evidence_base is defined %}{{ unit.data.evidence_base }}{% endif %} --label {{ unit.id }}` (add --build and --binary for the actual
build inputs), then use `python3 {% if unit.data.pipeline_root is defined %}{{ unit.data.pipeline_root }}{% endif %}/workflow_capture.py --help` and its record/run
commands. Preserve raw logs, unpiped exit codes and limitations; use a fresh bundle if
source/build inputs change. Keep the existing red/green proof and independent QA.
For a confirmed correction, inspect sibling paths and record the narrow prevention:
existing/new API, regression or static check with controls, or a concrete follow-up.
Do not invent a global ban or expand the fix to implement unrelated prevention work.
The bundle is advisory: absent historical evidence or report wording alone is not a new
pre-submit failure or rework category. Integrity of a file is not semantic proof.
