{# PORT qwen.qa_integration_note from prompts/legacy/qwen/qwen.qa_integration_note.txt #}
{# FRAGMENT: integration_note(rec); inlined in qwen-qa-brief and qwen-qa-feature-brief; standalone copy is canonical #}
{# PORT-GAP: rec['integration_outside_patch'] (list of files) is read from unit.data.integration_outside_patch #}
{% if unit.data.integration_outside_patch is defined and unit.data.integration_outside_patch %}
INTEGRATION SCOPE: this integration changed {{ unit.data.integration_outside_patch | length }} file(s) the accepted patch did not touch: {{ unit.data.integration_outside_patch[:20] | join(", ") }}{% if unit.data.integration_outside_patch | length > 20 %} ...{% endif %}. Each must be a conflict resolution or the fix of a demonstrated regression; anything else is REWORK.
{% endif %}
