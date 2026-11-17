{# PORT qwen.qa_checklist from prompts/legacy/qwen/qwen.qa_checklist.txt #}
{# FRAGMENT: QA_CHECKLIST (the seven mandatory review items); inlined in qwen-qa-brief-qwen under '## Review checklist'; standalone copy is canonical #}
1. SEMANTICS: does the change fix the behaviour the finding describes, at the right place, for every case it
   names? Check boundaries (the END of a range, not just its start), and the type callers narrow to.
2. SIDE EFFECTS: anything holding an index that the change renumbers; data saved in projects (a stricter check
   that also runs on project LOAD must not drop saved data - clamp on load instead); undo stays one honest step.
3. KNOWN FALSE ALARMS: command args are schema-validated before the handler (ControlRegistry.cpp:251), so
   "malformed argument reaches the handler" is usually false; handlers without a transaction still get an
   honest registry record. Don't accept or reject on those grounds alone.
4. REALTIME RULE: no allocation, lock or logging added on an audio-thread path.
5. HEADERS: a changed header means every module including it was rebuilt (stale plug-ins corrupt the heap).
6. THE TEST: deterministic, registered (tests/all-sources.txt / CMakeLists.txt), and it must FAIL without the
   product change - prove it yourself (procedure step 3). A test that passes without the fix is REWORK.
7. Never accept a fix that weakens a test, gate or ratchet, or changes a known-by-design contract.
