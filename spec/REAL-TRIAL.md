# Real trial: one unit through the code-review pipeline

Status: runbook only. Nothing in this file has been run. Every step that starts a model session is
for the owner to run by hand, under supervision. Written 2026-11-16 from the code in this tree
(adapters, examples/pipelines/code-review, D-33, D-41, D-42, OPERATIONS.md). Where the code and the
example disagree, this file says so.

Conventions used below:

```
export KADS=/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-queue/target/debug/kads
export T=$HOME/.config/kads/trial      # the trial instance home
export R=$HOME/kads-trial/repo         # the scratch clone of the target repository
```

Every command passes `--home ~/.config/kads/trial` explicitly, so `$T` is only used in paths.
- `/ABS/...` marks a path you must fill in with an absolute path. Nothing in this runbook assumes a
  binary is on PATH: `haiku-exec`, `luna-exec` and `clef-run` were all absent from PATH on this box
  when checked (2026-11-16, `command -v`).

## 0. Scope and safety

- **Scratch clone, not a live tree.** Work only on a fresh clone of the target repository at `$R`.
  Set `repo.path` to `$R` (section 2). Never point the trial at the product tree or at any repo that
  a live pipeline (the Python loops under `~/.local/share/zene-bunny-fix/`) also works on.
- **Throwaway fix base.** Create a branch `trial/fix-base` in `$R` and use it as `base_branch` and
  `fix_base`. Nothing merges to `main`.
- **CI and pushes off.** Remove the remote so nothing can push: `git -C $R remote remove origin`.
  KADS does not push (OPERATIONS.md section 10), but a missing remote makes a push impossible.
  Leave `ci` jobs disabled in `policy.toml` (section 2). Do not run `gh` in this trial.
- **One unit.** The scan can record several findings, and each becomes a child fix (section 5.4). The
  trial holds all but one. Integrate and supervise are disabled (section 2.7), so a unit stops after
  review.
- **Supervised.** Run one step at a time (`run --once`), read the state between steps, and be ready
  to stop (section 5.6). Nobody should leave `kads run` going unattended.
- **Budget cap.** Set a per-session cost cap on the Anthropic model (section 2.3). The Codex (Luna)
  adapter cannot enforce a cost cap (section 3.5), so the owner's own tally is the cap for Luna: stop
  the run when the sum of `session_end` costs and Luna token counts passes the limit you set for the
  trial, and write that limit down before you start.
- **Model scope.** The trial runs Luna (scan and review), Clef (triage) and Opus (fix lead). Sonnet
  and Sol are kept off by disabling their lanes. The DeepSeek partner is removed from the Opus duet
  (section 2.6), so no paid DeepSeek session starts.

## 1. Prerequisites

1.1 Build the binary (targeted, `-j2`, per the repo rules):

```
cd /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-queue
cargo build -p kads-cli -j2 > target/worker-logs/trial-build.log 2>&1; echo EXIT=$?
```

1.2 Create the NEW trial instance. The directory must not exist yet, because `init` never deletes
and refuses to overwrite without `--force`:

```
test ! -e ~/.config/kads/trial && echo FRESH
$KADS --home ~/.config/kads/trial init --template code-review
$KADS --home ~/.config/kads/trial config check
```

Expected from `init`: a file list and `config ok`. Warnings are normal here. The README says clef has
no sandbox profile, but `agents.toml` sets `sandbox = "read-only-scan"` on clef. Trust the file, and
let `config check` settle it.

1.3 Create the scratch clone and the throwaway branch (needs a git repository with a commit to
clone; `/ABS/PATH/TO/SOURCE-REPO` is the repository you are trialling on):

```
mkdir -p ~/kads-trial && git clone --no-hardlinks /ABS/PATH/TO/SOURCE-REPO ~/kads-trial/repo
git -C ~/kads-trial/repo remote remove origin
git -C ~/kads-trial/repo checkout -b trial/fix-base
git -C ~/kads-trial/repo status --short          # expect no output
```

1.4 Sandbox self-checks. Both must pass. Run them after section 2.2 has set `repo.path`, because the
check writes inside the worktree of that repo:

```
$KADS --home ~/.config/kads/trial sandbox test worktree-rw
$KADS --home ~/.config/kads/trial sandbox test read-only-scan
```

Both sandboxes use backend `bwrap` (`/usr/bin/bwrap` is present here). The self-check result is the
answer. If either profile fails, stop: no session may start on it.

## 2. Fill in providers, accounts and the trial scope

Edit the files in `~/.config/kads/trial/`. Never put a secret, token or API key in any of them: only
config directory paths and command paths go in. Run `config check` after each file.

### 2.1 Provider commands (`providers.toml`)

The adapter takes the program from the provider's `command`. The example sets none for `anthropic`
and `openai-codex`, so the sessions would start an empty program.

| Provider (file, block) | Key to add or change | Put here | Why |
| --- | --- | --- | --- |
| `anthropic` (`[[provider]]`, `adapter = "claude"`) | add `command = ["/ABS/haiku-exec"]` | absolute path to the `haiku-exec` wrapper | `claude.rs` builds its argv from `req.command`; the example has none |
| `openai-codex` (`[[provider]]`, `adapter = "codex"`) | add `command = ["/ABS/luna-exec"]` | absolute path to `luna-exec` | `codex.rs` launches the wrapper; the example has none |
| `ollama-local` (`[[provider]]`, `adapter = "clef"`) | nothing to add: adapter `clef` has no command. The endpoint is `url` (default `http://127.0.0.1:11434/v1/systemone`) | the Clef host, only if it is not that default | See **Clef contract** below. The old `clef-run` command was never built and is gone. |
| `opencode-go` (`[[provider]]`, `adapter = "opencode"`) | add `command = ["/home/kruzzzzy/.local/bin/opencode", "run"]` only if the DeepSeek partner stays (section 2.6 removes it, so for this trial leave this block alone) | | with no placeholders in `command`, the adapter appends its default tail `--format json --model {model} --session {resume}` (`opencode.rs` `DEFAULT_TAIL`), so `step_finish` lines are printed. Do not add `--format json` yourself. |

Leave `command` empty on anything the trial does not run. Check the wrapper paths with
`ls -l /ABS/haiku-exec /ABS/luna-exec /ABS/clef-run` before `config check`.

Extra arguments (the MCP config flags a session gets) are placed by `place_extra` in
`crates/kads-adapters/src/lib.rs`. Without placeholders they go right after the provider command and
before the default tail. In a template (a command with its own `{` placeholders) they go right after
the program, and a trailing `-` stays last. The command adapter gets two environment variables for its
MCP server: `KADS_MCP_CONFIG` (the path of the written `kads-mcp.json`) and `KADS_SESSION` (the session
token). This contract is UNVERIFIED: it is this repository's own, and no real `clef-run` has been checked
against it. Confirm it with the wrapper before the trial depends on it.

### 2.2 Repository (`repo.toml`)

| Key | Set to |
| --- | --- |
| `[repo] path` | `"/home/kruzzzzy/kads-trial/repo"` (the scratch clone, not a product tree) |
| `[repo] base_branch` | `"trial/fix-base"` |
| `[repo] fix_base` | `"trial/fix-base"` |
| `[commands] build`, `test`, `test_focused` | the commands that exist in the scratch clone (the example uses `make`; replace them if the repo has no Makefile) |

### 2.3 Models (`providers.toml`, `[[model]]` blocks)

| Model | Key | Value for the trial | Enforced by |
| --- | --- | --- | --- |
| `claude-opus-5-5` | `cost_cap_usd` | add, e.g. `2.0` (a USD ceiling per session, set by you) | `claude.rs:170` cancels a session whose `total_cost_usd` passes it |
| `claude-sonnet-5-5` | none | not used (integrate is disabled) | |
| `claude-haiku-5-5` | none | not used | |
| `gpt-6-luna` | none possible | the codex adapter has no cost check (`codex.rs`: `enforces_caps()` is false) | the owner's tally only (section 0) |
| `gpt-6.1-sol` | none | not used (supervise is disabled) | |
| `clef-flash` | `cost_cap_usd` optional | only enforced if the wrapper prints `cost_usd` on its usage lines (`script.rs:84`) | |
| `opencode-go/deepseek-v4.1-flash` | leave as is | not used (partner removed) | |

Prices: no `price` table is needed for the trial. The claude adapter takes the `total_cost_usd` the
CLI reports and uses `price` only when a result has none (`claude.rs:28-31`). Do not trust the
example comment that `paid = true` makes spend "tracked against cost_cap_usd": CONFIG.md line 273
says `paid` is parsed and not acted on, and `cost_cap_usd` is a per-session cap (CONFIG.md line 274).

### 2.4 Accounts (`accounts.toml`)

| Account | Key | Put here |
| --- | --- | --- |
| `work` | `config_dir` | a Claude config directory that already holds a login, for example `"/ABS/PATH/TO/trial-claude-config"`. `kads` does not create it and refuses the default `~/.claude` unless `allow_default_dir = true` (`adapter.rs` `check_account`). |
| `work` | `brake_five_hour_pct` | `90.0` for the trial (the example has `100.0`, which never brakes) |
| `codex`, `opencode-go`, `ollama-local` | nothing | they have `check_config_dir = false` already |

Nothing in `accounts.toml` may hold a key or token. The Codex login lives where the Codex CLI keeps it.

### 2.5 Policy and schedule

- `policy.toml` `[global]`: `max_concurrent = 1` and `max_reviews = 1` for the trial.
- `policy.toml`: turn off every `ci` job. The policy's `ci.enabled` must be `false`.
- `schedule.toml`: check the file with `grep -n enabled ~/.config/kads/trial/schedule.toml`. Disable
  any job that pushes, notifies or dispatches on a timer. The trial only uses `run --once` and `submit`.
- Notifications: find any notify command in the trial files with
  `grep -rn -i notify ~/.config/kads/trial/*.toml` and disable it. Test with `$KADS --home ~/.config/kads/trial notify --check`
  only after you have decided where a test line may go.

### 2.6 Remove the DeepSeek partner (`agents.toml`)

In `[[agent]] name = "opus-deepseek-duet"` delete the `[[agent.subagent]]` block whose
`name = "partner"` runs `opencode-go/deepseek-v4.1-flash`. Leave the `verifier` block; it is offered
only when `unit.files_changed > 5`, which nothing sets. The lead prompt (`agents/duet-lead.md`) may
still mention a partner. If the lead then tries to call it and fails, record that as a result, not
as a reason to re-enable DeepSeek.

### 2.7 Keep integrate and supervise off

```
$KADS --home ~/.config/kads/trial lane disable integrate-lane
$KADS --home ~/.config/kads/trial lane disable supervise-lane
$KADS --home ~/.config/kads/trial config check
```

A unit that passes review then waits at integrate. That is the intended stop. `kads why --unit <ID>`
will say so. Re-enable the lanes only in a later trial with the owner's go-ahead.

### 2.8 Tiers

The fix lane takes only units tiered `bug-easy`, `bug-medium` or `bug-hard` (`lanes.toml`, fix-lane
`tiers`). If triage gives a child another tier, the fix never starts and `kads why --unit` says so.
Record the tier triage assigned.

## 3. Verify the assumed CLI formats first

Nothing below has been checked against the real CLI. Each check runs one small thing by hand. A
check that spends tokens says so. Save raw output under `~/kads-trial/format-check/`, not under the
repository. Each entry says what the adapter assumes (file:line) and what to look for.

### 3.1 Claude stream-JSON (`claude.rs`, `on_line`, `on_assistant`, `on_result`, `on_rate_limit`)

The adapter assumes:

- `type: "assistant"` lines with `message.id` (used to count each message once, `on_assistant`),
  `message.usage.input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`,
  `output_tokens`, and `parent_tool_use_id` for sub-agent messages.
- `type: "result"` with `session_id`, `result`, `usage.output_tokens`, `total_cost_usd`, `is_error`,
  `api_error_status` (429 means rate limited).
- `type: "rate_limit_event"` with `rate_limit_info.status == "rejected"`, `rate_limit_info.rateLimitType`
  and `rate_limit_info.resetsAt` (Unix seconds).

Check (costs a few tokens, real session):

```
mkdir -p ~/kads-trial/format-check
CLAUDE_CONFIG_DIR=/ABS/PATH/TO/trial-claude-config claude -p "Reply with OK." --output-format=stream-json --verbose > ~/kads-trial/format-check/claude.jsonl 2>&1; echo EXIT=$?
python3 -I -c 'import json,sys
for l in open(sys.argv[1]):
    l=l.strip()
    if not l: continue
    try: v=json.loads(l)
    except Exception as e: print("NOT JSON:", l[:80]); continue
    print(v.get("type"), v.get("subtype",""), sorted(v.keys())[:12])' ~/kads-trial/format-check/claude.jsonl
```

Look for: a `result` line with `total_cost_usd`; `assistant` lines with `message.id` and
`message.usage`. `--verbose` is needed with stream-json in the CLI version on this box (`claude --help`
shows `--output-format=stream-json` but its wording on `--verbose` is not clear). If the run prints
NOT JSON lines before the stream, the adapter will skip them, but confirm they are not the only output.
A `rate_limit_event` line appears only when the limit is hit, so its shape is not checkable here; it
is an open item (section 8).

### 3.2 haiku-exec: forwards `--mcp-config`, honours `HAIKU_*` (`claude.rs:57-95`, `lib.rs:138`)

The adapter sends `HAIKU_MODEL`, `HAIKU_EFFORT`, `HAIKU_LEAN`, `HAIKU_SESSION_OUT`, `HAIKU_TOOLS`,
`HAIKU_AUTOCOMPACT`, `HAIKU_PERSIST`, `HAIKU_RESUME`, `HAIKU_ACCOUNT`, plus `CLAUDE_CONFIG_DIR`,
`KADS_ACCOUNT`, `KADS_SESSION`, `KADS_HOME`, `KADS_BIN`, `KADS_NOW`. It appends the session's extra
args (the MCP `--mcp-config <file>`) before the final `-` (`with_extra_args`).

Check, without starting a session:

```
ls -l /ABS/haiku-exec && file /ABS/haiku-exec
/ABS/haiku-exec --help
grep -o 'HAIKU_[A-Z_]*' /ABS/haiku-exec | sort -u
grep -n -i 'mcp\|"\$@"\|passthrough\|extra' /ABS/haiku-exec
```

Look for: every `HAIKU_*` name above appears in the wrapper; some path forwards unknown arguments
to `claude`; the `--mcp-config` argument reaches `claude`. Then check the risk in `claude --help`:
`--mcp-config <configs...>` takes a list. If the wrapper puts `--mcp-config <file>` right before the
trailing `-`, the `-` may be read as a second config file and the prompt is then not read from stdin.
If so, ask the wrapper to pass `--mcp-config=<file>` (one token) or to take the flag before its own
arguments. Record which form you chose; the adapter is not changed by this.

### 3.3 The `.mcp.json` shape (D-33, `mcp_config.rs:54-75`)

The adapter writes, per session, a file `.mcp.json` in the run folder (`<T>/state/runs/<run>/`):

```
{"mcpServers": {"kads": {"command": "<kads binary>", "args": ["mcp", "--stdio"], "env": {"KADS_SESSION": "<token>"}}}}
```

and passes `--mcp-config <that file>` to the Claude CLI. D-33 says all of this is from memory.

Check after the first real session (section 5), not before:

```
ls -l $T/state/runs/<run>/.mcp.json               # expect mode -rw------- (0600)
python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(list(d), list(d["mcpServers"]["kads"]))' $T/state/runs/<run>/.mcp.json
```

Do not paste the file, its `env` or the token into a report. The token is revoked when the session
ends. Look in the session's stream for a `system` `init` line that lists `kads` among MCP servers
with a connected status. That line's shape is from memory; if it is absent, the server may not have
started, and that is the thing to find out.

### 3.4 OpenCode: `step_finish`, `OPENCODE_CONFIG` (`opencode.rs:113-126`, `mcp_config.rs:79-99`)

The adapter counts `{"type":"step_finish","part":{"tokens":{"input","output","reasoning","cache":{"read","write"}}},"cost"...}`.
`--format json` exists in this CLI (`opencode run --help` lists `--format choice (default, json)`, checked
2026-11-16). `OPENCODE_CONFIG` pointing at `opencode.json` with an `mcp.kads` entry (`type: "local"`,
`command` array, `environment`, `enabled`) is from memory (D-33).

Check (paid, tiny; the trial does not need it if section 2.6 removes DeepSeek, so skip it unless the
partner is kept):

```
opencode run --format json --model opencode-go/deepseek-v4.1-flash "Reply with OK." > ~/kads-trial/format-check/opencode.jsonl 2>&1; echo EXIT=$?
grep -c '"type":"step_finish"' ~/kads-trial/format-check/opencode.jsonl
OPENCODE_CONFIG=/ABS/PATH/TO/opencode.json opencode mcp list
```

Look for: at least one `step_finish` line with `part.tokens` and `part.cost`; `opencode mcp list` shows
`kads` when pointed at a file with the entry above. The adapter's default tail is
`--model {model} --session {resume}`: an empty `{resume}` drops both the placeholder and its flag
(`template.rs` dropping rules), so a new session starts without `--session`. Confirm that once.

### 3.5 Codex and Luna: `LUNA_MODEL`, `tokens used`, `KADS_CODEX_MCP_CONFIG` (`codex.rs`, `mcp_config.rs:107-130`)

The adapter sends `-C <cwd> -o <out.md> --effort <effort> [--read-only] -`, sets `LUNA_MODEL=<model>`,
and reads usage from the end of the log: a line `tokens used` followed by a number, with commas
allowed (`codex.rs:127`, `^tokens used\s*\n([\d,]+)`). Cost and context caps are not enforced here.

Check (no session):

```
ls -l /ABS/luna-exec && /ABS/luna-exec --help
grep -n 'LUNA_MODEL\|KADS_CODEX_MCP_CONFIG\|--effort\|--read-only\|tokens used' /ABS/luna-exec
```

Look for: `LUNA_MODEL` read; `--effort`, `-C`, `-o`, `--read-only` accepted; and **`KADS_CODEX_MCP_CONFIG`
read by the wrapper and passed to Codex**. The adapter only sets it (`mcp_config.rs` `codex`); "Nothing
reads `KADS_CODEX_MCP_CONFIG` yet; the wrapper must do that" (its own comment). If the wrapper does not
read it, the scan and review sessions have no kads MCP tools, cannot record findings or verdicts, and
the unit stops at the scan. That is a stop condition for the trial, not a thing to patch around.

After one real Luna session (section 5), check the log:

```
grep -n -A1 '^tokens used' <run>/session.log
```

The number should be on the next line. If the number is on the same line, or is missing, usage is not
counted and the owner's tally (section 0) is the only budget check.

The Codex MCP table written by KADS is `[mcp_servers.kads]` with `command`, `args = ["mcp","--stdio"]`
and an inline `env`. That format is from memory (D-33). `codex mcp --help` shows the CLI can manage
servers; confirm the table name with the Codex documentation the owner trusts before relying on it.

### 3.6 Clef: the command contract (`script.rs:8-21`, `script.rs:33`)

> Superseded for Clef (2026-11-17, D-80): the Clef provider is adapter `clef`, not a command. This
> section still describes the command adapter in general. See **Clef contract** at the end of this file.

The command adapter sends the prompt on stdin and recognises these stdout lines (anything else is
ignored):

- `{"type":"usage","input":N,"output":N,"cache_read":N,"cache_write":N,"cost_usd":F}` (one per request)
- `{"type":"session","id":"..."}`
- `{"type":"text","text":"..."}` (the last one is the answer)
- `{"type":"limit","until":"RFC3339","window":"five_hour","reason":"..."}`

It adds `--resume <id>` when resuming. It writes no MCP config (`write_mcp_config` has no writer for
`command`, so `agent_run.rs` runs it with the environment only: `KADS_SESSION`, `KADS_HOME`, `KADS_BIN`).

Check (no model needed if the wrapper has a dry mode; otherwise it is a real small call):

```
printf 'Return one JSON object {"decision":"none"} as a text line.' | /ABS/clef-run --model clef-flash > ~/kads-trial/format-check/clef.jsonl 2>~/kads-trial/format-check/clef.err; echo EXIT=$?
python3 -I -c 'import json,sys
for l in open(sys.argv[1]):
    l=l.strip()
    if not l: continue
    try: v=json.loads(l); print("ok", v.get("type"))
    except Exception: print("IGNORED (not JSON):", l[:80])' ~/kads-trial/format-check/clef.jsonl
```

Look for: every line the wrapper prints is JSON with a `type` of `usage`, `session`, `text` or `limit`;
a `text` line holds the decision JSON. Clef's tools in `agents.toml` (`kads_task_get`,
`kads_findings_list`, `kads_decision_submit`) cannot reach it through MCP, because no MCP config is
written for it. The decision therefore has to come back on a `text` line, or `clef-run` must start
`kads mcp --stdio` itself with the `KADS_SESSION` it finds in its environment. Which one is the case is
unverified. Check `output.json` in the triage run after section 5 to see which happened.

Do not give the wrapper `{model}` in its argv (section 2.1).

### 3.7 MCP protocol version and handshake (D-33, `kads-mcp/src/protocol.rs:11`)

The server answers `initialize` with `protocolVersion` `2025-06-18` (the constant in
`kads-mcp/src/protocol.rs`). The real client sends its own version; whether a client accepts `2025-06-18`
is unverified (D-33).

List the tools the server offers (no session, no token):

```
$KADS --home ~/.config/kads/trial mcp tools
```

Refusal path (no session, no model): a made-up token is refused before any message is read. Verified
2026-11-16 with the trial's build:

```
echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' | KADS_SESSION=bogus $KADS --home ~/.config/kads/trial mcp --stdio; echo EXIT=$?
# expect: error: session token refused: unknown session token   EXIT=1
```

A real handshake needs a live token. A token exists only while its session is alive, so run this
during the section 5 run, with the `KADS_SESSION` value from that run's `.mcp.json` (section 3.3), in
a second terminal. Do not write the token into any file or report:

```
export KADS_SESSION='<token from .mcp.json>'
printf '%s\n' \
 '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"manual","version":"0"}}}' \
 '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
 '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
 | $KADS --home ~/.config/kads/trial mcp --stdio; echo EXIT=$?
unset KADS_SESSION
```

Expect a result for `id 1` with `protocolVersion`, and a result for `id 2` listing tools that the
agent's role allows. Every call made this way is audited (section 5.3). Whether the subagent sessions
get a token is open (section 8).

## 4. Dry runs (no session starts)

```
$KADS --home ~/.config/kads/trial config check
$KADS --home ~/.config/kads/trial doctor; echo EXIT=$?
$KADS --home ~/.config/kads/trial sim --scenario /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-queue/examples/pipelines/code-review/scenarios/happy-path.toml; echo EXIT=$?
$KADS --home ~/.config/kads/trial plan
$KADS --home ~/.config/kads/trial why --all
$KADS --home ~/.config/kads/trial account verify work
$KADS --home ~/.config/kads/trial account verify ollama-local
$KADS --home ~/.config/kads/trial quota show
```

- `config check`: no errors. Warnings are read one by one; none may name a file you have not edited.
- `doctor`: exit 0 is expected here. Exit 1 means a bad finding: stop and fix it first.
- `sim`: runs the scenario on the fake adapter in a temporary copy of the trial home. Exit 0 means the
  scenario's expectations hold. It does not touch the real CLIs, so it says nothing about section 3.
- `plan`: one dispatch tick, shadow only. It writes nothing unless `--record` is given. Do not add
  `--record` here.
- `why --all`: each lane and why it would or would not start. Before the submit, expect the fix lane
  to say the queue is empty and the scan lane to be the only one with a reason to start.
- `account verify work`: checks the config directory and identity "as a session start would"; starts no session.

## 5. The trial

### 5.0 Preconditions

Section 3 checks recorded (with their results); section 4 clean; `git -C ~/kads-trial/repo status --short`
empty; `git -C ~/kads-trial/repo remote -v` prints nothing; the write-up of the cost cap (section 0) is
written down.

### 5.1 Submit one unit

The argument is a path inside the scratch clone. It becomes the `{arg}` of the trigger's submit table
(`target = "{arg}"`):

```
$KADS --home ~/.config/kads/trial submit code-review src/ONE-FILE.c
```

It prints the new unit id. Keep it in a variable: `U=<printed id>`.

### 5.2 Step the run (recommended)

Each `run --once` starts what is due, waits for those sessions to finish, and exits. Before each step,
read the state; after it, read again:

```
$KADS --home ~/.config/kads/trial why --unit $U
$KADS --home ~/.config/kads/trial quota show
$KADS --home ~/.config/kads/trial run --once; echo EXIT=$?
$KADS --home ~/.config/kads/trial task $U
$KADS --home ~/.config/kads/trial why --unit $U
$KADS --home ~/.config/kads/trial log --unit $U --limit 0
```

Repeat from `run --once` while the unit is not `complete`, `held` or `dropped`. Each step is one
supervisor cycle: one scan, then triage, then one fix round, then review, as the sessions allow.

### 5.3 Watch these, every step

- **Quota:** `$KADS --home ~/.config/kads/trial quota show`. The `work` account's `five_hour` and
  `seven_day` percentages, and whether a block is active. Stop if the brake (90 percent) or a limit
  appears.
- **Cost:** `$KADS --home ~/.config/kads/trial log --kind session_end --limit 0 --json`. Add the cost and
  token fields it carries (check which fields a session_end has on the first one) against the cap you wrote
  down. Luna has no KADS-side cap.
- **Sandbox violations:** each run's `record.json` holds `sandbox.violations` (`kads-job`, written after
  a session). Any entry is a stop. Read it with `python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("sandbox"))' <run>/record.json`.
- **MCP audit:** the MCP server writes one event per call, kind `supervisor`, actor `mcp:<agent>`,
  with `data.tool`, `data.args_sha256`, `data.ok` and `data.run`:

  ```
  $KADS --home ~/.config/kads/trial log --kind supervisor --limit 0 --json
  ```

  An `ok: false` from a role's own tool is worth reading. A call to a tool the role does not hold
  is refused and audited.
- **Sessions and verdicts:** `log --kind session_start`, `log --kind session_end`, `log --kind verdict`.

### 5.4 Hold the extra children

After triage, `task $U` lists the children (findings) of the scan. Keep one and hold the rest so they
never start:

```
$KADS --home ~/.config/kads/trial unit move --reason "trial: one finding only" <CHILD_ID> hold
```

`unit move` is an operator action and is recorded. It does not evaluate gates.

### 5.5 Stop rules (any one)

- a sandbox violation, a cost past the cap, a `work` brake or limit, a session that stops writing
  output for longer than its quiet limit (providers.toml `quiet_s` applies to the opencode provider;
  the claude and codex providers have none in the example), an MCP refusal that blocks the role;
- the scan or review producing output that is not valid (section 6);
- Luna's review run not reading the unit's MCP tools (section 3.5).

### 5.6 Stop

```
$KADS --home ~/.config/kads/trial stop
```

It starts nothing new and exits when its sessions finish. With no supervisor running it prints why,
queues nothing and exits 1. SIGINT (Ctrl-C) or SIGTERM on the foreground `run` means the same. There
is no kill-now command (OPERATIONS.md section 10). A hung session is the owner's call: find it with
`ps -o pid,pgid,stat,cmd -p <PID>` from the run folder, confirm, then signal its process group. Never
kill a PID you have not printed first.

### 5.7 Alternative: foreground supervisor and TUI

Terminal 1: `$KADS --home ~/.config/kads/trial run` (one pid file per home).
Terminal 2: `$KADS --home ~/.config/kads/trial tui` (tabs Overview, Work, Resources, Activity, Why;
`r` refreshes, `q` quits). Use the stop in 5.6 when the unit reaches a stop point. Prefer 5.2 for the
first trial: it stops between cycles by design.

## 6. What to inspect afterwards

Runs live under `~/.config/kads/trial/state/runs/<run-id>/`. Per run, from OPERATIONS.md and
`crates/kads-job/src/dossier.rs`: `record.json`, `prompt.md`, `output.json`, `session.log`,
`evidence/`, `diff.patch` (fix and integrate), `children/`, `brief.md`, `fix-template.md`,
`pre-leftover.patch` when a worktree had edits, and the `.mcp.json` (contains a token; do not share).

- **Unit dossier:** `$KADS --home ~/.config/kads/trial task $U` and `task $U --md` (a pasteable card)
  and `task $U --json` (unit, runs, children, decisions, events).
- **prompt.md sha:** the first line is a header with a sha256, the variant and sources. Check it:
  `head -1 <run>/prompt.md` then `tail -n +2 <run>/prompt.md | sha256sum`. The hash must match the one
  in the header (the exact header format is from `dossier.rs:146-155`; confirm on the first line).
- **output.json validity:** `python3 -I -m json.tool <run>/output.json > /dev/null && echo VALID`. KADS
  validates output against the role's schema on submit (`schemas/*.json`), so a valid file is necessary,
  not sufficient. Compare it with `schemas/<role>.json` by hand.
- **Decisions:** `$KADS --home ~/.config/kads/trial decisions` and `decisions --report` (applied, fallen
  back or invalid).
- **Children runs:** `task $U --json`, the `children` array.
- **Events:** `$KADS --home ~/.config/kads/trial log --unit $U --limit 0 --json`.
- **Stats:** `$KADS --home ~/.config/kads/trial stats --json` (all time) and `stats --by role`.
- **Export:** `$KADS --home ~/.config/kads/trial export` (units, runs and decisions as JSON lines, read-only).
- **Git:** `git -C ~/kads-trial/repo branch --list 'bugs/code-review-*'`, then
  `git -C ~/kads-trial/repo log --oneline trial/fix-base..bugs/code-review-$U`. Then `git -C ~/kads-trial/repo worktree list`
  should show no leftover worktrees. `diff.patch` and the branch should agree.
- **Config changes:** `$KADS --home ~/.config/kads/trial config history` (the edits you made in section 2 are recorded).

## 7. Abort and rollback

- **Stop new starts:** `$KADS --home ~/.config/kads/trial stop` (5.6). Nothing new starts after that.
- **Stop now:** SIGINT on the foreground `run`. It still waits for running sessions. Killing a session's
  process group is the owner's decision, after `ps` (5.6).
- **Scratch clone:** `~/kads-trial/` is the only repository the trial touches. Delete it when you have
  copied what you need. On this machine `rm` moves to the trash, so it does not free disk until the
  trash is emptied.
- **Trial home:** `~/.config/kads/trial/` can be kept for the record or removed. Nothing else points at it.
- **Live pipeline:** untouched by design. The trial reads only its own home and the scratch repo. It
  does not read `~/.local/share/zene-bunny-fix/`; do not run `kads import-legacy` into this home. Do
  not set `repo.path` to a live tree, and do not run `kads run` on a repo the Python loops also use
  (OPERATIONS.md section 10: the two train locks do not see each other).
- **Rollback of the trial's git effects:** `git -C ~/kads-trial/repo worktree prune` after a stop, then
  delete the trial branch. Nothing was pushed (no remote, section 0).

## 8. Known gaps (read before the trial)

- Every CLI format in section 3 is unverified against the real CLIs (D-33 for MCP configs; the claude
  stream and the wrappers' argv are written from the adapters' comments and tests). Section 3 is the
  gate: do not start section 5 until 3.1, 3.2, 3.5 and 3.6 are recorded.
- The three wrappers `haiku-exec`, `luna-exec` and `clef-run` are not on PATH on this box and their
  source was not inspected here. Their paths are the owner's to supply.
- The command adapter does not expand `{model}` (`script.rs:33`); the example's Clef argv would pass the
  literal text. Section 2.1 avoids it; the example has not been changed.
- The opencode adapter's default tail has no `--format json` (`opencode.rs:30`); the provider command must.
- Luna (codex) has no cost or context cap enforced (`codex.rs`, `enforces_caps()` false), and its usage is
  read from one log line. The budget is the owner's tally.
- `[[model]].paid` is parse-only (CONFIG.md line 273). The example's comment on `cost_cap_usd` ("USD budget
  for this model") disagrees with CONFIG.md line 274 ("a session cap").
- The sandbox file says bwrap is "not implemented until R6"; D-41 says the bwrap backend binds the
  filesystem. Section 1.4 settles it for this box.
- Heartbeat is output silence: a session that writes nothing for `quiet_s` is restarted. Only the opencode
  provider sets `quiet_s` in the example (1500 s). The claude and codex providers have no silence limit
  in the example, so a hung Opus or Luna session is found by the owner, not by KADS.
- Subagent sessions have no MCP token. A grep of `kads-job/src/subagent.rs` (2026-11-16) finds no
  `KADS_SESSION` or token handling there. The trial removes the DeepSeek partner (2.6), so this does not arise in the trial.
- Parallel subagent mode is one call, not a fan-out (per the packet; the mode name is only mapped in `subagent.rs`, not traced further).
- Landlock is deferred (D-41). The example's sandboxes use bwrap.
- The `verifier` subagent is never offered in this example (`unit.files_changed` is never set).
- The fix lane needs tiers `bug-easy`, `bug-medium` or `bug-hard` (section 2.8). Triage decides the tier;
  nothing in the trial sets it by hand.
- The example README says clef has no sandbox profile; `agents.toml` says `read-only-scan`. The file wins;
  `config check` decides.
- `rate_limit_event` shape is not observable without hitting a limit. The adapter treats only a `rejected`
  status as a limit. A trial that never hits a limit does not test it.

## Clef contract

Status: the KADS side is built (adapter `clef`, decision D-80) and tested against a loopback fake server
(`crates/kads-adapters/tests/clef.rs`). Nothing in this section has been run against the real Clef server.
The manual check at the end is for the owner; no agent runs it.

### The verified PY contract (read-only, 2026-11-17)

- Endpoint and model: `http://127.0.0.1:11434/v1/systemone` and `clef-flash` (`patrol/clef_client.py:20-21`).
- Body: `{"model": "clef-flash", "state": ..., "questions": ...}` (`clef_client.py:36`, `classify.py:76-77`).
- Response: HTTP 200 with `{"answers": {...}}` (`clef_client.py:47-48`). Any other status is an error.
- Retries differ between the two PY posters. Both reach the same endpoint:
  - `patrol/clef_client.py:34-53` `post`: 4 attempts (`retries=4`), sleep `3*(attempt+1)` s, retries HTTP errors
    too, timeout 300 s (`:29`). Used by `qwen/task_pipeline.py` (pairwise ranking, `:230`).
  - `patrol/classify.py:74-92` `post`: 3 attempts, sleep `2*(attempt+1)` s (`:92`). It raises at once on an HTTP
    error (`:86-88`, no retry). It refuses answer keys that differ from the question keys (`:83-84`). Used by
    `patrol/triage_new.py:393-395` (`OllamaModels.ask`), so the triage path uses this one.
  - KADS follows `clef_client.post` for retries and `classify.post` for the key check. The owner must say which
    retry rule is wanted (LANE-NOTES, D-80).
- Question types and answers:
  - `noul`: answer `{"noul": p}`, `p` in [0, 1] (`classify.py:58-60`).
  - `score` with `criteria`: answer `{"score": n}`. `classify.py:57` reads `answers["real"]["score"]` as a
    number, indexed into the 5 criteria at `classify.py:40`. KADS accepts any number in [0, criteria-1].
  - `choice` with `criteria`: answer `{"probabilities": {criterion: p}}` (`task_pipeline.py:230-233`, criteria
    `{"A": ..., "B": ...}`, values in [0, 1]).
- Model check: `qwen/task_pipeline.py:210` reads `GET http://127.0.0.1:11434/api/tags` (timeout 5 s), matches
  `models[].name` before `:` against `clef-flash`, and raises "Clef model unavailable" when it is absent
  (`:212-213`).

### What KADS does (adapter `clef`)

- Code: `crates/kads-adapters/src/clef.rs`. Provider keys and their defaults: CONFIG.md, `[[provider]]` table.
  Instance: `instances/zene/providers.toml`, provider `ollama-local`, with the PY defaults.
- No process runs. A session is one HTTP/1.1 request over `std::net`. The session has no worktree (agent
  sandbox `in-process`, `worktree.mode = "none"`), no sandbox wrapper (`backend = "none"`), no tools, no MCP,
  and it is not resumable. Write sessions and sandbox prefixes are refused.
- The session prompt must be one JSON object `{"state": {...}, "questions": {...}}` (surrounding whitespace
  allowed). Other top-level keys, a non-object `state`, an empty or untyped `questions`, or criteria missing for
  `score`/`choice` are refused before any network call.
- Pre-flight: `GET /api/tags` on the endpoint's host and port, unless `check_model = false`.
- Each attempt is one POST. The response must be 200 with an `answers` object whose keys are exactly the
  question keys, and each answer must have its type's value (above). A failed attempt is retried after
  `retry_backoff_s * n` seconds (default 3), up to `retries` POSTs in all (default 4).
- Outcomes:

  | Case | Outcome | Counts as an attempt |
  | --- | --- | --- |
  | Valid answers | `Completed`; session text is the `answers` JSON | yes |
  | Bad prompt, write session, sandbox prefix | `DriverError` (a bad request from our side); no network call | no |
  | Model not in `/api/tags`, server unreachable at the pre-flight | `Transient`, "Clef model unavailable: ..." (infrastructure) | no |
  | Every POST attempt fails: HTTP not 200, connection or timeout, bad JSON, wrong keys, bad value | `Transient`, "Clef unavailable after N attempts: <last error>" (infrastructure) | no |
  | Cancelled | `Killed` (Cancelled) | no |

- Nothing from the prompt's `state` is written to `session.log`; the log has one line per attempt.
- Only loopback hosts are accepted unless `allow_remote = true`. A name other than `localhost` counts as remote.
  Only plain `http` is accepted (no TLS in KADS).

### Manual check (owner, not run by any agent)

These two commands talk to the real local Clef server. They are the first contact with it, so run them yourself
on the box where Clef is served. Each one reads the output and does not change any KADS state.

1. The model is listed (expect a name like `clef-flash:...`):

   ```
   curl -s --max-time 5 http://127.0.0.1:11434/api/tags | python3 -c 'import json,sys; print([m["name"] for m in json.load(sys.stdin)["models"]])'
   ```

2. One POST with one `noul` question (expect HTTP 200 and `{"answers":{"still_present":{"noul": <0..1>}}}`):

   ```
   curl -s --max-time 300 -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:11434/v1/systemone \
     -H 'Content-Type: application/json' \
     -d '{"model":"clef-flash","state":{"finding":"sample: widget leaks memory on close"},"questions":{"still_present":{"type":"noul","instructions":"Does the current code still contain the defect this finding describes?"}}}'
   ```

If step 2 returns a 200 whose answer is not `{"noul": number}`, the adapter's answer check will refuse it as
infrastructure after the retries. Record the body and fix the adapter or the question, not the check.

### What is not verified

- The real server's `score` answer shape (an integer index is assumed; the adapter accepts any number in range).
- Keep-alive, timeouts and throughput. PY keeps one connection per thread; KADS opens one per request.
- The triage role. Its output is a triage-decision JSON (`schemas/triage-decision.json`), which Clef answers
  cannot produce by config alone. The triage role stays unfed (patrol is disabled). See LANE-NOTES, D-80.
