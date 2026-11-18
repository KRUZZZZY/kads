#!/usr/bin/env bash
# A KADS home for one supervised unit on the REAL Zene repository, isolated from the Python queue: the
# Zene instance with an empty store (no import), notices to a file, hosted CI off, no train, no
# import-new, one session at a time. Units are submitted by hand with ids the Python never uses.
# Usage: mk-zene-test.sh [DIR]   (default ~/kads-zene-test). Re-running wipes DIR/home.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; root="$(cd "$here/../.." && pwd)"
T="${1:-$HOME/kads-zene-test}"
mkdir -p "$T"; rm -rf "$T/home"; cp -r "$root/instances/zene" "$T/home"
python3 - "$T" <<'PY'
import re, sys
t = sys.argv[1]
p = t + "/home/policy.toml"; s = open(p).read()
s, a = re.subn(r'(?m)^command = \["notify-me"\]$', 'command = ["/bin/sh", "-c", "printf \'%s\\\\n\' \\"$1\\" >> ' + t + '/notify.log", "notify"]', s)
s, b = re.subn(r'(?ms)^(\[ci\]\n(?:#[^\n]*\n)*)enabled = true', r'\1enabled = false', s)
s, c = re.subn(r'(?m)^max_concurrent = \d+', 'max_concurrent = 1', s)
assert (a, b, c) == (1, 1, 1), (a, b, c)
open(p, "w").write(s)
p = t + "/home/schedule.toml"; s = open(p).read()
for job in ("merge-train", "import-new", "backup", "benchmark", "digest", "autopilot"):
    i = s.index('name = "%s"' % job)
    s = s[:i] + 'name = "%s"\nenabled = false' % job + s[i + len('name = "%s"' % job):]
open(p, "w").write(s)
PY
"$root/target/debug/kads" --home "$T/home" config check | head -1
echo "zene test home: $T/home"
