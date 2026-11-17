# Real-state doctor and status, 2026-11-16

## Purpose

Owner request: run `kads doctor` and `kads status` against a fresh import of the real legacy
state (`~/.local/share/zene-bunny-fix/qwen`), with the machine's real clock and resources, to see
what KADS says about the live pipeline. The source was read only. The import wrote into a scratch
home under `target/`. Nothing was run: no `kads run`, no sessions, no quota probe, no writes to the
legacy tree.

## Commands

Run from `zene-queue/`. `KADS_RESOURCES` was not set, so the real machine probe ran.

```
cargo build -p kads-cli -j2
H=target/doctor-real-home; rm -rf $H; mkdir -p $H
target/debug/kads --home $H init
target/debug/kads --home $H import-legacy /home/kruzzzzy/.local/share/zene-bunny-fix/qwen --json > target/worker-logs/doctor-real-import.json
target/debug/kads --home $H doctor; echo EXIT=$?
target/debug/kads --home $H doctor --json
target/debug/kads --home $H status
target/debug/kads --home $H status --view-model
target/debug/kads --home $H why
target/debug/kads --home $H slots
target/debug/kads --home $H quota show
```

`init` used the classic template (`examples/zene`). Its warnings (`tier bug-easy/bug-urgent/bug/bug-hard
has no enabled lane`) come from that template, which enables no bug lane.

The doctor was first run before the two fixes below and then again after them. The text below is
the post-fix run. Status, why, slots and quota were run both before and after; they differ only in
sample ages.

## Import counts

Import exit 0, stderr empty, `changed: true`. One skipped item: `ESCALATIONS.json`, `Q050-139: no such unit`.

| Item | Count |
| --- | --- |
| units, status `accepted` | 2333 |
| units, status `blocked-build` | 14 |
| units, status `blocked-diagnostic` | 27 |
| units, status `budget-exhausted` | 19 |
| units, status `driver-error` | 14 |
| units, status `escalated` | 1 |
| units, status `integrated` | 38 |
| units, status `no-result` | 1 |
| units, status `parked` | 4 |
| units, status `queued` | 3149 |
| units, status `rework` | 54 |
| units, status `waiting` | 207 |
| units total | 5861 |
| accepted rows added | 2504 |
| quota samples added | 4 |
| blocks set / flags set | 1 / 5 |
| ledger events | 8313 |
| checkpoints / holds / escalations applied | 223 / 82 / 156 |
| units promoted by accepted row / created from accepted row | 16 / 12 |

## doctor (post-fix), exit code 1

Exit 1 because of one bad finding. `doctor --json` gives the same 20 findings (1 bad, 7 warn, 12 info)
across the rules config, dependencies, lane-idle, lane-ready, quota-stale, stage-graph and unread-keys.

```
doctor: 20 finding(s): 1 bad, 7 warn, 12 info
[bad] stage-graph: terra-priority: blocked by a condition that has no producer: policy terra-priority waits on signal.terra_exclusive which no enabled stage produces — it can never change
      fix: enable the stage that outputs the signal (see `kads stage list`), or `kads policy disable terra-priority`
[warn] config: tier bug-easy has no enabled lane
      fix: enable a lane that lists this tier, or leave it if its work is meant to stay off; see `kads config check`
[warn] config: tier bug-urgent has no enabled lane
      fix: enable a lane that lists this tier, or leave it if its work is meant to stay off; see `kads config check`
[warn] config: tier bug has no enabled lane
      fix: enable a lane that lists this tier, or leave it if its work is meant to stay off; see `kads config check`
[warn] config: tier bug-hard has no enabled lane
      fix: enable a lane that lists this tier, or leave it if its work is meant to stay off; see `kads config check`
[warn] quota-stale: quota personal five_hour: latest sample is 13h26m old (stale after 900s); on_stale = assume_ok, so lanes on this window still start
      fix: run `kads quota probe`, or `kads quota sample personal five_hour <PCT>`, or fix the probe in quotas.toml
[warn] quota-stale: quota personal seven_day: latest sample is 13h26m old (stale after 900s); on_stale = assume_ok, so lanes on this window still start
      fix: run `kads quota probe`, or `kads quota sample personal seven_day <PCT>`, or fix the probe in quotas.toml
[warn] dependencies: 3 unit(s) waiting on dependencies that do not exist: Q050-025 (missing Add MIDI channels to note model and persistence); Q050-236 (missing Offline speech-to-text service); Q050-403 (missing Add N-channel sample clip playback and persistence)
      fix: correct depends_on for these units; a split unit's parent id may no longer exist
[info] lane-ready: lane duet-features could take 139 ready unit(s): Q050-184, Q050-188.2, Q050-198, Q050-209, Q050-221.2, Q050-224.1, Q050-226, Q050-232.1, Q050-235.2, Q050-252.2, Q050-253, Q050-265.1, Q050-267.1, Q050-270, Q050-276, Q050-279, Q050-282.1, Q050-283.3, Q050-290.1, Q050-291.2, Q050-296.2, Q050-304, Q050-305, Q050-306, Q050-312, Q050-316.2, Q050-317.2, Q050-321.2, Q050-328.1, Q050-345, Q050-346, Q050-347, Q050-348, Q050-349, Q050-350, Q050-351, Q050-353, Q050-354, Q050-355, Q050-357, Q050-358, Q050-359, Q050-360, Q050-361, Q050-363, Q050-364, Q050-365, Q050-366, Q050-367, Q050-368, Q050-369, Q050-370, Q050-371, Q050-372, Q050-373, Q050-375, Q050-376, Q050-377, Q050-378, Q050-379, Q050-380, Q050-382, Q050-383, Q050-384, Q050-385, Q050-387, Q050-389, Q050-390, Q050-391, Q050-392, Q050-393, Q050-394, Q050-395, Q050-396, Q050-397, Q050-398, Q050-399.1, Q050-400, Q050-401, Q050-402, Q050-404, Q050-405, Q050-406, Q050-407, Q050-410, Q050-411, Q050-412, Q050-413, Q050-414, Q050-417, Q050-418, Q050-419, Q050-420, Q050-421, Q050-422, Q050-423, Q050-424.1, Q050-425.1, Q050-427, Q050-428, Q050-429, Q050-430, Q050-431, Q050-432, Q050-433, Q050-436, Q050-437, Q050-439, Q050-440, Q050-441, Q050-443, Q050-445, Q050-446, Q050-447, Q050-449, Q050-450, Q050-451, Q050-452, Q050-454, Q050-456, Q050-457, Q050-458, Q050-459, Q050-461, Q050-462.1, Q050-463, Q050-464, Q050-465, Q050-466, Q050-467, Q050-469, Q050-470, Q050-472, Q050-473, Q050-474, Q050-475.1, Q050-476, Q050-498.1, Q050-503; gate: start
      fix: the gate passes; `kads why <LANE>` shows the unit it would take. To keep it idle, run `kads lane disable <LANE>`
[info] lane-ready: lane duet-opus-deepseek cannot start: model_slots: model opencode-go/deepseek-v4.1-flash allows 0 feature sessions (running 0); 139 ready unit(s) waiting: Q050-184, Q050-188.2, Q050-198, Q050-209, Q050-221.2, Q050-224.1, Q050-226, Q050-232.1, Q050-235.2, Q050-252.2, Q050-253, Q050-265.1, Q050-267.1, Q050-270, Q050-276, Q050-279, Q050-282.1, Q050-283.3, Q050-290.1, Q050-291.2, Q050-296.2, Q050-304, Q050-305, Q050-306, Q050-312, Q050-316.2, Q050-317.2, Q050-321.2, Q050-328.1, Q050-345, Q050-346, Q050-347, Q050-348, Q050-349, Q050-350, Q050-351, Q050-353, Q050-354, Q050-355, Q050-357, Q050-358, Q050-359, Q050-360, Q050-361, Q050-363, Q050-364, Q050-365, Q050-366, Q050-367, Q050-368, Q050-369, Q050-370, Q050-371, Q050-372, Q050-373, Q050-375, Q050-376, Q050-377, Q050-378, Q050-379, Q050-380, Q050-382, Q050-383, Q050-384, Q050-385, Q050-387, Q050-389, Q050-390, Q050-391, Q050-392, Q050-393, Q050-394, Q050-395, Q050-396, Q050-397, Q050-398, Q050-399.1, Q050-400, Q050-401, Q050-402, Q050-404, Q050-405, Q050-406, Q050-407, Q050-410, Q050-411, Q050-412, Q050-413, Q050-414, Q050-417, Q050-418, Q050-419, Q050-420, Q050-421, Q050-422, Q050-423, Q050-424.1, Q050-425.1, Q050-427, Q050-428, Q050-429, Q050-430, Q050-431, Q050-432, Q050-433, Q050-436, Q050-437, Q050-439, Q050-440, Q050-441, Q050-443, Q050-445, Q050-446, Q050-447, Q050-449, Q050-450, Q050-451, Q050-452, Q050-454, Q050-456, Q050-457, Q050-458, Q050-459, Q050-461, Q050-462.1, Q050-463, Q050-464, Q050-465, Q050-466, Q050-467, Q050-469, Q050-470, Q050-472, Q050-473, Q050-474, Q050-475.1, Q050-476, Q050-498.1, Q050-503
      fix: see `kads why <LANE>`: it names the change that clears this gate
[info] lane-ready: lane duet-deepseek-haiku has no ready unit it could take (tiers: haiku-max); gate: queue_has_work_for_tiers: queue has 3198 ready units, 0 match tiers [haiku-max] (kind ok 188, tier 0, urgent 0, pct 0, deps blocked 0, packet not ready 0, held by other lanes 5, filtered by policy 0)
      fix: queue a unit in the lane's tiers, or disable the lane with `kads lane disable`
[info] lane-ready: lane duet-sonnet-deepseek has no ready unit it could take (tiers: sonnet-high); gate: queue_has_work_for_tiers: queue has 3198 ready units, 0 match tiers [sonnet-high] (kind ok 188, tier 0, urgent 0, pct 0, deps blocked 0, packet not ready 0, held by other lanes 5, filtered by policy 0)
      fix: queue a unit in the lane's tiers, or disable the lane with `kads lane disable`
[info] lane-ready: lane duet-sonnet-haiku has no ready unit it could take (tiers: sonnet-high); gate: queue_has_work_for_tiers: queue has 3198 ready units, 0 match tiers [sonnet-high] (kind ok 188, tier 0, urgent 0, pct 0, deps blocked 0, packet not ready 0, held by other lanes 5, filtered by policy 0)
      fix: queue a unit in the lane's tiers, or disable the lane with `kads lane disable`
[info] unread-keys: 9 config keys are parsed but not acted on yet (see CONFIG.md appendix): [[model]].paid, [[model]].shared_channel, [[stage]].needs.gpu, [[tier]].below, [commands].test, [paths].legacy_dir, [product].language, [product].realtime_rule, [profile.<name>].provider_route
      fix: remove the key, or leave it at its default until the CONFIG.md appendix no longer lists it
[info] lane-idle: lane duet-features has no session on record
      fix: check that its units and gates let it start: `kads why <LANE>`
[info] lane-idle: lane duet-opus-deepseek has no session on record
      fix: check that its units and gates let it start: `kads why <LANE>`
[info] lane-idle: lane duet-deepseek-haiku has no session on record
      fix: check that its units and gates let it start: `kads why <LANE>`
[info] lane-idle: lane duet-sonnet-deepseek has no session on record
      fix: check that its units and gates let it start: `kads why <LANE>`
[info] lane-idle: lane duet-sonnet-haiku has no session on record
      fix: check that its units and gates let it start: `kads why <LANE>`
[info] lane-idle: lane luna-qa has no session on record
      fix: check that its units and gates let it start: `kads why <LANE>`
```

## status (post-fix), exit 0

```
kads status  Mon 16 Nov 23:25:45
Needs you: 6 enabled lanes; 3475 open units; 0 running  [bad]
health: Fix lanes 5 enabled, 0 running [ok]; Review lanes 1 enabled, 0 running [ok]; Merge train - [off]; Hosted CI - [off]; Task prep - [off]

== Overview ==
  Needs attention:
    [bad] quota personal seven_day at 100%
    [warn] quota personal five_hour sample is 806 min old
    [warn] quota personal seven_day sample is 806 min old
  QA pending: 0 (in QA or feature verify)
  Reworks: 54 (sent back to a fixer)
  Features ready: 186 (queued feature units)
  Accepted 24 h: 2504 (accepted ledger rows)
  Bugs: 1884 accepted, 3046 left (38.1%)
  Features: 260 accepted, 425 left (37.9%)
  All time: 2222 fix verdicts, 282 features

== Work ==
lanes (21):
  sonnet-1         [off] disabled                           claude-opus-5-5 medium   personal
  opus-1           [off] disabled                           claude-haiku-5-5 max     work
  haiku-bugs       [off] disabled                           claude-haiku-5-5 max     work
  sonnet-2         [off] disabled                           claude-haiku-5-5 max     personal
  haiku-bugs-2     [off] disabled                           claude-haiku-5-5 high    personal
  urgent-1         [off] disabled                           claude-sonnet-5-5 high   personal
  urgent-2         [off] disabled                           claude-sonnet-5-5 high   personal
  haiku-urgent     [off] disabled                           claude-haiku-5-5 high    personal
  sonnet-urgent    [off] disabled                           claude-sonnet-5-5 high   personal
  opus-2           [off] disabled                           claude-haiku-5-5 max     work
  sonnet-escalated [off] disabled                           claude-sonnet-5-5 high   personal
  duet-features    [ok] free: would start Q050-503         pair opus-haiku          work
  duet-bugs        [off] disabled                           pair opus-haiku          personal
  duet-opus-deepseek [warn] blocked: model_slots               pair opus-deepseek       work
  duet-deepseek-haiku [warn] blocked: queue_has_work_for_tiers  pair deepseek-haiku      work
  duet-sonnet-deepseek [warn] blocked: queue_has_work_for_tiers  pair sonnet-deepseek     work
  duet-sonnet-haiku [warn] blocked: queue_has_work_for_tiers  pair sonnet-haiku        work
  duet-hard        [off] disabled                           pair opus-high-deepseek  personal
  duet-opus-terra  [off] disabled                           pair opus-terra          personal
  duet-work-deepseek-free [off] disabled                           pair opus-high-deepseek-free work
  luna-qa          [warn] blocked: queue_has_work_for_tiers  gpt-6-luna max           codex
running sessions (0):
  (none)
accounts:
  personal [bad] account personal limit: legacy CLAUDE-LIMIT-UNTIL until 11-19 03:00 UTC; lanes: no enabled lanes
  work [ok] account work admitted; lanes: duet-features, duet-opus-deepseek, duet-deepseek-haiku, duet-sonnet-deepseek, duet-sonnet-haiku
  opencode-go [ok] account opencode-go admitted; lanes: no enabled lanes
  codex [ok] account codex admitted; lanes: luna-qa
queue: 3149 queued; 0 running; 0 in QA; 54 rework; 2504 accepted in 24 h
tiers: opus-xhigh 145, opus-medium 12, sonnet-high 1, haiku-max 0, bug-easy 0, bug-urgent 0, bug 0, bug-hard 0
Feature tiers: haiku-max, sonnet-high, opus-medium, opus-xhigh

== Resources ==
plan quotas:
  personal five_hour     [----------]   0.0%  ok  stale: sample 806 min old
  personal seven_day     [##########] 100.0%  bad  stale: sample 806 min old
  work five_hour         [####------]  36.0%  ok  resets 11-17 02:00
  work seven_day         [########--]  75.0%  warn  resets 11-18 00:00
this machine:
  RAM available: 17.5 GB free, floor 6 GB [ok]
  Disk free: 268.8 GB free, floor 40 GB [ok]

== Activity ==
last 24 hours:
  accepted: 0
  rework: 0
  rejected: 0
  QA error: 0
  other: 0
recent events (1 shown, 0 housekeeping hidden):
  23:23 import         legacy import: 5861 units, 2504 accepted rows, 4 quota samples, 1 blocks, 8313 ledger events

== heartbeat ==
  tick     never
  session  never
  accept   2m ago
  train    never
  quota    3m ago
```

## status --view-model (attention, headline, kads.heartbeat only)

```json
{
  "attention": [
    {
      "level": "bad",
      "text": "quota personal seven_day at 100%"
    },
    {
      "level": "warn",
      "text": "quota personal five_hour sample is 806 min old"
    },
    {
      "level": "warn",
      "text": "quota personal seven_day sample is 806 min old"
    }
  ],
  "headline": {
    "text": "Needs you",
    "level": "bad",
    "sub": "6 enabled lanes; 3475 open units; 0 running"
  },
  "kads.heartbeat": {
    "tick": {
      "at": null,
      "age_s": null,
      "stale": false
    },
    "session": {
      "at": null,
      "age_s": null,
      "stale": false
    },
    "accept": {
      "at": "2026-11-16T23:23:22.531+00:00",
      "age_s": 175,
      "stale": false
    },
    "train": {
      "at": null,
      "age_s": null,
      "stale": false
    },
    "quota": {
      "at": "2026-11-16T23:21:48.354+00:00",
      "age_s": 269,
      "stale": false
    }
  }
}
```

## why (full output, 25 lines)

```
kads why — 2026-11-16 23:26:18   (21 lanes, 0 running sessions, 1 would start)

duet-features         WOULD START Q050-503 on work
  why:    would start Q050-503
duet-opus-deepseek    BLOCKED at model_slots
  why:    model opencode-go/deepseek-v4.1-flash allows 0 feature sessions (running 0)
  clears: when a session on model opencode-go/deepseek-v4.1-flash finishes
  change: providers.toml: model 'opencode-go/deepseek-v4.1-flash' slots_by_kind
duet-deepseek-haiku   BLOCKED at queue_has_work_for_tiers
  why:    queue has 3198 ready units, 0 match tiers [haiku-max] (kind ok 188, tier 0, urgent 0, pct 0, deps blocked 0, packet not ready 0, held by other lanes 5, filtered by policy 0)
  clears: when a unit matching the lane's kind and tiers becomes ready
  change: lanes.toml: lane 'duet-deepseek-haiku' tiers, kind, urgent_only or max_pct
duet-sonnet-deepseek  BLOCKED at queue_has_work_for_tiers
  why:    queue has 3198 ready units, 0 match tiers [sonnet-high] (kind ok 188, tier 0, urgent 0, pct 0, deps blocked 0, packet not ready 0, held by other lanes 5, filtered by policy 0)
  clears: when a unit matching the lane's kind and tiers becomes ready
  change: lanes.toml: lane 'duet-sonnet-deepseek' tiers, kind, urgent_only or max_pct
duet-sonnet-haiku     BLOCKED at queue_has_work_for_tiers
  why:    queue has 3198 ready units, 0 match tiers [sonnet-high] (kind ok 188, tier 0, urgent 0, pct 0, deps blocked 0, packet not ready 0, held by other lanes 5, filtered by policy 0)
  clears: when a unit matching the lane's kind and tiers becomes ready
  change: lanes.toml: lane 'duet-sonnet-haiku' tiers, kind, urgent_only or max_pct
luna-qa               BLOCKED at queue_has_work_for_tiers
  why:    review queue has 0 units awaiting review, 0 match kind any
  clears: when a unit matching the lane's kind and tiers becomes ready
  change: lanes.toml: lane 'luna-qa' kind
disabled: sonnet-1, opus-1, haiku-bugs, sonnet-2, haiku-bugs-2, urgent-1, urgent-2, haiku-urgent, sonnet-urgent, opus-2, sonnet-escalated, duet-bugs, duet-hard, duet-opus-terra, duet-work-deepseek-free
```

## slots (full output, 31 lines)

```
global: running 0 (fix 0/5), planned 1, reviews 0/3, review backlog 0 (factor 1.00, cap 5)

group 'easy': members [duet-deepseek-haiku]
  free

group 'medium': members [duet-sonnet-deepseek, duet-sonnet-haiku]
  free

lanes:
  lane                     max_open  running  planned  held_in_review  counts_review  occupancy
  sonnet-1                 1         0        0        0               no             0
  opus-1                   1         0        0        0               no             0
  haiku-bugs               1         0        0        0               no             0
  sonnet-2                 1         0        0        0               no             0
  haiku-bugs-2             1         0        0        0               no             0
  urgent-1                 1         0        0        0               no             0
  urgent-2                 1         0        0        0               no             0
  haiku-urgent             1         0        0        0               no             0
  sonnet-urgent            1         0        0        0               no             0
  opus-2                   1         0        0        0               no             0
  sonnet-escalated         1         0        0        0               no             0
  duet-features            1         0        1        0               no             1
  duet-bugs                1         0        0        0               no             0
  duet-opus-deepseek       1         0        0        0               no             0
  duet-deepseek-haiku      1         0        0        0               no             0
  duet-sonnet-deepseek     1         0        0        0               no             0
  duet-sonnet-haiku        1         0        0        0               no             0
  duet-hard                1         0        0        0               no             0
  duet-opus-terra          1         0        0        0               no             0
  duet-work-deepseek-free  1         0        0        0               no             0
  luna-qa                  3         0        0        0               no             0
```

## quota show (full output, 12 lines)

```
personal: account personal limit: legacy CLAUDE-LIMIT-UNTIL until 11-19 03:00 UTC
  five_hour     0.0%  resets 2026-11-16 14:50:00  sampled 13h26m ago  STALE (after 900s)  source legacy
  seven_day   100.0%  resets 2026-11-19 03:00:00  sampled 13h26m ago  STALE (after 900s)  source legacy
  block: limit until 2026-11-19 03:00:00 (legacy CLAUDE-LIMIT-UNTIL; source legacy)
work: account work admitted
  five_hour    36.0%  resets 2026-11-17 02:00:00  sampled 4m ago  fresh  source legacy
  seven_day    75.0%  resets 2026-11-18 00:00:00  sampled 4m ago  fresh  source legacy
  blocks: none
opencode-go: account opencode-go admitted
  blocks: none
codex: account codex admitted
  blocks: none
```

## Fixes made (crates/kads-cli/src/doctor.rs only)

Neither fix is a crash. Both are misleading output on real data.

1. `lane-ready` fix hint (`lane_ready_fix`). Every `lane-ready` finding said "queue a unit in the lane's
   tiers, or disable the lane". That was wrong for `duet-features` (its gate passes, it would start
   Q050-503) and for `duet-opus-deepseek` (blocked at `model_slots`, where queueing does nothing).
   The hint now follows the gate: queue advice only for an empty queue gate, a `kads why` pointer for any
   other blocked gate, and `kads why` / `kads lane disable` when the gate passes.
   Test: `doctor::tests::lane_ready_fix_follows_the_gate`.
2. `config` fix hint (`config_fix`). Four warnings (`tier X has no enabled lane`) told the owner to
   "fix the file named in the warning", but kads-core names no file in those warnings (`validate.rs:1359`).
   The hint now says to enable a lane for the tier, and keeps the file advice only for warnings that
   name a `.toml` file. Test: `doctor::tests::config_fix_only_points_at_a_file_the_warning_names`.

No panic, no count error and no crash was seen in any of the seven commands.

## What it says about the live pipeline

- **Bad: `terra-priority` can never fire.** The policy is enabled, but it waits on `signal.terra_exclusive`
  and the only producer in the template is stage `terra-snapshot`, which is disabled (`kads stage list`).
  The legacy state has `TERRA-PRIORITY.json` and `terra_priority.py`, and the import does not carry that
  logic into a stage. The owner has to choose: enable and wire a producer, or `kads policy disable terra-priority`.
- **The deepseek feature lane is blocked by a template value, not by legacy state.** `duet-opus-deepseek`
  is blocked at `model_slots`: `opencode-go/deepseek-v4.1-flash` allows 0 feature sessions. That is
  `slots_by_kind = { feature = 0 }` in `examples/zene/providers.toml:89`, the classic template default. The
  lane has 139 ready feature units behind it. If the live deepseek features are meant to run on KADS, that
  line has to change; if not, the lane should be disabled.
- **Only one lane would start.** `duet-features` (account `work`) is the only gate that passes: it would take
  Q050-503. Every other enabled lane is blocked or idle. The `work` account is admitted: five-hour 36%
  (resets 11-17 02:00), seven-day 75% (warn, resets 11-18 00:00). Those samples are fresh (sampled from the
  legacy probe at 23:21:48 UTC).
- **Three deepseek/sonnet pair lanes are blocked at `queue_has_work_for_tiers`.** `duet-deepseek-haiku` wants
  `haiku-max` and `duet-sonnet-deepseek` / `duet-sonnet-haiku` want `sonnet-high`. The queue has 0 `haiku-max`
  and 1 `sonnet-high` ready units. The import left 445 units with neither a tier nor a percentage, and derived 38 tiers from a percentage,
  so the tier mapping, not the queue size, is the likely cause. This needs checking against `tiers.toml`.
- **Limits: none without a clearing path.** The `personal` account is blocked by the legacy `CLAUDE-LIMIT-UNTIL`,
  which clears 2026-11-19 03:00 UTC. The doctor's limit rule raised nothing. No enabled lane is on `personal`.
- **The `personal` quota data is stale, but status still calls it bad.** The seven-day 100% sample is 13h26m old
  (stale after 900 s). The five-hour window reset at 14:50 has already passed, so its 0% sample is also old.
  The headline is "Needs you" at bad level, and the only bad attention item is that 100% figure. The number needs a `kads quota probe` before anyone trusts it.
- **Three units can never become ready.** `Q050-025`, `Q050-236` and `Q050-403` depend on ids that do not exist
  (probably split or removed parents). Their `depends_on` needs correcting.
- **Idle lanes are an import artefact.** Six enabled lanes say "no session on record". KADS does not import
  legacy session history, so every lane looks idle, whether it ran or not. `luna-qa` is idle for a real reason:
  nothing is awaiting review.
- **Heartbeats describe the snapshot, not the live loop.** `tick`, `session` and `train` are "never", and the
  view model shows `stale: false` for a beat that has never happened. The `accept` beat (age 15 s at the first
  view, 175 s at the second) is the import time, not a real accept (see below). The `quota` beat (about 110 s
  to 270 s) is the legacy probe's `checked_at`. None of this says the Python loop is alive. Heartbeat ages refer
  to the imported snapshot.
- **"Accepted 24 h: 2504" is an import artefact.** Status shows 2504 accepted in 24 h, but the activity block
  under the same status says "accepted: 0". The import stamps every imported accepted row with the import time
  (`import.rs:1210`, `at: now`), so all 2504 count as "in the last 24 hours". Real per-unit totals are in
  "Bugs: 1884 accepted" and "Features: 260 accepted".

## Misleading output found but not fixed here

These sit outside the two files this packet may edit (`doctor.rs`, `status.rs`), so they are reported, not changed.

- `crates/kads-cli/src/import.rs:1210`: imported accepted rows carry `at: now`. This causes the "Accepted 24 h: 2504"
  line and the `accept` heartbeat. Fix: use the legacy timestamp if one exists, or mark imported rows as undated.
- `crates/kads-ui/src/text.rs:189` (activity block) and `crates/kads-ui/src/viewmodel.rs:508` (numbers and queue line)
  count "accepted" from different sources, so they disagree (0 against 2504).
- `crates/kads-ui/src/viewmodel.rs` (attention and headline): a stale quota sample at 100% produces a `bad` item and
  "Needs you" with no staleness qualifier.
- `crates/kads-ui/src/heartbeat.rs`: a beat that has never happened reports `stale: false`.
- The "queue: 3149 queued", "3198 ready" (gate text) and "3475 open units" (headline) counts are three different
  measures with no explanation in the output. Not checked against the source.

## Caveats

- **Snapshot time.** The import ran at about 23:23 (status header time). Views taken after that are
  the same snapshot, so ages grow. The RFC 3339 stamps in the view model are `+00:00`.
- **Live resources.** The machine probe ran for real: RAM 14.3 GB free against a 6 GB floor, disk 268.8 GB
  free against a 40 GB floor. Both are this box at 23:23.
- **Legacy flags are recorded, not enforced.** The import recorded 5 present flags as
  `legacy.flag.<NAME>` (`flags_set: 5`). KADS does not act on them. Only the legacy `CLAUDE-LIMIT-UNTIL` block
  is enforced, as an admission block on `personal`.
- **Template values.** The instance config is the classic `examples/zene` template, not the legacy configuration.
  Findings driven by template values (`terra-priority` producer, deepseek `slots_by_kind`, bug tiers without lanes)
  describe this instance, not the legacy pipeline's own settings.
- **Not run.** No supervisor, no session, no quota probe, no `kads submit`, no writes to the legacy tree, and
  `sb-config.yaml` and the cache files were not opened.
