# Nytra

A desktop [Navidrome](https://www.navidrome.org/) client built with [Dioxus](https://dioxuslabs.com/).

## Layout

| Path | What |
|---|---|
| `crates/subsonic` | Async Subsonic/OpenSubsonic API client (reqwest + serde) |
| `crates/player` | Queue + audio engine on its own thread; `Command` in, `Event` out |
| `app` | Dioxus desktop UI |

## Setup (Fedora)

```sh
sudo dnf install webkit2gtk4.1-devel libsoup3-devel libxdo-devel alsa-lib-devel
cargo install dioxus-cli   # optional: `dx serve` for hot reload
```

## Run

```sh
# optional: prefill the login form
export NYTRA_SERVER=https://music.example.com NYTRA_USER=me NYTRA_PASS=secret
cargo run            # or: dx serve --package nytra
```

Live API test: `cargo test -p subsonic -- --ignored` (uses the same env vars).

## Offscreen UI smoke run

Renders the real UI (same WebKitGTK engine) without ever showing a window, steps
through login → albums → album, and writes PNGs. Exits non-zero on failure.

```sh
cargo build
NYTRA_SMOKE=target/smoke NYTRA_SERVER=https://demo.navidrome.org NYTRA_USER=demo NYTRA_PASS=demo \
  ./target/debug/nytra          # NYTRA_SMOKE_SIZE=1600x900 to change the viewport
```

Without `NYTRA_SERVER` it stops after the login screen. See `app/src/smoke.rs`.

## Status

- [x] Login (salted-token auth), album grid, album detail, now-playing bar
- [ ] Audio output: `player` currently tracks queue state but doesn't play sound
- [ ] MPRIS, scrobbling, artists/playlists/search, virtualized grid, keyring
