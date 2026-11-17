# code-review pipeline (example instance)

The DESIGN-ROLES §0 flow as one instance directory: a scan finds defects, a decision model sorts
them, an Opus and DeepSeek duet fixes each one, a reviewer judges the fix, a Sonnet and DeepSeek
pair integrates it, and a supervisor watches the train.

    submit code-review <target>
      -> scan       Luna (gpt-6-luna) records findings as child units        role: scan
      -> triage     Clef (clef-flash) sorts, tiers and dedupes the children   role: triage
      -> fix        Opus lead + DeepSeek partner (duet) commits a fix         role: fix
      -> review     Luna (gpt-6-luna) accepts, rejects or is unclear          role: review
         reject -> fix again (max_rounds 3); unclear -> held for a person
      -> integrate  Sonnet lead + DeepSeek partner merges the fix             role: integrate
      -> supervise  Sol (gpt-6.1-sol) watches the train                      role: supervise
      -> complete

## Files

| File | What it sets |
| --- | --- |
| `repo.toml` | The repository, branch names, commands, report directory |
| `providers.toml` | Providers (anthropic, opencode-go, openai-codex, ollama) and the models they serve |
| `accounts.toml` | Logins lanes run under: work, codex, opencode-go, ollama-local |
| `quotas.toml`, `policy.toml`, `schedule.toml` | Usage gates (off), global limits, the dispatch job |
| `lanes.toml` | One lane per role; lanes carry no runner, so their agents come from the roles |
| `tiers.toml` | Bug tiers bug-easy, bug-medium, bug-hard and the escalation ladder |
| `agents.toml` | The "who": luna-scanner, clef, opus-deepseek-duet, luna-reviewer, sonnet-deepseek, sol-supervisor |
| `roles.toml` | The "job": scan, triage, fix, review, integrate, supervise |
| `pipeline.toml` | The flow: steps, outcome routes, the gate on triage, the loop bound on fix |
| `sandboxes.toml` | worktree-rw and read-only-scan profiles (bwrap backend, D-41, D-42) |
| `schemas/*.json` | Output schemas for each role (the D-32 subset) |
| `prompts/*.md` | Role prompts, rendered with the closed template context |
| `agents/*.md` | Agent prompts, prepended to the role prompt |
| `stages.toml`, `pairings.toml` | Empty: no stages, no old-style pairings |

## Check it

    kads --home examples/pipelines/code-review config check

Warnings are expected. The `ollama` provider runs through a command wrapper that is not verified
(`clef-run`), and it is marked in the file. The `clef` agent uses the read-only-scan sandbox profile.

`kads sim` (the next packet) will run this flow end to end on the fake adapter, with scripted
outputs for each role. It replaces `repo.path` with a temporary git repository, so `"."` is never
used as a real checkout by the simulation.

## Notes

- Lanes have no `runner`. A lane serves the roles it names, and the agents of those roles decide
  the models, accounts and tools (DESIGN-ROLES D-39).
- The fix role's `opus-deepseek-duet` agent has a `verifier` subagent that is offered only when
  `unit.files_changed > 5`. Nothing in this example sets that field, so the verifier is not offered.
- The trigger's `kind` is the selector for `kads submit`. The unit itself is a bug unless the
  trigger's `unit_kind` says otherwise.
