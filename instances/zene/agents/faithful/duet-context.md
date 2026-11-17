{# PORT duet.lead_context from prompts/legacy/duet/lead-context.txt #}
{# Agent-level: the digest a fresh lead session needs. Python (Duet.context(), duet.py:194-199) returns '' while the lead's own session continues, else this text, with the rendered lead-role text ({{ROLE}}) first; here that text is agents/duet-lead.md, listed before this file. Whole body is guarded by unit.data.lead_resumed (absent = fresh session, the Python default). #}
{# PORT-GAP: ROLE dropped: it is the lead-role text, supplied by agents/duet-lead.md in the agent's prompt list (order: duet-lead.md, then this file). #}
{# PORT-GAP: The fresh-versus-resumed switch is Duet.lead_session; no context key. unit.data.lead_resumed (guarded, set by the KADS engine when it continues a lead session) turns the whole block off. #}
{# PORT-GAP: BRIEF is the task brief the duet run was given (the fix loop's brief for the unit); mapped to unit.data.brief (guarded). #}
{# PORT-GAP: SUMMARY is the lead's own plan summary ('-' when none); mapped to unit.data.plan_summary (guarded, else '-'). #}
{# PORT-GAP: HISTORY is one json.dumps line per packet record (packet, goal, worker_status, stopped, verdict, notes, commits, or a warning). Mapped to channel.duet_history (list, guarded, else '(none yet)'); records render as maps, not as JSON text, since there is no tojson. #}
{% if unit.data.lead_resumed is not defined %}(This is a fresh session: earlier lead turns were in another session. The brief and the history so far follow.)

<brief>
{% if unit.data.brief is defined %}{{ unit.data.brief }}{% endif %}
</brief>

Plan summary: {% if unit.data.plan_summary is defined %}{{ unit.data.plan_summary }}{% else %}-{% endif %}

Packet history:
{% if channel.duet_history is defined and channel.duet_history %}{% for h in channel.duet_history %}{{ h }}{% if not loop.last %}
{% endif %}{% endfor %}{% else %}(none yet){% endif %}

{% endif %}