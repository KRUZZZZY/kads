# KADS — roles, agents, pipelines, MCP and sandboxes (design addendum R)

Status: **binding**, written 2026-11-16 by the designer/maintainer after the M0–M8 build. It extends `DESIGN.md`;
where the two disagree, this file wins. Build it as milestones R0–R9 (§12). Owner request, verbatim in spirit:

> I want to set lanes, set roles, do some basic boolean gates, set prompts for certain roles and agents for certain
> roles, and record comprehensive information about tasks in a clean format. I should be able to create any role, set
> any agent to be that role, give that agent one or more subagents for different things, set the prompts, and work with
> decision models. Agents connect through MCP tools. KADS sets up sandboxes for agents.

## 0. Why the first build fell short

M0–M8 hard-coded the *shape* of the pipeline (`fix` and `review` are the only roles, `UnitStatus` is a closed enum,
find/triage/classify are external scripts). Lanes, quotas, gates and policies are good and stay. What is missing is the
layer above them: **who does which job, with which prompt, and what happens next, all as config**.

The user's flagship example is the acceptance test for this addendum:

```
code-review request
  → Luna scans the code with prompt P1, records bugs in schema S1                (role: scan)
  → Clef sorts the bugs by difficulty + priority and dedupes them                 (role: decide)
  → Opus lead + DeepSeek 4.1 Flash partner (duet) fix each bug                    (role: work)
  → Luna reviews the fix                                                          (role: review)
  → a Sonnet + DeepSeek pair integrates accepted fixes                            (role: work)
  → a Sol session supervises the merge train                                      (role: supervise)
  → done
```

It must be expressible in **one pipeline file plus a roles file plus prompt files**, and `kads sim` must run it
end-to-end on the fake adapter in CI. Nothing in it may need Rust changes.

## 1. Vocabulary (the whole model, five nouns)

| Noun | File | One-line meaning |
|---|---|---|
| **Agent** | `agents.toml` | A reusable "who": model or pairing, account, effort, prompt files, tools, sandbox, subagents. |
| **Role** | `roles.toml` | A reusable "job": kind, which agent(s) may fill it, its prompt, its input filter, its output schema. |
| **Step** | `pipeline.toml` | A place in the flow: runs one role, has a boolean `when`, routes by outcome. |
| **Lane** | `lanes.toml` (exists) | A concurrency/quota container that serves steps. Unchanged semantics (slots, groups, accounts, tiers, gates). |
| **Unit** | DB | One task flowing through steps. Carries a dossier (§7). |

A lane serves roles (`roles = ["fix"]`, default: every `work` role), not "kinds". The old `kind`/`role` lane fields
stay as the classic-import shorthand and are translated (§11).

## 2. Agents (`agents.toml`)

```toml
[[agent]]
name     = "opus-deepseek-duet"
runner   = { pairing = "opus-deepseek" }          # or { model = "claude-opus-5-5", effort = "high" }
account  = "work"                                  # required for claude runners, enforced at launch (§4.3 of DESIGN)
prompt   = "agents/duet-lead.md"                   # agent-level system prompt, prepended to the role prompt
tools    = ["kads.*", "bash", "edit"]              # MCP/tool allowlist handed to the session (§8)
sandbox  = "worktree-rw"                           # profile from sandboxes.toml (§9)
context_cap = 180000

  # Subagents: named helpers this agent may call. Any number, each with its own model and prompt.
  [[agent.subagent]]
  name      = "partner"                            # the duet worker is just a subagent
  runner    = { model = "deepseek-4.1-flash" }
  prompt    = "agents/partner.md"
  mode      = "delegate"                           # delegate | verify | scout | parallel (see §2.2)
  max_calls = 12                                   # hard cap per parent session
  budget    = { tokens = 400000 }

  [[agent.subagent]]
  name      = "verifier"
  runner    = { model = "claude-haiku-5-5" }
  mode      = "verify"
  when      = "unit.files_changed > 5"            # boolean expr; subagent only offered when true
```

2.1. **Pairings are sugar.** `pairings.toml` keeps working; at load it expands to an agent whose lead is the main
runner and whose worker is a subagent named `partner`. New work should use `[[agent.subagent]]` directly. `kads agent
show` prints the expanded form.

2.2. **Subagent modes.** `delegate` (parent hands a subtask, gets a result), `verify` (independent check of the
parent's claim; must be a different model family if `review.diversity` says so), `scout` (read-only exploration,
returns a summary), `parallel` (N copies on disjoint subtasks, results merged by the parent). A subagent is invoked by
the parent through the MCP tool `kads_subagent_call` (§8) so the engine accounts quota/account, enforces `max_calls`
and the sandbox, and records a child run. For CLIs with native subagents (Claude Code), KADS additionally writes the
equivalent `.claude/agents/<name>.md` into the session sandbox; native calls are still recorded from the session log
(`child_run.source = "native"`). **Every subagent call lands in the dossier** with model, tokens, cost, prompt hash and
result.

2.3. An agent may be bound to many roles; a role may list several agents (`agents = [...]`) with a selection rule
(`select = "ladder" | "round-robin" | "cheapest-available" | "expr"`). `ladder` reuses the tier/escalation machinery:
attempt N uses agent N. `cheapest-available` is a failover list (D-177): the first agent whose account admits a start
now, else the first agent.

## 3. Roles (`roles.toml`)

```toml
[[role]]
name     = "scan"
kind     = "scan"                      # scan | decide | work | review | check | integrate | supervise | human
agents   = ["luna-scanner"]
prompt   = "prompts/scan-code.md"      # template; see §6
input    = "unit.kind == 'code-review'"   # which units / which artefacts this role consumes
output   = "schemas/findings.json"     # JSON Schema the session's final answer / MCP submissions must satisfy
output_to = "findings"                 # a named channel (children units) or "unit" (fields on the unit)
timeout  = "45m"
on_invalid = "retry-once"              # retry-once | fail | hold

[[role]]
name     = "triage"
kind     = "decide"                    # decision model, see §5
agents   = ["clef"]
prompt   = "prompts/triage.md"
input    = "channel.findings"          # consumes the scan's findings in bulk
output   = "schemas/triage-decision.json"
fallback = "route:medium"              # deterministic fallback if the model fails twice (§5.3)
```

Kinds, and what the engine does for each:
- `scan` — a session over a target (repo area, diff, file set) that **emits many findings** (child units or channel
  records). Not per-unit work.
- `decide` — a **decision model** (§5): reads a bundle, returns a structured decision. Used for sort/rank/dedupe/route/
  accept/escalate.
- `work` — a session that changes the repo for one unit (today's fix; also integration, docs, anything).
- `review` — an independent session that judges a unit's `work` output. Evidence-gated (the `evidence_regex` rule stays).
- `check` — a command (`internal:submit_check`, `internal:negctl`, or an external argv). Today's stages become checks.
- `integrate` — a `work` role specialised to merge accepted units into the train branch.
- `supervise` — a **long-lived** session that watches something (the merge train) with tools and may only act through
  allowlisted MCP tools; it has a heartbeat, a compaction budget and a kill/restart policy.
- `human` — parks the unit and notifies (`notify-me` or configured notifier); resumes on `kads resolve <unit> <outcome>`
  or a web/TUI action.

Rules: roles are data. The engine has **no special case keyed on a role name**. Classic behaviours (negative control,
review diversity, evidence regex, rework ladder, small-fix path) become options or built-in `check` roles, not branches
on `"fix"`/`"review"`.

## 4. Pipeline (`pipeline.toml`) and boolean gates

```toml
[pipeline]
name    = "code-review"
version = 3                      # recorded on every run; old records stay interpretable
entry   = ["scan"]               # steps a new unit may start at
[[trigger]]
on = "manual"                    # manual | schedule:<cron-ish> | event:<name> | git:<ref-pattern>
submit = { kind = "code-review", target = "{arg}" }   # what `kads submit code-review <target>` creates

[[step]]
name = "scan"
role = "scan"
next = { done = "triage" }

[[step]]
name = "triage"
role = "triage"
when = "channel.findings.count > 0"          # boolean gate; false → step skipped, `else` taken
else = "complete"
next = { done = "fix" }

[[step]]
name = "fix"
role = "fix"                                 # role names defined in roles.toml
lane = "duet-opus-deepseek"                  # optional: pin a lane; default: any lane serving the role+tier
next = { pass = "review", fail = "fix", escalate = "human" }
max_rounds = 3

[[step]]
name = "review"
role = "luna-review"
next = { accept = "integrate", reject = "fix", unclear = "human" }
```

4.1. **Gates are boolean expressions** over a documented context (the existing `expr` language: `unit.*`, `lane.*`,
`policy.*`, `signal.*`, plus `channel.<name>.{count,any,all}`, `run.<role>.outcome`, `prev.*`, `now.*`). Gate failure is
never silent: `kads why --unit X` reports the step, the gate expression, its inputs and the result.
4.2. **Outcomes are strings** declared by the role's output schema (`pass/fail/escalate`, `accept/reject/unclear`, or
anything). A step's `next` maps each declared outcome to a step name, `complete`, `drop`, or `hold:<reason>`. Validation
rejects a pipeline where an outcome has no route, a step is unreachable, a loop has no `max_rounds`/budget, or a signal
has no producer (extends `kads doctor`).
4.3. **Unit position** = `unit.step` (string) + a coarse `unit.state` (`waiting|running|held|done|dropped|failed`).
`UnitStatus` stays as the internal state machine of the *built-in* engines and is derived from `(step, state)` through a
mapping in the pipeline file (`[status_map]`); the classic pipeline ships that mapping so `import-legacy`, the merge
train, the status view-model and every existing test keep working.
4.4. **Fan-out/fan-in.** A `scan` step creates child units; `triage` consumes the channel and may merge duplicates
(`decision.merge = [[idA,idB],…]`) which marks children `merged_into`; children then flow independently. The parent
completes when all children are terminal (`join = "all-children"`).
4.5. **Train** is a pipeline too: units entering `integrate` accumulate, the train step (`kind = "supervise"` or the
built-in `internal:train`) takes a batch (existing due conditions). Gates stay `Gate` trait objects, and each may also
be declared in config (`[[gate]] name, command, pass, timeout`).

## 5. Decision models

5.1. A `decide` role gets a **bundle** (rendered by the prompt template: the findings, prior decisions, repo facts) and
must answer with JSON matching its output schema, e.g.

```json
{ "items": [ { "id": "F-12", "difficulty": 0.35, "tier": "bug-easy", "priority": 2, "duplicate_of": null,
               "rationale": "one-line-null-check, same pattern as F-9" } ],
  "merge": [["F-9","F-31"]] }
```

5.2. The engine **validates** (schema, referenced ids exist, enum values legal, no id decided twice) before applying.
Invalid → `on_invalid` (retry once with the validator's error text, then fallback). Applying a decision is one
transaction; it writes `decisions` rows and an event.
5.3. **Fallback** is deterministic and declared: `fallback = "route:medium"`, `"keep"`, `"hold:needs-human"`, or an
expression. A decision model can never wedge a unit.
5.4. **Every decision is recorded**: model, prompt hash, input ids, raw output, applied result, rationale, latency/cost.
`kads decisions --unit X|--role triage|--since 20h` and an accuracy report once outcomes exist (decision said "easy"; did
it take one round?). That is the benchmark loop feeding `tiers.toml`.
5.5. Decisions may also gate: `when = "decide:route-bug(unit) == 'hard'"` calls a decide role inline and caches the
result for the unit (limited to idempotent, schema-checked, budget-capped calls). Prefer pipelines that route by outcome.
5.6. Deterministic scorers (`kind = "check"`, `internal:score`) can fill the same schema, so a model decision can be
swapped for a rule and back without touching the pipeline.

## 6. Prompts

- Files under `prompts/` and `agents/` in the instance dir, **hot-reloaded**, hand-editable, version-controlled with the
  config (`kads config history` shows the config journal incl. prompt diffs).
- Template engine: `minijinja` (or equivalent) with a closed context: `{{ unit }}`, `{{ repo }}`, `{{ role }}`,
  `{{ agent }}`, `{{ prior.<role> }}` (previous outputs), `{{ channel.<name> }}`, `{{ rules }}` (repo rule files),
  `{{ schema }}` (the role's output schema, rendered), `{{ tools }}` (tool docs), `{{ lane }}`, `{{ round }}`. Unknown
  variables are an error at config-check time, not a blank at run time.
- Composition: agent prompt + role prompt + step suffix (`prompt_extra`) + unit context. `kads prompt render --unit X
  --step Y` prints exactly what a session would receive (also used by tests).
- Every rendered prompt is stored with its sha256 in the run record. `kads prompt diff` compares two runs' prompts.
- Variants: `prompt = ["prompts/triage-a.md","prompts/triage-b.md"]` with `variant = "hash(unit.id)"`, and the dossier
  records the variant so outcome stats compare them (needs `kads decisions --report`).
- Ship starter prompts for every role in `examples/zene/prompts/` (scan, triage, fix, review, rework, integrate, train
  supervisor, diagnostic) ported from the Python briefs (`qwen/prompt_context.py`, `qwen/*.md`).

## 7. The task dossier (comprehensive record, clean format)

Per unit, in SQLite and mirrored to disk under `runs/<unit>/<NN>-<step>/`:

```
record.json     the structured record for this run (schema-versioned, stable field names)
prompt.md       exactly what was sent (rendered), with sha256
output.json     the validated structured result (or the invalid raw output + validator error)
session.log     the raw session stream (retention-capped)
children/       one folder per subagent call (same layout, recursive)
evidence/       files the agent attached via kads_evidence_attach
diff.patch      the change for work/integrate steps
```

`record.json` fields (minimum): unit id, pipeline name+version, step, role, agent, lane, attempt/round, start/end,
outcome, gate results at entry, account+model actually used (verified), tokens in/out/cache, cost, quota windows at
start, sandbox profile and violations, prompt sha256 + variant, subagent calls (count, models, cost), decisions made,
artefacts, parent/child run ids, config snapshot id.

Commands: `kads task <id>` (timeline, human-readable), `kads task <id> --json`, `kads task <id> --md` (a pasteable
"task card"), `kads tasks --step review --outcome reject --since 2d`, `kads export --since … --format jsonl`. Events
(append-only) remain the audit log; the dossier is the readable projection. Importing legacy units creates a minimal
dossier from what the Python recorded (`legacy: true`).

## 8. MCP: the way agents talk to KADS

A `kads-mcp` crate and `kads mcp` subcommand: an MCP server (stdio for per-session child use; also a unix-socket mode
for long-lived supervisors). Each session gets `KADS_SESSION` (an unguessable, single-run, expiring token) — the server
resolves it to `(unit, step, role, agent, run_id)`. **Tools are scoped by the agent's `tools` allowlist and by role
kind**; every call is validated and written to events.

Tools (names fixed, schemas in `spec/mcp-tools.md`, generated from code):
| Tool | Who | Does |
|---|---|---|
| `kads_task_get` | all | the unit, its dossier summary, prior outputs, the rendered brief |
| `kads_progress` | all | heartbeat + a one-line note (shown in `kads tui`) |
| `kads_finding_submit` / `kads_findings_list` | scan, decide | add finding(s) validated against the role schema; list/search existing (for dedupe) |
| `kads_decision_submit` | decide | the structured decision; validated exactly like a final answer |
| `kads_result_submit` | work, review, scan, decide | the role's final structured output (preferred over scraping the transcript) |
| `kads_evidence_attach` | all | attach a file/command-output/citation to the run |
| `kads_subagent_call` | any agent with subagents | call a configured subagent (§2.2): `{name, task, inputs}` → result |
| `kads_unit_query` | decide, supervise | filtered read of units/runs/decisions (read-only, capped rows) |
| `kads_hold` / `kads_ask_human` | all | park the unit with a reason; notify |
| `kads_train_status` / `kads_train_action` | supervise | read the train; act only through a **declared action list** (`rerun-gate`, `drop-member`, `bisect`, `promote-request`…), each policy-gated and audited |
| `kads_why` | supervise, human | the explain engine output for a unit/lane/train |

Adapters write the per-session MCP config for each CLI (`.mcp.json` for Claude Code, the equivalent for OpenCode/
Codex) inside the sandbox, never into the repo. A final answer in JSON is still accepted (fallback), but the MCP submit
path is the default because it validates on the spot and the agent can fix its output before ending the session.
Never expose repo-mutating or secret-reading tools through KADS MCP; agents have their own file/bash tools inside the
sandbox. Rate limits and per-tool budgets are configurable (`[mcp]` in `policy.toml`).

## 9. Sandboxes (`sandboxes.toml`)

```toml
[[sandbox]]
name    = "worktree-rw"
backend = "bwrap"                 # bwrap | landlock | haiku-exec | none  (none is flagged by `kads doctor`)
worktree = { mode = "fresh", from = "unit-base", branch = "{unit.branch}" }   # KADS creates + removes it
fs.read  = ["/usr", "{repo.root}/.git/objects", "{instance}/prompts"]
fs.write = ["{worktree}", "{run_dir}", "{tmp}"]
net      = "deny"                 # deny | loopback | allow | allowlist:["api.anthropic.com"]
env      = { allow = ["PATH","HOME","LANG","KADS_SESSION"], from_account = true }   # account dir mounted read-only per account
limits   = { cpu_s = 7200, mem_gb = 6, procs = 512, disk_gb = 40, wall = "90m" }

[[sandbox]]
name = "read-only-scan"
backend = "bwrap"
worktree = { mode = "detached", from = "integration-tip", readonly = true }
fs.write = ["{run_dir}","{tmp}"]
net = "loopback"
```

Rules: KADS (not the agent) creates the worktree before launch and cleans it up after (with the disk-floor gate and the
existing "never remove a worktree others use" rule — check alternates first); credentials are mounted from **account
config paths only**, read-only; no secret file ever enters a prompt; violations (denied write/network attempts where the
backend can report them) are recorded per run; `kads sandbox test <profile>` runs a self-check (can write the
worktree, cannot write the repo, cannot reach the network); `kads doctor` flags `none`. The write-jail behaviour of
`haiku-exec` is reproduced by the `haiku-exec` backend wrapper so nothing regresses before bwrap/landlock are proven
on this box. Sessions with `backend = "none"` require an explicit per-agent `unsandboxed = true` and a note.

## 10. Other integrations this needs (all in scope for this addendum)

1. **Submit/trigger surface**: `kads submit <kind> <target>`; `[[trigger]]` for manual/schedule/event/git; stdin JSON
   for scripts; the MCP/CLI/TUI all use the same call.
2. **Simulation**: `kads sim <pipeline> [--scenario file]` runs a synthetic unit through every step with the fake
   adapter (scripted outputs per role, incl. invalid output, timeouts, limits, rejections) and prints the trace. Every
   shipped pipeline must pass its own scenario in CI.
3. **Scaffolding**: `kads role add|clone|show|rm`, `kads agent add|clone|show|rm`, `kads step add|rm|move`, `kads
   pipeline show --graph` (ASCII + Mermaid), `kads init --template classic|code-review|minimal`; all edits via
   `toml_edit`, comments preserved, validated before apply.
4. **Editor support**: `kads config schema` emits JSON Schema for every file (VS Code/taplo autocompletion).
5. **Human steps and notifications**: `human` role; notifier targets (`notify-me`, command, none) configurable per event;
   quiet-hours in `schedule.toml`.
6. **Outcome analytics**: per role/agent/prompt-variant acceptance rate, rounds-to-accept, cost per accepted unit,
   decision accuracy; feeds `tiers.toml` suggestions (the existing benchmark logic moves here).
7. **Config snapshots**: each run stores the config snapshot id so a record is always replayable and explainable.
8. **Multiple instances / repos** (kads issue #1): nothing in this design may assume the Zene repo; the Zene setup is
   just `examples/zene/`.
9. **External actions are policy-gated and off by default**: pushing, PR creation, issue sync, CI triggers. Each is a
   named action in `policy.toml` with an owner note and expiry (the CI-push incident).
10. **Cost/limit awareness for new roles**: scan/decide/supervise sessions go through the same quota/account/brake gates
    as workers; a role can declare `needs.account`; supervisors have a hard session-count and cost ceiling.
11. **Backwards compatibility**: `import-legacy` keeps working and maps legacy statuses onto the classic pipeline.

## 11. Compatibility rule (do not break what works)

The existing 502 tests stay green. The shipped `examples/zene/` becomes the **classic pipeline written in the new files**
(`roles.toml`, `agents.toml`, `pipeline.toml` plus the existing ones), with `kads plan` and `kads why` output unchanged
for the same imported state (compare against `spec/SHADOW-2026-11-16.md`). Old lane fields (`kind`, `role`, `runner`,
`pairing`) load and are translated at config load; `kads config check` prints the translation under `--explain-legacy`.
No flag-day: a config with no `pipeline.toml` loads as the classic pipeline.

## 12. Milestones (each ends with tests + a short `spec/PROGRESS.md` entry)

- **R0 Design review**: write the data model (tables: `roles`-free — roles are config; add `unit.step/state`, `runs`,
  `run_children`, `decisions`, `channels/records`, `session_tokens`), the TOML schemas, and a migration plan; list every
  place that matches on `UnitStatus`/`LaneRole::Fix|Review` and how each is replaced. Record as `DECISIONS.md` D-26+.
- **R1 Config model**: `agents.toml`, `roles.toml`, `pipeline.toml`, `sandboxes.toml`; loader, validation (§4.2 rules),
  hot reload, legacy translation, `kads agent|role|step|pipeline` commands, schema export, doctor rules.
- **R2 Engine core**: step/state machine, `when/else/next`, outcomes, channels and fan-out/fan-in, dispatch gates for
  steps (`kads why --unit` explains step + gate), classic pipeline reproduced through it (shadow parity).
- **R3 Prompts and dossier**: template engine, `prompt render/diff`, run records on disk and in SQLite, `kads task`,
  `tasks`, `export`.
- **R4 Generic agent runner**: any role kind other than the built-in checks runs through one path: render prompt →
  sandbox → adapter → validate output → apply → record. `work`/`review`/`scan`/`decide`; subagent model incl. duet
  re-expressed; decisions table, validation, fallbacks, `kads decisions`.
- **R5 MCP server**: `kads-mcp`, session tokens, the §8 tool set, per-CLI config writers, audit, tests with the fake
  adapter driving tools.
- **R6 Sandboxes**: `bwrap` and `haiku-exec` backends first (landlock if time), worktree lifecycle, `sandbox test`,
  violation recording, doctor rules.
- **R7 Supervise + human roles**: long-lived supervisor sessions (heartbeat, compaction budget, restart), train actions
  via MCP, `human` role + notifier.
- **R8 Sim + templates + analytics**: `kads sim`, scenario files, `init --template`, the code-review example pipeline and
  its CI scenario, outcome/decision analytics.
- **R9 UI + docs + cutover amendments**: view-model/TUI/Rune show steps, roles, runs; `kads task` from the UI;
  CONFIG.md regenerated and test-guarded for the new files; ROLES.md tutorial ("add a role in five minutes");
  `CUTOVER.md` updated; TRACEABILITY re-scored.

## 13. Acceptance (the owner's list, as tests)

1. `examples/pipelines/code-review/` contains `agents.toml`, `roles.toml`, `pipeline.toml`, prompts and schemas for the
   §0 flow (Luna scan, Clef decide, Opus+DeepSeek duet fix, Luna review, Sonnet+DeepSeek integrate, Sol supervise);
   `kads config check` passes; `kads sim` completes it on the fake adapter, including a rejected-then-fixed round and an
   invalid decision that falls back.
2. Changing the triage prompt file changes the next rendered prompt without restart; `kads prompt render` shows it.
3. `kads role add reviewer2 --kind review --agent luna` plus one `[[step]]` makes it run, with no Rust change.
4. A decision model's invalid JSON never wedges a unit (fallback + event + dossier entry).
5. A subagent call from a fake lead is accounted, capped (`max_calls`), recorded as a child run, and shown in
   `kads task`.
6. An MCP client (test harness) can claim its brief, submit findings, call a subagent, attach evidence and submit a
   result, with an out-of-scope tool refused and audited.
7. A sandboxed fake session cannot write outside its worktree; the attempt is recorded; `kads sandbox test` passes on
   this machine for the backends enabled.
8. Classic pipeline parity: `kads plan`/`slots`/`why` on the imported 2026-11-16 state match the pre-change outputs.
9. `kads task <id> --md` for a unit that went scan → … → complete reads as a clean card a person can follow.

## 14. Build constraints (unchanged, restated)

Only write inside `zene-queue/`. Opus lead + Haiku workers (owner's standing instruction): lead designs/reviews, workers
edit/build/test in narrow packets. Keep Haiku sessions under 100K context. Targeted builds (`-j2`), `target/` ≤ 12 GB
including the GUI, disk floor 100 GB free on `/home`. Unpiped exit codes. Never run a real model, push, or touch the live
Python pipeline or `qwen/` state; sandbox tests use temp dirs only. A snapshot of the pre-addendum tree is at
`~/zene-queue-snapshots/zene-queue-pre-roles-2026-11-16.tar.zst`. If something here is wrong or too big, record the
better choice in `DECISIONS.md` and say so in the report; the design belongs to the lead, within the owner's list above.
