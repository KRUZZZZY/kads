#!/usr/bin/env python3
"""Trial bar: runs the unittest suite in the current directory and prints it in ctest's shape, which is
what the train's bar judge reads (per-test lines, then "N% tests passed, F tests failed out of T")."""
import sys
import unittest


def flatten(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from flatten(item)
        else:
            yield item


tests = list(flatten(unittest.defaultTestLoader.discover("tests")))
failed = 0
for n, test in enumerate(tests, 1):
    result = unittest.TestResult()
    test.run(result)
    ok = result.wasSuccessful()
    failed += not ok
    name = test.id().rsplit(".", 1)[-1]
    print(f"{n}/{len(tests)} Test #{n}: {name} ...   {'Passed' if ok else '***Failed'}")
total = len(tests)
pct = 100 * (total - failed) // total if total else 0
print(f"\n{pct}% tests passed, {failed} tests failed out of {total}")
sys.exit(1 if failed or not total else 0)
