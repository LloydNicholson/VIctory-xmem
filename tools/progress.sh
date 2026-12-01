#!/bin/bash
# A window that shows what `run.sh play` is doing before the title's own
# window opens: starting, preparing pipelines (with a bar and the time left),
# then starting the title. It closes once the title's window is up, and shows
# the last lines of the log if the run ends first. Cancel stops the run.
#
# usage: progress.sh <log> <pid of the run> <systemd unit of the run>
# VICTORY_PROGRESS=0 in run.conf (or after the mode) turns it off.
set -u
shopt -s extglob
log=$1 run_pid=$2 unit=$3
title="VIctory"

command -v zenity >/dev/null || exit 0

zpid="" zfd=""
mode=""

# One zenity window at a time: "pulse" (no known end) or "bar" (percent).
open_window() {
  local want=$1 text=$2
  if [ "$mode" = "$want" ]; then say "$text"; return; fi
  close_window
  local args=(--progress --title="$title" --width=460 --text="$text")
  if [ "$want" = pulse ]; then args+=(--pulsate); fi
  exec {zfd}> >(exec zenity "${args[@]}" 2>/dev/null)
  zpid=$!
  mode=$want
}

close_window() {
  if [ -n "$zfd" ]; then exec {zfd}>&-; fi
  if [ -n "$zpid" ]; then kill "$zpid" 2>/dev/null; wait "$zpid" 2>/dev/null; fi
  zpid="" zfd="" mode=""
}

say() { [ -n "$zfd" ] && printf '# %s\n' "$1" >&"$zfd" 2>/dev/null; }
percent() { [ -n "$zfd" ] && printf '%s\n' "$1" >&"$zfd" 2>/dev/null; }

# 32096 -> 32,096
grouped() { printf '%s' "$1" | sed ':a;s/\B[0-9]\{3\}\>/,&/;ta'; }

left() {
  local s=$1
  if (( s < 60 )); then echo "under a minute left"
  elif (( s < 90 )); then echo "about a minute left"
  else echo "about $(( (s + 30) / 60 )) min left"
  fi
}

# The window went away and we did not close it: the person pressed Cancel.
cancelled() { [ -n "$zpid" ] && ! kill -0 "$zpid" 2>/dev/null; }

# The run is a scope (run.sh's systemd-run): stopping it ends Wine with it.
stop_run() {
  systemctl --user stop "$unit.scope" 2>/dev/null || kill "$run_pid" 2>/dev/null
}

failed() {
  close_window
  local tail
  tail=$(sed 's/\x1b\[[0-9;]*m//g' "$log" | grep -vE 'victory-shader: lane|vkd3d-proton|radv is not' \
    | tail -n 8 | cut -c1-160 | sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g')
  zenity --error --title="$title" --width=640 \
    --text="$1\n\nLast lines of $log:\n\n<tt>$tail</tt>" 2>/dev/null
}

open_window pulse "Starting VIctory…"
total=0 ref_n=0 ref_secs=0 prev_n=0 prev_secs=0

# Follow the log from its start; stop when the run is gone.
exec {in}< <(tail -n +1 -F --pid="$run_pid" "$log" 2>/dev/null)
while :; do
  if ! IFS= read -r -t 1 -u "$in" line; then
    if cancelled; then
      stop_run
      exit 0
    fi
    if ! kill -0 "$run_pid" 2>/dev/null; then
      failed "The run ended before the game's window opened."
      exit 1
    fi
    continue
  fi
  line=${line//$'\e'\[*([0-9;])m/}
  case $line in
    *"title window fitted"* | *"title window made borderless"* | *GameInputCreate*)
      close_window
      exit 0
      ;;
    "Discovering pipeline recipes"*)
      open_window pulse "Scanning the game files for its graphics pipelines…"
      ;;
    *" shader translations repaired")
      open_window pulse "Repairing the shader cache: ${line%% *} done…"
      ;;
    *" pipelines known, "*" to make, "*)
      [[ $line =~ ([0-9]+)\ to\ make ]] && total=${BASH_REMATCH[1]}
      if (( total > 0 )); then
        open_window bar "Preparing $(grouped "$total") graphics pipelines…\nOnly the ones new since your last session; the next start is quicker."
        percent 0
      fi
      ;;
    [0-9]*" of "[0-9]*", "[0-9]*" s")
      if [[ $line =~ ^([0-9]+)\ of\ ([0-9]+),\ ([0-9]+)\ s$ ]] && [ "$mode" = bar ]; then
        done_n=${BASH_REMATCH[1]} all=${BASH_REMATCH[2]} secs=${BASH_REMATCH[3]}
        pct=$(( done_n * 100 / all ))
        (( pct > 99 )) && pct=99
        # The rate since a reference point at least 15 s back: the first
        # pipelines are the slow ones, so the whole run's rate overstates.
        if (( secs - ref_secs >= 30 )); then ref_n=$prev_n ref_secs=$prev_secs; fi
        if (( secs - prev_secs >= 15 )); then prev_n=$done_n prev_secs=$secs; fi
        eta=""
        if (( done_n >= 100 && secs > ref_secs && done_n > ref_n )); then
          eta=" · $(left $(( (all - done_n) * (secs - ref_secs) / (done_n - ref_n) )))"
        fi
        say "Preparing graphics pipelines: $(grouped "$done_n") of $(grouped "$all")$eta\nOnly the ones new since your last session; the next start is quicker."
        percent "$pct"
      fi
      ;;
    *" made in "*" s ("*)
      open_window pulse "Pipelines ready. Starting the game…"
      ;;
    *"rerun play to resume"* | "Error: "*)
      failed "Starting the game failed: ${line#Error: }"
      exit 1
      ;;
  esac
  if cancelled; then
    stop_run
    exit 0
  fi
done
