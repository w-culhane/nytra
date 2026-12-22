# AGENTS.md

## Project Overview

Nytra is a desktop [Navidrome](https://www.navidrome.org/) (Subsonic/OpenSubsonic)
music client built as a 5-crate Rust workspace (Rust edition 2024):

- **`crates/subsonic` (`subsonic`)** — Async Subsonic/OpenSubsonic API client
  (`reqwest` + `serde`). Handles salted-token authentication, typed library /
  star / scrobble endpoints, and media/transcode URL generation.
- **`crates/library` (`library`)** — Offline library (`Store`). Manages the
  per-account SQLite database (`library.db`), metadata & Opus audio sync,
  pinned/cached cover art, and what waits to be sent to the server: favourites
  (`star_outbox`) and plays (`play_outbox`).
- **`crates/player` (`player`)** — UI-agnostic playback queue and GStreamer
  (`playbin3`) audio engine on its own thread (`nytra-player`). Driven by
  `Command` messages via `PlayerHandle` and emitting `Event`s.
- **`crates/ui` (`ui`)** — The Slint UI (`crates/ui/ui/*.slint`), compiled to
  Rust by its `build.rs`. Its own crate so the large generated code rebuilds
  only when the `.slint` files change; `app/src/main.rs` re-exports it.
- **`app/` (`nytra`)** — Slint desktop app (`com.nytra.desktop`).
  Handles views via [`app/src/state.rs`](app/src/state.rs) and
  [`app/src/controller.rs`](app/src/controller.rs), keyboard shortcuts &
  command palette (`app/src/keys.rs` + `app/src/keys_ui.rs`), Linux MPRIS
  media controls (`app/src/mpris.rs`), system keyring login (`oo7`), live
  desktop theme/accent tracking (`mundy`), and offscreen software-renderer
  smoke runs (`app/src/smoke.rs`).
- **`packaging/`** — Shared Linux desktop/AppStream/icon installer
  (`packaging/linux/`), Nix package & Home Manager module (`packaging/nix/`),
  Fedora RPM spec and `build-rpm.sh` (`packaging/fedora/`), Arch PKGBUILD and
  `build-package.sh` (`packaging/arch/`), and SPDX license helper
  (`packaging/licenses.sh`).

## Build, Test & Lint Commands

Use the Nix devShell when `cargo`/`rustc` or native libraries (Wayland, X11,
OpenGL/xkbcommon, Fontconfig/FreeType, GStreamer) are not on the host `PATH`:

```bash
# Format, test, and lint the full workspace
nix develop --command sh -c 'cargo fmt --check && cargo test --workspace && cargo clippy --workspace --all-targets'

# Run live / ignored integration tests (requires NYTRA_SERVER, NYTRA_USER, NYTRA_PASS; audio runs silently)
nix develop --command cargo test --workspace -- --ignored

# Exercise the Linux MPRIS bridge on an isolated session bus
dbus-run-session -- cargo test --locked -p nytra controls_player_on_session_bus -- --ignored

# Offscreen UI smoke run (no window shown; writes PNGs to target/smoke/default/)
cargo build && scripts/smoke.sh

# The same with the NYTRA_* settings from a gitignored .env (e.g. a test server login)
scripts/with-env.sh scripts/smoke.sh

# Nix packaging & flake checks (remember to `git add` new files first)
nix flake show
nix build --no-link .#nytra
nix flake check
```

## Architecture & Conventions

- **Crate boundaries:** Keep Subsonic protocol/HTTP logic in `crates/subsonic`,
  offline storage/sync/cover caching in `crates/library`, and queue/GStreamer
  playback in `crates/player` (`Command` in via `PlayerHandle`, `Event` out to
  `app/src/controller.rs` / Slint properties and `app/src/mpris.rs`). `app/`
  drives the Slint UI (`crates/ui/ui/*.slint`), desktop integration, config, keyring,
  and smoke tests.
- **Configuration, state & XDG paths:**
  - `$XDG_CONFIG_HOME/nytra/config.toml` (`app/src/config.rs`) — Optional
    declarative account (`[account]`: `server`, `username`), `[offline]`
    settings (`kbps`: 96, 128, 160, or 192; `auto_sync`), and `[playback]`
    ReplayGain settings (`replay_gain`: auto, album, track, or off;
    `replay_gain_preamp_db`; `replay_gain_prevent_clipping`). Never store
    passwords or auth tokens here.
  - System keyring via `oo7` (`app/src/account.rs`) — Stores the Subsonic
    `salt:token` secret (never the plaintext password). Keep tokens out of
    `Debug` output, logs, and errors (`subsonic::SavedLogin`, `subsonic::Client`,
    `subsonic::Error`).
  - `$XDG_DATA_HOME/nytra/accounts/<key>/` (`crates/library/src/lib.rs`) —
    Per-account offline library (`library.db` in WAL mode, `tracks/`, and pinned
    `covers/`).
  - `$XDG_CACHE_HOME/nytra/accounts/<key>/covers/` — LRU-trimmed cover art
    cache.
  - `$XDG_STATE_HOME/nytra/` — Mutable remembered account (`account.toml` in
    `app/src/account.rs`, overridden by `[account]` in `config.toml` when set),
    persisted queues (`queues.json` in `app/src/queue_store.rs`, storing `Song`
    metadata only—never authenticated stream URLs), and last mixer volume
    (`volume` in `app/src/volume.rs`).
- **Declarative config safety:** `config.toml` may be a read-only symlink (e.g.
  from Home Manager). `app/src/config.rs` must refuse to overwrite read-only
  `config.toml` files, and the settings page (`app/src/settings_ui.rs`) keeps
  its settings locked when `config.toml` is read-only.
- **Smoke run isolation:** When `NYTRA_SMOKE` is set (`app/src/smoke.rs`), never
  read or write the user's real config, keyring, offline library, or saved
  volume; keep smoke state/library inside the smoke directory and use
  `player::Output::Null`.
- **Keyboard shortcuts & focus routing:** Define keyboard commands once in
  `app/src/keys.rs` so key bindings, the `?` help pane, and the `:` command
  palette stay in sync. Slint `FocusScope` key events are translated and
  dispatched in `app/src/keys_ui.rs`.
- **Controls:** Build buttons from `widgets.slint` (`Press` underneath), which
  gives them Tab focus, Enter/Space, a tooltip and a name for screen readers.
  Give icon-only buttons a `tip`, and controls on an overlay their `layer`
  (`Layers` in `theme.slint`), so Tab stays inside it. A widget with the focus
  may vanish: `input::rescue_focus` then returns the keys to the page.
- **Formatting & style:** Keep `cargo fmt --check` and
  `cargo clippy --workspace --all-targets` clean. Write focused unit tests
  alongside the module you change.

## Keeping Packaging in Sync

- **`app/src/config.rs` changes:** Update typed options and TOML serialization
  in `packaging/nix/hm-module.nix`. Keep `programs.nytra.settings` free of
  plaintext password or token options.
- **New native or runtime dependencies:** Update `packaging/nix/package.nix`
  (`nativeBuildInputs`, `buildInputs`), `flake.nix` (devShell env vars such as
  `GST_PLUGIN_SYSTEM_PATH_1_0` if runtime plugins change),
  `packaging/fedora/nytra.spec`, and `packaging/arch/PKGBUILD`.
- **Desktop integration files:** `packaging/linux/install.sh` installs the
  binary, `com.nytra.desktop.desktop`, `com.nytra.desktop.metainfo.xml`, and
  `app/assets/nytra.svg` across Nix, Fedora, and Arch. Keep `APP_ID`
  (`com.nytra.desktop` in `app/src/main.rs`) matching the installed files.
- **Crate dependency & license changes:** Regenerate the SPDX license expression
  with `packaging/licenses.sh` and update `License:` in
  `packaging/fedora/nytra.spec` and `license=` in `packaging/arch/PKGBUILD`.
  Regenerate `THIRD-PARTY-LICENSES.txt` with `packaging/third-party.py`. The
  settings page shows Slint's `AboutSlint` widget: its royalty-free license
  asks for it.
- **Version bumps:** The version lives in `[workspace.package]` in `Cargo.toml`.
  Match it in `Version:` in `packaging/fedora/nytra.spec` and `pkgver=` in
  `packaging/arch/PKGBUILD` (their build scripts refuse a mismatch), and add a
  `<release>` to `packaging/linux/com.nytra.desktop.metainfo.xml`.
- **Nix flake evaluation & fileset:** Nix flakes only see git-tracked
  files—stage new files with `git add` before running `nix build` or
  `nix flake check`. If the build needs new top-level paths, add them to
  `fileset` in `packaging/nix/package.nix`.

## Git & Workflow Preferences

- Make small, focused commits with concise imperative messages.
- Include a `Co-Authored-By:` trailer citing the AI model/agent on commits you
  author.
- Run formatting, tests, and clippy before committing Rust changes; validate
  Nix builds/evals before committing Nix changes.
