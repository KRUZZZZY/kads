# Work-account guard instance proposal, 2026-11-22 (D-130..D-133)

Owner request, verbatim: "have the work account run after the personal runs out, but not so that it
takes up my 5 hour usage during any weekday from 9-5, and so that it doesn't run out of weekly usage
before tuesday at 5pm".

Not applied. Nothing in `~/.config/kads/zene` was changed except check 14 in
`scripts/pipeline_checks.py` (allowed; backup `scripts/pipeline_checks.py.bak-20261122-workguard`).
It returns SKIP until this proposal is applied.

The proposal needs the binary from `stream/workguard`. The installed binary rejects
`[[account.protect]]` and `[account.weekly_reserve]` as unknown keys.

## Files

| File | Goes to | What changes |
|---|---|---|
| `accounts.toml` | `accounts.toml` | work: `[[account.protect]]` Mon-Fri 09:00-17:00 Europe/London; `[account.weekly_reserve]` on (rate 2.4 %/protected h floor, margin 5 %, learn); `brake_five_hour_pct` 40 -> 100. The failover edge comments say the choice is made per session start. Nothing else. |
| `quotas.toml` | `quotas.toml` | The work `five_hour` window loses its own `brake_pct = 40.0`. That key takes precedence over the account's `brake_five_hour_pct` (`kads-quota/src/admit.rs`, `window_brake`). Raising only the account value would change nothing. Comments only otherwise. |
| `test_work_guard.py`, `test_work_guard.accounts.toml` | optional, `scripts/` | Tests for check 14 (5 tests). Run: `python3 test_work_guard.py <dir holding test_work_guard.accounts.toml renamed accounts.toml>`. Not needed to apply. |

## Decision for the owner to confirm: the 40 % brake goes

The 40 % five-hour brake (owner 2026-11-15) was there to leave the owner room on the work account.
The protect rule now does that job, and does it more exactly:

- KADS starts nothing on work whose usage could count in a five-hour window that overlaps Mon-Fri
  09:00-17:00. At 09:00 the owner always starts a fresh five-hour window that KADS has not touched.
- Outside those hours, and at weekends, KADS may use the five-hour window to 100 %.

With the brake kept at 40, KADS would also stop at 40 % in the evenings and at weekends, when nobody
else is using the account. **To keep the brake as well, leave `brake_five_hour_pct = 40.0` in
`accounts.toml` and `brake_pct = 40.0` in the work `five_hour` window of `quotas.toml`.** The protect
rule and the reserve work either way.

## What the guard does

1. **Personal first (D-130).** Found: failover was sticky per unit. The first start of a unit through
   `personal -> work` set `unit.failover_account = "work"` (`kads-job/src/run.rs`,
   `pin_failover_account`). `choose_account` then sent every rework of that unit to work while personal's
   edge existed, even with personal healthy (`kads-quota/src/admit.rs`; D-02 "nothing rotates back
   automatically"). Now the account is chosen at every session start: personal whenever it is admitted,
   work only while personal is quota-blocked and work itself is admitted. After personal's weekly
   reset (Thursday 03:00) new sessions go back to personal. Running sessions are never moved. A rework
   resumes its old session only on the account that session ran on.
2. **Protected hours (D-131).** Gate `account_protect`. Rules (a)-(d) use the lane's sandbox wall
   (`claude-session`: 3h). As a backstop, a session still running at its deadline is cancelled. The
   cancel is clean, it is not counted, and it is recorded as a `supervisor` event. The deadline is the
   current window's reset, or the start plus 5h, if that is before 09:00. Otherwise it is 5h before
   09:00. This catches a duet run longer than one call's wall.
3. **Weekly reserve (D-132).** Gate `weekly_reserve`. Reserve = 5 % + 2.4 %/h x protected hours left
   before work's `seven_day` reset (Wednesday 00:00 UTC). After Tuesday 17:00 only the 5 % margin is
   kept. The rate is learned from clean protected days (no KADS session on work), and 2.4 is the floor
   until there are three such days.

`kads why` names the gate, the rule and the next allowed time. `kads quota show` prints the protect
window, the next protected interval, the rate and its source, the protected hours left and the reserve.

What it means in practice: by the store's numbers the owner uses about 2.4 % of the work week per
protected hour (about 19 % a day). After the Wednesday reset the reserve is 5 + 2.4 x 40 = 101 %, so
KADS does not use work early in the week. The week's used % up to which KADS may start work sessions
is 18.2 % at Wednesday 17:00 (32 protected hours left), 37.4 % at Thursday 17:00 (24 h), 56.6 % at
Friday 17:00 and over the weekend (16 h), 75.8 % at Monday 17:00 (8 h), and 95 % after Tuesday 17:00.
On Sunday 2026-11-22 at 12:38 the week was 48 % used, under the 56.6 % line.

## Checked (2026-11-22, debug binary from `stream/workguard`)

A scratch home was made from the live config (no `state/`, `runs/`) plus a `sqlite3 .backup` copy of
`state/kads.db`, with these two files copied over it.

- `kads --home <scratch> config check`: `config ok (26a5df6e3845)`, with the same warnings as the
  live config (`config ok (4b229ded193a)`) and no new ones.
- `kads --home <scratch> --now 2026-11-22T12:38:00Z quota show` (work section):

  ```
  protected 09:00-17:00 Mon-Fri Europe/London (owner's working hours)
  next protected hours Mon 11-23 09:00 - Mon 11-23 17:00
  weekly reserve: rate 2.40%/protected h (floor); 16.0 protected h left before the reset Wed 11-25 00:00 -> reserve 43.4% (margin 5.0%), KADS may use the week to 56.6% (now 48.0%)
  ```

- `kads why` at simulated times (`--now`). Each scenario used a fresh copy of the store, with the
  operator's manual block on work cleared and these samples entered with `kads quota sample`:
  personal five_hour and seven_day at 100 %, plus the work numbers shown. All seven enabled Claude
  lanes on personal behave the same way. Lane `duet-top-opus-haiku`:

  | Simulated time | work five_hour | work seven_day | Result |
  |---|---|---|---|
  | Mon 08:00 | no window | 50 % | `account_protect`: "... failover to work refused: work protected 09:00-17:00 Mon-Fri Europe/London (owner's working hours): no five-hour window is active; one started now would end Mon 11-23 13:00, after the protected start Mon 11-23 09:00; next start allowed after Mon 11-23 17:00" |
  | Mon 04:30 | no window | 50 % | `account_protect`: "... one started now would end Mon 11-23 09:30 ...; next start allowed after Mon 11-23 17:00" |
  | Mon 04:30 | resets 08:00 | 50 % | admitted: a lane starts "on work via failover from personal" |
  | Mon 04:30 | resets 06:00 | 50 % | `account_protect`: "a session (wall 3h00m) would outlast the five-hour window resetting Mon 11-23 06:00; next start allowed after Mon 11-23 17:00" |
  | Mon 12:00 | no window | 50 % | `account_protect`: "inside protected hours; next start allowed after Mon 11-23 17:00" |
  | Mon 17:05 | no window | 50 % | admitted: starts on work via failover |
  | Mon 17:05 | no window | 80 % | `weekly_reserve`: "work weekly reserve: seven_day at 80% >= 75.8% (reserve 24.2% = margin + 2.40%/h (floor) x 8 protected h left ...)" |
  | Tue 16:00 | no window | 85 % | `account_protect` (inside); the reserve alone would allow 92.6 % |
  | Tue 17:30 | no window | 90 % | admitted: starts on work via failover |
  | Tue 17:30 | no window | 96 % | `weekly_reserve`: "seven_day at 96% >= 95.0% (reserve 5% ... x 0 protected h left ...); next start allowed after 11-25 00:00 UTC" |

## Apply

1. Install the `stream/workguard` binary, the same way as for any KADS update (not done here).
2. Copy `accounts.toml` and `quotas.toml` to `~/.config/kads/zene/`, keeping the brake lines if you
   keep the brake (see above). Back up the current files first.
3. `kads config check`. Then `kads quota show` (look for the protect and reserve lines under work) and
   `kads why` (on a weekday between 09:00 and 17:00, the personal lanes say why work is refused).
4. The live manual block on work ("Protect owner's Monday 09:00-17:00 five-hour usage until the
   work-hours guard (stream/workguard) is deployed", until Mon 11-23 17:00) can be cleared with
   `kads account unblock work --kind manual` once 1-3 are done, or left to expire.

## Not covered

- Usage that a KADS session's side runs on work is not in `sessions.account`, so the learner and check
  14 cannot see it. An example is the Haiku worker of a lane whose own account is not anthropic, which
  runs on the provider's `default_account = "work"`. The gates and the backstop still cover it: they
  check side accounts. On this instance today no enabled lane has such a side.
- Work's `seven_day` samples stopped from 2026-11-20 14:45 to 2026-11-22 10:41. The newest one in
  the copy (10:51) was 1h47m old at 12:38. While the probe is dead, D-112 holds work as limited,
  with or without this proposal.
