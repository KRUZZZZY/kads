# STRUCTURE: KADS mapped to the seminar "All Code Is Slop (Except Mine)"

Source: Lauren Tan ("Potato"); local analysis `zene-studio-program/research/reviews/video-review-2026-11-16/README.md`
and `plans/REVIEW-EVIDENCE.md`. Written 2026-11-18 on `stream/prompts`. File:line refs are to this branch.

## The mapping

| Seminar point | What KADS did before | What was missing | Now |
|---|---|---|---|
| 1. Codebase, API and architecture quality | Rules files are read into the brief (`brief.rs` `rules_text`); scope guard limits change size (`crates/kads-job/src/scope_guard.rs`, `[scope_guard]`). | Nothing asks for a safer API or a better structure when the same mistake recurs. | Prevention loop (b) files a unit asking for an executable check **or a safer API**: `crates/kads-job/src/prevention.rs:154`. |
| 2. Lint, types, compiler, tests, CI | Submit check rows (`checks.rs:712`), negative control (red without the fix, `checks.rs:394`), gates run by the fix tools, hosted CI watch (`[ci]`). | A failing check still reached a reviewer after one bounce; a result carried no proof fitting its claim. | `[checks] on_repeat_failure = "escalate"` (c); proof manifest check (a): `crates/kads-job/src/proof.rs:84`. |
| 3. Runtime / formal verification | `kads prove` model-checks the live flow (`crates/kads-core/src/prove/derive.rs`); GUI sweep and Terra gate after trains. | Self-heal moves were not in the model. | `derive.rs` adds the `[self_heal]` rule (e); `kads prove` on `instances/zene` holds (6 checks). |
| 4. Prose instructions | Ported prompts in `instances/zene/prompts/`, optimised in step 2 (`PROMPT-PORT.md`). | Rules that a check enforces were also prose; shouting; no proof instructions; no per-adapter wording for OpenCode/Codex. | Plain wording with reasons; proof section (`prompts/fix-proof-section.md`, `prompts/review-proof-section.md`); `prompt_by_adapter` for opencode and codex (`roles.toml`). Corrections never become prose: the prevention job's unit text says so. |
| 5. Human review at the narrow end | Reviewer judged everything; holds and notices all went to the owner. | No list of where the pipeline stops for a person, and no bounded self-resolution. | Reviewer starts from the proof artifacts (a); stop inventory and `[self_heal]` (e) below. |
| Corrections become deterministic checks | Review rejections went back to the fixer only. | Recurrence was never counted. | (b): rework, reject, check-failure and train-drop reasons are fingerprinted; a recurring class files one unit. |
| Review centres on verification artifacts, with a feature map (intent, entry point, proof) | Review brief centred on the diff and a re-run. | No proof record. | (a): the manifest names the claim and its artifacts; the review brief opens with them (`qwen-qa-brief.md`, `qwen-qa-feature-brief.md`). The feature map is partial: the manifest holds claim and artifacts, the unit holds intent; the entry point is the test or screenshot named. Not a separate record. |
| A large share of tokens goes to verification | Not measured. | Any number. | (d) `kads stats --usage`: `crates/kads-cli/src/usage.rs:80,120`. |
| Make the inner loop reliable before automating the outer loop | Fix session, submit check, negative control, review, then train; the outer loop (trains, CI, patrol) only takes accepted units. | Checks and review were not strictly ordered. | (c) order below; unchanged otherwise. |
| A release triggers app-level fuzzing, bug-fix work and automated merging | Train promote, CI watch, GUI sweep after promote (`zene-studio-program` memory: sweep.py), Luna triage, urgent bugs to `haiku-urgent`, merge train automatic. | App-level fuzzing is the product repo's sweep, not KADS config. | Not changed here. KADS side: patrol (`[patrol]`, off in the zene schedule) and the merge train are present. |

## (a) Proof manifest

- Schema: `instances/zene/schemas/proof.json`. Config: `repo.toml [proof]` (`enabled`, `file`, `schema`, `ui_globs`, `state_globs`), struct `crates/kads-core/src/config/repo.rs:67`. Off by default; on for Zene.
- Check: `proof.rs:84`, run as a submit row in `run.rs:569` and stored in `unit.data.proof` (`path`, `needed`, `ok`, `detail`). A FAIL bounces the unit like any submit row. What a claim needs comes from the fixer's verdict and the changed files, never from the manifest's own words: bug fix, a regression test red then green and a changed test file; feature, a test; ALREADY-FIXED or FALSE-POSITIVE, a code reference; a `ui_globs` change, a screenshot or recording with sha256; a `state_globs` change (transport, recording, undo), a state sequence of two or more states plus the test. BLOCKED and NEEDS-CONTEXT need none.
- Provenance (checks, not judgement): the manifest names this unit and worktree and a commit on the branch with no product file changed after it; files exist inside the run directory or worktree and match their sha256.
- Prompts name `vars.proof_file` and `vars.proof_schema`, which `prompt.rs` supplies only when `[proof]` is on.
- Limit: the check cannot know a screenshot is of the right screen, so the reviewer is told to open it (`review-proof-section.md`). The red/green exit codes are the fixer's report; the independent proof is still the negative control (`checks.rs:394`).
- Tests: `crates/kads-job/tests/proof.rs` (10), `run_fix.rs` (`a_result_without_its_proof_manifest_...`).

## (b) Prevention loop

- Job: `prevention.rs:154`, schedule task `prevention` (`schedule.toml`, every 6h), registered in `validate.rs` JOB_TASKS and `supervisor.rs` inline jobs.
- Config `policy.toml [prevention]`: `enabled` (default false, true for Zene), `window_days` 14, `threshold` 3, `max_open` 3, `max_examples` 5, `tier`, `id_prefix` "PREVENT". Struct `policy.rs:75`.
- Inputs: review rejections' blocking entries (verdict events, `review_job.rs` `verdict_event`), failed check rows (a `gate` event with actor `check`, written by `check_failed`, `run.rs:691`), merge-train culprit drops (`train.rs` `drop_merge` event). Fingerprint = source + category + the first seven non-specific words (paths, numbers, ids dropped).
- Bounds: at most `max_open` prevention units open; a class with a filed unit (open or closed) is covered (`prevention.filed.<fp>` in the kv store) and never refiled. The unit's text asks for a lint rule, test, gate script or safer API and forbids prose rules.
- Tests: `prevention.rs` unit tests (5).
- Limit: the fingerprint is lexical; two phrasings of one cause are two classes.

## (c) Pipeline order

Evidence, `run.rs` `attempt`: budget gate, prepare (build), session, then submit rows including the proof row (`run.rs:569`), then the negative control, and only then `InQa` (`run.rs:615`, the only place a fix result becomes reviewable: `grep UnitStatus::InQa` finds no other setter). The review role starts from `InQa`.
Gap found: after one bounce (`precheck_bounced`) the old rule skipped the checks and sent the unit to review whatever they said. Fix: `[checks] on_repeat_failure = "escalate"` (on for Zene, `max_bounces = 1`): checks run every round and a unit still failing them is escalated up the ladder with the failures as notes (`check_failed`, `run.rs:691`), so a unit failing a deterministic check never consumes a review session. Default is the old rule so other instances are unchanged.
Checked, nothing to fix: reviewers' "weakened-check" is also a deterministic function (`review.rs:464` `weakening`); the realtime rule is a submit rule (`repo.toml [[negctl.submit_rules]]`); CI triage runs after hosted CI has a result.
Tests: `run_fix.rs` `with_escalate_a_unit_that_keeps_failing_a_check_...`.

## (d) Verification share

`kads stats --usage` prints a VERIFICATION SHARE table and `verification` in `--json` (`usage.rs:80` class, `usage.rs:120` per day and total). Verification = review role or a purpose naming review, verify, ci-triage, sweep, check or qa; implementation = implementation, integration, mechanical, duet sessions; scans, triage, diagnostics are `other` and counted on neither side. Deterministic checks run no model, so they carry no tokens. No quota. Test: `usage.rs` `sessions_are_classed_and_the_share_is_per_day_and_total`. Limit: the class comes from `purpose`; a session whose purpose is a bare step name outside the words above counts as other.

## (e) Human review at the narrow end

Where the pipeline stops for a person (every `Notify` writer and every hold):

| Stop | Where | Resolvable without the owner? | Now |
|---|---|---|---|
| Held: conflicted with too many trains (stale base) | `train.rs` `route_conflict` (`max_port_attempts`) | Yes: merge the fix base, resolve, retest | Autopilot sends it back once to its fix lane (`autopilot.rs:165`, `[self_heal] stale_base_requeues`), conflict count reset; then held again if it fails. |
| Budget exhausted (work sessions) | `run.rs:187`, `diagnose.rs:144` | Yes, once: a stronger lane with a few more sessions | `autopilot.rs:200`: one rung up with `extra_sessions` more, then parked with its evidence (run dir, review count). Parked units wait in the queue, no notice. |
| Check failed twice | `check_failed` | Yes | Escalated up the ladder (c). |
| Escalation ladder exhausted (`HumanQueue`) | `escalate.rs:87`, notice | Mostly no: all tiers failed | Unchanged: one notice naming the unit. |
| Session lost twice (crash or kill) | `reliability.rs:662` | Needs a look at the run | Unchanged. |
| Supervisor ceiling reached | `agent_run/supervise.rs:105` | A person sets the ceiling | Unchanged. |
| Human role step, `kads_ask_human` | `pipeline.rs:595`, `kads-mcp/tools.rs:589` | By design | Unchanged. |
| Blocked build / diagnostic | `run.rs:224,292`, `diagnose.rs:398` | Autopilot already revives (F-037) | Unchanged. |
| Train OOM at the floor, stalls, no promotion in 72 h | `autopilot.rs` alerts | Partly (bar jobs already halved) | Unchanged. |
| Promotion gate failed, CI repair, Sol hand-off | `train/*`, `ci.rs`, `repair.rs`, `review.rs` | Gate: no (owner decision). CI and repairs: the Sol and review loop already runs. | Unchanged. |
| Budget account stopped, quota limits | `kads-quota/budget.rs:122` | No: money | Unchanged: one notice. |
| Long session, health, doctor, digest | `supervisor.rs`, `stages/digest.rs` | Information only | Unchanged. |

Tests: `crates/kads-train/tests/autopilot.rs` (`a_stale_base_hold_...`, `a_budget_exhausted_unit_...`, `self_heal_is_off_by_default`). `derive.rs` gains the rule `self-heal sends hold:held back to the work step` (a may, `fair = false`); `kads prove` on `instances/zene` holds.
Limit: the stale-base requeue relies on the fix run merging the fix base into the worktree before the session (`run.rs:241`); a merge that conflicts is left to the session through a note. Not exercised against real conflicts in the trial.

## Not done

- A separate feature-map record (intent, entry point, proof) beyond the manifest.
- Any change to the product repository's fuzzing or sweep.
- Non-Claude prompt wording is not backed by vendor guidance (see `PROMPT-PORT.md`).
