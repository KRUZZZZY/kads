{# PORT qwen.qa_escalate_notes from prompts/legacy/qwen/qwen.qa_escalate_notes.txt #}
{# TEXT SENT TO THE ESCALATION FIXER of a bug #}
{# PORT-GAP: same mappings as qwen-qa-rework-notes; Python passed this text to bug_escalate() when a bug was not accepted and no rounds were left #}
{# PORT-GAP: the blocking list is inlined from qwen.qa_blocking_text #}
{% if prior.review is defined %}{% if prior.review.reviewer is defined %}{{ prior.review.reviewer }}{% endif %} verdict: {% if prior.review.verdict is defined %}{{ prior.review.verdict }}{% endif %}
{% if prior.review.summary is defined %}{{ prior.review.summary }}{% endif %}

Blocking failures:
{% set bt_blocking = prior.review.blocking if (prior.review is defined and prior.review.blocking is defined) else [] %}{% for b in bt_blocking %}- [{{ b.category }}] {{ b.what }} (evidence: {{ b.evidence }})
{% endfor %}{% set bt_notes = prior.review.notes if (prior.review is defined and prior.review.notes is defined) else [] %}{% set bt_dropped = prior.review.dropped_reasons if (prior.review is defined and prior.review.dropped_reasons is defined) else [] %}{% if bt_notes | length or bt_dropped | length %}
Non-blocking notes (not why it was sent back; act on them only if it is free):
{% for n in bt_notes %}- {{ n }}
{% endfor %}{% for d in bt_dropped %}- [{% if d.category is defined and d.category %}{{ d.category }}{% else %}uncategorised{% endif %}] {% if d.what is defined %}{{ d.what }}{% endif %}
{% endfor %}{% endif %}
{% if prior.review.rework_instructions is defined %}{{ prior.review.rework_instructions }}{% endif %}

Full review: /home/kruzzzzy/.local/share/zene-bunny-fix/qwen/qa/reviews/{{ unit.id }}.r{{ round - 1 }}{% if unit.data.kind is defined and unit.data.kind == "feature" and unit.data.qa_stage is defined %}.{{ unit.data.qa_stage }}{% endif %}.md{% endif %}
