{# PORT train.integration-notes from prompts/legacy/train/integration-notes.txt #}
{# PORT-GAP: id train.merge.integration. Built by integration_jobs.queue() and stored as the rework notes of integrations/<issue>.json; the fixer brief that carries it is built in qwenfix.py (not ported here). Python inputs: identity (issue id) is mapped to {{ unit.id }} (assumed to equal the issue id); source branch, source commit, pinned target base, target commit and reason are the item's own integration request dict, read as unit.data.integration.source_branch / source_commit / target_base / target_commit / reason, each guarded. #}
{%- set has_int = unit.data.integration is defined -%}
{%- set source_branch = unit.data.integration.source_branch if (has_int and unit.data.integration.source_branch is defined) else "" -%}
{%- set source_commit = unit.data.integration.source_commit if (has_int and unit.data.integration.source_commit is defined) else "" -%}
{%- set target_base = unit.data.integration.target_base if (has_int and unit.data.integration.target_base is defined) else "" -%}
{%- set target_commit = unit.data.integration.target_commit if (has_int and unit.data.integration.target_commit is defined) else "" -%}
{%- set reason = unit.data.integration.reason if (has_int and unit.data.integration.reason is defined) else "" -%}
INTEGRATION JOB for an already accepted patch, issue {{ unit.id }}.
Source: {{ source_branch }} @ {{ source_commit }}; target pinned at {{ target_base }} @ {{ target_commit }}.
Reason: {{ reason }}. This is integration, not a request to implement the original bug again.
The driver applies the accepted patch with a three-way merge in your own integration worktree.
Resolve only its conflicts and any demonstrated regression; retain the accepted design and regression tests.
Inspect the accepted diff and previous evidence. List all affected failure paths and supported-platform hazards together.
Build the affected targets, run their focused tests and gates, and verify any semantic difference from the accepted patch.
Report each command with its exit code and the tail of its output; a claim without that is not evidence.
Do not change shared worktrees or rewrite the accepted branch. If a conflict requires a new design, report BLOCKED.
Commit the integrated patch and the existing issue report with an honest verdict and exact evidence.
Done when that commit exists, or when you have reported BLOCKED with the conflict evidence.
