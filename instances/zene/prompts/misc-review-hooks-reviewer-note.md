{# PORT misc.review-hooks-reviewer-note from prompts/legacy/misc/review-hooks-reviewer-note.txt #}
{# PORT-GAP: fragment appended to the reviewer's brief (qwenfix.py:2893), not a whole prompt; Python returns it with a leading and a trailing newline. #}
{# PORT-GAP: {state['path']}, {state['status']} and the reasons are computed by workflow_capture.verify() (summarize() in review_hooks.py): the evidence folder, one of absent / unavailable / integrity-valid / other statuses, and a list of reason strings joined with "; " (default "Input and artifact hashes match."). No context key carries them; mapped to guarded unit.data.evidence_dir, unit.data.evidence_status and unit.data.evidence_reasons. #}

## Independently assess workflow evidence
Workflow capture: {% if unit.data.evidence_dir is defined %}{{ unit.data.evidence_dir }}{% endif %}; current mechanical status: {% if unit.data.evidence_status is defined %}{{ unit.data.evidence_status }}{% endif %}.
Details: {% if unit.data.evidence_reasons is defined %}{{ unit.data.evidence_reasons }}{% else %}Input and artifact hashes match.{% endif %}
If present, inspect evidence.json and the relevant raw artifacts yourself. Bind each
behavioural claim to its actual production entry point and observable assertion; check
that the test reaches it and that its oracle detects the defect. Captures and author
observations do not certify themselves. Historical imports are not fresh executions.
Semantic correctness remains unverified by the capture tool. Stale, incomplete or absent
captures cannot stand in for proof; use the existing tests, red/green evidence and review
categories. Missing bundle/report wording alone is not a new blocker. If the changed
behaviour fails, report all concrete evidenced blockers under the existing rules.
For a confirmed recurring cause, identify the narrow executable prevention or a scoped
follow-up, retaining the existing issue budget, Terra priority and independent acceptance.
