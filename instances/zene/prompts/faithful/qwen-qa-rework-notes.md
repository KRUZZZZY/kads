{# PORT qwen.qa_rework_notes from prompts/legacy/qwen/qwen.qa_rework_notes.txt #}
{# TEXT SENT TO THE BUILDER after a REWORK/DISPUTE verdict with rounds left; the fix-side prompt reads it as its rework notes (see the fix-side qwen.fix_brief_rework port) #}
{# PORT-GAP: Python wrote these notes into job['notes'] of the rework job; here they are rebuilt from prior.review (reviewer name rname -> prior.review.reviewer, assumed field). The reviewer name was light_name() ('Luna' / 'Haiku 5.5') #}
{# PORT-GAP: the full-review path is rebuilt from the constant reviews dir, unit.id, round - 1 and the stage suffix for features; this assumes the review ran in the previous round #}
{# PORT-GAP: the blocking list is inlined from qwen.qa_blocking_text #}
{% if prior.review is defined %}{% if prior.review.reviewer is defined %}{{ prior.review.reviewer }}{% endif %} verdict: {% if prior.review.verdict is defined %}{{ prior.review.verdict }}{% endif %}
{% if prior.review.summary is defined %}{{ prior.review.summary }}{% endif %}

Blocking failures - the only reasons this came back; fix exactly these:
{% set bt_blocking = prior.review.blocking if (prior.review is defined and prior.review.blocking is defined) else [] %}{% for b in bt_blocking %}- [{{ b.category }}] {{ b.what }} (evidence: {{ b.evidence }})
{% endfor %}{% set bt_notes = prior.review.notes if (prior.review is defined and prior.review.notes is defined) else [] %}{% set bt_dropped = prior.review.dropped_reasons if (prior.review is defined and prior.review.dropped_reasons is defined) else [] %}{% if bt_notes | length or bt_dropped | length %}
Non-blocking notes (not why it was sent back; act on them only if it is free):
{% for n in bt_notes %}- {{ n }}
{% endfor %}{% for d in bt_dropped %}- [{% if d.category is defined and d.category %}{{ d.category }}{% else %}uncategorised{% endif %}] {% if d.what is defined %}{{ d.what }}{% endif %}
{% endfor %}{% endif %}
What to do:
{% if prior.review.rework_instructions is defined %}{{ prior.review.rework_instructions }}{% endif %}

Full review: /home/kruzzzzy/.local/share/zene-bunny-fix/qwen/qa/reviews/{{ unit.id }}.r{{ round - 1 }}{% if unit.data.kind is defined and unit.data.kind == "feature" and unit.data.qa_stage is defined %}.{{ unit.data.qa_stage }}{% endif %}.md{% endif %}
