{# PORT pipeline.workflow-runtime-checkpoint-agreed from prompts/legacy/pipeline/workflow-runtime-checkpoint-agreed.txt #}
{# PORT pipeline.workflow-runtime-checkpoint-retained from prompts/legacy/pipeline/workflow-runtime-checkpoint-retained.txt #}
{# PORT-GAP: two heading variants of one note appended to the implementer's notes. Python appends the approved plan as json.dumps(plan, indent=2); KADS has prior.<role> fields instead. The role that wrote the plan is not named in the Python (it is the diagnostic session); prior.diagnostic is assumed. If KADS stores no such prior output, the plan must come from unit.data.diagnostic_plan (pre-serialised). #}
{# PORT-GAP: Python chooses the variant: "agreed scope and test matrix" right after the diagnostic approves a plan, "retained across model switches" later when a plan is stored and the heading is not already in the notes. Both are kept; the KADS pipeline must pick one (the template shows the retained variant when unit.data.diagnostic_plan_retained is defined, else the agreed variant). #}

{% if unit.data.diagnostic_plan_retained is defined %}DIAGNOSTIC CHECKPOINT — retained across model switches:
{{ unit.data.diagnostic_plan_retained }}{% else %}DIAGNOSTIC CHECKPOINT — agreed scope and test matrix:
{% if prior.diagnostic is defined %}decision: {{ prior.diagnostic.outcome }}
{% if prior.diagnostic.root_cause is defined %}root_cause: {{ prior.diagnostic.root_cause }}
{% endif %}{% if prior.diagnostic.changed_plan is defined %}changed_plan: {{ prior.diagnostic.changed_plan }}
{% endif %}{% if prior.diagnostic.why_different is defined %}why_different: {{ prior.diagnostic.why_different }}
{% endif %}{% if prior.diagnostic.tests is defined %}tests: {{ prior.diagnostic.tests }}
{% endif %}{% if prior.diagnostic.blockers is defined %}blockers: {{ prior.diagnostic.blockers }}
{% endif %}{% elif unit.data.diagnostic_plan is defined %}{{ unit.data.diagnostic_plan }}{% endif %}{% endif %}
