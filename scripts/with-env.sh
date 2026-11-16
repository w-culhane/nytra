#!/usr/bin/env bash
# Runs a command with the NYTRA_* settings from .env (e.g. a test server login):
#
#   scripts/with-env.sh cargo test -p subsonic -- --ignored
#   scripts/with-env.sh scripts/smoke.sh
#
# .env lines are taken literally (KEY=value, optionally quoted) and never
# evaluated as shell, so passwords may contain any character. Variables already
# set in the environment win. .env is gitignored; keep it that way.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
if [[ -f $root/.env ]]; then
    while IFS= read -r line || [[ -n $line ]]; do
        line=${line%$'\r'}
        [[ $line =~ ^(NYTRA_[A-Z_]+)=(.*)$ ]] || continue
        name=${BASH_REMATCH[1]}
        value=${BASH_REMATCH[2]}
        if [[ $value =~ ^\"(.*)\"$ || $value =~ ^\'(.*)\'$ ]]; then
            value=${BASH_REMATCH[1]}
        fi
        [[ -n ${!name+x} ]] || export "$name=$value"
    done <"$root/.env"
fi
exec "$@"
