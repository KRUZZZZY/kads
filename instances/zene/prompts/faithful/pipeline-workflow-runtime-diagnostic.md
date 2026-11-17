{# PORT pipeline.workflow-runtime-diagnostic from prompts/legacy/pipeline/workflow-runtime-diagnostic.txt #}
{# PORT-GAP: the Python text is prefixed by prompt_context.stamp() (OWNER_CONTEXT line); that prefix is agent-level text and is ported (if at all) by whoever owns prompt_context.py / agents/*.md, not here. #}
{# PORT-GAP: "Companion issues", "Previous attempts", "Latest feedback" and "Previous diagnostic plans" were json.dumps() dumps cut to 6000 / 18000 / 7000 / 5000 characters. The closed context has no tojson filter (minijinja features: builtins, serde, std_collections) and no truncation of data. KADS must put pre-serialised, pre-truncated strings in unit.data.batch, unit.data.attempts, unit.data.latest_feedback and unit.data.diagnostic_checkpoints. Latest feedback may map to unit.data.notes. #}
Diagnose why this issue needs repeated attempts. Read-only: do not edit, commit, build, or run tests.
Issue {{ unit.id }}: {{ unit.title }}. Read only relevant functions, the existing tests and recorded evidence.
Companion issues in this shared task: {% if unit.data.batch is defined %}{{ unit.data.batch }}{% else %}[]{% endif %}
Find the common cause of ALL evidenced blockers together. Check whether the necessary test target/dependency exists.
The next implementer needs one complete test matrix (ordinary, failure/exhaustion, realtime and portability paths),
not successive local patches. Unrelated defects become separate tasks. Preserve already-correct work.
Previous attempts: {% if unit.data.attempts is defined %}{{ unit.data.attempts }}{% else %}[]{% endif %}
Latest feedback: {% if unit.data.latest_feedback is defined %}{{ unit.data.latest_feedback }}{% elif unit.data.notes is defined %}{{ unit.data.notes }}{% endif %}
Previous diagnostic plans: {% if unit.data.diagnostic_checkpoints is defined %}{{ unit.data.diagnostic_checkpoints }}{% else %}[]{% endif %}
End with fenced JSON:
{"decision":"retry|blocked|split", "root_cause":"file:line evidence and the actual cause",
"changed_plan":"concrete changed approach, not just try again", "why_different":"what changes compared with earlier attempts",
"tests":["specific target/scenario, expected failure before and success after"], "blockers":["capabilities unavailable"]}
Use retry only for an actionable changed plan with an available test capability. A missing build dependency is blocked.
