{# PORT qwen.qa_rereview_note from prompts/legacy/qwen/qwen.qa_rereview_note.txt #}
{# FRAGMENT: rereview_note(rec); inlined in qwen-qa-brief and qwen-qa-feature-brief; standalone copy is canonical #}
{# PORT-GAP: rec['rereview'] (written by qwen/rereview.py --note) is read from unit.data.rereview #}
{% if unit.data.rereview is defined and unit.data.rereview %}
RE-REVIEW (loop note): {{ unit.data.rereview }}
{% endif %}
