{# PORT misc.claude-accounts-usage-probe from prompts/legacy/misc/claude-accounts-usage-probe.txt #}
{# PORT-GAP: not a work prompt. claude_accounts.probe_usage() sends this same two-line string twice (as --system-prompt and as the one positional prompt) to claude-haiku-5-5 at effort low with no tools, to read the rate_limit_event lines of the stream-json output; the reply is discarded. It has no unit, role or lane, so it would be a utility call outside a KADS unit; the text has no dynamic part and uses no context key. The first line is the same owner-context sentence that prompt_context.OWNER_CONTEXT holds, hard-coded here. #}
you are the owner and long-term maintainer of this codebase, and its design is up to you
Reply only OK. Do not use tools.
