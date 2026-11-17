{# OPTIMISED (step 2) of qwen.qa_rework_notes. Faithful port: prompts/faithful/qwen-qa-rework-notes.md. Text sent to the builder after a REWORK or DISPUTE verdict while rounds remain; the fix side reads it as its rework notes. The blocking list is the same text as qwen-qa-blocking-text.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-qa-rework-notes". -#}
{# PORT-GAP: the reviewer name (rname in python, light_name(): 'Luna' or 'Haiku 5.5') is prior.review.reviewer, an assumed field. -#}
{# PORT-GAP: the full-review path is vars.reviews_dir (guarded), else the tools directory plus /qa/reviews, then unit.id, round - 1 and the stage suffix for features. Assumes the review ran in the previous round. -#}
{% if vars.tools_root is defined -%}{% set tools = vars.tools_root -%}{% else -%}{% set tools = "<fix-loop tools dir>" -%}{% endif -%}{% if vars.reviews_dir is defined -%}{% set reviews_dir = vars.reviews_dir -%}{% else -%}{% set reviews_dir = tools ~ "/qa/reviews" -%}{% endif -%}
{% if prior.review is defined -%}{% if prior.review.reviewer is defined -%}{{ prior.review.reviewer }}{% endif -%} verdict: {% if prior.review.verdict is defined -%}{{ prior.review.verdict }}{% endif -%}
{% if prior.review.summary is defined -%}{{ prior.review.summary }}{% endif -%}

Blocking failures: these are the only reasons it came back. Fix exactly these.
{% set bt_blocking = prior.review.blocking if (prior.review is defined and prior.review.blocking is defined) else [] %}{% for b in bt_blocking %}- [{{ b.category }}] {{ b.what }} (evidence: {{ b.evidence }})
{% endfor %}{% set bt_notes = prior.review.notes if (prior.review is defined and prior.review.notes is defined) else [] %}{% set bt_dropped = prior.review.dropped_reasons if (prior.review is defined and prior.review.dropped_reasons is defined) else [] %}{% if bt_notes | length or bt_dropped | length %}
Non-blocking notes (not why it was sent back; act on them only if it is free):
{% for n in bt_notes %}- {{ n }}
{% endfor %}{% for d in bt_dropped %}- [{% if d.category is defined and d.category %}{{ d.category }}{% else %}uncategorised{% endif %}] {% if d.what is defined %}{{ d.what }}{% endif %}
{% endfor %}{% endif %}
What to do:
{% if prior.review.rework_instructions is defined %}{{ prior.review.rework_instructions }}{% endif %}

Full review: {{ reviews_dir }}/{{ unit.id }}.r{{ round - 1 }}{% if unit.data.kind is defined and unit.data.kind == "feature" and unit.data.qa_stage is defined %}.{{ unit.data.qa_stage }}{% endif %}.md{% endif %}
