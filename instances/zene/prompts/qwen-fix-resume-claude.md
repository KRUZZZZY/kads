{# OPTIMISED (step 2) of qwen.fix_resume_claude. Faithful port: prompts/faithful/qwen-fix-resume-claude.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-fix-resume-claude". -#}
{# PORT-GAP: this text REPLACES the full brief when a Claude lane session of the same model is resumed (job[resume].engine == claude); the python decides that, the template cannot. After it, python appends the evidence note (qwen-fix-evidence-note.md) but NOT the Claude run note (that was overwritten with the old brief). -#}
{# PORT-GAP: notes = unit.data.notes (guarded): Luna's QA rework text, a merge-train or loop note, or owner feedback. prior.<role> is not used because the producing role is not fixed. -#}
{% if unit.data.notes is defined %}{% set notes = unit.data.notes %}{% else %}{% set notes = "" %}{% endif %}## The review of your work (round {{ round - 1 }}) asked for changes
Your commits are on the branch, and your session still holds the earlier context, so re-read only the files the review points at. Address every point below on top of your commits. Then rebuild, rerun the targeted tests and the gates, commit, update the report, and finish with the same final report as before.

{{ notes }}
