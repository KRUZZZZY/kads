{# PORT pipeline.task-prep-mandatory-qa from prompts/legacy/pipeline/task-prep-mandatory-qa.txt #}
{# PORT-GAP: module constant QA (task_pipeline.py:25-31), 7 strings with no context key. Python sends it as json.dumps(QA) in the preparation prompt and stores it unchanged in every task packet as mandatory_qa, where later implementers and reviewers read it. This file is the standalone fragment; the same 7 items are inlined in pipeline-task-prep.md. Keep all 7. #}
1. Prove every acceptance criterion through its user-visible GUI/agent path.
2. Build the affected targets and run tests from build/tests; zero tests is an error.
3. For changed behavior, deterministic regression fails without the fix and passes with it.
4. Exercise ordinary, boundary, invalid-input and failure paths; document supported portability paths.
5. Preserve save/load, undo, compatibility and real-time contracts; no audio-thread allocation or locking.
6. Run unchanged quality gates, register source files and retain exact commands, logs and exit codes.
7. Independent QA verifies the evidence; never weaken assertions, tolerances, tests or gates.
