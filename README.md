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

## Status

- [x] Login (salted-token auth), album grid with search/sort, album page, now-playing bar
- [x] Follows the desktop light/dark preference and accent color (live)
- [x] Remembers the login: server and user in `~/.config/nytra/config.toml`, a
      salted token (never the password) in the system keyring; Settings → Sign out
- [x] Audio via GStreamer: any codec it has (Opus, FLAC, MP3, AAC…), streaming, seek, gapless, volume
- [x] Offline library in `~/.local/share/nytra/`: the album list opens instantly from
      the saved copy (refreshed from the server behind it, kept when offline), opened
      albums are saved, and Download keeps an album as Opus (128 kbps, transcoded by
      the server; already-Opus and small lossy files are kept as they are)
- [x] Offline cover art: downloaded albums keep theirs; other covers shown are cached
      in `~/.cache/nytra/` (up to 300 MB)
- [x] Downloaded albums are marked in the grid and can be shown alone; offline, songs
      that aren't downloaded are dimmed
- [ ] Whole-library sync, bitrate setting
- [ ] MPRIS, scrobbling, artists/playlists, virtualized grid
