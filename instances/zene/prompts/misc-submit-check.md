{# PORT misc.submit-check-bounce from prompts/legacy/misc/submit-check-bounce.txt #}
{# PORT misc.submit-check-render from prompts/legacy/misc/submit-check-render.txt #}
{# PORT misc.submit-check-asks-feature from prompts/legacy/misc/submit-check-asks-feature.txt #}
{# PORT misc.submit-check-asks-bug from prompts/legacy/misc/submit-check-asks-bug.txt #}
{# PORT misc.submit-check-asks-sibling from prompts/legacy/misc/submit-check-asks-sibling.txt #}
{# PORT-GAP: this is the message the pre-submit check sends back to the same implementer session when a mechanical row is FAIL (notes of a bounce job in qwenfix.py:1939-1941 = bounce header + submit_check.render()). The bounce wrapper lives in qwenfix.py; it is ported here because its text is the head of the render text. The same render text is also printed when a builder runs submit_check.py itself, then without the bounce header. #}
{# PORT-GAP: the check rows (state PASS/FAIL/WARN, label, detail) are produced by code from the git diff, report file and feature_check.py (for example "commits on the branch", "working tree clean", "report <dir>/cluster-<id>.md", "commands snapshot regenerated live", "gates (feature_check.py)"); they are results, not prompt text, and have no context key. They map to unit.data.check_rows (pre-rendered lines "  <state>  <label> - <detail>") and unit.data.check_fail_count. #}
{# PORT-GAP: the feature/bug choice was unit id starts with "Q050-"; mapped to unit.kind == "feature" (assumption: KADS feature units carry kind feature). #}
{# PORT-GAP: the audio-thread ask carries two computed additions: " (your diff touches audio-path code - name the functions and say why each is safe)" when the diff matches AUDIO_HINT (unit.data.audio_hint, a flag) and " FLAGGED lines: ..." with up to 6 added lines found inside audio-path functions (unit.data.rt_flagged, pre-joined with "; "). The sibling ask lists up to 15 sibling command ids (unit.data.sibling_commands, pre-joined with ", ") and exists only for bug units when siblings exist. #}
{# PORT-GAP: the report directory docs/qwen-fixes-2026-10 and the self-check header "## Self-check" are legacy report conventions; kept as written in the text. #}
AUTOMATED PRE-REVIEW CHECK: your work is not complete yet, so it has not gone to the reviewers. Fix every FAIL below, answer every ? item in the report's `## Self-check` section, commit, then finish with the same final report.

PRE-SUBMIT CHECK for {{ unit.id }}
{% if unit.data.check_rows is defined %}{{ unit.data.check_rows }}
{% endif %}ASK (answer each in the report's 'Self-check' section, with the evidence):
{% if unit.kind == "feature" %}  ?     Each new test FAILS with your product change reverted (reverse the non-test hunks, rebuild, run: exit code?), then PASSES restored.
  ?     Every acceptance criterion is proven by a test you ran yourself (name the test and its exit code per criterion).
  ?     Each edit is one undo step, and every new or changed command has an honest reversibility class.
  ?     Nothing you added runs on the audio thread and allocates, frees, locks, waits, does I/O or emits a signal{% if unit.data.audio_hint is defined %} (your diff touches audio-path code - name the functions and say why each is safe){% endif %}{% if unit.data.rt_flagged is defined %} FLAGGED lines: {{ unit.data.rt_flagged }}{% endif %}. Past send-backs: Qt signals emitted by a model setter that automation drives on the render thread; NotePlayHandleManager::acquire/release or any QReadWriteLock on the audio path; a mutex also held by the UI/engine thread; an SPSC queue given several producers; deleting objects inside renderNextPeriod; a UI-thread trigger touching a list the audio thread iterates.
  ?     Old projects still load and render exactly as before; new data round-trips through save and load.
  ?     Completeness: walk each acceptance criterion through the REAL user path and the agent path and say which edge case you tried (the commonest send-back, 105 blockers: an unmet criterion or a missed edge such as renamed/missing targets, undo/redo shifting rows, a stale generation, reopen after save).
  ?     The GUI test drives the visible control (click/trigger/type) and checks that the SAME registered command ran (undo depth +1); a GUI that writes the model directly, or a test that calls the handler or command itself, is sent back.
  ?     Qt 5.15 / MSVC / macOS < 10.15 portability: no Qt-6-only API without a guard, no windows.h macro names, no std::filesystem outside _WIN32.
{% else %}  ?     The regression test FAILS with your product change reverted and PASSES with it (exit codes).
  ?     The test is deterministic: no wall-clock timing, sleeps or races (name the seam or injected values it uses).
  ?     The fix is at the cause and complete: every caller and sibling of what you changed was checked and stays consistent.
  ?     No collateral damage: old projects and saved data still load as before, and any limit or check you added does not hit other callers that legitimately exceed it.
  ?     If your verdict is ALREADY-FIXED or FALSE-POSITIVE: the code (file:line) or the intended contract that shows it.
{% if unit.data.sibling_commands is defined %}  ?     Sibling commands in the command files you changed - confirm each is consistent with your fix (or say why it is not affected): {{ unit.data.sibling_commands }}
{% endif %}{% endif %}RESULT: {% if unit.data.check_fail_count is defined and unit.data.check_fail_count != 0 %}FAIL - {{ unit.data.check_fail_count }} item(s) to fix before submitting{% else %}PASS - submit{% endif %}
