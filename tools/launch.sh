#!/bin/bash
# Desktop launcher: `run.sh play`, with no terminal. Refuses while any VIctory
# title runs (this one or another checkout's: two at once starve each other of
# memory and the pipeline preparation drops to one process), and says so when
# no controller is on (one turned on after the start is not seen: the run has
# a network namespace of its own, so udev's hotplug messages never reach it).
# Settings come from run.conf as usual; the log goes to local/run/.
root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)

say() { notify-send -a VIctory -i applications-games "VIctory" "$1" 2>/dev/null || echo "$1" >&2; }

if ps -eo args | grep -qE '^Z:.*victory\.exe (run|warm)'; then
  say "Not started: a VIctory game is already running. Close it first."
  exit 1
fi

if ! grep -qiE '^N: Name=".*(controller|gamepad|xbox|dualsense|wireless controller)' /proc/bus/input/devices; then
  say "No controller found. Turn it on before starting: one connected later is not seen."
fi

exec "$root/run.sh" play </dev/null >/dev/null 2>&1
