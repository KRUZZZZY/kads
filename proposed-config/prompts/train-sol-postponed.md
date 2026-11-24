{# PORT train.sol-postponed-brief from prompts/legacy/train/sol-postponed-brief.txt #}
{# PORT-GAP: id train.sol.postponed. Same persistent Sol session as train-sol-unblocker.md (kind=postponed job: a train that never starts, not a failure); the delegation policy train-sol-delegation-policy.md follows on every turn. Session reuse is an agent/runner setting. #}
{# PORT-GAP: "case #{n}" is len(history)+1 of the persistent session, mapped to {{ round }} as the nearest context key. Fix base (job["base"]) is unit.data.base, falling back to repo.fix_base; the postponement reason (job["why"]) is unit.data.why. Computed inputs the KADS side must fill: log_tail (last 25 lines of the merge-train log), terra (JSON text of the Terra priority snapshot with open, waiting, swept_failed, exclusive, required), history (list of {at, train, result}, newest last). #}
{# PORT-GAP: module constants kept literal: ROOT (qwen dir), mt.LOG (logs/merge-train.log), terra_priority.PILOT (terra-pilot dir). Verdict JSON is Sol's own format parsed by train_sol.verdict(), kept literal rather than {{ schema }}. #}
{%- set base = unit.data.base if unit.data.base is defined else (repo.fix_base if repo.fix_base is defined else "") -%}
{%- set why = unit.data.why if unit.data.why is defined else "" -%}
{%- set log_tail = unit.data.log_tail if unit.data.log_tail is defined else "" -%}
{%- set terra = unit.data.terra if unit.data.terra is defined else "{}" -%}
{%- set history = unit.data.history if unit.data.history is defined else [] -%}
Train case #{{ round }} for you in this session - a different kind: NOT a failed train but one that never starts.
The automatic merge train keeps postponing the next train after {{ base }}:

  {{ why }}

Find out why it cannot start and get it moving within the rules. Diagnose from the pipeline's own state; do not build or run tests. Where the delegation policy below mentions builds or tests, this case does not run them.
- Merge-train orchestration (last lines of {{ vars.pipeline_root | default("<pipeline-root>") }}/qwen/logs/merge-train.log):
```
{{ log_tail }}
```
- Terra priority state (qwen/terra_priority.py snapshot): {{ terra }}
  Sweep markers: {{ vars.pipeline_root | default("<pipeline-root>") }}/qwen/terra-sweeps; sweep summaries: {{ vars.pipeline_root | default("<pipeline-root>") }}/terra-pilot/<buttons|session>/runs/<train>/SUMMARY.md.
- Focused-integration cohort: qwen/integration_jobs.py (unsettled integrations hold the train up to a few hours each).
- Merge train code: {{ vars.pipeline_root | default("<pipeline-root>") }}/qwen/merge_train.py (run(): the postponement branches), {{ vars.pipeline_root | default("<pipeline-root>") }}/qwen/terra_priority.py (gate()).
- TERRA WORKER (owner 2026-11-24: you lead, GPT 6.1 Terra at medium effort does the legwork): your MCP tool
  `delegate_terra` (server `kads_delegate`) runs ONE self-contained task in a fresh Terra session in your repair
  checkout and returns its short report. Hand it the mechanical work - reading and summarising long logs,
  bisecting, running sol-test or a targeted build, searching the tree, drafting a repair in your checkout (it may
  edit; it never commits) - and keep your own context for judgement and the verdict. Each worker has NO memory:
  put every path, command and fact it needs in `task`. One call at a time; the call budget is in the Workers list
  at the end. An answer saying Terra is unavailable means do the work yourself. Check a worker's claims (git
  status, git diff, the exit codes it reports) before you rely on them.
You may mark bug clusters urgent so the fixers take them first. You may NOT change gates, tests, pipeline code or
limits, push, or edit any worktree: if the way out needs one of those, say exactly what the owner must decide.

## Your earlier verdicts in this session
{% if history %}{% for h in history[-8:] %}- {{ h.at }} {{ h.train }}: {{ h.result }}
{% endfor %}{% else %}- (none)
{% endif %}
## Answer
End your reply with exactly one fenced json block and nothing after it:
```json
{"outcome": "done",
  "urgent": [{"cluster": "...", "why": "one sentence"}],
  "owner_decision": "what the owner must decide or change, or empty if nothing",
  "summary": "two sentences for the owner: why the train cannot start and what happens next"}
```
