{# PORT misc.integration-jobs-note from prompts/legacy/misc/integration-jobs-note.txt #}
{# PORT-GAP: job notes written by integration_jobs.queue() for an integration job (an accepted patch ported onto a newer line); the implementer session sees them as the rework notes. Values with no context key: the issue identity (the unit id), the accepted source branch (unit.data.integration_source_branch), the accepted commit (unit.data.integration_source_commit), the pinned target ref (unit.data.integration_target) and its resolved commit (unit.data.integration_target_commit), and the reason text (unit.data.integration_reason). The driver applies the patch with a three-way merge in an integration worktree it creates; that mechanism is KADS-side (merge/integration), the text only describes it. #}
INTEGRATION JOB for an already accepted patch, issue {{ unit.id }}.
Source: {% if unit.data.integration_source_branch is defined %}{{ unit.data.integration_source_branch }}{% endif %} @ {% if unit.data.integration_source_commit is defined %}{{ unit.data.integration_source_commit }}{% endif %}; target pinned at {% if unit.data.integration_target is defined %}{{ unit.data.integration_target }}{% endif %} @ {% if unit.data.integration_target_commit is defined %}{{ unit.data.integration_target_commit }}{% endif %}.
Reason: {% if unit.data.integration_reason is defined %}{{ unit.data.integration_reason }}{% endif %}. This is integration, not a request to implement the original bug again.
The driver applies the accepted patch with a three-way merge in your own integration worktree.
Resolve only its conflicts and any demonstrated regression; retain the accepted design and regression tests.
Inspect the accepted diff and previous evidence. List all affected failure paths and supported-platform hazards together.
Build the affected targets, run their focused tests and gates, and verify any semantic difference from the accepted patch.
Do not change shared worktrees or rewrite the accepted branch. If a conflict requires a new design, report BLOCKED.
Commit the integrated patch and the existing issue report with an honest verdict and exact evidence.
