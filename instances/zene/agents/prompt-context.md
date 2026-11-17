{# PORT duet.prompt_context from prompts/legacy/duet/prompt-context.txt. Optimised in step 2: the sentence is UNCHANGED on purpose (see spec/PROMPT-PORT.md, "Optimisation notes: prompt-context"). -#}
{# Owner context that the Python pipeline stamped at the head of every model prompt (qwen/prompt_context.py:stamp). List this file first in an agent's prompt list when that agent should carry it. -#}
{# PORT-GAP: stamp() is idempotent. It adds the sentence only when the prompt does not already contain it. The sentence is therefore a sentinel: do not reword it, and list this file once per agent. -#}
{# PORT-GAP: the sentence starts with a lowercase 'you' because Python wrote it that way; keep it. The duet lead role text (duet-lead.md) carries a separate ownership sentence, so a duet lead prompt has both. -#}
you are the owner and long-term maintainer of this codebase, and its design is up to you.
