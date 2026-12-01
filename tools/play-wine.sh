#!/bin/bash
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
server=$root/deps/wineserver/server/wineserver
wine_cmd="${WINE_BIN:-wine}"
wineserver_cmd="${WINESERVER_BIN:-wineserver}"
if [ -z "${PROTON_DIR:-}" ] && [ "${VICTORY_WINE_VIEW_TREE:-1}" != 0 ] && [ -x "$server" ]; then
  if [ "$("$wine_cmd" --version)" = "$(cat "$root/deps/wineserver/version" 2>/dev/null)" ]; then
    mount --bind "$server" "$(command -v wineserver)" || exit 1
  else
    echo "the system wine changed: run $root/setup.sh wine to get the patched wineserver back" >&2
  fi
fi
# Under Proton, VICTORY_PROTON_WINESERVER=<path> (run.conf) puts a
# wineserver built from that Proton's own Wine with patches/wine.patch (the
# view tree; see patches/wine-proton-cachyos.patch) in place of Proton's, for
# this run only: a bind mount in the run's private mount namespace. Proton's
# files are not touched; without the line, Proton's own server runs. Its
# Wine ignores WINESERVER, hence the mount.
# The server must be built for this very Proton release (its wineserver
# protocol); a proton-version file beside the build (its `version`, copied
# at build time) says which. Another release: Proton's own server runs.
if [ -n "${PROTON_DIR:-}" ] && [ -n "${VICTORY_PROTON_WINESERVER:-}" ]; then
  built_for=$(cat "$(dirname "$VICTORY_PROTON_WINESERVER")/../proton-version" 2>/dev/null)
  if [ -x "$VICTORY_PROTON_WINESERVER" ] && [ "$built_for" != "$(cat "$PROTON_DIR/version" 2>/dev/null)" ]; then
    echo "the patched wineserver was built for Proton '${built_for:-?}', this is '$(cat "$PROTON_DIR/version" 2>/dev/null)': Proton's own wineserver runs (rebuild it for this one)" >&2
  elif [ -x "$VICTORY_PROTON_WINESERVER" ]; then
    mount --bind "$VICTORY_PROTON_WINESERVER" "$PROTON_DIR/files/bin/wineserver" || exit 1
    echo "wineserver: $VICTORY_PROTON_WINESERVER in place of Proton's (this run only)" >&2
  else
    echo "VICTORY_PROTON_WINESERVER=$VICTORY_PROTON_WINESERVER is not there: Proton's own wineserver runs" >&2
  fi
fi
export WINESERVER="$wineserver_cmd"
trap 'timeout -k 1s 4s "$wineserver_cmd" -k >/dev/null 2>&1 || true' EXIT
# Pads switched on (or back on) while the title runs. Our network namespace
# (unshare -n in run.sh) hears no uevents, neither the kernel's nor udevd's,
# so udev monitors never learn of a new device: have Wine's HID bus and SDL
# watch /dev with inotify instead. Removals were seen either way.
export SDL_JOYSTICK_DISABLE_UDEV=1 SDL_HIDAPI_UDEV=0
if [ -f "${WINEPREFIX:-}/system.reg" ] && ! grep -q '^"DisableUdevd"=dword:00000001' "$WINEPREFIX/system.reg"; then
  "$wine_cmd" reg add 'HKLM\System\CurrentControlSet\Services\winebus' /v DisableUdevd /t REG_DWORD /d 1 /f >/dev/null 2>&1 ||
    echo "could not set winebus DisableUdevd: pads switched on mid-game may go unseen" >&2
fi
"$wine_cmd" "$@"
