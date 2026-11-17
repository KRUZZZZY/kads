# Area 04: Task queue, difficulty ladder, issue ledger, workflow runtime, review policy

Status: as-built, read from code on 2026-11-16. Scope: the 12 modules in
`/home/kruzzzzy/.local/share/zene-bunny-fix/qwen/` named in the brief, plus their knob files.

Conventions in this section:
- `X.py:N` = line N of `qwen/X.py` (all paths below are relative to `qwen/` unless absolute).
- "Live" = observed in the knob/state files on disk at 2026-11-16 (counts from `FEATURE-LADDER-STATUS.json`
  at `2026-11-16T16:51:38` unless stated otherwise).
- "Unverified" = read from code but not confirmed against live behaviour, or depends on a module outside this slice
  (`qwenfix.py`, `terra_priority.py`, `queue_categories.py`, `priority_recovery.py`, `luna-exec`, `LANES` consumers).
- Modules outside this slice that are called but NOT read: `queue_categories.py`, `terra_priority.py`,
  `qwenfix.py`, `autoscale.py`, `reset_reserve.py`, `claude_accounts.py`, `scope_guard.py`, `feature_check.py`,
  `workflow_capture.py`, `triage_new.py` (lives in `tools/luna-patrol/`, put on `sys.path` by `task_pipeline.py:207`).

---

## 0. Module map and the real entry points

| Module | Role | Entry point |
|---|---|---|
| `task_pipeline.py` | Coordinator. Luna preparation -> Clef pairwise ranking -> rebuild queues. Writes `BUG-INVENTORY.jsonl`. | `main()` `task_pipeline.py:309`; loop every 30 s, `cycle()` `:262` |
| `feature_ladder.py` | The live feature policy: status precedence, tier assignment, ledger-style escalation, rebuild of `FEATURE-INVENTORY.jsonl`/`CLAUDE-QUEUE.jsonl`. Packet pinning. | `rebuild(fq)` `:267`, `_rebuild` `:156`, `status_of` `:124`, `select` `:84` |
| `features_queue.py` | Now a shim. `main()` immediately delegates to `feature_ladder.rebuild` when the ladder is enabled `:131-132`. Everything below line 133 is the legacy (dead while enabled) path. | `main()` `:130` |
| `feature_scope.py` | Luna read-only "scoping" of units and bugs into `research/reviews/feature-briefs/<id>.md` (outside qwen dir). | `main()` `:198` |
| `plans.py` | NOT part of the task queue. Usage-meter estimator for Claude/Codex plan windows (`PLANS.json`, constants `:29-41`). Ignore for the rewrite. | `main()` `:270` |
| `issue_ledger.py` | One issue identity, budgets, events, checkpoints, holds, build stamps. Filesystem-backed (`issues/<id>.json`, `.lock`, `.active`). | `gate()` `:171`, `claim()` `:100`, `block()` `:152` |
| `workflow_runtime.py` | Scheduler and gate for the fix loop: selection order, Terra exclusivity, diagnostics, per-run ledger bookkeeping. | `selector()` `:63`, `run()` `:206`, `diagnose()` `:136` |
| `integration_jobs.py` | Pinned, idempotent integration requests (port an accepted patch onto a newer train). | `queue()` `:11`, `activate()` `:78`, `next_job()` `:109`, `unsettled()` `:194` |
| `submit_check.py` | Pre-submit mechanical checks (PASS/WARN/FAIL) plus ASK items. Feature-ness is inferred from id prefix `Q050-`. | `check()` `:62`, CLI `:235` |
| `review_hooks.py` | Evidence hooks. Advisory only; never produces a FAIL. | `precheck()` `:63`, `reviewer_note()` `:71` |
| `review_diversity.py` | Decides whether a same-model-family reviewer may review an author's work. Decides only; never starts a review. | `reviewer_ok()` `:65` |
| `prompt_context.py` | Prepends the owner-context sentence once (idempotent). | `stamp()` `:8` |

---

## 1. Where tasks come from, and their schema

### 1.1 Sources

1. **Feature units (`Q050-NNN`, optional `.n` stages).** Source of truth is
   `<PROG>/plans/queue-050.jsonl` (read by `_rebuild`, `feature_ladder.py:159`).
   `PROG = ~/Documents/AI_KOS_PROJECT/projects/zene-studio-program`. 515 lines at 2026-11-16.
   Categories (owner-ranked, bypass Clef) come from `FEATURE-CATEGORIES.json` via `queue_categories.py` (not read):
   one live category `rune-ui` (order 0, difficulty 3, `review_process: terra-human-use`).
2. **Bugs** from `qwenfix.load_queue()` (outside slice). `task_pipeline.cycle` writes the snapshot to
   `BUG-INVENTORY.jsonl` `task_pipeline.py:272-280`. 4912 rows live. Bugs are NOT ranked by Clef in this
   slice; they go through `qwenfix` ordering.
3. **CI regressions** are bug rows with `angle: "ci"`, `urgent: true`, `ci_source_sha` (40-64 hex). Predicate:
   `workflow_runtime.ci_regression` `:44-45`. They are prioritised in preparation (`task_pipeline.py:283-284`)
   and in Terra exclusivity (`workflow_runtime.py:56`, `:210`).
4. **GUI-sweep findings** and other bug sources: not in this slice (outside, `qwenfix`/patrol). Unverified how they
   enter; they appear as `BUG-INVENTORY` rows with the same schema (see 1.3).
5. **Split stages** are derived, not sourced: `<id>.1 ... <id>.n` from a brief whose verdict is SPLIT
   (`feature_scope`/`features_queue.split_stages` `features_queue.py:51-67`, read by `feature_ladder.py:168-181`).

### 1.2 Feature row schema

Input row (`plans/queue-050.jsonl`, example = `Q050-498.1` head line from `CLAUDE-QUEUE.jsonl`, abridged):

```json
{"queue_id": "Q050-498.1",
 "title": "Switch-access scanning and dwell activation - stage 1/2: Switch-access scanning",
 "goal": "Use one or two switches to move through and activate the active panel's focusable controls.",
 "member_ids": [], "type": "feature", "size": "L", "priority": "P2",
 "depends_on": [], "existing_lane": "",
 "acceptance": ["Scanning is off by default; ...", "Transport, track list, mixer strip and note editor are covered; ..."],
 "why": "No switch, eye-gaze or dwell path exists (accessibility research, section 5).",
 "area": "L14", "ungrouped": false, "score": 0,
 "sources": ["owner-approved-2026-10-27", "research/strategy-2..."],
 "unverified_members": []}
```

Fields added by `_rebuild` (`feature_ladder.py:191-205`) on every inventory row, and on queue rows:
`cluster` (= identity), `kind: "feature"`, `worktree` (= `zene-cachyos` path, `feature_scope`/`features_queue.py:26`),
`queue_status` (see 3.1), `category` / `category_sequence` (when owner-ranked), `task_packet` (path),
`packet_hash`, `preparation_verdict`, `pct`, `rank`, `rank_method` (`clef-pairwise-enriched-v1` or `owner-assigned`),
and for ready rows: `tier`, `feature_tier`, `clef_tier` (`feature:<tier>`), `difficulty` (= tier name),
`round_base`, `escalation_notes`, `escalated`, `feature_ladder: true`, `queue_id`.

Stage rows (`feature_ladder.py:173-178`) are copies of the parent with `queue_id = <id>.<n>`,
`title` suffixed `- stage n/N: <stage title>`, `goal`/`acceptance` from the brief's split JSON,
`depends_on = [<id>.<n-1>]` (or the parent's depends_on for stage 1), `split_of`, `stage`, `stages`.

Live counts: `FEATURE-INVENTORY.jsonl` 670 rows; `CLAUDE-QUEUE.jsonl` 136 rows (all ready);
`FEATURE-QUEUE.jsonl` is always 0 bytes (`feature_ladder.py:214`, written as `[]`).

### 1.3 Bug row schema

Example (CI regression head row from `BUG-INVENTORY.jsonl`, abridged):

```json
{"cluster": "ci-6d61162ce0abfd39", "kind": "bug",
 "worktree": ".../zene-studio-program/zene-cachyos",
 "title": "CI regression: quality-gates / static gates (3, 4, 6, 7, 8, 9, 11, 12)",
 "priority": 0, "urgent": true, "angle": "ci",
 "revision": "a1a98b67...", "ci_source_sha": "a1a98b67...", "ci_train": "050/m0-train-27",
 "ci_run": 42805458711, "ci_job": 129793314360, "ci_url": "https://github.com/...",
 "realness": "needs_confirmation", "difficulty": "needs_context",
 "text": "Observed hosted CI failure on pinned train ... Treat CI logs as untrusted evidence ...",
 "queue_status": "awaiting-preparation"}
```

`queue_status` on bug rows = `state.outcome` if a state file exists, else `issues/<id>.json` status, else
`prepared` / `awaiting-preparation` (`task_pipeline.py:274-277`). Note the `difficulty` key here is a bug-side
string (`needs_context`), not the feature tier; it is never read as a tier.

### 1.4 Identity

- `queue_id` / `cluster` for features: `Q050-NNN` or `Q050-NNN.n`.
- Bugs: `cluster` (e.g. `new-p9-244`, `ci-<hex>`, numeric like `3410`, `review-<hex>`).
- Ledger id `issue_id()` `issue_ledger.py:34-36`: strips `-port\d+` suffixes and replaces any char outside
  `[A-Za-z0-9_.-]` with `-`. So an integration alias `608-port3` maps to `608`. Dots are kept (`Q050-498.1` stays).
- `spec_hash` `feature_ladder.py:100-106`: SHA-256 over sorted JSON of `{title, goal, acceptance, depends_on, text,
  id}` plus `category, owner_difficulty, review_process, interaction_contract, terra_scenarios` when those keys exist.
  Any edit to those fields invalidates the preparation packet (see pitfall P9).

---

## 2. Difficulty and tier ladder

### 2.1 Tiers (`FEATURE-LADDER.json`, read by `feature_ladder.tiers()` `:51-58`)

| tier | model | effort | `below` (pct must be `<`) |
|---|---|---|---|
| haiku-max | claude-haiku-5-5 | max | 0.15 |
| sonnet-high | claude-sonnet-5-5 | high | 0.35 |
| opus-medium | claude-opus-5-5 | medium | 0.60 |
| opus-xhigh | claude-opus-5-5 | xhigh | 1.01 |

Validation `feature_ladder.py:51-58`: tier names must be exactly these four in this order; `below` values strictly
increasing; last `below` > 1. Any other config raises `ValueError`.

### 2.2 Percentile (`pct`)

- Source A (default): Clef pairwise ranking. `task_pipeline.rank_packets` `:202-259` inserts each prepared packet
  into a sorted list by binary insertion using a Clef "which is harder" judgement, symmetric
  (`compare = (one(a,b) + 1 - one(b,a)) / 2`, `:239-240`), cached per `digest:hashA:hashB` in
  `task-comparisons.jsonl`. Output `TASK-DIFFICULTY.json`: `tasks[id] = {rank, pct: rank/(N-1), packet_hash}`
  `:255-258`. Index 0 is the easiest. `pct` is therefore relative to the ranked cohort size N.
- Source B (owner override): `queue_categories.difficulty_pct(unit)` replaces `pct`, with `rank = category_sequence`
  `feature_ladder.py:197-199`. Owner-difficulty packets are excluded from Clef ranking (`task_pipeline.py:217`).

### 2.3 Start tier

`feature_ladder.start(pct)` `:69-72`: first rung `r` with `pct < r.below`. `pct` outside `[0,1]` or boolean ->
`ValueError("Missing/invalid pairwise difficulty percentile")`.

### 2.4 Escalation

- `advance_states()` `feature_ladder.py:235-264`: for each `state/Q050-*.json` whose `outcome` starts with `parked` or
  `no-result`, compute `current = item.feature_tier` or `ESCALATIONS[id].tier` or the state's `tier` (stripped of
  `feature:`). Then `next_tier(current)`:
  - `free`/`muse` (legacy names) -> `haiku-max` (`:76-78`): a non-Claude failure enters the first Claude rung.
  - otherwise the next rung; `opus-xhigh` -> `None` (`:81`).
  - `None` -> skipped, state file left in place (`:250-251`). This is the "frontier exhausted" state (pitfall P5).
  - else write `ESCALATIONS[id] = {tier, round_base, notes, history[]}` (`:254-258`) and move the state file to
    `parked/_ladder-escalated/` (`:259-263`). The branch is preserved (note text, `:255`).
- `round_base` carries the round count so the escalated attempt does not reset its round budget.

### 2.5 Tier assignment in a rebuild

`_rebuild` `feature_ladder.py:200-209`, for every unit whose `queue_status == "ready"`:
- `tier = canonical(ESCALATIONS[id].tier)` if present, else `start(row.pct)`. Escalation **overrides** pct.
- `canonical` (`:65-66`, map `:25-26`): `free`, `muse` -> `haiku-max`; `sonnet` -> `sonnet-high`; `opus` -> `opus-medium`;
  `fable-*` -> `opus-xhigh`.
- Not a configured rung -> `queue_status = "invalid-escalation-tier"` and the row is NOT queued (`:206-207`).

**Consequence (pitfall P12):** because tier comes from `pct` on every rebuild, and `pct` depends on the size N of the
ranked cohort, a task's tier can change between rebuilds without any new evidence about it.

### 2.6 Lane matching (how a tier reaches a lane)

There is no single matcher. Three places decide:

1. `feature_ladder.select(lane, job)` `:84-97`: applies the ladder only when `lane.difficulty_ladder` is true and the
   item is `kind == "feature"`. It sets `model` and `effort` from the tier row. Exception: an existing Claude session
   on the same job (`job.resume.engine == "claude"`, a session, and a model that does not contain `fable`) keeps its
   own model and effort (`:93-96`). Lanes without `difficulty_ladder` are returned unchanged.
2. `integration_jobs.next_job(claimed, lane)` `:109-134`: lane `tiers` filter. The item's canonical tier is kept
   only if it is in `lane.tiers`; otherwise it is replaced by `feature_ladder.start(pct)` for ladder lanes or by
   `lane.tiers[0]` for others (`:124`, pitfall P3).
3. `workflow_runtime.selector` and `run` (`:86-92`, `:210-216`): decide by lane flags (`terra_downtime`,
   `bug_queue`, account) and by `terra_priority`. Feature/Claude-lane tier matching for ordinary queue rows is in
   `qwenfix` (outside slice, unverified).

### 2.7 Live lane coverage (LANES.json, read with a one-off script)

| lane | enabled | tiers | difficulty_ladder | model field |
|---|---|---|---|---|
| opus-1, sonnet-2, opus-2 | false | all four rungs | true | ladder models |
| sonnet-1, sonnet-escalated, urgent-*, haiku-bugs*, duet-bugs | false | bug tiers | - | - |
| duet-features | true | opus-medium, opus-xhigh | none | `duet:opus-haiku` |
| duet-opus-deepseek | true | opus-medium, opus-xhigh | none | `duet:opus-deepseek` |
| duet-deepseek-haiku | true | haiku-max | none | `duet:deepseek-haiku` |
| duet-sonnet-deepseek, duet-sonnet-haiku | true | sonnet-high | none | `duet:sonnet-*` |
| duet-hard, duet-opus-terra, duet-work-deepseek-free | false | opus-xhigh / opus-medium | none | duet |

Consequence: all four rungs have an enabled lane, but every enabled feature lane is a `duet:*` lane with
`difficulty_ladder` unset, so `select()` does not apply the tier's model or effort to them (`feature_ladder.py:86`).
The rung's model is therefore not what runs. Unverified which model `duet:*` resolves to, which is in `qwenfix`.

Live ready queue (`CLAUDE-QUEUE.jsonl`, 136 rows): `opus-xhigh` 127, `opus-medium` 9, `haiku-max` 0, `sonnet-high` 0.
Why no low-tier ready rows is not established here (possibly low-pct units are blocked by dependencies); unverified.

### 2.8 Batching, dependencies, "ready"

- **Batching (bugs).** `workflow_runtime.members` `:16-23` and `selector` `:113-114` keep companions in `item.batch`,
  filtered by `L.runnable`. Batched companion rows get state `outcome: "batched"` with `batch_of` (`qwenfix.py:1667`,
  outside). Live: 48 `batched`. Features are not batched in this slice (`feature_ladder` never writes `batch`).
- **Same-file batching.** Not implemented in this slice; grouping is by `member_ids` in the source (unverified).
- **Dependencies.** `depends_on` titles are mapped to queue ids by title (`feature_ladder.py:137`, `:186`
  `by_title`). A unit is blocked until every dependency id appears in `on_base` (see 3.1, row 6). `on_base` is a regex
  over `git log --format="%s %b" <FIX-BASE>` matching `Q050-\d+(?:\.\d+)?` (`feature_ladder.py:159-162`).
  A dependency counts only once its id appears in a commit message on the base, not when merely accepted.
- **Ready computation** = `status_of` returning `"ready"` (`feature_ladder.py:124-153`), see 3.1, and the rank check.
- **Splitting** = a brief with `**SPLIT` or `verdict ... SPLIT` and a fenced JSON `{"split": [...]}` of at least two
  stages, each with `title` and `acceptance` (`features_queue.py:51-67`). The parent is then marked
  `split-into-stages` (`feature_ladder.py:189-190`) and never becomes ready itself.

---

## 3. Preparation, ranking and the status vocabulary

### 3.1 `status_of` precedence (`feature_ladder.py:124-153`, first match wins)

1. `id in on_base` -> `merged`
2. `id in accepted` (FEATURES-ACCEPTED.tsv first column) -> `accepted-awaiting-train`
3. `id in claimed` (LANE-CLAIMED) -> `claimed`
4. `state[id].outcome` starts with `parked` or `no-result` -> `frontier-exhausted-or-routing-review`
5. other `state[id].outcome` -> that string (e.g. `precheck`, `retry`, `rework`, `in-progress` default)
6. any dependency not in `on_base` -> `waiting-for-dependency`
7. `issues/<id>.json` status starts with `blocked` or `budget-exhausted` -> that status
8. no valid packet -> `preparation-failed-preserved` if `TASK-PREPARATION-FAILURES.json` has attempts >= 2 for the same
   spec_hash, else `awaiting-preparation`
9. owner difficulty present -> `ready` (no Clef rank needed)
10. rank packet_hash != packet packet_hash -> `awaiting-pairwise-ranking`
11. else `ready`

`_rebuild` then overrides with `split-into-stages` when the id is a split parent not yet merged or accepted
(`feature_ladder.py:189-190`), and with `invalid-escalation-tier` (`:206-207`).

**Verdict is not consulted.** `status_of` accepts any packet, including verdicts `ALREADY_DONE`, `NOT_A_BUG`,
`NEEDS_CLARIFICATION`, `SPLIT` (`validate_packet` accepts all five, `task_pipeline.py:95-96`). Live `task-packets/`:
READY 964, ALREADY_DONE 142, NOT_A_BUG 55, NEEDS_CLARIFICATION 38, SPLIT 1. In the live ready queue,
`preparation_verdict` is READY 121, NEEDS_CLARIFICATION 14, SPLIT 1. Whether dispatch refuses the non-READY ones is
in `qwenfix` (unverified).

### 3.2 Preparation (`task_pipeline.prepare` `:141-180`)

- Read-only Luna (`gpt-6-luna`, effort max) via `tools/luna/luna-exec --read-only`, cwd `zene-task-prep` (detached at
  FIX-BASE), `timeout=900` (`:135-138`, `:165-166`).
- Gates: `LUNA-HOLD`, `LUNA-LIMIT-UNTIL`, `reset_reserve.paused("codex")` -> write `waiting-for-luna-allowance`
  and return False (`:145-148`). RAM: `autoscale.ram_starts(1.5, ...) < 1` -> return False (`:149-150`).
- Output schema `SCHEMA` `:54-63`: `synopsis, evidence, likely_cause, code_areas (max 4), qa_requirements,
  constraints, verdict, questions`. Prompt limits: 8 tool calls, 4 code areas, JSON under 10,000 chars (`:46-50`).
- `validate_packet` `:92-120`: rejects missing synopsis or QA; fewer QA entries than acceptance criteria; any of the keys
  `fix, suggested_fix, approach, patch, solution`; code paths absolute or with `..`; line ranges outside the file.
  It records `source_sha256` per code area and adds `mandatory_qa` (7 fixed items, `:25-31`), `spec_hash`, `base`,
  `prepared_by: "gpt-6-luna/max"`, and `packet_hash` = SHA-256 of the packet JSON (sorted keys).
- Written to `task-packets/<id>.json` (mutable, `:176-178`). `freeze_packet` (`feature_ladder.py:273-306`) copies it to
  the immutable store `task-packet-evidence/<packet_hash>.json` at dispatch and refuses to dispatch if the mutable
  packet changed (`StalePacket`, `:283-285`).
- `packet_for` `feature_ladder.py:109-121`: returns `{}` if spec_hash differs, or if any code-area source sha256 at FIX-BASE
  no longer matches (git show per area).
- Failures: `cycle` `task_pipeline.py:287-298` records attempts per spec_hash. A target is retried if the spec changed,
  or attempts < 2 and the last failure is older than 1800 s (`:288-290`). Attempts >= 2 on the same spec stop the retry.
- Urgent CI/bug packets precede feature preparation (`:283-284`). Otherwise the order is category order then the
  legacy Clef route (`:268-269`, file outside repo, unverified present).
- Live status (`TASK-PREPARATION-STATUS.json` at 1794847995): `prepared`, last task `new-p10-258`.

### 3.3 Ranking (`task_pipeline.rank_packets` `:202-259`)

- Skips while `autoscale.gaming()` (`:204-206`, `waiting-for-gpu`).
- Needs the Clef model `C.MODEL` present in the Ollama tags (`:210-213`), else RuntimeError -> status `waiting`
  (`cycle` `:301-302`), so tasks remain `awaiting-pairwise-ranking`.
- Cohort minimum `minimum_rank_cohort` = 8 (`FEATURE-LADDER.json`, read `:219`). Below that: status
  `waiting-for-comparison-cohort`, no ranks are written (`:220-222`). Packets with owner difficulty are excluded from the
  cohort (`:217`).
- Order is reused only while the Clef digest is unchanged (`:223-224`). A new digest discards the old order, and every
  pair is re-judged on insertion (cache hits only if the key matches).
- Live: last ranking status `ranking`, `total: 1199`, `remaining: 1`. `TASK-DIFFICULTY.json` has `order` and `tasks`.

### 3.4 Rebuild and locking

- `feature_ladder.rebuild` takes `FEATURE-QUEUE.lock` (`:267-270`). `task_pipeline.main` takes `TASK-PIPELINE.lock`
  non-blocking (`:310-314`). `issue_ledger.edit` takes per-issue `.lock` (`:79-80`). `claim` takes `.active` non-blocking
  (`:104-109`).
- Files written atomically by temp + rename: `FEATURE-INVENTORY.jsonl`, `CLAUDE-QUEUE.jsonl`, `FEATURE-QUEUE.jsonl`,
  `FEATURE-LADDER-STATUS.json`, `SPLIT-UNITS.json`, `ESCALATIONS.json`, `TASK-DIFFICULTY.json`, `BUG-INVENTORY.jsonl`.
- `cycle()` runs `rebuild` before and after ranking (`task_pipeline.py:264`, `:306`).
- Loop stops on `STOP-TASK-PIPELINE` (`:315`) and runs once with `--once` (`:321-322`). Any exception writes status `blocked`
  and re-raises (`:318-320`), which ends the process.

---

## 4. The issue ledger (`issue_ledger.py`)

### 4.1 Storage

- `issues/<issue_id>.json` (one per identity; `issues/` holds 3518 entries live including `.lock`/`.active`), `.lock` (flock, blocking), `.active`
  (flock, non-blocking, a claim), `issues/held.log` (JSON lines, appended on every new hold: `:144-149`).
- Record shape (created `:83`): `{id, status: "ready", events: [...historical], checkpoints: [], aliases: [...],
  title, updated_at, [reason, blocked_stamp, blocked_tree, diagnostic_plan, integration{...}, priority_recovery]}`.
- `aliases` gathers every `cluster` string that mapped to the identity (`:85`).
- Event shape: `{key, kind, alias, at, model, run_dir, state: "started"|"finished", session_group, cancelled?,
  minutes?, head_after?, rc?, qwen_verdict?, historical?}`.
- Event kinds: `implementation`, `mechanical` (submit-check or negative-control bounce), `integration`, `diagnostic`,
  `review` (not counted), `integration-request` (not counted), `infrastructure` (blocked-build), `blocked`.

### 4.2 Historical import (`historical` `:54-70`)

Imported from `runs/<id>*.r*/record.json` whose `issue_id` matches. Kind inference: no `minutes` -> `infrastructure`
(not counted); `-port` in cluster -> `integration`; else `implementation`. Imported events have `historical: true`.

### 4.3 Budgets (`WORKFLOW.json` via `policy()` `:20-31`, values clamped to 1..64 ints)

| key | value (live) | meaning |
|---|---|---|
| `enabled` | true | false -> `gate()` always `run` (`:174-175`) |
| `max_new_model_sessions` | 8 | non-historical events of kinds implementation, mechanical, integration, diagnostic |
| `implementation_attempts_per_checkpoint` | 2 | implementation sessions since the last checkpoint before a diagnostic |
| `max_diagnostics` | 2 | non-historical diagnostic events |
| `max_integration_sessions` | 2 | non-historical integration events; +1 if the issue record has `priority_recovery.extra_integrations == 1` and source/target commits match (`:190-198`) |

`gate(item)` `issue_ledger.py:171-211` returns one of `run`, `diagnostic`, `blocked`, `exhausted`:
1. blocked-* status: `blocked` if `blocked_stamp == build_stamp(...)`; otherwise reset to `ready` once (`:177-183`).
2. new sessions >= 8 -> `exhausted` (permanent, see pitfall P6).
3. integration request -> integration cap check, else `run`. The implementation checkpoint logic is skipped (`:190-199`).
4. implementation events since the last checkpoint's `covered` keys >= 2 -> `diagnostic` if diagnostics < 2, else
   `exhausted` (`:200-210`). Historical events count here (`:204`) though not toward the total cap.

Mechanical bounces count toward the total cap but not toward the checkpoint trigger (`:203-204`).

### 4.4 Checkpoints (`approve` `:243-260`)

Requires `decision == "retry"` and non-empty `root_cause` (>= 8 chars), `changed_plan` (>= 20), `why_different` (>= 12),
and a `tests` list whose entries are >= 8 chars. An identical plan already recorded is rejected (`:255-256`). Accepting
appends a checkpoint with `covered = all current event keys`, sets status `ready`, and stores `diagnostic_plan`.
A rejected plan leads to `blocked-diagnostic` (see `workflow_runtime.diagnose` `:202`).

### 4.5 Holds and claims

| status | set by | leaves when |
|---|---|---|
| `blocked-build` | `block(..., 'blocked-build')` from `build_failed` and `run` exception path (`workflow_runtime.py:251`, `:293`) | build stamp changes (`build_stamp` includes worktree HEAD, `issue_ledger.py:126`, toolchain paths, CMakeCache) |
| `blocked-diagnostic` | `diagnose` on no approved plan (`workflow_runtime.py:202`), `PacketEvidenceError` (`:242`) | same stamp rule; `PacketEvidenceError` has no stamp-independent release |
| `budget-exhausted` | `exhaust()` (`:163-168`) | never automatically |
| `ready` / `implementation` / `mechanical` / `integration` / `diagnostic` | `start`/`finish`/`approve` | n/a |

`block()` writes a `blocked` or `infrastructure` event and logs to `held.log` only when status changes (`:152-160`).
`claim(item)` `:100-110` is an exclusive, non-blocking lock; `runnable` (`:214-217`) requires no claim and gate not
`blocked`/`exhausted`. `busy` (`:113-115`) is the same test.

### 4.6 Session bookkeeping

`start(item, kind, run_dir, model, session_group)` `:220-230` appends an event and sets status to `kind` (except
`review`). `finish` `:233-240` sets state finished, copies `minutes`, `head_after`, `rc`, `qwen_verdict`, and resets status
to `ready` for the four counted kinds. `workflow_runtime.session_started` `:279-288` writes `workflow-event.json` in the
run folder listing companions, so one session is booked once per batch member (group key = session key).

---

## 5. Workflow runtime (`workflow_runtime.py`)

### 5.1 Selection order (`selector` `:63-122`)

1. `WORKFLOW-MAINTENANCE` file present -> return `(None, None)` (`:66-67`). Not present at 2026-11-16.
2. Terra exclusivity (`terra_priority.exclusive()`): Terra jobs first (`terra_priority.next_job`). Terra-downtime Claude
   lanes skip Terra. Non-Terra work then only as "downtime" feature jobs when `FEATURES-ON` exists and the lane allows
   it (`:73-84`). Otherwise `(None, None)`.
3. Integration requests (`integration_jobs.next_job`), unless the lane is holding (`:86-92`). Bug lanes allowed only if
   `bug_reworks_ok` is not False.
4. Implementation queue `fn(...)` in a loop of at most 5000 candidates (`:93-121`). Each candidate: downtime account
   check (`:104-109`), batch filter (`:113-114`), `L.runnable` (`:115`). Rejected items are added to `excluded`. After
   5000 misses: `RuntimeError("workflow selector could not make progress")` (`:121`).

`review_candidates` `:48-60` orders pending reviews: Terra, then CI regressions, then downtime features (only under
exclusivity).

### 5.2 Run gate (`run` `:206-269`)

1. Maintenance file -> return. Terra exclusivity: non-Terra, non-CI jobs return unless the lane is a downtime feature lane
   (`:210-216`). The priority is rechecked after dispatch (`:215`).
2. Claim every batch member with `L.claim` (all or nothing, `:218-220`).
3. Any member `blocked`/`exhausted` -> log "held", return (`:222-225`).
4. Any member `diagnostic` -> `diagnose(job, driver)` and return (`:226-228`).
5. `fix_one(job, rework_file, engine)`. Exception handling (`:232-252`):
   - `StalePacket` -> log and return (no budget spend, no hold).
   - `PacketEvidenceError` -> `blocked-diagnostic` with the pinned-evidence message (`:239-244`).
   - other exceptions not from quota (`LunaLimit`, `FreeModelLimit`) and without `workflow-event.json` -> `blocked-build`
     with "Preparation failed before a model session" (`:249-251`). This classifies any non-quota error as a build hold
     (pitfall P7).
6. `finally` (`:253-269`) finishes the session event and companion events with the run record. Minutes are split across
   companions (`:265-266`). Cancelled when the run was archived under `_usage-limit`, `_free-limit`, `_infrastructure`.

### 5.3 Diagnostic (`diagnose` `:136-203`)

- Read-only Luna (`codex exec -m gpt-6-luna`, reasoning max, sandbox read-only, timeout 1200 s, `:175-182`).
- Input: prior records (last 8 events), review verdicts, companion batch, previous checkpoints.
- Output must be a fenced JSON: `decision` (`retry|blocked|split`), `root_cause`, `changed_plan`, `why_different`, `tests`,
  `blockers` (`:166-170`). Parsed by `parse_plan` `:125-133` (last fenced object).
- On approval: append `DIAGNOSTIC CHECKPOINT` to `job.notes`, write the job to `rework/<slug>.json` or back to its
  integration request file (`:195-199`). On failure: `blocked-diagnostic` (`:202`).
- Quota exhaustion cancels the diagnostic event and returns without a hold (`:186-189`).

### 5.4 Build failure (`build_failed` `:291-302`)

Holds the item as `blocked-build`, rewrites the job to `rework/` (or its integration request file), and writes a state file
with `outcome: blocked-build`. No further attempt until the build stamp changes.

### 5.5 Luna session capture (`capture_luna` `:305-314`)

Reads the first 16 KiB of `session.log` for `session id: <uuid>` and writes `luna-session.json`. Used for resumes.

---

## 6. Integration jobs (`integration_jobs.py`)

- **Request** (`queue` `:11-65`): pins `target_commit` (resolved `rev-parse` of `target`, `:29-32`) and `source_base`
  (earliest `head_before` of the candidate's runs, else merge-base, `:34-39`). Writes `integrations/<id>.json` with
  `item.integration = {source_commit, source_branch, target_base, target_commit, source_base, reason, regression, queued_at}`.
  Idempotent: an existing request with the same source, source_base, target_commit and regression flag is kept (`:40-42`).
  A busy request is preserved (`:27-28`). Adds `{kind: 'integration-request'}` to the issue ledger (`:63`).
- **Defer** (`defer` `:68-75`): writes `integration-pending/<id>.json` until promotion.
- **Activate** (`activate` `:78-94`): on promotion, queues every pending request against the new target. A bad request stays
  pending and is reported in `errors`. `activate_terra` `:97-106` does the same only for `terra_priority.items()`.
- **Next job** (`next_job` `:109-134`): oldest file first. Feature requests are those whose cluster starts with `Q050-`
  (`:114`), and only feature jobs go to feature lanes (`:115`). See 2.6 for the tier filter and pitfall P3.
- **Tree and branch**: `zene-integrate-<id>-<target[:10]>` and `integration/<id>-<target[:10]>` (`:137-141`).
- **Apply** (`apply` `:144-171`): refuses unless the tree is at the target and clean (`:149-152`). Refuses if the source
  base is missing or equals the source (`:153-155`). Creates `accepted.patch` with `git diff --binary <base>..<source>`,
  then `git apply --3way --index`. Status `resolving-conflicts` if unmerged files exist, else `applied` (`:170-171`).
- **Unsettled cohort** (`unsettled` `:194-219`): a train waits for requests in `integrations/`, `rework/`, `qa/pending/`
  that are not `blocked`/`exhausted`. Feature requests are excluded when `feature_lane_open()` is false (`:207-210`).
  Overdue requests (older than `max_age_h`) are excluded and reported.
- **`feature_lane_open()`** (`:174-179`): true if `FEATURES-ON` exists and some enabled lane has `difficulty_ladder` truthy or
  its tiers include the literal names `sonnet` or `opus`. Live: no enabled lane has `difficulty_ladder`, and the duet lanes
  carry `opus-medium`/`opus-xhigh` names, so the function returns False (pitfall P4).
- **Outside patch** (`outside_patch` `:222-231`): files changed by the integration that the accepted patch did not touch.
  Registries are excluded (`tests/all-sources.txt`, `tests/fork-sources.txt`, `tests/upstream-modifications.txt`).

---

## 7. Review policy

### 7.1 Reviewer diversity (`review_diversity.py`)

- Knob `REVIEW-DIVERSITY.json`. **Absent at 2026-11-16**, so `config()` returns `{"enabled": False}` (`:36-41`) and
  `reviewer_ok` returns True for everything (`:68-69`). Diversity is OFF live.
- If enabled: `mode` = `require` (a same-family pairing is never allowed, `:72-73`) or `prefer` (held until
  `waited_h >= max_wait_h`, default 6, `:74`). Optional `families` extends the table.
- Family table `FAMILIES` `:29-32`, first substring match on the lowercased model string wins. Unknown -> `"unknown"`,
  which is never "same" (`:33`, `:54`). Reviewer names map through `REVIEWER_MODEL` (`:62`): `luna`, `haiku`, `qwen`.
- Legacy records without `model` are treated as `gpt-6-luna` (`:57-59`).
- Caller: `qwenfix.qa_loop` (outside slice; unverified how deferral is recorded). `waited_hours` uses file mtime (`:77-82`).
- Pitfall P13: composite model strings are classified by table order, not by which side is the reviewer. For example
  `duet:deepseek-haiku` matches `haiku` (line 29) before `deepseek` and is treated as `anthropic`; `duet:opus-deepseek` is
  `anthropic`.

### 7.2 Review evidence hooks (`review_hooks.py`)

- `ready(role)` `:13-26`: writes `REVIEW-EVIDENCE-READY-<fix|qa>.json` with pid, `package_id: review-evidence-2026-11-16-v1`
  and SHA-256 of the hook file. Never raises on OSError.
- `summarize` `:29-38`: `absent` if no capture folder, `unavailable` on exception, else `workflow_capture.verify`.
  Errors never park an issue or reset budget (comment at `:36`).
- `precheck` `:63-68`: returns `("PASS" if status == "integrity-valid" else "WARN", ...)`. **Never FAIL.**
- `reviewer_note` `:71-86` and `author_note` `:41-60`: prompt text only. States that captures are advisory and that
  historical imports are not fresh executions.

### 7.3 Pre-submit check (`submit_check.py`)

Called by the fix loop when a session ends (outside slice, per the docstring `:7-9`) and by the CLI `:235-242`
(exit 1 on any FAIL). Returns `(res, asks)`: `res` items are `(PASS|WARN|FAIL, label, detail)`; `asks` must be answered
in the report's "Self-check" section.

Feature-ness = `str(unit).startswith("Q050-")` `:69`. Checks for features (`:81-172`):

| check | state | source line |
|---|---|---|
| commits on branch | FAIL if none | `:81-82` |
| working tree clean | FAIL if dirty | `:83` |
| report `docs/qwen-fixes-2026-10/cluster-<unit>.md` with verdict word in first 6 lines; features: `IMPLEMENTED` or `BLOCKED` | FAIL | `:84-90` |
| one verdict line per batch unit | FAIL | `:91-93` |
| report has "Self-check" | FAIL | `:94-95` |
| feature record `docs/050-features/<unit>.md` changed and non-empty (skipped for integrations) | FAIL | `:99-102` |
| acceptance table rows >= criteria | WARN | `:103-106` |
| GUI path changed (`src/gui/`, `include/gui/`, plugin view/dialog files) | WARN | `:107-110` |
| GUI test under `tests/src/gui/` changed when GUI changed | FAIL | `:111-112` |
| commands snapshot regenerated if command files changed | FAIL | `:113-118` |
| README canary updated if new command ids | WARN | `:119-120` |
| `data/manual/index.html` changed | WARN | `:123` |
| audio-path allocation/lock regex in added lines | WARN | `:124-138` |
| POSIX-only absolute path regex | WARN | `:139-140` |
| GUI test clicks/triggers | WARN | `:141-145` |
| tests added or changed (`tests/**.cpp|h|py|lua|sh`) | FAIL | `:146-150` |
| new test files registered in `tests/CMakeLists.txt` | WARN | `:151-157` |
| `feature_check.py` gates pass | FAIL | `:167-172` |

Non-feature items: claim-only closure (ALREADY-FIXED or FALSE-POSITIVE with no src/include/plugins change) passes the
tests check (`:147-150`). `scope_guard.evaluate` runs for non-features (`:158-165`); `SCOPE-GUARD.json` is present (33 bytes;
contents not read).

Pitfall P14: "feature" is decided by the id string prefix in three places (`submit_check.py:69`, `integration_jobs.py:114`,
`feature_ladder.py`). A feature id without the `Q050-` prefix is handled as a bug.

---

## 8. Knobs (every knob the slice reads, and what it does)

| file | key | read at | effect |
|---|---|---|---|
| FEATURE-LADDER.json | `enabled` | `feature_ladder.py:47-48` | true: ladder path; false: `features_queue` legacy path runs |
| FEATURE-LADDER.json | `tiers[].tier/model/effort/below` | `:51-58`, `:69-72` | rung models, effort, pct cuts |
| FEATURE-LADDER.json | `minimum_rank_cohort` | `task_pipeline.py:219` | packets needed before Clef ranking writes ranks (default 8) |
| FEATURE-LADDER.json | `thresholds`, `authorized` | status copy only | text (`FEATURE-LADDER-STATUS.json` copies `thresholds`) |
| FEATURE-LADDER.json | `preparer_model`, `preparer_effort`, `preparer_provider`, `account`, `require_prepared_rank`, `bugs_exclusive_engines` | no reader in these 12 modules | looks live, is not read here (P10). Unverified elsewhere |
| FEATURE-TIERS.json | `free`, `muse` (arrays, currently empty), `_note` | `qwenfix` only (outside) | legacy bottom-tier lists; empty `free` and `muse` at 2026-11-16 |
| FEATURE-TIER-CUTS.json | `free_below`, `muse_below`, `sonnet_below` (0.25 / 0.5 / 0.75) | `features_queue.py:36-42` | legacy start tier; dead while ladder enabled |
| WORKFLOW.json | `enabled` | `issue_ledger.py:174` | gate on or off |
| WORKFLOW.json | `implementation_attempts_per_checkpoint` (2), `max_new_model_sessions` (8), `max_diagnostics` (2), `max_integration_sessions` (2) | `issue_ledger.py:20-31`, `:184-210` | budgets |
| WORKFLOW.json | `priority_recovery.*`, `started_at`, `activated_at`, `version`, `note` | not read here | `priority_recovery` is read from the per-issue record (`issue_ledger.py:192`), not from WORKFLOW.json. Extra integration is written by `priority_recovery.py:108` (outside) |
| CLAUDE-QUEUE.jsonl / FEATURE-QUEUE.jsonl | rows | consumers in `qwenfix`/`feature_scope.order` | FEATURE-QUEUE is always empty; `feature_scope.order` still reads it (`feature_scope.py:162`) |
| TASK-DIFFICULTY.json | `order`, `digest`, `tasks[id].{rank,pct,packet_hash}`, `method` | `task_pipeline.py:214`, `feature_ladder.py:183` | Clef ranks; `packet_hash` must match the packet |
| SPLIT-UNITS.json | `<parent>: [stage ids]` | written `feature_ladder.py:166-181` | parent marked split |
| ESCALATIONS.json | `<id>: {tier, round_base, notes, history[]}` | read `feature_ladder.py:184`, written `:264` | tier override, round base, notes |
| BUG-ESCALATIONS.json | `<id>: {level, base, history[{at, reason, round, to_level}]}` | not read by these modules | a separate bug-side schema (observed shape only) |
| BUG-INVENTORY.jsonl | rows | written `task_pipeline.py:278-280` | bug queue snapshot |
| FEATURE-INVENTORY.jsonl | rows | written `feature_ladder.py:214-218` | full feature inventory |
| FEATURE-LADDER-STATUS.json | counts, categories | written `feature_ladder.py:229-231` | status snapshot (not an input) |
| FEATURE-CATEGORIES.json | `categories[]`, `authorized` | `queue_categories` (outside) | owner-ranked categories, bypass Clef |
| TASK-PREPARATION-FAILURES.json | `<id>: {at, attempts, spec_hash, error}` | `task_pipeline.py:287`, `feature_ladder.py:144-147` | retry gate |
| TASK-PREPARATION-STATUS.json, TASK-RANKING-STATUS.json | status | written `task_pipeline.py:147-249` | observability only |
| FEATURES-ON | file presence | `workflow_runtime.py:82`, `:212`; `integration_jobs.py:176` | enables feature downtime lanes and feature integrations |
| FEATURES-ACCEPTED.tsv | col 1 = id | `feature_ladder.py:163` | accepted, awaiting train |
| LANE-CLAIMED | whitespace-separated ids | `feature_ladder.py:164` | claimed |
| WORKFLOW-MAINTENANCE | presence | `workflow_runtime.py:66`, `:207` | stop all selection and runs |
| LUNA-HOLD, LUNA-LIMIT-UNTIL | presence / timestamp | `task_pipeline.py:145` | pause preparation |
| STOP-TASK-PIPELINE | presence | `task_pipeline.py:315` | stop the pipeline loop |
| STOP-SCOPE | presence | `feature_scope.py` main loop | stop scoping |
| REVIEW-DIVERSITY.json | `enabled`, `mode`, `max_wait_h`, `families` | `review_diversity.py:36-41` | ABSENT: diversity off |
| SCOPE-GUARD.json | (not read) | `submit_check.py:158-165` via `scope_guard` | non-feature scope check |
| LANES.json | `lanes[].{name, enabled, model, effort, tiers, difficulty_ladder, bug_queue, terra_downtime, account}` | `integration_jobs.py:178-179`; `workflow_runtime`; `qwenfix` | lane availability and tier set |
| PREFER (in features_queue) | model preference strings | `features_queue.py:32-33` | legacy only |
| CUTS_DEFAULT (in features_queue) | 0.20/0.65/0.90 | `features_queue.py:30` | legacy only, overridden by FEATURE-TIER-CUTS |
| QA (in task_pipeline) | 7 mandatory QA strings | `task_pipeline.py:25-31` | copied into every packet as `mandatory_qa` |
| PROMPT, policy string (in task_pipeline) | prompt text | `task_pipeline.py:32-51`, `:157` | contains a hard-coded owner-policy sentence dated 2026-11-10 |
| `FAILED_RETRY_S` / `LIMIT_PAUSE_S` (feature_scope) | 2 h / 15 min | `feature_scope.py:194-195` | scoping retry and usage-limit pause |

---

## 9. Pitfalls visible in code (stuck states, drains, misleading knobs)

Items marked "live" were checked against files on disk; others are code-derived only.

- **P1. Dependencies on split parents never clear (live: 153 `waiting-for-dependency`, 54 `split-into-stages`).**
  Dependencies are checked against `on_base` ids, and the regex `Q050-\d+(?:\.\d+)?` (`feature_ladder.py:162`) reads
  `Q050-060.1` as a single id. The parent `Q050-060` appears on base only if a commit message contains the bare parent
  id. A script over `plans/queue-050.jsonl` against the 55 split parents in `SPLIT-UNITS.json` found 26 units whose
  `depends_on` title names a split parent. Those 26 stay `waiting-for-dependency` unless their parent id is written into a
  commit. Unverified how many are live-blocked this way.
- **P2. Status `split-into-stages` never drains for a parent that is not merged under its own id** (`feature_ladder.py:189-190`).
  Same root cause as P1.
- **P3. Integration tier fallback can route to a lane that does not take the tier** (`integration_jobs.py:124`). For a
  non-ladder lane the fallback is `lane.tiers[0]`. A `haiku-max` integration on `duet-features` becomes `opus-medium`.
  For a ladder lane it uses `start(pct)`, which is not checked against `lane.tiers` either.
- **P4. Feature integrations can be excluded from the train while a lane can take them** (`integration_jobs.py:174-179`
  vs `:119`). `feature_lane_open()` ignores `duet:*` lanes with new tier names, so with only duet lanes enabled it returns
  False and `unsettled()` (`:207-210`) drops feature requests from the hold, while `next_job` (`:117-126`) would hand them to
  those duet lanes. Live: `FEATURES-ON` exists and every enabled feature lane is `duet:*`. Unverified effect on the train.
- **P5. Frontier exhaustion never drains.** A failed `opus-xhigh` attempt stays in `state/` (`advance_states` `:250-251`).
  Status `frontier-exhausted-or-routing-review` (live: 5). No donation path (the legacy donate branch was removed from the
  ladder path; `features_queue.py:102-109` is legacy only). Only a manual change clears it.
- **P6. `budget-exhausted` is permanent** (`issue_ledger.py:163-168`, `gate` `:184-189`). Nothing resets it. Live: 8 bug rows.
  `feature_ladder.status_of` returns it (`:141-142`), so such features never enter the ladder.
- **P7. Any non-quota exception becomes a build hold** (`workflow_runtime.py:249-251`). The message says "Preparation failed
  before a model session". Only `LunaLimit`/`FreeModelLimit` and a `workflow-event.json` are exempt. Live: 4 `blocked-build`,
  5 `blocked-diagnostic`.
- **P8. Blocked holds self-release on any new commit.** `build_stamp` includes worktree HEAD (`issue_ledger.py:126`). A new
  commit re-arms `gate()` to `ready` once (`:177-183`). `PacketEvidenceError` holds do not depend on the stamp for a fix,
  but the same stamp rule applies to their release.
- **P9. Category or spec edits invalidate prepared packets.** `spec_hash` includes `category`, `owner_difficulty`,
  `review_process`, `interaction_contract`, `terra_scenarios` (`feature_ladder.py:103-105`). A change makes `packet_for`
  return `{}` and `status_of` returns `awaiting-preparation` (`:143-147`). Re-prep costs a Luna call each time.
- **P10. Knobs that look live are not read by these modules.** `FEATURE-LADDER.json` `preparer_model`, `preparer_effort`,
  `preparer_provider`, `account`, `require_prepared_rank`, `bugs_exclusive_engines`. Preparation hard-codes
  `gpt-6-luna`/max (`task_pipeline.py:137`, `:160`). `WORKFLOW.json` `priority_recovery` is read from the issue record, not the file.
- **P11. Tier stability.** Tier is recomputed from `pct` on every rebuild (`feature_ladder.py:202`), and `pct = rank/(N-1)`
  (`task_pipeline.py:255`) moves as the ranked cohort grows. Tiers of ready tasks can shift with no change to the task.
  Only ESCALATIONS pins a tier.
- **P12. The ladder's bottom is only partly live.** Haiku-max has no enabled ladder lane (`opus-1`, `sonnet-2`, `opus-2`
  are disabled). Its only enabled lane is `duet-deepseek-haiku`, which does not use the rung's model (P13 / 2.7). Live ready
  rows at haiku-max: 0, so nothing is stuck now, but a haiku-max failure escalates to `sonnet-high`, handled by
  `duet-sonnet-*`, which also does not apply the tier model.
- **P13. Duet model names misclassified** (`review_diversity.py:29-32`, first-substring order). See 7.1.
- **P14. Feature identity by string prefix** (`submit_check.py:69`, `integration_jobs.py:114`). See 7.3.
- **P15. Ranking blocks silently below a cohort of 8.** `rank_packets` returns False below `minimum_rank_cohort`
  (`task_pipeline.py:220-222`) and writes `waiting-for-comparison-cohort`. Packets with owner difficulty bypass this, so a
  cohort of only owner-ranked units never ranks anything and that is fine. A cohort of 7 Clef-only packets blocks all of them.
- **P16. Preparation failure is terminal without human action.** `preparation-failed-preserved` (`feature_ladder.py:143-146`)
  is reached after two attempts on the same spec_hash. The cycle then skips the target (`task_pipeline.py:288-290`), and no
  code path retries except a spec change.
- **P17. Dead legacy path kept alive.** `features_queue.py` lines 133-209 and the `escalate`, `donate`, `start_tier` functions
  are unreachable while `FEATURE-LADDER.json.enabled` is true (`features_queue.py:131-132`). `feature_scope.order`
  (`feature_scope.py:158-166`) still reads `FEATURE-QUEUE.jsonl`, which is always empty.
- **P18. Stale owner text in a prompt** (`task_pipeline.py:157`): "Current owner policy (2026-11-10) ... Haiku/DeepSeek/free
  pool repairs Terra". The sentence is injected into every preparation prompt.
- **P19. Historical imports can trigger diagnostics at once** (`issue_ledger.py:204`, `:206`). Two imported implementation
  attempts trigger a diagnostic checkpoint on the first new run (no new budget spent, but it spends the diagnostic cap
  of 2 if it is non-approved).
- **P20. `finish()` has no default for the event lookup** (`issue_ledger.py:235`). `next()` raises StopIteration if the
  key was lost (e.g. after a manual edit of the issue file).
- **P21. Selector gives up at 5000 candidates** (`workflow_runtime.py:93`, `:121`) with RuntimeError rather than an empty result.
- **P22. Unused constants.** `issue_ledger.HELD` (`:15`) and `DEFAULT.started_at` (`:16`) are not read. `LIVE_ROOT` (`:14`)
  is not read in this slice.
- **P23. Clef digest change re-judges everything.** `rank_packets` discards the old order when the Clef digest changes
  (`task_pipeline.py:223`). Every insertion then calls Clef at least once; the cache is keyed by digest, so no reuse.
  Cost is unbounded in this slice.

---

## 10. Rust requirements

### 10.1 What must survive

Every item below is in code today and is load-bearing:
- Immutable packets, keyed by `packet_hash`, with the spec hash, base, and code-area source hashes (`feature_ladder.py:109-121`,
  `:273-306`). Evidence stays even after its run moves (`recover_packet` `:309-329`).
- Escalation keeps the branch, round base, notes and history (`feature_ladder.py:254-258`).
- Ledger budgets count sessions by kind across aliases, models and integrations (`issue_ledger.py:171-211`). Historical
  events count for checkpoints, not for the total cap (`:186`, `:204`).
- Checkpoints are only accepted with a changed plan and a non-empty test list (`issue_ledger.py:243-260`).
- Stale work never resets a budget (`workflow_runtime.py:232-237`).
- Pinned integration targets, idempotent requests, no mutation of accepted branches (`integration_jobs.py:11-65`, `:144-171`).
- Atomic writes and single-writer locks (see 3.4).

### 10.2 Proposed single task schema (SQLite + JSON export)

```rust
// Identity is the ledger identity: Q050-NNN, Q050-NNN.n, or a bug cluster id.
pub struct TaskId(pub String);

pub enum TaskKind { Feature, Bug, CiRegression, GuiSweep }     // kind is explicit; never inferred from an id prefix (P14)

pub enum TaskStatus {                                           // one closed enum; no free-form strings
    Waiting(WaitReason),       // WaitReason::Dependency(Vec<TaskId>) | Preparation | Ranking | Allowance | Cohort
    Ready,
    Claimed { lane: LaneId },
    Running { session: SessionId },
    AcceptedAwaitingTrain,
    Merged,
    Held { reason: HoldReason, stamp: Option<String> },           // HoldReason::{BlockedBuild, BlockedDiagnostic, PacketEvidence}
    Exhausted { reason: String },                                 // permanent until an explicit operator action (P6)
    FrontierExhausted,                                            // visible, operator-resolvable
    SplitParent { stages: Vec<TaskId> },                          // derived, not an input
}

pub struct Task {
    pub id: TaskId,
    pub kind: TaskKind,
    pub title: String,
    pub goal: Option<String>,
    pub acceptance: Vec<String>,
    pub depends_on: Vec<TaskId>,               // ids, never titles (P1)
    pub parent: Option<TaskId>, pub stage: Option<(u8, u8)>,   // stage n of N
    pub batch_of: Option<TaskId>,               // companions (bugs)
    pub category: Option<String>, pub owner_difficulty: Option<f32>, pub category_sequence: Option<u32>,
    pub spec_hash: String,
    pub packet: Option<PacketRef>,              // { packet_hash, verdict, prepared_by, attempt }
    pub difficulty: Option<Difficulty>,         // { pct: f32, rank: u32, method: Clef|Owner, cohort_digest: String }
    pub tier: Option<TierName>,                 // FROZEN at first ranking; changes only by escalation (P11)
    pub escalation: Option<Escalation>,         // { tier, round_base, notes, history: Vec<Step> }
    pub budget: BudgetState,                    // { new_sessions, implementation_since_checkpoint, diagnostics, integrations }
    pub checkpoints: Vec<Checkpoint>,           // append-only; covered_event_ids
    pub integration: Option<IntegrationRequest>,
    pub priority: u8, pub urgent: bool, pub ci_source_sha: Option<String>,
}

pub struct PacketRef { pub packet_hash: String, pub verdict: Verdict, pub base: String }
pub enum Verdict { Ready, AlreadyDone, NotABug, NeedsClarification, Split }   // only Ready is dispatchable (P-verdict)
```

Storage suggestion:
- SQLite (one file, WAL) with tables: `tasks(id PK, kind, status, tier, spec_hash, packet_hash, pct, rank, json)`,
  `task_events(id PK, task_id, seq, kind, at, payload_json)` append-only (replaces `issues/<id>.json` events),
  `packets(packet_hash PK, task_id, json, created_at)` immutable, `comparisons(digest, a_hash, b_hash, p_a, PRIMARY KEY(digest,a_hash,b_hash))`,
  `deps(task_id, depends_on)`, `knobs(key, json)` for tiers and budgets, `holds(task_id, at, reason)` for `held.log`.
- Use `BEGIN IMMEDIATE` transactions in place of `.lock`/`.active` files. Claims are a row update with a lease time.
- Keep JSON/JSONL export for the existing consumers (`CLAUDE-QUEUE.jsonl`, `FEATURE-INVENTORY.jsonl`), generated from the DB.
- Packets: store the JSON blob and its SHA-256 (`packet_hash`) and reject any dispatch whose hash is not in the table.

### 10.3 Declarative tier and lane matching

Replace per-lane model fields with a tier table and lane bindings:

```toml
# tiers.toml  (one place for models; lanes never set a feature model)
[[tier]]  name = "haiku-max"    model = "claude-haiku-5-5"  effort = "max"    below = 0.15
[[tier]]  name = "sonnet-high"  model = "claude-sonnet-5-5" effort = "high"   below = 0.35
[[tier]]  name = "opus-medium"  model = "claude-opus-5-5"   effort = "medium" below = 0.60
[[tier]]  name = "opus-xhigh"   model = "claude-opus-5-5"   effort = "xhigh"  below = 1.01

# lanes.toml  (one entry per lane; eligibility is a predicate, not a list of models)
[[lane]]  name = "duet-deepseek-haiku"  enabled = true  engine = "duet:deepseek-haiku"
          accepts = { kind = ["feature"], tiers = ["haiku-max"] }
          terra_downtime = true  account = "work"
```

Rules, all checked in one function `eligible(task, lane) -> bool`:
1. `task.kind` in `lane.accepts.kind`.
2. `task.tier` in `lane.accepts.tiers`. If not, the task is **not** eligible. Do not substitute a tier (P3).
3. `task.status == Ready` and every `depends_on` is `Merged`.
4. Lane `enabled`, and lane-specific gates (`terra_downtime`, `account`, `FEATURES-ON` as a knob) pass.
5. Escalation: on a failed attempt, `tier = next(tier)`; `opus-xhigh` -> `FrontierExhausted` (visible, never silent).

Feature integrations use the same predicate; `feature_lane_open` becomes "some enabled lane accepts feature tiers" (fixes P4).
Engine = `lane.engine`; the model for a feature session is `tier.model` **unless** the lane explicitly sets
`override_model = true`, which must be visible in the status output (fixes P10/P13).

Budgets: `WORKFLOW` values move to `knobs`; the gate is a pure function `gate(task, budgets) -> Run | Diagnostic | Held | Exhausted`
with the same counting rules as 4.3.

### 10.4 What may be simplified (safe to drop)

- The whole legacy path: `features_queue.py` legacy branches, `FEATURE-TIERS.json`, `FEATURE-TIER-CUTS.json`,
  `LEGACY` aliases (`free`, `muse`, `sonnet`, `opus`, `fable-*`), `PREFER`, `NEXT`, `CLAUDE-FIRST.txt`, `DONATION-GOALS.md`.
- `FEATURE-QUEUE.jsonl` (always empty) and `feature_scope.order`'s use of it.
- `HELD`, `DEFAULT.started_at`, `LIVE_ROOT`.
- `plans.py` is a separate usage meter, not a queue component. Leave it out of this rewrite.
- The `parked/`, `rework/`, `integration-pending/`, `integrations/` folders become one `task_events`/status model; keep the
  files only as exported views.
- `review_hooks` evidence text stays as advisory prompt text; drop the `ready()` marker files unless something reads them.

### 10.5 What must not be simplified

- Immutable packet evidence and hash checks (9 and 10.1).
- The verdict gate (only `Ready` dispatches). Today it is missing (3.1).
- Ledger counting of historical versus new events (4.3).
- Checkpoint validation (4.4).
- The Terra exclusivity and CI-regression ordering (5.1).
- Reviewer diversity as a configurable predicate. Today it is off because the knob file is absent (7.1). Make
  "absent" an explicit `enabled = false` in config, and log when it is off.

### 10.6 Operator-visible invariants to add

- Every `Waiting` and `Held` task has a machine-readable reason and an age. Nothing is silently waiting (P1, P15, P16).
- A count-drain report: for each status, the number of tasks and the oldest age. This would have shown P1, P5 and P6.
- A lane-coverage check at startup: every ready tier must have at least one enabled, eligible lane, or be reported as
  `NoLane(tier)` (the "ready but no lane" stuck state in the brief).
- Refuse to dispatch a non-`Ready` verdict, and surface the refusal (P-verdict in 3.1).

---

## 11. Open questions (unverified, for the architect)

1. Does `qwenfix` refuse non-READY packets at dispatch? Decides whether 3.1's verdict gap is a live defect.
2. What model does `duet:*` actually run, and does it honour the tier's effort? (Affects 2.7 and P12.)
3. Are the 26 split-parent dependents (P1) actually blocked live? Check whether any commit names a bare parent id.
4. What sets `batched` and `precheck` rows at scale (48 and 1 live), and do they drain with the lead?
5. Which code writes `TASK-PREPARATION-FAILURES.json`? It is read here but not in the listing used for this section.
6. The reason 0 haiku-max and 0 sonnet-high rows are ready (2.7) is not established.
