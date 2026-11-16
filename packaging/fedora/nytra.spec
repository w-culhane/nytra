# Built from the source tree and its vendored crates (packaging/fedora/build-rpm.sh
# makes both tarballs), so the build needs no network: locally, in mock or COPR.

# Unit tests (not the ones that need a server); `--without tests` skips them.
%bcond tests 1

Name:           nytra
Version:        0.1.0
Release:        1%{?dist}
Summary:        Music player for Navidrome, with an offline library

# Nytra is MIT; the rest covers the crates compiled in. Regenerate with
# packaging/licenses.sh (build-rpm.sh fails while this is out of date).
License:        MIT AND ((MIT OR Apache-2.0) AND Unicode-3.0) AND (0BSD OR Apache-2.0 OR MIT) AND (Apache-2.0 AND MIT) AND (Apache-2.0 OR BSD-2-Clause OR MIT) AND (Apache-2.0 OR BSD-3-Clause) AND (Apache-2.0 OR BSL-1.0) AND (Apache-2.0 OR CC0-1.0 OR MIT-0) AND (Apache-2.0 OR CC0-1.0) AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR MIT OR Zlib) AND (Apache-2.0 OR MIT) AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT) AND (ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)) AND (ISC AND (Apache-2.0 OR ISC)) AND (MIT OR Unlicense) AND Apache-2.0 AND BSD-2-Clause AND BSD-3-Clause AND BSL-1.0 AND ISC AND MPL-2.0 AND Unicode-3.0 AND Zlib
Source0:        %{name}-%{version}.tar.gz
# `cargo vendor` of Cargo.lock: every crate, unpacked into vendor/.
Source1:        %{name}-%{version}-vendor.tar.xz

ExclusiveArch:  %{rust_arches}

# Edition 2024 with let chains.
BuildRequires:  cargo >= 1.88
BuildRequires:  rust >= 1.88
# aws-lc (rustls' crypto) is C, built by its cc build script.
BuildRequires:  gcc
# The window and webview (Dioxus desktop: tao and wry, on GTK 3 and WebKitGTK).
BuildRequires:  pkgconfig(gtk+-3.0)
BuildRequires:  pkgconfig(webkit2gtk-4.1)
BuildRequires:  pkgconfig(javascriptcoregtk-4.1)
BuildRequires:  pkgconfig(libsoup-3.0)
BuildRequires:  pkgconfig(dbus-1)
# Linked by Dioxus desktop's development websocket, even in release builds.
BuildRequires:  pkgconfig(openssl)
# Playback.
BuildRequires:  pkgconfig(gstreamer-1.0)
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib

# GStreamer plugins are loaded at run time, so nothing pulls them in on its
# own. Base: playbin3, Opus, Ogg, Vorbis, conversion. Good: HTTP streaming
# (souphttpsrc), FLAC, MP3, WAV, and audio output.
Requires:       gstreamer1-plugins-base
Requires:       gstreamer1-plugins-good
# AAC and ALAC (.m4a), through FFmpeg.
Recommends:     gstreamer1-plugin-libav

%description
Nytra is a desktop music player for Navidrome and other Subsonic-compatible
servers. It shows the whole album library at once, sorted and searched
instantly, and plays it through GStreamer with no gaps between tracks. The
library can be kept on the computer as Opus, so it plays without the server.

The login token is kept by the desktop's Secret Service, so a provider such
as GNOME Keyring or KWallet must be running to stay logged in.

%prep
%autosetup -n %{name}-%{version} -a1
mkdir -p .cargo
cat > .cargo/config.toml <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF

%build
export RUSTFLAGS="%{build_rustflags}"
cargo build --release --frozen --offline -p nytra

%install
install -Dpm0755 ${CARGO_TARGET_DIR:-target}/release/nytra %{buildroot}%{_bindir}/nytra
install -Dpm0644 packaging/linux/com.nytra.desktop.desktop \
    %{buildroot}%{_datadir}/applications/com.nytra.desktop.desktop
install -Dpm0644 packaging/linux/com.nytra.desktop.metainfo.xml \
    %{buildroot}%{_metainfodir}/com.nytra.desktop.metainfo.xml
install -Dpm0644 app/assets/nytra.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/com.nytra.desktop.svg

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/com.nytra.desktop.desktop
appstream-util validate-relax --nonet %{buildroot}%{_metainfodir}/com.nytra.desktop.metainfo.xml
%if %{with tests}
export RUSTFLAGS="%{build_rustflags}"
cargo test --release --frozen --offline --workspace
%endif

%files
%license LICENSE
%doc README.md
%{_bindir}/nytra
%{_datadir}/applications/com.nytra.desktop.desktop
%{_metainfodir}/com.nytra.desktop.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/com.nytra.desktop.svg

%changelog
* Mon Nov 16 2026 Nytra contributors - 0.1.0-1
- Initial Fedora package
