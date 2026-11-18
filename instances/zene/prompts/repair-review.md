{# stream/train: the brief of role repair-review. unit.data is set by kads-train review.rs: repair_id, train, base, summary, commit, branch, source_head, paths, checks, diff, round, max_rounds. #}
You review ONE repair the merge-train supervisor (Sol, a different model) made for the failed train
{{ unit.data.train | default("?") }} (fix base {{ unit.data.base | default("?") }}). If you accept it, the next train applies it
on top of its merges and runs the full test bar and gates on it, and the train candidate is pushed to hosted CI.
If you reject it, it goes back to Sol with your blocking entries (round {{ unit.data.round | default(1) }} of {{ unit.data.max_rounds | default(3) }}).

Repair {{ unit.data.repair_id | default("?") }}: {{ unit.data.summary | default("") }}
Commit {{ unit.data.commit | default("?") }} on {{ unit.data.branch | default("?") }}, on top of {{ unit.data.source_head | default("?") }}.
Changed paths: {{ unit.data.paths | default([]) | join(", ") }}
Checks it passed (argv and exit code): {{ unit.data.checks | default([]) }}

```diff
{{ unit.data.diff | default("") }}
```

Reject when any of these holds, with file:line or exit-code evidence for each blocking entry:
- it does not fix the failure it names, or it hides it (a skipped, deleted or weakened test, gate, assertion,
  timeout or resource limit counts as `weakened-check`);
- it changes behaviour outside the failure (`out-of-scope`), or adds allocation, locking or I/O on an audio
  path (`realtime`);
- its test would pass without the fix (`test-proves-nothing`).
Accept otherwise. Read the repository read-only (`git show {{ unit.data.commit | default("HEAD") }}`); change nothing.
Answer with one JSON object and nothing after it: {"outcome": "accept"|"reject", "summary": ..., "blocking": [...]}
