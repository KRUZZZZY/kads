{# PORT pipeline.task-prep-prompt from prompts/legacy/pipeline/task-prep-prompt.txt #}
{# PORT pipeline.task-prep-policy from prompts/legacy/pipeline/task-prep-policy.txt #}
{# PORT pipeline.task-prep-schema from prompts/legacy/pipeline/task-prep-schema.txt #}
{# PORT pipeline.task-prep-mandatory-qa from prompts/legacy/pipeline/task-prep-mandatory-qa.txt #}
{# PORT-GAP: prepare() builds one string: PROMPT + policy + "\nRequired JSON schema:\n" + json.dumps(SCHEMA) + "\nTask:\n" + json.dumps(task) + "\nMandatory QA:\n" + json.dumps(QA) + "\nRunner-verified source excerpts:\n" + json.dumps(seed_context(unit, base)). This file is that whole assembly, in that order. The owner-context prefix of prompt_context.stamp() is not ported here. #}
{# PORT-GAP: {{ schema }} is the preparation role's own output schema (task_pipeline.py:54-63). The schema text itself must be set as the role's output schema in roles.toml; the verbatim source is in prompts/legacy/pipeline/task-prep-schema.txt (Python dict source; the model saw its compact json.dumps). Python's verdict enum is READY, ALREADY_DONE, NOT_A_BUG, NEEDS_CLARIFICATION, SPLIT and code_areas maxItems is 4. If the role has no schema, {{ schema }} renders empty and the model loses the JSON shape. #}
{# PORT-GAP: "Task:" was json.dumps of {queue_id, cluster, kind, title, goal, acceptance, depends_on, text, file, line, area, member_ids, category, owner_difficulty, review_process, interaction_contract, terra_scenarios}. KADS has no tojson filter, so each field is printed on its own labelled line, only when present (all but id, kind and title are unit.data fields). The shape differs from the JSON dump. #}
{# PORT-GAP: "Mandatory QA:" was json.dumps(QA), a list of 7 literal strings (module constant QA, task_pipeline.py:25-31). Kept literal as a numbered list; the same text is also stored in the packet as mandatory_qa. #}
{# PORT-GAP: "Runner-verified source excerpts" are computed by seed_context(unit, base): up to 4 {path, line_start, line_end, source} entries from git show <base>:<path> around pointers found in the old brief. No context key carries them; KADS must put them in unit.data.source_excerpts (pre-serialised). #}
{# PORT-GAP: the checkout path {TREE} (module constant PROG/zene-task-prep, a read-only detached copy) has no context key; kept as the literal. {base} is the promoted FIX-BASE and maps to repo.fix_base. #}
Prepare ONE Zene Studio task. Read-only: do not edit, run builds or tests, commit, or implement.
Read the task, relevant project rules/contracts, the named code and nearby tests in this checkout.
Return ONLY JSON with: synopsis (concise user-visible problem/outcome), evidence (observed facts),
likely_cause (hypothesis, or null for a feature; distinguish uncertainty from verified evidence),
code_areas ([{path, line_start, line_end, reason}]), qa_requirements ([strings]),
constraints ([strings]), verdict (READY, ALREADY_DONE, NOT_A_BUG, NEEDS_CLARIFICATION or SPLIT),
and questions ([strings]). Code areas must be verified existing tracked paths with real line numbers.
For a feature describe required behavior and likely relevant code, not a likely bug.
Include all acceptance criteria and the supplied QA requirements. Identify likely defects but do NOT
prescribe a fix, patch, algorithm, design or implementation approach. The implementer owns the solution.
Use an independently testable scope. If evidence is insufficient, say so; never invent file pointers.
Implementation design, algorithms, naming and test-framework choices belong to the implementer and are NOT
reasons to block preparation. Use NEEDS_CLARIFICATION only for an actual contradictory/missing user-visible
requirement; otherwise use READY and state non-blocking uncertainty. For a split stage scope only that stage.
This is bounded task preparation, not exhaustive research. Use at most EIGHT tool calls and at most FOUR
code areas. Prefer the runner-verified source excerpts below; inspect only the missing relevant functions/tests.
Stop searching and emit the JSON before the tool budget runs out. If uncertainty remains, state it in evidence
and questions. Do not attempt to solve the feature. All acceptance/mandatory QA is preserved by the runner.
Use read-only file inspection commands only. Keep the JSON under 10,000 characters.

Current owner policy (2026-11-10): this checkout {{ vars.product_root | default("<product-root>") }}/zene-task-prep is a read-only copy of promoted {{ repo.fix_base }}. Claude features may proceed through the ladder while the Haiku/DeepSeek/free pool repairs Terra; all Terra promotion gates remain. Do not block on older task paths or the superseded feature pause.

Required JSON schema:
{{ schema }}
Task:
id: {{ unit.id }}
kind: {{ unit.kind }}
title: {{ unit.title }}
{% if unit.data.queue_id is defined %}queue_id: {{ unit.data.queue_id }}
{% endif %}{% if unit.data.goal is defined %}goal: {{ unit.data.goal }}
{% endif %}{% if unit.data.acceptance is defined %}acceptance: {{ unit.data.acceptance }}
{% endif %}{% if unit.data.depends_on is defined %}depends_on: {{ unit.data.depends_on }}
{% endif %}{% if unit.data.text is defined %}text: {{ unit.data.text }}
{% endif %}{% if unit.data.file is defined %}file: {{ unit.data.file }}
{% endif %}{% if unit.data.line is defined %}line: {{ unit.data.line }}
{% endif %}{% if unit.data.area is defined %}area: {{ unit.data.area }}
{% endif %}{% if unit.data.member_ids is defined %}member_ids: {{ unit.data.member_ids }}
{% endif %}{% if unit.data.category is defined %}category: {{ unit.data.category }}
{% endif %}{% if unit.data.owner_difficulty is defined %}owner_difficulty: {{ unit.data.owner_difficulty }}
{% endif %}{% if unit.data.review_process is defined %}review_process: {{ unit.data.review_process }}
{% endif %}{% if unit.data.interaction_contract is defined %}interaction_contract: {{ unit.data.interaction_contract }}
{% endif %}{% if unit.data.terra_scenarios is defined %}terra_scenarios: {{ unit.data.terra_scenarios }}
{% endif %}Mandatory QA (requirements for the implementer and the later reviewer; you do not run these):
1. Prove every acceptance criterion through its user-visible GUI/agent path.
2. Build the affected targets and run tests from build/tests; zero tests is an error.
3. For changed behavior, deterministic regression fails without the fix and passes with it.
4. Exercise ordinary, boundary, invalid-input and failure paths; document supported portability paths.
5. Preserve save/load, undo, compatibility and real-time contracts; no audio-thread allocation or locking.
6. Run unchanged quality gates, register source files and retain exact commands, logs and exit codes.
7. Independent QA verifies the evidence; never weaken assertions, tolerances, tests or gates.
Runner-verified source excerpts:
{% if unit.data.source_excerpts is defined %}{{ unit.data.source_excerpts }}{% else %}[]{% endif %}
