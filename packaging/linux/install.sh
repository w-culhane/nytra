#!/bin/sh
# Stage the executable and desktop integration files in a package root.
set -eu

binary=$1
bindir=$2
datadir=$3
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
app_id=com.nytra.desktop

install -Dpm0755 "$binary" "$bindir/nytra"
install -Dpm0644 "$here/$app_id.desktop" "$datadir/applications/$app_id.desktop"
install -Dpm0644 "$here/$app_id.metainfo.xml" "$datadir/metainfo/$app_id.metainfo.xml"
install -Dpm0644 "$here/../../app/assets/nytra.svg" \
    "$datadir/icons/hicolor/scalable/apps/$app_id.svg"
