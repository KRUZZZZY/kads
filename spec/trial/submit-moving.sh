#!/usr/bin/env bash
# Submits the second planted bug (moving_average drops the last window). Usage: submit-moving.sh [DIR]
set -euo pipefail
T="${1:-$HOME/kads-trial}"
K="$(cd "$(dirname "$0")/../.." && pwd)/target/debug/kads"
"$K" --home "$T/home" submit bug moving-average-last-window --json-stdin <<'J'
{"file":"statkit/core.py","line":"36","text":"moving_average() drops the last full window: moving_average([1, 2, 3, 4], 2) returns [1.5, 2.5], expected [1.5, 2.5, 3.5].","where_to_start":"statkit/core.py, function moving_average. Tests: tests/test_core.py (python3 -m unittest discover -s tests). This repository is pure Python: there is no cmake build, no ctest and no feature_check.py; use the unittest command for RED and GREEN."}
J
