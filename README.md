# Nytra

A desktop [Navidrome](https://www.navidrome.org/) client built with [Dioxus](https://dioxuslabs.com/).

## Layout

| Path | What |
|---|---|
| `crates/subsonic` | Async Subsonic/OpenSubsonic API client (reqwest + serde) |
| `crates/library` | Offline library: saved albums/songs (SQLite) and downloaded audio |
| `crates/player` | Queue + GStreamer (`playbin3`) engine on its own thread; `Command` in, `Event` out |
| `app` | Dioxus desktop UI |

## Setup (Fedora)

```sh
sudo dnf install webkit2gtk4.1-devel libsoup3-devel gstreamer1-devel \
  gstreamer1-plugins-base gstreamer1-plugins-good   # playback (+ -bad/-libav for more codecs)
cargo install dioxus-cli   # optional: `dx serve` for hot reload
```

## Run

```sh
# optional: prefill the login form
export NYTRA_SERVER=https://music.example.com NYTRA_USER=me NYTRA_PASS=secret
cargo run            # or: dx serve --package nytra
```

Keyboard shortcuts follow soltra's: `?` (or the toolbar's help button) lists
the ones that apply where you are, and `:` opens a command palette. hjkl or the
arrows move through the albums (j/k through an album's tracks), Enter opens or
plays, Space plays and pauses, Esc goes back. `a` / `A` add the selection to
the queue / play it next; `f` adds it to (or removes it from) your favourites,
and `F` shows only favourite albums. `w` opens the queue panel and selects the current
song, where j/k move through it, J/K move a song, x removes one and Enter plays
one; with the panel open, `[` / `]` switch queues. They're defined once, in `app/src/keys.rs`.

On Linux, Nytra appears in desktop media controls under `Nytra`. Media keys
and MPRIS clients such as `playerctl --player=nytra` can control the active
queue and read the current track. To exercise the bridge on an isolated session
bus with a silent local audio fixture:

```sh
dbus-run-session -- cargo test --locked -p nytra controls_player_on_session_bus -- --ignored
```

Live tests (use the same env vars; playback runs silently):
`cargo test --workspace -- --ignored`

## Offscreen UI smoke run

Renders the real UI (same WebKitGTK engine) without ever showing a window, steps
through login → albums → album → playback (silent), and writes PNGs. Exits
non-zero on failure. Memory-capped (2 GB) and time-limited.

```sh
cargo build
NYTRA_SERVER=https://demo.navidrome.org NYTRA_USER=demo NYTRA_PASS=demo \
  scripts/smoke.sh            # → target/smoke/default/
NYTRA_LOOK=light NYTRA_ACCENT=#3584e4 … scripts/smoke.sh light
```

`NYTRA_SMOKE_SIZE=1600x900` changes the viewport. Without `NYTRA_SERVER` it stops
after the login screen. See `app/src/smoke.rs`.

## Packaging (Linux)

`packaging/linux/` holds what every distribution installs besides the binary: the
desktop file and AppStream metainfo (`com.nytra.desktop`, the app's Wayland app
id) and, from `app/assets/nytra.svg`, the icon. Both packages use the same
installer for these files. `packaging/licenses.sh` prints the license
expression for the binary.

On **x86_64 Linux with Nix**, run `nix run .` from the checkout to launch
Nytra or `nix build .` to build the package. `nix develop` provides the Rust
toolchain (with clippy and rustfmt), the native build dependencies, and the
GIO and GStreamer paths `cargo run` needs. The flake exports
`packages.x86_64-linux.nytra`, `overlays.default`, and
`homeManagerModules.default` (`programs.nytra`, with typed `settings.account`
and `settings.offline.kbps` / `settings.offline.autoSync` options).

**Fedora:** `packaging/fedora/build-rpm.sh` (needs `rpm-build`, plus the build
dependencies `dnf builddep packaging/fedora/nytra.spec` installs) makes the
binary and source RPMs under `target/rpmbuild/`. The RPM builds offline from
vendored crates. To smoke-test the packaged binary, unpack it and point
`NYTRA_BIN` at it:

```sh
packaging/fedora/build-rpm.sh          # --without tests skips the unit tests
mkdir -p target/rpm-root && rpm2cpio target/rpmbuild/RPMS/x86_64/nytra-*.rpm \
  | (cd target/rpm-root && cpio -idm --quiet)
NYTRA_BIN=target/rpm-root/usr/bin/nytra scripts/smoke.sh rpm
```

**Arch Linux (x86_64):** With `base-devel` installed, run this from the
checkout as a regular user:

```sh
packaging/arch/build-package.sh --syncdeps
sudo pacman -U target/arch/nytra-0.1.0-1-x86_64.pkg.tar.zst
```

The script stages a source archive from the working tree and runs `makepkg`.
The recipe fetches the locked crates during preparation, then builds and tests
offline. Pass `--nocheck` to skip tests and desktop metadata validation.

## Status

- [x] Login (salted-token auth), album grid with search/sort, album page, now-playing bar
- [x] Follows the desktop light/dark preference and accent color (live)
- [x] Remembers the login: server and user in `~/.config/nytra/config.toml`, a
      salted token (never the password) in the system keyring; Settings → Sign out
- [x] Audio via GStreamer: any codec it has (Opus, FLAC, MP3, AAC…), streaming, seek, gapless, volume
- [x] Offline library in `~/.local/share/nytra/`, synced in two parts. Metadata (albums
      and songs: new music, fixed tags, removals) syncs on first launch and on Refresh;
      the library then opens instantly from disk, with or without the server. Files
      sync from Settings → Sync: the whole library as Opus (128 kbps by default, or
      `kbps` = 96 or 192 under `[offline]` in `config.toml`; transcoded by the server;
      already-Opus and small lossy files kept as they are), with covers.
      Settings shows the size on disk of the estimated total; offline, songs not
      synced yet are dimmed
- [x] Automatic sync: once something is downloaded, the offline library mirrors the
      server's while Nytra is open (a sync shortly after start, every 6 hours, and when
      the server is back). It doesn't download on a metered connection or when the
      songs left wouldn't fit with 1 GiB to spare. Turn it off in Settings or with
      `auto_sync = false` under `[offline]`; removing the downloads stops it too
- [x] Favourite songs and albums (the server's stars): hearts on the album page,
      tracks and now playing, in right-click menus, and a filter for the album grid
      (albums starred or with a starred song). Changes show at once, are saved with
      the offline library, and reach the server when it can be reached (straight
      away, on reconnecting, or before a Refresh lists the library)
- [ ] Sync controls (bitrate, pause, delete the offline copy)
- [x] MPRIS desktop media controls on Linux
- [ ] Scrobbling, artists/playlists, virtualized grid
