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
sed "s#@T@#$T#g" "$here/repo.toml.in" > "$T/home/repo.toml"
echo "trial repo: $T/repo   home: $T/home"
