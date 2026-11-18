#!/usr/bin/env bash
# Build an Arch package from the current working tree.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
recipe="$root/packaging/arch/PKGBUILD"
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$root/Cargo.toml")
if [[ $(sed -n 's/^pkgver=//p' "$recipe") != "$version" ]]; then
    echo "build-package.sh: PKGBUILD pkgver must match Cargo.toml ($version)" >&2
    exit 1
fi

out="$root/target/arch"
mkdir -p "$out"
work=$(mktemp -d "$out/build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

bash "$root/packaging/linux/source-archive.sh" "$work/nytra-$version.tar.gz" "nytra-$version"
cp "$recipe" "$work/PKGBUILD"
cd "$work"

# Reuse compiled dependencies between local builds.
export NYTRA_CARGO_TARGET_DIR="$out/cargo"
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}
export PKGDEST="$out" SRCDEST="$work" BUILDDIR="$work"
flock "$out/build.lock" makepkg --force "$@"
