# Culprit hand-off to Sol, instance proposal, 2026-11-23 (D-140)

Not applied. Nothing in `~/.config/kads/zene` was changed.

Live 2026-11-20..23: `new-p12-221-port` was merged, pinned by `NoteCanvasComplexityGate` and taken off by
every train from train-35 to train-48. D-140 stops that (only units whose status is `accepted` now are
candidates) and, with the key below, hands each test-pinned culprit once per head to Sol to repair.

## Order matters

`[train.handoff]` refuses unknown keys. Deploy a binary built from branch `culprit-sol-handoff` FIRST; only
then add `culprits = true`. An older binary would reject the config.

The selection change (only accepted units merge) needs no config: it takes effect with the binary.

## Files

| File | Goes to | What changes |
|---|---|---|
| `prompts/train-sol-culprit.md` | `prompts/train-sol-culprit.md` | New: the culprit brief (same text as `instances/zene/prompts/train-sol-culprit.md`). |
| `prompts/train-supervise-brief.md` | `prompts/train-supervise-brief.md` | The live dispatcher plus one branch: `data.job == "culprit"` includes `prompts/train-sol-culprit.md`. Built from the live file of 2026-11-23, so the live owner line is kept. |

## repo.toml

Add one line to the existing `[train.handoff]` table (it already has `enabled = true`):

```toml
[train.handoff]
# D-140: also hand each branch a train took off because a test was pinned on it to Sol, once per
# (unit, head), with a repair checkout of the train tree with the culprit merged.
culprits = true
```

`[repair] enabled = true` and `trees_dir` are already set live, so the hand-off gets its repair checkout.
Without them the brief says there is no checkout and Sol can only diagnose.

## Check after applying

1. `kads config check` passes.
2. When the first culprit hand-off exists: `kads prompt render --unit <hand-off id> --step train-watch` shows the
   culprit brief ("a CULPRIT, not a failed train").
3. On the next train that pins a test: one `train-watch` unit with `data.job = "culprit"`, and
   once Sol's repair is accepted, the next train's event notes (`kads log`, the train event's `notes`) say
   `<branch>: brought back by verified repair <id> (D-140)`.

## One-off for the live culprit

`new-p12-221-port` (head `e9a01b783117d43b8951c8923fa15f53cd0bc281`) is parked. With the new binary it is
no longer picked up. It is not handed to Sol retroactively: a hand-off is made only when a train pins a
test on it, and parked units are no longer merged. To give it to Sol once, either set it back to `accepted`
for one train (it will be pinned again and handed off), or submit a `train-watch` unit by hand with
`data.job = "culprit"` and the keys listed in CONFIG.md `[train.handoff].culprits`.
