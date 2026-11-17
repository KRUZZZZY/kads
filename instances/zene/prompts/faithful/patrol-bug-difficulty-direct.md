{# PORT patrol.bug-difficulty-direct from prompts/legacy/patrol/bug-difficulty-direct.txt #}
{# PORT-GAP: the legacy call is a structured request to the local Clef endpoint /v1/systemone: JSON {model: clef-flash, state: {...}, questions: {...}} and the answers come back as JSON (noul = probability 0..1, score = index into criteria). KADS prompts are text, so this port renders the state fields and the questions as labelled text in the same order; the step that sends it must build the structured body and parse the answers (a Clef/systemone agent kind). #}
{# PORT-GAP: Python cuts and builds some state values before sending (text truncation, classify.source_context line-numbered excerpts, git show output). Those are preprocessing steps; this port expects the already-prepared string in the named unit.data field. #}
{# PORT-GAP: CTX is bug_urgency_sort.CTX, a module constant with no context key (kept literal; the same text is used by the bug-urgency prompts). The 'bug' string in Python is text(item): the bug text with a leading 'BUG <n>:' removed and all whitespace collapsed to single spaces, then the whole 'title. File: file. body' string cut to 900 chars; that collapsing and cut are preprocessing the step must do, here unit.data.text is expected to be the collapsed body. A missing file renders '?' as in Python. #}
{# Contract: Clef answers n_hard, n_simple, n_conc, n_multi, n_test (noul probabilities). score = mean of the five answers with n_simple inverted (1 - p); 0 = easy, 1 = hard. Ranked into a percentile per root-cause group (max over members). #}
STATE
context: Zene Studio is a large C++20/Qt digital audio workstation (an LMMS fork with realtime audio threads, plug-in hosting, undo, project files and an agent control API). One bug report follows.
bug: {{ unit.title }}. File: {% if unit.data.file is defined %}{{ unit.data.file }}{% else %}?{% endif %}. {% if unit.data.text is defined %}{{ unit.data.text }}{% endif %}

QUESTIONS
n_hard (type noul): Is this bug HARD to fix correctly: it needs deep reasoning, realtime/concurrency or audio-DSP correctness, changes across several subsystems, or subtle edge cases, so a weaker coding agent would likely fail? Judge the difficulty of a correct fix with a regression test, not importance.
n_simple (type noul): Is the correct fix a small local change (a guard, a missing check, a one-line type or constant) in one function that a weak coding agent can make and test easily?
n_conc (type noul): Does fixing this bug require reasoning about threads, locks, lifetimes, ownership or realtime constraints?
n_multi (type noul): Would a correct fix touch several files or subsystems, or need a design decision about behaviour?
n_test (type noul): Is it difficult to write a deterministic automated regression test for this bug (needs audio devices, GUI, timing, plug-ins or a race)?
