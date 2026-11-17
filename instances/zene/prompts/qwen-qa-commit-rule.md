{# PORT qwen.qa_commit_rule from prompts/legacy/qwen/qwen.qa_commit_rule.txt #}
{# FRAGMENT: qa_commit_rule(rec, reviewer); inlined in qwen-qa-brief and qwen-qa-feature-brief (there kind is set by the brief); standalone copy is canonical. The first line sets kind for standalone rendering #}
{# PORT-GAP: small-fix switch and limits (QA-FIX.json read live; CONFIG.md maps it to [review.small_fix]) are not in the closed context: read from unit.data.small_fix.{enabled,product_lines,product_files,test_lines,test_files} (defaults 40/3/120/4). Python also required reviewer == luna (never Haiku/Qwen reviewers): the caller must leave unit.data.small_fix undefined for them, because the Luna and Haiku briefs share this one template #}
{# PORT-GAP: kind (fix | claim | feature in the Python record) is not unit.kind; read from unit.data.kind (default fix). claim = the fixer says the bug is not real, verdict words CONFIRM | DISPUTE #}
{# PORT-GAP: the loop's own verification of an ACCEPT-FIXED commit (verify_qa_fix: size, protected files, assertion counts, skips, rebuild and focused tests) is code, not prompt; the text only states its limits #}
{% set kind = unit.data.kind if unit.data.kind is defined else "fix" %}{% set qa_fix = unit.data.small_fix is defined and unit.data.small_fix.enabled is defined and unit.data.small_fix.enabled %}{% set sf_lines = unit.data.small_fix.product_lines if (qa_fix and unit.data.small_fix.product_lines is defined) else 40 %}{% set sf_files = unit.data.small_fix.product_files if (qa_fix and unit.data.small_fix.product_files is defined) else 3 %}{% set sf_tlines = unit.data.small_fix.test_lines if (qa_fix and unit.data.small_fix.test_lines is defined) else 120 %}{% set sf_tfiles = unit.data.small_fix.test_files if (qa_fix and unit.data.small_fix.test_files is defined) else 4 %}{% if not qa_fix %}You must NOT commit, amend, or leave any change: `git status` must be clean when you finish.{% else %}SMALL FIXES (owner rule): you may fix a SMALL blocking problem yourself instead of sending the work back: {% if kind == "fix" %}whenever what stands between this attempt and ACCEPT is small - even if the focused tests fail as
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
