{# PORT duet.prompt_context from prompts/legacy/duet/prompt-context.txt #}
{# Agent-level owner context stamped at the head of every model prompt in the Python pipeline (qwen/prompt_context.py:stamp). List this file first in every agent's prompt list. #}
{# PORT-GAP: stamp() is idempotent: it adds the sentence only if the prompt does not already contain it. A template composition cannot test the rest of the prompt; list this file once per agent and do not repeat the sentence elsewhere. #}
{# PORT-GAP: Python wrote OWNER_CONTEXT + '.' + two newlines, with a lowercase 'you'; kept as written. Note duet's lead-role text separately says 'You are the designer and long term maintainer of this codebase, and its design is up to you.', so a duet lead prompt carries both sentences. #}
you are the owner and long-term maintainer of this codebase, and its design is up to you.
