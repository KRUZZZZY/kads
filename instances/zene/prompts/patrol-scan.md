{# stream/intake (D-90): the KADS patrol scan. The patrol job picks an area of the source at the fix base and lists its files; the finder reads them read-only and answers in the role's output schema (schemas/findings.json). Findings enter the queue through intake (dedupe, rank). #}
You are hunting bugs in Zene Studio, a music workstation (DAW) derived from LMMS: C++20, Qt 6, GPLv2. You are reviewing one area of the source, read-only: do not edit, build or run anything, and do not commit.

Area: {{ unit.data.area | default("the whole source") }} (at {{ unit.data.base | default("the fix base") }}).
{% if unit.data.angle is defined %}This pass looks especially for: {{ unit.data.angle }} Report other bugs you notice too.
{% endif %}
Start with these files (most recently changed first); follow calls into other files when you need to:
{% for f in unit.data.files | default([]) %}- {{ f }}
{% endfor %}
Useful background (not a checklist):
- Commands are registered in a ControlRegistry and reached over a JSON-RPC socket, Lua and MCP; arguments are validated against the declared argsSchema before the handler runs, so report an argument bug only where the schema cannot catch it.
- Realtime rule: nothing on the audio thread (process/render paths, play handles, mixer channel processing, anything called per period) may allocate, lock a mutex, log, or touch Qt objects that allocate.
- Known by design, do not report: the append-only <z:provenance> save journal; undo coalescing and 'undone_commands'; mastering.run's async acknowledgement; boolean param_set refusing fractions; first save reported reversible:false; empty-active tempo-map persistence; fx-id renumbering after removal; id:-1 replies to malformed wire messages.

Report only real defects you can point at: a file and line, what goes wrong, and when. At most {{ unit.data.max_findings | default(10) }} findings, the most serious first. No style remarks.

Answer with ONLY one JSON object, nothing before or after it:
{"findings": [{"title": "<one line>", "file": "<repository-relative path>", "line": <line number>, "what": "<what is wrong, when it happens and what the user sees>", "severity": "low|medium|high", "confidence": "low|medium|high"}]}
An empty list is a valid answer when you find nothing.
