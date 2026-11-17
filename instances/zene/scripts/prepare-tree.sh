#!/usr/bin/env bash
# Prepare one unit worktree before a fix session: configure it when it is not configured, then build
# `zene` (the port of prepare_tree() in the Python qwen/qwenfix.py). Run by KADS as `[commands] prepare`
# with the repository's [session_env]. Usage: prepare-tree.sh <worktree>
# Exit: 0 built; 3 no clap/vst3sdk donor; 4 configure failed; otherwise the build's exit code.
set -uo pipefail
wt="${1:?worktree}"
here="$(cd "$(dirname "$0")" && pwd)"
prog="${ZENE_PROG:-$HOME/Documents/AI_KOS_PROJECT/projects/zene-studio-program}"
bunny="${ZENE_BUNNY:-$HOME/.local/share/zene-bunny-fix/bunny}"
cmake=/usr/bin/cmake
build="$wt/build"

# The driver's own configure and build run without the guard shims: CMake must init submodules itself.
clean_path=""
IFS=':' read -r -a parts <<< "$PATH"
for p in "${parts[@]}"; do
  case "$p" in */zene-bunny-fix/bunny/shims|*/zene-bunny-fix/qwen/shims) ;; *) clean_path="${clean_path:+$clean_path:}$p" ;; esac
done
export PATH="$clean_path"
unset LMMS_PLUGIN_DIR

configured=0
if [ -f "$build/CMakeCache.txt" ] && { [ -f "$build/Makefile" ] || [ -f "$build/build.ninja" ]; }; then configured=1; fi
if [ "$configured" = 0 ]; then
  rm -f "$build/CMakeCache.txt"            # a half-written cache from a failed configure
  mkdir -p "$build"
  # A build tree owns its CLAP headers and VST3 SDK: copy them from a tree that has them, never point.
  for sub in clap vst3sdk; do
    [ -d "$build/$sub" ] && continue
    donor=""
    for d in "$prog/zene-cachyos/build" "$prog"/zene-*/build; do
      if [ -d "$d/$sub" ]; then donor="$d/$sub"; break; fi
    done
    if [ -z "$donor" ]; then echo "no $sub checkout in any build tree to copy"; exit 3; fi
    cp -a --reflink=auto "$donor" "$build/$sub" || exit 3
  done
  mapfile -t args < <(grep -v '^#' "$here/cmake-args.txt" | grep .)
  echo "\$ $cmake -S $wt -B $build ${args[*]}"
  if ! "$cmake" -S "$wt" -B "$build" "${args[@]}"; then
    rm -f "$build/CMakeCache.txt"          # so the next attempt configures again
    echo "configure failed"; exit 4
  fi
fi
# Share root-build admission and compiler tokens with every other build on the machine.
echo "\$ build_guard -- $cmake --build $build --target zene"
if [ -f "$bunny/build_guard.py" ]; then
  exec python3 "$bunny/build_guard.py" -- "$cmake" --build "$build" --target zene
fi
exec "$cmake" --build "$build" --target zene -j4
