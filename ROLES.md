# Roles, steps and pipelines

Status: written 2026-11-16 against the tree as it stood that day (`target/debug/kads`, built with
`cargo build -p kads-cli -j2`). Design: `spec/DESIGN-ROLES.md`. Decisions: `spec/DECISIONS.md` D-26 to D-47.

Every command line in the tutorial below was run in a scratch home under `target/tmp/`. Output is
summarised, not pasted. Where something did not work as the design text says, the text says so, and the
list of gaps at the end collects them. Items marked **(not run)** were read from the code or spec and were
not exercised here.

Run the commands from the `zene-queue/` directory. `K` is the binary and `H` is a scratch home:

```sh
K=target/debug/kads
H=target/tmp/roles-demo
```

---

## Add a role in five minutes

The goal: a second reviewer that looks at every accepted fix, starting from the minimal example. The
minimal example is `work -> review -> complete`, with a rejection loop back to `work`. After this section
the flow is `work -> review -> review2 -> complete`, and `review2` is served by its own role and agent.

### 0. Start from the minimal template

```sh
$K --home $H init --template minimal
```

This writes the instance files under `$H` and validates them. Two roles (`work`, `review`), one agent
(`worker`), one pipeline and one scenario are in place.

### 1. Add an agent

```sh
$K --home $H agent add reviewer --model claude-sonnet-5-5 --effort high --account work
$K --home $H agent set reviewer sandbox=read-only-scan 'tools=["kads_task_get","kads_evidence_attach","kads_result_submit"]'
```

`agent add` takes a model that `providers.toml` already serves. Minimal has only `claude-sonnet-5-5`. To use
another model, add a `[[model]]` block to `providers.toml` by hand first. `agent set` takes `key=value`
pairs as TOML literals. The read-only sandbox is `read-only-scan`, from `sandboxes.toml`.

### 2. Write the prompt and the output schema

`role add` checks that its files exist, so write them first. The prompt is a minijinja template rendered
with the closed context (section "Prompts"). Save as `$H/prompts/review2.md`:

```markdown
# Second review: {{ unit.title }}

You are the second reviewer for {{ repo.name }}. The first review accepted this fix. Check that
acceptance before the unit completes. Unit {{ unit.id }}, round {{ round }}.
{% if prior.review is defined and prior.review.summary is defined %}
## First review said

{{ prior.review.summary }}
{% endif %}
## Rules

- Look for a regression the first review could have missed: a changed signature, a deleted test,
  a path it did not read. Cite file and line for every blocking entry.
- State your confidence: high when you read the whole change, low when you did not.

{{ rules }}

## Answer

Answer with one JSON object that matches the schema below, and nothing else.

{{ schema }}

## Tools

{{ tools }}
```

The `is defined` guard matters. Strict undefined is on, so a bare `{{ prior.review.summary }}` fails when
no review has run yet. Save the schema as `$H/schemas/review2.json`. Schemas use the in-house subset
(D-32: `type`, `properties`, `required`, `enum`, `items`, bounds, `additionalProperties`, local `$ref`):

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "Second review verdict",
  "type": "object",
  "required": ["outcome", "summary", "blocking", "confidence"],
  "additionalProperties": false,
  "properties": {
    "outcome": {"enum": ["accept", "reject", "unclear"]},
    "summary": {"type": "string"},
    "confidence": {"enum": ["high", "medium", "low"]},
    "blocking": {
      "type": "array",
      "items": {
        "type": "object",
        "required": ["category", "what", "evidence"],
        "additionalProperties": false,
        "properties": {
          "category": {"enum": ["regression", "not-fixed", "test-proves-nothing", "out-of-scope"]},
          "what": {"type": "string"},
          "evidence": {"type": "string"}
        }
      }
    }
  }
}
```

The `outcome` enum is what the step routes on (section "Outcomes").

### 3. Add the role

```sh
$K --home $H role add reviewer2 --kind review --agent reviewer --prompt prompts/review2.md --output schemas/review2.json
```

Output: `role reviewer2 added (kind review)`, and one warning: `no step uses role reviewer2 yet`. Step 4
removes it. `config check` also warns that no enabled lane serves the role until step 5.

### 4. Route a step into it

```sh
$K --home $H step add review2 --role reviewer2 --from review.accept --next accept=complete --next reject=work --next unclear=hold:needs-human
```

`--from review.accept` routes the existing `review` step's `accept` outcome into the new step. It replaces
the old `accept = complete` route, and the tool says so:
`warning: review.accept routed to complete; now routes to review2`. `--next` lists this step's own routes.
A step added with `--next` alone and no `--from` is unreachable from the entry, and `step add` refuses it.

`pipeline show --graph` now shows `review --accept--> review2`, then the three routes of `review2`.

### 5. Let a lane serve it

```sh
$K --home $H lane set review-lane 'roles=["review","reviewer2"]'
```

A lane serves the roles it names (D-28). Work is only dispatched to a role that some enabled lane serves.
The lane's `account` must match the providers of the agent.

### 6. Check

```sh
$K --home $H config check
$K --home $H pipeline show --graph
```

`config check` prints `config ok (<hash>)` and the tier warnings that the minimal template always has
(`tier bug-easy has no enabled lane`, and the same for medium and hard). The `reviewer2` warning is gone.
Validation rules are in CONFIG.md, section "Roles model".

### 7. Simulate

Save this as `$H/scenarios/review2.toml`. The worker runs `work` and `review`. The reviewer runs `review2`.
The second review rejects round 1 with evidence, the fix is redone, and both reviews accept round 2:

```toml
[sim]
submit = { kind = "minimal", target = "src/" }
max_ticks = 40

[[agents.worker.steps]]
lines = ["work: round 1"]
files = [["src/lib.txt", "pub fn lib() -> u32 { 1 }\n"]]
commit_message = "work: give lib a body"
report = '{"outcome": "pass", "summary": "Gave lib a body."}'

[[agents.worker.steps]]
lines = ["review: round 1"]
report = '{"outcome": "accept", "summary": "The body is right.", "blocking": []}'

[[agents.worker.steps]]
lines = ["work: round 2"]
files = [["src/lib.txt", "pub fn lib() -> u32 { 1 }\n// returns 1\n"]]
commit_message = "work: state what lib returns"
report = '{"outcome": "pass", "summary": "Stated what lib returns."}'

[[agents.worker.steps]]
lines = ["review: round 2"]
report = '{"outcome": "accept", "summary": "The body is right.", "blocking": []}'

[[agents.reviewer.steps]]
lines = ["second review: round 1"]
report = '{"outcome": "reject", "summary": "The fix changes the return type.", "confidence": "high", "blocking": [{"category": "regression", "what": "lib returns u32 now; the caller expects i64.", "evidence": "src/lib.txt:1"}]}'

[[agents.reviewer.steps]]
lines = ["second review: round 2"]
report = '{"outcome": "accept", "summary": "Checked the caller.", "confidence": "high", "blocking": []}'

[expect]
parent_state = "done"
max_ticks_used = 40

[expect.min_runs]
work = 2
review = 2
reviewer2 = 2
```

```sh
$K sim $H --scenario $H/scenarios/review2.toml --keep
```

The trace has six ticks: `work -> review (accept) -> review2 (reject) -> work -> review (accept) ->
review2 (accept) -> complete:done`. Every `EXPECT` line is `ok`, and the last line is `sim: ok`. The
`--keep` flag prints `home: <path>`. That path is the temporary home, and `task` and `why` can read it.
The sim copies `$H` and never changes it. Scenario steps are consumed in order, one per session, per agent.

Note the key in `[expect.min_runs]`. It is the **role** name (`reviewer2`), not the step name (`review2`).
With the step name the expectation fails with `got 0`.

### 8. Inspect

Use the kept home from step 7, and the unit id printed in the sim output (`sim unit <id> after 6 ticks`):

```sh
SIMH=<the home: path printed by sim --keep>
U=<the unit id>
$K --home $SIMH task $U --md        # pasteable task card: timeline, outcome, runs
$K --home $SIMH why --unit $U       # where the unit sits, and the route that moved it
$K --home $SIMH stats --by role     # per role: runs, outcomes, acceptance
```

`task --md` lists each run in order (`review2 — reviewer — reject`), the outcome and the run folder.
`why --unit` shows the step, the state and the rounds per step (`rounds review2=2, review=2, work=2`).
`stats --by role` shows `reviewer2  2  2  accept:1 reject:1  50%`.

The prompt the reviewer actually received is also available:

```sh
$K --home $SIMH prompt render --unit $U --step review2
```

Editing `prompts/review2.md` changes the next rendered prompt with no restart. The sha256 line changes.
`prompt diff <run A> <run B>` takes integer run ids from `task --json`.

### Gotchas met while writing this section

- `role add` refuses a prompt or schema path that does not exist, and changes nothing.
- `step add ... --next` without `--from` makes the step unreachable, and the edit is refused.
- `[expect.min_runs]` counts by role name.

---

## The five nouns

The whole model is five nouns. Each has one file, except the unit, which lives in the database.

**Agent** (`agents.toml`) is a reusable "who". It is a model and effort, or a pairing, plus the account it
runs under, its prompt files, the tool allowlist, its sandbox profile and any subagents. An agent does not
know its job. A model can run under several roles, and one role can list several agents.

**Role** (`roles.toml`) is a reusable "job". It has a kind (`scan`, `decide`, `work`, `review`, `check`,
`integrate`, `supervise`, `human`), the agents that may fill it (and a selection rule), its prompt
templates, its output schema, its outcomes and its failure policy (`on_invalid`, `fallback`, `timeout`).
The kind decides what the engine does with the result. The engine has no special case for a role name.

**Step** (`pipeline.toml`) is a place in the flow. It runs one role, may pin a lane, may carry a boolean
`when` gate with an `else` target, routes each outcome to a target, and may set `max_rounds`, `join` and a
budget. A unit is at exactly one step at a time.

**Lane** (`lanes.toml`) is a concurrency container: how many sessions run at once (`max_open`), which
account they use, which tiers they take, and which roles it serves (`roles = [...]`). A lane decides when
and where work runs. It does not name the model when the role names agents (D-39).

**Unit** (database) is one task flowing through the steps. It carries its position (`pipeline`, `step`,
`state`, `parent`), its `data` (outputs keyed by role, rounds per step, previous outcome), and its runs. The
readable projection of a unit is its dossier (section "The dossier").

---

## Role kinds and what the engine does

| Kind | What the engine does | Default outcomes | Notes |
| --- | --- | --- | --- |
| `scan` | A session over a target that emits many findings. Each finding becomes a child unit through a named channel (`output_to`). | `done`, `empty` | Not per-unit work. Findings can arrive by `kads_finding_submit` (D-40). |
| `decide` | A decision model. It reads a bundle, returns JSON that must match its schema, and the engine applies it. It does not edit the repository. | `done` | Validated, retried once on invalid output, then falls back (section "Decision models"). |
| `work` | A session that changes the repository for one unit. Checks run after it. | `pass`, `fail`, `escalate`, `hold` | `checks` may name `internal:submit_check` or `internal:negctl`. |
| `review` | An independent session that judges a unit's work. | `accept`, `rework`, `reject`, `escalate` | `evidence = true` (the default) makes a rejection cite evidence, or the engine asks once more and then accepts. |
| `check` | No session. A deterministic command or an internal check. | `pass`, `fail` | Engines: `internal:submit_check`, `internal:negctl`, `internal:score`, or `command` with an argv. `internal:score` writes a decision row with model `internal:score`, so a rule can stand in for a model (DESIGN-ROLES 5.6). |
| `integrate` | A `work` role specialised to merge accepted units into the train branch. | `pass`, `fail`, `escalate`, `hold` | Same engine path as `work`. |
| `supervise` | A long-lived session that watches something (the merge train, classically). | `done`, `continue` | `[role.supervise]` sets heartbeat, compaction and restart ceilings, spend ceiling, and `max_sessions` (CONFIG.md). Train actions only through `policy.toml` `[actions] train` (D-47). |
| `human` | Parks the unit and notifies. A person releases it with `kads resolve`. | `resolved` | No agents. `engine = ""`. Not run here (see below). |

Default outcomes apply when a role sets no `outcomes` list. If its output schema has an `outcome` enum,
validation uses that enum (CONFIG.md, "Roles model"). `kads role show` prints the kind defaults under
`declared_outcomes`, which can differ from what validation uses. That is a known gap (see "Gaps").

**Engines.** `engine` picks the executor: `generic` (the default: render, sandbox, adapter, validate, apply,
record), `builtin:fix`, `builtin:review` and `builtin:diagnose` (the classic pipeline's own engines, D-34),
`internal:<check>`, or `command`. A new pipeline uses `generic`.

**Human steps (not run here).** The design is that a `human` step parks the unit with `data.human` set and
state `held`, and sends a `human` notice. `kads resolve --list` shows units parked that way, and
`kads resolve <unit> <outcome> [--note TEXT]` routes them. The park happens when the supervisor dispatches the
human step, which this document did not run. Testing a unit moved there by hand (`kads unit move`) is not
enough: `resolve` refuses it with "not awaiting a person", because nothing set `data.human`.

**Creating a human role.** `kads role add ask --kind human` writes a valid role: `engine = ""` and no agents.
It refuses `--agent`, `--engine` and `--command`, since a person resolves the step. The same command also
creates the check and command roles: `kads role add gate --kind check --engine internal:negctl`, or
`kads role add lint --kind check --command ./scripts/lint.sh --fast` (which selects engine `command`; put
`--command` last, because it takes every word after it).

Then `kads step add ask --role ask --from review.unclear --next resolved=complete` routes it. `config check`
accepts that.

---

## Outcomes, routing and loops

A role reports one outcome string. The step's `next` table maps each outcome to a target:

```toml
[[step]]
name = "fix"
role = "fix"
next = { pass = "review", fail = "fix", escalate = "hold:needs-human", hold = "hold:held" }
max_rounds = 3
```

**Targets** are a step name, `complete` (done), `drop` (dropped), `fail`, or `hold:<reason>`.
`kads pipeline show --graph` prints every route as `step --outcome--> target`. `--mermaid` prints the same
as a flowchart.

**Validation** (CONFIG.md, "Roles model") rejects a pipeline when:
- an outcome the role declares has no route, unless the step has `"*"`;
- a route names an outcome the role does not declare (`step set review next.bogus=complete` fails with
  `outcome bogus is not declared by role review`, verified);
- a target is not a step or a terminal;
- a step is not reachable from `entry`;
- a cycle has no `max_rounds` and no `budget.sessions`;
- a prompt, schema or check name is missing.

Missing route, checked here: deleting `unclear` from `review`'s `next` fails with
`outcome unclear of role review has no route in next (add it, or use "*")`.

**Reserved `next` keys.** Any step may declare these, whatever its role declares:

| Key | Taken when | Without it |
| --- | --- | --- |
| `exhausted` | The step's `max_rounds` is used up. | The unit holds. (CONFIG.md; not exercised) |
| `children-done` | A parent with `join = "all-children"` has every child settled. | The parent completes. |
| `*` | An outcome has no key of its own. | A missing outcome key is an error. |
| `diagnose` | The diagnostic checkpoint (D-44) asks a generic work step to diagnose. | The unit holds with a reason. |

`diagnose` is in the validator's reserved list (`crates/kads-core/src/config/validate.rs:62`) and in D-44,
but CONFIG.md does not list it. See "Gaps".

**Gates.** `when` is a boolean expression over the documented context. The sim example uses
`channel.findings.count > 0`. A false gate takes `else`. The gate result is recorded and `kads why --unit`
reports it. The `when` key is evaluated when a unit enters the step (CONFIG.md, pipeline.toml table; the
expression grammar is under "Condition expressions"). Inline
`decide:` calls inside a gate are deferred (D-35). Route by outcome instead.

**Loops.** `max_rounds` counts the rounds through a step. In the code-review example the fix loop has
`max_rounds = 3` and `fail = "fix"`. Use `exhausted` to choose what happens at the limit. The sim verified
rounds per step in `why --unit` (`rounds review2=2, review=2, work=2`).

**Terminal steps.** `pipeline show` prints a `terminal:` line. In the code-review example it is `supervise`,
whose only route is `done -> complete`. In the minimal example it is `(none)`, because every route leads to
another step or a hold.

---

## Fan-out, join and bulk decisions

A `scan` step writes its findings to a channel and creates one child unit per finding (D-30). Children are
created at the target step `@<channel>` in state `pending`. When the parent routes onward (for example
triage's `done` goes to `fix`), its pending children move to that step, and the parent waits at its own step
for `join = "all-children"`. The parent routes `children-done` when every child has settled, or completes
without it.

Decisions apply to the children before they move. A child a decision merges (`merge = [[A,B]]`) is marked
`merged_into` and dropped.

**Bulk decisions (D-38).** The first child routed into a `decide` step runs the session and decides for every
pending sibling of the same parent in one transaction. The siblings then route without a session. The
code-review sim shows this: `child .1` ran the triage session, and `child .2` routed `triage:waiting ->
fix:waiting` with no session. A fallback holds the unit that ran the session.

Child ids are `<parent>.<n>`. `kads task <parent> --md` lists the children with their state.

---

## Decision models

A `decide` role returns a structured decision. Its output schema describes items and merges, for example:

```json
{ "items": [ { "id": "F-12", "difficulty": 0.35, "tier": "bug-easy", "priority": 2,
               "duplicate_of": null, "rationale": "one-line-null-check" } ],
  "merge": [["F-9", "F-31"]] }
```

**Validation** runs before the decision applies (DESIGN-ROLES 5.2; the subset validator is D-32): the
schema, that every item id exists as a child or channel record of the decision's owner, that enum values are
legal, and that no id is decided twice. The sim's invalid item produced this line:

```
FALLBACK ... decision fallback: route:bug-medium: item 'child-404': 'child-404' is not a child unit or channel record of the decision's owner
```

**on_invalid** (`retry-once`, `fail` or `hold`) decides what happens first. `retry-once` sends the validator's
error back once. **fallback** is then deterministic and declared on the role: `route:<tier>`, `keep` or
`hold:<reason>`. A decision never wedges a unit.

**Recording.** Every decision is a row with model, prompt hash, input ids, raw output, applied result and
rationale. Read them with:

```sh
$K --home $H decisions --unit <parent>            # the table: AT, ROLE, MODEL, RESULT, ITEMS, MERGED, RATIONALE
$K --home $H decisions --role triage --since 2d
$K --home $H decisions --report                   # decided children by tier, against what became of them
```

Accuracy and tier suggestions are in `kads stats` (section "Analytics"). On the sim homes, which have no
tiered children, `kads decisions --report` prints `no decided children with a tier to report on`.

---

## Subagents

A subagent is a named helper an agent may call. It is configured in `agents.toml`:

```toml
[[agent]]
name = "opus-deepseek-duet"
runner = { model = "claude-opus-5-5", effort = "medium" }
account = "work"
sandbox = "worktree-rw"
tools = ["kads.*"]

  [[agent.subagent]]
  name = "partner"
  runner = { model = "opencode-go/deepseek-v4.1-flash" }
  prompt = "agents/partner.md"
  mode = "delegate"
  max_calls = 12
  budget = { tokens = 400000 }
```

**Modes** (DESIGN-ROLES 2.2): `delegate` (hand a subtask, get a result), `verify` (an independent check of the
parent's claim), `scout` (read-only exploration), `parallel` (see gaps). `max_calls` defaults to 5 per parent
session. `budget` caps `tokens` and `usd`.

**The call.** The parent calls the MCP tool `kads_subagent_call` with `{name, task, inputs}`. KADS checks the
subagent's `when` (`crates/kads-job/src/subagent.rs:92`), `max_calls` and `budget.tokens`, runs it as a child
run, and records it. The child run lands in the parent run's `children/` folder, and the task card shows it:

```
2. fix — opus-deepseek-duet — pass — $0.00
   - partner (delegate, sim-opus-deepseek-duet-partner) — $0.00
```

The code-review sim runs this path with the fake adapter. Nothing calls a real model here.

Gaps: subagent sessions get no `KADS_SESSION` token (see "Gaps"). Subagent prompts are not templated. The
`verifier` subagent in the code-review example is never offered, because nothing sets `unit.files_changed`.

---

## MCP tools and sessions

Agents reach KADS through an MCP server. `kads mcp --stdio` serves one session, with the token in
`KADS_SESSION`. `kads mcp --socket PATH` serves a supervisor. D-155: a session the dispatcher starts gets
its own `kads mcp --socket <run>/kads-mcp.sock`, run by the session's KADS process outside the session's
jail, and its CLI starts `kads mcp --relay <socket>` (no config or store needed in the jail); the stdio
server is only the fallback. `kads mcp tools` prints the 14-tool table.
The table is also in `spec/mcp-tools.md`, which is generated from the code. The tools are: `kads_task_get`,
`kads_progress`, `kads_finding_submit`, `kads_findings_list`, `kads_decision_submit`, `kads_result_submit`,
`kads_evidence_attach`, `kads_subagent_call`, `kads_unit_query`, `kads_hold`, `kads_ask_human`,
`kads_train_status`, `kads_train_action`, `kads_why`.

**Scope.** Every call resolves the session token, checks the tool against the agent's `tools` allowlist and
the role's kind, then executes or refuses it. Each call is audited as one event with actor `mcp:<agent>`
(`crates/kads-mcp/src/server.rs`).

**Tokens.** A token is single-run, expires, and only its SHA-256 is stored (`session_tokens`, D-29). It is
revoked when the session ends (`run_turn` in `agent_run.rs`).

**Protocol.** The server is in-house JSON-RPC 2.0 (D-33). The MCP protocol version and the per-CLI config
writers (`.mcp.json`, OpenCode, Codex) are written from memory and are **unverified against the real CLIs**.
REAL-TRIAL.md section 3 lists what must be checked first.

---

## Sandboxes

`sandboxes.toml` defines profiles. An agent names one with `sandbox = "<name>"`:

```toml
[[sandbox]]
name = "worktree-rw"
backend = "bwrap"
worktree = { mode = "fresh", from = "unit-base", branch = "{unit.branch}" }
fs.read = ["/usr", "{repo.root}/.git/objects", "{instance}/prompts"]
fs.write = ["{worktree}", "{run_dir}", "{tmp}"]
net = "deny"
env = { allow = ["PATH", "HOME", "LANG", "KADS_SESSION"], from_account = true }
limits = { cpu_s = 7200, mem_gb = 6, procs = 512, disk_gb = 40, wall = "90m" }
```

- **Backends.** `bwrap` is implemented: it binds the filesystem read-only, binds `fs.write` read-write, mounts
  the account's config directory read-only, and unshares namespaces (D-41). `haiku-exec` delegates the write
  jail to the claude wrapper. `landlock` is deferred (D-35). `none` is flagged by `kads doctor` unless the agent
  sets `unsandboxed = true`.
- **Worktrees.** `fresh` and `detached` make a per-run worktree that KADS removes after the run only when it
  recorded it, it is clean, no process runs in it and no alternate names it. `worktree.from` is not read yet:
  every mode starts from the fix base (D-41).
- **Network.** `deny`, `loopback`, `allow`, or `allowlist:[...]`. An allowlist is recorded but not enforceable
  with bwrap; doctor warns.
- **Limits** are read into the profile (`sandbox show` prints them). Enforcement was not checked here.

Commands:

```sh
$K --home $H sandbox list
$K --home $H sandbox show worktree-rw
$K --home $H sandbox test worktree-rw
```

`sandbox list` and `show` ran on the scratch home. `sandbox test` is a self-check: a write inside the
worktree, a write into the repository outside it, a write into `$HOME`, and the network interfaces.

**The self-check no longer depends on `TMPDIR`.** It builds its throwaway repository under the instance,
at `<home>/<state_dir>/sandbox-test-<pid>` (for example `$H/state/sandbox-test-<pid>`), never under the temp
directory. The bwrap profile replaces `/tmp` with an empty tmpfs (`--tmpfs /tmp` in `crates/kads-adapters/src/sandbox.rs`),
so a repository under `/tmp` would not be the host's repository at all. Each write probe is judged from
the host after the sandboxed command: a file that the profile allows must exist on the real filesystem,
and a file that it forbids must not. The exit status is reported but does not decide the verdict. A
write the jail hid in its own tmpfs therefore counts as contained, not as a leak.

Any run whose instance, repository or worktree lies under `/tmp` is refused before it starts, with
`path <p> is under /tmp, which the sandbox replaces with an empty tmpfs; move the instance/repo out of /tmp`.
Move the instance and the repository out of `/tmp` instead of setting `TMPDIR`.

---

## Prompts

**Files.** Prompt files live under the instance directory (`prompts/`, `agents/`). Paths in config are relative
to the config directory. They are read on every render, so an edit applies to the next session with no restart.

**Composition.** A session's prompt is the agent's `prompt` files, then one of the role's prompt files (a
variant), then the step's `prompt_extra`. The parts are rendered and joined with a blank line.

**Template context.** Every key is always present. Unknown names are errors, not blanks.

| Variable | Meaning |
| --- | --- |
| `unit` | `id`, `kind`, `title`, `status`, `round`, `priority`, `data`, ... |
| `repo` | The `[repo]` section of `repo.toml`. |
| `role` | The role. |
| `agent` | The agent running the session, with `pairing:`/`lane:` expanded. |
| `step` | The step the session runs for. |
| `lane` | The lane the unit runs on. |
| `round` | The unit's rework round. |
| `prior.<role>` | The latest output of that **role** (`outcome`, plus its fields). |
| `channel.<name>` | The records written to that channel. |
| `rules` | The text of the files listed in `repo.toml` `[rules] files`. |
| `schema` | The role's output schema, pretty-printed. |
| `tools` | One line per tool. |
| `vars` | The `[prompt_vars]` table of repo.toml, plus `report_dir` (D-55). Always present. |
| `brief` | The built-in brief values of a `builtin:fix` or `builtin:review` role (`{}` for other roles). See CONFIG.md, Prompt templates. |

`prior.<role>` is keyed by role name, not step name. The review2 prompt reads `prior.review`, which is the
`review` role's output. It is set because the sim ran `review` before `review2`.

**Strict mode.** `config check` renders every prompt a role, agent, subagent or step names, against a
synthetic context, so an unknown variable fails at check time: `roles.toml: template error in prompts/fix.md:
line 3: undefined variable ...`. Guard optional fields with `is defined`.

**Variants.** `prompt = ["prompts/triage-a.md", "prompts/triage-b.md"]` with `variant = "hash(unit.id)"` gives
each unit a fixed file, recorded in the rendered prompt. `kads stats --by variant` compares them.

**Commands** (all verified on the scratch homes):

```sh
$K --home $H prompt render --unit <unit> --step <step> [--agent <agent>]
$K --home $H prompt diff <run-a> <run-b>
```

`render` prints the text, then `-- sha256:` and `-- sources:`. `diff` takes integer run ids, as
`task --json` shows them.

---

## The dossier

Each unit has a dossier, in SQLite and on disk. The run folder is:

```
<home>/state/runs/<unit>/<NN>-<step>/
  record.json     the structured record for this run (fields below)
  prompt.md       exactly what was sent, rendered
  output.json     the validated result (or the raw output and the validator error)
  session.log     the raw session stream
  out.md          the final answer text
  diff.patch      the change, for work and integrate runs
  mcp/            present in the code-review sim (contents not inspected)
  children/       one folder per subagent call, the same layout recursively (present on a fix run with a partner call)
  tmp/            the session's temp directory
```

DESIGN-ROLES section 7 also names an `evidence/` folder for `kads_evidence_attach`. The sims attach no
evidence, so it was not seen. The layout is `state/runs/`, not the `runs/` in that section.

`record.json` carries, among others: `unit`, `pipeline`, `step`, `role`, `agent`, `lane`, `attempt`,
`outcome`, `gate_results`, `account`, `model`, `tokens`, `cost_usd`, `quota_at_start`, `sandbox`, `prompt`
(with its sha256 and variant), `subagent_calls`, `decisions`, `artefacts`, `parent_run`, `children`,
`config_snapshot` and `version`.

**Commands:**

```sh
$K --home $H task <unit>            # timeline, human-readable
$K --home $H task <unit> --md       # pasteable task card
$K --home $H task <unit> --json     # unit, runs, children, decisions, events
$K --home $H tasks --step review2 --outcome accept --since 2d
$K --home $H export --since 2d      # JSON lines: units, runs, decisions
$K --home $H log --unit <unit>      # the event trail
```

`tasks` takes `--step`, `--state`, `--outcome`, `--role`, `--since` and `--json`. `export` panics with a
broken-pipe message when piped into `head` (see "Gaps"). Write it to a file instead.

---

## Analytics

`kads stats --by role|agent|variant|lane [--since 7d] [--json]` reports, per group: runs, attempts, outcomes,
review acceptance with n, rounds to accept by tier, cost per accepted unit, prompt-variant acceptance, decision
accuracy by tier and `tiers.toml` suggestions. The suggestions are printed and never written. The tables are
read from the runs, decisions and units of any pipeline. `kads bench` is the older model benchmark over the
classic fix attempts.

---

## Reliability

These are the supervisor's safety nets. They are described in D-45 and D-46. They ran in tests. They were not
exercised here, because nothing was started.

- **Stall detection (D-45).** Ready work (a unit waiting at a step an enabled lane serves), a free lane, and no
  session start for `[reliability].stall_after` (default `20m`) record a `stall` event with every free lane's
  blocking reason, and send one notice per distinct reason set. A `recovered` event and notice follow when it
  clears. Read them with `kads log --kind stall`, which printed nothing on the scratch homes (no stall).
- **Heartbeats.** `kads status` and the view model show tick, session, accept, train and quota ages. `kads
  doctor` flags a stale tick when a supervisor pid file exists. Heartbeat means output silence here: a session
  that writes nothing for its provider's `quiet_s` is restarted (see "Gaps").
- **Self-recovery (D-46).** Each cycle, expired blocks, rests and holds are removed with an event each.
  Identity blocks are re-verified every 15 minutes. A session whose owner process is gone is finished `lost`,
  and its unit returns to its waiting step. A lost session is not an attempt. A second loss of one unit within
  6 h holds it, with a notice. `[reliability].session_lost_after` (default `30m`) is the timeout for rows with
  no pid.
- **Supervise roles (D-47).** A `supervise` role restarts its session on `continue`, on compaction
  (`max_session_tokens`, default 254000) or on a missed heartbeat, within daily caps (`max_restarts_per_day`,
  `cost_ceiling_usd_per_day`; `max_restarts_per_day = 0` = no restart cap). The next one past a cap holds the
  unit and sends one `ceiling` notice. The 3rd restart in a row within one step run whose session made no
  successful train action holds it too (D-179).
- **Notifier targets.** `[notify].command` takes every category when no targets are set. `[[notify.targets]]`
  route each category (`stall`, `recovered`, `human`, `train`, `ceiling`, `pipeline`) to its own command, with
  a `min_severity`. `kads notify --check "text"` sends one test line through the command.
- **Quiet hours.** `[quiet_hours]` in `schedule.toml` (`from`, `to`, `tz`) queues non-urgent notices per target
  and sends them together when the window ends. `urgent` defaults to `["stall"]`. A `to` at or before `from`
  crosses midnight. The window itself has no test.

The supervisor is `kads run` (`--once` for one cycle), with `kads stop` (`--queue` to queue a stop) and
`kads reload`. None of them were run for this document.

---

## Commands

The subcommands that edit or read roles, the pipeline and runs, with the state of each check in this
document:

| Command | Does | Checked here |
| --- | --- | --- |
| `kads init --template minimal\|code-review\|classic` | Writes an instance and validates it. | yes (minimal, code-review) |
| `kads config check [--explain-legacy]` | Validates every file; `--explain-legacy` prints the lane-to-role translation. | yes |
| `kads config schema [--file NAME] [--out DIR]` | JSON Schema per config file, for editors. | yes |
| `kads role list\|show\|add\|clone\|rm\|set` | Roles. `add` takes `--kind --agent --prompt --output`. | yes (not `clone`, `rm`) |
| `kads agent list\|show\|add\|clone\|rm\|set` | Agents. `show` prints the expanded form. | yes (not `clone`, `rm`) |
| `kads step list\|add\|rm\|move\|set` | Steps. `add` takes `--role --after --next --from`. | yes (not `rm`, `move`) |
| `kads pipeline show [--graph\|--mermaid]`, `pipeline set` | The flow. | yes (not `set`) |
| `kads lane list\|show\|set\|enable\|disable` | Lanes. `set` takes `roles=[...]`. | yes |
| `kads sim <DIR> --scenario FILE [--keep] [--json]` | Runs a scenario on the fake adapter. | yes (minimal, review2, code-review happy path and limits) |
| `kads task <id> [--md\|--json]` | The dossier. | yes |
| `kads tasks [--step --state --outcome --role --since]` | Units with their latest run. | yes |
| `kads why [LANE] [--unit ID] [--train]` | Explains the gates. | yes |
| `kads decisions [--unit --role --since --report]` | Decision rows. | yes |
| `kads stats [--by ...] [--since]` | Analytics. | yes |
| `kads prompt render\|diff` | Rendered prompts and their diff. | yes |
| `kads export --since 2d` | JSON lines. | yes (see "Gaps") |
| `kads sandbox list\|show\|test` | Profiles and their self-check. | yes (`test` with caveat) |
| `kads mcp --stdio\|--socket PATH`, `kads mcp tools` | The MCP server. | `tools` yes; serving not run |
| `kads submit <kind> <target>` | Creates a unit for the pipeline's manual trigger. | yes, on a scratch home |
| `kads unit move <id> <step> [--state] --reason` | Moves a pipeline unit without gates. Operator action. | yes |
| `kads resolve --list` / `kads resolve <unit> <outcome>` | Lists and releases units awaiting a person. | `--list` yes; the release path not reached (see "Human steps") |
| `kads run [--once]`, `kads stop`, `kads reload` | The supervisor. | **not run** |
| `kads doctor`, `kads status`, `kads log` | Health and events. | doctor, status, log yes |

`kads --help` and `kads <command> --help` list every flag.

---

## Limits and known gaps

These are the places where the design and the code are not yet the same, or where something is not proven.
Each is recorded in the decision or progress log.

**Unverified against real tools**

- **D-33.** The MCP config formats for Claude Code, OpenCode and Codex, and the MCP protocol version, are written
  from memory. No real CLI has been run against the server. Tests use an in-process client. REAL-TRIAL.md
  section 3 lists the checks to run first.
- **The wrappers** `haiku-exec`, `luna-exec` and `clef-run` are not on PATH on this box. Their behaviour is
  unverified (REAL-TRIAL.md section 8).

**Not built yet**

- **Landlock** is deferred (D-35, D-41). A session under it is held.
- **Inline decide gates** (`when = "decide:..."`) are deferred (D-35). Route by outcome.
- **`parallel` subagent mode** is one call, not a fan-out (PROGRESS R4).
- **Subagent sessions get no MCP token.** `subagent.rs` issues none, and a child run has no `KADS_SESSION`
  (PROGRESS R4, "Deferred"). A subagent cannot call KADS tools.
- **Subagent prompts are not templated.** They are joined raw, then the task and inputs as JSON.
- **`worktree.from` is not read.** Every mode starts from the fix base (D-41).

**Behaviour to know**

- **Heartbeat is output silence.** The supervise heartbeat is the adapter watchdog's quiet window on the
  session's output. A session that calls `kads_progress` and writes nothing is still restarted (PROGRESS R7).
- **Outcomes shown by `role show` and `role list`** are the ones validation enforces: the role's own
  `outcomes`, else the `outcome` enum of its output schema, else the kind's defaults. `declared_outcomes`
  in the `show` JSON carries that resolved list.
- **Piping into `head`** (`kads export | head`, `kads log | head`) ends the process quietly by SIGPIPE, as
  a Unix filter does. It no longer panics.
- **`code-review` config check** prints `config ok` with no warnings, on 2026-11-16 after the example's files
  were last edited. The example's README says "Warnings are expected" for the `ollama` provider's `clef-run`
  wrapper, which is unverified. The check does not warn about it, so the README's expectation does not match the
  current output.
- **`[[agent.subagent]].when`.** CONFIG.md says it is "Stored; not evaluated yet". `subagent.rs:92` evaluates
  it. The code is right; CONFIG.md is stale.
- **`kads resolve`** only releases units that a `human` step parked. The park path is supervisor-driven and was
  not run here.
- **Store path.** Runs live under `state/runs/`, not `runs/` (DESIGN-ROLES section 7).

**Open design questions**

- **D-30 and D-38.** The fan-out and bulk-decision mechanics are the builder's reading; the design text leaves
  them open.
- **Verifier subagent.** The code-review example's verifier is never offered until something sets
  `unit.files_changed`. Nothing in the pipeline does.
