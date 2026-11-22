# Solo drivers instance proposal, 2026-11-22 (D-122..D-127)

Owner directive 2026-11-22: duets (KADS-run lead/worker pairs) are replaced by lanes with ONE driver that
starts its own, strictly weaker subagents. Haiku never drives. Matrix: Opus drives with Sonnet and Haiku
subagents; Sonnet drives with Haiku; DeepSeek drives with a Haiku delegate (the owner's exception).

Not applied. Nothing in `~/.config/kads/zene` was changed.

## Files

| File | Goes to | What changes |
|---|---|---|
| `providers.toml` | `providers.toml` | `strength` / `strength_by_effort` on Opus, Sonnet, Haiku and DeepSeek (AA index per effort, 2026-11-22, see the file header); `driver = false` on Haiku; `cost_cap_usd` 60 on Opus and 30 on Sonnet (a solo session's bound, passed as `--max-budget-usd`; Opus-led duets averaged 27 and peaked at 55 since 2026-11-15, Sonnet-led 7-10, p90 16-25); `[[subagent_exception]] deepseek-haiku`. Nothing else. |
| `lanes.toml` | `lanes.toml` | The enabled lanes. Review, triage and supervision lanes as in the 2026-11-21 proposal (with its `glm-qa`). New: `solo-top-opus`, `solo-mid-sonnet`, `solo-low-deepseek`, `solo-ci-opus`, `solo-port-sonnet`. |
| `lanes.d/disabled.toml` | `lanes.d/disabled.toml` | The 2026-11-21 disabled list, plus every duet lane that ran (`duet-top-opus-haiku`, `duet-top-opus-deepseek`, `duet-mid-sonnet-haiku`, `duet-mid-sonnet-deepseek`, `duet-low-deepseek-haiku`, `duet-deepseek-deepseek`) and `ci-deepseek` / `port-deepseek`, unchanged but `enabled = false`. |
| `prompts/solo-driver.md`, `prompts/solo-subagent.md` | `prompts/` | New: the driver's standing delegation section (`driver_prompt`) and the subagents' instructions. Same text as `examples/zene/prompts/`. |

The lane files are built on `spec/instance-proposals/2026-11-21/` (the `lanes.d` split, `glm-qa`, the
`overflow` flag, `any_tier` cleanup). Applying these files therefore also applies that proposal's lane
changes; its step 2 (`kads doctor migrate-stuck`) is separate and not part of this one.

| Lane | Driver (old lead) | Subagents (strength) | Lane strength | Band | Account | max_open |
|---|---|---|---|---|---|---|
| solo-top-opus | Opus 5.5 medium (opus-medium) | Sonnet high (42), Haiku high (30) | 48 | top | personal | 1 (was two lanes of 1; raise to 2 once it runs right) |
| solo-mid-sonnet | Sonnet 5.5 high (sonnet-high) | Haiku high (30) | 42 | medium | personal | 1 (was two lanes of 1; raise to 2 once it runs right) |
| solo-low-deepseek | DeepSeek V4.1 Flash (deepseek-flash) | Haiku high (30), delegate on `personal`, 8 calls, exception `deepseek-haiku` | 33 | bottom | opencode-go | 1 |
| solo-ci-opus | Opus 5.5 medium (ci-deepseek: opus-deepseek) | Sonnet high, Haiku high | 48 | top, band_exempt | personal | 1 |
| solo-port-sonnet | Sonnet 5.5 high (port-deepseek: sonnet-deepseek) | Haiku high | 42 | medium, band_exempt | personal | 1 |

Every solo lane needs `ram_gb = 5` (a Claude driver with background subagents runs up to three Claude
processes). The delegate's `timeout_s` is 1200: the DeepSeek driver prints nothing while it waits, and
opencode-go's `quiet_s` is 1500 (config check requires `timeout_s + 180 <= quiet_s`).

`solo-low-deepseek` runs on the `opencode-go` account (the duet ran on `personal`), so it keeps working
while personal is limited; its Haiku delegate then answers "unavailable until <time>, do the work
yourself". Haiku at high (30) is below DeepSeek at its default (33), so the pair passes the strength
rule without the exception; the lane names it anyway so the owner's permission is recorded and a later
Haiku effort raise (xhigh 35, max 36) stays legal.

## Checked (2026-11-22, binary from `stream/solo`)

On a copy of `~/.config/kads/zene` (config files) and a `sqlite3 .backup` of `state/kads.db`:

- Live copy as it is: `kads config check` ok (warnings: eight enabled lanes without strength, D-120/D-121
  notes); `kads plan`: one start, 4919 on duet-low-deepseek-haiku (own rework).
- With these files: `kads config check` ok, `config ok (77b33c49ed7a)`; the strength and review-coverage
  warnings are gone (remaining: an expired pause window, train-sol max_open, the in-process sandbox).
  `kads plan`: one start, 4919 on solo-low-deepseek as opencode-go (unowned rework: its duet lane is off);
  the other solo lanes are held only by `global_cap` (3 fix sessions: two duet-deepseek-deepseek sessions
  were running in the copy). `kads why --unit new-p9-438` / `new-p9-455` (precheck, held by disabled duet
  lanes): dispatchable.
- `crates/kads-cli/tests/solo_proposal.rs` loads `instances/zene` with these files laid over it and checks
  the lanes, their strengths, and the command lines below.

What a session runs (argv from that test; sandbox prefix not shown):

```
claude --agents <run>/agents.json --disallowedTools=Agent(claude),Agent(claude-code-guide),Agent(Explore),Agent(fork),Agent(general-purpose),Agent(Plan),Agent(statusline-setup),Agent(web-fetch) --settings <run>/solo-settings.json --setting-sources "" --max-budget-usd 60 -p --model claude-opus-5-5 --effort medium --output-format stream-json --verbose --tools Read,Edit,Write,Bash,Grep,Glob,Agent --permission-mode bypassPermissions --disable-slash-commands --strict-mcp-config
  solo-settings.json: PreToolUse hook on Agent|Task -> "<kads> agent-budget --state <run>/agent-budget.json --limit sonnet=5 --limit haiku=5"; env CLAUDE_CODE_DISABLE_CLAUDE_MDS=1, CLAUDE_CODE_DISABLE_AUTO_MEMORY=1
opencode run --standalone --pure --auto --format json --dir <worktree> --model opencode-go/deepseek-v4.1-flash
  with OPENCODE_CONFIG_CONTENT = the provider's JSON + "mcp": {"kads_delegate": {"type": "local", "command": ["<kads>", "delegate-relay", "--socket", "<run>/delegate.sock"], "enabled": true, "timeout": 1320000}}
delegate call (built by the same adapter from the broker's request; not captured by the test):
  claude -p --model claude-haiku-5-5 --effort high --output-format stream-json --verbose --tools Read,Edit,Write,Bash,Grep,Glob --permission-mode bypassPermissions --safe-mode --strict-mcp-config   (claude-session jail, CLAUDE_CONFIG_DIR of personal, cwd = the unit's worktree, the session's env)
```

## Order

0. Back up: `cp -a ~/.config/kads/zene/{providers,lanes}.toml` to `*.bak-20261122-solo` (and
   `lanes.d/` if the 2026-11-21 proposal is already in), and `sqlite3 state/kads.db ".backup ..."`.
1. Deploy the `stream/solo` binary first. The running 0.2.0 binary rejects every new key
   (`driver`, `[[subagent_exception]]`, `[[lane.subagent]]`, `driver_prompt`: unknown fields), so with the
   old binary the watcher would keep the old config and log `config_rejected`. The new binary loads the
   current live config unchanged (checked above).
2. Stage the files in a copy of the home and check them there:
   `kads --home <staging> config check` must say ok.
3. Copy `prompts/solo-driver.md` and `prompts/solo-subagent.md` into `~/.config/kads/zene/prompts/`.
4. Copy `providers.toml`. It loads with the current lanes (no enabled lane is Haiku-led), but it turns on
   strength promotion (D-106) for the duet lanes at once; do step 5 right after.
5. Copy `lanes.d/disabled.toml` and then `lanes.toml`. Between the two copies the set has duplicate lane
   names and is rejected (`config_rejected`, last good kept): expected, harmless. Then `kads reload`.
6. Verify: `kads config check` (ok, no "has no strength" warning), `kads plan`, `kads why solo-top-opus`,
   `kads why --unit new-p9-438` (and the other units the duet lanes held: `new-p9-455` precheck;
   `3410`, `new-p10-5` queued on ci-deepseek; reworks 4919, Q050-235.2, Q050-316.2, new-p12-221-port).
   Sessions already running on duet lanes finish under their duet runner.
7. Watch the first solo sessions: `<run>/agents.json` (Claude) or `<run>/delegate/calls.jsonl`
   (DeepSeek), `<run>/subagents.json`, the `supervisor` event "<lane> session N subagents: ...", and the
   `subagent:<name>` rows in `kads task <unit>`.

## Rollback

- Lanes only (recommended): restore `lanes.toml` and `lanes.d/` from the backup (or set the duet lanes'
  `enabled = true` in `lanes.d/disabled.toml` and `enabled = false` on the solo-* lanes), then
  `kads reload`. Keep the new `providers.toml`: no live duet lane is Haiku-led, and once units carry a
  strength floor (D-106, `min_strength` in the unit JSON) the lanes need strengths to take them. With
  these strengths the duet lanes rank as before (opus-haiku 48, sonnet-* 42, deepseek-haiku 33).
- Everything: restore `providers.toml` too. Any unit promoted in the meantime keeps its floor and then
  waits for "a lane stronger than N" that no longer has a strength; clear those floors by hand
  (`sqlite3 state/kads.db "select id from units where json_extract(json,'$.min_strength') is not null"`,
  0 on the 2026-11-22 copy).
- Binary: roll the config back first; the 0.2.0 binary refuses the new keys.

## Risks and what was not checked

- **Strength promotion goes live (D-106).** With strengths set, an escalation promotes the unit to a
  strictly stronger lane: bottom 33 -> medium 42 -> top 48; a unit failing on a top lane (48) has no
  stronger lane and goes to the ladder's terminal rung (defer / human). Before, escalation only stepped
  the tier.
- **No overflow lane.** `duet-deepseek-deepseek` (the `when = account.personal.limited` fallback) is off
  with the other duets; while personal is limited only `solo-low-deepseek` and the review lanes run.
  A solo DeepSeek overflow lane can be added later if wanted.
- **Claude sessions with subagents are not in `--safe-mode`** (`--safe-mode` drops `--agents`). They run
  with `--setting-sources ""` (no settings files of the worktree or the login), CLAUDE.md and auto
  memory switched off through the settings file, and `--disable-slash-commands`; Claude Code's built-in
  plugins (seen in the 2.1.330 init event) still load.
- **Subagent limits now block the account** when they name a window (five-hour, weekly) and the account's
  fresh samples do not rule it out (D-128): today personal's seven_day is at 100% until 2026-11-26, so the
  Claude solo lanes on personal hold (or fail over to work, as the duets did) until then.
- **Haiku's 100K context cap is not enforced inside a Claude session** (the per-start budget bounds how
  many Haiku contexts a session opens, not their size): the adapter applies caps to the
  driver's own requests only. Delegates (DeepSeek lane) do run under Haiku's `context_cap = 100000`, but
  without the duet profile's `HAIKU_AUTOCOMPACT`; a delegate past 100K is killed and the driver is told.
- **DeepSeek's `cost_cap_usd = 3.0`** now caps a whole solo fix session (a duet turn was one session).
- Not run for real: a full solo fix session on either driver in its jail (no model was called for a
  unit). Verified on this box instead (outside the jails): `--agents <file>`, the
  `--disallowedTools=Agent(...)` form (a denied built-in is refused), the Agent tool name, per-model
  `modelUsage`, the exact Claude argv above with `--setting-sources ""`, `--settings` and
  `--max-budget-usd` (the `kads agent-budget` hook let one start through, refused the second and `fork`,
  a `.claude/settings.local.json` hook did not run, a CLAUDE.md instruction was not followed) (claude
  2.1.330); OpenCode
  2.2.6 starting `kads delegate-relay` from `OPENCODE_CONFIG_CONTENT` and calling the tool through its
  code mode (`tools.kads_delegate.delegate_haiku`), including a 130 s call, outside the jail. Not
  verified: the relay inside `opencode-jail` (the binary is mounted read-only through `KADS_BIN`, the
  socket is in the run directory, which the jail binds read-write), the budget hook inside the
  claude-session jail (the binary is mounted the same way, the state file is in the run directory),
  whether `--max-budget-usd` stops a session cleanly when reached, the agent `effort` field's effect (it
  is in the 2.1.330 agent schema and passed to the agent's run; not measured), and the exact stream shape of a subagent that hits a usage limit (read from
  `task_notification` status/summary and rejected rate-limit events; a miss means the subagent's model
  or account is not settled, never that the driver fails).
