# Deploy note: WP-C (stream/reliability, D-113..D-117)

Nothing here has been applied to the live instance (`~/.config/kads/zene`, `kads-zene.service`).
Steps in order; each is safe to stop after.

## 1. Binary first

1. `cargo build --release -j4` on the merged master; install over `~/.local/bin/kads` (rename into
   place, so the running supervisor keeps its own inode).
2. The binary is `0.2.0` (workspace version bump, D-117). Its store change is an added column
   (`sessions.memory_peak`, added at open, not a numbered migration): the old binary still opens the
   store, so the binary can be rolled back alone.
3. `kads --home ~/.config/kads/zene config check` must print `config ok`.

## 2. Unit file (drop-in), before the restart

Session units need nothing new from the unit file: the supervisor already runs as a user service
(`SYSTEMD_EXEC_PID` is its pid, `DBUS_SESSION_BUS_ADDRESS` / `XDG_RUNTIME_DIR` present; the binary fills them
from `/run/user/<uid>` when missing). Recommended in a new drop-in
`~/.config/systemd/user/kads-zene.service.d/20-session-units.conf`:

```ini
[Service]
# Sessions no longer run inside the service, so a stop waits only for the train and job threads.
TimeoutStopSec=90min
# Keep KillMode=mixed: SIGTERM goes to the supervisor only; session units are in kads-sessions.slice,
# outside this cgroup, and are never signalled by a restart.
```

The service's `MemoryHigh`/`MemoryMax` (18G/24G in the unit, 14/18 GiB in the `user.control` drop-ins,
P1-4) then cover the supervisor and the train only. Put the session budget on the slice instead,
`~/.config/systemd/user/kads-sessions.slice`:

```ini
[Slice]
MemoryHigh=16G
MemoryMax=20G
```

(numbers to settle with WP-A's admission work; per-session `MemoryMax` comes from `sandboxes.toml`
`limits.mem_gb` or `[sessions] memory_max_gb`). `systemctl --user daemon-reload`.

## 3. Config (policy.toml, repo.toml)

- `policy.toml`: nothing is required; `[sessions]` defaults to `mode = "unit"`. Suggested, so every
  session has a ceiling while sandboxes other than `worktree-rw` set no `mem_gb`:
  ```toml
  [sessions]
  memory_max_gb = 8
  ```
- `repo.toml` `[train]`: the alone rerun anchored and serial (D-114):
  ```toml
  alone_command = ". /home/kruzzzzy/.config/kads/zene/scripts/train-env.sh && cd build/tests && ctest -R '{test_re}' -j1 --no-tests=error --timeout 600 --output-on-failure"
  ```
- Optional, for each file that uses a key from this binary: `kads_min_version = "0.2.0"` on the first
  line (`[sessions]`, `alone_command`). Write it only after step 1.
- Proposed, not applied (D-114): run the bar in its own slice with a reservation, so sessions cannot
  starve it:
  ```toml
  bar_command = "systemd-run --user --scope --quiet --slice=kads-train.slice -p MemoryMin=6G -p CPUWeight=400 -- sh -c '. /home/kruzzzzy/.config/kads/zene/scripts/train-env.sh && cmake --build build -j{jobs} && cd build/tests && ctest -j{jobs} --timeout 900 --output-on-failure --no-tests=error'"
  ```
  (the same prefix on `full_build_command` and `alone_command`). Measure one train before keeping it.

## 4. Restart and check

1. `systemctl --user restart kads-zene.service`. The old binary still drains its thread sessions (up to
   `TimeoutStopSec`). The new one starts sessions as units.
2. `journalctl --user -u kads-zene -n 50`: no "sessions run as supervisor threads" line (that line names
   why units are off).
3. `systemctl --user list-units 'kads-s-*'` shows running sessions; `kads agents` shows them as before.
4. The next restart (`systemctl --user restart kads-zene`) returns in seconds unless a train runs; the
   log says "N session unit(s) keep running for the next supervisor" and the new process logs
   "adopted running session unit ...".
5. `sqlite3 -readonly state/kads.db "select id, memory_peak from sessions order by id desc limit 5"`.

## Rollback

- Sessions only: `[sessions] mode = "thread"` in policy.toml (hot reload applies it to new starts), or
  `Environment=KADS_SESSIONS_MODE=thread` in a drop-in and restart. Units already running finish and are
  collected by the supervisor as before.
- Whole binary: put the previous binary back and restart. First stop with `kads stop --drain` (waits for
  the units, so no session is left that the old binary cannot adopt), remove `[sessions]`,
  `alone_command` and any `kads_min_version` lines (the old binary refuses unknown keys), then restart.
  Launch directories under `state/sessions/` are ignored by the old binary; the extra column is harmless.
