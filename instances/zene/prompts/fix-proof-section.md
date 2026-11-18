{# The proof section of the fix briefs (STRUCTURE.md item a). Rendered only when [proof] is on (vars.proof_file is set by the engine). The check that reads the file is crates/kads-job/src/proof.rs; the schema is vars.proof_schema. -#}
{% if vars.proof_file is defined -%}
## Leave a proof manifest
Write `{{ unit.data.logs | default("<log folder>") }}/{{ vars.proof_file | replace("logs/", "") }}` (JSON, schema `{{ vars.proof_schema }}` in the config directory) before you report. It is the record a reviewer starts from, and a check reads it when your session ends: a result whose proof does not fit its claim goes back to you, not to a reviewer. It names the unit (`{{ unit.id }}`), the worktree, a commit of this branch that holds the product code you tested, a one-sentence claim, and the artifacts that show it:
- A bug fix: a `regression-test` artifact with the test file you added or changed, `red_exit` (non-zero, the run without your product change) and `green_exit` (0, the run with it), and the commands.
- A feature: a `test` artifact for the test you added, with `green_exit` 0.
- ALREADY-FIXED or FALSE-POSITIVE: a `code-reference` (repository file and line that show it).
- A change under src/gui: also a `screenshot` or `recording` from the GUI harness (the control socket's window.screenshot), with its `sha256`.
- A change to transport, recording or undo state: also a `state-sequence` with the states a test drove, in order, and the test's name.
Use exactly these field names; the schema refuses others (a first real trial run with a manifest that used `type` and `commands` was bounced). Example for a bug fix:
```json
{"unit": "<unit id>", "worktree": "<absolute worktree>", "commit": "<sha>", "claim": "<one sentence>",
 "artifacts": [{"kind": "regression-test", "test_file": "tests/test_x.py", "test": "test_name",
                "red_command": "<command>", "red_exit": 1, "green_command": "<command>", "green_exit": 0}]}
```
Make the commit last: product code changed after the commit the manifest names fails the check. BLOCKED and NEEDS-CONTEXT reports need no manifest.
{% endif -%}
