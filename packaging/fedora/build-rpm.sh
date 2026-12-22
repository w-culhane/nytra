#!/usr/bin/env bash
# Builds the Fedora RPMs (binary and source) from the working tree:
#
#   packaging/fedora/build-rpm.sh [rpmbuild options, e.g. --without tests]
#
# Makes the two sources the spec builds from, without network: the tree
# (files git tracks or would track: never target/ or the gitignored .env)
# and `cargo vendor` of Cargo.lock (cached by Cargo.lock's hash). The build
# is memory-capped and runs 4 jobs at a time. RPMs land in target/rpmbuild.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
spec="$root/packaging/fedora/nytra.spec"
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$root/Cargo.toml" | head -n 1)
spec_version=$(sed -n 's/^Version: *//p' "$spec")
if [[ $version != "$spec_version" ]]; then
    echo "build-rpm.sh: Cargo.toml is $version but the spec is $spec_version" >&2
    exit 1
fi
licenses=$("$root/packaging/licenses.sh")
if [[ $(sed -n 's/^License: *//p' "$spec") != "$licenses" ]]; then
    echo "build-rpm.sh: the spec's License: is out of date; it should be:" >&2
    echo "$licenses" >&2
    exit 1
fi
"$root/packaging/third-party.py" --check

topdir=${RPMBUILD_TOPDIR:-"$root/target/rpmbuild"}
name="nytra-$version"
# Only what rpmbuild makes: RPMBUILD_TOPDIR may hold other things.
rm -rf "$topdir"/{BUILD,BUILDROOT,SOURCES/"$name".tar.gz,SOURCES/"$name"-vendor.tar.xz,tmp}
mkdir -p "$topdir"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS,tmp}

# The tree.
bash "$root/packaging/linux/source-archive.sh" "$topdir/SOURCES/$name.tar.gz" "$name"

# The crates, vendored once per Cargo.lock.
lock_hash=$(sha256sum "$root/Cargo.lock" | cut -c1-16)
vendor_cache="$root/target/rpm-vendor/$lock_hash.tar.xz"
if [[ ! -f $vendor_cache ]]; then
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    (cd "$work" && cargo vendor --quiet --locked --versioned-dirs \
        --manifest-path "$root/Cargo.toml" vendor >/dev/null)
    mkdir -p "$(dirname "$vendor_cache")"
    tar -cJf "$vendor_cache.tmp" -C "$work" vendor
    mv "$vendor_cache.tmp" "$vendor_cache"
fi
cp "$vendor_cache" "$topdir/SOURCES/$name-vendor.tar.xz"

# Outside the build tree wiped above, so later runs only rebuild what changed.
# (Unset in mock or COPR: the spec builds in the unpacked tree as usual.)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$root/target/rpm-cargo"}
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}

# Local builds skip Fedora's defaults that dominate build time: full debuginfo
# with one codegen unit, debuginfo subpackages, and zstd -19. With no
# debuginfo pass to strip the binary, rustc does.
systemd-run --user --scope --quiet -p MemoryMax=6G -p MemorySwapMax=0 -- \
    rpmbuild -ba \
        --define "_topdir $topdir" \
        --define "_tmppath $topdir/tmp" \
        --define "debug_package %{nil}" \
        --define "build_rustflags -Copt-level=3 -Cstrip=symbols" \
        --define "_binary_payload w3.zstdio" \
        "$@" "$spec"

echo "build-rpm.sh: RPMs in $topdir/RPMS and $topdir/SRPMS"
