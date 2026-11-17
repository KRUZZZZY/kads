# Usage trackers vs the Python usage monitor (2026-11-17)

Owner question: adopt an open-source multi-account tracker only if it gives per-account 5-hour and weekly plan-quota PERCENT for every account KADS gates (personal and work Claude at minimum). Otherwise keep the Python monitor's files as the probe.

**Verdict: KEEP the usage_monitor.py files as the KADS probe. No candidate was adopted.** The reasons are in section 3.

## 1. The current probe (read from source, 2026-11-17)

Code: `~/.local/share/zene-bunny-fix/qwen/usage_monitor.py` (main, lines 91-215) and `qwen/claude_accounts.py` (per-account refresh, lines 147-330).

| Item | Finding |
|---|---|
| Claude, personal | `claude_usage()` (usage_monitor.py:58-62) calls the Anthropic OAuth usage endpoint (`api.anthropic.com/api/oauth/usage`, beta header oauth-2025-04-20) with the token from the default `~/.claude` profile. It returns `five_hour` and `seven_day` percent plus `resets_at`. |
| Claude, work | `claude_accounts.refresh("work")` (claude_accounts.py:300-312) tries the same endpoint with the work profile (`CLAUDE_CONFIG_DIR`, default `~/.local/share/ccam/profiles/work`). If that fails it falls back to `rate_limit_event` lines in recent session logs, and then to a bounded Haiku `claude -p` probe (lines 147-187). It then writes the file and the BRAKE/LIMIT flag files. |
| Codex | Not computed by the monitor. It reads `~/.local/share/codex-banked-reset/state.json` (`last_usage.weekly_remaining_percent`, `weekly_resets_at`), which the separate banked-reset watcher keeps (app-server API, per its README). It has no 5-hour field. KADS has no Codex probe now (Luna pacing removed). |
| OpenCode Go | `GET opencode.ai/zen/go/v1/usage` with the opencode CLI key. It gives rolling, weekly and monthly percent plus status, and rests paid Go models while a window is not ok. It goes to `USAGE.json` `opencode_go`. KADS does not read it. |
| DeepSeek | Only a models.dev listing check for the 1017 model. No quota. |
| Cadence | `zene-usage-monitor.timer`, `OnBootSec=2min`, `OnUnitActiveSec=10min`, runs `zene-usage-monitor.service` (oneshot, `python3 .../usage_monitor.py`, 120 s timeout). The last run was at 17:03 and the next was due at 17:13. |

**Files KADS reads** (`instances/zene/quotas.toml`, `[[probe]] kind = "file"`, both `every = "10m"`, `stale_after_s = 900`):

- `qwen/CLAUDE-USAGE.personal.json` and `qwen/CLAUDE-USAGE.work.json`
- Shape: `{"checked_at": <epoch s>, "usage": {"five_hour": {"percent", "resets_at"}, "seven_day": {"percent", "resets_at"}}, "five_hour_brake_percent": N}`
- The work file is fresh (checked 17:03, five_hour 8%, seven_day 95%).
- Other outputs, not read by KADS: `USAGE.json` (all accounts, plus OpenCode Go), `usage-history.jsonl` (3.5 MB, append-only), `CLAUDE-USAGE-CACHE.<acct>.json`, `CLAUDE-USAGE-PROBE.work.json`.

**Defect found (the personal file is stale).**

- `CLAUDE-USAGE.personal.json` was last written 2026-11-16 10:00, with five_hour 0% and seven_day 100%.
- The cause is in usage_monitor.py:185-189. `claude_accounts.refresh()` runs only for accounts other than personal, so the monitor never writes `CLAUDE-USAGE.personal.json`. The fresh personal figure goes only to `USAGE.json` under `claude_accounts.personal` (five_hour 7%, seven_day 95%).
- The `personal-usage` probe in quotas.toml therefore reads a day-old file. Today this is harmless: personal windows use `on_stale = "assume_ok"`, and the file is older than 900 s.
- It would be wrong if the file ever looked fresh. A "fresh" 100% seven_day would block personal.
- Fix, either one:
  - Point the personal probe at `USAGE.json` with `kind = "json-file"`, `window = "five_hour"`, `used_pointer = "/claude_accounts/personal/five_hour/percent"` and `resets_at_pointer = "/claude_accounts/personal/five_hour/resets_at"` (and the same for `seven_day`). `USAGE.json` has no per-account `checked_at`, so KADS can judge staleness only by file mtime.
  - Or add a personal refresh to the monitor.
- I did not change anything, since I was read-only outside this file.

## 2. Candidates

All data below is from GitHub API and README fetches on 2026-11-17. Anything not confirmed is marked UNVERIFIED.

| Tool | Repo, licence, language | Last release / push | Claude 5h + 7d plan percent? | Multi-account Claude | Machine output | Linux | Credentials and risk |
|---|---|---|---|---|---|---|---|
| token-usage (formerly opencode-usage, Go; also covers OpenCode Go, Codex, others) | `github.com/emmmdty/token-usage` (old URL redirects), MIT, Go | v0.7.1 on 2026-09-16, push 2026-11-04, 1 star, one maintainer | Yes in principle: the README lists Claude with windows "5h / 7d" and OpenCode Go with "5h / Weekly / Monthly". Whether it prints a percent is UNVERIFIED (not stated; colour thresholds are percentages). | UNVERIFIED. Per-provider multi-account is advertised, but the Claude config example has one `creds_path: ~/.claude/.credentials.json` and an account `local`. Pointing it at a second profile such as `.../ccam/profiles/work` was not confirmed. | `quota --json`, `-o file` | Yes | OAuth token read from the Claude Code login (unofficial usage endpoint, same as ours). A one-star tool would read the credentials of both accounts. |
| OpenUsage | `github.com/robinebers/openusage`, MIT, Swift | v0.8.0 on 2026-11-12, 4.6k stars, active | Claude "session" and "weekly" limits; percent shown (its CLI emits `utilization`, `unit: percent`) | Yes, several Claude accounts, each added with its own browser sign-in | `openusage` CLI prints JSON (schema `openusage.limits.v2`) | **No: macOS 15+ only** | It keeps its own tokens in the Keychain and says it never reads other tools' credentials. It is unusable on this CachyOS box. |
| ai-gauge | `github.com/merely04/ai-gauge`, MIT, JS (Bun) | v1.8.0 on 2026-07-06, 1 star; no push in 4+ months | Yes: Waybar module with live 5-hour % and weekly %. | UNVERIFIED. It has one `tokenSource` at a time (`claude-code`, `claude-settings:<name>`, and others). I found no per-account fan-out. | CLI settings only. A JSON status output was not found. UNVERIFIED. | Yes (Waybar) | It reads `~/.claude/.credentials.json` and the opencode auth file. It is a GUI/status-bar tool, so it does not fit a headless gate. |
| codex-usage | `github.com/Liam-Deacon/codex-usage`, MIT, Rust | v0.1.19 on 2026-02-16, 1 star, 9 months stale | Codex only (5-hour and weekly per account). Claude: no. | Codex multi-account only | `status --json`, `--all` | Yes | It stores copies of Codex auth files under `~/.codex-usage/accounts/`. Claude is out of scope. |
| ccusage | `github.com/ryoppippi/ccusage` (moved), MIT | Release date UNVERIFIED (the API call redirected) | **No.** It reports tokens and cost from local logs. `blocks` shows 5-hour billing windows against a self-set limit, not plan percent. | Comma-separated `CLAUDE_CONFIG_DIR` aggregates accounts together (a search snippet, not checked in the repo) | `--json` | Yes | Local logs only, no credentials. It cannot give the plan percent KADS needs. |

Not evaluated in depth: the other trackers that turned up in search (AIUsage, limitai, Toki, codexctl, pacebar, ubos, claude-usage-fleet). I read none of their READMEs, so UNVERIFIED. Several of them read ChatGPT's `wham/usage` endpoint, which is not a public API.

Common risk for every candidate that does report plan percent: they all call the same unofficial Anthropic OAuth usage endpoint that `usage_monitor.py` already calls. Adopting one adds no new data source and adds a third-party binary that holds both accounts' OAuth tokens.

## 3. Verdict and recommendation

| Candidate | Per-account 5h and weekly plan % for personal and work Claude | Decision |
|---|---|---|
| token-usage | Claimed for Claude 5h/7d, but a second Claude profile is UNVERIFIED, and it needs a binary installed (not allowed in this task) | Do not adopt. Re-check once the multi-profile question is settled. |
| OpenUsage | Meets the data bar, but macOS only | Rejected |
| ai-gauge | One credential source at a time, UI-bound, stale since July | Rejected |
| codex-usage | Codex only | Rejected |
| ccusage | Tokens and cost only | Rejected |

**KEEP the Python monitor's files as the probe.** Why:

- The monitor already gives exactly the bar (per-account 5h and 7d percent plus reset) for both Claude accounts.
- No candidate gives more for Claude than it does.
- The monitor has the work-profile fallback chain (session `rate_limit_event`, then a CLI probe) that none of the candidates have.
- Switching would add a dependency on a one-star tool that reads both OAuth tokens.

**What would be gained by token-usage:** a maintained, single-purpose Go binary, and OpenCode Go and Codex 5h windows in one JSON. This is not needed, because KADS gates only Claude.

**What would be lost:** the fallback chain, the brake and limit flag files that qwenfix honours, the notifications, and the history log.

**Cutover consequence.**

- `zene-usage-monitor.timer` and `zene-usage-monitor.service` (user units in `~/.config/systemd/user/`) **must NOT be stopped or masked at cutover.**
- KADS reads `CLAUDE-USAGE.work.json` (and `CLAUDE-USAGE.personal.json`) and has no built-in OAuth or HTTP probe (CONFIG.md D-04).
- `spec/CUTOVER.md` lines 364-368 already says to keep it running. The line that suggests `systemctl --user stop zene-usage-monitor.timer` as a last pipeline step should not be run. Check that line against this finding.
- The monitor also does other jobs (OpenCode Go resting, the Luna weekly stop file, the bug ranking). Stopping it would break those too.

**If the files go stale:**

- The windows use `stale_after_s = 900`. The monitor runs every 600 s, so one missed run is tolerated and two are not.
- For work, `on_stale = "use_last"`: KADS keeps gating on the last known five_hour and seven_day percent.
  - Risk: a last value below 40% keeps work dispatchable while real usage climbs.
  - Risk: a last value above 40% keeps work blocked until a fresh file appears. That is the safe direction.
  - KADS's own urgent and brake logic should still apply the 40% five-hour brake to the last value.
- For personal: `assume_ok`, plus the stale file described in section 1. Personal is effectively ungated by this probe today.
- Recommended action: fix the personal probe (section 1) before cutover, and have `kads doctor` or the existing stale warning notify the owner when the work file is older than 30 minutes.
