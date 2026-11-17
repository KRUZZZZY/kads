# 03. Accounts, quotas and model routing (as-built)

Scope: the quota, account, schedule and capacity logic of the bug-fix pipeline as it runs today, read from
`~/.local/share/zene-bunny-fix/qwen/` (abbreviated `QWEN/` below). Live values are a snapshot taken 2026-11-16
about 16:53 local from the state files; they are evidence of behaviour, not configuration to keep.
Credentials are never described beyond their location and the mechanism that reads them. No file in `QWEN/` was modified.

Files read in full or in range: `claude_accounts.py` (360 lines), `usage_monitor.py` (258), `reset_reserve.py` (131),
`reset_reserve_enforce.py` (105), `autoscale.py` (143), `adaptive.py` (69), `opencode_free.py` (897), `luna_pace.py`,
plus the knob and state files listed in section 6. Call sites were checked in `qwenfix.py`, `lanes.py`,
`feature_scope.py`. Not read: `sb-config.yaml` and any key or token store (by rule). `terra_priority.py` and
`duet/` were only referenced, not read; statements about them are marked unverified.

---

## 1. Account model

### 1.1 Accounts

- Two Claude accounts are used by name: `personal` and `work`. Account names are validated against
  `[a-z0-9][a-z0-9_-]{0,31}` (`claude_accounts.py:29`).
- `personal` is the default account everywhere (`claude_accounts.py:31`, `account_for` defaults in lines 42, 47).
- `work` is a second Claude login made through the `ccam` profile tool. Its profile is found by name in
  `~/.config/ccam/config.toml` (`claude_accounts.py:33-35`); the profile's `dir` key, or
  `~/.local/share/ccam/profiles/<name>` when `dir` is absent, is the config directory (`claude_accounts.py:35`).
  The config file is not read by this spec.
- Any other account name is accepted by `directory()` only if a matching `ccam` profile exists. A missing profile
  raises `StopIteration` (`claude_accounts.py:34`), which `available()` converts to "not available" (line 359).

### 1.2 How credentials and config dirs are selected (mechanism only)

- `environment(account, env)` (`claude_accounts.py:196-201`) copies the process environment, removes the auth
  variables in `AUTH_ENV` (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`,
  `ANTHROPIC_BASE_URL`, `ANTHROPIC_CUSTOM_HEADERS`, `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`; lines 24-25), then
  sets `CLAUDE_CONFIG_DIR` to the account's directory and `HAIKU_ACCOUNT` to the account name. The child Claude CLI
  therefore uses the OAuth login stored in that config dir.
- The usage reader reads the access token from `<account dir>/.credentials.json` (`claude_accounts.py:205`).
  `usage_monitor.py:59` does the same for personal (`~/.claude/.credentials.json`). Tokens are never logged; the
  monitor records only the account name on failure (`usage_monitor.py:191-192`).
- Identity guard: a non-personal account is usable only if its `.claude.json` `oauthAccount.accountUuid` exists and
  differs from the personal one (`claude_accounts.py:354-357`). This blocks a duplicate profile from being counted
  as an independent limit.

### 1.3 Account choice: `account_for`, `pin_selected`, `select_available`

`account_for(lane, job)` (`claude_accounts.py:38-47`), first match wins:

1. Job resumes a Claude session: that session's saved `resume.account`, default `personal` (line 42).
2. Job already has `claude_account` set: that value (line 43-44).
3. Job is a lane rework (`job.lane` present) with `round > 1` and no saved session: `personal` (line 45-46).
4. The lane's `account` key, default `personal` (line 47).

`pin_selected(lane, job, path)` (`claude_accounts.py:50-54`) stamps `job.claude_account` once, unless the job
already has a Claude resume or a stamp. It writes `personal` when the rework file has a `lane` key, otherwise the
lane's `account`. **Consequence:** a rework of a `work`-lane unit is pinned to `personal` (see pitfall P5).

`select_available(lane, job, paused, urgent)` (`claude_accounts.py:57-77`):

- Returns the account if `available(account, ...)` passes.
- Otherwise, only if the account is `personal` and `available('work', ...)` passes, it fails over (section 1.4).
- Returns `None` in every other case.

### 1.4 Personal-to-work failover and its stickiness

- Trigger: a job whose account is `personal` finds personal unavailable and work available (`claude_accounts.py:63`).
- Effects on the job (`claude_accounts.py:65-76`):
  - append `{from, to, at, reason}` to `job.account_failovers`;
  - if the job had a Claude resume, move it to `account_failovers[-1].previous_resume` and delete `job.resume`
    (so the work session starts fresh);
  - set `job.claude_account = 'work'`, `job.reserve_resume_dirty = True`;
  - append a handoff paragraph to `job.notes` (same issue, round and checkout; preserve edits and commits).
- Stickiness: one-way. After the switch `account_for` returns `work` for that job (rule 2 above). The code never
  rotates back, and `select_available` returns `None` for a `work` job whose work account is unavailable. The comment
  at line 61-62 says this is deliberate: "Never rotate back or reset a task's shared counters and budgets."
- Other route to `work`: `LANES.json` `work_after_personal_limit`. When true, `claude_lanes()` removes all `work`
  lanes unless personal is currently limited (`qwenfix.py:855-859`, `personal_claude_limited()` at 861-865). The
  current `LANES.json` has `"work_after_personal_limit": false` (so this gate is inactive). Lane-level accounts are
  set per lane in `LANES.json`; personal and work lanes are both defined there.

---

## 2. Quota model

### 2.1 Windows tracked

| Window | Source (where measured) | Stored in | Used for | Live value 2026-11-16 ~16:51 |
|---|---|---|---|---|
| Claude five-hour, per account | OAuth usage endpoint `https://api.anthropic.com/api/oauth/usage` (`claude_accounts.py:204-213`, `usage_monitor.py:58-62`); or CLI `rate_limit_event` in session logs (`claude_accounts.py:109-130`); or a tiny Haiku probe (`claude_accounts.py:147-187`) | `CLAUDE-USAGE.<acct>.json`, `CLAUDE-USAGE-CACHE.<acct>.json` | brake (`BRAKE`) and hard limit (`LIMIT`) | personal 6%, work 6% |
| Claude seven-day, per account | same | same | hard limit only (`LIMIT`, `_apply_usage` line 318); `usage_monitor` notifies at 80/90/95/100 (`usage_monitor.py:37,153-178`) | personal 58% (endpoint), work 58% |
| OpenCode Go rolling | `GET https://opencode.ai/zen/go/v1/usage` with the opencode CLI key (`usage_monitor.py:53-55`) | `USAGE.json` | rests priced Go models while status != "ok" | 0%, status ok, resets 21:37Z |
| OpenCode Go weekly | same | same | same | 1%, resets 2026-11-23 00:00Z |
| OpenCode Go monthly | same | same | same | 2%, resets 2026-12-15 14:04Z |
| OpenDesign (DeepSeek route) | 402 `insufficient_balance` / `coding_plan_exhausted` replies with `reset_at` in a DSH run (`opencode_free.py:534-547`) | `dsh/home/provider-limits.json` (outside `QWEN/`) and `provider-rest.json` | rests that provider until `reset_at` | not in the snapshot (unverified) |
| Codex / Luna weekly | banked-reset watcher state `~/.local/share/codex-banked-reset/state.json` `last_usage.weekly_remaining_percent` (`usage_monitor.py:197-199`) | `LUNA-PACE.json`, `usage-history.jsonl` | Luna pacing (section 5); 50% sweep stop (`usage_monitor.py:38,201-205`) | used 39% |
| Codex banked-reset reserve | `RESET-RESERVE-STATE.json` rows keyed `provider/account/window` (`reset_reserve.py:62-66`) | `RESET-RESERVE-STATE.json` | 96% reserve (section 2.5) | codex weekly 39%, inactive |

Stored snapshots are JSON with `checked_at` (epoch seconds), `usage`, and `five_hour_brake_percent`
(`_apply_usage` line 329). `usage_monitor` also appends every run to `usage-history.jsonl` (`usage_monitor.py:36,252-253`).

### 2.2 Claude measurement path, cache and retry

`read_usage(account, get_json)` (`claude_accounts.py:216-252`), under a per-account `flock` on
`CLAUDE-USAGE-CACHE.<acct>.lock`:

- Fresh cache (`age < USAGE_POLL_SECONDS = 300`) is returned (line 228-229).
- If `retry_at` is in the future: return the cache if it is at most `USAGE_MAX_AGE_SECONDS = 600` old, otherwise raise (230-233).
- On HTTP 429: store `retry_at = now + max(300, Retry-After)` and return the cache if it is at most 600 s old (237-249).
- Cached readings keep their original `checked_at`. The code comment says "never turn a cached reading into a fresh one" (line 217).

`refresh(account, ...)` (`claude_accounts.py:300-312`) is called only for accounts other than personal
(`usage_monitor.py:186-190`). On any read error it falls back to `observe_recent_sessions(account)` (last 24 run
records, `claude_accounts.py:133-144`) and then to `probe_usage(account)`. Personal raises instead (line 304-305).

`probe_usage` (`claude_accounts.py:147-187`) runs `claude -p` with `--model claude-haiku-5-5`, `--max-turns 1`, no
tools, no MCP, and a 60 s timeout. It is rate-limited to one call per 300 s per account (line 161). It consumes a
small amount of the account's quota (unverified in size).

### 2.3 Flags: BRAKE, LIMIT, INFRA and their UNTIL files

Flag files live in `QWEN/`, named `CLAUDE-<KIND>-UNTIL` for personal and `CLAUDE-<KIND>-UNTIL.<acct>` for others
(`claude_accounts.py:190-193`). Each holds a naive local timestamp, `datetime.isoformat`.

| Kind | Set by | Meaning | Blocks |
|---|---|---|---|
| `BRAKE` | `_apply_usage` when five-hour % >= brake (`claude_accounts.py:317`); personal brake in `usage_monitor.py:160-171` (writes the shared `CLAUDE-BRAKE-UNTIL`, not a per-account file) | soft: no new session, unless urgent | non-urgent starts only (`claude_accounts.py:342`) |
| `LIMIT` | `_apply_usage` when five-hour or seven-day >= 100 (`claude_accounts.py:317-318`); `observe_usage` (via session logs); `note_luna_limit` on a "hit your usage limit" log line (`qwenfix.py:155-184`); `reset_reserve.sync_limits` (`reset_reserve.py:86-109`) | hard limit | every start, urgent included (`claude_accounts.py:340-341`) |
| `INFRA` | `qwenfix.py:1848`: 15 min after an infrastructure-paused rework | short infra pause, per account | every start (`claude_accounts.py:338-339`) |

Other control files used by the same gate (not part of the account flags): `CLAUDE-LIMIT-UNTIL` is the personal
LIMIT, and `qwenfix.py:739` defines `CLAUDE_LIMIT` and `CLAUDE_BRAKE` constants. A grep of `QWEN/*.py` found no
other use of those two constants (unverified beyond the files I searched); the gating goes through
`claude_accounts.available`.

`_apply_usage` writes a flag only when the new `until` is later than the one already on disk (line 327), and it
never deletes a flag (pitfall P1). The only deletion paths are `paused_until_in`, which removes an expired file
(`qwenfix.py:187-194`), and the reserve's own owned limits (`reset_reserve.py:104-109`).

### 2.4 Staleness rules

- Work account: `available()` requires `CLAUDE-USAGE.work.json` `checked_at` within 900 s, otherwise it is not
  available (`claude_accounts.py:345-347`). Failing closed.
- Personal account: no freshness check and no reading of the usage file in `available()` (the block at lines
  344-357 runs only when `account != "personal"`). Personal is gated by flags only.
- `usage_monitor` runs every 10 minutes (`usage_monitor.py:4`), so the 900 s work check passes only while the
  timer keeps running.
- The OpenCode Go status is read every run; the rest is set to the plan reset (`usage_monitor.py:101-115`).
- The Codex reserve re-reads its observation each time; a stale or missing reset makes the row keep its previous
  state (`reset_reserve.py:27-30`).

### 2.5 Banked-reset reserve (`reset_reserve.py`, `reset_reserve_enforce.py`)

Purpose: when a provider's weekly/five-hour window is near the cutoff and a banked reset is queued, stop new work
and cancel running work so the banked reset can be used on schedule. No credit is consumed here (module docstring).

`decide(used, reset_at, queued, credits, previous, now)` (`reset_reserve.py:24-40`):

- `CUTOFF = 96` (percent), `HORIZON = 24 h` (line 16-17).
- `eligible` = queued is True, credits > 0, and reset is within 24 h (line 31).
- `active` = (previously active and not renewed) or (eligible and used >= 96) (line 35).
- `renewed` = previously active and `reset_at` moved later and `used < 96` (line 34). Only a newer reset clears a tripped gate;
  a lower percentage alone does not.
- While active, the stored `reset_at` is kept (line 37).

Storage: `RESET-RESERVE-STATE.json`, under the lock `RESET-RESERVE.lock` (`reset_reserve.py:43-59`). `publish()`
(line 62) is the only writer; its callers are outside this slice (unverified).

Effect on starts: `paused(provider, account)` is consulted by
`claude_accounts.available` (`claude_accounts.py:334`), `opencode_free.ready`/`run`/`dsh_pick_provider`
(`opencode_free.py:122,786,400-406`), and `qwenfix.personal_claude_limited` (`qwenfix.py:864`).

Effect on running work: `sync_limits` (`reset_reserve.py:86-109`) writes the reserve's wait time into the matching
LIMIT file (`LUNA-LIMIT-UNTIL` for codex; `CLAUDE-LIMIT-UNTIL` or `.work` for Claude). It writes only if no
unfamiliar file exists, and it records `owned_limit` so it removes only its own file later.

`reset_reserve_enforce.enforce` (`reset_reserve_enforce.py:72-101`), called from a periodic process outside this slice (unverified):

- Scans `/proc`. Candidate processes must sit in a `zene-*.service` or `zene-*.scope` cgroup (lines 24, 19-38).
- Identifies the provider from argv and the env labels `HAIKU_ACCOUNT` / `ZENE_DSH_PROVIDER` only (`command_provider`,
  `reset_reserve.py:112-125`). `codex exec`, `claude`, `dsh headless`, and `opencode run --model p/x` are matched.
- Signals only if the provider is paused for that account. Revalidates birth time and provider before each signal (`send`, lines 55-69).
- Escalation by time since first signal: SIGINT first, SIGTERM after 10 s, SIGKILL after 30 s (line 89).
- Writes a "ZENE POLICY GUARD" line into the process's log (fd 2) if that log is under `QWEN/` (`marker`, lines 41-52).
- Keeps a bounded audit in `RESET-RESERVE-SIGNALS.json` (last 1000 rows, no argv, line 99-100).

`managed_codex` (`reset_reserve.py:128-131`) is defined but not called from `reset_reserve_enforce.py`.

### 2.6 OpenCode Go plan limits and HOLD

`usage_monitor.main` (`usage_monitor.py:98-125`):

- If any Go window status is not "ok", every priced Go model rests until the latest `resetsAt` plus 60 s
  (`opencode_free.rest`, line 113). Free `-free` models are not priced Go models (`priced_go_models`, line 70-72) and keep running.
- If a model can also be served by another DSH provider (OpenDesign), only the `opencode-go` provider rests
  (lines 107-111, `dsh_rest_provider_until`).
- `OPENCODE-GO-HOLD` (absent now): while present, all priced Go models rest for 1800 s on every run, except the
  feature-eval models listed in `FEATURE-EVAL.json` with `hold_exempt` (lines 138-149). The hold also polls models.dev for a
  DeepSeek V4.1 Flash 1017 entry (lines 75-84, 126-137); it only notifies, it does not lift the hold.

### 2.7 Luna (Codex) weekly, sweep stop and pace

- `usage_monitor.py:197-205`: at 50% Codex weekly use (`LUNA_SWEEP_STOP`), it writes a STOP file into the
  zene-studio-program `research/reviews/luna-patrol/` directory (one time) and notifies.
- The pace (section 5) is computed on the same reading (`usage_monitor.py:208-212`).
- Luna's live caps come from `LUNA-CAP` (section 6) and `LUNA-PACE.json` (section 5).

---

## 3. Model and provider routing

### 3.1 Free and priced catalogue (`opencode_free.py`)

- `ALLOWED` (lines 29-34) is the allowlist of Zen `opencode/*` ids the loop may ever run. It is larger than the active set.
- `PAID_PLAN` (lines 38-39) is the set of priced ids that skip the zero-cost catalogue check. It includes
  `opencode-go/deepseek-v4.1-flash`, `opencode-go/beam-free`, and others.
- `OPENCODE-FREE.json` `models` is the active set. Live: `longcat-2.5-free`, `opencode-go/deepseek-v4.1-flash`,
  `deepseek-v4.1-flash-free`, `crouton-alpha-free`.
- `catalog()` (lines 103-116) runs `opencode models ... --refresh` and checks the live Zen list. Results are
  cached for 3600 s in `opencode-free-catalog.json` (line 105). A model is eligible (`eligible`, lines 73-82) only
  if: id in `ALLOWED`, providerID `opencode`, status `active`, `capabilities.toolcall` true, zero input, output and
  cache cost. Models in `PAID_PLAN` skip this check (`run`, line 786).
- `parse_catalog` (lines 85-100) parses non-JSON CLI output and drops anything unverifiable.

### 3.2 MULTI-SESSION slots and kind split

- `MULTI-SESSION.json` maps a model id to concurrent slots (`sessions`, `opencode_free.py:234-239`, default 1).
  Live: `opencode-go/deepseek-v4.1-flash` 4, `opencode-go/beam-free` 5, `crouton-alpha-free` 2, `longcat-2.5-free` 2.
- `kind_sessions` splits a model's slots between `feature` (the first n) and `bug` (the rest) (`slot_range`,
  `opencode_free.py:242-253`). **Live file sets `feature: 0` for all four models**, so under the current file
  a feature job gets no OpenCode-free slot, and bug jobs get all of them (pitfall P13).
- A DeepSeek model with Terra exclusive active gets only bug slots, and none for features (`slot_range`, lines 247-248;
  `terra_priority.exclusive()` is not read here, unverified). `test_terra_priority.py:244-251` asserts the split behaviour.
- `claim(model, kind)` (lines 256-269) takes the first free slot lock. Lock files are `<slug>.lock` for slot 0 and
  `<slug>.<n>.lock` for others, under `opencode-locks/`. Locks are non-blocking `flock`.
- `workers()` (lines 272-280) = min(config `workers`, slots across usable models, `MAX_WORKERS = 12`). Zen free
  models count as one slot together (the shared free channel).

### 3.3 The shared free channel

- `FREE_CHANNEL` (line 211): all Zen models whose id has no `/` and ends in `-free` share one lock, so only one runs at a time
  and they rotate (`is_zen_free`, lines 219-224; `claim_free_channel`, line 227).
- Exceptions: `UNSHARED_ZEN = {pulse-alpha-free, crouton-alpha-free}` (line 216) skip the channel. `longcat-2.5-free` is not
  Zen-free when it is routed through MiniMax Code (lines 222-223).

### 3.4 How a provider or model is marked "resting"

Four mechanisms. All return `cooling(model) == True` or drop the provider from the awake pool.

1. **Per-model cooldown file** `opencode-locks/<slug>.cooldown` holding an epoch. `rest(model, seconds)` keeps the later
   of the existing and new time (`opencode_free.py:184-192`). Defaults: `COOLDOWN = 900` for transient errors
   (`run`, line 848); `LIMITED_REST = 1800` for stalls (lines 651, 761, 528); 3600 for a paid cap (line 506, 735).
2. **Silence watchdog**: no first event for 240 s (`FIRST_EVENT_S`), or a later quiet period of 1500 s (`QUIET_S`).
   The session is killed and the model rests for 1800 s (lines 45-46, 464-470, 759-761). The comment says this is "treated as rate-limited".
3. **Schedule window**: `off_schedule(model)` (lines 141-172) returns the blocked window if now is inside it or starts
   within `lead_minutes`. `cooling()` returns True for it (line 176). This only prevents new starts; running sessions continue.
4. **Provider rest** (DSH only): `PROVIDER_REST` holds an epoch per provider (`dsh_rest_provider`, lines 376-385;
   `dsh_rest_provider_until`, lines 388-392). A transient failure rests the provider for 900 s if another provider is
   awake (lines 549-550). A plan-exhausted reply rests the provider until the reply's `reset_at` (lines 534-545). If no
   provider is left awake, the model itself rests until the first wake time (lines 544-545).
5. **Global OpenCode pause** `opencode-free-state.json` `paused_until` (`ready()`, line 122; `run()`, lines 778-779):
   - +3600 s when a non-paid model reports nonzero cost (`run_model`, lines 734-738). This blocks ALL OpenCode models (pitfall P9).
   - +600 s when the catalogue cannot be verified (line 783).
   - +3600 s when no verified zero-cost model is allowed (lines 788-790).
   - Live state: `paused_until` is already in the past; last error `CalledProcessError`.

`run()` (lines 775-853) tries the ordered models (rotated by `next_index`, then `--prefer`, minus `--exclude`). A
transient failure with an unchanged worktree moves on to the next model. A rework resumes its own implementing
model's session if that model is free; otherwise it waits (lines 798-824). Exit code 75 means "stays queued".

### 3.5 Schedule: MODEL-SCHEDULE.json

- `lead_minutes`: 45 (live).
- `models.<id>.tz` (UTC) and `blocked` windows `{days, from, to}`. Live entries: `opencode-go/deepseek-v4.1-flash`,
  `opencode-go/deepseek-v4-pro`, `opencode/deepseek-v4.1-flash`, all blocked Mon-Fri 01:00-04:00 and 06:00-10:00 UTC.
- A window may cross midnight. `_days` parses `Mon-Fri` ranges and comma lists (lines 129-138).
- `opencode_free.deepseek_peak()` (lines 410-412) uses the same peak hours to double the accounted cost
  (`step_cost`, lines 415-422). It does not change admission on its own; admission uses `MODEL-SCHEDULE.json`.

### 3.6 `bugs_past_hold` and `terra_models`

- Both are lists in `OPENCODE-FREE.json`. Live: `["longcat-2.5-free", "crouton-alpha-free"]` in each.
- `bugs_past_hold`: read by `qwenfix.py:761-763`. These models take bug slots while `BUGS-HOLD` holds every other fixer
  (documented at `qwenfix.py:2201`).
- `terra_models`: read by `terra_priority.py:146` (not read here). Semantics unverified beyond the name.

### 3.7 Harness routing

`run_model(model, ...)` (`opencode_free.py:659-666`) chooses the harness, in order:

- `MCODE-HARNESS.json` `models` (live: `opencode/longcat-2.5-free`) runs through MiniMax Code (`run_model_mcode`, lines 569-656).
- `DSH-HARNESS.json` `models` (live: `opencode-go/deepseek-v4.1-flash`, providers `opencode-go` weight 1 and `opendesign` weight 1)
  runs through DeepSeek Harness (`run_model_dsh`, lines 425-553). Each new session picks a provider by weight among awake,
  unpaused providers (`dsh_pick_provider`, lines 395-407). A resumed session stays on its provider.
- Otherwise `opencode run` (lines 669-767).

A resume id is dropped when it belongs to another harness (`session-` for DSH, `mvs_` for MCODE, line 664-668).

### 3.8 Claude tiers and lanes (summary only)

`LANES.json` (not read in full) holds `lanes[]` with `name`, `account`, `enabled`, `model` (`claude-opus-5-5`,
`claude-haiku-5-5`, `duet:<pairing>`, ...), and `max_concurrent` (live 5). `claude_lanes()` (`qwenfix.py:855-859`)
returns enabled lanes with a model. Per-lane account decides the `account` a job pins to (section 1.3).

---

## 4. Autoscale (`autoscale.py`, `AUTOSCALE.json`, `AUTOSCALE-STATUS.json`)

### 4.1 Memory

- `available_ram_gb()` reads `MemAvailable` from `/proc/meminfo` (`autoscale.py:56-61`). If it cannot be read, it returns
  infinity, so every cap is then unlimited (pitfall P12).
- `ram_floor(k)` (lines 82-86) is `ram_floor_gb` (live 6.0), or `ram_floor_gaming_gb` (live 12.0) while
  `gamemoded -s` reports "is active". That check is cached for 30 s (`gaming()`, lines 64-79).
- `ram_starts(need_gb, k)` (lines 89-93) = `floor((MemAvailable - floor) / max(need_gb, 0.1))`, minimum 0.

Per-session needs (`AUTOSCALE.json`): `ram_haiku_gb` 2.5, `ram_free_model_gb` 2.5, `ram_luna_gb` 1.5, `ram_claude_gb` 3.0
(used for lanes at `qwenfix.py:2277`; the others at `qwenfix.py:2151-2152, 3195`).

### 4.2 Backlog and fixer caps

- `fixer_factor(pending)` (lines 115-124): 1.0; 0.5 when `pending >= backlog_slow` (12); 0.0 when `pending >= backlog_hold` (24).
- `scale(cap, factor)` (lines 127-131): 0 if factor or cap is 0; otherwise `max(1, floor(cap * factor))`.
- `qwenfix.py:2147-2157` applies the factor to each fixer capacity, and only when the factor is below 1.

### 4.3 Reviewer counts

- Haiku reviewers (`haiku_reviewers`, lines 96-103): `ceil(max(0, pending - luna_slots) / haiku_review_per_backlog)`,
  clamped to `[haiku_review_min, haiku_review_max]` (live 0..3, per 3). Then also capped by `ram_starts(ram_haiku_gb)` (`qwenfix.py:3195`).
- Luna reviewers (`luna_reviewers`, lines 106-112): `ceil(backlog / luna_review_per_backlog)`, clamped to
  `[min(luna_review_min, cap), cap]`, where `cap = min(luna_cap("qa"), QA_WORKERS)` (`qwenfix.py:3190-3191`). Live
  `luna_review_per_backlog` is 1 (the file's `note` says 2; the file value is what the code reads).

### 4.4 Status output

`report(loop, decision)` (lines 134-143) writes `AUTOSCALE-STATUS.json` keyed `fix` or `qa`, with `at`,
`ram_available_gb`, and the decision (`caps`, `running`, `factor`, `backlog`, `haiku_target`, `haiku_ok`, ...).
Writes are atomic per key only by temp-rename; two loops can race on the read-modify-write (unverified impact).

---

## 5. Luna pacing (`luna_pace.py`, `LUNA-PACE.json`, `LUNA-CAP`)

Inputs: Codex weekly `used` (percent) and `weekly_resets_at`, from `usage_monitor.py:197-212`; history from
`usage-history.jsonl` (last 200 rows, `step`, line 84ff).

Formulas (`luna_pace.py` constants lines 30-36; `decide` lines 61-82):

- `hours_left = max(0.5, (reset - now) / 3600)`.
- `budget = max(0, 100 - RESERVE - used) / hours_left` with `RESERVE = 5.0`.
- `burn` = rise of `luna_weekly_used` over the last `BURN_WINDOW_H = 2.0` hours, measured after the last drop
  (a weekly reset), or None if less than one hour of rows exists (`burn_rate`, lines 39-50).
- Level up by one when `burn > budget * 1.2` and at least 30 min since the last change; level down by one when
  `burn < budget * 0.7` and at least 60 min since the last change. `MAX_LEVEL = 4`.
- `used >= 95` forces level 4 (line 66).

Level effects (`decide` lines 77-82):

| Level | Scope (`scope`) | fix_factor | qa_max |
|---|---|---|---|
| 0 | on | 1.0, or **0.0 if DeepSeek is available** | none |
| 1 | off (feature/bug scoping paused) | same rule as level 0 | none |
| 2 | off | 0.5, or 0.0 if DeepSeek is available | none |
| 3 | off | 0.0 | none |
| 4 | off | 0.0 | 1 (ignored if `LUNA-QA-UNPACED` exists) |

`FIX_ONLY_WHEN_OTHERS_OUT = True` (line 35): Luna fixers are zero while DeepSeek has a provider with quota
(`deepseek_available`, lines 53-58: OpenCode Go not rested, or OpenDesign not exhausted).

Consumers: `luna_cap()` (`qwenfix.py:75-88`) lowers the ceiling from `LUNA-CAP` through `luna_pace.cap`
(lines 121-132). `feature_scope.py:232-234` skips scoping when `scoping_allowed()` is false.

Off switch: `LUNA-PACE-OFF` (file present is the switch; `step` deletes `LUNA-PACE.json` when it exists, lines 84-89).
Staleness: readers ignore a pace older than `STALE_S = 3600` (lines 36, 112-118), so with the monitor stopped the caps revert to the ceiling.

Owner files: `LUNA-CAP` ("fix=N qa=N", the ceiling); `LUNA-QA-UNPACED` (reviewers only, see section 6); `LUNA-FIX-URGENT-ONLY`
(a Luna fix slot takes only urgent bugs, per its own text); `PATROL-HOLD` (present; the patrol's own control, not read here).

Live snapshot: `level 4`, `why steady`, `used 39`, `hours_left 149.0`, `budget 0.38 %/h`, `burn 1.09 %/h`,
`fix_factor 0.0`, `qa_max 1` (not applied because `LUNA-QA-UNPACED` exists), `others_available true`.

---

## 6. Knob table

| File | Key | Meaning | Live example |
|---|---|---|---|
| `CLAUDE-ACCOUNT-LIMITS.json` | `accounts.<acct>.five_hour_brake_percent` | five-hour soft brake for non-urgent starts; 100 = off | work 40, personal 100 |
| same | `accounts.<acct>.protected_work_periods[]` | dated override windows `{start, end, five_hour_brake_percent, allow_full_window_ending_at_end}` (the window ending at `end` may use 100%) | work: one period, 2026-11-10 09:00-17:00 UTC (expired) |
| `CLAUDE-USAGE.<acct>.json` | `checked_at`, `usage`, `five_hour_brake_percent` | last stored reading and the brake in force | personal 100 (09:59), work 40 (16:51) |
| `CLAUDE-USAGE-CACHE.<acct>.json` | `checked_at`, `usage` | endpoint cache; `retry_at` (when present) gates 429 back-off | work 16:51 |
| `CLAUDE-USAGE-PROBE.<acct>.json` | `at`, `status` | probe rate limit (300 s) | not in snapshot |
| `CLAUDE-{LIMIT,BRAKE,INFRA}-UNTIL[.<acct>]` | file content | block until this naive local time | personal LIMIT `2026-11-19T03:00:00` |
| `LUNA-LIMIT-UNTIL` | file content | Codex/Luna limit or reserve wait | absent |
| `OPENCODE-GO-HOLD` | file presence | rest all priced Go models, renewed each run | absent |
| `USAGE.json` | `opencode_go.*`, `claude.*`, `claude_accounts.*`, `claude_step`, `luna_weekly_used`, `luna_pace` | monitor output (the last run) | 16:51 |
| `usage-history.jsonl` | one row per monitor run | feed for burn rate | append-only |
| `RESET-RESERVE-STATE.json` | `providers["provider/account/window"]` | active, eligible, used_percent, reset_at, observed_reset_at | codex weekly inactive |
| `RESET-RESERVE-SIGNALS.json` | pid keyed history | audit of cancelled processes | bounded 1000 |
| `MULTI-SESSION.json` | `"<model id>": n` | concurrent slots | deepseek 4, beam-free 5, crouton 2, longcat 2 |
| same | `kind_sessions.<model>.feature` | first n slots for features | all 0 |
| `MODEL-SCHEDULE.json` | `lead_minutes` | block starts this long before a window | 45 |
| same | `models.<id>.tz`, `blocked[].days/from/to` | blocked start windows | DeepSeek Mon-Fri 01-04, 06-10 UTC |
| `OPENCODE-FREE.json` | `enabled` | master switch for free OpenCode | true |
| same | `workers` | max concurrent free sessions (capped at 12) | 12 |
| same | `models` | active model ids | 4 ids |
| same | `bugs_past_hold`, `terra_models` | models allowed on bugs during BUGS-HOLD; Terra models | longcat, crouton |
| `DSH-HARNESS.json` | `models`, `providers.<name>` (weight) | routed through DeepSeek Harness; provider weights | opencode-go 1, opendesign 1 |
| `MCODE-HARNESS.json` | `models` | routed through MiniMax Code | `opencode/longcat-2.5-free` |
| `AUTOSCALE.json` | `enabled` | autoscale on/off | true |
| same | `haiku_review_min`, `haiku_review_max`, `haiku_review_per_backlog` | Haiku reviewer count rule | 0, 3, 3 |
| same | `luna_review_min`, `luna_review_per_backlog` | Luna reviewer count rule | 1, 1 |
| same | `backlog_slow`, `backlog_hold` | fixer factor thresholds | 12, 24 |
| same | `ram_floor_gb`, `ram_floor_gaming_gb` | free RAM left (normal, GameMode) | 6.0, 12.0 |
| same | `ram_haiku_gb`, `ram_free_model_gb`, `ram_luna_gb`, `ram_claude_gb` | RAM per new session | 2.5, 2.5, 1.5, 3.0 |
| `AUTOSCALE-STATUS.json` | `qa`, `fix` | last decision per loop (output) | fix: caps luna 0, opencode 5 |
| `LUNA-CAP` | `fix=N qa=N` | owner ceiling for Luna sessions | `fix=0 qa=3` |
| `LUNA-PACE.json` | `level`, `fix_factor`, `qa_max`, `scope`, `at`, ... | pace (output) | level 4 |
| `LUNA-PACE-OFF` | presence | disables pacing (also deletes LUNA-PACE.json) | absent |
| `LUNA-QA-UNPACED` | presence | reviewers ignore `qa_max` | present |
| `LUNA-FIX-URGENT-ONLY` | presence | Luna fixers take urgent bugs only | present |
| `OPENCODE-FREE.json` | (`_note`, `authorized`, `_longcat_authorization`) | history strings, not read by code | skip |
| `opencode-free-state.json` | `paused_until`, `next_index`, `last_error` | global OpenCode pause and rotation | expired pause |
| `~/.local/share/strata-monitor/tuning.json` (outside `QWEN/`) | `thinking_budget`, `build_jobs`, `session_jobs`, `max_rounds`, `evidence_level`, `lesson_categories`, `prefer_verified` | validated tuning, not a quota (`adaptive.py:5-8, 28-29`) | not read |
| `LIGHT-ENGINE` | `luna` or `haiku` | selects the RAM need and the reserve provider for light work (`qwenfix.py:2152`, `luna_paused_until`) | `luna` |

Hard-coded constants that act as knobs (not in JSON): `claude_accounts.USAGE_POLL_SECONDS=300`, `USAGE_MAX_AGE_SECONDS=600`
(lines 22-23); `usage_monitor` `CLAUDE_STEPS=(80,90,95,100)`, `LUNA_SWEEP_STOP=50`, `CLAUDE_5H_BRAKE` from env default 40
(lines 37-45); `reset_reserve` `CUTOFF=96`, `HORIZON=24h` (16-17); `opencode_free` `COOLDOWN=900`, `LIMITED_REST=1800`,
`FIRST_EVENT_S=240`, `QUIET_S=1500`, `MAX_WORKERS=12`, `PAID_SESSION_CAP_USD=3.0` (lines 40-47); `luna_pace` `RESERVE=5`,
`BURN_WINDOW_H=2`, `UP=1.2`, `DOWN=0.7`, `STALE_S=3600` (lines 30-36).

---

## 7. Pitfalls visible in code (and in the live files)

- **P1. Stale personal LIMIT blocks personal indefinitely (observed).** `_apply_usage` only raises or writes a flag
  (`claude_accounts.py:315-330`); no code path clears a LIMIT before its time. Live: `CLAUDE-LIMIT-UNTIL` holds
  `2026-11-19T03:00:00`, written from a session-log observation at 09:59 (`CLAUDE-USAGE.personal.json`). The same
  file's endpoint reading at 16:51 (`USAGE.json` `claude_accounts.personal`) is seven-day 58%, resetting 2026-11-17 23:59.
  Personal `available()` never reads the endpoint (lines 333-360), so personal stays blocked. Its jobs fail over to
  work (section 1.4). The reason for the discrepancy is unverified.
- **P2. Personal is fail-open on freshness.** Only the work account has a 900 s freshness check (`claude_accounts.py:345-347`).
  Personal's usage file is written only by session-log observation, and `usage_monitor` never writes a personal LIMIT
  from the endpoint's 100% (`usage_monitor.py:150-178` notifies only). A personal account that hits 100% weekly is caught only
  when a session log reports it.
- **P3. Personal and work share the LIMIT/BRAKE naming.** Both are `CLAUDE-*-UNTIL[.work]`, so the two accounts are
  independent files, but the reserve's `sync_limits` writes into the same namespace (`reset_reserve.py:78-83`). A
  reserve for personal and a `LIMIT` from a log both write `CLAUDE-LIMIT-UNTIL` and merge by "later time wins".
- **P4. Urgent bypass is partial.** `urgent=True` skips the BRAKE flag and the five-hour % check (`claude_accounts.py:342,351`),
  but not LIMIT, INFRA, the reserve, the freshness check, or the identity check (`qwenfix.py:2254` passes `urgent=True`).
  Urgent work on a `work` account is still stopped by a stale or missing usage file.
- **P5. Reworks are pinned to personal even when their lane is `work`.** `pin_selected` (`claude_accounts.py:50-54`) uses
  `personal` whenever the rework file has a `lane` key. `account_for` does the same for `round > 1` (line 45-46).
- **P6. Failover is one-way and drops the session.** `select_available` moves a personal job to work and deletes its
  Claude resume (`claude_accounts.py:68-69`). The work session starts fresh even if personal recovers the next minute.
- **P7. A flag set for one account is seen by another only through `select_available`.** `personal` LIMIT makes personal
  jobs fail over to work, so a personal limit does spill onto the work account by design. `personal_claude_limited()`
  (`qwenfix.py:861-865`) also gates `work_after_personal_limit`, which is currently false.
- **P8. Personal probe-less usage.** `usage_monitor.claude_usage()` calls the endpoint for personal every 10 min with no
  429 back-off (`usage_monitor.py:58-62`). The monitor's `claude_accounts.read_usage` back-off (lines 236-249) is not used for personal.
  A 429 is recorded only as `claude_error`.
- **P9. One non-paid model's cost reading pauses every OpenCode model for an hour** (`opencode_free.py:734-738`), because the
  pause is written to the shared state file read by `ready()` (line 122). Same for the catalogue error (line 783).
- **P10. Luna pace is fail-open after an hour.** `current()` ignores a pace older than 3600 s (`luna_pace.py:112-118`).
  If the monitor's timer stops, Luna reverts to `LUNA-CAP`. Live `LUNA-CAP` is `fix=0`, so fixers stay at zero, but `qa` returns to 3.
- **P11. Luna fix_factor ignores level while DeepSeek is available.** `luna_pace.py:79` returns 0.0 at levels 0-2 when
  `others_available`, so the "halve at level 2" step is unreachable while DeepSeek has quota.
- **P12. Autoscale defaults differ from the live file.** `autoscale.py:24-46` defaults are `ram_floor_gb 4.0`,
  `ram_haiku_gb 7.0`, `luna_review_per_backlog 2`, etc. The live `AUTOSCALE.json` overrides them (6.0, 2.5, 1). If the
  file is missing, the code silently uses the defaults. Also, `available_ram_gb()` returns infinity when `/proc/meminfo`
  is unreadable (`autoscale.py:56-61`), which removes every RAM cap.
- **P13. Feature jobs get no OpenCode-free slot under the live `MULTI-SESSION.json`.** `kind_sessions` sets `feature: 0` for all
  four models (`opencode_free.py:249-253`), so `claim(model, 'feature')` returns None. Bug jobs get every slot.
  `test_terra_priority.py:244-251` covers the split but not this combination.
- **P14. Schedule blocks starts only.** A DeepSeek window does not stop a session that is already running (`opencode_free.py:176`
  is checked before `claim`, not during a run). Cost-doubling uses the same hours (`deepseek_peak`), so accounting and
  admission can drift if either list changes.
- **P15. Work's protected period is dated and expired.** `protected_work_periods` (2026-11-10) no longer applies. Text in
  `usage_monitor.py:39` still cites an expiry of Oct 22 (stale wording only).
- **P16. Probe spends quota.** `probe_usage` sends a real request to Haiku once per 300 s per account when the endpoint and
  session evidence fail (`claude_accounts.py:147-187`). The probe is only run for non-personal accounts today (`refresh`).
- **P17. Reserve enforcement matches by env label.** `command_provider` uses `HAIKU_ACCOUNT` (default `personal`) from the
  child environment (`reset_reserve.py:118`). A `claude` process started without that label is treated as personal.
- **P18. Shared mutable JSON without a lock on several paths.** `write()` and `save_json` use temp-and-rename but many
  read-modify-write sequences (`AUTOSCALE-STATUS.json`, `USAGE.json`, `opencode-free-state.json`) take no lock (`autoscale.report`,
  `opencode_free.write(STATE, {**state...})`). Lost updates are possible; impact unverified.
- **P19. Schedule and cost constants repeat.** The DeepSeek peak hours appear in `MODEL-SCHEDULE.json` and in
  `opencode_free.deepseek_peak()` (line 412), and the price table `GO_PRICES` (line 338) is code only.

---

## 8. Rust requirements

### 8.1 Replace these files

Replace (behaviour, not file names): `claude_accounts.py`, `usage_monitor.py`, `reset_reserve.py`,
`reset_reserve_enforce.py`, `autoscale.py`, `adaptive.py` (tuning only, move out), `opencode_free.py`, `luna_pace.py`,
and the knob files `CLAUDE-ACCOUNT-LIMITS.json`, `MULTI-SESSION.json`, `MODEL-SCHEDULE.json`, `OPENCODE-FREE.json`,
`AUTOSCALE.json`, `LUNA-CAP`, `LUNA-PACE.json`, `DSH-HARNESS.json`, `MCODE-HARNESS.json`, `USAGE.json`, and the flag
and cache files (`CLAUDE-*-UNTIL*`, `CLAUDE-USAGE*.json`, `OPENCODE-GO-HOLD`, `LUNA-*`, `RESET-RESERVE*.json`,
`opencode-free-state.json`, `opencode-locks/`). Keep the flag files only as a generated export for `qwenfix.py`
during migration.

### 8.2 Proposed TOML config (two files)

`config/quotas.toml`:

```toml
[luna]
ceiling = { fix = 0, qa = 3 }            # was LUNA-CAP
[luna.pace]
reserve_pct = 5.0
burn_window_h = 2.0
up = 1.2
down = 0.7
up_every_min = 30
down_every_min = 60
max_level = 4
stale_after_s = 3600
fix_only_when_others_out = true

[autoscale]
enabled = true
ram_floor_gb = 6.0
ram_floor_gaming_gb = 12.0
[autoscale.ram_gb]                        # per new session
haiku = 2.5
free_model = 2.5
luna = 1.5
claude = 3.0
[autoscale.backlog]
slow = 12
hold = 24
[autoscale.haiku_review]
min = 0
max = 3
per_backlog = 3
[autoscale.luna_review]
min = 1
per_backlog = 1

[reserve]
cutoff_pct = 96
horizon_h = 24

[[account]]
id = "personal"
provider = "claude"
config_dir = "~/.claude"
brake_five_hour_pct = 100
role = "primary"

[[account]]
id = "work"
provider = "claude"
config_dir = "ccam:work"                  # resolved via ccam profile, never a literal secret
brake_five_hour_pct = 40
role = "fallback"
freshness_s = 900
[[account.period]]                        # optional dated overrides (none active now)
start = "2026-11-10T09:00:00Z"
end = "2026-11-10T17:00:00Z"
brake_five_hour_pct = 40
allow_full_window_ending_at_end = true

[[quota]]                                 # observed windows
provider = "opencode-go"
windows = ["rolling", "weekly", "monthly"]
source = "http:https://opencode.ai/zen/go/v1/usage"
[[quota]]
provider = "codex"
windows = ["weekly"]
source = "banked-reset-state"
```

`config/providers.toml`:

```toml
[provider.opencode-free]
enabled = true
workers = 12
catalog_ttl_s = 3600
cooldown_s = 900
limited_rest_s = 1800
first_event_s = 240
quiet_s = 1500
paid_session_cap_usd = 3.0
bugs_past_hold = ["longcat-2.5-free", "crouton-alpha-free"]
terra_models = ["longcat-2.5-free", "crouton-alpha-free"]

[[model]]
id = "opencode-go/deepseek-v4.1-flash"
harness = "dsh"                           # opencode | dsh | mcode
paid = true
slots = 4
slots_by_kind = { feature = 0, bug = 4 } # live values; see P13
providers = { opencode-go = 1.0, opendesign = 1.0 }
price_per_mtok = [0.15, 0.60, 0.003]
peak_doubling = true
[[model.block]]
days = "Mon-Fri"
from = "01:00"
to = "04:00"
tz = "UTC"
[[model.block]]
days = "Mon-Fri"
from = "06:00"
to = "10:00"
tz = "UTC"
lead_min = 45

[[model]]
id = "longcat-2.5-free"
harness = "mcode"
paid = false
shared_channel = false
slots = 2
```

A Zen free model with `harness = "opencode"` and `shared_channel = true` is the default for `-free` ids.

### 8.3 Traits and structs

```rust
pub enum WindowKind { FiveHour, SevenDay, Rolling, Weekly, Monthly, CodexWeekly }

pub struct Window {
    pub kind: WindowKind,
    pub used_pct: f64,                    // 0.0..=100.0, validated on ingest
    pub resets_at: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,       // the time of the measurement, never refreshed by a cache hit
    pub source: ObservationSource,        // Endpoint | SessionLog | Probe | StatusFile
}

pub trait QuotaProbe: Send + Sync {
    fn id(&self) -> &str;
    fn probe(&self, account: &AccountId) -> Result<Vec<Window>, ProbeError>;
}
// Implementations: ClaudeEndpointProbe, ClaudeSessionLogProbe, ClaudeCliProbe (optional), OpenCodeGoProbe, CodexStateProbe.
// The 429 Retry-After and 300 s / 600 s cache rules live in one shared CachedProbe wrapper.

pub struct Account {
    pub id: AccountId,
    pub provider: Provider,               // Claude | Codex | OpenCodeGo | OpenDesign | MiniMaxCode
    pub config_dir: ConfigSource,         // Literal(PathBuf) | CcamProfile(String); no secrets stored
    pub brake_pct: f64,
    pub periods: Vec<BrakePeriod>,
    pub role: Role,                       // Primary | Fallback
    pub freshness: Duration,              // 900 s for fallbacks; primary may be None
}

pub enum Block {                          // replaces BRAKE / LIMIT / INFRA flags
    Brake { until: DateTime<Local> },     // soft: non-urgent starts only
    Limit { until: DateTime<Local>, source: LimitSource },
    Infra { until: DateTime<Local> },
    Reserve { until: DateTime<Utc> },
    Stale,
}

pub trait Provider: Send + Sync {
    fn id(&self) -> &ProviderId;
    fn harness(&self) -> Harness;         // OpenCode | Dsh | Mcode | ClaudeCli | Codex
    fn classify(&self, detail: &str, stalled: bool) -> FailureKind; // Transient | Exhausted{reset_at} | Fatal | Cost
    fn spawn(&self, job: &Job, account: &Account, session: Option<SessionId>) -> Result<RunHandle, SpawnError>;
}

pub struct Schedule {
    pub tz: chrono_tz::Tz,
    pub blocked: Vec<BlockedWindow>,      // days: BitSet<Weekday>, from/to: NaiveTime; may cross midnight
    pub lead: Duration,
}
impl Schedule {
    pub fn blocked_at(&self, now: DateTime<Utc>) -> Option<&BlockedWindow>;
}

pub enum Admit { Ok, Brake, Limit(DateTime<Local>), Infra(DateTime<Local>), Reserve(DateTime<Utc>),
                 Stale, Cooldown(DateTime<Utc>), Scheduled(String), Busy }

pub fn admit(account: &Account, state: &QuotaState, urgent: bool, now: DateTime<Utc>) -> Admit;

pub struct Pace { pub level: u8, pub scope: bool, pub fix_factor: f64, pub qa_max: Option<u32>, pub at: DateTime<Utc> }
pub fn pace(prev: &Pace, used: f64, reset: DateTime<Utc>, burn: Option<f64>, others_available: bool, now: DateTime<Utc>) -> Pace;

pub struct Capacity { pub luna_fix: u32, pub luna_qa: u32, pub haiku_review: u32, pub opencode: u32, pub claude: u32 }
pub fn capacity(backlog: usize, cfg: &Autoscale, ram_avail_gb: Option<f64>, gaming: bool, ceiling: &Ceilings) -> Capacity;

pub struct SlotPool { /* per (model, kind) ranges; flock-based, one lock file per slot */ }
impl SlotPool {
    pub fn claim(&self, model: &ModelId, kind: JobKind) -> Option<SlotGuard>;
}
```

`admit` is the single gate for Claude starts (replaces `available()` and `select_available()`). `select_available` remains
as a function on the job's account chain: `[job.pinned_account, fallback...]` with the one-way failover rule.

### 8.4 State store

- One state file (JSON or SQLite) under one lock, holding `QuotaState { windows, blocks, reserve, provider_rest, pace, cooldowns, paused_until }`.
- Writes are atomic (temp and rename), and every write is merged under the lock. Never write the same flag from two places.
- Provide an export to the existing flag files (`CLAUDE-*-UNTIL`, `LUNA-CAP`, `OPENCODE-GO-HOLD`) only for the transition,
  as derived views. The Python loop reads them.

### 8.5 What to simplify (and what must be kept)

Simplify:

- Replace the per-account flag matrix with one `Block` per account, with merge rule "latest until wins" (today's behaviour).
- Drop `protected_work_periods` unless the owner still needs dated overrides. Replace it with a dated `[[account.period]]` table.
- Drop the Claude `probe_usage` fallback (P16) unless the endpoint is shown to fail often. Keep session-log observation.
- Drop `adaptive.py` from this system. It is tuning (`strata-monitor/tuning.json`), not quota; move it to the driver's own config.
- Drop the history-only strings in `OPENCODE-FREE.json` (`authorized`, `_note`, `_longcat_authorization`) from the loader. Keep them in the docs.
- Use one `SlotPool` for OpenCode, DSH and MCODE. Keep the harness as a `Provider` trait object rather than three code paths.
- Collapse `PAID_PLAN`, `ALLOWED` and `UNSHARED_ZEN` into per-model fields (`paid`, `allowed`, `shared_channel`).

Keep (behaviour the owner relies on):

- The fail-closed freshness rule for fallback accounts (900 s). Decide explicitly whether personal should get the same rule (P2).
- One-way failover with no resume carry-over, and the handoff note.
- The 96% reserve: arm only on a verified observation; release only on a newer reset with used < 96; SIGINT then SIGTERM at 10 s then SIGKILL at 30 s; pidfd and birth-time revalidation; no argv or env values in logs.
- The 300 s and 600 s cache rules with `Retry-After`, and "never turn a cached reading into a fresh one".
- The paid-session cost cap (3.0 USD) and the stop-on-cost rule for paid models.
- Luna pacing levels and hysteresis (30 min up, 60 min down), and the 5% reserve.
- Staleness fail-open or fail-closed decisions must be made per window and stated in the spec (P10 and P2 are open).

Open questions for the owner or architect:

- P1: is the personal LIMIT at 2026-11-19 a real limit, or a leftover? The endpoint and the file disagree.
- P13: should features have OpenCode-free slots at all? The live file says no.
- P10: should Luna's pace fail closed (keep the last cap) after the stale timeout, rather than reverting to `LUNA-CAP`?
- P12: should the code refuse to start without `AUTOSCALE.json`, or keep the defaults?
