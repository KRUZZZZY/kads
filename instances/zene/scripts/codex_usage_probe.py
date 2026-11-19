#!/usr/bin/env python3
"""KADS quota probe for the codex (ChatGPT plan) account. Read-only.

The Codex CLI writes the plan's rate limits into every session rollout
(~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl, event_msg/token_count payload "rate_limits":
primary = 5-hour window, secondary = weekly window, each with used_percent, window_minutes,
resets_at as epoch seconds). This prints the newest observation in the KADS probe shape:
{"account":"codex","windows":[{"window":"five_hour","used_pct":..,"resets_at":..,"observed_at":..}]}
observed_at is the event's own timestamp, so KADS's staleness rules see how old it really is.
Exit 1 (no JSON) when no rollout carries rate limits.
"""
import glob, json, os, sys
from datetime import datetime, timezone

WINDOWS = {300: "five_hour", 10080: "seven_day"}


def rfc3339(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def newest_observation(files):
    for path in files:
        try:
            with open(path, "rb") as f:
                f.seek(0, 2)
                f.seek(max(0, f.tell() - 2_000_000))
                lines = f.read().decode("utf-8", "replace").splitlines()
        except OSError:
            continue
        for line in reversed(lines):
            if '"rate_limits"' not in line:
                continue
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            rl = (ev.get("payload") or {}).get("rate_limits")
            if isinstance(rl, dict) and (rl.get("primary") or rl.get("secondary")):
                return ev.get("timestamp"), rl
    return None, None


def main():
    root = os.path.expanduser(os.environ.get("CODEX_HOME", "~/.codex"))
    files = sorted(glob.glob(f"{root}/sessions/*/*/*/rollout-*.jsonl"), key=os.path.getmtime, reverse=True)[:40]
    ts, rl = newest_observation(files)
    if not rl:
        print("no codex rollout with rate_limits found", file=sys.stderr)
        return 1
    windows = []
    for key in ("primary", "secondary"):
        w = rl.get(key) or {}
        name = WINDOWS.get(w.get("window_minutes"))
        if name is None or w.get("used_percent") is None:
            continue
        entry = {"window": name, "used_pct": max(0.0, min(100.0, float(w["used_percent"])))}
        if w.get("resets_at"):
            entry["resets_at"] = rfc3339(w["resets_at"])
        if ts:
            entry["observed_at"] = ts
        windows.append(entry)
    if not windows:
        print("rate_limits had no known windows", file=sys.stderr)
        return 1
    print(json.dumps({"account": "codex", "windows": windows}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
