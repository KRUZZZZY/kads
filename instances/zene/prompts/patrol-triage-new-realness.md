{# PORT patrol.triage-new-realness from prompts/legacy/patrol/triage-new-realness.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: CONTRACTS is the module constant classify.CONTRACTS (legacy/patrol/classify-contracts.txt); it is a fixed literal with no context key, inlined here and in every other patrol port. #}
{# PORT-GAP: unit.data fields used (queue-item data, not in the schema): revision, file, current_code, original_code, text, prior_review_evidence. In Python the keys are always sent; here a missing field is simply omitted. A missing current_code renders the literal that classify.source_context returns for an unresolved source. original_code is the string 'IDENTICAL to current code' when the original equals the current file: the step must supply that literal in unit.data.original_code. #}
{# PORT-GAP: triage_new sends clef_text(f['text'])[:3000], i.e. the finding text with Luna's own 'difficulty:' line removed (regex ^[ \t]*difficulty:[^\n]*\n?, case-insensitive, multiline) so Clef's rating stays independent of Luna's. The step must strip that line before filling unit.data.text; the questions are duplicated verbatim from patrol-classify-realness. #}
{# Contract: Clef answers real (score 0..4), still_present, false_positive, already_fixed (noul probabilities). classify.disposition thresholds: false_positive>=0.75 and real<=1.5 -> likely_false_positive; already_fixed>=0.75 and still_present<=0.25 and real>=2 -> already_fixed; still_present>=0.75 and real>=3 and false_positive<=0.25 -> likely_open_bug; otherwise needs_context. #}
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
{% if unit.data.revision is defined %}current_revision: {{ unit.data.revision }}
{% endif %}{% if unit.data.file is defined %}file: {{ unit.data.file }}
{% endif %}current_code: {% if unit.data.current_code is defined %}{{ unit.data.current_code }}{% else %}SOURCE NOT RESOLVED: return needs_context, not a false-positive verdict.{% endif %}
{% if unit.data.original_code is defined %}original_code: {{ unit.data.original_code }}
{% endif %}{% if unit.data.prior_review_evidence is defined %}prior_review_evidence: {{ unit.data.prior_review_evidence }}
{% endif %}{% if unit.data.text is defined %}finding: {{ unit.data.text }}
{% endif %}
QUESTIONS
real (type score; criteria in order, the answer is the index 0..4: ["Almost certainly not a bug", "Unlikely to be a bug", "Plausible", "Likely a real bug", "Almost certainly a real bug"]): How likely is the ORIGINAL finding a real bug, given the original code and intended contracts? An intended behaviour or unsupported C++17 build assumption is not a bug. Later repairs do not make an originally real bug false.
still_present (type noul): Does the current code still contain the defect this finding describes?
false_positive (type noul): Is the original finding a false positive, contradicted by the original code or an explicit intended contract? Insufficient context alone is not evidence that the report is false.
already_fixed (type noul): Was the original defect real but demonstrably repaired in the current code? Require evidence of a repair; do not equate an original false positive with already fixed.
