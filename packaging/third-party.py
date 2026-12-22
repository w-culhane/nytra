#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES.txt: the notices of everything compiled into the
Linux binary, i.e. its crates (from Cargo.lock) and the icons. Packages install
it, as those licenses ask. Run it again when the dependencies change:

  packaging/third-party.py [--check]

--check writes nothing and fails if the file is out of date. The notices that
crates leave out of what they publish are kept in packaging/third-party/.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD-PARTY-LICENSES.txt"
EXTRA = ROOT / "packaging/third-party"
TARGET = "x86_64-unknown-linux-gnu"
NOTICE = re.compile(r"(un)?licen[sc]e|copying|copyright|notice", re.I)
# Crates whose published files lack their notice, by name prefix.
MISSING = {
    "accesskit": "accesskit.txt",
    "lyon_": "lyon.txt",
    "rspolib": "rspolib.txt",
    "taffy": "taffy.txt",
}
RULE = "=" * 78


def cargo(*args):
    manifest = ["--manifest-path", str(ROOT / "Cargo.toml"), "--locked"]
    return subprocess.run(
        ["cargo", *args, *manifest], check=True, stdout=subprocess.PIPE, text=True
    ).stdout


def notices(package):
    crate = Path(package["manifest_path"]).parent
    found = [
        f
        for pattern in ("*", "LICENSES/*", "licenses/*", "aws-lc/LICENSE")
        for f in sorted(crate.glob(pattern))
        if f.is_file()
        and f.suffix not in (".rs", ".py", ".html")
        and (NOTICE.match(f.name) or f.parent.name.lower() == "licenses")
    ]
    found += [EXTRA / f for name, f in MISSING.items() if package["name"].startswith(name)]
    return found


def main():
    metadata = json.loads(
        cargo("metadata", "--format-version", "1", "--filter-platform", TARGET)
    )
    packages = {(p["name"], p["version"]): p for p in metadata["packages"]}
    tree = cargo(
        "tree", "-p", "nytra", "-e", "normal", "--target", TARGET,
        "--prefix", "none", "--format", "{p}",
    )  # fmt: skip
    used = sorted({tuple(line.split()[:2]) for line in tree.splitlines() if line})

    crates, texts, bare = [], {}, []
    for name, version in used:
        package = packages[name, version.removeprefix("v")]
        if package["source"] is None:
            continue  # Nytra's own
        label = f"{name} {package['version']}"
        crates.append(
            f"{label}: {package['license'] or 'see its notice'}\n"
            f"    https://crates.io/crates/{name}/{package['version']}"
        )
        files = notices(package)
        if not files:
            bare.append(label)
        for f in files:
            text = f.read_text("utf-8", "replace").replace("\r\n", "\n").strip("\n")
            # One copy of texts that differ only in how they're wrapped.
            texts.setdefault(" ".join(text.split()), (text, []))[1].append(label)
    if bare:
        sys.exit(f"no notice found for {', '.join(bare)}: add it to {EXTRA}")

    parts = [
        "Nytra is under the MIT license (see LICENSE). It includes the software and\n"
        "icons below, under their own licenses. Where a license is a choice, Nytra\n"
        "takes the most permissive; Slint is used under its royalty-free license.\n"
        "Each crate's source code is at the address under its name.",
        "\n".join(crates),
        "Icons: Lucide, https://lucide.dev\n\n" + (EXTRA / "lucide.txt").read_text().strip(),
    ]
    for text, users in texts.values():
        parts.append(", ".join(dict.fromkeys(users)) + "\n\n" + text)
    result = f"\n\n{RULE}\n\n".join(parts) + "\n"

    if "--check" in sys.argv[1:]:
        if not OUT.exists() or OUT.read_text() != result:
            sys.exit(f"{OUT.name} is out of date: run packaging/third-party.py")
    else:
        OUT.write_text(result)


if __name__ == "__main__":
    main()
