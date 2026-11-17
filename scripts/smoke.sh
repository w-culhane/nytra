#!/usr/bin/env bash
# Offscreen UI smoke run (no window appears), memory-capped and time-limited.
#
#   scripts/smoke.sh [name]
#
# Screenshots go to target/smoke/<name>/ (name: letters, digits, - or _;
# default "default"). Build first (cargo build), or set NYTRA_BIN to another
# build of the app, e.g. a packaged one. These are passed through when set:
# NYTRA_SERVER NYTRA_USER NYTRA_PASS NYTRA_LOOK NYTRA_ACCENT NYTRA_SMOKE_SIZE RUST_LOG
# NYTRA_SMOKE_PERF=1 runs the UI-under-sync measurement instead (see smoke.rs);
# NYTRA_SMOKE_TIMEOUT (seconds, default 180) bounds the run.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
name=${1:-default}
if [[ ! $name =~ ^[A-Za-z0-9_-]+$ ]]; then
    echo "smoke.sh: invalid name '$name'" >&2
    exit 2
fi

bin=${NYTRA_BIN:-"$root/target/debug/nytra"}
[[ -x $bin ]] || { echo "smoke.sh: no app at $bin (cargo build first)" >&2; exit 2; }

out="$root/target/smoke/$name"
mkdir -p "$out"
# Clear only previous screenshots, only in this run's own directory.
find "$out" -maxdepth 1 -type f -name '*.png' -delete

export NYTRA_SMOKE="$out"
# Instances already running (e.g. the developer's own) are not ours to report.
before=$(pgrep -x nytra | sort || true)
# Hard memory cap: if WebKit or the app misbehaves, it is killed, not the desktop.
status=0
systemd-run --user --scope --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- \
    timeout "${NYTRA_SMOKE_TIMEOUT:-180}" "$bin" || status=$?

leftover=$(comm -13 <(echo "$before") <(pgrep -x nytra | sort || true))
if [[ -n $leftover ]]; then
    echo "smoke.sh: warning: smoke instance still running: $leftover" >&2
fi
echo "smoke.sh: screenshots in $out (exit $status)"
exit "$status"
