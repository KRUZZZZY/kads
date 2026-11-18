#!/usr/bin/env bash
# The hosted-CI loop on the trial, with no GitHub and no model (stream/train). Builds DIR with:
#   repo/        the statkit scratch repository (mk-trial.sh), remote `product` = DIR/remote.git (a local
#                bare clone; the train's candidate push goes there, nowhere else)
#   fakegh, gh/  a fake `gh`: workflow runs, failed-job logs and reruns answered from files
#   home/        the Zene instance with hosted CI ON against those fakes, [train.handoff] on, and the
#                OpenCode and Codex providers replaced by the fake adapter (fake-*.json scripts), so the
#                ci-triage reviewer answers "product" and Sol answers "done"
# One accepted branch is waiting. Then:
#   kads --home DIR/home train run        # promotes and pushes the candidate to DIR/remote.git ci/*
#   kads --home DIR/home run --once       # CI watch: build fails (product), quality-gates fails
#                                         # (infrastructure, rerun); the CI unit enters ci-triage; Sol
#                                         # gets the incident
#   kads --home DIR/home run --once       # triage and Sol sessions (fakes); the CI unit reaches fix
# Usage: mk-ci-trial.sh DIR (absolute; must not exist).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; root="$(cd "$here/../.." && pwd)"
T="${1:?usage: mk-ci-trial.sh DIR}"
case "$T" in /*) ;; *) echo "DIR must be absolute" >&2; exit 2;; esac
test ! -e "$T" || { echo "$T exists; pick a new directory" >&2; exit 2; }
K="${KADS:-$root/target/debug/kads}"
bash "$here/mk-trial.sh" "$T" >/dev/null
export GIT_AUTHOR_NAME=trial GIT_AUTHOR_EMAIL=trial@localhost GIT_COMMITTER_NAME=trial GIT_COMMITTER_EMAIL=trial@localhost
git clone -q --bare "$T/repo" "$T/remote.git"
git -C "$T/repo" remote add product "$T/remote.git"
git -C "$T/repo" fetch -q product
git -C "$T/repo" checkout -q -b feat/kads-clean trial/fix-base
printf 'def double(x):\n    return 2 * x\n' > "$T/repo/statkit/extra.py"
git -C "$T/repo" add -A && git -C "$T/repo" commit -qm "clean: add double"
git -C "$T/repo" checkout -q trial/fix-base

mkdir -p "$T/gh"
cat > "$T/fakegh" <<'EOF'
#!/bin/sh
# Fake gh for the CI trial: answers from files in ./gh, logs every call. Never reaches GitHub.
D="$(dirname "$0")/gh"
echo "$*" >> "$D/calls.log"
case "$1" in
  runs) sed "s/@SHA12@/$(echo "$2" | cut -c1-12)/g" "$D/runs.json" ;;
  failedlog) cat "$D/failed-$2.log" ;;
  runlog) cat "$D/run-$2.log" ;;
  rerun) echo "rerun requested for $2" ;;
esac
EOF
cat > "$T/gh/runs.json" <<'EOF'
{"workflow_runs": [
 {"id": 41, "name": "build", "status": "completed", "conclusion": "failure", "run_attempt": 1, "head_branch": "ci/train-1-@SHA12@", "html_url": "https://ci.invalid/41"},
 {"id": 42, "name": "quality-gates", "status": "completed", "conclusion": "failure", "run_attempt": 1, "head_branch": "ci/train-1-@SHA12@", "html_url": "https://ci.invalid/42"}
]}
EOF
printf 'linux-x86_64\tBuild\t2026-11-18T10:00:00Z statkit/extra.py:2:5: error: no matching function for call to double\n##[error]Process completed with exit code 2.\n' > "$T/gh/failed-41.log"
printf 'quality-gates\tSetup\t2026-11-18T10:00:00Z Error: No space left on device\n' > "$T/gh/failed-42.log"
U='"usage": {"requests": 1, "input": 1000, "output": 200, "cache_read": 0, "cache_write": 0, "peak_ctx": 1200, "cost_usd": 0.0}'
cat > "$T/fake-deepseek.json" <<EOF
{"cursor": true, "steps": [
 {"lines": ["triage"], "rc": 0, "delay_ms": 0, "files": [], $U, "report": "{\"outcome\": \"product\", \"summary\": \"statkit/extra.py does not compile: a real product failure.\", \"evidence\": \"statkit/extra.py:2:5: error\", \"kind\": \"compile\"}"}
]}
EOF
cat > "$T/fake-sol.json" <<EOF
{"cursor": true, "steps": [
 {"lines": ["sol"], "rc": 0, "delay_ms": 0, "files": [], $U, "report": "{\"outcome\": \"done\", \"summary\": \"CI build failure at the candidate: the CI unit is triaged as product and queued for the ci lane; no train repair needed.\"}"}
]}
EOF

python3 - "$T" <<'PY'
import re, sys, json
t = sys.argv[1]; h = t + "/home"
p = h + "/repo.toml"; s = open(p).read()
s = s.replace('bar_command = "python3 ' + t + '/bar.py"', 'bar_command = "PYTHONPATH=. python3 ' + t + '/bar.py"')
# -f: a checkout within the same second must not reuse a stale .pyc (bisection checks out old states).
s = s.replace('build = "python3 -m compileall -q statkit"', 'build = "python3 -m compileall -f -q statkit"', 1)
s += '\n[train.handoff]\nenabled = true\nstep = "train-watch"\n'
open(p, "w").write(s)
p = h + "/policy.toml"; s = open(p).read()
s, n = re.subn(r'(?ms)^(\[ci\]\n(?:#[^\n]*\n)*)enabled = false', r'\1enabled = true', s); assert n == 1
fg = t + "/fakegh"
for key, argv in [("runs_command", ["sh", fg, "runs", "{sha}"]), ("failed_log_command", ["sh", fg, "failedlog", "{run_id}"]),
                  ("run_log_command", ["sh", fg, "runlog", "{run_id}"]), ("rerun_command", ["sh", fg, "rerun", "{run_id}"]),
                  ("worktree", t + "/ci-wt")]:
    s, n = re.subn(r'(?m)^' + key + r' = .*$', key + " = " + json.dumps(argv), s); assert n == 1, key
open(p, "w").write(s)
p = h + "/providers.toml"; s = open(p).read()
for prov, script in [("opencode-go", "fake-deepseek.json"), ("openai-codex", "fake-sol.json")]:
    i = s.index('name = "%s"' % prov); end = s.find("[[", i); block = s[i:end]
    block = re.sub(r'(?m)^adapter = .*$', 'adapter = "fake"', block)
    block = re.sub(r'(?m)^env = .*$\n?', '', block)
    block = block.replace('adapter = "fake"', 'adapter = "fake"\nenv = { KADS_FAKE_SCRIPT = "%s/%s" }' % (t, script), 1)
    s = s[:i] + block + s[end:]
open(p, "w").write(s)
p = h + "/lanes.toml"; s = open(p).read()
# No fix, review or port session in this trial: it proves the routing up to the fix step.
for lane in ("deepseek-1", "duet-deepseek-deepseek", "ci-deepseek", "port-deepseek", "deepseek-qa"):
    i = s.index('name = "%s"' % lane); j = s.index("enabled = true", i); assert j - i < 400, lane
    s = s[:j] + "enabled = false" + s[j + len("enabled = true"):]
open(p, "w").write(s)
PY
"$K" --home "$T/home" config check | head -1
id=$("$K" --home "$T/home" submit feature trial-clean | tail -1)
"$K" --home "$T/home" unit move --reason "trial: accepted by hand for the CI trial" "$id" integrate >/dev/null
head=$(git -C "$T/repo" rev-parse feat/kads-clean)
sqlite3 "$T/home/state/kads.db" "insert into accepted (unit,branch,head,verdict,title,reviewer,kind,ci,at,batch_of) values ('$id','feat/kads-clean','$head','accept','trial clean','trial','feature',0,'2026-11-18T10:00:00.000Z',NULL)"
echo "CI trial: $T (unit $id waits at integrate)"
