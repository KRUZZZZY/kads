# LANE-NOTES: w1a-prompts

Lane `w1a-prompts`. Scope: the ported prompts of `instances/zene` become live: `[prompt_vars]`, the
`vars` context, the include loader, built-in engines that honour a role prompt, and the instance
wiring. Nothing outside WORK was edited; `base/`, `spec/parity/` and `prompts/legacy|faithful` are
unchanged.

## What changed (files)

- `crates/kads-core/src/config/repo.rs`: `RepoFile.prompt_vars: BTreeMap<String, String>` (`[prompt_vars]`).
- `crates/kads-core/src/prompt.rs`: `PromptContext.vars` and `PromptContext.brief` (both always present);
  `prompt_vars(cfg)`; `FIX_BRIEF_KEYS` / `REVIEW_BRIEF_KEYS` (the sample `brief` of a builtin role);
  `compose_role(cfg, role, variant_key)` (the role's own prompt part, no agent, no step; `compose_detailed`
  now uses it, same order of reads); `render_in`, `render_composition_in` (take the config directory);
  `render`/`render_composition` keep their signatures (no directory: an include is then not found);
  include loader and `check_include_path`.
- `crates/kads-core/Cargo.toml`: minijinja feature `multi_template` (the `{% include %}` tag is gated by it;
  no new crate, Cargo.lock unchanged).
- `crates/kads-core/src/config/validate.rs`: `config check` renders prompts with the config directory, so
  includes are checked.
- `crates/kads-core/tests/prompt.rs`: 6 new tests.
- `crates/kads-job/src/brief.rs`: `fix_brief_for`, `review_brief_for`, `FixBrief`, `has_prompt`,
  `preview_builtin`; `fix_vars` / `review_vars` split out of `fix_brief` / `review_brief` (same values, same
  expansion); `ReviewBrief.worktree` (new field).
- `crates/kads-job/src/run.rs`: `run_fix` builds the brief before the leftover edits are set aside (the
  brief reads only the unit, branch, base, notes and run paths). Creates `<run>/logs` only when the fix role
  has a prompt.
- `crates/kads-job/src/review_job.rs`: `review` calls `review_brief_for`; `review_kind` made `pub(crate)`.
- `crates/kads-job/src/agent_run.rs`, `crates/kads-cli/src/task_cmds.rs`: render with the config directory.
  `kads prompt render` now previews a built-in role's brief (see below).
- `crates/kads-cli/src/schema.rs`: `prompt_vars` added to REPO_KEYS.
- `crates/kads-job/tests/builtin_brief.rs`: 4 new tests.
- `CONFIG.md` (repo.toml row for `[prompt_vars]`; context rows `vars`, `brief`; "Includes" and
  "Built-in engines" bullets), `ROLES.md` (context rows `vars`, `brief`).
- Instance: `instances/zene/repo.toml` (`[prompt_vars]`), `roles.toml` (prompt on fix, review, patrol-scan,
  train-supervise), new `prompts/fix-brief.md` and `prompts/review-brief.md` (dispatchers), 26 prompt/agent
  files with `unit.data.<config key>` renamed to `vars.<key>`, `agents/luna-task.md` (quiet-run literal
  replaced by `{{ vars.quiet_run | default("<quiet-run>") }}`), and comment text in a few PORT-GAP headers
  that described the old gap.

## D-55 (decision; not written to spec/DECISIONS.md, per LANE-RULES)

| ID | Decision | Why | Status |
|---|---|---|---|
| D-55 | Three context additions. (a) `[prompt_vars]` in repo.toml is a string table exposed as `vars.<key>` in every prompt (always present; `vars.report_dir` comes from `[report].dir` unless the table sets it). (b) `{% include "path" %}` resolves against the config directory; an absolute path or any path containing `..` is refused and the error names the path. (c) A `builtin:fix` or `builtin:review` role that declares `prompt` gets its brief from those files (variant rules as for generic roles), rendered with the unit's closed context, `brief` (the placeholder template's values) and unit data `worktree`, `logs`, `branch`, `base` (fix) or `worktree`, `branch`, `base`, `head_after`, `diff_stat`, `small_fix` (review). A review prompt that does not render `brief.output_format` gets the answer format appended. Without `prompt` the placeholder template is used, byte-identical to before. | Config-level paths and limits were repeated as `unit.data` keys that no engine set, so the ported prompts fell back to placeholders; the built-in briefs ignored the role's prompt, so no ported prompt was live. | Accepted in lane w1a-prompts; lead to merge. |

## 1. Classification of `unit.data.<key>` (top-level prompts and agents)

Before: 186 distinct keys. Moved to `vars` (config-level: a path, a root, a tree, a quiet-runner, a limit
from Python defaults). Counts are the number of uses after the rename.

| key | uses | class | `vars` value (repo.toml `[prompt_vars]`) | legacy source |
|---|---|---|---|---|
| pipeline_root | 24 | path (the pipeline checkout) | `/home/kruzzzzy/.local/share/zene-bunny-fix` | legacy `{{pipeline_root}}/qwen/...`, `.../duet/quiet-run` |
| product_root | 19 | path (product tree) | `.../projects/zene-studio-program` | legacy PROG, qwenfix.py:649 |
| tools_root | 19 | path (fix-loop tools dir) | `.../zene-bunny-fix/qwen` | legacy feature_check.py, submit_check.py, workflow_capture.py in qwen/ |
| report_dir | 9 | path (repo report dir) | auto: `[report].dir` = `docs/qwen-fixes-2026-10` | repo.toml `[report]` (not set in `[prompt_vars]`) |
| quiet_run | 8 | command path (quiet runner) | `.../zene-bunny-fix/duet/quiet-run` | duet.py:46, luna-task:36 |
| pipeline_repo | 3 | path (pipeline checkout, daily review) | `.../zene-bunny-fix` | misc daily-review prompt |
| prog | 5 | path (product tree, fallback worktree_root) | `.../zene-studio-program` | legacy PROG |
| reviews_dir | 5 | path (QA reviews folder) | `.../zene-bunny-fix/qwen/qa/reviews` | legacy qwen-qa-rework / escalate literal |
| max_packets_per_plan | 3 | limit | `"6"` | duet.py:227, 234 default |
| worker_max_requests | 3 | limit | `"60"` | duet.py:246 default |
| scope_max_product_lines | 2 | limit | `"200"` | scope_guard.py DEFAULTS |

Kept as `unit.data` (per unit, per session or per run):

- Per unit: worktree, logs, branch, base, batch, notes, file, line, text, title-like keys, negctl, small_fix
  (per-reviewer switch: a Luna reviewer gets it, others must not), member_ids, prepared_task, scoping_brief,
  root_cause, resolved_path, evidence_level, lesson_categories, report_path, review_path, reviews,
  evidence_dir, evidence_folder, evidence_base, qa_unfounded, rereview, and the ci_*/train/integration_* keys.
- Per session: cwd, write, task, worker, lead_resumed, lead_stopped, worker_stopped, extra_dirs (the
  readable folders of one duet packet), today (the run date of the daily review).
- Not moved, on purpose: `unit.data.configure`. The legacy value is computed per train from
  `FIX-CMAKE-ARGS` and the train tree's `WANT_WASM` state (train_sol.py:224), so it is not a static
  config value. It stays per unit (the unblocker prompt falls back to "").
- `repo.worktree_root` is a `[repo]` key already (the fallback for `prog`); not a `unit.data` key.

Remaining `unit.data.*` distinct keys after the rename: 175 (all per unit or per session, guarded).

## 2. Instance values (`instances/zene/repo.toml` `[prompt_vars]`)

Each value has its legacy source as a comment in repo.toml. The three limits are the Python defaults; the
duet limits file was not read (only `.py` defaults), so an instance override would show up there, not here.

## 3. Wiring (roles.toml `prompt`)

| role (engine) | prompt | includes | renders |
|---|---|---|---|
| fix (`builtin:fix`) | `prompts/fix-brief.md` | feature unit: `qwen-fix-feature-brief.md`; any other kind: `qwen-fix-bug-brief.md` | `fix-bug.txt`, `fix-feature.txt` |
| review (`builtin:review`) | `prompts/review-brief.md` | feature: `qwen-qa-feature-brief.md`; other: `qwen-qa-brief.md`; answer format appended by the engine | `review-bug.txt`, `review-feature.txt` |
| patrol-scan (generic, luna-patrol) | `prompts/patrol-finder-slice.md` | none | `patrol-scan.txt` |
| train-supervise (generic, sol-train) | `prompts/train-sol-unblocker.md` | none | `train-supervise.txt` |

Feature brief choice: the live Python `feature_brief()` (qwenfix.py:1315-1379) is an f-string head followed
by `FEATURE-BRIEF-V2.md` (the whole v2 file). `qwen-fix-feature-brief-v2.md` is only that v2 completion
tail. Checked here: the `## Definition of done` tail of `qwen-fix-feature-brief.md` is byte-identical to the
v2 port (5476 characters, compared as strings), so `qwen-fix-feature-brief.md` gives the v2 tail. Not checked:
that its head matches the live f-string head line by line (the v1 head is the port of `qwen.feature_brief`).

## 4. Prompts not wired (and why)

No KADS role or engine runs these, or the role that exists does not match the contract:

- duet lead and worker phases: `duet-lead-final`, `duet-lead-plan`, `duet-lead-retry`, `duet-lead-review`,
  `duet-context` and the other agent-level duet files. The duet agents take `agents/duet-lead.md` and
  `agents/duet-worker.md` (agents.toml); the per-phase lead prompts have no role. Agent wiring belongs to
  the agents packet.
- `agents/luna-task.md`, `agents/prompt-context.md`, `agents/duet-lead-readonly.md`: no agent in agents.toml
  takes them (prompt-context is an owner-context preface; attaching it to every agent is an owner decision).
- `misc-*` (except through the existing roles): `misc-claude-accounts-usage-probe` (probe, no role),
  `misc-daily-review` (timer job, no unit: its inputs `today`, `report_path` and `evidence` have no context),
  `misc-feature-ladder-escalation`, `misc-features-queue-escalation`, `misc-priority-recovery-plan`,
  `misc-rereview-note`, `misc-integration-jobs-note`, `misc-scope-guard-notes`, `misc-submit-check`,
  `misc-review-hooks-author-note`, `misc-review-hooks-reviewer-note` (notes inside another session's
  prompt; the bug brief takes the review-hooks text through `qwen-fix-evidence-note.md`, not wired).
- `patrol-*` other than the finder: `patrol-angles` (the finder reads `unit.data.angle`),
  `patrol-bug-difficulty-*`, `patrol-bug-urgency*`, `patrol-classify-*`, `patrol-dedup`,
  `patrol-difficulty-*`, `patrol-root-*`. `patrol-triage-*` could fit the `triage` role (clef), but that role
  has a fixed output schema (`schemas/triage-decision.json`) and the ports were written for other outputs; the
  fit is not verified, so not wired.
- `pipeline-*`: `pipeline-feature-scope-*` and `pipeline-task-prep*`, `pipeline-workflow-runtime-*`: no role
  in the instance has their output (scoping and task prep are Python stages).
- `train-*`: `train-ci-bug`, `train-ci-sol-*`, `train-doctor-brief` (no doctor role), `train-integration`
  (the `integrate` role is `internal:train` with no prompt), `train-test-fix-job` (test-fix units are fixed
  by the `fix` role; their text is the notes branch of the bug brief), `train-sol-correction`,
  `train-sol-delegation-policy` and `train-sol-postponed` (only one prompt per role; the unblocker is the
  persistent train session's prompt).
- `qwen-*`:
  - `qwen-qa-brief-qwen`: Qwen reviewers; no role serves them (review is Luna only).
  - `qwen-fix-claude-run-note`, `qwen-claude-trailer`: the Claude lane's trailer rewrite and "This run" note
    are applied by Python after rendering, on Claude lanes only (qwenfix.py:1763-1765). The built-in brief
    does not know the runner (the lane comes from the job, not from the unit), and a text rewrite has no
    template form. Needs an engine hook; not wired.
  - `qwen-fix-resume-claude`, `qwen-fix-resume-luna`, `qwen-fix-resume-opencode`: session resume texts; no
    resume path in the built-in engine.
  - `qwen-fix-adaptive-feedback`: its lessons block is already inlined at the end of the bug brief (as the
    port's header says), so it is not included again. The feature brief does not include it in the Python either.
  - `qwen-fix-notes`: the notes text is passed as `notes` (the built-in engine writes the notes itself); not a
    prompt of its own.
  - `qwen-fix-evidence-note`: needs `evidence_folder` and the workflow-capture init command, which the engine
    does not produce.
  - `qwen-qa-blocking-rule`, `qwen-qa-blocking-text`, `qwen-qa-goalposts`, `qwen-qa-commit-rule`,
    `qwen-qa-review-limits`, `qwen-qa-negctl-note`, `qwen-qa-integration-note`, `qwen-qa-rereview-note`,
    `qwen-qa-unfounded-note`, `qwen-qa-checklist`, `qwen-qa-batch-note`, `qwen-qa-control-feedback`: fragments
    already inlined in `qwen-qa-brief.md` / `qwen-qa-feature-brief.md`, or fixer-side notes (rework and escalate
    notes are the fixer's text, which the review engine does not write).
  - `qwen-qa-rework-notes`, `qwen-qa-escalate-notes`: fixer-side notes; the engine writes unit notes itself.

## 5. Parity and checks

- `config check` on the shadow (`target/tmp/shadow`, a fresh copy of `instances/zene`): exit 0, prints
  `config ok (04b1b1a197ec)`. Seven warnings are printed, all about tiers and roles with no enabled lane in
  the instance (`tier bug-urgent has no enabled lane`, `role patrol-scan is not served by any enabled lane`,
  and similar). They come from the instance config, not from these changes.
- Renders (`kads --home target/tmp/shadow prompt render --unit <id> --step <step> [--agent <a>]`). Units
  `BUG-SAMPLE` (bug) and `FEAT-SAMPLE` (feature) were added to the shadow with `unit add`. Saved in
  `target/renders/`: `fix-bug.txt`, `fix-feature.txt`, `review-bug.txt`, `review-feature.txt`,
  `patrol-scan.txt`, `train-supervise.txt`. All exit 0.
  - `kads prompt render` takes `--unit` and `--step`, not `--role`. Builtin roles had no agent, so the command
    refused them ("names no agent"). It now previews a built-in role's brief (`brief::preview_builtin`).
  - The `/home/` literals in the renders are (a) paths from `[prompt_vars]` through the ported text
    (`pipeline_root`, `product_root`, `tools_root`, `reviews_dir`), and (b) the worktree paths
    `<repo.worktree_root>/kads-<unit>`, which the engine computes (not a `[prompt_vars]` value). The
    `runs/` path in the fix preview is relative because the shadow home is relative.
  - The renders contain no `{{`, `{%`, `{#`, `unit.data.`, `vars.` or `brief.` text (checked with grep).
- `cargo test --workspace --no-fail-fast`: 1022 tests, 1021 passed, 1 failed:
  `kads-mcp/tests/mcp.rs::socket_round_trip_handshake_then_messages`, which panics with
  `path must be shorter than SUN_LEN`. The test binds `CARGO_TARGET_TMPDIR/mcp-rt.sock`, and this lane's
  `work/target/tmp` path is too long for a Unix socket. It is environmental, not caused by these changes, and
  the test was not changed. The baseline was 1012 passing; the new tests are 4 (kads-job builtin_brief) and 6
  (kads-core prompt).
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0.
- `cargo test -p kads-cli --test parity`: exit 0 (2 passed). `spec/parity/` unchanged (diff -rq).
- `spec/TEST-PORT.md` and `spec/TRACEABILITY.md`: not edited (no row moved to COVERED; no count lines changed).

## 6. Known gaps (not verified)

- Unit data the ported bug brief reads and the engine does not set: `clef_tier`, `difficulty`, `evidence_level`,
  `where_to_start`, `prepared_task`, and others. Their guarded sections are simply absent from a brief. The
  feature and bug briefs were not run against a real unit; the renders above use a sample unit with no data.
- The review brief reads `base_sha`, `commits`, `diff`, `files`, `covering_tests` and other unit data the
  engine does not set. The QA briefs render with those sections omitted. The review `prior.*` keys (the fix's
  verdict) come from the store as in `kads prompt render`.
- `unit.data.small_fix` is set for a review (from `[policy.review.small_fix]`); the port's rule "Luna only" is
  enforced only by the instance (review role served by Luna). It is not checked in code.
- The run directory still holds `fix-template.md` (the placeholder template) even when the brief came from a
  prompt. The brief itself is `brief.md`.
- A prompt-built brief for a `builtin:fix` role needs its prompt files at run time. A missing file is an error
  from `run_fix` after the worktree is set up (step 3) but before the leftover edits are stashed (step 4).
- The Claude trailer and the Claude "This run" note are not included (see section 4).
- Only the lane tests were run; no real session, no model call.
