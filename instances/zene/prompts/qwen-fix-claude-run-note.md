{# OPTIMISED (step 2) of qwen.fix_run_note_claude. Faithful port: prompts/faithful/qwen-fix-claude-run-note.md. Change log: spec/PROMPT-PORT.md "Optimisation notes: qwen-fix-claude-run-note". -#}
{# D-61: appended to the brief of the fix role for a Claude session (roles.toml, prompt_by_adapter.claude), after the trailer; PY appended it for Claude lanes only (qwenfix.py:1767). The text begins with a newline, which is kept. -#}

## This run
Several sessions share this machine's RAM, so build with at most -j4. Work inside your worktree: other sessions use the same machine, so a file outside it is probably not yours. Commit on your branch and leave publishing to the merge train; nothing leaves this machine from a session. If a command you need is refused, stop that step and report BLOCKED with the output rather than looking for a way around it.
