# Zene instance

The KADS configuration for the Zene Studio fix queue, translated from the live Python knobs on
2026-11-17 (qwen/LANES.json, duet/duet.json, FEATURE-LADDER, the account, autoscale and QA files,
and the flag files). Every LANES.json lane is here 1:1, and `[global].max_concurrent` is the only
concurrency cap (D-52). Duet pairings are lanes with a lead and a worker, and they are also agents for
the generic roles. Patrol, triage and the Sol train supervisor are generic roles; patrol is disabled
(PATROL-DISABLED). Terra priority is the `[sweep_gate]` table in policy.toml (D-57, on from train 26), and bug work is
held by its disabled lanes because the BUGS-HOLD flag file is absent. `prompts/` and `agents/` are
written by another packet.

To validate, from the zene-queue root:

    cargo build -p kads-cli -j2
    target/debug/kads --home instances/zene config check

Doctor and any command that opens the store create `state/` in the home they run on, so run them on a
copy, not on this directory:

    cp -r instances/zene target/zene-shadow-home && rm -rf target/zene-shadow-home/state
    target/debug/kads --home target/zene-shadow-home doctor
    target/debug/kads --home target/zene-shadow-home pipeline show --graph
