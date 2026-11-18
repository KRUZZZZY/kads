{# PORT duet.lead_final from prompts/legacy/duet/lead-final.txt. Optimised in step 2 (see spec/PROMPT-PORT.md, "Optimisation notes: duet-lead-final"). -#}
{# D-61: the duet runner renders this file for the final report when the agent's duet_prompts names it. duet.reason is why the loop stopped; duet.git_log (git log --oneline of the commits this run made, else '(none)'), duet.git_status (git status --short, else '(clean)') and duet.history (the packet history, one line each) are computed by the duet engine. -#}
{% if duet.lead_readonly is defined %}{% include "agents/duet-lead-readonly.md" %}
{% endif -%}
{% if duet.lead_resumed is not defined and duet.brief is defined %}<brief>
{{ duet.brief }}
</brief>

{% endif %}The work has stopped: {% if duet.reason is defined %}{{ duet.reason }}{% endif %}.

Commits since the start:
{% if duet.git_log is defined %}{{ duet.git_log }}{% else %}(none){% endif %}

Working tree status (uncommitted changes, if any):
{% if duet.git_status is defined %}{{ duet.git_status }}{% else %}(clean){% endif %}

Packet history:
{% if duet.history is defined and duet.history %}{% for h in duet.history %}{{ h }}{% if not loop.last %}
{% endif %}{% endfor %}{% else %}(none){% endif %}

This turn: write the final report the brief asks for, in the brief's format. A reviewer who has not seen this run reads it next, with the diff beside it.

Build it from the evidence above and from what you can read: commits, logs, files. A worker's report is a claim until a commit or a log shows it, so read the log or the file before you repeat it. Every statement about a test or a check carries its command and exit code.

List every change the commits made, small ones and test changes included. A change the report leaves out is the first thing a reviewer finds in the diff. Then say plainly what was not done, what was not verified, and anything outside the task that you or the worker noticed.

If the work stopped before the brief's acceptance was met, use the brief's blocked or partial form and do not present it as finished. Reply with the report only.
