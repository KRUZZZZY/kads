#!/usr/bin/env bash
# Runs the supervisor on the trial home until no unit is waiting or running at a fix or review step
# (or MAX seconds pass), then stops it. Usage: run-until.sh [DIR] [MAX_SECONDS]
set -uo pipefail
T="${1:-$HOME/kads-trial}"; MAX="${2:-1500}"
K="$(cd "$(dirname "$0")/../.." && pwd)/target/debug/kads"
"$K" --home "$T/home" run >> "$T/supervisor.log" 2>&1 &
sup=$!
t0=$(date +%s)
while kill -0 "$sup" 2>/dev/null; do
  sleep 10
  busy=$("$K" --home "$T/home" unit list 2>/dev/null | grep -cE ' (fix|review):(waiting|running|pending) ' || true)
  if [ "$busy" = "0" ] || [ $(( $(date +%s) - t0 )) -gt "$MAX" ]; then break; fi
done
"$K" --home "$T/home" stop >/dev/null 2>&1
wait "$sup" 2>/dev/null
"$K" --home "$T/home" unit list
