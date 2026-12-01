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

# VICTORY_GAMESCOPE=1 (the Lab's test settings): inside gamescope, which
# gives the title a 3840x2160 screen and shrinks it to the monitor
# (supersampling, like DSR or VSR), with a 3840x2160 output rendered at the
# title's own 67% (2560x1440) whatever run.conf says; gamescope's Super+S
# then saves a 3840x2160 PNG, the overlay included.
# VICTORY_GAMESCOPE_SCREEN=WxH names the monitor's size if it is not found.
if [ "${VICTORY_GAMESCOPE:-0}" = 1 ]; then
  screen=${VICTORY_GAMESCOPE_SCREEN:-$(kscreen-doctor -o 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' \
    | awk '/Geometry:/ {print $3; exit}')}
  [[ $screen =~ ^[0-9]+x[0-9]+$ ]] || screen=1920x1080
  exec gamescope -w 3840 -h 2160 -W "${screen%x*}" -H "${screen#*x}" -f --force-windows-fullscreen \
    -- "$root/run.sh" play VICTORY_OUTPUT=3840x2160 VICTORY_RENDER_SCALE=0.6666667 VICTORY_FSR_4K=0 \
    </dev/null >/dev/null 2>&1
fi

exec "$root/run.sh" play </dev/null >/dev/null 2>&1
