# spec/ — design and record

These are the working documents KADS was built from and the record of how it changed. They are kept
because the code cites them (decision numbers `D-nn`, feature rows `F-nnn`, design sections), not
because they are an introduction. Start with [../docs/GETTING-STARTED.md](../docs/GETTING-STARTED.md)
and [../docs/HOW-IT-WORKS.md](../docs/HOW-IT-WORKS.md).

Dated files are snapshots: true on the date in their name, not necessarily now. Where a spec and the
code disagree, the code wins.

## Binding design

| File | What it is |
| --- | --- |
| `DESIGN.md` | The master design: goals, principles, components, milestones |
| `DESIGN-ROLES.md` | Addendum R: roles, agents, pipelines, MCP and sandboxes |
| `FLOWS.md` | Writing `flows.toml` flows and what `kads prove` checks (D-86) |
| `DECISIONS.md` | Every place the build deviated from the design or chose a reading, numbered `D-nn`. Commits and code comments cite these |
| `mcp-tools.md` | The MCP tools sessions can call |
| `PROMPT-GUIDE.md` | How the role prompts are written |

## Build record

| File | What it is |
| --- | --- |
| `PROGRESS.md` | Milestone log |
| `TRACEABILITY.md` | Feature rows F-001..F-243 mapped to code, test and status |
| `TEST-PORT.md`, `PROMPT-PORT.md`, `parity/` | How the Python pipeline's tests, prompts and dispatch decisions were carried over and checked |
| `areas/` | As-built reference for the Python system KADS replaced (file:line cites into that code) |
| `STRUCTURE.md` | The crate structure mapped to a code-quality framework |
| `USAGE-TRACKERS.md` | Usage-tracker comparison used for the quota probes |
| `reviews/` | Architecture review notes |
| `lane-notes/` | Notes and patches from the agent lanes that built parts of KADS |

## Rollout record (Zene instance)

| File | What it is |
| --- | --- |
| `SHADOW-2026-11-16.md`, `DOCTOR-REAL-2026-11-16.md` | Shadow-mode run against imported state, before cutover |
| `REAL-TRIAL.md`, `trial/` | The supervised real trial: one unit through a real pipeline on a scratch repo. `trial/` is a good model for a first run on your own repo |
| `CUTOVER.md`, `cutover.sh`, `rollback.sh` | The cutover runbook from the Python pipeline (executed 2026-11-18) and its rollback |
| `HANDOVER-*.md`, `RESUME-*.md` | Session hand-over notes from the build |
| `DEPLOY-*.md`, `deploy-*` | Deploy notes for individual work packages |
| `ZENE-INSTANCE.md`, `instance-proposals/` | The Zene instance config and proposed changes to it |
