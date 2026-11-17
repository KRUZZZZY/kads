{# OPTIMISED (step 2) of qwen.qa_escalate_notes. Faithful port: prompts/faithful/qwen-qa-escalate-notes.md. Text sent to the escalation fixer of a bug, when a bug was not accepted and no rounds were left. Same mappings as qwen-qa-rework-notes.md. Change: a "What to do:" heading now precedes the rework instructions, as in the rework text. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-qa-escalate-notes". -#}
{# PORT-GAP: same mappings as qwen-qa-rework-notes.md (reviewer, reviews path, blocking list inlined from qwen-qa-blocking-text.md). -#}
{% if vars.tools_root is defined -%}{% set tools = vars.tools_root -%}{% else -%}{% set tools = "<fix-loop tools dir>" -%}{% endif -%}{% if vars.reviews_dir is defined -%}{% set reviews_dir = vars.reviews_dir -%}{% else -%}{% set reviews_dir = tools ~ "/qa/reviews" -%}{% endif -%}
{% if prior.review is defined -%}{% if prior.review.reviewer is defined -%}{{ prior.review.reviewer }}{% endif -%} verdict: {% if prior.review.verdict is defined -%}{{ prior.review.verdict }}{% endif -%}
{% if prior.review.summary is defined -%}{{ prior.review.summary }}{% endif -%}

Blocking failures:
{% set bt_blocking = prior.review.blocking if (prior.review is defined and prior.review.blocking is defined) else [] %}{% for b in bt_blocking %}- [{{ b.category }}] {{ b.what }} (evidence: {{ b.evidence }})
{% endfor %}{% set bt_notes = prior.review.notes if (prior.review is defined and prior.review.notes is defined) else [] %}{% set bt_dropped = prior.review.dropped_reasons if (prior.review is defined and prior.review.dropped_reasons is defined) else [] %}{% if bt_notes | length or bt_dropped | length %}
Non-blocking notes (not why it was sent back; act on them only if it is free):
{% for n in bt_notes %}- {{ n }}
{% endfor %}{% for d in bt_dropped %}- [{% if d.category is defined and d.category %}{{ d.category }}{% else %}uncategorised{% endif %}] {% if d.what is defined %}{{ d.what }}{% endif %}
{% endfor %}{% endif %}
What to do:
{% if prior.review.rework_instructions is defined %}{{ prior.review.rework_instructions }}{% endif %}

Full review: {{ reviews_dir }}/{{ unit.id }}.r{{ round - 1 }}{% if unit.data.kind is defined and unit.data.kind == "feature" and unit.data.qa_stage is defined %}.{{ unit.data.qa_stage }}{% endif %}.md{% endif %}
