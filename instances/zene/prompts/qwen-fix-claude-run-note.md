{# OPTIMISED (step 2) of qwen.fix_run_note_claude. Faithful port: prompts/faithful/qwen-fix-claude-run-note.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-fix-claude-run-note". -#}
{# D-61: appended to the brief of the fix role for a Claude session (roles.toml, prompt_by_adapter.claude), after the trailer; PY appended it for Claude lanes only (qwenfix.py:1767). The text begins with a newline, which is kept. -#}

## This run
You are a Claude lane. Use at most -j4: the lanes, Luna and the fix loop share one machine's RAM. Delete nothing outside your worktree, because other sessions use the same machine. Commit on your branch. Never push.
