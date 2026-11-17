# Zene instance (`instances/zene`)

Status: shadow only, 2026-11-17. This is the KADS configuration for the Zene Studio fix loop. It is not live. Nothing here has been run against the owner's state, and cutover has not started. The blockers and the owner decisions are in `spec/CUTOVER.md` Amendment Z (Z-1 to Z-21, Z-D1 to Z-D8).

## What it is

A translation of the Python pipeline's knobs (`qwen/LANES.json`, `duet/duet.json`, `qwen/FEATURE-LADDER.json`, `qwen/WORKFLOW.json`, the Python policies) into KADS config. 24 lanes, 14 pairings (duets), 18 agents, 6 roles, one pipeline (`fix`, `patrol`, `train-watch` entries). The repo is the Zene product (`repo.toml`). Accounts: `personal`, `work` (Claude), `codex` (GPT-6 Luna and Sol), `opencode-go` (DeepSeek), `ollama-local` (Clef).

## Lanes

Generated from `instances/zene/lanes.toml` by `target/tmp/gen_lanes.py`. "Account (resolved)" follows D-56: the lane's own account; else the account of the agent its role picks; the provider default is not used here because every agent names an account.

| Lane | On | Runner | Account (resolved) | Tiers | any_tier | cost_rank | Role(s) |
|---|---|---|---|---|---|---|---|
| sonnet-1 | no | claude-opus-5-5 @medium | personal (lane) | sonnet-high | yes | 3 | fix |
| opus-1 | no | claude-haiku-5-5 @max | work (lane) | haiku-max, sonnet-high, opus-medium, opus-xhigh | yes | 1 | fix |
| haiku-bugs | no | claude-haiku-5-5 @max | work (lane) | bug-easy | yes | 1 | fix |
| sonnet-2 | no | claude-haiku-5-5 @max | personal (lane) | haiku-max, sonnet-high, opus-medium, opus-xhigh | yes | 1 | fix |
| haiku-bugs-2 | no | claude-haiku-5-5 @high | personal (lane) | bug-easy | yes | 1 | fix |
| urgent-1 | no | claude-sonnet-5-5 @high | personal (lane) | bug-urgent | yes | 2 | fix |
| urgent-2 | no | claude-sonnet-5-5 @high | personal (lane) | bug-urgent | yes | 2 | fix |
| haiku-urgent | no | claude-haiku-5-5 @high | personal (lane) | bug-urgent | yes | 1 | fix |
| sonnet-urgent | no | claude-sonnet-5-5 @high | personal (lane) | bug-urgent | yes | 2 | fix |
| opus-2 | no | claude-haiku-5-5 @max | work (lane) | haiku-max, sonnet-high, opus-medium, opus-xhigh | yes | 1 | fix |
| sonnet-escalated | no | claude-sonnet-5-5 @high | personal (lane) | bug, bug-hard | yes | 2 | fix |
| duet-features | yes | pairing opus-haiku | work (lane) | opus-medium, opus-xhigh | yes | 3 | fix |
| duet-bugs | no | pairing opus-haiku | personal (lane) | bug-easy | yes | 3 | fix |
| duet-opus-deepseek | yes | pairing opus-deepseek | work (lane) | opus-medium, opus-xhigh | yes | 3 | fix |
| duet-deepseek-haiku | yes | pairing deepseek-haiku | work (lane) | haiku-max | yes | 1 | fix |
| duet-sonnet-deepseek | yes | pairing sonnet-deepseek | work (lane) | sonnet-high | yes | 2 | fix |
| duet-sonnet-haiku | yes | pairing sonnet-haiku | work (lane) | sonnet-high | yes | 2 | fix |
| duet-hard | no | pairing opus-high-deepseek | personal (lane) | opus-xhigh | yes | 4 | fix |
| duet-opus-terra | no | pairing opus-terra | personal (lane) | opus-xhigh | yes | 4 | fix |
| duet-work-deepseek-free | no | pairing opus-high-deepseek-free | work (lane) | opus-medium, opus-xhigh | yes | 4 | fix |
| luna-qa | yes | gpt-6-luna @max | codex (lane) | - | no | - | review (kind any) |
| patrol | no | (role agent) | codex (agent luna-patrol) | - | no | - | patrol-scan (kind any) |
| clef | yes | (role agent) | ollama-local (agent clef) | - | no | - | triage (kind any) |
| train-sol | yes | (role agent) | codex (agent sol-train) | - | no | - | train-supervise (kind any) |

Lanes with `any_tier = yes` take units past their tier list (see any_tier below). Lanes marked `yes` in the On column are enabled in `lanes.toml`. 16 of 24 are disabled. The five duet lanes that the Python pause turned off are still enabled here (CUTOVER Z-15).

## Pairings

Lead and worker, from `pairings.toml`. Eight are used by a lane; six are agent-only (each has a `duet-*` agent with a partner subagent).

- Used by lanes: `opus-haiku` (duet-features, duet-bugs), `opus-deepseek` (duet-opus-deepseek), `deepseek-haiku` (duet-deepseek-haiku), `sonnet-deepseek` (duet-sonnet-deepseek), `sonnet-haiku` (duet-sonnet-haiku), `opus-high-deepseek` (duet-hard), `opus-terra` (duet-opus-terra), `opus-high-deepseek-free` (duet-work-deepseek-free).
- Agent only: `opus-haikumax`, `opus-sonnet`, `deepseek-opus`, `haiku-haiku`, `sol-luna`, `fable-haiku`. `fable-haiku` is not run by any lane (Fable is off the ladder).

## Ranking

`[ranking]` in `policy.toml`, applied in this order, each term breaking ties left by the one before: `ci` desc, `urgent` desc, `terra` desc, `pinned` desc, `rework` desc, `priority` asc, `pct` asc, `age` asc. With no `[ranking]`, the order is exactly D-15 (urgent desc, priority asc, pct asc, age asc), from the same code (D-48). The instance's list is D-15 with four terms ahead of `priority`. For a unit without those marks the order is D-15; a rework or a CI-marked unit moves ahead of D-15 order.

## Caps

- Per-lane: none. Every lane has `max_open = 0` (unlimited), no `slot_group`, and no per-model `slots` (D-50). `kads doctor` says so: `[info] per-lane-caps: no per-lane caps: every enabled lane has max_open 0, no slot_group, and no model slot limit; only the [global] caps apply`.
- Global (`policy.toml` `[global]`): `max_concurrent = 5`, the only cap on fix sessions; `max_reviews = 3`, the review cap (called LUNA-CAP qa=3 in the pace comment).
- Gates (`kads-dispatch` `GATES`, 20): `enabled`, `pause_window`, `policy_hold`, `sweep_gate`, `slot_group`, `max_open`, `global_cap`, `build_pool`, `review_backlog`, `account_available`, `account_brake`, `quota_window`, `pace`, `provider_resting`, `model_slots`, `schedule_block`, `ram_floor`, `disk_floor`, `queue_has_work_for_tiers`, `claim_conflict`. On this instance the ones that can refuse a start are `sweep_gate` (Terra, Z-8), `pace` (codex fixes), the account and quota gates, `provider_resting`, `ram_floor` and `disk_floor`, and `claim_conflict`. `build_pool` is off.

## any_tier

A lane with `any_tier = true` (lane field, `kads-core` `config/lanes.rs`) takes a unit whose tier is in `[any_tier].tiers` (`policy.toml`, top-level table) even when the tier is not in the lane's own `tiers`. It needs the lane to accept the unit's kind as well. The instance sets it on every feature and bug lane with a Claude runner, and the set is `haiku-max, sonnet-high, opus-medium, opus-xhigh, bug-easy, bug-urgent, bug, bug-hard`. Units are taken easiest first, so the cheapest capable lane gets the easiest unit (D-49).

To restrict Claude fixes to some tiers or lanes, with config:
- per lane: `kads lane set <name> any_tier=false` (or edit `lanes.toml`). Only that lane stops taking past its own tiers.
- per tier, for every any_tier lane: remove the tier from `[any_tier].tiers` in `policy.toml`.
- A `[[policy]]` cannot scope `any_tier`. Policies hold work by `kinds`, `roles`, `providers`, `accounts` or `flags` (for example `luna-fix-off`, which keeps codex out of fixes).

## Pacing

- Reviewers are unpaced: `[[pace]] account = "codex"` has `unpaced = ["review"]` (LUNA-QA-UNPACED, owner 2026-10-27). The review lane `luna-qa` keeps the global `max_reviews`.
- Fixers are paced by the codex weekly level (1 pauses scan, 2 halves fix, 3 stops fix, 4 caps review at 1). `fix_only_when_others_out` is on, with `opencode-go` as the other account. The pace needs the `codex-weekly` sample, which has not been observed (Z-7).
- The Claude accounts are not paced. They have brakes and windows in `quotas.toml`.

## What is OFF, and why

- CI: `[ci] enabled = false`; policies `ci-push` and `ci-watch` disabled; schedule job `ci-watch` disabled. Owner stop 2026-10-29 (Z-6).
- Repairs: `[repair] enabled = false`. The jail has not run under bwrap; Sol's sandbox is read-only (Z-4).
- Build pool: `[build_pool]` commented out. The machine jobserver stays the cap (Z-9).
- Patrol: lane `patrol` disabled; stages `patrol-finder`, `triage` and `terra-snapshot` disabled (PATROL-DISABLED).
- Bugs: every bug lane disabled (`haiku-bugs`, `haiku-bugs-2`, `haiku-urgent`, `sonnet-urgent`, `urgent-1`, `urgent-2`, `sonnet-escalated`, `duet-bugs`), and policy `bugs-hold` is disabled. A bug has no enabled lane.
- Pause window: `owner-evening-2026-11-12` disabled (an example).
- Other disabled items: policy `work-after-personal`; `quotas.toml` `[reserve]`; `policy.toml` `[review.diversity]`; the Python-only stages.
- ON, for reference: `[sweep_gate]` (activate after train 26), `[reliability.loop_guard]` (action log), `[scope_guard]` (fail false), `[train.handoff]`, `[train] freshen_skip_merged = true` (`repo.toml`), `[[negctl.submit_rules]]` (the three PY rules), policy `luna-fix-off`, `quotas.toml` `[autoscale]`.

## Clef

The `clef` lane is enabled and runs role `triage` on agent `clef` (provider `ollama-local`, model `clef-flash`). KADS runs `clef-run {model}`, which is not in the repository, and the provider is marked unverified. The Python contract is a POST to `<host>/v1/systemone` (`patrol/classify.py:74-92`), which KADS does not have. Until an adapter exists or the lane is disabled (Z-5, Z-D3), this lane is an assumption, not a verified path.

## Running the shadow

Never run `kads` against `instances/zene` itself; it writes state. Copy first, into a new directory:

```
S=$(mktemp -d)/zene && cp -r instances/zene "$S"
kads --home "$S" config check     # prints "config ok (<hash>)"; warnings list tiers and roles with no enabled lane
kads --home "$S" doctor           # exit 1 on any bad finding; info and warn do not fail it
kads --home "$S" plan             # shadow tick: the starts it would make; nothing written unless --record
kads --home "$S" why              # per lane: would it start, and what clears it
```

On 2026-11-17 the copy gave: config check exit 0; doctor exit 0 (29 findings: 0 bad, 11 warn, 18 info); plan 0 starts; why 0 would start, with all 8 enabled lanes held at `sweep_gate`. `kads why --train` and `kads train` read the product checkout, so they were not run. `kads sim` cannot run on this instance (Z-21).

Links: `spec/CUTOVER.md` (Amendment Z), `spec/PROGRESS.md` (Phase Z), `spec/TRACEABILITY.md` (Phase Z section), `spec/TEST-PORT.md`, `spec/DECISIONS.md` (D-48 to D-71), `CONFIG.md`, `OPERATIONS.md`.
