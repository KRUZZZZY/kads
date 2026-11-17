{# PORT qwen.fix_resume_opencode from prompts/legacy/qwen/qwen.fix_resume_opencode.txt #}
{# PORT-GAP: this text REPLACES the full brief when an OpenCode fixer session already holds the work (job[resume]); python decides that, the template cannot, so the KADS side would select this file as a variant/step for resumed sessions. After it, python appends the evidence note (qwen-fix-evidence-note.md, see its PORT-GAP). #}
{# PORT-GAP: notes = unit.data.notes (guarded): Luna's QA rework text (legacy qa-rework-notes), merge-train/loop notes (legacy qwen.note_*), or owner feedback (qa-control-feedback). prior.<role> is not used because the producing role is not fixed. #}
{% if unit.data.notes is defined %}{% set notes = unit.data.notes %}{% else %}{% set notes = "" %}{% endif %}## The review of your work (round {{ round - 1 }}) asked for changes
Your commits are on the branch. Address every point below on top of them, then rebuild, rerun the targeted tests and the gates, commit, and finish with the same final report as before (the verdict word on the last line).

{{ notes }}
