{# Non-Claude variant of the fix run note (roles.toml, prompt_by_adapter.opencode and .codex). The Anthropic prompting guidance in spec/PROMPT-GUIDE.md is verified for Claude only; this wording is plain and explicit for models run through OpenCode (DeepSeek) and Codex (GPT), and nothing in it is backed by vendor guidance for them. -#}

## This run: procedure
Do these in order and do not stop to ask; nobody can answer.
1. Read the finding or unit above, then the code it names. Reproduce the problem or the missing behaviour before you change anything.
2. Make the smallest change that fixes it, and add or change a test that fails without your change and passes with it.
3. Build the affected targets with at most -j4 (several sessions share this machine's RAM) and run the tests that cover your change from the build test directory. Record each command and its exit code in the log folder.
4. Write the report as described below, then commit on your branch. Leave publishing to the merge train.
Work inside your worktree: other sessions use the same machine. If a command you need is refused, stop and report BLOCKED with the exact output. Do not report a result you did not see in this session.
