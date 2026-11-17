{# PORT patrol.bug-urgency-pairwise-eval from prompts/legacy/patrol/bug-urgency-pairwise-eval.txt #}
{# PORT-GAP: EVAL ONLY (PQ in patrol/bug_urgency_eval.py, also used by bug_urgency_sort_eval.py). Pairwise urgency comparator that lost to direct scoring in the held-out evaluation; not used in production (production is patrol-bug-urgency.md). Receiver: Clef (/v1/systemone). #}
{# PORT-GAP: pair inputs: bug_a / bug_b -> unit.data.bug_a / unit.data.bug_b (each from bug_urgency_sort.text(), 900 chars; A/B order is a pair-stable pseudo-random flip made by the caller). #}
{# CONTRACT: choice question named u, criteria keys exactly "A" and "B"; the result is the probability of A. #}
bug_a:
{% if unit.data.bug_a is defined %}{{ unit.data.bug_a }}{% endif %}

bug_b:
{% if unit.data.bug_b is defined %}{{ unit.data.bug_b }}{% endif %}

Question "u" (choice): Two bug reports for a large C++20/Qt digital audio workstation follow. Which bug is MORE URGENT to fix, judged as user impact x likelihood x reach? Crashes, loss or corruption of the user's project or files, and realtime audio-thread violations (locks, allocation, data races, use-after-free in audio processing) that normal use can hit are the most urgent; then a broken commonly used feature; then edge cases needing unusual input or state and hardening against malformed files; cosmetic issues, tests, vendored third-party code and internal cleanups are the least urgent.
Criteria:
A: bug_a is more urgent to fix
B: bug_b is more urgent to fix
