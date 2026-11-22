# WP-D instance proposal, 2026-11-21 (D-118..D-121)

Order matters: deploy the stream/cleanup binary (lanes.d support, D-120) first, then the lane files.
The binary deployed on 2026-11-21 (`~/.local/bin/kads`) does not read `lanes.d/` and rejects the split
(checked on a copy: `policy.toml:105:1: policy 'luna-fix-off' exempt: lane 'patrol' is not defined`); its
watcher would keep the old config and log a `config_rejected` event.

1. Lanes (D-119, D-120, D-121): copy `lanes.toml` over `~/.config/kads/zene/lanes.toml` and
   `lanes.d/disabled.toml` to `~/.config/kads/zene/lanes.d/disabled.toml`. Changes: the 33 disabled
   lanes move unchanged to `lanes.d/disabled.toml`; `any_tier = true` dropped from the six lanes with no
   tiers list (no effect); `flags = ["overflow"]` on duet-deepseek-deepseek; new review lane `glm-qa`
   (opencode-go/glm-5.3 on opencode-go, the deepseek-qa shape). Checked on a copy of the live config and
   store: `kads config check` ok with no D-120/D-121 warning; `kads plan` identical lane by lane except
   that glm-qa takes the one waiting review unit (5493) that deepseek-qa takes today; doctor
   `review-coverage` silent (today: six fix lanes with luna-qa as their only independent reviewer).
2. Stuck units (D-118): `kads doctor migrate-stuck --dry-run`, then `--apply`. Dry run on a copy of the
   live store (2026-11-21): batched 352, claimed 2, legacy-outcome 16 (5 imported ledger rows reset),
   import-budget 29 (193 rows reset), deps-met 5, ported 1 = 405 units. A second run moves nothing.
   About 400 units become queued at once; the ranking and band shares decide what runs first.
   Re-run 2026-11-22 on a fresh copy (fix base 050/m0-train-41, ebf644847a1b) adds class
   already-integrated: 1,887 accepted units -> integrated (177 stay open; Q050-096 and new-p12-221 have
   heads missing from the repo: reported, not moved). Total 2,292.
