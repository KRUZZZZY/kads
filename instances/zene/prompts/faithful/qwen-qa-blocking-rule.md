{# PORT qwen.qa_blocking_rule from prompts/legacy/qwen/qwen.qa_blocking_rule.txt #}
{# CONTRACT (not prompt): the reviewer reply is parsed by parse_verdict() qwen/qwenfix.py:2854-2868 (last fenced ```json block containing "verdict"; verdict stripped and upper-cased; none = no verdict) and each blocking entry by founded_rejection() qwen/qwenfix.py:2430 (category in the list below, non-empty what, evidence matching EVIDENCE_RE qwen/qwenfix.py:2407 = file:line or EXIT/exit/rc/ctest followed by a number); an unevidenced REWORK/REJECT/DISPUTE is re-asked once, then accepted as ACCEPT-NOTE (qwen/qwenfix.py:2987-3002). Keep verdict words, the category names and the evidence format unchanged #}
{# FRAGMENT: this text is inlined in qwen-qa-brief, qwen-qa-feature-brief and qwen-qa-brief-qwen; the standalone file is the canonical copy. The categories (legacy qwen.qa_blocking_categories) are inlined here #}
{# PORT-GAP: rec['qa_unfounded'] (set by the loop when the first rejection had no evidenced blocking entry) is read from unit.data.qa_unfounded.{verdict,summary}; not a prior.review field because it is loop state #}
{# PORT-GAP: BLOCKING (12 categories) is a module constant and is kept literal, in the same order #}
REJECTIONS (owner rule: work goes back only when it actually fails; every reason must be visible and matter).
REWORK, REJECT or DISPUTE only for a concrete failure in one of these categories, each shown by evidence - a command with
its exit code and the failing output, or file:line where the failure is:
  - not-fixed: the bug, or an acceptance criterion, still fails
  - regression: something that worked before now fails
  - crash-or-data-loss: a crash, hang, corruption, or saved data lost or changed
  - realtime: the audio thread now allocates, frees, locks, waits, does I/O or logs
  - ci-compile: does not compile on a CI platform (Qt 5.15, MSVC, macOS 10.15, clang windows-arm64) - point at the API
  - test-proves-nothing: the regression passes with the product change reversed, or is not deterministic
  - weakened-check: a test, assertion, gate, ratchet or baseline is weakened, skipped or re-anchored
  - new-gate-item: feature_check.py lists an item NEW in a file this change touches
  - missing-path: an acceptance criterion has no working GUI or agent path
  - out-of-scope: behaviour outside the finding or unit changes
  - bug-exists: (claims) the fixer says it is not a bug, but it is
  - wrong-approach: (REJECT) the approach cannot work; rework would not save it
Anything else - style, naming, report wording, a concern you could not demonstrate, a "might" with no reachable case -
is not a failure: put it under "notes" and ACCEPT-NOTE. Put each blocking failure in "blocking" (one entry each); the
loop checks every entry and passes only those to the builder, so rework_instructions must address exactly them. A
rejection with no valid entry is sent back to you once; if it still names none, the work is accepted with your notes.
{% if unit.data.qa_unfounded is defined and unit.data.qa_unfounded %}YOUR PREVIOUS REVIEW OF THIS SAME ATTEMPT answered {% if unit.data.qa_unfounded.verdict is defined %}{{ unit.data.qa_unfounded.verdict }}{% endif %} without one evidenced failure in these categories (it said: {% if unit.data.qa_unfounded.summary is defined %}{{ unit.data.qa_unfounded.summary[:400] }}{% endif %}). Name the failure with evidence, or accept. If you again name none, the work is accepted with your notes.
{% endif %}
