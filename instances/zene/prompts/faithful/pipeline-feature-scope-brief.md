{# PORT pipeline.feature-scope-brief from prompts/legacy/pipeline/feature-scope-brief.txt #}
{# PORT-GAP: {tree} (module constant TREE = PROG/zene-scope, a code-only detached worktree) and {prog} (PROG, the program workspace holding plans/ and research/) are module constants with no context key; kept as the literal paths. {base} (the detached FIX-BASE) maps to repo.fix_base. #}
{# PORT-GAP: {reviews} (up to the last 4 paths of qa/reviews/<qid>.r*.md, else "none") and {members} (member_ids joined with ", ", else "-") are computed by scope(); mapped to unit.data.reviews and unit.data.member_ids, guarded. member_ids is assumed to be a list. #}
{# PORT-GAP: {unit} was json.dumps({"queue_id": q, **u}, indent=1), every queue field of plans/queue-050.jsonl. No tojson filter in KADS, so the known fields are printed as labelled lines inside the same fenced block; any other unit.data field is dropped. #}
{# PORT-GAP: the branch name feat/050-{qid}-oc is a legacy branch template; the KADS equivalent is repo.toml [branches].feature ("feat/{id}"), which is not in the context. Kept literal with unit.id. #}
{# PORT-GAP: the file names its own output (research/reviews/feature-briefs/<qid>.md written by the runner); the runner checks that the text contains "Scope verdict" and that a SPLIT brief ends with the fenced {"split": [...]} block. Both contracts are kept in the text. #}
You are scoping ONE feature unit of Zene Studio (an LMMS-derived DAW, C++20 / Qt, GPLv2+, with an agent
control surface: JSON-RPC commands registered in ControlRegistry and exposed to agents over MCP). You do NOT implement
it. A cheaper model (or Claude) will implement it next, alone, with only your brief, the project rules and the unit
below. Give it the WHAT and the WHERE, and leave the HOW open: the implementer is expected to make its own design
choices (UI layout, naming, internal structure, algorithm) and may depart from your suggestions whenever it still meets
the outcome and the rules. Be concrete about behaviour and about existing code; be light about design. Verify every
pointer, and keep the brief under ~150 lines.

The code to read is this working tree (/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/zene-scope, detached at {{ repo.fix_base }}). Planning material (read what is relevant):
- /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans/SPEC-050.md (0.5.0 spec), /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans/PLAN-050-MASTER.md, /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans/QUEUE-050.md (the unit list
  with context), /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/research/ableton-gap/SPEC-zene-studio.md (product spec); grep /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/research and
  /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans for the unit's member ids ({% if unit.data.member_ids is defined %}{{ unit.data.member_ids | join(", ") }}{% else %}-{% endif %}) and title words to find where the requirement came from.
- Owner UX decisions: grep /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans for the area.
- Docs of units already built, as examples of finished work: /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/zene-scope/docs/050-features/*.md.
- Reviews of previous failed attempts at this unit, if any: {% if unit.data.reviews is defined %}{{ unit.data.reviews }}{% else %}none{% endif %}
- A previous attempt's commits, if any: `git log --oneline {{ repo.fix_base }}..feat/050-{{ unit.id }}-oc` / `git diff {{ repo.fix_base }}...feat/050-{{ unit.id }}-oc`
  (the next implementer continues on that branch: say what of it to keep and what is wrong, per the reviews).

## The unit
```json
queue_id: {{ unit.id }}
title: {{ unit.title }}
{% if unit.data.goal is defined %}goal: {{ unit.data.goal }}
{% endif %}{% if unit.data.acceptance is defined %}acceptance: {{ unit.data.acceptance }}
{% endif %}{% if unit.data.size is defined %}size: {{ unit.data.size }}
{% endif %}{% if unit.data.area is defined %}area: {{ unit.data.area }}
{% endif %}{% if unit.data.why is defined %}why: {{ unit.data.why }}
{% endif %}{% if unit.data.member_ids is defined %}member_ids: {{ unit.data.member_ids }}
{% endif %}{% if unit.data.depends_on is defined %}depends_on: {{ unit.data.depends_on }}
{% endif %}```

## Write the brief in exactly these sections (Markdown)
1. **Outcome**: what a musician sees and does when this is done (2-6 concrete scenarios, GUI and agent), and what is
   explicitly out of scope. Resolve vague words in the goal into checkable behaviour.
2. **Already there**: what of this exists today (partially or fully), with file:line. If the unit is already done,
   say so and stop after section 6.
3. **Build on**: the existing code to reuse, each with file:line and one line on how: the closest finished feature to
   copy the pattern from (command registration + schema + reversibility class, undo step, GUI menu/action wiring,
   project save/load, the matching test); helpers and models to call instead of writing new ones.
4. **Constraints and uncertainty**: state verified compatibility/realtime/portability requirements and what
   remains uncertain. Do not prescribe a solution, likely fix, algorithm, patch or implementation design.
5. **Test plan**: one row per acceptance criterion: what must be proven, the kind of test (QtTest unit /
   control-socket transcript test / render comparison) and the neighbouring test file whose pattern fits. Name the
   CMake targets and plug-in modules a test needs. The implementer designs the actual tests.
6. **Scope verdict**: one of `OK`, `SPLIT` (too big for one attempt: propose the split), `ALREADY-DONE`, or
   `UNCLEAR` (list the decisions a human must make), then size (S/M/L) and the 3 most likely ways an implementer
   gets it wrong. For `SPLIT`, end the brief with ONE fenced json block the queue turns into stages, each small
   enough for one attempt, independently mergeable and useful on its own, in build order (2-4 stages):
   ```json
   {"split": [{"title": "...", "goal": "...", "acceptance": ["...", "..."]}, ...]}
   ```
   Together the stages must cover every acceptance criterion of the unit.

Read-only: change nothing. Verify file:line pointers against this tree before writing them. Output only the brief.
