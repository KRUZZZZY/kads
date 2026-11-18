#!/usr/bin/env bash
# Undo spec/cutover.sh: stop KADS (running sessions finish), restart the Python loops and timers.
# The KADS home is kept (moved aside), nothing is deleted. The Python train timers stay off unless
# --with-train is given (the owner switched the Python train off on 2026-11-18).
set -euo pipefail
systemctl --user disable --now kads-zene.service 2>/dev/null || true
H="$HOME/.config/kads/zene"; [ -e "$H" ] && mv "$H" "$H.rolled-back-$(date -u +%Y%m%dT%H%M%SZ)"
for u in zene-fix.service zene-qa.service; do systemctl --user enable --now "$u"; done
for t in zene-autopilot zene-digest zene-daily-review zene-worker-views zene-control-snapshot zene-reset-reserve; do
  systemctl --user enable --now "$t.timer" 2>/dev/null || true
done
if [ "${1:-}" = "--with-train" ]; then
  for t in zene-merge-train zene-train-watch zene-train-ci zene-train-backup; do systemctl --user enable --now "$t.timer"; done
fi
systemctl --user is-active zene-fix.service zene-qa.service
