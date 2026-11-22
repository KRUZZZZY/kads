# WP-A instance proposal, 2026-11-22: memory-budget admission (D-135..D-137)

Not applied. Nothing under `~/.config/kads/zene` or `~/.config/systemd` was changed.

The installed binary (0.2.0, a464a90) rejects `[admission]` as an unknown key, so the binary from
`stream/wpa` must be installed first. Without the `[admission]` table the new binary dispatches as
before, except that `kads why` now names a lane's own blocking gate before a full cap (D-137).

## Files

| File | Goes to | What changes |
|---|---|---|
| `policy-admission.toml` | appended to `policy.toml` | `[admission]` on: ceiling 8, default reserves 1.5 / 0.7 GB, subagents 0.25 GB each, learning off, build pool 9 GB, train 6 GB, slice limit read live, PSI 5 %, disk 3 / 1 GB per session, `account_caps = { personal = 4, work = 3 }`, band floor 1, review floor 1, outside ceiling 1. `[global] max_concurrent = 5` stays as it is: it is the rollback value and is not read for fix sessions while `ceiling` is set. |
| `kads-sessions.slice` | `~/.config/systemd/user/kads-sessions.slice` | `MemoryHigh` 16G -> 20G, `MemoryMax` 20G -> 24G. |
| `kads-zene.service.d-30-memory.conf` | `~/.config/systemd/user/kads-zene.service.d/30-memory.conf` | The service cgroup gets `MemoryHigh=9G`, `MemoryMax=12G`. Remove `MemoryHigh=18G` / `MemoryMax=24G` from the unit file and delete the two `user.control` set-property drop-ins. |

## What admission computes on this box (scratch copy of the live config and store, 2026-11-22 13:56-14:01)

The box: 30.7 GiB RAM, `MemAvailable` 16.5-19.2 GB while measured, memory PSI `some avg60` 0.1-0.3 %,
133 GB free on the worktree disk. A merge train was running (its `train.lock` held by the live
supervisor since 13:50), and 6-7 sessions were running (5 fix, 1-2 reviews).

| Slice `MemoryHigh` | Train | Budget | Reserved by running | Headroom |
|---|---|---|---|---|
| 16G (now) | running | min(16 − 9 − 6 = **1.0**, 17.8 − 6 + 1.8 = 13.6) = 1.0 GB | 9.4 GB | −8.4 GB: nothing new starts |
| 16G (now) | none | min(16 − 9 = **7.0**, 15.3) = 7.0 GB | 10.2 GB | −3.2 GB |
| 20G (proposed) | running | min(20 − 9 − 6 = **5.0**, 13.9) = 5.0 GB | 9.4 GB | −4.4 GB |
| 20G (proposed) | none | min(20 − 9 = **11.0**, 18.5 − 6 + 1.9 = 14.4) = 11.0 GB | 9.45 GB | 1.55 GB: 1 more fix or 2 reviews |

With the proposed slice and no train, an empty box admits 11 GB of reserves: 7 default fix sessions
(1.5 GB), or all five solo lanes (opus 2.0, sonnet 1.75, deepseek 1.75, ci-opus 2.0, port-sonnet
1.75 = 9.25 GB) plus two reviews (0.7 GB each). During a train it is 5 GB: two or three sessions. The
host bound (`MemAvailable` − 6 GB + what running sessions already hold) was 13.6-14.4 GB, so on this
box the slice bound decides.

Two things cap the count before memory does:

- **Every solo lane has `max_open = 1`**, so the five lanes can never run more than five fix sessions
  whatever the budget says. The ceiling of 8 and the 11 GB budget only matter once a lane is allowed
  more than one session (for example `solo-low-deepseek` `max_open = 2`, which uses the OpenCode Go
  plan and not a Claude account). Not proposed here: the owner's call.
- **`account_caps.personal = 4`**: four of the five solo lanes run on personal (top, mid, ci, port),
  so they fill the cap exactly; at the time of measuring personal ran 5 sessions (the 4 solo lanes
  plus a leftover duet session), and `kads why` showed `solo-mid-sonnet BLOCKED at account_cap`.

`kads why` on the scratch copy (proposed block, `KADS_RESOURCES=slice_high=20`, train running):
`solo-low-deepseek` blocked at `memory_budget` (reserved 9.4 GB + its 1.75 GB > budget 5.0 GB, the
arithmetic printed in full), `solo-mid-sonnet` at `account_cap` (personal 5 of 4), the other three
solo lanes at `max_open`, the review lanes at `queue_has_work_for_tiers`, `luna-qa` and `train-sol`
at `quota_window` (codex weekly limit). `kads plan`: 0 starts. `kads config check`: ok.

## Why learning is off

`sessions.memory_peak` is the unit cgroup's `memory.peak`, which counts page cache. On the live
units at 13:55: peaks 2.6, 2.9, 3.0, 3.5 and 7.0 GB against anonymous memory of 0.15-1.35 GB; the
slice held 8.4 GB of which 7.0 GB was cache. A p95 of `memory.peak` would reserve two to five times
what a session holds and admit about half of what the box can carry. Only 7 peaks are recorded yet
(5 on lanes that still exist). Turn `learn = true` on once a cache-free peak is recorded (a WP-C
follow-up: sample `memory.stat` `anon` during the session), or after `kads slots` reserves have been
checked against live `memory.stat` for a few days. Admission itself already uses anonymous memory,
not `memory.current`, for what running sessions hold.

## The service cgroup (kads-zene.service)

Sessions left this cgroup with D-115; it now holds the supervisor (about 0.4 GB) and the merge
train's bar (`train-env.sh`, `-j8` build and the tests). Measured: the cgroup's `memory.peak` was
5.1 GB since the 13:18 restart, with the 13:50 train compiling (`cc1plus` 0.2-0.5 GB each) and 4.4 GB
anonymous at 13:57.

The limits are defined twice today (review P1-4): the unit file says `MemoryHigh=18G` /
`MemoryMax=24G`, and `systemctl set-property` drop-ins in
`~/.config/systemd/user.control/kads-zene.service.d/` (`50-MemoryHigh.conf` 14 GiB,
`50-MemoryMax.conf` 18 GiB) override them. Both were sized when every session ran inside this
cgroup. Proposed: one definition, `MemoryHigh=9G` (a train past 9 GB is throttled and reclaimed, well
above the 5.1 GB seen and the 6 GB `train_gb` admission assumes) and `MemoryMax=12G` (a runaway bar
is killed before it reaches the desktop). Remove both set-property drop-ins and the unit-file lines.
If a later train's `memory.peak` exceeds 6 GB, raise `[admission] train_gb` to it.

## The slice (kads-sessions.slice)

`MemoryHigh=20G` (review number): budget 11 GB idle and 5 GB during a train after the 9 GB build pool
(zene-jobserver, 2 builds x 6 jobs; session builds compile inside the session units, so their memory
is in this slice). `MemoryMax=24G`: 4 GB over the throttle point before the kernel kills inside the
slice. Together with the service's 9G the two throttle points sum to 29 GB of 30.7 GiB, but they are
ceilings, not reservations: admission keeps expected use at budget (≤ 11 GB of reserves + the 9 GB
build pool in the slice; ≤ 6.5 GB in the service while a train runs) and refuses while
`MemAvailable` would fall under the 6 GB floor (12 GB while gaming). CachyOS's oomd generator also
puts `ManagedOOMMemoryPressure=kill` (80 %) on the slice. A more cautious setting is
`MemoryHigh=18G` / `MemoryMax=22G` (budget 9 GB idle, 3 GB during a train).

## Apply

1. Install the `stream/wpa` binary (after review and merge). `kads --version` shows it.
2. Append `policy-admission.toml` to `~/.config/kads/zene/policy.toml`, then
   `kads --home ~/.config/kads/zene config check` (must print `config ok`).
3. Slice: copy `kads-sessions.slice` over `~/.config/systemd/user/kads-sessions.slice`,
   `systemctl --user daemon-reload`, then check
   `systemctl --user show kads-sessions.slice -p MemoryHigh -p MemoryMax` (21474836480 / 25769803776)
   and `cat /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/kads.slice/kads-sessions.slice/memory.high`.
   Running session units are not stopped.
4. Service: `rm ~/.config/systemd/user.control/kads-zene.service.d/50-MemoryHigh.conf ~/.config/systemd/user.control/kads-zene.service.d/50-MemoryMax.conf`,
   delete the `MemoryHigh=18G` and `MemoryMax=24G` lines from `~/.config/systemd/user/kads-zene.service`,
   copy `kads-zene.service.d-30-memory.conf` to `~/.config/systemd/user/kads-zene.service.d/30-memory.conf`,
   `systemctl --user daemon-reload`, and if `systemctl --user show kads-zene.service -p MemoryHigh -p MemoryMax`
   does not yet read 9663676416 / 12884901888, `systemctl --user set-property --runtime kads-zene.service MemoryHigh=9G MemoryMax=12G`
   (runtime only, no new drop-in). No restart needed, so a running train is not interrupted.
5. `kads slots` must start with `admission: budget ... = min(slice MemoryHigh 20.0 GB − build pool 9.0 GB − train ...`;
   `kads why` must name `memory_budget`, `account_cap` or a lane-specific gate, never a bare cap.

Rollback: `[admission] enabled = false` (dispatch returns to `max_concurrent = 5`, the RAM/disk floor
gates and band shares); the systemd files back to 16G/20G and 18G/24G.

## Not verified

- The live supervisor was not run with the new binary; only `config check`, `plan`, `why` and
  `slots` on scratch copies of the config and store (`sqlite3 .backup`).
- The 20G slice was simulated with `KADS_RESOURCES=slice_high=20`; the systemd changes were not made.
- Whether a train's bar stays under 9G/12G across a full run (only the 13:50 train's first part was
  seen, 5.1 GB peak).
- Claude subagent memory (0.25 GB per declared subagent is an estimate, not measured).
