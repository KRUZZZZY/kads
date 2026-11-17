{# PORT duet.lead_final from prompts/legacy/duet/lead-final.txt #}
{# PORT-GAP: CONTEXT dropped: lead-context digest, now agents/duet-context.md (only when the lead session is not resumed). #}
{# PORT-GAP: REASON (why the loop stopped), GITLOG (git log --oneline start_head..HEAD, else '(none)') and STATUS (git status --short, else '(clean)') are runtime values; mapped to unit.data.stop_reason, git_log, git_status (guarded, with the Python fallbacks). #}
{# PORT-GAP: HISTORY: channel.duet_history (guarded, else '(none)'); records render as maps, not JSON lines, since there is no tojson. #}
{# PORT-GAP: The final report format is 'the one the brief asks for'; it comes from the brief text (unit.data.brief), which this prompt does not repeat unless the lead session still holds it. #}
The work has stopped: {% if unit.data.stop_reason is defined %}{{ unit.data.stop_reason }}{% endif %}.

Commits since the start:
{% if unit.data.git_log is defined %}{{ unit.data.git_log }}{% else %}(none){% endif %}

Working tree status (uncommitted changes, if any):
{% if unit.data.git_status is defined %}{{ unit.data.git_status }}{% else %}(clean){% endif %}

Packet history:
{% if channel.duet_history is defined and channel.duet_history %}{% for h in channel.duet_history %}{{ h }}{% if not loop.last %}
{% endif %}{% endfor %}{% else %}(none){% endif %}

Write the final report the brief asks for, in its format, from the evidence (worker reports, commits, logs; read logs or files if you need to confirm a claim). Be honest about anything not done or not verified. Reply with the report only.
