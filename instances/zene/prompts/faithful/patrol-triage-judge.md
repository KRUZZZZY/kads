{# PORT patrol.triage-judge from prompts/legacy/patrol/triage-judge.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: legacy first-generation triage (triage.py, superseded by classify.py); ported for completeness. unit.data.text is the finding text cut to 4000 chars and unit.data.current_code is 80 numbered lines of the file at HEAD around the finding; an absent current_code renders the literal '(the file is not in the tree any more)' as in Python (code or ...). #}
{# Contract: Clef answers still_present (noul), real (score 0..4), severity (choice: one key of the severity criteria, read as ['choice']), area (choice: one key of the area criteria). triage.rank_of = still_present * (real + 1) * (severity weight + 1) with weights crash 4, audio 3, behaviour 2, perf 1, ui 0. #}
STATE
{% if unit.data.text is defined %}finding: {{ unit.data.text }}
{% endif %}current_code: {% if unit.data.current_code is defined %}{{ unit.data.current_code }}{% else %}(the file is not in the tree any more){% endif %}

QUESTIONS
still_present (type noul): Does the current code still contain the defect the finding describes?
real (type score; criteria in order, the answer is the index 0..4: ["Almost certainly not a bug", "Unlikely to be a bug", "Plausible", "Likely a real bug", "Almost certainly a real bug"]): How likely is the finding a real bug, given the code?
severity (type choice; criteria: {"crash": "Crash, hang, memory corruption or data loss", "audio": "Wrong or glitching audio, or the realtime rule broken", "behaviour": "A feature does the wrong thing or undo is wrong", "ui": "Cosmetic or wording only", "perf": "Slowness only"}): If real, how bad is it?
area (type choice; criteria: {"engine": "Audio engine, mixer, devices, plug-in hosting", "editing": "Arranger, clips, notes, automation", "commands": "The control commands, undo journal, scripting", "interface": "Widgets, menus, dialogs, panels", "files": "Saving, loading, import, export, rendering"}): Which part of the program is it in?
