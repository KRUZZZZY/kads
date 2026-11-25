# Proposed live config: review routing (D-169), spot checks (D-170), Haiku window (D-171)

Not applied. For `~/.config/kads/zene` after the binary from `stream/review-routing` is deployed.

**Order matters.** Deploy the new `kads` binary first. Lanes are `deny_unknown_fields`, so the
binary running now would refuse `review_fixers`, `spot_check` and `autocompact`, and a hot reload of
these files would fail. After editing, run `kads config check` with the new binary before reloading.

## 1. `lanes.toml`: vibe-qa (lines 389-403 today)

Replace the whole `[[lane]]` block of `vibe-qa` with:

```toml
[[lane]]
name = "vibe-qa"
# DeepSeek V4.1 Flash on the Mistral Vibe plan. Owner 2026-11-25 (D-169): the first reviewer of
# Opus, Sonnet and Fable work; sol-qa takes that work only while vibe-qa cannot start (quota, rest,
# full, disabled). Family "deepseek" (D-107): never a unit a DeepSeek model fixed, so an Opus fix that
# used a DeepSeek delegate goes to sol-qa. 20% of its accepts get a second review by sol-qa (D-170).
# Read-only: the adapter drops write_file and edit, and the jail binds the worktree read-only.
role = "review"
kind = "any"
enabled = true
runner = { model = "deepseek-v4-1-flash-1017", effort = "high" }
account = "mistral-vibe"
max_open = 0
# Evaluated before sol-qa (10). Routing does not need it (sol-qa leaves routed units to vibe-qa while
# vibe-qa can start, whatever the order); it makes vibe-qa claim first within a tick.
priority = 5
# No "overflow" flag any more: an overflow review lane waits whenever a main reviewer started one
# that tick (D-144), which would delay the units routed to it.
flags = []
review_fixers = ["claude-opus", "claude-sonnet", "claude-fable"]
spot_check = { pct = 20, by = "sol-qa" }
holds_slot_in_review = false
needs = { ram_gb = 1.5 }
```

What changes: `flags = ["overflow"]` becomes `flags = []`; `priority = 5`, `review_fixers` and
`spot_check` are added. The comment is updated.

## 2. `lanes.d/disabled.toml`: haiku-qa (lines 485-495 today)

Replace the whole `[[lane]]` block of `haiku-qa` with:

```toml
[[lane]]
name = "haiku-qa"
# Claude Haiku 5.5 reviews through the Claude Code CLI (read-only claude-session jail). Owner
# 2026-11-25 (D-169): reviews DeepSeek and GLM work only; sol-qa takes that work while haiku-qa cannot
# start. 20% of its accepts get a second review by sol-qa (D-170). Haiku costs about 5x above 100K
# context: the CLI compacts within a 100000-token window (D-171), and providers.toml context_cap
# 100000 still stops a session that passes it.
role = "review"
kind = "any"
enabled = true
runner = { model = "claude-haiku-5-5", effort = "high" }
account = "work"
max_open = 2
review_fixers = ["deepseek", "glm"]
spot_check = { pct = 20, by = "sol-qa" }
autocompact = 100000
holds_slot_in_review = false
needs = { ram_gb = 1.5 }
```

What changes: `review_fixers`, `spot_check` and `autocompact` are added (effort `high` and
`max_open = 2` are already set). The comment is updated.

## 3. sol-qa: no change

`sol-qa` (`lanes.d/disabled.toml`, priority 10, no `review_fixers`) stays the main reviewer of
everything else, the fallback for routed units, and the only lane that may give a spot check. Keep
it enabled: while it is disabled, every sampled unit waits (`kads why` says "awaiting spot check by
sol-qa"; doctor `review-coverage` reports it; `kads config check` warns).

## What the entries match on the live providers.toml

| Entry | Matches | How |
|---|---|---|
| `claude-opus` | `claude-opus-5-5` | id prefix (the family of every Claude model is `anthropic`) |
| `claude-sonnet` | `claude-sonnet-5-5` | id prefix |
| `claude-fable` | `claude-fable-5-2` | id prefix |
| `deepseek` | `deepseek-v4-1-flash-1017`, `opencode-go/deepseek-v4.1-flash`, `opencode/deepseek-v4.1-flash-free`, `deepseek-v4.1-flash` | family `deepseek` |
| `glm` | `opencode-go/glm-5.3`, `glm-5.3` | family `glm` |

The fixer is `data.fixer_model` (the latest fix session's driver). A duet label resolves to its
lead: `pairing:deepseek-deepseek` and `pairing:deepseek-haiku` are DeepSeek work (haiku-qa, but a
`deepseek-haiku` duet also ran Haiku, so D-107 bars haiku-qa and sol-qa takes it);
`pairing:sonnet-*` and `pairing:opus-*` are Sonnet/Opus work (vibe-qa, unless a DeepSeek side bars it).

## What it means for the live queue (live DB, read-only, 2026-11-25)

In QA now: 28 units, by `data.fixer_model`: deepseek-v4-1-flash-1017 22 (-> haiku-qa), claude-opus-5-5
5 and claude-sonnet-5-5 1 (-> vibe-qa unless their `fix_models` include a DeepSeek delegate).

Fixers since 2026-11-20 (all statuses) show the edge cases:

- **Read this before expecting vibe-qa to get work.** `solo-top-opus`, `solo-mid-sonnet` and
  `solo-port-sonnet` have the DeepSeek subagent `deepseek-v4-1-flash-1017`, and a unit's `fix_models`
  keeps every model of every round on its branch. All 6 Claude-fixed units in QA now (4972, 5454,
  new-p15-292, 3647-port, new-p9-58-port, 5735-port) list a DeepSeek model, so D-107 bars vibe-qa
  from every one of them and they go to sol-qa as today. Checked with the new binary on a copy of the
  live config + DB with these edits: `kads why vibe-qa` says "28 units awaiting review ... 28 excluded:
  fixed by this lane's model family (D-107)". Routing Claude work to DeepSeek only pays off if the
  Claude lanes stop using the DeepSeek subagent (or D-107 is relaxed for subagents, an owner decision
  not made here).
- `solo-low-deepseek` and `solo-low-glm` may use the Haiku subagent; when used, D-107 bars haiku-qa
  and sol-qa takes the unit (recent DeepSeek units list only DeepSeek in `fix_models`).
- Fixers no routed lane lists (Haiku, MiniMax, beam, Crouton, Qwen, GPT/Luna, units with no fixer
  recorded) are reviewed as today by the unfiltered lanes (sol-qa first, luna-qa / deepseek-qa
  overflow).
- Coverage loss to note: an OpenAI-family fix (Luna, Terra) cannot be reviewed by sol-qa or luna-qa
  (D-107). Today vibe-qa and haiku-qa could take it; with `review_fixers` they no longer do, which
  leaves deepseek-qa (enabled, overflow) as the only lane for it. No enabled fix lane runs a GPT model
  now (`train-sol` is the supervisor), so this matters only for old Luna-fixed units coming back.
  Add `"openai"` to haiku-qa's `review_fixers` if that should be Haiku's too.

## Check after applying

```sh
kads config check                      # no D-169/D-170/D-171 error; warnings only if sol-qa is off
                                        # (checked on a copy: no new error or warning)
kads why vibe-qa                        # "N excluded: fixer X not in review_fixers (D-169)"
kads why sol-qa                         # "N left to routed reviewer vibe-qa, haiku-qa (D-169)"
kads why <unit>                         # "review route" / "spot check" rows
kads stats --since 7d                   # == SPOT CHECKS BY FIRST REVIEWER ==
```
