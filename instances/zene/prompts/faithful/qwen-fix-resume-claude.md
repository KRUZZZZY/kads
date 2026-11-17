{# PORT qwen.fix_resume_claude from prompts/legacy/qwen/qwen.fix_resume_claude.txt #}
{# PORT-GAP: this text REPLACES the full brief when a Claude lane session of the same model is resumed (job[resume].engine == claude); python decides that, the template cannot. After it python appends the evidence note (qwen-fix-evidence-note.md) but NOT the Claude run note (that was overwritten with the old brief). #}
{# PORT-GAP: notes = unit.data.notes (guarded): Luna's QA rework text (legacy qa-rework-notes), merge-train/loop notes (legacy qwen.note_*), or owner feedback (qa-control-feedback). prior.<role> is not used because the producing role is not fixed. #}
{% if unit.data.notes is defined %}{% set notes = unit.data.notes %}{% else %}{% set notes = "" %}{% endif %}## The review of your work (round {{ round - 1 }}) asked for changes
Your commits are on the branch. Address every point below on top of them, then rebuild, rerun the targeted tests and the gates, commit, update the report and finish with the same final report as before.

{{ notes }}
