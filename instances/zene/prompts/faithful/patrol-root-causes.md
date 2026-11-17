{# PORT patrol.root-causes from prompts/legacy/patrol/root-causes.txt #}
{# PORT-GAP: the receiver is local Clef (clef-flash, /v1/systemone). Legacy request: state={context: CTX, bug_a, bug_b[, code_a, code_b]}, questions={same:{type:"noul", instructions:Q_SAME}}; answer is a probability from answers.same.noul. It is asked twice per pair (plain, and with code) and the two probabilities are averaged by the caller (patrol/root_causes.py:251-253); pairs at >= 0.25 are joined into groups. KADS needs a structured probability role. Text is kept verbatim. #}
{# PORT-GAP: pair inputs have no context key: bug_a / bug_b -> unit.data.bug_a / unit.data.bug_b ('<title>. <text>' with BUG n: prefixes removed, [:1500]); code_a / code_b -> unit.data.code_a / unit.data.code_b (2500 chars of current source around each bug's line, optional: present only in the second, coded call). #}
{# CONTRACT: one probability (type "noul") that bug_a and bug_b share ONE root cause fixable by a single change; same file / subsystem / category is not enough. #}
context: Context: Zene Studio, a large C++20/Qt digital audio workstation (an LMMS fork with realtime audio threads, plug-in hosting, undo journal, project files and an agent control API). Two independent bug reports follow.

bug_a:
{% if unit.data.bug_a is defined %}{{ unit.data.bug_a }}{% endif %}

bug_b:
{% if unit.data.bug_b is defined %}{{ unit.data.bug_b }}{% endif %}
{% if unit.data.code_a is defined %}

code_a:
{{ unit.data.code_a }}
{% endif %}
{% if unit.data.code_b is defined %}

code_b:
{{ unit.data.code_b }}
{% endif %}

Question "same" (noul, answer with a probability): Do bug_a and bug_b share ONE underlying root cause, so that a single code change - in one shared function, helper, data structure, or one piece of duplicated logic - would fix both? Being in the same file, the same subsystem, or the same general category (e.g. both are races, both are overflows) is NOT enough: answer yes only if fixing one cause fixes both.
