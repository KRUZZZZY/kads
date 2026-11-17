{# PORT train.test-fix-job from prompts/legacy/train/test-fix-job.txt #}
{# PORT-GAP: id train.merge.test-fix-job. This text is built by merge_train.test_job() and stored as item["text"] and as the rework notes ("TEST FIX JOB: " + text) of a kind=test-fix item for the fix loop; the final fixer brief is built around it in qwenfix.py (not ported here). Python inputs with no context key: test name (unit.data.test), failure kind such as "on the baseline", "crash", "flaky" (unit.data.failure_kind; NOT the context key unit.kind), train name (unit.data.train), why (unit.data.why), test source path, optional (unit.data.test_source), failure evidence (unit.data.evidence). #}
{%- set test = unit.data.test if unit.data.test is defined else "" -%}
{%- set failure_kind = unit.data.failure_kind if unit.data.failure_kind is defined else "" -%}
{%- set train = unit.data.train if unit.data.train is defined else "" -%}
{%- set why = unit.data.why if unit.data.why is defined else "" -%}
{%- set evidence = unit.data.evidence if unit.data.evidence is defined else "" -%}
BROKEN TEST {{ test }} ({{ failure_kind }}) on merge train {{ train }}: {{ why }}.
Test: ctest -R '^{{ test }}$' from build/tests{% if unit.data.test_source is defined and unit.data.test_source %}; source {{ unit.data.test_source }}{% endif %}.
Failure output:
{{ evidence }}

Find out whether the PRODUCT or the TEST is wrong and fix the cause. A product bug is fixed in the product (the test then proves it). A test bug (a race, a timing assumption, a stale expectation, a fixture problem) is fixed in the test - deterministically: latches, injected clocks or seams, never sleeps or retries. Never weaken, skip, delete or loosen an assertion, never raise a tolerance or a timeout to make it pass, never add it to a skip list. If it only fails because of this machine's environment (a missing device, network, package), report BLOCKED with the evidence instead of changing anything.
