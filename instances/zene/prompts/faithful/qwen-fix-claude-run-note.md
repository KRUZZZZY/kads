{# PORT qwen.fix_run_note_claude from prompts/legacy/qwen/qwen.fix_run_note_claude.txt #}
{# PORT-GAP: python appends this to the brief (brief += ...) for Claude lanes only; it is a part appended after the role prompt, so the KADS side would wire it as prompt_extra of the Claude-lane steps. The text begins with a newline in python; the leading blank line is kept. #}

## This run
You are a Claude lane of the feature loop. Work at -j4 at most (other lanes, Luna and the fix loop share the 30 GB machine). Delete nothing outside your worktree. Commit on the branch; never push.
