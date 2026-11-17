{# PORT patrol.bug-difficulty-sort from prompts/legacy/patrol/bug-difficulty-sort.txt #}
{# PORT-GAP: the receiver is local Clef (clef-flash, /v1/systemone). Legacy request: state={bug_a, bug_b}, questions={harder:{type:"choice", instructions:QUESTION, criteria:{A:..., B:...}}}; the answer is the probability of criterion A read from answers.harder.probabilities.A. KADS needs a structured choice role. Question text and both criteria are kept verbatim below. #}
{# PORT-GAP: pair inputs have no context key: bug_a / bug_b -> unit.data.bug_a / unit.data.bug_b (each '<title>. File: <file>. <body>' truncated to 1400 chars by the caller; the A/B order is a pair-stable pseudo-random flip made by the caller). #}
{# CONTRACT: choice question named harder, criteria keys exactly "A" and "B"; output feeds qwen/BUG-RANK.json percentiles (0 = easiest). #}
bug_a:
{% if unit.data.bug_a is defined %}{{ unit.data.bug_a }}{% endif %}

bug_b:
{% if unit.data.bug_b is defined %}{{ unit.data.bug_b }}{% endif %}

Question "harder" (choice): These are two bug reports for a large C++20/Qt digital audio workstation (an LMMS fork with realtime audio threads, plug-in hosting, undo, project files and an agent control API). Which bug is MORE DIFFICULT to fix correctly: it needs deeper reasoning, realtime/concurrency or audio-DSP correctness, changes across several subsystems, or subtle edge cases, so that a weaker coding agent would likely fail? Judge the difficulty of a correct fix with a regression test, not the bug's importance.
Criteria:
A: bug_a is harder to fix correctly
B: bug_b is harder to fix correctly
