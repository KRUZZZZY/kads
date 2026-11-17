# 06 - Duet, adapters, duet.json, cost ledger, status dashboard

Scope: `~/.local/share/zene-bunny-fix/` (read-only for this spec). Files: `duet/duet.py`, `duet/adapters.py`,
`duet/duet.json`, `duet/prompts/*.md`, `qwen/DUET-MATRIX.md`, `status/zene_status.py`, `qwen/BENCHMARK.md`,
`qwen/WORKFLOW-STATUS.json`. Paths below are relative to that root unless absolute. Line numbers are as read on
2026-11-16. Items marked **unverified** were not read (see the last section).

---

## 1. The duet concept

A duet is one run in which a **lead** model plans and reviews and a **worker** model edits, builds, tests and
commits. Any model profile can fill either slot. Owner rule (duet.py:4-5): "opus guides, haiku does the rest"; the
lead should read a lot and write little.

Loop (duet.py:7-13, `Duet.run` duet.py:225-279):

1. **lead-plan** (read-only call). Lead replies with one JSON object:
   `{"verdict": "plan"|"blocked", "summary": "...", "packets": [...], "blocked_reason": "..."}` (prompts/lead-plan.md).
   `packets` is truncated to `limits.max_packets_per_plan` (duet.py:234). A `blocked` verdict skips the loop (duet.py:235).
2. **worker** (write call), one FRESH session per packet. Packet shape (prompts/lead-role.md): `{id, goal,
   instructions, context, files[], commands[], done_when, commit}`. Worker prompt is prompts/worker.md, which
   demands a fixed final message: `STATUS: done|partial|blocked`, `CHANGED`, `COMMITS`, `CHECKS`, `ERRORS`, `NOTES`
   (<= 40 lines). The handoff is clipped to `limits.handoff_chars` (4000) (duet.py:247).
3. **lead-review** (read-only call). The lead gets: packet, handoff, a `git diff --stat` since the packet started
   (plus untracked files), commit list, the diff clipped to `limits.review_diff_chars` (30000) (duet.py:252-260), the
   remaining queue, and the digest if its session was reset. It replies with
   `{"verdict": "next"|"done"|"blocked", "notes": "<=2 sentences", "packets": [...], "keep_queue": bool}`
   (prompts/lead-review.md). `next` prepends `packets` to the queue (keeps the old queue unless `keep_queue` is false,
   duet.py:271).
4. Repeat 2-3. Then **lead-final** (read-only) writes the final report from the evidence (prompts/lead-final.md),
   which becomes the `-o` file.

**Lead session continuity.** The lead session is resumed between calls when the lead adapter is in
`adapters.RESUMABLE = {"claude", "opencode"}` (adapters.py:383; duet.py:131). Codex (Luna/Sol/Terra) is never resumed.
If the lead's `peak_ctx` exceeds 75% of its `context_cap`, the next lead call starts fresh from a digest built by
`Duet.context()` (duet.py:173-176, 194-199).

**Retries.** `lead_json` retries once (`limits.json_retries`, default 1) when the reply has no parseable JSON
(duet.py:205-222). If the lead was killed for a cap, the retry prompt says "answer now" (duet.py:213-214). A
transient provider failure (`Result.transient`) gets one retry after a 60 s sleep (duet.py:163-166).

### Caps

| Cap | Where | Default (duet.json `limits`) | Effect |
|---|---|---|---|
| `max_cycles` | duet.py:238 | 12 | counts worker packets; loop ends with reason "the cycle limit (N) was reached" |
| `max_packets_per_plan` | duet.py:227,234 | 6 | truncates the plan's packet list |
| `worker_max_requests` / `lead_max_requests` | duet.py:157, 246 | 60 / 60 | per-session request cap, enforced in the claude and opencode stream handlers (adapters.py:224, 322) |
| profile `max_requests` | duet.py:157, 246 | e.g. `deepseek-flash` 90 | overrides the limit for that profile |
| profile `context_cap` | duet.py:156; adapters.py:222, 320 | haiku 100000; deepseek-free 190000 | a request whose prompt exceeds the cap stops the session (`killed = "context N > cap M"`) |
| `json_retries` | duet.py:208 | 1 | extra attempts at a lead reply that is not JSON |

### How a run ends (duet.py:300-349)

`execute()` sets `outcome`, `rc`, and `reason`, then always calls `summarise()` (except see pitfall P1):

| Outcome | rc | Trigger | `reason` text (examples) |
|---|---|---|---|
| `report` | 0 | loop finished normally: verdict done, verdict blocked (lead plan or review), queue empty, or the cycle limit | "the lead judged the task done", "the lead found it blocked: ...", "the packet queue ran out", "the cycle limit (12) was reached" |
| `usage-limit` | 2 | any call's adapter returned `limit` -> `LimitHit` (duet.py:190-191, 335-337). The limit line is printed to stdout, which is what the fix loop greps | the haiku-exec limit line |
| `error` | 1 | any other exception: lead reply not JSON after retries (duet.py:220-221), adapter crash, etc. | `"<ExceptionType>: message"` |

Note: the task brief lists "cycle limit" as an outcome. In code it is a **reason** under outcome `report` (duet.py:238-240).

**Exit codes** (duet.py:26-27): 0 report written; 2 usage limit; 1 anything else. `main()` returns the code of the
subcommand (duet.py:481, 485). `cmd_exec` returns 1 for read-only sandbox requests and for a missing
`HAIKU_MODEL=duet:` prefix (duet.py:377-385).

### `duet_summary` record

Written to `<run_dir>/summary.json`, appended as one line to the ledger (`duet-runs.jsonl`, see section 4), and
printed as one line on stdout (duet.py:302-315). Fields:

| Field | Type | Source |
|---|---|---|
| `type` | `"duet_summary"` | constant (the benchmark parser greps this, benchmark.py:57) |
| `at` | local ISO timestamp, seconds | `datetime.now()` |
| `pairing` | string | `Duet.label`: the pairing name, or `lead+worker` (duet.py:134) |
| `lead`, `worker` | profile names | duet.json profile key or ad hoc spec |
| `outcome` | `report` / `usage-limit` / `error` | section above |
| `reason` | string | section above |
| `cycles` | int | number of worker packets run (duet.py:242) |
| `calls` | int | `len(self.calls)`: all model calls including retries and lead-final |
| `minutes` | float, 1 dp | wall clock of the whole run |
| `cwd`, `run_dir`, `out` | paths | `out` is null when no `-o` |
| `resumed_lead` | bool | a resume id was passed in (duet.py:132) |
| `roles` | object `{"lead": {...}, "worker": {...}}` | `Duet.totals()` (duet.py:282-297); `worker` is absent if no packet ran |
| `roles.<kind>` keys | `profile, model, calls, requests, input, output, cache_read, cache_write, over_cap, over_100k, peak_ctx, api_cost, minutes, stopped` | summed over that role's calls; `peak_ctx` is a max; `stopped` counts killed calls |
| `output_tokens` | int | sum of `roles.*.output` |
| `total_tokens` | int | sum of input + output + cache_read + cache_write over roles |
| `api_cost` | float, 4 dp | sum of `roles.*.api_cost` |

Per-call record (`calls.jsonl`, one line per call, duet.py:181-186): `n, role` (`lead-plan`, `worker`, `lead-review`,
`lead-final`, and `-retry` suffixes), `profile, adapter, model, rc, minutes, killed, limit, session, usage` (the
`Usage` dataclass, adapters.py:36-51), `dir`.

---

## 2. Adapters (`duet/adapters.py`)

Dispatch: `ADAPTERS = {"claude", "opencode", "codex"}` (adapters.py:382); `run(profile, ...)` (adapters.py:386).
Every adapter returns a `Result` (adapters.py:54-64): `rc, text, session, usage, minutes, limit, transient, killed, log`.
`limit` is the usage-limit line; `killed` is the stop reason duet imposed; `transient` marks a retryable provider
hiccup. A shared helper `_stream` (adapters.py:109-131) runs the child in its own process group
(`start_new_session=True`), writes the prompt to stdin, copies every stdout line to the log, and calls `on_line(line)`;
a non-None return kills the group (`_stop`: SIGTERM to the pgroup, 20 s wait, then SIGKILL; adapters.py:95-106). The
running child is held in the global `CURRENT["proc"]` so SIGTERM on duet can stop it (duet.py:322-325).

Common: `prompt_context.stamp(prompt)` is applied first in every adapter (adapters.py:171, 278, 364). That module is
**unverified** (qwen/prompt_context.py, not read).

### 2a. claude (haiku-exec)

Launch (adapters.py:192-193): `python3 <HAIKU_EXEC> -C <cwd> -o <out.md> -s danger-full-access|read-only -` with the
prompt on stdin. Write sessions use `danger-full-access`; reads use `read-only` (run_claude `write` flag).
`HAIKU_EXEC` = `$DUET_HAIKU_EXEC` or `$ZENE_PROG/tools/haiku/haiku-exec` (adapters.py:22-24). `ZENE_PROG` defaults to
the zene-studio-program checkout.

Environment set by the adapter (adapters.py:174-191):

| Env var | Value | Notes |
|---|---|---|
| inherited | full `os.environ` copy | account selection is whatever the parent env says (pitfall P4) |
| removed | `HAIKU_RESUME, HAIKU_SESSION_OUT, HAIKU_PERSIST, HAIKU_AUTOCOMPACT, HAIKU_TOOLS, HAIKU_APPEND_RULES, HAIKU_EXTRA_DIRS` | so the outer lane's settings do not leak into the sub-session |
| `HAIKU_MODEL` | profile `model` | |
| `HAIKU_EFFORT` | profile `effort`, default `high` | |
| `HAIKU_FALLBACK` | profile `fallback` or "" | |
| `HAIKU_LEAN` | `1` unless profile `lean` is false | lean = no CLAUDE.md, plug-ins, hooks, MCP; duet.json comment cites 33k -> 8.5k tokens |
| `HAIKU_SESSION_OUT` | `<call dir>/claude-session.json` | session id written by haiku-exec |
| `HAIKU_TOOLS` | `lean_tools.worker` or `.lead` (only if set) | six tools for the worker: `Read,Edit,Write,Bash,Grep,Glob`; lead `Read,Grep,Glob` |
| `HAIKU_AUTOCOMPACT` | profile `autocompact` or `off` | Claude Code auto-compact window |
| `HAIKU_PERSIST` | `1` when persisting (lead) or resuming | |
| `HAIKU_RESUME` | resume session id | |
| `HAIKU_LEDGER` | `<run_dir>/haiku-cost.jsonl` | haiku-exec's own cost ledger |
| `HAIKU_APPEND_RULES` | duet `rules` arg (empty in practice) | |
| `HAIKU_EXTRA_DIRS` | `:`-joined extra dirs (the outer folder) | |
| `DUET_LOG_DIR` | `<outer>/logs` | from `env_extra` (duet.py:160) |
| `QT_QPA_PLATFORM` | `offscreen` | from `env_extra` |

Stream parsing (`on_line`, adapters.py:196-226): the adapter reads haiku-exec's stdout as stream-JSON.
- Result event (`type == "result"`) gives `total_cost_usd`, `usage.output_tokens`, `session_id`, `modelUsage`.
- Assistant events carry `message.id`, `message.usage` (input, cache read, cache write, `cache_creation` 1-hour split).
  Requests are de-duplicated by message id (`seen`). Sub-agent events (`parent_tool_use_id`) are counted for usage but
  not for request caps.
- Output tokens: the streamed `output_tokens` are snapshots, so `claude_usage()` (adapters.py:136-165) rescales them to
  the result event's true output, per model, in proportion to the snapshot values.
- Each request is priced with `price_request()` (adapters.py:72-90) from `qwen/api-prices.json`, key
  `anthropic/<model>`, choosing the context tier by the whole prompt size (`input + cache_read + cache_write`).
  Haiku 5.5 is 5x above 100k (per the module docstring, adapters.py:8). The 1-hour cache write is priced at 2x input.

Limit and kill detection:
- Usage limit: a line matching `^haiku-exec: hit your usage limit.*$` (adapters.py:30) seen in the stream, or in the
  last 4000 chars of the log (adapters.py:240-241). Result `limit` is the line.
- Kills: context over `cap` (`"context N > cap M"`) and top-level request count over `max_requests`
  (`"request cap N reached"`) (adapters.py:222-225).
- Return code: a killed session returns `rc = 0` (adapters.py:243; pitfall P5).
- Transient: `rc` not 0 or 2, no kill, and the tail matches `overloaded|529|ECONNRESET|timed? ?out` (adapters.py:242).

Output: `out.md` (haiku-exec's `-o`); if absent, falls back to the result event's `result` text or the last three
assistant text blocks (adapters.py:233).

### 2b. opencode (OpenCode, DeepSeek Harness, MiniMax Code)

Launch (adapters.py:290): `python3 -c <_OPENCODE> <QWEN dir> <model> <cwd> <out.md> <resume-session-or-empty>`, prompt on
stdin. The embedded `_OPENCODE` script (adapters.py:249-273) imports `qwen/opencode_free.py` and calls
`o.run_model(model, cwd, prompt, out, None, session)`. Exit codes from the script: 103 for a provider refusal
(`RuntimeError`), `rc + 100` for transient (adapters.py:268-272).

Pre-checks in the script (adapters.py:259-267): for DeepSeek Harness models (`o.uses_dsh(model)`) it checks
`o.dsh_providers_awake()`, and a resumed session must be pinned to an awake provider (`DSH_PROVIDERS` map keyed by
session id). `DUET_DSH_PROVIDER` pins a provider via weights.

Environment (adapters.py:286-289): `env = os.environ` plus `env_extra`; `DUET_DSH_PROVIDER` is removed, then set from
profile `provider` if present. Read-only calls get a prefix `READ-ONLY ROLE: do not edit...` (adapters.py:281-283).

Usage parsing (adapters.py:293-324): two event shapes.
- OpenCode: `type == "step_finish"`, `part.tokens.{input, output, reasoning, cache.{read,write}}`, `part.cost`.
- DeepSeek Harness / MiniMax Code: `phase == "step_end"` or `type == "turn.completed"`, `usage.{inputTokens,
  cacheReadTokens, outputTokens}`, cost 0.

Cost after the run (adapters.py:328-335): sums `step_costs` from every `opencode-*-usage.json` in the call dir.
If `api_cost` is 0, it is set to that reported total. Session id from `opencode-session.json` (adapters.py:337-341).

Limit detection (adapters.py:343-353), only when `rc` is non-zero and the call was not killed: regex over the session
log and any `opencode-*.stderr` file for `insufficient_balance|coding_plan_exhausted|GoUsageLimitError|
FreeUsageLimitError|Provider usage limit:|OpenCode Go usage limit reached`. A match yields
`haiku-exec: hit your usage limit; <model> provider quota or cooldown; see <log>` (note: it deliberately reuses
the haiku-exec string so the fix loop treats it the same way).

Return code: `2` if limit, `0` if killed, `rc-100` if transient (adapters.py:354).

Ignored by this adapter: `tools`, `extra_dirs`, `persist`, `ledger` (not passed to the command). Pitfall P6.

### 2c. codex (Luna, Sol, Terra via luna-exec)

Launch (adapters.py:369-370): `python3 <LUNA_EXEC> -C <cwd> -o <out.md> --effort <effort, default max> [--read-only] -`,
prompt on stdin. `LUNA_EXEC` = `$DUET_LUNA_EXEC` or `$ZENE_PROG/tools/luna/luna-exec`. Model is passed by environment:
`LUNA_MODEL=<profile model>` (adapters.py:368). So Sol and Terra also go through `luna-exec` and rely on it honoring
`LUNA_MODEL` (**unverified**: luna-exec not read).

Usage: no per-request accounting. `Usage(requests=1, input=<sum of "tokens used" numbers in the log>)`
(adapters.py:374; the regex is `^tokens used\n([\d,]+)`, adapters.py:31). So `output`, `cache_*`, `peak_ctx` are 0
and `api_cost` is 0 (adapters.py:374, 378). BENCHMARK.md prices Luna at $0.0 per accepted unit, consistent with this.

Limit detection (adapters.py:375-377): `usage limit|hit your limit|rate limit` (case-insensitive) in the last 3000
chars of the log, and `rc != 0`. Returns the fixed string `haiku-exec: hit your usage limit (Luna)`. Pitfall P3.

Ignored: `cap`, `max_requests`, `tools`, `extra_dirs`, `persist`, `resume`. A codex profile's `context_cap`/`max_requests`
are never enforced. Pitfall P6.

### Run directory layout

Created by `Duet.__init__` (duet.py:128-138) and `call()` (duet.py:147-192).

```
<outer>/duet/<YYYYmmdd-HHMMSS>/          run_dir  (outer = dir of the -o file, or the cwd for `exec`)
    plan.json                            the lead's plan reply (duet.py:233)
    calls.jsonl                          one record per model call (section 1)
    haiku-cost.jsonl                     haiku-exec's own ledger (HAIKU_LEDGER), claude calls only
    summary.json                         duet_summary (written last)
    01-lead-plan/                        one dir per call, NN = call number, role = lead-plan | worker | lead-review
        prompt.md                        the full prompt sent (after prompt_context.stamp is NOT in this file: written before)
        out.md                           the reply (-o file); codex/opencode write this too
        session.log                      every stdout line of the child (stream-JSON for claude)
        claude-session.json              claude: session id (HAIKU_SESSION_OUT)
        opencode-session.json            opencode: session id
        opencode-*-usage.json, *.stderr  opencode harness files, read for cost and limit detection
    02-worker/ ...
    NN-lead-review-retry/ ...            retries get their own dir
<outer>/logs/                            DUET_LOG_DIR (duet.py:137): the quiet-run logs, shared by all runs in that outer dir
<outer>/                                  the -o final report (written only on a normal end)
```

Note the `logs/` folder is `<outer>/logs`, not `<run_dir>/logs` whenever `extra_dirs` is non-empty, which it always
is in `cmd_run`/`cmd_exec` (duet.py:137, 401, 388).

### Command surface

- `duet.py run -C TREE --brief FILE|- -o FINAL [--pairing NAME | --lead P --worker P] [--run-dir DIR] [--resume-lead ID] [--add-dir DIR]...`
- `duet.py exec -C TREE -o FINAL -s SANDBOX PROMPT|-` with `HAIKU_MODEL=duet:<pairing>` (haiku-exec's interface, so the
  fix loop's lanes call it unchanged). Honors `HAIKU_RESUME` and `HAIKU_SESSION_OUT`. Writes
  `{"session","model":"duet:<label>","continued","account"}` to the session file, with `account` from `HAIKU_ACCOUNT`
  defaulting to `personal` (duet.py:341-347).
- `duet.py list` and `duet.py report [--since YYYY-MM-DD] [--json]` (duet.py:406-458). The report prints a markdown
  table per pairing: runs, reports, limits, errors, minutes/run, API $/run, lead and worker read/write tokens per run,
  worker peak ctx, worker requests over cap, workers stopped.

### Profile and pairing resolution (duet.py:60-82)

`profile(cfg, name)`: a key in `models` wins. Otherwise the regex `(claude|opencode|codex):([^@]+)(?:@(\w+))?` builds an
ad hoc profile; any ad hoc profile whose model contains `haiku` gets `context_cap=100000, autocompact=100000`
(duet.py:67-68).

`pairing(cfg, name, lead, worker)`: `NAME` with `+` is `LEAD+WORKER` (both profiles resolved as above). A bare name
is a key in `pairings`. `--lead` and `--worker` override either side.

---

## 3. duet.json schema

Read live by duet.py (`DUET_CONFIG` env overrides the path, duet.py:44). Top-level keys: `_note` (prose only), `models`,
`pairings`, `limits`, `lean_tools`. Also present in `duet/`: `duet-phase0.json` and `duet/eval/` (**unverified**).

### models: name -> profile

| Field | Type | Read by | Meaning |
|---|---|---|---|
| `adapter` | `claude` \| `opencode` \| `codex` | duet.py:131; adapters.py:386 | which harness |
| `model` | string | all | the model id passed to the harness. Forms: `claude-*`, `opencode/...`, `opencode-go/...`, `gpt-6-luna`, `gpt-6.1-sol`, `gpt-6.1-terra` |
| `effort` | string | claude: `HAIKU_EFFORT` (default `high`); codex: `--effort` (default `max`) | |
| `context_cap` | int | duet.py:156, 173; adapters | kill a session whose one request's prompt is over this many tokens |
| `autocompact` | int | claude: `HAIKU_AUTOCOMPACT` | Claude Code auto-compact window; `off` if absent |
| `max_requests` | int | duet.py:157, 246 | per-session request cap; overrides `limits` |
| `provider` | string | opencode: `DUET_DSH_PROVIDER` | pin a DeepSeek Harness route, e.g. `opencode-go` |
| `fallback` | string | claude: `HAIKU_FALLBACK` | not used in duet.json today (read by adapters.py:179) |
| `lean` | bool | claude: `HAIKU_LEAN` (default true) | not used in duet.json today |

Examples in the file:

```json
"haiku-high":    {"adapter": "claude", "model": "claude-haiku-5-5", "effort": "high", "context_cap": 100000, "autocompact": 100000},
"deepseek-flash":{"adapter": "opencode", "model": "opencode-go/deepseek-v4.1-flash", "max_requests": 90, "provider": "opencode-go"},
"deepseek-free": {"adapter": "opencode", "model": "opencode/deepseek-v4.1-flash-free", "context_cap": 190000},
"luna-max":      {"adapter": "codex", "model": "gpt-6-luna", "effort": "max"},
"opus-medium":   {"adapter": "claude", "model": "claude-opus-5-5", "effort": "medium"}
```

The 12 profiles present: `opus-medium`, `opus-high`, `sonnet-high`, `haiku-high`, `haiku-max`, `deepseek-flash`,
`deepseek-free`, `luna-max`, `luna-high`, `sol-medium`, `fable-low` (`claude-fable-5-2`), `terra-high` (codex,
`gpt-6.1-terra`).

Note: the `_note` says the worker is killed on a `context_cap` breach. That is true for the claude and opencode
adapters. The codex adapter never enforces it (section 2c).

### pairings: name -> {lead, worker, why?}

| Field | Type | Meaning |
|---|---|---|
| `lead` | model name | must be a key of `models` (or an ad hoc spec) |
| `worker` | model name | same |
| `why` | string, optional | owner's rationale; shown by `duet.py list` (duet.py:414) |

```json
"opus-haiku": {"lead": "opus-medium", "worker": "haiku-high",
               "why": "Fusion default: Opus plans and reviews, Haiku edits, builds and tests in short fresh packets"}
```

14 pairings are defined. The 7 lanes running per DUET-MATRIX.md (qwen/DUET-MATRIX.md:7-16) use `opus-haiku`,
`opus-deepseek`, `deepseek-haiku`, `sonnet-deepseek`, `sonnet-haiku`, `opus-high-deepseek`, `opus-terra`. The matrix
doc refers to an `opus-xhigh` tier name that is served by `opus-high` (qwen/DUET-MATRIX.md:3); there is no xhigh
profile in duet.json.

### limits

```json
"limits": {"max_cycles": 12, "max_packets_per_plan": 6, "worker_max_requests": 60, "lead_max_requests": 60,
           "review_diff_chars": 30000, "handoff_chars": 4000, "json_retries": 1}
```

### lean_tools

```json
"lean_tools": {"worker": "Read,Edit,Write,Bash,Grep,Glob", "lead": "Read,Grep,Glob"}
```

Only the claude adapter uses these (as `HAIKU_TOOLS`, adapters.py:182-183). Opencode and codex ignore them.

---

## 4. Cost and ledger accounting

Three numbers exist per request and they are not the same thing:

1. **`api_cost`** (dollars). Claude: computed per request from `qwen/api-prices.json` (adapters.py:72-90, 163). OpenCode:
   harness `cost`, or the sum of `step_costs` files. Codex: 0 (adapters.py:374).
   `price_request` returns 0.0 silently for a model id not present in the price table (adapters.py:82-84).
2. **`reported_cost`** (dollars). Claude: `total_cost_usd` from the result event, cumulative over a resumed session.
   Duet subtracts the previous cumulative value for resumed lead calls (duet.py:168-170). Opencode: the sum of
   harness `step_costs`.
3. **Plan usage** (percent of a window). Not computed in duet. It is read by the status dashboard from `USAGE.json`,
   `CLAUDE-USAGE.<account>.json`, the OpenCode Go and Codex state, and DSH usage (section 5).

Ledger path: `DUET_LEDGER` env or `~/.local/share/zene-bunny-fix/duet-runs.jsonl` (duet.py:47). Append-only, one
`duet_summary` per run. 206 lines at the time of reading. Written by `summarise()` (duet.py:311-313).

Accounting bugs and facts visible in code:
- `totals()` sums `input, output, cache_read, cache_write` per role. Codex contributes only `input` (section 2c).
- `api_cost` for a Luna-only pairing is 0 by construction, so "$/accepted" for Luna is not a cost (BENCHMARK.md shows
  Luna `$/accepted = 0.0`). Plan-usage cost is the only comparison for Luna (BENCHMARK.md column "Plan $/accepted").
- The lead's cumulative resumed cost is corrected by subtraction (duet.py:168-170), but only for claude. The OpenCode
  lead has no cumulative figure.
- `cmd_report` aggregates from the ledger only. Eval runs are excluded from the status dashboard by path
  (`"/qwen/runs/" not in run_dir`, status:~line 845), so the two readers disagree about which rows count.
- Benchmark: `qwen/benchmark.py` reads `summary` lines with `"type": "duet_summary"` (benchmark.py:57-59) and puts each
  duet pairing into the features table under the model name `duet:<pairing>` (benchmark.py:401-403). The status
  dashboard reads the same `duet:` keys from `BENCHMARK.json` (status: `duet_status`, around line 862).

---

## 5. Status dashboard (`status/zene_status.py`)

One file, 1756 lines, PySide6 window (`window()` at line 1661; imports at 1662-1664) plus `--text` (the `__main__`
block at the end of the file). Every 15 s it calls `collect()` (line 309) and redraws (`timer.start(15000)`, line 1747). Read-only:
the docstring says it "never starts, stops or changes anything" (line 8-9). Only `text()` (line 895) and `page()` (line
1007) render. The `text()` and `page()` renderers share the same section order by design (comment at status:769). Known difference:
`text()` omits Benchmarks and Plan value, which only `page()` shows.

### Data sources (every input, from `collect()` and helpers)

| Source | Read by | Used for |
|---|---|---|
| `qwen/fix.pid`, `qwen/qa.pid` + `/proc/<pid>/cmdline` | `alive()` (line 48) | fix loop / QA loop UP or DOWN |
| `qwen/STOP-FIX` | collect (line 313) | "draining for a restart" |
| `qwen/LUNA-CAP` | collect (314) | "Luna slots" |
| `qwen/OPENCODE-GO-HOLD` | collect (356) | "OpenCode Go on hold" |
| `qwen/FIX-BASE` | collect (357), train_lines (972) | fix base name |
| `qwen/TRAIN-VERSIONS.json`, `qwen/TRAIN-BACKUP-STATUS.json`, `qwen/logs/merge-train.log` | `train_lines()` (line 968) | release line, GitHub backup, last merge-train line |
| `qwen/ORCH-STATUS.json` | collect (320) | hand-written `notes` (Milestones "note:" lines) |
| `qwen/MILESTONES.json` | `milestones()` (line 772) | checklists; `READY` when all items done |
| `qwen/state/*.json`, `qwen/runs/`, `qwen/qa/done`, `qa/pending`, `rework`, `parked`, `BUG-ESCALATIONS.json`, `ESCALATIONS.json`, `BUG-RANK.json`, `REJECTIONS.jsonl`, `CLAUDE-LANES.jsonl`, `merge/MERGE-EXCLUDE.txt` | drill-down and counts (lines 1348-1403) | unit and lane state |
| `qwen/LANES.json` + `qwen/state/*.json` | collect (328-347) | Work-in-progress lane list, holds |
| `qwen/CLAUDE-LIMIT-UNTIL`, `qwen/CLAUDE-BRAKE-UNTIL[.<acct>]`, `qwen/CLAUDE-USAGE.<acct>.json`, `qwen/CLAUDE-ACCOUNT-LIMITS.json` | `active_account_flag()` (line 680), `claude_account_rows()` (692) | per-account usage flags and cap |
| `qwen/USAGE.json` | collect (350) | Claude personal snapshot, `claude_accounts`, `opencode_go` |
| `qwen/PLANS.json` | page (line 1156) | "Plan value" rows |
| `qwen/DSH-USAGE.jsonl` | `opendesign_value()` (464), `opendesign_rows()` (430) | OpenDesign spend and tokens |
| `~/.local/share/zene-bunny-fix/dsh/home/provider-limits.json` | `opendesign_rows()` (442) | 5-hour and week limit state |
| `~/.local/share/codex-banked-reset/state.json` | collect (355) | Luna (Codex) weekly remaining, banked resets |
| `qwen/FEATURE-LADDER-STATUS.json`, `TASK-PREPARATION-STATUS.json`, `TASK-RANKING-STATUS.json`, `TRAIN-CI-STATUS.json` | collect (351-354), `pipeline_notes()` (796) | feature tiers, task prep, Clef ranking, hosted train CI |
| `qwen/MODEL-SCHEDULE.json`, `qwen/OPENCODE-FREE.json`, module `opencode_free.off_schedule` | collect (369-374) | "Schedule <model>" paused or allowed |
| `qwen/FEATURE-QUEUE.jsonl`, `qwen/CLAUDE-QUEUE.jsonl` | collect (360-361), `queue_line()` (815) | queue counts by tier |
| `qwen/ACCEPTED.tsv`, `qwen/FEATURES-ACCEPTED.tsv` | collect (362-363) | all-time accepted counts |
| `qwen/WORKFLOW-STATUS.json` | collect (365) | "On the current train" delivered counts |
| `qwen/logs/fix.log`, `qwen/logs/qa.log` (last 14 lines each) | `tail_events()` (line 56) | Recent events (14 newest) |
| `qwen/logs/clef-retriage.log`, `qwen/logs/feature-scope.log` (last line) | `last_line()` (262) | Background jobs |
| `research/reviews/feature-briefs/Q050-*.md` in PROG | collect (377) | count of scoped briefs |
| `plans/queue-050.jsonl`, `research/reviews/luna-new-triage/TRIAGED-PASSES`, `<PROG>/zene-cachyos` git log since `FIX-BASE` | `progress()` (181-252) | bug/feature done, left, 24 h rate, ETA |
| `qwen/state/*-port.json` | `progress()` | port counts |
| `qwen/BENCHMARK.json` | collect (380-395), `duet_status()` (862) | benchmark tables; `duet:` rows |
| `qwen/benchmark.py` (imported and reloaded) | collect (383-388) | which models are "active" for bugs and features |
| `qwen/runs/*/duet/*` (run dirs, calls.jsonl, summary.json) | `duet_status()` (832-840) | live duets |
| `qwen/duet-runs.jsonl` (`DUET_LEDGER`, line 825) | `duet_status()` (842-860) | finished duet totals per pairing |
| `/proc/meminfo`, `/proc/stat`, `/proc/<pid>/stat`, `/proc/uptime`, `/proc/<pid>/cwd`, and `/proc/<pid>/environ` (only for DeepSeek sessions, to read the provider) | `machine()` (574-660), `processes()`, `dsh_provider()` (71) | RAM, CPU, build detection, sessions |
| `nvidia-smi` (two queries) | `_gpu()` (543) | GPU row, optional |
| CPU temperature (sensors) | `_cpu_temp()` (564) | temperature row, optional |
| `ps -eo pid=,ppid=,etimes=,args=` | `processes()` (91-157) | Agent sessions table |

Also: `qwen/BENCHMARK.md` is **not** read by the dashboard. The dashboard reads `BENCHMARK.json`. The `.md` is a
generated report (generated by `benchmark.py`, first line of BENCHMARK.md).

### Panels (in display order, matching `text()` lines 895-965)

1. **Header.** Updated time, refresh interval, and the "All bugs & features" link to the unit list (`zs:list`).
   `text()` prints "Zene work status - <time>" and `Train: <train_state>`.
2. **Milestones.** One block per milestone from `MILESTONES.json`: name, READY or not ready, `count of len(items) done`,
   and per item `[x]` or `[ ]` with its label and an optional linked unit and status. Then `note:` lines from
   `ORCH-STATUS.json`.
3. **Pipeline.** Fix loop UP or DOWN (`(draining for a restart)`), QA loop UP or DOWN, Luna slots (`LUNA-CAP`). Then
   train lines (section above), `pipeline_notes` (feature categories with ready counts, feature ladder totals, feature
   tiers, task preparation, Clef ranking, hosted train CI), `OpenCode Go on hold`, and per-model schedule lines.
4. **Work in progress.**
   - Lane list: per enabled lane, name, model and effort (from the held record for difficulty-ladder lanes),
     account (`current (next: assigned)` when a hold changes it), tiers, state (`disabled`, `holds <cluster> (<outcome>,
     round N)`, `waits until the personal account reaches its usage limit` for work-account lanes, or `free / building`).
     Source: `lane_state()` (line 880).
   - **Duet lines** (section below).
   - Claude accounts: per account, `five-hour cap N%`, `usage limit until ...`, `N% five-hour brake until ...`,
     usage updated or stale, and the assigned lanes. Source: `claude_account_rows()`.
   - Agent sessions: count, then per session `who` (Claude, Luna, Sol, OpenCode, DeepSeek, MiniMax), `role`, `item`,
     `detail` (model and effort, or harness), and minutes. Source: `processes()`.
   - Queues: `QA pending N · reworks N · OpenCode features N · Claude feature queue N (tier counts)`.
5. **Progress.**
   - Bugs and Features: percent bar, done and left, last 24 h rate, ETA (`fmt_eta`). Features add goals parked as donation
     goals. Source: `progress()`.
   - Last 24 h: fixes accepted, confirmed already fixed, features accepted, sent back, parked (`verdicts_24h()`,
     line 159).
   - All time: `fix verdicts` and `features` totals.
   - On the current train: source fixes, test improvements, features, claim closures, held issues (`WORKFLOW-STATUS.json`
     `delivered`).
6. **Resources.**
   - Plan quotas: one bar per row from `usage_rows()` (line 747): each Claude account's `week` and `5 h` percent with the
     reset time and the account status; OpenCode Go windows; OpenDesign 5 h and week; Luna (Codex) week with banked resets.
   - Machine (HTML: "averaged over the last N s"): RAM, CPU and load bars from `machine_rows()` (660), build list (kind,
     place, target, by, cores, compilers, minutes), and "busiest other programs" (top 5 by cores). Source: `machine()`
     (574), which samples `/proc` twice.
   - Plan value (HTML only): per plan from `PLANS.json`: tokens per 1 %, full week tokens, API value, multiple. Plus an
     OpenDesign row from `opendesign_value()`.
7. **Background jobs.** Clef re-triage last line; scoping briefs count and last line.
8. **Recent events.** 14 newest lines from fix and QA logs, sorted by time, 150 characters each.
9. **Benchmarks** (HTML only). Models in use with at least 3 decided, bugs and features tables from `BENCHMARK.json`
   (sorted by difficulty-weighted success), with the duet rows in the features table.
10. **Drill-down views** (HTML only). `zs:list` (filterable list of every unit: kind, status, troubled, search text,
    sort by activity, rounds, rejections; 400 per page, `list_page()` line 1527) and `zs:unit/<id>` (per-unit timeline,
    `unit_page()` line 1572). Read-only.

### Duet lines in the dashboard (`duet_status`, `duet_lines`)

Live: for each `qwen/runs/<unit>/duet/<stamp>` with no `summary.json` and modified within 3 h (status:~line 835):
`Duet running <unit>: <phase> · <N> packets · $<cost> so far · <minutes> min`. Phase = the newest numbered call dir
name without its number, with ` (done)` appended when the number of dirs equals the number of `calls.jsonl` lines
(status:~line 855). Packets = worker calls. Cost = sum of `api_cost` in `calls.jsonl`. Minutes from the first call dir.

Finished: per pairing from the ledger: `Duet <pairing>: N runs (R reports, L limits, E errors) · Luna A/D accepted
· $X/run API-priced · worker peak Nk ctx`. Luna accepted and decided come from `BENCHMARK.json` key `duet:<pairing>`
(`all.successes` and `all.decided`). A pairing that only appears in the benchmark shows `no Luna verdict yet` or the
Luna line with zero runs.

### Agent-session classification (`processes`, lines 91-157)

- Codex: a process whose args contain `codex exec ` and either start with `node ` or contain `/bin/codex exec `.
  Who = `Sol` if args contain `gpt-6.1-sol`, else `Luna` (line ~117). Role from path or ancestry: train repair, task prep,
  diagnosis, integration, bug hunt, fix (ancestor `qwenfix.py fix`), lane review (`run-reviews`), else other.
- Claude: args contain ` -p --model claude-` and not `jail.py`. Role `feature` if the item starts with `Q050-`.
- OpenCode: args contain `opencode run` and `--model`. Item from `--dir`.
- DeepSeek: args `node ... dsh --profile headless`. Detail includes the provider from `dsh_provider(pid)`, which reads
  `/proc/<pid>/environ`.
- MiniMax: the process name `minimax-code` with parent `opencode_free.py run`.

The item name comes from `item_of(cwd)` (line 80), which maps a worktree path to a unit id.

---

## 6. Pitfalls visible in code

- **P1. A signal ends the run with no summary.** `execute()` installs SIGTERM and SIGINT handlers that raise
  `SystemExit(128+signum)` (duet.py:322-327). `SystemExit` is not an `Exception`, so the `except Exception` at
  duet.py:338 does not catch it, and `summarise()` (duet.py:348) is skipped. The run leaves `calls.jsonl` but no
  `summary.json` and no ledger line. The dashboard treats such a folder as live until its mtime is 3 h old
  (status ~line 835). The `lead_session` session file is also skipped (duet.py:341 runs only after the try block, but
  that block is not reached either, so `session_out` is not written).
- **P2. A usage limit during lead-final loses the report.** `LimitHit` raised inside `d.run()` (duet.py:274-279) skips
  `Path(out).write_text(text)` (duet.py:334). The run ends `usage-limit` with the work done and committed but no `-o`
  file.
- **P3. Codex limit regex has false positives.** `usage limit|hit your limit|rate limit` over the last 3000 chars
  (adapters.py:376), when `rc != 0`. A worker whose build output ends with a "rate limit" string (e.g. a test named
  for rate limiting, or a dependency warning) is classified as a usage limit. That stops the fix loop as a limit, not as
  a failure. Conversely, a real limit with a different wording is not caught.
- **P4. Account env is inherited, not chosen.** `env = dict(os.environ)` (adapters.py:174). Duet never sets an account
  for the claude adapter. Whatever account haiku-exec uses comes from the parent environment (**unverified**: haiku-exec
  not read). But `execute()` writes `"account": os.environ.get("HAIKU_ACCOUNT", "personal")` into the session file
  (duet.py:345), so the recorded account can be a default that the child did not use.
- **P5. A killed claude session returns rc 0.** `Result(rc=0 if killed and rc != 2 else rc)` (adapters.py:243). Callers
  that branch on `rc` treat a context-cap or request-cap stop as success. Only `killed` tells them apart. The worker
  path does check `wres.killed` (duet.py:247-251), so the packet is still reported as partial to the lead.
- **P6. Ignored profile fields.** `context_cap`, `max_requests`, `tools`, `extra_dirs`, and `persist` are accepted in
  the signatures of `run_opencode` and `run_codex` but not enforced there (adapters.py:276-279, 362-365). A DeepSeek
  profile with `max_requests` is enforced (adapters.py:322); a codex profile is not. Opencode and codex calls never get
  the lean tool list.
- **P7. Transient regex is broad.** `timed? ?out` (adapters.py:242) matches any "timeout" text in the tail. The retry
  (duet.py:163-166) re-runs the whole call after 60 s. For a worker this means a second run on a possibly half-committed
  tree. The retry is not idempotent-checked.
- **P8. Price table gaps are silent.** `price_request` returns 0.0 for unknown models (adapters.py:82-84). Profiles
  `fable-low` (`claude-fable-5-2`) and `sonnet-high` (`claude-sonnet-5-5`) may be absent from `api-prices.json`
  (**unverified**). If so their `api_cost` is 0 and the dashboard shows a cheap run.
- **P9. `cycles` is not `calls`.** `cycles` is incremented per worker packet (duet.py:242); `calls` counts every model
  call, including reviews, retries and lead-final (duet.py:184). Do not compare them as if equal.
- **P10. The live "(done)" label means only that the last call finished.** It is shown when calls.jsonl has as many
  lines as there are call dirs (status ~line 855). The run may still be writing `summary.json` and the final report.
- **P11. Sol/Terra shown as Luna.** Only `gpt-6.1-sol` in the process args is labelled Sol (status ~line 117). Terra
  codex sessions and any `codex exec` without the model in args are labelled Luna. Whether args carry the model is
  **unverified** (LUNA_MODEL is an env var, not an arg, adapters.py:368).
- **P12. The `logs/` folder is shared.** `DUET_LOG_DIR` is `<outer>/logs` (duet.py:137, 160), where outer is the folder of
  the `-o` file. Every duet run from the same lane writes its quiet-run logs there, and the names collide unless
  quiet-run adds a unique prefix (**unverified**: quiet-run not read).
- **P13. Read-only enforcement for opencode is a prompt, not a sandbox.** `run_opencode` prepends `READ-ONLY ROLE`
  (adapters.py:281-283), and the lead is never given write tools, but no jail is applied (contrast haiku-exec's
  `read-only` sandbox, adapters.py:193). Opencode review calls can therefore edit files if the model disobeys.
- **P14. Lead writes are detected only after the fact.** `call()` compares HEAD and `git status` before and after a
  lead call (duet.py:154, 177-180) and keeps the change with a warning. Nothing reverts it.
- **P15. Dashboard reads live files that are not atomic.** `jload` and `jrows` swallow errors (status:34-46). A
  half-written JSON shows as missing data, not an error. The window catches exceptions in `refresh()` and shows
  `status error` (status, `refresh()` in `window()`).

---

## 7. Rust requirements

### 7a. The Adapter trait

Each harness becomes one implementation. The three current adapters map as described in section 2.

```rust
/// One model session: fresh, or resumed from a session id.
pub trait Adapter: Send + Sync {
    /// "claude" | "opencode" | "codex"
    fn id(&self) -> &'static str;

    /// Start a fresh session. `req` carries prompt, cwd, out path, log path, write flag,
    /// the per-profile caps, the tool list, extra read/write dirs, and the env overrides.
    fn launch(&self, req: &CallRequest, cancel: &CancelToken) -> Result<RunHandle, AdapterError>;

    /// Continue a lead session. Adapters that are not resumable return AdapterError::NotResumable.
    fn resume(&self, session: &SessionId, req: &CallRequest, cancel: &CancelToken)
        -> Result<RunHandle, AdapterError>;

    /// Called for every stdout line. Updates the running Usage, returns a StopReason to end the session
    /// (context cap, request cap), or None. Replaces the on_line closures in adapters.py.
    fn on_line(&self, line: &str, state: &mut StreamState) -> Option<StopReason>;

    /// Parse the usage-limit condition from the finished log tail and exit status.
    /// Each adapter owns its regex; see P3 for why this must be per adapter and tested.
    fn detect_limit(&self, log_tail: &str, rc: i32, killed: Option<&StopReason>) -> Option<LimitHit>;

    /// SIGTERM the process group, wait 20 s, SIGKILL. Idempotent.
    fn cancel(&self, handle: &RunHandle);

    /// Final accounting from the finished run dir (result event, harness usage files, token lines).
    fn finish(&self, run_dir: &Path, state: StreamState) -> CallRecord;
}

pub struct CallRequest {
    pub model: String,
    pub effort: Option<String>,
    pub prompt: String,                 // stdin, after prompt_context stamping
    pub cwd: PathBuf,
    pub out: PathBuf,                   // <call>/out.md
    pub log: PathBuf,                   // <call>/session.log
    pub write: bool,                    // false = read-only sandbox
    pub caps: Caps,                     // context_cap, max_requests, autocompact
    pub tools: Option<String>,          // claude only, from lean_tools
    pub extra_dirs: Vec<PathBuf>,       // claude only (HAIKU_EXTRA_DIRS)
    pub env: BTreeMap<String, String>,  // explicit overrides, not an inherited copy (see P4)
}

pub enum StopReason { ContextCap { got: u64, cap: u64 }, RequestCap { cap: u32 }, External }
pub enum LimitHit { Line(String), Provider { model: String, log: PathBuf } }
```

Requirements the trait must meet, from the pitfalls:
- Explicit env, not an inherited copy (P4). The child env is built from an allowlist.
- `on_line` must be pure over `StreamState`, so it can be unit-tested with recorded logs (the Python has no tests for this).
- `detect_limit` must return a typed value for each adapter, and each adapter's regex must have fixtures including the
  false-positive cases (P3, P7).
- A killed session returns `Killed(StopReason)`, not `Ok` (P5). Make rc and killed one enum.
- Codex: enforce `context_cap` and `max_requests` in the trait, or refuse such a profile at config load (P6).

### 7b. Pairing config in TOML

Replace duet.json with `duet.toml`. Same names and semantics, plus explicit validation (every pairing side must
resolve, `adapter` must be one of three, `effort` is adapter-specific). Proposed shape:

```toml
[limits]
max_cycles = 12
max_packets_per_plan = 6
worker_max_requests = 60
lead_max_requests = 60
review_diff_chars = 30000
handoff_chars = 4000
json_retries = 1

[lean_tools]
worker = ["Read", "Edit", "Write", "Bash", "Grep", "Glob"]
lead = ["Read", "Grep", "Glob"]

[models.haiku-high]
adapter = "claude"
model = "claude-haiku-5-5"
effort = "high"
context_cap = 100000
autocompact = 100000

[models.deepseek-flash]
adapter = "opencode"
model = "opencode-go/deepseek-v4.1-flash"
max_requests = 90
provider = "opencode-go"

[models.luna-max]
adapter = "codex"
model = "gpt-6-luna"
effort = "max"

[pairings.opus-haiku]
lead = "opus-medium"
worker = "haiku-high"
why = "Fusion default: Opus plans and reviews, Haiku edits, builds and tests in short fresh packets"
```

Keep the ad hoc `adapter:model@effort` form for the CLI only, and keep the rule that a haiku model gets a 100000
context cap by default (duet.py:67-68), written out explicitly in config rather than hidden in code.

### 7c. Status view: ratatui and axum over the same state store

The dispatcher and the view share one state store. The Python today shares files, which causes P15. Proposal:

- **Store**: one SQLite database in WAL mode, written only by the dispatcher. Tables (sketch):
  `duet_runs(run_id PK, pairing, lead, worker, outcome, reason, cycles, calls, minutes, api_cost, at, run_dir, summary_json)`,
  `duet_calls(run_id, n, role, profile, adapter, model, rc, minutes, killed, limit, session, usage_json, dir)`,
  `lanes(name PK, enabled, account, model, effort, tiers_json, state, holds_json)`,
  `usage_snapshots(account, window, percent, resets_at, checked_at)`,
  `events(at, source, line)` (replaces the log tails), and `status_snapshot(at, json)` written every N seconds.
  The Python `*.json` and `*.jsonl` remain the import sources during migration.
- **Atomicity**: the dispatcher writes a row or a snapshot in one transaction. The view never sees a half-written file
  (fixes P15).
- **View reads only**: open the DB read-only. No writes, no process control (matches the current contract, status:8-9).

**ratatui TUI** (`zene-status --tui`): the same sections as `text()`, in the same order, as fixed panels:
Milestones, Pipeline, Work in progress (lanes, duets, Claude accounts, sessions, queues), Progress, Resources (quota
bars, machine), Background jobs, Recent events. Duet rows show phase, packets, cost, minutes for live runs and
runs, reports, limits, errors and Luna accepted/decided per pairing. Refresh every 15 s from `status_snapshot`.

**axum web view** (`zene-status --serve 127.0.0.1:PORT`): `GET /api/status` returns the snapshot JSON (one struct, serde);
`GET /` serves a static page that polls `/api/status` every 15 s; `GET /api/duets/{run_id}` and
`GET /api/units?status=&q=&page=` for the drill-down views. Bind to loopback only.

The snapshot struct is the single contract. `text()` and `page()` today each re-derive the same data; in Rust, one
`StatusSnapshot` struct is rendered by both the TUI and the web view.

---

## 8. Not verified (read-only scope)

- `tools/haiku/haiku-exec`, `tools/luna/luna-exec`: the child CLIs. Their account selection, `LUNA_MODEL` handling,
  the `-o` and session file formats, and the exact limit-line text were **not read**. Claims about them above come only
  from the call sites.
- `qwen/opencode_free.py` (`run_model`, `uses_dsh`, `dsh_providers_awake`, `DSH_PROVIDERS`), `qwen/prompt_context.py`,
  `qwen/api-prices.json`, `qwen/quiet-run`, `qwen/benchmark.py` internals, `duet/test_duet.py`, `duet/duet-phase0.json`,
  `duet/eval/`. Not read; only their call sites are described.
- `status/zene_status.py` sections not read line by line: `machine()` internals (574-660), `opendesign_rows()` (430-462),
  `progress()` (181-252), `list_page`/`unit_page` (1527-1660), and the HTML `page()` body beyond its section headings.
  Their data sources are taken from grep of file paths, not from full reads.
- Runtime values (ledger contents, current BENCHMARK figures, lane states) are a snapshot at read time and were
  only sampled (ledger: 206 lines; last record `opus-haiku`, outcome report, cycles 5, api_cost 1.1969).
- `WORKFLOW-STATUS.json` and `BENCHMARK.md` were read only at the head (60 lines each), as scoped.
- No secrets or tokens were read. `DSH` provider state was read only by path and by its shape in code.
