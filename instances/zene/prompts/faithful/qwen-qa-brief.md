{# PORT qwen.qa_brief from prompts/legacy/qwen/qwen.qa_brief.txt #}
{# CONTRACT (not prompt): the reviewer reply is parsed by parse_verdict() qwen/qwenfix.py:2854-2868 (last fenced ```json block containing "verdict"; verdict stripped and upper-cased; none = no verdict) and each blocking entry by founded_rejection() qwen/qwenfix.py:2430 (category in the list below, non-empty what, evidence matching EVIDENCE_RE qwen/qwenfix.py:2407 = file:line or EXIT/exit/rc/ctest followed by a number); an unevidenced REWORK/REJECT/DISPUTE is re-asked once, then accepted as ACCEPT-NOTE (qwen/qwenfix.py:2987-3002). Keep verdict words, the category names and the evidence format unchanged #}
{# FRAGMENTS INLINED HERE (own legacy files, no separate port): qwen.qa_blocking_categories, qwen.qa_blocking_fields, qwen.qa_stale_report, qwen.qa_fix_fragments (ACCEPT-FIXED verdict word and fix_commit/focused_tests/fix_summary fields), qwen.qa_review_limits (also standalone qwen-qa-review-limits), qwen.qa_commit_rule, qwen.qa_goalposts, qwen.qa_negctl_note, qwen.qa_integration_note, qwen.qa_rereview_note, qwen.qa_batch_note (each also standalone as qwen-qa-<name>), qwen.qa_blocking_rule (standalone qwen-qa-blocking-rule) #}
{# COMPOSITION: qa_one() appends qwen.review_hooks_reviewer_note (ported by the review-hooks worker) to this brief, stamps the owner-context sentence in front (agents/prompt-context.md) and appends qwen-qa-control-feedback #}
{# USED FOR: kind fix and kind claim. A feature unit uses qwen-qa-feature-brief #}
{# PORT-GAP: Runtime values the Python loop computed from git and run files have no context key and are read from unit.data, guarded: worktree, branch, range_text (output of range_text(): the base..head line and commit list, plus the 'this round added' lines), base_sha (branch_base(): merge-base with FIX-BASE), head_after, fixer_label (MODEL_LABEL of the builder's model). The KADS run job would have to put them into unit.data before rendering #}
{# PORT-GAP: PROG (program workspace), ROOT (runtime dir), REPORT_DIR, D['runs'] and CHECKLIST are module constants with no context key; kept as literal paths #}
{# PORT-GAP: kind (fix | claim | feature in the Python record) is not unit.kind; read from unit.data.kind (default fix). claim = the fixer says the bug is not real, verdict words CONFIRM | DISPUTE #}
{# PORT-GAP: the fixer's own verdict (rec['qwen_verdict'], first regex match in the fixer's report) is mapped to prior.fix.verdict; the role name 'fix' is assumed #}
{# PORT-GAP: report_stale is read from unit.data.report_stale #}
{# PORT-GAP: small-fix switch and limits (QA-FIX.json read live; CONFIG.md maps it to [review.small_fix]) are not in the closed context: read from unit.data.small_fix.{enabled,product_lines,product_files,test_lines,test_files} (defaults 40/3/120/4). Python also required reviewer == luna (never Haiku/Qwen reviewers): the caller must leave unit.data.small_fix undefined for them, because the Luna and Haiku briefs share this one template #}
{# PORT-GAP: the verdict json shape is kept literal, not {{ schema }}: it differs per unit kind and reviewer (verdict words, small-fix fields), so the role's output schema would need the same fields #}
{# PORT-GAP: goalposts(rec) listed EVERY earlier review of this unit (and, for features, only reviews of the same stage), read from qa/reviews/*.md. Context carries only the latest output of one role: this port lists the one earlier review prior.review (round - 1), shown only when round > 1 (the engine's synthetic sample has prior.review defined at round 1), and takes 'exactly one earlier review' as round <= 2 (Python: len(prior) == 1). It assumes round 1 is the first review as in Python; if KADS numbers rounds from 0 the thresholds shift. A feature's second stage would need its own earlier output (e.g. prior.review2) if code and feature stages are separate roles. The earlier review file path is rebuilt from the constant reviews dir, unit.id and round #}
{# PORT-GAP: rec['negctl'] (proof_base, detail, proof_dir) and the item's integration.target_commit are read from unit.data.negctl / unit.data.integration; workflow_evidence.valid_proof(...) is a computed boolean with no context key: it is read from unit.data.negctl.valid. When proof_base is missing Python printed the word None where this port prints nothing #}
{# PORT-GAP: rec['qa_unfounded'] (set by the loop when the first rejection had no evidenced blocking entry) is read from unit.data.qa_unfounded.{verdict,summary}; not a prior.review field because it is loop state #}
{# PORT-GAP: batch (rec.item.batch), batch_verdicts, root_cause are read from unit.data.batch / unit.data.batch_verdicts / unit.data.root_cause; rereview from unit.data.rereview; integration_outside_patch from unit.data.integration_outside_patch #}
{# PORT-GAP: the author sentence names the builder with fixer_label; the same text is sent to Luna and to the Haiku second reviewer #}
{% set wt = unit.data.worktree if unit.data.worktree is defined else "" -%}
{% set branch = unit.data.branch if unit.data.branch is defined else "" -%}
{% set rtext = unit.data.range_text if unit.data.range_text is defined else "" -%}
{% set base = unit.data.base_sha if unit.data.base_sha is defined else "" -%}
{% set head_after = unit.data.head_after if unit.data.head_after is defined else "" -%}
{% set fixer = unit.data.fixer_label if unit.data.fixer_label is defined else "" -%}
{% set qa_fix = unit.data.small_fix is defined and unit.data.small_fix.enabled is defined and unit.data.small_fix.enabled %}{% set sf_lines = unit.data.small_fix.product_lines if (qa_fix and unit.data.small_fix.product_lines is defined) else 40 %}{% set sf_files = unit.data.small_fix.product_files if (qa_fix and unit.data.small_fix.product_files is defined) else 3 %}{% set sf_tlines = unit.data.small_fix.test_lines if (qa_fix and unit.data.small_fix.test_lines is defined) else 120 %}{% set sf_tfiles = unit.data.small_fix.test_files if (qa_fix and unit.data.small_fix.test_files is defined) else 4 %}{% set kind = unit.data.kind if unit.data.kind is defined else "fix" -%}
You are the QA reviewer for ONE bug-fix attempt made by another {{ fixer }} session. Review it independently.
Worktree: {{ wt }}  branch {{ branch }}. In this attempt {{ rtext }}
{{ fixer }} (fixer)'s own verdict: {% if prior.fix is defined and prior.fix.verdict is defined %}{{ prior.fix.verdict }}{% endif %}{% if unit.data.report_stale is defined and unit.data.report_stale %} (from an EARLIER round: this round did not update the report, so it may not describe the current change){% endif %}; its report is docs/qwen-fixes-2026-10/cluster-{{ unit.id }}.md in that tree.
This is a {% if kind == "fix" %}code fix{% else %}claim with no code change (the fixer says the bug is not real / already fixed){% endif %}.
{% if unit.data.batch is defined and unit.data.batch %}{% if unit.data.root_cause is defined and unit.data.root_cause %}ROOT-CAUSE GROUP {{ unit.data.root_cause }} (bugs judged to share one cause; check the fix really addresses the shared cause and that each bug's own test fails without it){% else %}SAME-FILE BATCH{% endif %}: besides the main finding ({{ unit.id }}, fixer: {% if unit.data.batch_verdicts is defined and unit.data.batch_verdicts[unit.id] is defined %}{{ unit.data.batch_verdicts[unit.id] }}{% elif prior.fix is defined and prior.fix.verdict is defined %}{{ prior.fix.verdict }}{% endif %}) this branch also handles these bugs (their findings are in the brief):
{% for b in unit.data.batch %}  - {{ b.cluster }}: {% if b.title is defined %}{{ b.title }}{% endif %} (fixer: {% if unit.data.batch_verdicts is defined and unit.data.batch_verdicts[b.cluster] is defined %}{{ unit.data.batch_verdicts[b.cluster] }}{% else %}?{% endif %})
{% endfor %}Review EVERY bug in the batch with the same rigour (own test, RED without its own fix). ACCEPT only if all of them hold; if one does not, REWORK and name it - the others stay on the branch.
{% endif %}{% set gp_stage = unit.data.qa_stage if (unit.data.kind is defined and unit.data.kind == "feature" and unit.data.qa_stage is defined) else "" %}{% if prior.review is defined and round > 1 %}
GOALPOSTS - earlier reviews of this work:
- round {{ round - 1 }} (/home/kruzzzzy/.local/share/zene-bunny-fix/qwen/qa/reviews/{{ unit.id }}.r{{ round - 1 }}{% if gp_stage %}.{{ gp_stage }}{% endif %}.md): {% if prior.review.verdict is defined %}{{ prior.review.verdict }}{% else %}?{% endif %} - {% if prior.review.rework_instructions is defined and prior.review.rework_instructions %}{{ prior.review.rework_instructions[:500] }}{% elif prior.review.summary is defined %}{{ prior.review.summary[:500] }}{% endif %}
{% if round <= 2 %}First check that every point of the earlier review is resolved. You may still raise NEW blocking issues this round - it is the last round that may; anything non-blocking goes under ACCEPT-NOTE.{% else %}VERIFY ONLY: check that the earlier reviews' points are resolved. A NEW issue may block only if the latest changes introduced it, or it is a crash, data loss, a realtime violation or a CI compile error; every other new finding goes under ACCEPT-NOTE, never REWORK.{% endif %}
{% else %}
GOALPOSTS: this is the first review of this work. List EVERY blocking issue now, against the unit's acceptance criteria and the merge rule; later reviews will only check that these are resolved.
{% endif %}{% set nc_target = unit.data.integration.target_commit if (unit.data.integration is defined and unit.data.integration.target_commit is defined) else "" %}{% set nc_base = unit.data.negctl.proof_base if (unit.data.negctl is defined and unit.data.negctl.proof_base is defined) else "" %}{% if nc_target and nc_base != nc_target %}
INTEGRATION PROOF SCOPE: the automated proof used {{ nc_base }}, but this integration is pinned to {{ nc_target }}. That broader reversal does not isolate this repair. Independently verify the report's pinned-target reversal or rerun it against that exact target on rebuilt product and test targets before accepting. Do not waive this check.
{% elif nc_base and unit.data.negctl.valid is defined and unit.data.negctl.valid %}
MECHANICAL PROOF VALID FOR THIS SOURCE/TEST/BUILD CONTENT: {% if unit.data.negctl.detail is defined %}{{ unit.data.negctl.detail }}{% endif %}. Artifact: {% if unit.data.negctl.proof_dir is defined %}{{ unit.data.negctl.proof_dir }}{% endif %}. Inspect the tests and evidence independently; the same reversal need not be repeated unless code/build inputs changed or you find a specific flaw in that proof. Check semantics, failure paths and compatibility together.
{% endif %}{% if unit.data.integration_outside_patch is defined and unit.data.integration_outside_patch %}
INTEGRATION SCOPE: this integration changed {{ unit.data.integration_outside_patch | length }} file(s) the accepted patch did not touch: {{ unit.data.integration_outside_patch[:20] | join(", ") }}{% if unit.data.integration_outside_patch | length > 20 %} ...{% endif %}. Each must be a conflict resolution or the fix of a demonstrated regression; anything else is REWORK.
{% endif %}{% if unit.data.rereview is defined and unit.data.rereview %}
RE-REVIEW (loop note): {{ unit.data.rereview }}
{% endif %}
Read /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/AGENTS.md, then section 5 "Reviewing lane commits" of /home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans/HANDOVER-2026-10-05.md - apply every check there.
The finding the fixer was given is in /home/kruzzzzy/.local/share/zene-bunny-fix/qwen/runs/{{ unit.id }}.r{{ round }}/brief.md.

Verify, do not trust: read the diff (`git -C {{ wt }} diff {{ base }}..{{ head_after }}`) against the
code and the finding's real semantics. For a fix: rebuild the touched targets
(`cmake --build build --target zene <Tests>`), run the regression from build/tests (`ctest -R <Test>`), and show
it is RED without the product change: reverse only the non-test hunks in the working tree, rebuild, run, then
restore them with `git checkout -- <paths>` and rebuild. Unpiped exit codes.
Gates: run `python3 /home/kruzzzzy/.local/share/zene-bunny-fix/qwen/feature_check.py {{ wt }}` (unpiped EXIT). The complexity and file-length gates are red
on the train on purpose: they block ONLY when that table lists an item NEW in a file this change touches. A red
direct `--check` run is never by itself a reason for REWORK or DISPUTE, and never ask for a "parent disposition".
NEVER BLOCKING: (a) problems only in the report - a stale log path, an abbreviated or placeholder command, format
or wording - never block a fix whose code and tests you verified: correct the report yourself if small fixes are allowed
below, otherwise list them under ACCEPT-NOTE. (b) This machine is Linux only: never require a run on macOS, Windows or a
Qt 5 build. Check portability by reading the code - a compile error you can point to (file:line, API) still blocks;
hosted CI runs the other platforms.
For a claim: check the code yourself and decide whether the bug really is absent.

{% set qa_fix = unit.data.small_fix is defined and unit.data.small_fix.enabled is defined and unit.data.small_fix.enabled %}{% set sf_lines = unit.data.small_fix.product_lines if (qa_fix and unit.data.small_fix.product_lines is defined) else 40 %}{% set sf_files = unit.data.small_fix.product_files if (qa_fix and unit.data.small_fix.product_files is defined) else 3 %}{% set sf_tlines = unit.data.small_fix.test_lines if (qa_fix and unit.data.small_fix.test_lines is defined) else 120 %}{% set sf_tfiles = unit.data.small_fix.test_files if (qa_fix and unit.data.small_fix.test_files is defined) else 4 %}{% if not qa_fix %}You must NOT commit, amend, or leave any change: `git status` must be clean when you finish.{% else %}SMALL FIXES (owner rule): you may fix a SMALL blocking problem yourself instead of sending the work back: {% if kind == "fix" %}whenever what stands between this attempt and ACCEPT is small - even if the focused tests fail as
submitted - fix it yourself instead of REWORK/REJECT. After your fix the focused tests must PASS and the
regression must FAIL with the product change reversed (and PASS restored).{% elif kind == "claim" %}the fixer says the bug is not real. If you find it IS real (you would DISPUTE) and the fix is small, fix it
yourself instead: write a deterministic regression test first and see it FAIL, make the fix at the cause,
see it PASS, and prove it FAILS again with only the product change reversed. Register a new test file.{% else %}only if the focused tests (the tests this work adds or changes, plus those its report names) PASS on the
branch as submitted - run them first; if they fail, REWORK.{% endif %}
Small means: at most {{ sf_lines }} changed product lines in at most {{ sf_files }} product files, plus at most
{{ sf_tlines }} test lines in {{ sf_tfiles }} test/registration files (reports excluded), within the same design, nothing new to
invent - e.g. an overflow or null guard, a missed count or assertion update, a Qt 5 / MSVC guard, a wrong doc sentence, a
duplicated report row, a missing registration, a one-function bug fix. NOT small (send those back): a missing GUI or agent
path, a test that must be redesigned around a new seam, a race or threading change, realtime-path logic beyond a one-line
guard, or anything you are unsure of. Never weaken, skip, disable or delete a test, assertion, gate, ratchet or baseline.
How: make the change, rebuild, rerun the focused tests (all must PASS). Commit once on top of the branch (`git add` new
files; `git commit -m "qa-fix(<id>): <what>"`); never amend or rebase the builder's commits; leave `git status` clean. Then
answer ACCEPT-FIXED with fix_commit, focused_tests and fix_summary, and still fill blocking and rework_instructions as if
you had not fixed it. The loop checks your fix itself (size, protected files, no fewer assertions, no new skips, then it rebuilds and
reruns your focused tests{% if kind != "feature" %}, and for a bug the regression must fail with the product change reversed{% endif %}). If any check fails your
commit is dropped and your rework_instructions go back to the builder. If you fix nothing, you must NOT commit or leave any
change: `git status` clean.{% endif %}
Do not run the full suite or run-all-gates.sh. Never push.

REJECTIONS (owner rule: work goes back only when it actually fails; every reason must be visible and matter).
REWORK, REJECT or DISPUTE only for a concrete failure in one of these categories, each shown by evidence - a command with
its exit code and the failing output, or file:line where the failure is:
  - not-fixed: the bug, or an acceptance criterion, still fails
  - regression: something that worked before now fails
  - crash-or-data-loss: a crash, hang, corruption, or saved data lost or changed
  - realtime: the audio thread now allocates, frees, locks, waits, does I/O or logs
  - ci-compile: does not compile on a CI platform (Qt 5.15, MSVC, macOS 10.15, clang windows-arm64) - point at the API
  - test-proves-nothing: the regression passes with the product change reversed, or is not deterministic
  - weakened-check: a test, assertion, gate, ratchet or baseline is weakened, skipped or re-anchored
  - new-gate-item: feature_check.py lists an item NEW in a file this change touches
  - missing-path: an acceptance criterion has no working GUI or agent path
  - out-of-scope: behaviour outside the finding or unit changes
  - bug-exists: (claims) the fixer says it is not a bug, but it is
  - wrong-approach: (REJECT) the approach cannot work; rework would not save it
Anything else - style, naming, report wording, a concern you could not demonstrate, a "might" with no reachable case -
is not a failure: put it under "notes" and ACCEPT-NOTE. Put each blocking failure in "blocking" (one entry each); the
loop checks every entry and passes only those to the builder, so rework_instructions must address exactly them. A
rejection with no valid entry is sent back to you once; if it still names none, the work is accepted with your notes.
{% if unit.data.qa_unfounded is defined and unit.data.qa_unfounded %}YOUR PREVIOUS REVIEW OF THIS SAME ATTEMPT answered {% if unit.data.qa_unfounded.verdict is defined %}{{ unit.data.qa_unfounded.verdict }}{% endif %} without one evidenced failure in these categories (it said: {% if unit.data.qa_unfounded.summary is defined %}{{ unit.data.qa_unfounded.summary[:400] }}{% endif %}). Name the failure with evidence, or accept. If you again name none, the work is accepted with your notes.
{% endif %}Finish with a short review (what you checked, file:line, commands + EXIT codes), then a final fenced block:
```json
{"verdict": "<{% if kind == "fix" %}ACCEPT | ACCEPT-NOTE | {% if qa_fix %}ACCEPT-FIXED | {% endif %}REWORK | REJECT{% else %}CONFIRM | {% if qa_fix %}ACCEPT-FIXED | {% endif %}DISPUTE{% endif %}>", "summary": "<one paragraph>", "blocking": [{"category": "<category>", "what": "<the failure>", "evidence": "<command + exit code, or file:line>"}], "notes": ["<non-blocking observation>"], "rework_instructions": "<concrete steps for Qwen, if REWORK/DISPUTE>"{% if qa_fix %}, "fix_commit": "<sha, if ACCEPT-FIXED>", "focused_tests": ["<exact ctest name>", "..."], "fix_summary": "<what you changed and why, if ACCEPT-FIXED>"{% endif %}}
```
