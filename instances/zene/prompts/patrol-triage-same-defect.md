{# PORT patrol.triage-same-defect from prompts/legacy/patrol/triage-same-defect.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: legacy triage.py pair question (different wording from the classify/dedup question: 'same defect in the same place'). Pair-shaped input as in patrol-classify-same-defect: unit.data.finding_a / finding_b, each cut to 2500 chars. #}
{# Contract: Clef answers same (noul probability); triage.py joins the pair into one cluster at >= 0.5 (after an embedding cosine >= 0.86 in the same file). #}
STATE
{% if unit.data.finding_a is defined %}finding_a: {{ unit.data.finding_a }}
{% endif %}{% if unit.data.finding_b is defined %}finding_b: {{ unit.data.finding_b }}
{% endif %}
QUESTIONS
same (type noul): Do the two findings describe the same defect in the same place?
