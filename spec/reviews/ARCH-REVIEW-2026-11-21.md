# KADS architecture review, 2026-11-21 (read-only review by an Opus agent; owner directive below)

Owner: "uncap the overall amount of slots, or just cap it to the limit of what our ram can take, look into the
architecture, make sure everything is intelligent and logical; if something is not best practice, change it."
Also: "things should be fixed without me looking at them."

In flight separately: stream/promote (D-106 AA-index strength promotion replacing the round-cap loop, D-107 reviewer
family independence, D-108 port proof rule + no downward escalation), and the tuner/maint loop in
~/.config/kads/zene/scripts.

## P0
- P0-1 Plan limits misclassified as transient 429 and rest the whole account. crates/kads-adapters/src/claude.rs:201-207
  checks api_error_status==429 before the plan-limit regex (:208). Evidence state/runs/4919.r2/duet/02-worker/session.log:84
  `"api_error_status":429,"api_error":"usage_limit_reached"`, result "You've hit your weekly limit · resets Nov 26, 3am"
  (account sample at 44% weekly: likely a per-model, e.g. Haiku, limit). Recorded as "API error 429: rate limited", rested
  personal 10m→2h (kads-quota rate_limit.rs:58-61). Retries re-ran a 1-2 min DeepSeek lead plan before the Haiku worker
  failed again (x5). settle_uncounted (kads-job/src/run.rs:893-898) blocks the lane's account, so a worker-model limit
  blocks Opus/Sonnet lanes, flips account.personal.limited, pins units to work via failover (13 units failover_account=work).
  Fix: classify api_error / plan words first; parse "resets <time> (<tz>)"; a limit while the account sample is well
  below 100% -> model-scoped rest (set_rest(target=model), table exists), not an account block; 529/"overloaded" ->
  provider Outcome::Transient (model rest); failover ignores transient blocks. Tests: claude.rs fixture of the exact
  line; duet worker limit rests only the worker model.
- P0-2 Fallback lane eats the global cap; CI/port lanes starve. gate_results 21:00-23:14: global_cap 498/500 for both
  top lanes, ci-deepseek, port-deepseek. duet-deepseek-deepseek has no band, max_open=0, cost_rank=1 (lanes.toml:390-403);
  lanes evaluated cheapest first (engine.rs:238-243); unbanded lanes take any band (band_takes engine.rs:1995);
  band_exempt only exempts band slots, not global_cap (engine.rs:761); band shares 1+1+1 == max_concurrent 3; global_cap
  precedes quota_window in GATES (engine.rs:36) so `why` names the wrong cause.
- P0-3 With reviewer independence and Luna capped, most units cannot be reviewed (only luna-qa and deepseek-qa enabled;
  every duet but opus-haiku/sonnet-haiku has a DeepSeek side). Need a second independent family + health check
  "N units have no eligible enabled reviewer" + dispatch rule: do not start a fix whose families leave no enabled reviewer.
- P0-4 Promoted units may be refused by band_takes (a harder lane taking an easier band's unit without takeover).
  A unit with min_strength must bypass band_takes or promotion rewrites its band. (Sent to stream/promote.)
- P0-5 384 units in states with no automatic way out: 355 `waiting` "imported: was batched" (import.rs:954, explain.rs:517
  "not dispatched in this state"); 14 `driver-error` "legacy outcome" (human) since 11-18; 29 `blocked-diagnostic`
  "budget spent … last run -, 0 review(s)" (import counters, not runs). Fix: one-off migration + doctor check that every
  non-terminal status has an automatic exit.

## P1
- P1-1 trains.finished == started: record_train(store, w, o.now, …) (train.rs:553, 2029) passes the start time; also
  unit-status/kv writes in the train. Use Utc::now() per write. NoteCanvasComplexityGate (timing gate) failed trains 10
  and 18; bar runs -j8 via train-env.sh (no jobserver) in the sessions' cgroup: rerun unpinned failures once alone before
  failing; give the bar its own cgroup/CPU reservation (hypothesis).
- P1-2 Sessions are supervisor threads (supervisor.rs:1430-1436 waits for all on stop; TimeoutStopSec=6h): every
  update drains the box; reboot/crash loses sessions (6 lost). Fix: each session a transient user unit
  (systemd-run --user --unit kads-s-<id> -p MemoryHigh=…) running `kads session-run <id>`, results to run_dir; supervisor
  re-adopts by unit name on start. Gives per-session memory.peak.
- P1-3 sandboxes.toml limits.mem_gb / cpu_s are never enforced (only wall). Personal account uses ~/.claude (owner's
  interactive login, allow_default_dir): identity changed when the owner swapped logins; usage mixes (18
  external_usage/day). Fix: dedicated profile (OWNER ACTION: login), enforce mem_gb via per-session cgroup.
- P1-4 RAM admission instantaneous (gate_ram_floor engine.rs:1293), ignores running sessions' later peaks and the service
  cgroup; cgroup limits defined twice (unit file 18G/24G vs set-property drop-ins 14/18 GiB).
- P1-5 Quota sampling depends on a Python timer; file probe appends a row per pass even if unchanged (274 rows / 87
  distinct observed_at); "limit set: codex seven_day" 116x/day; on_stale=assume_ok admits blindly. Fix: port probe into
  KADS or alert at 2x interval; dedupe by observed_at; limit events only on change; past resets_at -> unknown; past
  N x interval on_stale -> assume_limited for brake-relevant windows.
- P1-6 Config version skew: 3 config rejections for unknown fields; GUI fails on deny_unknown_fields. Fix:
  kads_min_version per config file; read-only readers warn on unknown keys; pipeline notice when disk != live config.

## P2
- any_tier, [any_tier] list, lane tiers, max_pct, urgent_only, kind, reserved: dead/redundant under single-queue + bands.
- cost_rank should order only within a band; `when` fallback lanes should be an overflow band.
- 46-lane file with 33 disabled lanes: move disabled lanes out (lanes.d/disabled/).
- Backoff has no jitter, ignores retry-after (contract.rs:33 "parsed but not acted on"): full jitter or retry-after;
  per-model/provider counters.
- 180 stall events/day, 2400 quota_sample events/day: rate-limit / record changes only.

## Admission design (replaces the fixed cap)
Admit a fix/review when: Σ reserved(running) + reserve(new) ≤ min(cgroup MemoryHigh − build-pool reserve − train
reserve while a train runs, MemAvailable − floor); memory PSI some avg60 < 5%; disk free − Σ reserved disk − need ≥ floor.
reserve(lane) = learned p95 peak (default 1.5 GB fix / 0.7 GB review); build-pool reserve ≈ 9 GB (zene-jobserver: 2
builds x 6 jobs, bunny/jobserver.py:25,41-43); train reserve ≈ 6 GB; disk 3 GB per fix session. max_concurrent stays as a
safety ceiling only. Per-account concurrency caps (Claude personal 4, work 3). Fairness: per-band reserved floor of 1 slot
while the band has startable work; spare capacity by weighted share; overflow/fallback lanes last; lane order by band
deficit, not cost_rank; CI and port outside bands with ceiling 1 each. Box numbers: cgroup MemoryHigh 20G / MemoryMax 24G
(remove the 14/18 drop-ins) → (20−9)/1.5 ≈ 7 fix + 3 reviews; disk ≈ 8 worktrees at 65 GB free (148 GB free after the
2026-11-21 cargo clean). Initial ceiling 8 fix sessions; raise from measured p95.

## Work packages
- WP-A admission + fairness (after promote merges; engine.rs hook, new kads-dispatch admission.rs/bands.rs,
  kads-quota resources.rs cgroup/PSI, policy [admission]).
- WP-B limit classification (claude/opencode/codex adapters, rate_limit.rs, settle_uncounted in run.rs, backoff jitter +
  retry-after, quota probe dedupe/limit-event-on-change/stale semantics).
- WP-C train + reliability (train.rs timestamps + alone-rerun, sessions as systemd transient units with re-adopt and
  per-session memory.peak, config version gate).
- WP-D data cleanup + config simplification (status migration + doctor check, second independent review family,
  lanes.toml cleanup).
