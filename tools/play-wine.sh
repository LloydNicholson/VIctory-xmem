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
if [ -n "${PROTON_DIR:-}" ] && [ -n "${VICTORY_PROTON_WINESERVER:-}" ]; then
  if [ -x "$VICTORY_PROTON_WINESERVER" ]; then
    mount --bind "$VICTORY_PROTON_WINESERVER" "$PROTON_DIR/files/bin/wineserver" || exit 1
    echo "wineserver: $VICTORY_PROTON_WINESERVER in place of Proton's (this run only)" >&2
  else
    echo "VICTORY_PROTON_WINESERVER=$VICTORY_PROTON_WINESERVER is not there: Proton's own wineserver runs" >&2
  fi
fi
export WINESERVER="$wineserver_cmd"
trap 'timeout -k 1s 4s "$wineserver_cmd" -k >/dev/null 2>&1 || true' EXIT
"$wine_cmd" "$@"
