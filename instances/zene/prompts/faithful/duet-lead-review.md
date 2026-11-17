{# PORT duet.lead_review from prompts/legacy/duet/lead-review.txt (the KILLED note is duet.worker_killed_note, prompts/legacy/duet/worker-killed-note.txt) #}
{# PORT-GAP: CONTEXT dropped: it is the lead-context digest, now agents/duet-context.md (rendered only when the lead session is not resumed), composed before this prompt. #}
{# PORT-GAP: ID (packet id), PACKET (the packet JSON, indent=1), HANDOFF (the worker's final message clipped to [limits].handoff_chars), STAT (git diff --stat vs the packet's base, untracked files and commit list), DIFF (git diff clipped to [limits].review_diff_chars) and QUEUE (remaining packets as 'id: goal[:80]' joined by ', ') are runtime values computed by the duet engine from git and the worker's output; no context key. Mapped to unit.data.packet_id, packet, handoff, diff_stat, diff, queue (guarded; QUEUE falls back to 'none'). The KADS side needs a duet engine that fills these. #}
{# PORT-GAP: KILLED is '' unless the worker was stopped early (wres.killed); mapped to the guarded block on unit.data.worker_stopped (the stop reason). #}
{# PORT-GAP: The verdict shape is the lead review's own JSON (verdict next|done|blocked, notes, packets, keep_queue). Kept literal. #}
Packet {% if unit.data.packet_id is defined %}{{ unit.data.packet_id }}{% endif %} came back from the worker.

<packet>
{% if unit.data.packet is defined %}{{ unit.data.packet }}{% endif %}
</packet>

<worker_report>
{% if unit.data.handoff is defined %}{{ unit.data.handoff }}{% endif %}
</worker_report>
{% if unit.data.worker_stopped is defined %}
NOTE: duet stopped the worker early ({{ unit.data.worker_stopped }}); treat the packet as partial. Whatever it had not committed is in the diff below or lost. Do not re-issue the whole packet: check git log/status, then send only what is missing, split into smaller packets that each commit when green.
{% endif %}
<diff_stat since this packet started>
{% if unit.data.diff_stat is defined %}{{ unit.data.diff_stat }}{% endif %}
</diff_stat>

<diff>
{% if unit.data.diff is defined %}{{ unit.data.diff }}{% endif %}
</diff>

Remaining planned packets: {% if unit.data.queue is defined %}{{ unit.data.queue }}{% else %}none{% endif %}

Check the result against the packet and the brief. Where the report or the diff is not enough evidence, read the files or logs yourself: trust evidence, not claims.

Before you say done: for each test or checker the worker added, find the evidence that it fails with the product change reversed (or on a mutated input), and that it exercises the surface the acceptance criterion names. A green test with no such evidence is not verification: put a packet for it first.

Reply with exactly one JSON object and nothing else, as short as possible:
{"verdict": "next" | "done" | "blocked", "notes": "<= 2 sentences", "packets": [ ...packets to run next, only if needed... ], "keep_queue": true | false}
- next: continue. Put any fix for this packet first in "packets". keep_queue false drops the remaining planned packets.
- done: the whole task is complete and verified the way the brief demands; the final report comes next.
- blocked: it cannot be finished; say why in notes.
