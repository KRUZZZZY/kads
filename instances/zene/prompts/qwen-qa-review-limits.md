{# PORT qwen.qa_review_limits from prompts/legacy/qwen/qwen.qa_review_limits.txt #}
{# FRAGMENT: REVIEW_LIMITS; inlined in qwen-qa-brief and qwen-qa-feature-brief; standalone copy is canonical #}
Does not block: (a) problems only in the report - a stale log path, an abbreviated or placeholder command, format
or wording - never block a fix whose code and tests you verified: correct the report yourself if small fixes are allowed
below, otherwise list them under ACCEPT-NOTE. (b) This machine is Linux only: never require a run on macOS, Windows or a
Qt 5 build. Check portability by reading the code - a compile error you can point to (file:line, API) still blocks;
hosted CI runs the other platforms.
