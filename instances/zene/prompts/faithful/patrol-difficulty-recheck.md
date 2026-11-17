{# PORT patrol.difficulty-recheck from prompts/legacy/patrol/difficulty-recheck.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: unit.data fields used (queue-item data, not in the schema): revision, file, current_code, text, report_evidence, lane (the inventory item's fix-lane name such as 'script', not the KADS lane), dependency_evidence, reviewed_commit_hunks. CONTRACTS is the module constant classify.CONTRACTS, inlined. #}
{# Contract: Clef answers easy, hard, context (noul probabilities). difficulty.label: needs_context when the file path did not resolve; easy if easy>=0.85 and hard<=0.25 and context>=0.75; hard if hard>=0.75; otherwise needs_context. context_required = context < 0.75. #}
{# PORT-GAP: the questions are difficulty.QUESTIONS (the v1 questions, legacy/patrol/difficulty-v1.txt), repeated here verbatim because a Clef call needs state and questions together. unit.data.text is item['text'] followed by up to 16 anchor lines (hunk headers and added lines in backticks) built from the patch; unit.data.reviewed_commit_hunks is the patch cut to 16000 chars. #}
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
{% endif %}{% if unit.data.reviewed_commit_hunks is defined %}reviewed_commit_hunks: {{ unit.data.reviewed_commit_hunks }}
{% endif %}{% if unit.data.text is defined %}finding: {{ unit.data.text }}
{% endif %}{% if unit.data.report_evidence is defined %}prior_report_evidence: {{ unit.data.report_evidence }}
{% endif %}task: Difficulty recheck with additional exact reviewed hunk evidence. Diff may include removed code; current pinned source is authoritative. Do not dismiss cases merely because first-pass context was insufficient. Easy still requires local deterministic patch and meaningful runnable red/green regression; architecture, concurrency, RT coordination, design decisions remain hard.
{% if unit.data.lane is defined and unit.data.lane == "script" %}dependency_evidence: {% if unit.data.dependency_evidence is defined %}{{ unit.data.dependency_evidence }}{% endif %}
{% endif %}
QUESTIONS
easy (type noul): Can this finding be repaired with a small local deterministic behaviour-preserving patch and a practical failing-then-passing regression in this Linux Qt6 tree? Answer yes ONLY if code supplied establishes a concrete defect and patch. Thread ownership, realtime concurrency, design/API contract changes, platform hardware, external dependencies, lifecycle architecture, or missing callers are NOT easy.
hard (type noul): Does repairing this finding require concurrency/lifetime architecture, real-time coordination, design/API decisions, platform hardware or dependency changes, substantial cross-component work? Local input validation/arithmetic/serialization bounds with clear existing contracts are usually easy.
context (type noul): Is supplied code and evidence enough to confidently decide difficulty and identify a concrete regression strategy? Missing relevant callers/contracts/lifetime evidence means no. Prior model reports are hypotheses, not proof.
