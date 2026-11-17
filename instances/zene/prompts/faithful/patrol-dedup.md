{# PORT patrol.dedup from prompts/legacy/patrol/dedup.txt #}
{# PORT-GAP: the receiver is local Clef (clef-flash, /v1/systemone), a structured-question model, not a chat role. Legacy request: state={finding_a, finding_b} (each findings[x]["text"][:2500]) and questions={same:{type:"noul", instructions:QUESTION}}; the answer is a probability read from answers.same.noul. KADS needs a structured-question (probability) role; here the question text is kept verbatim and the state is rendered as two labelled blocks. #}
{# PORT-GAP: pair inputs have no context key: finding_a / finding_b -> unit.data.finding_a / unit.data.finding_b (truncated to 2500 chars by the caller). #}
{# CONTRACT: answer is one probability (type "noul") that the two findings are the same defect; it is judged only for same-file pairs whose embedding cosine lies between lo and hi. #}
finding_a:
{% if unit.data.finding_a is defined %}{{ unit.data.finding_a }}{% endif %}

finding_b:
{% if unit.data.finding_b is defined %}{{ unit.data.finding_b }}{% endif %}

Question "same" (noul, answer with a probability): Do the two findings describe the SAME root cause in the SAME place? Shared file, theme, symptom or proposed fix alone is insufficient. Distinct operations or independent defects count as different. Judge original claims regardless of whether fixed.
