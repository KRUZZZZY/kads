#!/usr/bin/env bash
# Submits one small feature (statkit.variance) to the trial home. Usage: submit-feature.sh [DIR]
set -euo pipefail
T="${1:-$HOME/kads-trial}"
K="$(cd "$(dirname "$0")/../.." && pwd)/target/debug/kads"
"$K" --home "$T/home" submit feature variance --json-stdin <<'J'
{"title":"Add statkit.variance","goal":"Add variance(values, sample=False) to statkit: the population variance of a non-empty sequence, or the sample variance (n - 1 divisor) when sample is true. Export it from statkit/__init__.py.","acceptance":["variance([1, 2, 3, 4]) == 1.25","variance([1, 2, 3, 4], sample=True) is 5/3 within 1e-12","variance([]) raises ValueError","variance([5], sample=True) raises ValueError","tests for all four cases are in tests/test_core.py and pass with python3 -m unittest discover -s tests"],"area":"statkit/core.py","why":"trial feature unit","text":"This repository is pure Python: there is no cmake build, no ctest, no feature_check.py and no docs/050-features folder; use python3 -m unittest discover -s tests."}
J
