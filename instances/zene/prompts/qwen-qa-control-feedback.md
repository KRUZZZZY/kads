{# PORT qwen.qa_control_feedback from prompts/legacy/qwen/qwen.qa_control_feedback.txt #}
{# FRAGMENT appended after every QA brief by qa_one(); the extra verdict field control_feedback [{id, disposition addressed|not-a-bug, evidence}] is read by the control-room guard, outside this area #}
{# PORT-GAP: owner notes from the control room (pending(rec): id, issue, source_run, reviewed_head, diff_hash, text) are read from unit.data.control_feedback (list); the delivery bookkeeping (control_feedback.deliver) is code #}
{# PORT-GAP: Python wrote this text from tooling/agent-integrations/control_feedback.py in the program tree; the fix side calls the same function with review=False (the closing 'Before accepting' paragraph is only the review=True part, ported here) #}
{% if unit.data.control_feedback is defined and unit.data.control_feedback %}

OWNER FEEDBACK FROM ZENE CONTROL ROOM
{% for n in unit.data.control_feedback %}- [{{ n.id }}] issue {{ n.issue }}, viewed {{ n.source_run }} at {{ n.reviewed_head }}, snapshot {{ n.diff_hash }}:
{{ n.text }}
{% endfor %}Preserve correct work, original acceptance criteria, unchanged gates and the shared issue budget. Independently assess observations; a comment is not proof of a bug.
Before accepting, independently resolve EVERY feedback ID. Add this field to the final verdict JSON:
"control_feedback": [{"id":"cf-...", "disposition":"addressed|not-a-bug", "evidence":"specific observed behavior, file:line or executed test and result"}].
If a real failure remains, use the normal evidenced REWORK/DISPUTE verdict and blocker fields. Do not accept by ignoring a note or merely claiming it was fixed.
{% endif %}
