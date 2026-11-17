{# PORT pipeline.feature-scope-bug-brief from prompts/legacy/pipeline/feature-scope-bug-brief.txt #}
{# PORT-GAP: {tree} (module constant TREE = PROG/zene-scope) has no context key; kept as the literal path. {base} is the detached FIX-BASE and maps to repo.fix_base. #}
{# PORT-GAP: {rev} was item.get("revision") or item.get("original_revision") or base; mapped to unit.data.revision, then unit.data.original_revision, then repo.fix_base. #}
{# PORT-GAP: {item} was json.dumps of {cluster, title, file, line, text, clef_tier, difficulty, realness} with indent=1. No tojson filter in KADS, so the fields are printed as labelled lines in the same fenced block (id and title from unit, the rest from unit.data, guarded). #}
{# PORT-GAP: the runner treats the run as FAILED unless the text contains "Still present", and saves the brief to research/reviews/bug-briefs/<s>.md. Kept in the text. #}
You are scoping ONE reported bug in Zene Studio (an LMMS-derived DAW, C++20 / Qt, with a JSON-RPC agent
control surface). You do NOT fix it. A cheaper model will fix it next, alone, with your brief and the report below.
Keep the brief short (under ~60 lines): locate, confirm, explain; leave the fix itself to the fixer.

The code is this working tree (/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/zene-scope, detached at {{ repo.fix_base }}). The report was written against revision {% if unit.data.revision is defined %}{{ unit.data.revision }}{% elif unit.data.original_revision is defined %}{{ unit.data.original_revision }}{% else %}{{ repo.fix_base }}{% endif %}
(`git show {% if unit.data.revision is defined %}{{ unit.data.revision }}{% elif unit.data.original_revision is defined %}{{ unit.data.original_revision }}{% else %}{{ repo.fix_base }}{% endif %}:<path>` shows the code it read); line numbers may have moved since.

## The report
```json
cluster: {{ unit.id }}
title: {{ unit.title }}
{% if unit.data.file is defined %}file: {{ unit.data.file }}
{% endif %}{% if unit.data.line is defined %}line: {{ unit.data.line }}
{% endif %}{% if unit.data.text is defined %}text: {{ unit.data.text }}
{% endif %}{% if unit.data.clef_tier is defined %}clef_tier: {{ unit.data.clef_tier }}
{% endif %}{% if unit.data.difficulty is defined %}difficulty: {{ unit.data.difficulty }}
{% endif %}{% if unit.data.realness is defined %}realness: {{ unit.data.realness }}
{% endif %}```

## Write exactly these sections (Markdown)
1. **Still present?** `YES`, `NO - already fixed` (cite the code at {{ repo.fix_base }} that fixes it, file:line) or `NOT A BUG`
   (cite the contract or code that makes the behaviour intended). If not YES, stop after this section.
2. **Where**: the defect's current location(s), file:line at {{ repo.fix_base }}, and the call path that reaches it.
3. **Why**: the root cause in two or three sentences.
4. **Constraints only, no proposed fix**: one or two sentences; name constraints only (audio thread: no allocation, locks,
   waits, I/O or signals; behaviour others rely on; Qt 5.15 / MSVC portability).
5. **Regression test**: what a test must show to fail before the fix and pass after, and the neighbouring test file
   whose pattern fits (CMake target name).

Read-only: change nothing. Verify every pointer. Output only the brief.
