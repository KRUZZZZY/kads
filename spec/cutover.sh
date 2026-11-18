#!/usr/bin/env bash
# Cutover from the Python pipeline to KADS on the Zene instance (spec/CUTOVER.md phase 2, zero shadow
# days by owner decision 2026-11-17). Usage: cutover.sh [--max-concurrent N]   (default 1)
# Rollback: spec/rollback.sh. Kept running: zene-jobserver (make tokens), zene-usage-monitor.timer
# (KADS quota probes read its files), zene-task-pipeline (task preparation; KADS takes new work in
# through its import-new job), zene-t3, zene-triage.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
N=1; [ "${1:-}" = "--max-concurrent" ] && N="$2"
H="$HOME/.config/kads/zene"; Q="$HOME/.local/share/zene-bunny-fix/qwen"; B="$HOME/.local/bin"
stamp="$(date -u +%Y%m%dT%H%M%SZ)"; log="$HOME/.local/share/kads/cutover-$stamp.log"
mkdir -p "$HOME/.local/share/kads" "$B"; exec > >(tee -a "$log") 2>&1
echo "== cutover $stamp, max_concurrent $N"
[ -e "$H" ] && { echo "refusing: $H already exists (a home is never overwritten)"; exit 2; }

echo "== 1. release binary"
(cd "$root" && cargo build --release -p kads-cli -j6 2>&1 | tail -1)
install -m 755 "$root/target/release/kads" "$B/kads"; K="$B/kads"; "$K" --version

echo "== 2. stop the Python loops (graceful: running sessions get the stop flag, then the unit stops)"
touch "$Q/STOP-FIX" "$Q/STOP-QA"
for u in zene-fix.service zene-qa.service; do systemctl --user disable --now "$u" || true; done
for t in zene-autopilot zene-digest zene-daily-review zene-merge-train zene-train-watch zene-train-ci zene-train-backup zene-worker-views zene-control-snapshot zene-reset-reserve; do
  systemctl --user disable --now "$t.timer" 2>/dev/null || true
done
systemctl --user is-active zene-fix.service zene-qa.service zene-merge-train.service || true
rm -f "$Q/STOP-FIX" "$Q/STOP-QA"

echo "== 3. home and final import"
mkdir -p "$(dirname "$H")"; cp -r "$root/instances/zene" "$H"
sed -i -E "s/^max_concurrent = [0-9]+/max_concurrent = $N/" "$H/policy.toml"
# The merge train starts switched off: it is turned on by hand once a first unit has gone through
# fix and review on the live home (`sed -i` the same line back, or edit schedule.toml; KADS reloads).
sed -i 's/^name = "merge-train"$/name = "merge-train"\nenabled = false/' "$H/schedule.toml"
"$K" --home "$H" config check | head -3
"$K" --home "$H" import-legacy "$Q" | tail -22

echo "== 4. preflight"
"$K" --home "$H" doctor | grep -E "^\[bad\]|^doctor:" || true
"$K" --home "$H" plan | head -12

echo "== 5. service"
cat > "$HOME/.config/systemd/user/kads-zene.service" <<U
[Unit]
Description=KADS supervisor (Zene instance)
After=network-online.target
# stream/observe: a supervisor that refuses to start (corrupt store, second supervisor) is not
# restarted for ever: five failed starts in 15 minutes leave the unit failed (it sends the owner one
# notice with the fix before it exits).
StartLimitIntervalSec=15min
StartLimitBurst=5

[Service]
# stream/observe: Type=notify. kads sends READY=1 once its store passed the integrity check and
# WATCHDOG=1 at the end of every cycle. A loop that stops cycling for 20 minutes (schedule jobs
# run on their own threads with a 3-minute wait, so only a real hang gets here) is restarted, and
# the new supervisor releases what the old one held (in-flight claims, train lock, sweeps).
# Needs a kads binary from stream/observe or later: an older one never sends READY=1.
Type=notify
NotifyAccess=main
WatchdogSec=20min
TimeoutStartSec=10min
ExecStart=%h/.local/bin/kads --home %h/.config/kads/zene run
Restart=on-failure
RestartSec=30
KillMode=mixed
TimeoutStopSec=6h
Environment=PATH=%h/.local/bin:%h/.cargo/bin:%h/.hermes/node/bin:/usr/local/bin:/usr/bin:/bin
Environment=LANG=en_GB.UTF-8
Environment=TMPDIR=%h/.cache/zene-tmp
MemoryHigh=18G
MemoryMax=24G

[Install]
WantedBy=default.target
U
systemctl --user daemon-reload
systemctl --user enable --now kads-zene.service
sleep 5; "$K" --home "$H" status | head -12
echo "== done. log: $log"
