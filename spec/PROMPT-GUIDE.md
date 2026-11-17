# Prompt-writing guide for the pipeline roles (from Anthropic's published guidance)

Compiled 2026-11-17. Scope: Claude-model prompts for scan, triage, implement (lead + helper),
review, integrate, and merge-train supervisor roles. Headless, sandboxed git worktrees,
MCP tools to an orchestrator, schema-valid JSON out.

Verification legend: [P] = read on a primary Anthropic page this session (platform.claude.com /
code.claude.com pages came back as raw markdown; anthropic.com/engineering pages came back
through the fetch tool's summarizer, so treat their wording as paraphrase, not quotes).
[U] = unverified / my inference, not stated by Anthropic.
Not covered: Luna / GPT-family prompts (non-Anthropic; nothing here is verified for them).
Gaps: the platform.claude.com docs show no dates (they mention API version 2026-10-21 and
2026-08 beta headers, so they are current as of late 2026). Two long pages (sub-agents,
structured outputs) were truncated by the fetcher; Fable 5.1 was read by section.
No search tool failed. I did not read the Opus 5.5 page, the context-editing / compaction
docs, the memory-tool docs, or anthropic.com/news posts.

## (a) Sources

| Title | URL | Date | Takeaway |
|---|---|---|---|
| Prompting best practices (all current models) | https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices | undated, current (lists Fable 5.2, Opus 5.5, Sonnet 5.5, Haiku 5.5) | Be explicit, give the why, XML sections, state tracking via JSON + notes + git, soften aggressive language, scope and anti-hardcoding prompts. |
| Prompting Claude Fable 5 | .../prompt-engineering/prompting-claude-fable-5 | undated | Audit progress claims against tool results; fresh-context verifier subagents beat self-critique; state boundaries; autonomous-pipeline "don't ask permission" reminder; old skills are too prescriptive. |
| Prompting Claude Fable 5.2 | .../prompting-claude-fable-5-2 | undated | Finish the whole task; "never" is read as absolute; caution accumulates in notes; say who owns the code; set subagent expectations; remove stale instructions. |
| Prompting Claude Fable 5.1 | .../prompting-claude-fable-5-1 | undated | Keep history append-only; what a compaction summary must preserve; keep changes and tests to what the task asks. (read in part) |
| Prompting Claude Sonnet 5.5 | .../prompting-claude-sonnet-5-5 | undated | Effort calibration; carry work through at low/medium effort; run a real check before "done"; JSON-on-reasoning caveats; max_tokens = failed. |
| Prompting Claude Haiku 5.5 | .../prompting-claude-haiku-5-5 | undated | Early stopping in long prompts; real-check paragraph; JSON + tools needs adaptive thinking or forced tool_choice. |
| Prompting Claude Opus 5 | .../prompting-claude-opus-5 | undated | Do not say "only report high severity" in review; remove explicit verify steps; cap subagent spawning; no "double-check". |
| Structured outputs | https://platform.claude.com/docs/en/build-with-claude/structured-outputs | undated (truncated) | Schema-constrained JSON; unsupported keywords (min/max, recursion, external $ref); strict tool use; first-use grammar latency. |
| Best practices for Claude Code | https://code.claude.com/docs/en/best-practices | undated | Give a pass/fail check; rules that cannot bend belong in hooks/deny rules, not emphasis; fresh reviewer; "What you can stop doing" table. |
| Sub-agents (Claude Code) | https://code.claude.com/docs/en/sub-agents | undated (truncated) | Subagent gets only its own prompt + cwd, not your conversation; tools allowlist enforced by harness; results return as summary. |
| Effective context engineering for AI agents | https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents | 2025-09-29 | Right-altitude prompts, minimal then add; just-in-time retrieval; compaction tuned for recall; notes outside context; sub-agents return 1-2k token summaries. |
| Writing effective tools for agents | https://www.anthropic.com/engineering/writing-tools-for-agents | 2025-09-11 | Describe tools like to a new hire; unambiguous params; consolidated tools; actionable errors; response_format; cap response size. |
| How we built our multi-agent research system | https://www.anthropic.com/engineering/multi-agent-research-system | 2025-06-13 | Brief subagents with objective, output format, tool guidance, boundaries; embed effort scaling; judge outcomes not paths. |
| Building effective agents | https://www.anthropic.com/engineering/building-effective-agents | 2024-12-19 (page says tooling since changed) | Simplest thing that works; gates between chained steps; check ground truth each step; stop conditions; poka-yoke tools. |
| Effective harnesses for long-running agents | https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents | 2025-11-26 | JSON feature list with a `passes` flag; one feature per session; startup routine; "unacceptable to remove or edit tests". |
| Beyond permission prompts: Claude Code sandboxing | https://www.anthropic.com/engineering/claude-code-sandboxing | 2025-10-20 | Filesystem + network isolation at OS level beats per-action approval; no prompt-level guidance. |

## (b) Rules (each: why; example where useful)

1. **State the task, the done-condition, and the scope in the first paragraph.** Why: models are
   "brilliant new employees without your context"; the colleague test: would a cold reader be
   confused? [P best-practices]
   Before: `Fix the flaky test.` After: `Test X fails ~1 in 5 under -j8. Find the root cause in src/audio/, fix it, show the 20-run pass log. Do not edit the test.`
2. **Give the reason behind every constraint.** Why: the model generalises from the reason; "NEVER use
   ellipses" is weaker than "read aloud by TTS, so avoid ellipses". [P]
3. **Use plain wording; drop ALL CAPS / CRITICAL / MUST escalation.** Why: current models follow plain
   lines and over-apply emphasised ones. [P best-practices, Claude Code "stop doing" table]
   Before: `CRITICAL: you MUST ALWAYS run tests!!` After: `Run the tests that cover your change before reporting done.`
4. **Put hard rules in the harness, not only in prose.** Why: prompts are non-deterministic; "if you keep
   adding emphasis and it is still missed, it belongs in a hook". Use deny rules, sandbox, Stop hook,
   branch protection, schema validation. [P code.claude.com best-practices]
5. **Scope "never" carefully.** Why: Fable 5.2 treats any instruction containing "never" as absolute and
   asks approval too often when old "never" notes pile up. Write rules with scope + reason, and
   list the routine actions that need no approval. [P Fable 5.2]
6. **Give a pass/fail check and demand evidence.** Why: without one, "looks done" is all it has.
   `Report the command you ran and its tail output; "tests pass" alone is not evidence.` [P]
7. **Tell it to ground every status claim in this session's tool results.** Why: nearly eliminated
   fabricated reports in Anthropic testing. Use Anthropic's wording (see 'Evidence' in (c)). [P Fable 5]
8. **Require a real check before "done" (not syntax-only).** Why: at low/medium effort Sonnet/Haiku 5.5
   sometimes report done without running anything. Anthropic supplies a paragraph for it. [P Sonnet 5.5, Haiku 5.5]
9. **Bound scope; route extras to a follow-up field.** Why: models add tests, refactors, docs.
   `Found a pre-existing bug? Do not fix it here; report it in follow_ups.` [P Fable 5.1, Sonnet 5.5, best-practices "Overeagerness"]
10. **Say who owns the code, deliberately.** Why: Fable 5.2 follows ownership cues; "you own this
    codebase" triggers consolidation and unrequested changes (+70-80% output tokens in their test); a
    scope rule did not cancel it. For bug fixes, do not use it. [P Fable 5.2]
11. **Do not ask a reviewer for "only high-severity" or "be conservative".** Why: Opus 5 follows it
    literally and under-reports; ask for everything with a confidence field and filter downstream. [P Opus 5]
    But also: a reviewer told to find problems always finds something, so state what to skip
    (style) and require evidence per finding. [P code.claude.com]
12. **Use a fresh-context verifier, not self-critique, and do not add "double-check" lines.** Why: a
    separate verifier beats self-critique; explicit re-verify instructions add cost on Opus 5. [P Fable 5, Opus 5]
13. **Brief subagents completely; they see nothing else.** Why: a subagent gets only its prompt and
    cwd. Include objective, inputs (paths, ids), allowed tools, output schema, boundaries, effort. [P sub-agents, multi-agent]
14. **Cap delegation explicitly.** Why: Opus 5 / Fable delegate readily and multiply cost.
    `Delegate only for large, independent, parallel work; do not use subagents to verify your own work.` [P Opus 5]
15. **Structure prompts in tagged sections; long data first, instructions/query last.** Why: tags
    reduce misreading; query-at-end improved quality up to 30% on long multi-document input. [P]
    Use `<role>`, `<task>`, `<rules>`, `<tools>`, `<output>`, `<example>`.
16. **Two or three diverse canonical examples beat a rule list.** Why: examples steer format and tone;
    3-5 recommended; wrap in `<example>`. For output schemas, one valid and one "blocked" example. [P]
17. **Ask for JSON via the schema mechanism, then the prompt.** Why: schema-constrained output cannot
    be invalid JSON; but a `max_tokens` stop means failed even if it parses; unsupported keywords 400. [P Sonnet 5.5, structured-outputs]
18. **Prefer tool-submitted results for the pipeline's final answer.** Why: a tool input is validated
    and never summarised or mixed with prose; Anthropic's own pattern for verbatim delivery is a
    tool whose input is the message; Haiku 5.5 needs forced tool_choice or adaptive thinking when JSON mode
    and tools mix. [P Fable 5 "send-to-user", Haiku 5.5] The "tool-submitted beats prose JSON" conclusion for these roles is [U] inference.
19. **Write tool descriptions like onboarding docs.** Why: poor descriptions send agents down wrong
    paths; a model rewriting a flawed tool description cut task time 40%. Include when to use, when
    not, param meanings, example call, and what an error means. [P writing-tools, multi-agent]
20. **Make errors actionable.** Why: the agent recovers from "field `severity` must be one of
    [...]; got 'high'" but not from a traceback. [P writing-tools, Sonnet 5.5 `is_error` note]
21. **Autonomous roles: say nobody is watching.** Why: models otherwise end on "Shall I...?". Add the
    Fable 5 autonomous-pipeline reminder (see (c) supervisor); keep a separate approval step for
    destructive actions. [P Fable 5, Fable 5.2]
22. **Write state down; start fresh sessions from files.** Why: structured JSON for status,
    free text for notes, git for history; fresh windows discover state well. Be prescriptive about
    the startup routine. [P best-practices, harnesses]
23. **Match effort to the role, not the prompt.** Why: "think hard" or "answer directly" lines are
    weak or ignored; effort is the control. Retune after each model change. [P Fable 5.2, Sonnet 5.5, Claude Code]
24. **Do not add boilerplate that duplicates the repo.** Why: only write what is not in the code:
    exact commands, misleading spots, decisions. Every line costs attention on every task. [P code.claude.com]
25. **Do not ask the model to reproduce its reasoning in the answer.** Why: can trigger the
    `reasoning_extraction` refusal on Claude 5 models. Ask for a short rationale field instead. [P Fable 5, 5.2, Opus 5]

## (c) Per-role advice

**Common block for every role (put it in one shared file, reference it):** role in one line,
why the pipeline exists, hard boundaries, tool list, output tool, evidence rule, stop rule.
Evidence rule (adapted from Anthropic's Fable 5 text [P]): "Before reporting progress, audit each
claim against a tool result from this session. Only report work you can point to evidence for;
say explicitly what is unverified. Report outcomes faithfully: if tests fail, say so with the
output; if a step was skipped, say that."

**Rules that must never be weakened (for example, never weaken tests).** Anthropic gives three
supporting facts: models treat "never" as absolute [P Fable 5.2]; the harness text says "It is
unacceptable to remove or edit tests because this could lead to missing or buggy functionality"
[P best-practices, harnesses]; and non-negotiables belong in enforcement [P code.claude.com].
So do all three:
1. Say it once, plainly, with scope and reason: `Do not delete, skip, loosen, or edit an existing
   test or gate to make a run pass. A failing check means the code is wrong or the check reports a real
   defect. If you believe a test is wrong, stop and report it in blocked_reason with the evidence.`
2. Give the legal exit (the `blocked`/`needs_owner` status) so the rule never forces a lie.
3. Enforce outside the prompt: the review role checks the diff for test/gate edits and fails
   the lane; a deterministic check (diff touches tests/ or gate files and the task did not
   authorise it) blocks the merge. [U: the specific checks are my suggestion.]
Keep this block word-for-word identical across roles and do not shorten it when trimming prompts.

**1. Scan (bug finder).**
- Task: read assigned area; return candidate defects as records. Bound it: area path list, max
  files/time, "stop when the budget is spent or the area is covered", not "explore everything".
- Require per finding: file:line, a quoted snippet, the failing scenario, a reproduction or the exact
  reason none is possible, a confidence value (`confirmed|likely|suspect`). Say "do not report what you
  did not open" (Anthropic's investigate-before-answering block [P]).
- Ask for everything and let triage filter; do not say "only important bugs" [P Opus 5].
- List known-by-design behaviours as an exclusion list, each with its reason.
- Output: submit via the findings tool in batches; empty result is valid (`findings: []`) so the
  model is not pushed to invent one. [U for the empty-array point; supported by "reviewer always finds something" [P].]

**2. Triage / rank / dedupe.**
- Give the rubric as ordered criteria with definitions (impact, reachability, evidence strength,
  fix size), and the dedupe key (same root cause, same line range) with two worked examples (one
  duplicate pair, one near-miss that is not a duplicate). [P examples]
- Judge from evidence in the record, and open the code when the record is unclear; do not rank on
  title alone. Output a decision per input id (nothing dropped silently): `keep|merge_into:<id>|reject`
  plus a one-line reason. Reject needs evidence, not an opinion.
- Use a fresh context per batch; for large backlogs pass ids and let it fetch details just in time
  (context-engineering post [P]).

**3. Implement: lead.**
- Brief = objective, why, files in scope, check command(s) and expected result, boundaries
  (the never-weaken block), output tool and schema, what to do when blocked. [P multi-agent briefing]
- Ownership: do not use the "you own this codebase" sentence for fixes (rule 10).
- Start routine (exactly stated): confirm cwd/worktree, read the task file and git log, build only the
  needed target, reproduce first. [P harness startup routine]
- Finishing: "Keep working until everything asked is done, and only stop to ask when you cannot go on
  without the owner or before a risky step. When done and checked, stop and report; do not add
  features, docs, or refactors; mention them at the end." (Anthropic Sonnet/Haiku 5.5 text [P])
- Require: the real-check paragraph (rule 8), and the diff summary must list every file touched,
  including tests, because Fable 5.2's PR summaries "often left out small changes" [P].
- Delegation: say when the lead may use the helper (independent sub-task, noisy output) and not for
  verifying its own work (rule 12, 14).

**3b. Implement: helper (duet).**
- A helper has a narrower brief: one sub-task, exact files, no authority to widen scope, return a
  short summary plus evidence. Say what the lead will do with the result. Put the lead's constraints
  in the helper's prompt too, because it sees nothing else. [P sub-agents]
- Ask for results in 1-2k tokens, not transcripts. [P context-engineering]
- Helper reports blockers to the lead (not to the owner); give the exact message shape.

**4. Evidence-gated review.**
- Reviewer sees the diff, the task statement, and the check outputs, not the author's reasoning
  (fresh reviewer is the value) [P code.claude.com]. Read-only tools, enforced by the tool allowlist. [P]
- Gate: each finding needs file:line, a quoted snippet, and a runnable or checkable claim; findings
  without evidence are `unverified` and cannot block. Verdict enum `accept|rework|reject` plus a
  required `evidence` array. [U: field names are suggestions]
- Say what to skip (style, naming) and what always blocks (test/gate weakened, realtime rule broken,
  unregistered file). Say "report all correctness findings; do not self-filter by severity" [P Opus 5],
  then let the orchestrator apply the gate.
- Have the reviewer re-run the check itself rather than trusting the author's report. [P Fable 5 / code.claude.com]

**5. Integrate.**
- Merge-time facts only: base, branch list, order, the full local gate command and what "green"
  means (exit code + log tail), the known baseline failures (listed), and the stop rule.
- Reversible vs irreversible: allowed local reversible actions are named; destructive/shared ones
  (force push, reset --hard, deleting unfamiliar files, --no-verify) are "ask first or stop"
  (Anthropic's balancing-autonomy block [P best-practices]).
- On a red gate: read the real error, bisect with confirmation by reversal; do not edit tests.
  Report outcome with the failing output attached.

**6. Long-running supervisor (merge train).**
- Treat it as a harness problem: state in files (JSON status + free-text notes + git), a startup
  routine on each wake, one unit of work per iteration, a durable "next action". [P harnesses]
- Autonomy block (Anthropic Fable 5 text [P], shorten for your use): "You are operating
  autonomously. The user is not watching and cannot answer mid-task, so asking 'Shall I...?' blocks the
  work. For reversible actions that follow from the task, proceed. Before ending your turn, check your
  last paragraph: if it is a plan, a question, or a promise, do that work now with tool calls. End only when
  the task is complete or you are blocked on input only the owner can provide." Keep the escalation tool
  for real blockers and destructive steps.
- Context: tell it the context is compacted automatically and it must not stop early for budget
  concerns; save state before the window refreshes; avoid showing token countdowns (they provoke
  early wrap-up and look like prompt injection after tool results). [P best-practices, Fable 5, Sonnet 5.5]
- Compaction (client-side): instruct the summary to keep, exactly: constraints and rules, decisions
  and why, what is done/verified, what is open, ids/commit hashes/paths. Use Anthropic's six-item
  summary instruction (Fable 5.1 page [P]). Clear stale tool results first. [P context-engineering]
  A fresh session that rereads state files can beat compaction. [P best-practices]
- Keep the history append-only: do not edit earlier messages or rebuild `system`/`tools` between
  requests on these models; send changes as new turns. [P best-practices item 7, Fable 5.2]
- Prune accumulated cautions ("never retry", "stop at first error") from notes on a schedule. [P Fable 5.2]
- Use a deterministic stop: iteration/turn caps, spend cap, watchdog, Stop-style check. [P building-effective-agents, code.claude.com]
- Ask for a self-contained report for a reader who saw none of the work: outcome first, then what
  needs the owner. [P Fable 5 / 5.2]

**Structured output that validates (all roles).**
- One schema per role, kept in a file, tagged in the prompt as `<output_schema>`; also show one valid example.
- Flat objects, enums for statuses, `additionalProperties:false`, required fields; avoid min/max,
  recursion, external refs (not supported by the structured-output feature [P]); validate the rest in code.
- Define each field in its description (what, unit, "empty means none"); add a `blocked_reason` and a
  `follow_ups` array so the model has a legal place for the things it wants to say.
- Treat truncation (`max_tokens`) as failure and retry; set `max_tokens` for thinking plus JSON. [P Sonnet 5.5]
- On parse failure, return the validator error to the agent and ask for a corrected submission
  (actionable errors). [P writing-tools]

**MCP tool descriptions.** Per tool: one-line purpose; when to use; when not to (name the neighbouring
tool); parameters with meaning, units, example; what the result contains and its size cap; the
error cases and what to do. Use prefix naming per service/group; keep few, non-overlapping tools; add
a concise/detailed switch for big results; return names and paths, not opaque ids. Mark read-only vs
destructive via annotations. [P writing-tools] Prefer a tool for submitting the final result (validated,
verbatim) and for anything the orchestrator must act on; prose for narration only. [U for the last clause]

**Long context.** Put big inputs (diffs, logs) first and the instruction last; wrap each in
`<document><source>…</source><document_content>…</document_content></document>`; ask for quotes
before conclusions on large inputs. Prefer handing paths and letting the agent read just in time. [P]

## (d) Anti-patterns to remove from legacy prompts

- ALL-CAPS / "CRITICAL" / "ULTRA IMPORTANT" / repeated "NEVER NEVER": replace with one plain line
  + reason; if it truly cannot bend, enforce in the harness. [P]
- Vague success criteria ("make it better", "be thorough", "fix properly"): replace with a check
  command and expected output. [P]
- Unbounded exploration ("investigate everything", "look at the whole repo"): give paths, file
  and time budgets, and a stop condition. [P effort scaling, multi-agent]
- Contradictory rules ("be fast" vs "verify everything"; "ask when unsure" vs "never stop to ask"):
  one owner per concern; list precedence once. [U, but follows from "Be clear and direct"]
- "Keep going, don't be lazy, never stop": more likely to cause over-work than fix a stall;
  replace with the check + escape hatch. [P code.claude.com]
- "Double-check your answer", "include a final verification step", "use a subagent to verify": remove
  on Opus 5 class models; use one independent verifier role. [P Opus 5]
- "If in doubt, use tool X" / "default to tool X": causes over-triggering now. [P]
- "Answer directly without thinking" / "do not think": ignored at medium+ effort on Fable 5.2;
  can raise tag leakage when thinking is off. Lower the effort instead. [P Fable 5.2, Opus 5, Sonnet 5.5]
- "Write your reasoning in the output" / "show your chain of thought": remove (refusal risk). [P]
- Prefilled assistant turns to force JSON: not supported on 4.6+ models; use schema or tool. [P]
- Hard style limits ("20 words per sentence"): obeyed too literally; use a short readability
  instruction. [P Fable 5.2]
- Standing "always delegate" lines and token-budget countdowns in the prompt: cost up, no gain,
  and countdowns provoke early stops. [P Fable 5.2, Sonnet 5.5]
- Model-specific workarounds with no current evidence (for example, any line added to compensate for an older model):
  re-test on the current model and delete if default behaviour is fine. [P Fable 5 "refactor
  existing prompts"; Anthropic says re-check any model-named technique against your own evals.]
- Memory/notes that accumulated cautions ("never retry", "ask before anything"): prune. [P Fable 5.2]
- Whole-architecture dumps copied into prompts: link the file instead. [P]

## (e) Maintainer checklist (run against any prompt file)

1. First paragraph states role, objective, and done-condition? Could a cold reader follow it?
2. Is every rule plain-worded with a reason? No shouting, no stacked emphasis, no duplicate rules.
3. Each "never": scoped, reasoned, with a legal exit (`blocked`)? Is the non-negotiable also enforced
   outside the prompt (hook, gate, schema, reviewer, deny rule)?
4. A runnable check is named, with the expected result, and evidence is required in the report?
5. Scope bound: files/areas, budgets, stop condition, "extras go to follow_ups"?
6. Output: a schema file exists, fields are defined, example given, empty/blocked results legal;
   `max_tokens` truncation treated as failure; unsupported schema keywords avoided?
7. Tools: each described with when/when-not/params/errors/size; names unambiguous; no overlapping
   tools; final results submitted through a tool?
8. Subagent briefs: objective, inputs, tools, output shape, boundaries, effort; delegation capped;
   no self-verification by subagent?
9. Reviewer prompt: fresh context, read-only, asks for everything, evidence per finding, skip list?
10. Long runs: state files + startup routine; compaction summary instruction lists what to keep;
    no token countdowns; history append-only; stale cautions pruned?
11. No stale model-specific workarounds; no "think hard"/"don't think"/"show reasoning" lines;
    no prefill; effort chosen deliberately and re-swept after model changes?
12. Autonomous roles: "nobody is watching" block present; destructive/shared actions require
    escalation; reversible actions allowed to proceed?
13. Shared blocks (never-weaken, evidence rule, autonomy) identical across files (diff them)?
14. Tested: ran the prompt on 5-20 real cases, read full transcripts (not just final answers),
    judged outcomes not exact paths. [P writing-tools, multi-agent]
