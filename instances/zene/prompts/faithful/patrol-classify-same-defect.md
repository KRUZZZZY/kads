{# PORT patrol.classify-same-defect from prompts/legacy/patrol/classify-same-defect.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: this prompt judges a PAIR of findings; a KADS unit is one cluster. unit.data.finding_a and unit.data.finding_b (each text cut to 2500 chars) must be supplied by a pair-shaped unit or a dedicated step. The same question text is dedup.QUESTION (dedup.py:30-32) and triage_new.SAME_QUESTION; it is ported once, here (the other patrol worker's dedup port, if any, holds the same text). #}
{# Contract: Clef answers same (noul probability). classify.py joins a pair into one cluster at >= 0.85. #}
STATE
{% if unit.data.finding_a is defined %}finding_a: {{ unit.data.finding_a }}
{% endif %}{% if unit.data.finding_b is defined %}finding_b: {{ unit.data.finding_b }}
{% endif %}
QUESTIONS
same (type noul): Do the two findings describe the SAME root cause in the SAME place? Shared file, theme, symptom or proposed fix alone is insufficient. Distinct operations or independent defects count as different. Judge original claims regardless of whether fixed.
