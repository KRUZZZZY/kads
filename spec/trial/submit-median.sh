#!/usr/bin/env bash
# Submits the first planted bug (median of an even count) to the trial home. Usage: submit-median.sh [DIR]
set -euo pipefail
T="${1:-$HOME/kads-trial}"
K="$(cd "$(dirname "$0")/../.." && pwd)/target/debug/kads"
"$K" --home "$T/home" submit bug median-even --json-stdin <<'J'
{"file":"statkit/core.py","line":"19","text":"median() returns the upper middle value for an even number of values instead of the mean of the two middle values: median([1, 2, 3, 4]) returns 3, expected 2.5.","where_to_start":"statkit/core.py, function median. Tests: tests/test_core.py (python3 -m unittest discover -s tests). This repository is pure Python: there is no cmake build, no ctest and no feature_check.py; use the unittest command for RED and GREEN."}
J
