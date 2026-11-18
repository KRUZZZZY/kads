{# PORT duet.lead_plan from prompts/legacy/duet/lead-plan.txt (the resumed-round prefix is duet.plan_resumed_prefix, prompts/legacy/duet/plan-resumed-prefix.txt). Optimised in step 2 (see spec/PROMPT-PORT.md, "Optimisation notes: duet-lead-plan"). -#}
{# D-61: the duet runner renders this file for the lead's planning turn when the agent's duet_prompts names it. duet.brief is the task brief, duet.lead_resumed is set when the lead session is continued, duet.lead_readonly when the lead is read-only. vars.max_packets_per_plan is [limits].max_packets_per_plan. -#}
{# PORT-GAP: the lead role text is agents/duet-lead.md. Python put the resumed-round prefix before the role text; KADS puts the agent's text in the brief, so the prefix follows the read-only note here. -#}
{% if duet.lead_readonly is defined %}{% include "agents/duet-lead-readonly.md" %}
{% endif -%}
{% if duet.lead_resumed is defined %}A new round: the brief below supersedes your earlier instructions where they differ. It usually carries the review of your team's last round.

{% endif %}The task brief:
<brief>
{{ duet.brief | default("") }}
</brief>

This turn: read what you need, then give the first packets of a plan that ends with the brief's acceptance met and shown. If the brief cannot be carried out as written, say blocked and give what you checked.

Include as packets the verification the brief demands: a regression test first where it asks for RED/GREEN evidence, then tests, gates, and the evidence the report needs. Where the brief asks for a proof manifest, make writing it the last packet, after the final commit and the last green run, and give that packet the exact path, the field names from the brief, and the commands and exit codes to record. A manifest that names a commit older than the last product change is refused by a check.

Testing rules. Earlier work came back because its tests proved nothing, so every plan must meet these:
- Every new or changed test must fail with the product change reversed. Plan a packet that reverses the change and shows the test RED, with the command and its exit code.
- A checker must be run against a deliberately mutated input for each acceptance detail it claims to enforce.
- A test for a race or threading fix must force the interleaving deterministically. A sleep, or a test that passes only on a lucky schedule, does not count.
- A test must go through the surface the acceptance criterion names: the real UI or edit path, or display-rate polling that checks the values change. A side door that only shares the same name does not count.

Later packets can be added after each review, so plan only as far as you can see clearly. Give at most {% if vars.max_packets_per_plan is defined %}{{ vars.max_packets_per_plan }}{% else %}6{% endif %} packets now.

Reply with exactly one JSON object and nothing else:
{"verdict": "plan" | "blocked", "summary": "<= 3 sentences: the approach", "packets": [ ...packets... ], "blocked_reason": "only if blocked"}

Plan example (the packet fields are in the shape given in your role text):
{"verdict": "plan", "summary": "Reverse the product change first to get a RED test. Then apply the fix and run the focused tests.", "packets": [{"id": "p1", "goal": "...", "instructions": "...", "context": "...", "files": ["path:lines"], "commands": ["..."], "done_when": "...", "commit": "..."}], "blocked_reason": ""}

Blocked example, for a brief that cannot be planned because the named file is missing:
{"verdict": "blocked", "summary": "", "packets": [], "blocked_reason": "The brief names src/audio/mixer.cpp, which does not exist in the work tree (checked with ls)."}
