#!/usr/bin/env bash
# Archive the current tree, honoring Git ignores for untracked files.
set -euo pipefail

archive=$1
name=$2
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

# Git still lists files deleted but not staged yet; tar would fail on them.
(
    cd "$root"
    git ls-files -z --cached --others --exclude-standard |
        while IFS= read -r -d '' file; do
            if [[ -e $file || -L $file ]]; then printf '%s\0' "$file"; fi
        done
) |
    tar -czf "$archive" -C "$root" --null -T - --transform "s,^,$name/,"
