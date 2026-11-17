{# PORT duet.lead_plan from prompts/legacy/duet/lead-plan.txt (the resumed-round prefix is duet.plan_resumed_prefix, prompts/legacy/duet/plan-resumed-prefix.txt) #}
{# PORT-GAP: ROLE dropped: the lead-role text is agents/duet-lead.md, composed before this prompt. Python put the resumed-round prefix BEFORE that role text; KADS puts agent text first, so the prefix now follows it. #}
{# PORT-GAP: The resumed-round prefix is conditional on Duet.resumed (HAIKU_RESUME); no context key. unit.data.lead_resumed (guarded) switches it on. #}
{# PORT-GAP: BRIEF is the task brief of the duet run; mapped to unit.data.brief (guarded). #}
{# PORT-GAP: MAX_PACKETS is [limits].max_packets_per_plan (default 6); no context key; unit.data.max_packets_per_plan (guarded, else 6). #}
{# PORT-GAP: The reply shape is the lead plan's own JSON (verdict plan|blocked, summary, packets, blocked_reason). It is kept literal; if the KADS role declares an output schema for it, {{ schema }} could replace the literal line. #}
{% if unit.data.lead_resumed is defined %}A new round: the brief below supersedes your earlier instructions where they differ (it usually carries the review of your team's last round).

{% endif %}The task brief:
<brief>
{% if unit.data.brief is defined %}{{ unit.data.brief }}{% endif %}
</brief>

Read what you need, then plan. Include as packets the verification the brief demands (regression first where it asks for RED/GREEN evidence, tests, gates, evidence for the report). Testing rules (Luna sent work back as test-proves-nothing or not-fixed-because-untested on Q050-356, Q050-155.3, Q050-505 in one day): every new or changed test must fail with the product change reversed, so plan a packet that reverses the change and shows the test RED (record the command and exit code); a checker must be run against a deliberately mutated input for each acceptance detail it claims to enforce; a test for a race or threading fix must force the interleaving deterministically (no sleeps or luck); a test must go through the surface the acceptance criterion names (the real UI/edit path, display-rate polling that checks the values change), not a side door that only shares the same name. Later packets can be added after each review, so plan only as far as you can see clearly; at most {% if unit.data.max_packets_per_plan is defined %}{{ unit.data.max_packets_per_plan }}{% else %}6{% endif %} packets now.

Reply with exactly one JSON object and nothing else:
{"verdict": "plan" | "blocked", "summary": "<= 3 sentences: the approach", "packets": [ ...packets... ], "blocked_reason": "only if blocked"}
