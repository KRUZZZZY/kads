#!/usr/bin/env bash
# Builds the real-session trial: a scratch git repository with two planted bugs and a KADS home that is
# the Zene instance with only repo.toml replaced. Usage: mk-trial.sh [DIR]   (default ~/kads-trial)
# Nothing here touches the product tree or the Python pipeline. Re-running wipes DIR/home and DIR/repo.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
T="${1:-$HOME/kads-trial}"
case "$T" in /*) ;; *) echo "DIR must be absolute" >&2; exit 2;; esac
mkdir -p "$T"
find "$T" -mindepth 1 -maxdepth 1 \( -name home -o -name repo -o -name worktrees \) -exec rm -rf {} +
mkdir -p "$T/repo" "$T/worktrees"
cp -r "$here/repo/." "$T/repo/"
git -C "$T/repo" init -q -b main
git -C "$T/repo" -c user.name=trial -c user.email=trial@localhost add -A
git -C "$T/repo" -c user.name=trial -c user.email=trial@localhost commit -q -m "statkit: initial import"
git -C "$T/repo" branch trial/fix-base
cp -r "$root/instances/zene" "$T/home"
cp "$here/bar.py" "$T/bar.py"
sed "s#@T@#$T#g" "$here/repo.toml.in" > "$T/home/repo.toml"
# The trial never notifies a person and never runs hosted CI: notices go to $T/notify.log.
python3 - "$T" <<'PY'
import re, sys
t = sys.argv[1]
p = t + "/home/policy.toml"
s = open(p).read()
s, n1 = re.subn(r'(?m)^command = \["notify-me"\]$', 'command = ["/bin/sh", "-c", "printf \'%s\\\\n\' \\"$1\\" >> ' + t + '/notify.log", "notify"]', s)
s, n2 = re.subn(r'(?ms)^(\[ci\]\n(?:#[^\n]*\n)*)enabled = true', r'\1enabled = false', s)
assert n1 == 1 and n2 == 1, (n1, n2)
open(p, "w").write(s)
# The trial exercises bugs as well as features, so its DeepSeek fix lanes take any kind.
p = t + "/home/lanes.toml"
s = open(p).read()
for lane in ("deepseek-1", "duet-deepseek-deepseek"):
    i = s.index('name = "%s"' % lane)
    j = s.index('kind = "feature"', i)
    assert j - i < 300, lane
    s = s[:j] + 'kind = "any"' + s[j + len('kind = "feature"'):]
open(p, "w").write(s)
PY
echo "trial repo: $T/repo   home: $T/home"
