{# PORT patrol.bug-urgency from prompts/legacy/patrol/bug-urgency.txt #}
{# PORT-GAP: the receiver is local Clef (clef-flash, /v1/systemone). ONE request per bug carries nine questions; the answers are parsed by name (patrol/bug_urgency_sort.py:117-123) into features that a fixed linear model (research/reviews/bug-urgency/weights.json) turns into the percentile written to qwen/BUG-URGENCY.json. KADS needs a structured multi-question role that returns a map name -> answer. The question names, their order, their types and the SCORE5 / CHOICE4 criteria are part of the weights file's contract and are kept verbatim; RUBRIC is repeated inside noul_top, score5 and choice4 exactly as the Python builds them. #}
{# PORT-GAP: the bug input has no context key: context -> literal CTX below; bug -> '<title>. File: <file>. <body, whitespace collapsed, BUG n: prefix removed>' truncated to 900 chars by the caller, rendered here from unit.title / unit.data.file / unit.data.text (guarded). #}
{# CONTRACT: noul questions -> probability 0..1 (answers[name].noul); score5 -> index 0..4 into the five criteria in order; choice4 -> probabilities for keys "A","B","C","D" (feature = (3A+2B+C)/3). Question names: noul_top, n_top2, n_crash, n_rt, n_loss, n_common, noul_low, score5, choice4. #}
context: Zene Studio is a large C++20/Qt digital audio workstation (an LMMS fork with realtime audio threads, plug-in hosting, undo, project files and an agent control API). One bug report follows.

bug: {{ unit.title }}. File: {% if unit.data.file is defined %}{{ unit.data.file }}{% else %}?{% endif %}. {% if unit.data.text is defined %}{{ unit.data.text }}{% endif %}

Question "noul_top" (noul, answer with a probability): How urgent is it to fix this bug, judged as user impact x likelihood x reach for a DAW? MOST urgent: crashes, loss or corruption of the user's project or files, and realtime audio-thread violations (locks, allocation, data races, use-after-free in audio processing) that normal use can hit. Then a broken, commonly used feature. Then edge cases needing unusual input or state, and hardening against malformed files. LEAST urgent: cosmetic issues, tests, vendored third-party code, internal cleanups. Is this among the MOST urgent bugs (a crash, data loss, or realtime audio violation that normal use can hit)?

Question "n_top2" (noul, answer with a probability): A senior DAW engineer is deciding what to fix first. Is this bug in the top tier: a crash, data loss, or audio-thread problem that ordinary users can reach, as opposed to an edge case, hardening, cosmetic or test-only issue?

Question "n_crash" (noul, answer with a probability): Can this bug crash the program or read/write freed, uninitialised or out-of-range memory in normal use of the application?

Question "n_rt" (noul, answer with a probability): Does this bug put a lock, allocation, data race or blocking call on the realtime audio thread, or cause audio glitches, dropouts or wrong audio output?

Question "n_loss" (noul, answer with a probability): Can this bug lose, corrupt or silently overwrite the user's project, recordings or exported audio files?

Question "n_common" (noul, answer with a probability): Would a typical DAW user hit this bug in everyday work? Answer no if it needs a malformed file, an extreme or non-finite value, API misuse, a rare platform, or a test or vendored library.

Question "noul_low" (noul, answer with a probability): Is this bug minor: cosmetic, test-only, vendored third-party code, internal cleanup, or an edge case that needs unusual input or state?

Question "score5" (score, answer with the index 0-4 of one criterion): How urgent is it to fix this bug, judged as user impact x likelihood x reach for a DAW? MOST urgent: crashes, loss or corruption of the user's project or files, and realtime audio-thread violations (locks, allocation, data races, use-after-free in audio processing) that normal use can hit. Then a broken, commonly used feature. Then edge cases needing unusual input or state, and hardening against malformed files. LEAST urgent: cosmetic issues, tests, vendored third-party code, internal cleanups.
Criteria, in order:
0: cosmetic, test-only, vendored or internal
1: edge case or rare trigger
2: real defect in a moderately used feature
3: crash, data race or data loss on an ordinary path
4: realtime audio violation or common crash/data loss

Question "choice4" (choice, answer with a probability per key): How urgent is it to fix this bug, judged as user impact x likelihood x reach for a DAW? MOST urgent: crashes, loss or corruption of the user's project or files, and realtime audio-thread violations (locks, allocation, data races, use-after-free in audio processing) that normal use can hit. Then a broken, commonly used feature. Then edge cases needing unusual input or state, and hardening against malformed files. LEAST urgent: cosmetic issues, tests, vendored third-party code, internal cleanups.
Criteria:
A: crash, data loss/corruption, or realtime audio-thread violation reachable in normal use
B: a broken commonly used feature
C: edge case, rare trigger, or hardening against malformed input
D: cosmetic, test-only, vendored or internal
