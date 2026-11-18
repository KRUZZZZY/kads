{# PORT duet.lead_review from prompts/legacy/duet/lead-review.txt (the KILLED note is duet.worker_killed_note, prompts/legacy/duet/worker-killed-note.txt). Optimised in step 2 (see spec/PROMPT-PORT.md, "Optimisation notes: duet-lead-review"). -#}
{# D-61: the duet runner renders this file for each packet review when the agent's duet_prompts names it. duet.brief is the task brief; duet.lead_resumed is set when the lead session is continued (the brief is then not repeated). duet.packet_id, packet, handoff (clipped to [limits].handoff_chars), diff_stat, diff (clipped to [limits].review_diff_chars), queue and worker_stopped are computed by the duet engine. duet.history (the packet history before this packet, one line each) is shown to a fresh lead only, as PY lead-context did (D-70). -#}
{# PORT-GAP: the verdict shape is the lead review's own JSON (verdict next|done|blocked, notes, packets, keep_queue), kept literal. -#}
{% if duet.lead_readonly is defined %}{% include "agents/duet-lead-readonly.md" %}
{% endif -%}
{% if duet.lead_resumed is not defined and duet.brief is defined %}<brief>
{{ duet.brief }}
</brief>

{% endif %}{% if duet.lead_resumed is not defined and duet.plan is defined %}
(This is a fresh session: earlier lead turns were in another session. The plan summary and the packet history so far follow.)

Plan summary: {{ duet.plan }}

Packet history:
{{ duet.digest }}

{% endif %}Packet {% if duet.packet_id is defined %}{{ duet.packet_id }}{% endif %} came back from the worker.

<packet>
{% if duet.packet is defined %}{{ duet.packet }}{% endif %}
</packet>

<worker_report>
{% if duet.handoff is defined %}{{ duet.handoff }}{% endif %}
</worker_report>
{% if duet.worker_stopped is defined %}
NOTE: duet stopped the worker early ({{ duet.worker_stopped }}). Treat the packet as partial. Whatever the worker had not committed is in the diff below, or lost. Do not re-issue the whole packet. Check git log and status, then send only what is missing, split into smaller packets that each commit when green.
{% endif %}
<diff_stat since this packet started>
{% if duet.diff_stat is defined %}{{ duet.diff_stat }}{% endif %}
</diff_stat>

<diff>
{% if duet.diff is defined %}{{ duet.diff }}{% endif %}
</diff>

Remaining planned packets: {% if duet.queue is defined %}{{ duet.queue }}{% else %}none{% endif %}

This turn: decide what happens next. Check the result against the packet and the brief. The worker's report is a claim; the diff, the commits and the logs are the evidence. Where they are not enough, read the files or logs yourself.

Send back every correctness problem you find in the diff, small ones included, as a fix packet. Do not keep only the serious ones: a reviewer after you sees the whole diff, and a problem you let through costs a full round later. A change in the diff that the packet did not ask for is such a problem; send a packet that takes it out.

Before you say done, check the tests. For each test or checker the worker added, find evidence that it fails with the product change reversed (or on a mutated input), and that it exercises the surface the acceptance criterion names. A green test without that evidence does not verify anything. Put a packet for it first.

Where the brief asks for a proof manifest, done also needs that file to exist at the path the brief gives, with the brief's field names, naming a commit that holds the last product change. A check reads it when the run ends and sends the whole result back if it does not fit.

Reply with exactly one JSON object and nothing else, as short as possible:
{"verdict": "next" | "done" | "blocked", "notes": "<= 2 sentences", "packets": [ ...packets to run next, only if needed... ], "keep_queue": true | false}
- next: continue. Put any fix for this packet first in "packets". keep_queue false drops the remaining planned packets.
- done: the whole task is complete and verified the way the brief demands. The final report comes next.
- blocked: it cannot be finished. Say why in notes, with what you checked. Blocked is the right answer when it is true; a done that the evidence does not carry comes back from review.
