{# PORT duet.lead_context from prompts/legacy/duet/lead-context.txt. Optimised in step 2 (see spec/PROMPT-PORT.md, "Optimisation notes: duet-context"). -#}
{# Digest for a FRESH lead session: the brief, the plan summary and the packet history, so a new session knows the task. Rendered only when the lead session is not resumed. -#}
{# PORT-GAP: the role text is agents/duet-lead.md, listed before this file in the agent's prompt list. -#}
{# PORT-GAP: the fresh-versus-resumed switch is Duet.lead_session. unit.data.lead_resumed (set by the KADS engine when it continues a lead session) turns this whole block off. -#}
{# PORT-GAP: unit.data.brief is the task brief of the duet run (the fix loop's brief for the unit). -#}
{# PORT-GAP: unit.data.plan_summary is the lead's own plan summary ('-' when none). -#}
{# PORT-GAP: channel.duet_history is the list of packet records (packet, goal, worker_status, stopped, verdict, notes, commits, or a warning). Records render as maps, not JSON lines, because the template has no tojson. -#}
{% if unit.data.lead_resumed is not defined %}This is a fresh session. Earlier lead turns happened in another session. The brief and the packet history so far follow.

<brief>
{% if unit.data.brief is defined %}{{ unit.data.brief }}{% endif %}
</brief>

Plan summary: {% if unit.data.plan_summary is defined %}{{ unit.data.plan_summary }}{% else %}-{% endif %}

Packet history:
{% if channel.duet_history is defined and channel.duet_history %}{% for h in channel.duet_history %}{{ h }}{% if not loop.last %}
{% endif %}{% endfor %}{% else %}(none yet){% endif %}

{% endif %}
