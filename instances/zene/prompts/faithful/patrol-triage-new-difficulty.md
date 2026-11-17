{# PORT patrol.triage-new-difficulty from prompts/legacy/patrol/triage-new-difficulty.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: unit.data fields used (queue-item data, not in the schema): revision, file, current_code, text, report_evidence, lane (the inventory item's fix-lane name such as 'script', not the KADS lane), dependency_evidence, reviewed_commit_hunks. CONTRACTS is the module constant classify.CONTRACTS, inlined. #}
{# Contract: Clef answers easy, hard, context (noul probabilities). difficulty.label: needs_context when the file path did not resolve; easy if easy>=0.85 and hard<=0.25 and context>=0.75; hard if hard>=0.75; otherwise needs_context. context_required = context < 0.75. #}
{# PORT-GAP: the questions are difficulty_v2.QUESTIONS, duplicated verbatim from patrol-difficulty-v2 (ported once there as the source; repeated here because this is the production call site). scope is triage_new.DIFFICULTY_SCOPE, a verbatim copy of the literal in difficulty_v2.py:46. prior_report_evidence is always an empty list in this call. dependency_evidence is sent only for the script lane and only when the amendments file exists. unit.data.text has Luna's 'difficulty:' line removed (clef_text). Also: triage_new only reaches this call for findings whose realness disposition is likely_open_bug or needs_context. #}
STATE
contracts: Zene verified intended contracts: saves append a provenance journal;
undo coalesces commands and reports undone_commands; mastering.run/render ACK then
complete asynchronously; boolean parameters reject fractional values invalid_args;
first save to a new path is irreversible; empty-active tempo maps persist; effect
IDs renumber after unload/undo; malformed wire lines reply with id -1. CMake requires
C++20 in both src/ and plugins/ at all five sweep revisions and the current tip;
C++17 compatibility was never required. Mixer channel
count is an unbounded vector. ALSA and JACK capture exist; PortAudio/SDL capture do
not. Offline stem separation is intentional. A missing local code excerpt cannot
prove a false positive or an already-fixed bug. Do not assume a race is reachable
without checking callers/thread ownership. Do not assume a raw pointer is unsafe
without checking its owner's lifetime. This is triage, not runtime verification.
{% if unit.data.revision is defined %}revision: {{ unit.data.revision }}
{% endif %}{% if unit.data.file is defined %}file: {{ unit.data.file }}
{% endif %}{% if unit.data.current_code is defined %}current_code: {{ unit.data.current_code }}
{% endif %}{% if unit.data.text is defined %}finding: {{ unit.data.text }}
{% endif %}prior_report_evidence: []
scope: Difficulty CONDITIONAL on the hypothesis being real. Preserving behavior means intended contracts/unrelated behavior, NOT preserving erroneous behavior. Defect correction and deterministic quick refutation are allowed. This call does not establish realness or permission to weaken tests.
{% if unit.data.lane is defined and unit.data.lane == "script" %}dependency_evidence: {% if unit.data.dependency_evidence is defined %}{{ unit.data.dependency_evidence }}{% endif %}
{% endif %}
QUESTIONS
easy (type noul): CONDITIONAL ON THIS FINDING BEING REAL: could its repair be a small local patch preserving intended contracts and unrelated behavior, with a practical deterministic regression or quick source/runtime refutation strategy? Correcting erroneous behavior is explicitly allowed. You are estimating repair scope, NOT verifying realness. An easy rating does NOT require this triage to already prove the defect. Input validation, checked arithmetic, state/result cleanup and test/gate bookkeeping with a clear local strategy are usually easy. Thread ownership architecture, RT concurrency, design/API decisions, hardware/platform dependencies, or substantial cross-component redesign are not easy.
hard (type noul): CONDITIONAL ON THIS FINDING BEING REAL: would repairing it need concurrency/lifetime architecture, RT coordination, design/API decisions, platform/hardware/dependency changes, or substantial cross-component redesign? Do not confuse uncertain realness with repair difficulty. Local bounded validation, state cleanup and deterministic test preservation can be easy even before the hypothesis has been proven.
context (type noul): Is supplied context sufficient to estimate repair scope and a regression/quick-refutation strategy? It need NOT be enough to verify that the finding is real. Uncertain realness alone is NOT missing difficulty context. Missing architecture/caller evidence matters only if it prevents estimating the repair scope or testing strategy.
