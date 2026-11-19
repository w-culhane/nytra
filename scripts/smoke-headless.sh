#!/usr/bin/env bash
# The smoke run (scripts/smoke.sh) with the app's window shown on a headless
# compositor instead of rendered offscreen, so WebKit renders as it does on a
# desktop (GL, compositing), which a GTK offscreen window can't. Nothing
# appears on the real desktop: mutter runs headless, with a virtual monitor,
# its own D-Bus and its own Wayland socket, memory-capped, and the app only
# shows its window there (smoke::headless checks the socket and that there's
# no X display).
#
#   scripts/smoke-headless.sh [name]      # e.g. with NYTRA_SMOKE_PERF=grid
#
# Needs mutter (GNOME's compositor). Same settings as scripts/smoke.sh.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
name=${1:-headless}
if [[ ! $name =~ ^[A-Za-z0-9_-]+$ ]]; then
    echo "smoke-headless.sh: invalid name '$name'" >&2
    exit 2
fi
command -v mutter >/dev/null || { echo "smoke-headless.sh: needs mutter" >&2; exit 2; }
[[ -n ${XDG_RUNTIME_DIR:-} ]] || { echo "smoke-headless.sh: no XDG_RUNTIME_DIR" >&2; exit 2; }

sock="nytra-headless-$$"
unit="nytra-headless-$$"
log="$root/target/smoke/$name-mutter.log"
mkdir -p "$root/target/smoke"
systemd-run --user --scope --quiet --unit "$unit" -p MemoryMax=1500M -p MemorySwapMax=0 -- \
    dbus-run-session -- mutter --headless --wayland --no-x11 \
    --virtual-monitor 1200x800 --wayland-display "$sock" >"$log" 2>&1 &
stop() { systemctl --user stop "$unit.scope" 2>/dev/null || true; }
trap stop EXIT
for _ in $(seq 1 100); do
    [[ -S $XDG_RUNTIME_DIR/$sock ]] && break
    sleep 0.1
done
if [[ ! -S $XDG_RUNTIME_DIR/$sock ]]; then
    echo "smoke-headless.sh: mutter didn't start (see $log)" >&2
    exit 1
fi
env -u DISPLAY WAYLAND_DISPLAY="$sock" GDK_BACKEND=wayland NYTRA_SMOKE_HEADLESS=1 \
    "$root/scripts/smoke.sh" "$name"
