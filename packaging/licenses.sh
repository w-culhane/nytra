#!/usr/bin/env bash
# Prints the SPDX license expression of the Linux binary: Nytra's own license
# AND every distinct license of the crates compiled into it (from Cargo.lock).
# Packages that bundle the crates declare this: the Fedora spec's License:
# field (which build-rpm.sh checks against it) and the Arch PKGBUILD's license=.
#
#   packaging/licenses.sh
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
own=$(sed -n 's/^license = "\([^"]*\)"/\1/p' "$root/Cargo.toml" | head -n 1)

cargo tree --manifest-path "$root/Cargo.toml" --locked -p nytra \
    -e normal --target x86_64-unknown-linux-gnu --prefix none --format '{l}' |
    python3 -I -c '
import re, sys
own = sys.argv[1]
seen = set()
for line in sys.stdin:
    lic = line.replace("(*)", "").strip()
    if not lic:
        continue
    # Old-style "A/B" means "A OR B".
    lic = re.sub(r"\s*/\s*", " OR ", lic)
    # A plain choice in one order, so "MIT OR Apache-2.0" and
    # "Apache-2.0 OR MIT" count once.
    if "(" not in lic and " AND " not in lic and " WITH " not in lic:
        lic = " OR ".join(sorted(lic.split(" OR ")))
    seen.add(lic)
seen.discard(own)
# Compound expressions in parentheses so AND binds them whole.
parts = sorted(f"({l})" if " " in l and not (l.startswith("(") and l.endswith(")")) else l for l in seen)
print(" AND ".join([own] + parts))
' "$own"
