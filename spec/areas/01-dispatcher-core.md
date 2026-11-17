# Area 01: Dispatcher core (as-built)

Scope: `qwen/qwenfix.py` lines 1-1650, `qwen/lane_groups.py` (all 51 lines), `qwen/lanes.py` (all 86 lines).
Base dir: `~/.local/share/zene-bunny-fix/qwen/` (abbreviated `Q/` below). Read-only pass; nothing was modified.

**Coverage caveat.** `qwenfix.py` 1650+ (the `fix`/`qa` main loops, the dispatch call sites, and the
`run_session` tail) is outside this slice. Where a gate's consumer sits outside the slice, that is stated as
"consumer outside slice". Grep hits outside the slice are given as pointers only and are marked **unverified**.

---

## 1. Purpose and main loop

`qwenfix.py` is one Python process per loop, started as `qwenfix.py fix` or `qwenfix.py qa` (docstring, `qwenfix.py:7-11`).
The header says `fix` takes the next bug, builds a worktree, and runs one session; `qa` runs one review per queued
result; `status` prints counts (`qwenfix.py:7-11`). The fix loop is the only dispatcher in the slice. Its main
loop body is outside the slice.

Import-time side effects (`qwenfix.py:28-49, 97-99, 738`):
1. Imports sibling modules (`adaptive`, `opencode_free`, `autoscale`, `terra_priority`, `feature_ladder`,
   `reset_reserve`, `claude_accounts`, `lane_groups`, `prompt_context`, ...). Hard dependency.
2. `sys.path.insert` of `~/Documents/AI_KOS_PROJECT/projects/zene-studio-program/tooling/agent-integrations`
   and `import control_feedback` (`qwenfix.py:48-49`). The dispatcher depends on a file inside the product repo.
3. Creates directories `state`, `qa/pending`, `qa/done`, `qa/reviews`, `rework`, `parked`, `logs`, `runs` (`qwenfix.py:97-99`).
4. `CLAUDE_TIERS` is computed once at import: `("sonnet","opus") + feature_ladder.names()` if the ladder is enabled
   (`qwenfix.py:738`). Changing the ladder requires a process restart.

Per-tick order inside the slice's helpers (the call order is a main-loop property and is outside the slice):
- Engine choice: `engine_now()` (`qwenfix.py:216-226`).
- Work selection, in one of two families:
  - Claude lanes: `claude_lanes()` (`:849`) then `next_claude_item(lane, claimed)` per lane (`:916`).
  - OpenCode / Qwen / Luna: `next_item(...)` (`:997`), or `next_urgent_item()` (`:769`).
- Worktree and build: `prepare_tree` (`:1119`) → `freshen` (`:1162`) → configure (`configure_args`, `:1090`) → `slot_build` (`:1112`).
- Prompt: `fix_brief` (`:1377`) or `feature_brief` (`:1315`) → `session_command` (`:1568`) → `run_session` (`:1605`).
- Post-session outcome handling: outside slice (`save_leftovers` at `:1196` is called from there, unverified).

---

## 2. Data model

Notation: `ROOT` = `Q/`, `PROG` = `~/Documents/AI_KOS_PROJECT/projects/zene-studio-program`,
`CAMPAIGN` = `PROG/research/reviews/luna-easy-fix-2026-10-06` (`qwenfix.py:51-54`).
Slugs: `slug(cluster)` replaces every char outside `[A-Za-z0-9_.-]` with `-` (`qwenfix.py:255-256`).

### 2.1 Job (the unit handed to a session)
A "job" is a dict returned by the `next_*` selectors: `{"item": <queue row>, "round": int, "notes": str|None,
"lane"?: str, "claude_account"?: str, "resume"?: {...}, "reserve_resume_dirty"?: bool}`.
- Produced at `qwenfix.py:789` (urgent, untouched), `:959` / `:974` (bug lanes), `:992-993` (Claude queue),
  `:1025-1026` (feature), `:1062`, `:1079` (bugs), and `:836-838` (escalation).
- Rework jobs are the same dict, persisted at `rework/<slug>.json` (`:839`, written with `write_json` at `:226`).

### 2.2 Item (a queue row)
Fields read by this slice (dict keys):
- `cluster` (string or number, coerced with `str()`), `queue_id` (used for Claude queue rows, `:980`).
- `title`, `text`, `file`, `resolved_path`, `line`, `worktree` (relative names are resolved against `PROG`, `norm_item` `:444-449`).
- `clef_tier` (set by `load_queue`, `:632`), `difficulty`, `members`, `report_evidence`, `task_packet`.
- `feature_tier` (Claude/feature routing, `:981`, `:1008`), `area`, `kind` (`"feature"` marks a feature, `:727`),
  `acceptance` (Claude queue rows without it are skipped, `:983`), `round_base`, `escalation_notes`, `escalation_level`,
  `claude_tier`, `urgent` (bool), `integration` (dict), `ci_source_sha`, `batch` (list), `root_cause` (str), `deferred`.
- `bug_pct` (written into the row by `smart_order`, `:598`), `urgency_pct` (`:599`).

### 2.3 Rework: `rework/<slug>.json`
Shape: `{"item": {...}, "round": int, "notes": str, "lane"?: str, "claude_account"?: str, "resume"?: {"session": str}}`.
- Created by `bug_escalate` (`:839`) and by the review loop (outside slice).
- Consumed (and not deleted here) by: `next_urgent_item` (`:776-783`), `next_claude_item` (`:920-941`),
  `next_item` (`:1003-1038`). Deletion is outside slice.
- Ordering: `sorted(..., key=os.path.getmtime)`, oldest first (`:776`, `:920`, `:1003`).
- `drop_oversized_resume` strips `resume` when the Claude session is too large (`:1555-1565`).

### 2.4 Claim (in-memory and file)
- `claimed` is an in-memory `set` of slugs passed into the selectors, so that one tick does not hand the same
  unit to two lanes (`:966`, `:991`, `:1023`, `:1060`, `:1077`). It is only mutated when `isinstance(claimed, set)`
  (`:1023`, `:1060`, `:1077`), so a `frozenset` is safe for read-only callers.
- `LANE-CLAIMED` (`Q/LANE-CLAIMED`): whitespace-separated list of cluster ids, read at `:977` as the extra "taken" set.
  Writers: outside slice. A `LANE-CLAIMED.bak-pre-reset-2026-10-19` exists in `Q/`.
- Durable claim = `state/<slug>.json` existing (see 2.5). Most selectors skip units with such a file (`:982`, `:1042`, `:1069`).

### 2.5 State record: `state/<slug>.json` and `state/Q050-*.json`
- Written by `bug_escalate` as `{"cluster", "outcome": "escalated"|"deferred", "escalation": {...}, "item"?}`
  (`:827`, `:840`). Deferred at level 4 (`:825-829`).
- Written/updated by the fix and QA loops (outside slice). Fields the slice reads: `outcome` (string, compared
  lower-case against `FINAL_OUTCOMES` at `:794`), `lane` (`:883`), `cluster` (`:894`), `round` (`:927`), `item` (`:892`),
  `escalation` (`:840`).
- `Q050-*.json` = Claude feature units (naming from `lanes.py:35` and `qwenfix.py:876`).
- Lifecycle: created at dispatch or at escalation; a record whose `outcome` starts with one of
  `accept`, `confirm`, `parked`, `no-result`, `driver-error`, `build-failed` is final (`:794`, `lanes.py:40-41`).
  Records with other outcomes (`escalated`, `deferred`, in-flight values) hold their claim (see 3.4).
- Also "a unit is still open" is checked via `(D["state"]/f"{s}.json").exists()` regardless of outcome (`:969`, `:982`, `:1042`).
  Consequence: any state file blocks the unit forever, including `deferred`.

### 2.6 Run dir: `runs/<...>/`
Not created in the slice; the name pattern is set by the caller (outside slice). Files the slice reads or writes:
- `record.json` (`:688`, `trial_pick`): fields `model`, `started`, `tier`. Read by `trial_pick` (`:678-700`).
- `session.log` (`:1615`, `:1618`), `logs/**` (`:1618`), `build.log` (`:1126`, `:1158`, `:1150`).
- `final.md` (output, `:1570`, `:1577`, `:1580`, `:1589`).
- `prefer-models.txt`, `exclude-models.txt`, `job-kind.txt` (OpenCode args, `:1582-1586`).
- `freshen.txt` (written when a rebase conflicts; becomes a top note of the brief, `:1190-1193`).
- `leftover/tracked.patch`, `leftover/untracked/...` (`:1196-1211`).
- `luna-resume.json` (Luna session id, `:1572`, read via `issue_ledger.read`).

### 2.7 Worktrees and branches
- Bug tree: `PROG/zene-qwen-<slug>`, branch `bugs/qwen-<slug>` (`:1122-1123`).
- Feature tree: `PROG/zene-feat-<slug lower>`, branch `feat/050-<slug>-oc` (`:1122-1123`).
- Integration tree: from `integration_jobs.tree(item, PROG)` (`:1124-1125`, outside slice).
- New branch base: `ci_source_sha` or `integration.target_commit` if pinned, else `FIX-BASE`, else `HEAD` (`:1134-1136`).
- Existing branch: re-attached as-is, keeping earlier commits (`:1130-1131`).
- Build dir: `<tree>/build`. Configured when `CMakeCache.txt` and `Makefile` or `build.ninja` exist (`:1138-1139`).
- Report dir inside worktree: `docs/qwen-fixes-2026-10/` (`REPORT_DIR`, `:66`).

### 2.8 Logs
- `logs/<stream>.log`, one line per message, appended by `log()` (`:233-237`). Streams used: `fix`, `qa`.
- `logs/trim-proxy.out` (`:321`), `Q/strata.pgid` (`:380`), `Q/GPU-FREE` (`:431`), `Q/qwen-mcode.yaml` (regenerated on every call to `mcode_config`, `:1491-1520`).

### 2.9 Shared, read-only-from-here JSON inputs (queue sources)
- `CI-BUG-QUEUE.jsonl` (`:617`), `CLEF-RETRIAGE.jsonl` (`:457`), `ROOT-CAUSE-GROUPS.json` (`:483`),
  `BUG-RANK.json` and `BUG-RANK-DIRECT.json` (`:567`, direct wins), `TASK-DIFFICULTY.json` (`:569`, via `feature_ladder`),
  `BUG-URGENCY.json` (`:594`), `CLEF-OPEN-SCORE.json` (`:595`), `BUG-ESCALATIONS.json` (`:810`, `:873`),
  `CLAUDE-QUEUE.jsonl` (`:979`), `FEATURE-QUEUE.jsonl` (`:723`), `FEATURE-TIERS.json` (`:660`),
  `FEATURE-EVAL.json` (`:669`), `BENCHMARK.json` (`:670`), `BUG-TRIAL.json` (`:682`), `OPENCODE-FREE.json` (`:763`),
  `LANES.json` (`:851`), `LANE-GROUP-DISPATCH.json` (`lane_groups.py:31`), `LANE-UNITS/<lane>.txt` (`:904`),
  `URGENT-BUGS.txt` (`:750`), `FIX-BASE` (`:814`, `:1133`, `:1169`, `:1366`), `FIX-CMAKE-ARGS` (`:1091`).
- Campaign inputs: `CAMPAIGN/inventory/*.jsonl` (`:614`), `CAMPAIGN/queue/{easy,needs_context,hard}.jsonl` (`:620-633`),
  `CAMPAIGN/runtime/<cluster>/` dirs define "Luna-easy already attempted" (`:645`).
- Triage queues: `NEW_TRIAGE/queue/{easy,needs_context,hard}.jsonl` (`:623`), `GUI_TRIAGE/queue/...` (`:626`).
- Briefs: `research/reviews/feature-briefs/<unit>.md` (`:493`, `:500`, `:1346`), `bug-briefs/<slug>.md` (`:1405`),
  `FEATURE-BRIEF-V2.md` (`:649`, read unconditionally at `:1362`, no existence check).

### 2.10 Account flags and limits (external modules)
- `claude_accounts.flag(account, "LIMIT"|"INFRA")` returns a path (`:864`, `:1848`, `:1875`, `:1881`). The path is
  defined in `claude_accounts.py`, not read here (unverified path).
- `reset_reserve.paused(provider, account)` (`:182`, `:864`). Not read here.
- `issue_ledger.gate(item)` returns `"blocked"`, `"exhausted"`, etc. (`:892`). Not read here.

---

## 3. Lane model

### 3.1 LANES.json top level (`Q/LANES.json`)
- `_note` (string, 15 KB of owner changelog). Ignored by code. The Rust port should not carry this in the config.
- `max_concurrent` (int): read at `qwenfix.py:2241` (outside slice, grep only). Default 99 if absent (`:2241`).
- `work_after_personal_limit` (bool, default falsy): when true, work-account lanes are removed unless the personal
  account is limited (`qwenfix.py:855-857`, `:861-866`).
- Lane list under `lanes`.

### 3.2 Lane fields (union of LANES.json and the code)
Values below are from the current `LANES.json` (read 2026-11-16) and the code cited. "Consumer" is where the field is read.

| field | type / values seen | default when absent | consumer | effect |
|---|---|---|---|---|
| `name` | string, unique | required; lanes without it are dropped | `:854` | identity; keys `LANE-UNITS/<name>.txt`, `rework.lane`, `state.lane`, group history |
| `model` | string: `claude-sonnet-5-5`, `claude-opus-5-5`, `claude-haiku-5-5`, `duet:<pairing>` | required; lanes without it are dropped (`:854`) | outside slice (session routing) | `duet:` is run by `duet/duet.py` per `_note`; routing outside slice |
| `enabled` | bool | `true` (`:854`) | `:854`; `lanes.py:54` shows "enabled"/"DISABLED" | disabled lanes are invisible to dispatch |
| `effort` | `medium`, `high`, `max` seen | `"high"` (`:1758`, `lanes.py:53`) | `:1758` (recorded on the run record); session routing outside slice | effort for the session |
| `account` | `personal`, `work` | `"personal"` (`:933`, `lanes.py:65`) | `:855-857`, `:933` (stamped on first pickup only), `claude_accounts.account_for(lane, job)` `:1754` (outside slice) | which Claude account runs the session |
| `tiers` | list of strings (see 3.5) | `["sonnet","opus"]` plus ladder names (`:919`, `:978`, `:738`) | `:919`, `:978`, `:981`, `:930` | which units this lane may take |
| `concurrency_group` | string: `easy`, `medium` (current) | none → lane is its own group (`lane_groups.py:8`) | `lane_groups.slot/available/ordered/started` | at most one open lane per group (3.3) |
| `max_new_units` | int | none → unlimited (`:901-903`) | `:901-905`, `:909-913`, `:945` | total NEW units this lane may start; reworks still come back |
| `terra_downtime` | bool | none | **no reader in this slice** (grep of the three files: zero hits) | `_note` says: builds features and gets Luna reviews while Terra priority holds, takes no Terra jobs. Consumer unverified (likely `terra_priority.py`) |
| `bug_queue` | object (see 3.4) | none | `:946`, `:961` | makes the lane a bug lane |
| `bug_role` | `easy`, `escalation` | none | no reader in slice | informational or read outside slice (unverified) |
| `difficulty_ladder` | bool | none | no reader in slice | presumably turns on the ladder tier names (unverified) |

Lane-local rules from `lanes.py` (CLI writes):
- `lanes.py add NAME MODEL [--effort E] [--tiers a,b] [--account A]` (`:59-65`) **replaces the whole lane dict**. It drops any
  other field (`concurrency_group`, `bug_queue`, `terra_downtime`, `max_new_units`, `difficulty_ladder`, `bug_role`). See pitfalls.
- `lanes.py account NAME ACCOUNT` (`:66-71`) validates via `claude_accounts.directory(ACCOUNT)` before writing.
- `lanes.py remove` (`:72-73`), `enable|disable` (`:74-77`), no-op if the name is unknown but still saves.
- `save()` is a non-atomic `write_text` (`lanes.py:30-31`). `qwenfix.claude_lanes()` reads without a lock (`:851`).

### 3.3 lane_groups.py (concurrency groups)
- `slot(lane)` = `concurrency_group` or `name` (`lane_groups.py:7-8`).
- `slots(names, lanes)` maps names to their slot names; unknown names map to themselves (`:11-13`). Caller use: outside slice.
- `available(lane, lanes, running, opened)` (`:16-26`):
  1. Ungrouped lane → always available (`:17-19`).
  2. If any other peer in the same group is in `running` (a live session) → not available (`:20-22`).
  3. `holders` = peers in `opened` (lanes holding a unit: in QA/rework/retry), in `lanes` order.
  4. Available iff no holder, or this lane is `holders[0]` (`:25-26`). Comment at `:23-24` says legacy state with two holders drains the first.
- `ordered(lanes, root)` (`:36-40`): sort key `(not urgent_only, last_dispatch_ns if grouped else 0)`.
  Urgent lanes first, then grouped lanes by least-recently dispatched, then ungrouped lanes (key 0, stable sort).
- `started(lane, root)` (`:43-51`): grouped lanes only; writes `time.time_ns()` into `LANE-GROUP-DISPATCH.json` via
  `path.with_suffix(".tmp")` and `replace`. Read-modify-write, no lock.
- `history(root)` returns `{}` on missing or bad JSON (`:29-33`).

### 3.4 bug_queue (object on a lane)
- `max_pct` (float, default `0.5`, `:965`): take untouched bugs whose `bug_pct` (BUG-RANK percentile, default `0.5` when absent)
  is `<= max_pct` (`:971-972`). `bug_pct` of `None` is treated as `0.5` (`:971`).
- `tier` (string, default `bug-easy`, `:973`): the `claude_tier` stamped on the job so reworks come back to a lane with this tier (`:973`, `:929-930`).
- `urgent_only` (bool): take only marked bugs (`:946-960`), default tier `bug-urgent` (`:958`), ignore `max_pct`.
- Bug lanes skip `CAMPAIGN/runtime` attempted clusters (`:966`) and do not consult the `taken` set (see pitfalls).

### 3.5 Tiers
- Tier names used in LANES.json: `sonnet`, `opus`, `drain`(from `_note`), `bug`, `bug-hard`, `bug-easy`, `bug-urgent`,
  `haiku-max`, `sonnet-high`, `opus-medium`, `opus-xhigh`.
- Routing of queue rows (`:981`): a row with `feature_tier` in the lane's tiers, not already claimed, taken, in state or rework,
  with `acceptance` set.
- Routing of reworks (`:930`): `claude_tier` in the lane's tiers. Escalated bugs carry `claude_tier` `bug` or `bug-hard` (`:803`, `:831-833`).
  A lane that does not list `bug` or `bug-hard` in `tiers` never picks those up for the first time.
- `is_claude_item` (`:845-846`): a feature whose `feature_tier` is in `CLAUDE_TIERS`, or any item with `claude_tier`.
- `CLAUDE_TIERS` (`:738`) is the default list. A lane's own `tiers` overrides it (`:919`, `:978`).

### 3.6 Lane holding (what keeps a lane "open")
`lane_holding(name)` (`:869-895`): the set of clusters the lane still holds. It is the union of:
- `state/Q050-*.json` and `state/<slug>.json` for bugs with `BUG-ESCALATIONS` `level >= 2` (`:873-876`), where `rec.lane == name`
  and `outcome` is not final (`:883`).
- Skipped when the rework's item, else the record's item, has `issue_ledger.gate(...)` in `("blocked","exhausted")` (`:887-893`).
  This is the fix for the 2026-10-27 lane deadlock noted in the comment.
- Note: a state record with `outcome` in `escalated`/`deferred` (no `lane` key) never counts.

Holding precedence in `next_claude_item` (`:935`, `:942-943`): if the lane holds a unit, it resumes only that unit's rework and
never starts new work. It returns `(None, None)` when the held unit has no rework to resume.

---

## 4. Dispatch algorithm (what this slice implements)

### 4.1 Engine selection
1. If `Q/QWEN-PAUSED` exists → engine `luna` (`:219-220`). The name is inverted: it forces Luna, not Qwen.
2. If env `QWEN_ENGINE` is `qwen` or `luna` → that (`:221-223`).
3. If hour in `[QWEN_HOURS[0], QWEN_HOURS[1])` = `[0,6)` (`:70`, `:224`) OR `luna_available()` is false → `qwen`.
4. Else → `luna`.

`luna_available()` (`:211-213`) is false if `Q/LUNA-HOLD` exists or `luna_paused_until()` is set.
`luna_paused_until()` (`:179-184`): provider `codex` for the Luna engine or `claude`/`personal` for the Haiku engine;
returns now+2 min if `reset_reserve.paused(...)`, else the time in the limit file.

### 4.2 Light-driver engine (Haiku or Luna)
- `light_engine()` (`:110-117`): `FIX-ENGINE` is read only when `sys.argv[1] == "fix"` and the file exists (`:113`); otherwise `LIGHT-ENGINE`. Value `luna` → Luna, else Haiku. Unreadable → Haiku.
  The result depends on process argv. A `qa` process ignores `FIX-ENGINE`.
- `limit_file()` (`:133-134`): `LUNA-LIMIT-UNTIL` or `HAIKU-LIMIT-UNTIL`.

### 4.3 Claude lane selection (`next_claude_item`, per lane, `:916-994`)
Evaluated in this order for one lane, given `claimed`:
1. `held = lane_holding(lane)` (`:918`).
2. Reworks, oldest mtime first (`:920`). Skip if `r.stem` is in `claimed` (`:921`).
   Skip an "obsolete retry": state outcome starts with `accept`/`confirm` and `state.round >= job.round` (`:926-928`).
   a. If `claude_tier` in lane tiers, lane not holding, and job has no `lane` → take it; stamp `lane` and `claude_account = lane.account` (`:929-934`).
   b. If `mine` (held cluster match when holding; else `job.lane == name`) and (`is_claude_item` or `job.lane == name`) → take it (`:935-941`).
3. If `held` → `(None, None)`: the lane stays open (`:942-943`).
4. Quota: if `max_new_units` set and LANE-UNITS count `>=` cap → `(None, None)` (`:944-945`).
5. `urgent_only` branch (`:946-960`): marked bugs (URGENT-BUGS.txt + rows with `urgent`), oldest mark first, skip features,
   claimed, and state-present units. Returns with `claude_tier` = `bug_queue.tier` or `bug-urgent`.
6. `bug_queue` branch (`:961-975`): `smart_order(load_queue())` filtered by `bug_pct <= max_pct`, not feature, not claimed,
   not in state, not in `luna_easy_attempted()`. Returns with `claude_tier` = `bug_queue.tier` or `bug-easy`.
7. Queue branch (`:976-994`): `taken` = union of `lane_holding` over all `claude_lanes()` plus `LANE-CLAIMED`.
   Iterate `CLAUDE-QUEUE.jsonl` in file order: skip rows not in tiers, claimed, taken, in state or rework, or without `acceptance`.
   Batch mates via `feature_batch` when `round_base` is 0 (`:985-991`). Returns with `round = round_base + 1` and `notes = escalation_notes`.
8. Otherwise `(None, None)`.

Note that `quota_take` (`:908-913`) is not called in this function. Its caller is outside the slice.

### 4.4 Claude lane set (`claude_lanes`, `:849-858`)
1. Read `LANES.json`. On error → `[]`.
2. Keep lanes with `enabled` (default true) and both `name` and `model`.
3. If `work_after_personal_limit` and not `personal_claude_limited()` → drop `account == "work"` lanes (default personal).
4. `personal_claude_limited()` (`:861-866`): `LIMIT` flag for `personal` is in the future, or `reset_reserve.paused("claude","personal")`. Any exception → false.

### 4.5 OpenCode / Qwen / Luna selection (`next_item`, `:997-1080`), in order
1. `bug_reworks_ok` defaults to `allow_rework` (`:1001-1002`).
2. Load all rework files not in `claimed` (`:1003`).
3. If `features_ok` (bool or `"gated"`): feature reworks (`is_feature` and not `is_claude_item`) are returned first. If `"gated"`, skip when `tier_model_free(feature_tier)` is false (`:1006-1012`).
4. New features from `load_features()` (`:1005`, `:1013-1026`): skip when `"gated"` and tier busy. Skip if claimed or state exists. Batch mates when `round_base` is 0.
   Returned with `round = round_base + 1`. **No `is_claude_item` check here** (see pitfalls).
5. **BUGS-HOLD gate** (`:1027-1030`): if `Q/BUGS-HOLD` exists AND `engine != "qwen"` AND not `past_hold` → return `(None, None)`.
   Features (steps 3-4) are not held by this gate.
6. Bug reworks (`:1031-1038`): skip when `claude_tier`, or `lane` set, or (`engine == "qwen"` and `escalation_level` set).
7. Untouched bugs from `smart_order(load_queue())` (`:1039-1043`): skip `luna_easy_attempted`, claimed, state exists.
   - `engine == "qwen"`: skip `bug_pct > STRATA_MAX_PCT` (0.5) (`:1044-1045`).
   - Root-cause group (non-qwen only, `:1046-1062`): take up to `ROOT_CAUSE_MAX - 1 = 5` unclaimed mates.
   - Same-file batch (`:1063-1078`): only if `batch_max(engine) > 1` and `bug_file` set. Mates limited to `batch_max - 1`. Qwen gets `min(batch_max, 2)` (`:538-543`).
8. Otherwise `(None, None)`.

`past_hold=True` is passed by the caller for OpenCode models listed in `OPENCODE-FREE.json` `bugs_past_hold` (`hold_bug_slots`, `:759-766`).

### 4.6 Urgent bug selection (`next_urgent_item`, `:769-790`)
Used by the urgent Luna/Haiku path. Under `LUNA-FIX-URGENT-ONLY` (consumer outside slice). Order:
1. Rework jobs (mtime order) whose cluster is marked urgent, not a feature, no `claude_tier`, and no `lane` (`:776-783`).
2. Marked untouched items (not feature, not claimed, no state) → returns a job with `round: 1`.
`next_urgent_item` does **not** check BUGS-HOLD itself. Callers decide.

### 4.7 Gates that can stop a lane or a fix from starting (complete list visible in the slice)
| # | gate | where | effect |
|---|---|---|---|
| G1 | `STOP`, `STOP-FIX` / `STOP-QA` files | `stopped()` `:251-252`; used by `yield_gpu` `:432` | the loop finishes its item and stops. Other callers outside slice |
| G2 | `QWEN-PAUSED` | `engine_now` `:219`, `strata_start` `:362` | Qwen never starts; engine forced to Luna |
| G3 | `LUNA-HOLD` | `luna_available` `:213` | Luna/light engine not picked (outside-slice effect) |
| G4 | usage limit file (`LUNA-LIMIT-UNTIL` / `HAIKU-LIMIT-UNTIL`) with a future time | `paused_until_in` `:187-195`, `luna_paused_until` `:179-184`, `haiku_review_ok` `:201-203` | light engine paused until the time; expired files are deleted by the reader (`:192-193`) |
| G5 | `reset_reserve.paused(...)` | `:182`, `:864` | treated as a limit |
| G6 | claude `LIMIT` flag per account | `personal_claude_limited` `:864` | blocks work-account lanes when `work_after_personal_limit` |
| G7 | `enabled: false` on a lane | `claude_lanes` `:854` | lane invisible |
| G8 | `work_after_personal_limit` + personal not limited | `:855-857` | work lanes removed |
| G9 | `max_new_units` exhausted | `:944-945` | no new units; reworks still allowed |
| G10 | lane holding a unit in review/rework/retry | `:942-943` | no new unit |
| G11 | `LANE-CLAIMED`, `taken` set | `:976-977` | cluster not given to a second lane |
| G12 | state file exists for the cluster | many (`:969`, `:982`, `:1042`) | unit is never re-dispatched |
| G13 | `BUGS-HOLD` | `:1027-1030` | no OpenCode/Haiku/Luna bugs (features still flow); Qwen and `past_hold` exempt |
| G14 | `FEATURES-ON` missing | `load_features` `:721-722` | no OpenCode feature units. Skipped entirely when the ladder is enabled (`:717-718`) |
| G15 | `feature_ladder.enabled()` | `:717`, `:738` | `load_features()` returns `[]` |
| G16 | `tier_model_free` false | `:1009`, `:1015` (`"gated"` only) | feature skipped |
| G17 | `BATCH-MAX` / qwen cap | `batch_max` `:538-543` | batch size |
| G18 | Strata harder half (`bug_pct > 0.5`) | `:1044`, `:1070` | Qwen skips it |
| G19 | `LUNA-CAP` | `luna_cap` `:75-86` | session ceiling per kind (`fix`/`qa`), can only be lowered by `luna_pace` |
| G20 | `FIX-ENGINE` / `LIGHT-ENGINE` | `light_engine` `:110-117` | selects the engine, not a gate |
| G21 | `HAIKU-QA-OFF` | `haiku_review_ok` `:202` | second reviewer off |
| G22 | `GPU-REQUEST` | `yield_gpu_if_requested` `:426-440` | Strata stops between bugs |
| G23 | Strata not loaded / GPU under 14000 MiB free | `strata_start` `:367-373`, `:364-366` | waits up to 5 min, then no Qwen |
| G24 | `MIN_FREE_GB` (env, default 40) | defined `:68` | **consumer outside slice** |
| G25 | `max_concurrent`, RAM floor, the 40% five-hour brake (`CLAUDE-BRAKE-UNTIL`), `terra_priority`, disk | **outside slice** (grep hits `:2238-2241`, `:2253-2254`, `:2282-2283`) | unverified here |

Not in the slice but in `LANES.json` `_note` history: "urgent lanes run outside max_concurrent, BUGS-HOLD, FEATURES-ON,
the 40% brake and the RAM floor". This is an owner note, not verified in code here.

### 4.8 Per-session stop and escalation (in slice)
- `run_session` (`:1605-1650`): writes the brief to stdin, polls every 30 s. Activity = max mtime of `session.log` and `logs/**`.
  If silent for `SESSION_QUIET_MIN = 45` min, SIGTERM then SIGKILL the process group, return `124` (`:1633-1646`).
  After `SESSION_LONG_H = 6` h it only notifies (`:1647-1650`). It does not stop the session.
- `bug_escalate` (`:807-842`): levels 1 (strong OpenCode, no tier), 2 (`bug`), 3 (`bug-hard`), 4 (deferred). Level resets to 1
  when `FIX-BASE` changes (`:814-816`). Companion batch members are unlinked from state (`:822-823`) and go back to the queue.

---

## 5. Control-file knobs (in slice)

Format: file / env | effect | where read. "outside" means the read is outside the slice.

- `STOP`, `STOP-FIX`, `STOP-QA` | stop loops (finish current item) | `stopped()` `:251`; `STOP-FIX` read by the fix loop (outside).
- `QWEN-PAUSED` | Qwen disabled, engine forced to Luna; Strata will not start | `:219-220`, `:362`.
- `QWEN_ENGINE` (env) | force `qwen` or `luna` | `:221-223`.
- `QWEN_HOURS` (const) | Qwen hours 0-6 | `:70`, `:224`.
- `LUNA-HOLD` | Luna held for research | `:213`.
- `LIGHT-ENGINE` | `luna` or Haiku for the light driver | `:110-117`.
- `FIX-ENGINE` | overrides `LIGHT-ENGINE` only in the `fix` process | `:113`.
- `LUNA-CAP` | `fix=N qa=M` ceilings (fallback 16 / 6 from env `QWEN_LUNA_WORKERS` / `QWEN_QA_WORKERS`) | `luna_cap` `:75-86`.
- `LUNA-LIMIT-UNTIL` / `HAIKU-LIMIT-UNTIL` | usage-limit pause (ISO time) | `:133-134`, `:198`, `:203`.
- `HAIKU-QA-OFF` | no Haiku second reviewer | `:203`.
- `FEATURE-BATCH-OFF` | disables same-file feature batching | `:535`.
- `BATCH-MAX` | integer batch size (1 = off) | `:539-540`.
- `FIX-BASE` | base branch/commit for new trees and escalation resets | `:814`, `:1133`, `:1169`, `:1366`.
- `FRESHEN-OFF` | skip rebasing reused branches onto FIX-BASE | `:1170`.
- `FIX-CMAKE-ARGS` | one cmake argument per line (overrides CMakeCache) | `:1091-1093`.
- `LOCAL-QWEN` | caps `BUNNY_JOBS` at 2 | `:283-284`.
- `FEATURES-ON` | feature queue on (ignored when ladder enabled) | `:721`.
- `BUGS-HOLD` | no bugs except Qwen and `past_hold` OpenCode | `:1027`.
- `LUNA-FIX-URGENT-ONLY` | Luna fixers take only urgent bugs | defined `:756`; consumer outside slice.
- `URGENT-BUGS.txt` | cluster list (tab-separated note, `#` comments) | `:745-753`.
- `GPU-REQUEST` | Clef asks for GPU; Strata yields | `:426`; writes `GPU-FREE` `:431`.
- `RESUME-MAX-CONTEXT` | resume cutoff in tokens, default 100000; 0 = always resume | `:1546-1558`.
- `CLAUDE-LIMIT-UNTIL` | defined `:739`; **no read in slice** (the code uses `claude_accounts.flag` instead, `:864`). Possibly dead.
- `CLAUDE-BRAKE-UNTIL` | defined `:741`; **no read in slice**. Consumer outside (unverified).
- `LANES.json` `max_concurrent`, `work_after_personal_limit` | `:855`; `:2241` outside.
- Env: `QWEN_MIN_FREE_GB` (`:68`), `QWEN_LUNA_WORKERS` (`:71`), `QWEN_QA_WORKERS` (`:72`), `QWEN_BUILD_JOBS` (`:87`),
  `QWEN_SESSION_JOBS` (`:88`), `QWEN_MAX_ROUNDS` (`:89`), `QWEN_FIX_TIMEOUT` (`:90`), `QWEN_EFFORT` (`:93`),
  `QWEN_MAX_OUTPUT` (`:94`), `QWEN_KEEP_ACCEPTED_TREES` (`:95`), `HAIKU_EFFORT` (`:107`, `:1594`), `STRATA_URL`, `OLLAMA_URL`, `QWEN_TRIM_PORT`.
- Constants with consumers outside slice: `MAX_ROUNDS` (2), `FEATURE_MAX_ROUNDS` (2, `:652`), `CLAUDE_TIMEOUT_MIN` (180, `:793`, no read in slice),
  `SMALL_CONTEXT_MODELS` (`:653`, no read in slice), `STRATA_MAX_PCT` (0.5, `:470`), `ROOT_CAUSE_MAX` (6, `:477`), `URGENCY_TIERS` (5, `:585`).

Effort values used: `QWEN_EFFORT` (`:93`) and `HAIKU_EFFORT` (`:107`). `haiku_effort(rnd)` (`:1592-1594`): `high` for round 1, `xhigh` after.

---

## 6. Known pitfalls visible in this slice

Each item cites the line. Severity is the author's judgement.

1. **`lanes.py add` overwrites the whole lane dict** (`lanes.py:62-65`). Any field not in `{name, model, effort, tiers, enabled, account}`
   is lost, including `concurrency_group`, `bug_queue`, `terra_downtime`, `max_new_units`. High.
2. **`lanes.py holding()` is not the dispatcher's `lane_holding()`** (`lanes.py:34-43` vs `qwenfix.py:869-895`). The CLI omits the
   `issue_ledger.gate` skip and the escalation (`BUG-ESCALATIONS` level >= 2) slugs. The CLI can show a lane as "holds X" while the
   dispatcher treats it as free, or the reverse. Medium.
3. **Non-atomic writes of control state.** `lanes.save` (`lanes.py:31`), `bug_escalate` writes `BUG-ESCALATIONS.json` with `write_text` (`:819`),
   while `write_json` is atomic (`:259-262`). `lane_groups.started` writes a tmp file then `replace`, but read-modify-writes without a lock
   (`lane_groups.py:43-51`). Concurrent writers can lose updates. Medium.
4. **`LANE-UNITS` quota is not atomic.** `lane_quota_left` (`:898-905`) and `lane_quota_take` (`:908-913`) are separate, unlocked steps.
   Two concurrent selections can exceed `max_new_units`. Concurrency model is outside slice (unverified).
5. **`LANE-CLAIMED` and `taken` only cover queue-branch lanes.** The `bug_queue` (`:961-975`) and urgent (`:946-960`) branches skip the
   `taken` set and rely on `state/<slug>.json` existence. If state is only written after dispatch, two lanes can pick the same bug.
   Unverified whether dispatch writes state first.
6. **Sticky account pin.** `job["claude_account"]` is stamped only on first pickup (`:933`). Reworks (`:938-941`) keep the stored
   value, so a later `lanes.py account` change does not move an in-flight unit (as `lanes.py:7` says). Consistent with the docstring, but a
   lane can hold a unit on a disabled account. Disabled work lanes still resume held units (`:935`), because `claude_lanes()` excludes them
   only at the lane-list level, and `next_claude_item` is called with lanes from `claude_lanes()` (outside slice to confirm).
7. **Holding never releases on disable.** A disabled lane is removed from `claude_lanes()` (`:854`), but its held cluster stays in
   `lane_holding` for any *other* lane through `taken`, which is computed only over `claude_lanes()` (`:976`). A held unit of a disabled lane
   is no longer "taken" and can be re-dispatched elsewhere. Behaviour is unverified and may be intended.
8. **Queue-branch lane match needs a feature_tier.** A rework with `claude_tier: bug` is picked only by a lane listing `bug` in `tiers` (`:930`).
   LANES.json currently lists `bug`/`bug-hard` only on `sonnet-escalated`, which is disabled. Escalated bugs then wait indefinitely (unverified
   against live state).
9. **Possible Claude-feature leak into OpenCode `next_item`.** The new-feature loop (`:1013-1026`) has no `is_claude_item` filter. Rework loop does
   filter (`:1008`). Whether Claude-tier units can reach OpenCode depends on whether `FEATURE-QUEUE.jsonl` ever holds `sonnet`/`opus`
   rows (unverified, outside slice).
10. **`next_claude_item` KeyError risk.** `job["item"]["cluster"]` (`:935`) is direct indexing. A rework without `cluster` raises. The reworks loop
    has no `try` (`:923`). `json.loads` on a corrupt rework file also raises here (`:923`), and the file loop has no guard. A single bad
    `rework/*.json` can stop every lane's selection.
11. **`next_urgent_item` and `next_item` reread the full queue per call.** `load_queue()` globs the campaign inventory (`:614`). `next_item`
    calls it again per root-cause item (`:1049`) and per same-file batch (`:1065`). Quadratic in queue size on the hot path.
12. **`feature_batch` is O(n²) in candidate count** (`:514-532`), called per unit (`:988`, `:1020`).
13. **`load_queue` silently drops rows without `worktree`** (`:638`), including inventory rows whose `worktree` may be absent (unverified).
    Rows from `CI-BUG-QUEUE.jsonl` bypass this check (`:617`).
14. **`load_features` docstring is dead code** (`:716-719`). The `if feature_ladder.enabled(): return []` sits before the docstring, so the
    docstring is an expression, and the `FEATURES-ON` check is skipped whenever the ladder is on.
15. **Import-time directory creation** (`:97-99`) and `import control_feedback` from the product repo (`:48-49`). Importing the module has side effects.
16. **`bug_escalate` reads `FIX-BASE` without an existence check** (`:814`). `prepare_tree` checks it (`:1133`). A missing file raises here.
17. **`feature_brief` reads `FEATURE-BRIEF-V2.md` unconditionally** (`:1362`). Missing file raises mid-prepare.
18. **`save_leftovers` discards uncommitted work** (`:1209-1210`): `restore --source=HEAD --staged --worktree` and `clean -fdq -- . :!build` run after
    the patch is saved to `leftover/`. Intended, but it deletes untracked files outside `build/`.
19. **`freshen` runs a real `git merge` on every reused branch** before the session (`:1181`), and records conflicts as a brief note (`:1190-1193`).
20. **`mcode_config()` rewrites `Q/qwen-mcode.yaml`** on every Qwen session (`:1491`). Not atomic.
21. **`session_context_tokens` scans all transcripts** with `glob` (`:1526`) for each rework resume. Cost grows with history.
22. **`paused_until_in` deletes expired limit files on read** (`:192-193`). A "read" has a side effect.
23. **`light_engine()` depends on `sys.argv[1]`** (`:113`). Any caller that imports and calls it from a non-`fix` process gets `LIGHT-ENGINE` only.
24. **`CLAUDE-LIMIT-UNTIL` and `CLAUDE-BRAKE-UNTIL` constants have no reader in slice** (`:739`, `:741`). Possibly dead, or read outside the slice.
25. **`luna_paused_until` uses provider `claude`/`personal` for the Haiku light engine** (`:180-181`), so Haiku limits are checked against the personal
    account only, even when the Haiku session runs on the work account (unverified against outside code).
26. **`terra_downtime` has no reader in the three files.** Unverified whether it is read anywhere.
27. **`lane_groups.available` uses lane-list order for holder precedence** (`:25-26`), not age. Reordering `LANES.json` changes who drains first.

---

## 7. Rust requirements

### 7.1 Must preserve
- **Selection order** for Claude lanes (4.3): rework-first, held-unit-only-resume, quota, urgent, bug queue, queue order.
- **Selection order** for OpenCode/Qwen/Luna (4.5): feature reworks, features, BUGS-HOLD, bug reworks, untouched bugs.
- **Claim semantics**: a unit is dispatched at most once, by state-file existence plus in-tick `claimed`. Any state file (any outcome) blocks re-dispatch.
- **Final-outcome list** (`FINAL_OUTCOMES`, `:794`): `accept`, `confirm`, `parked`, `no-result`, `driver-error`, `build-failed`, matched case-insensitively by prefix.
- **Obsolete-retry skip** (`:926-928`).
- **Group rule** (`lane_groups.available`): at most one open unit per group, with drain-first-holder on legacy conflicts; group rotation by last-dispatch time.
- **Escalation ladder** (`bug_escalate`): levels 1-4, reset on FIX-BASE change, companions unlinked.
- **Session silence kill** at 45 min, 6 h notify-only, return 124.
- **Control-file names and semantics** in section 5, including the inverted `QWEN-PAUSED` meaning.
- **Atomic JSON writes** for `rework/*.json`, `state/*.json` and `LANE-GROUP-DISPATCH.json` (the Python writes these atomically via `write_json` or `replace`).

### 7.2 May simplify (flag as deliberate)
- Replace the file-based claim and lane-holding scans with an in-process store, keeping the on-disk JSON as the audit trail. Fixes pitfalls 4, 5, 7.
- Make `LANES.json` a typed document with schema validation. Remove `_note` into a changelog file.
- Collapse the three bug-lane branches (`urgent_only`, `bug_queue`, queue) into one routine parameterised by a filter and a tier.
- Drop the dead constants (`CLAUDE_LIMIT`, `CLAUDE_BRAKE`, `CLAUDE_TIMEOUT_MIN`, `SMALL_CONTEXT_MODELS`) after confirming they have no readers.
- Replace repeated `load_queue()` calls with one snapshot per tick (pitfall 11).
- Replace `paused_until_in` side-effect delete with an explicit sweep.
- Put the `terra_downtime` and `bug_role`/`difficulty_ladder` semantics in one place or drop them (no reader in slice).

### 7.3 Proposed typed config (TOML)

```toml
# dispatcher.toml (replaces LANES.json; _note moves to docs)
max_concurrent = 5
work_after_personal_limit = false

[[lane]]
name = "duet-features"
model = "duet:opus-haiku"           # Model enum or Duet { lead, worker } once parsed
effort = "medium"                   # enum: low | medium | high | xhigh | max
account = "work"                    # enum: personal | work (default personal)
enabled = true                      # default true
tiers = ["opus-medium", "opus-xhigh"]  # default ["sonnet", "opus"]
terra_downtime = true               # unverified consumer, keep only if confirmed
# concurrency_group = "easy"        # optional; absent = own group
# max_new_units = 3                 # optional; absent = unlimited

# Bug lane variant
[[lane]]
name = "haiku-bugs"
model = "claude-haiku-5-5"
effort = "max"
account = "work"
enabled = false
tiers = ["bug-easy"]
bug_queue = { max_pct = 0.35, tier = "bug-easy" }   # or urgent_only = true
```

Typed shape (Rust sketch):

```rust
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub name: LaneName,                 // unique, validated
    pub model: LaneModel,               // enum; Duet variant carries pairing
    #[serde(default = "Effort::high")]  pub effort: Effort,
    #[serde(default)]                   pub account: Account,       // personal by default
    #[serde(default = "yes")]           pub enabled: bool,
    #[serde(default = "default_tiers")] pub tiers: Vec<Tier>,
    pub concurrency_group: Option<String>,
    pub max_new_units: Option<u32>,
    #[serde(default)] pub terra_downtime: bool,
    pub bug_queue: Option<BugQueue>,
}
pub struct BugQueue { pub max_pct: Option<f32>, pub tier: Option<Tier>, #[serde(default)] pub urgent_only: bool }
```

Notes for the architect:
- `deny_unknown_fields` would have rejected the current `bug_role`, `difficulty_ladder` fields. Decide whether to keep them.
- Replace the `_note` key. `_` keys are not read by the Python code and the TOML loader should reject them.
- `max_concurrent` default was 99 when absent (`:2241`). Keep the same default only if the caller intends it.
- Keep the Python semantics for the `account` default (`personal`, `:933`) and `enabled` default (`true`, `:854`).
- Effort strings in use: `medium`, `high`, `max` (LANES.json). `xhigh` appears in tier names and `haiku_effort` (`:1594`), not as a lane effort. Verify before enumerating.

### 7.4 Open questions for the architect (not answerable from this slice)
1. Exact main-loop ordering, and where `lane_groups.available/ordered/started` and the `max_concurrent` check are called (grep: `qwenfix.py:2238-2283`, unverified).
2. Where `terra_downtime`, `bug_role` and `difficulty_ladder` are read.
3. Whether `state/<slug>.json` is written at dispatch or only after the session (pitfall 5).
4. Whether `FEATURE-QUEUE.jsonl` ever carries Claude-tier rows (pitfall 9).
5. The RAM floor, the 40% brake and `terra_priority` gates (G25).
6. `claude_accounts.py`, `reset_reserve.py`, `issue_ledger.py` semantics for `flag`, `paused`, `gate`, `account_for`, `select_available`.
