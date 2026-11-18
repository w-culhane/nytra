#!/usr/bin/env bash
# Archive the current tree, honoring Git ignores for untracked files.
set -euo pipefail

archive=$1
name=$2
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

(cd "$root" && git ls-files -z --cached --others --exclude-standard) |
    tar -czf "$archive" -C "$root" --null -T - --transform "s,^,$name/,"
