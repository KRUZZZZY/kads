{# OPTIMISED (step 2) of qwen.qa_blocking_text. Faithful port: prompts/faithful/qwen-qa-blocking-text.md. Fragment: the evidenced blocking failures plus optional non-blocking notes. The same text is inlined in qwen-qa-rework-notes.md and qwen-qa-escalate-notes.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-qa-blocking-text". -#}
{# PORT-GAP: blocking_text(qa) reads the QA record (blocking, notes, dropped_reasons); mapped to prior.review.blocking, .notes and .dropped_reasons (the validated entries, after founded_rejection). -#}
{% set bt_blocking = prior.review.blocking if (prior.review is defined and prior.review.blocking is defined) else [] %}{% for b in bt_blocking %}- [{{ b.category }}] {{ b.what }} (evidence: {{ b.evidence }})
{% endfor %}{% set bt_notes = prior.review.notes if (prior.review is defined and prior.review.notes is defined) else [] %}{% set bt_dropped = prior.review.dropped_reasons if (prior.review is defined and prior.review.dropped_reasons is defined) else [] %}{% if bt_notes | length or bt_dropped | length %}
Non-blocking notes (not why it was sent back; act on them only if it is free):
{% for n in bt_notes %}- {{ n }}
{% endfor %}{% for d in bt_dropped %}- [{% if d.category is defined and d.category %}{{ d.category }}{% else %}uncategorised{% endif %}] {% if d.what is defined %}{{ d.what }}{% endif %}
{% endfor %}{% endif %}
