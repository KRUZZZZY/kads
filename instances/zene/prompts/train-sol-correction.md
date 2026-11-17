{# PORT train.sol-correction from prompts/legacy/train/sol-correction.txt #}
{# PORT-GAP: id train.sol.correction. Follow-up turn in the same persistent Sol session after a repair failed runner verification (up to 3 attempts); the delegation policy is appended by the runner. The verification error text (Python `error`) has no context key: unit.data.verification_error, guarded. The repair checkout path (Python WT) is unit.data.worktree, guarded. The verdict format it refers to is the one in train-sol-unblocker.md. #}
{%- set error = unit.data.verification_error if unit.data.verification_error is defined else "" -%}
{%- set wt = unit.data.worktree if unit.data.worktree is defined else "" -%}
Your repair did not pass verification: {{ error }}
Continue fixing the SAME worktree {{ wt }}. The runner may have committed your previous files; keep those and correct the failure. Return the same fenced JSON repair/checks format. Do not weaken tests or gates.
