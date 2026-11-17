{# PORT patrol.root-cause-eval-variants from prompts/legacy/patrol/root-cause-eval-variants.txt #}
{# PORT-GAP: EVAL ONLY (patrol/root_cause_eval.py m3 and m4, run by the measurement harness, never in production). Two alternative question forms for the same pair judgement; the receiver is Clef (/v1/systemone). Ported for completeness so the measurement can be repeated; the production judge is patrol-root-causes.md. #}
{# PORT-GAP: pair inputs: bug_a / bug_b -> unit.data.bug_a / unit.data.bug_b (guarded). #}
{# CONTRACT: m3: choice question "rel" with criteria keys exactly SAME, PATTERN, DIFFERENT (feature = probability of SAME). m4: score question "one_fix", index 0-4 into the five criteria in order (feature = index / 4). #}
context: Context: Zene Studio, a large C++20/Qt digital audio workstation (an LMMS fork with realtime audio threads, plug-in hosting, undo journal, project files and an agent control API). Two independent bug reports follow.

bug_a:
{% if unit.data.bug_a is defined %}{{ unit.data.bug_a }}{% endif %}

bug_b:
{% if unit.data.bug_b is defined %}{{ unit.data.bug_b }}{% endif %}

Question "rel" (choice, answer with a probability per key): How are these two bugs related?
Criteria:
SAME: one underlying root cause: a single code change (shared function, helper, data structure or duplicated logic) fixes both
PATTERN: the same kind of mistake made in different places: each needs its own separate fix
DIFFERENT: unrelated defects, even if they share a file or subsystem

Question "one_fix" (score, answer with the index 0-4 of one criterion): Do bug_a and bug_b share ONE underlying root cause, so that a single code change - in one shared function, helper, data structure, or one piece of duplicated logic - would fix both? Being in the same file, the same subsystem, or the same general category (e.g. both are races, both are overflows) is NOT enough: answer yes only if fixing one cause fixes both.
Criteria, in order:
0: Certainly separate causes
1: Probably separate causes
2: Unclear
3: Probably one shared cause
4: Certainly one shared cause
