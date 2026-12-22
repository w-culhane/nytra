# Nytra

A desktop music player for [Navidrome](https://www.navidrome.org/) and other
Subsonic-compatible servers, built with [Slint](https://slint.dev/) and
GStreamer. Linux only for now.

- Browse the whole library at once: albums, artists and playlists, searched
  and sorted instantly.
- Gapless playback of anything GStreamer decodes, with several play queues
  that are remembered across restarts.
- An offline library: metadata syncs on its own, and the audio can be
  downloaded as Opus so everything plays without the server.
- Favourites (the server's stars) that work offline and sync when the server
  is back.
- Reports plays to the server, those made offline once it's back.
- Keyboard-driven: `?` lists the shortcuts that apply where you are, and `:`
  opens a command palette.
- Follows the desktop's light/dark preference, accent color and reduced motion
  setting, and shows up in desktop media controls (MPRIS).

## Install

**Nix** (x86_64 Linux): `nix run .` from the checkout, or `nix build .`. The
flake also exports `overlays.default` and a Home Manager module
(`homeManagerModules.default`, `programs.nytra`).

**Fedora:** `packaging/fedora/build-rpm.sh` builds RPMs under
`target/rpmbuild/`. It needs `rpm-build` and the dependencies that
`dnf builddep packaging/fedora/nytra.spec` installs.

**Arch:** with `base-devel` installed,
`packaging/arch/build-package.sh --syncdeps` builds a package under
`target/arch/`; install it with `pacman -U`.

## Build from source

`nix develop` provides everything. On Fedora, install what the package builds
from and runs with (Rust must be 1.96 or newer):

```sh
sudo dnf builddep packaging/fedora/nytra.spec
sudo dnf install gstreamer1-plugins-base gstreamer1-plugins-good
```

Then:

```sh
cargo run
```

Setting `NYTRA_SERVER`, `NYTRA_USER` and `NYTRA_PASS` prefills the login form.

## Configuration

Nytra remembers your login after you sign in: the server and username under
`~/.local/state/nytra/`, and a salted token (never the password) in the system
keyring, so a Secret Service provider such as GNOME Keyring or KWallet must be
running.

`~/.config/nytra/config.toml` is optional:

```toml
[account]            # declare the account instead of remembering it
server = "https://music.example.com"
username = "me"

[offline]
kbps = 128           # bitrate of downloaded Opus files: 96, 128, 160 or 192
auto_sync = true     # keep the offline library in step with the server

[playback]
replay_gain = "auto"                 # auto, album, track or off
replay_gain_preamp_db = 0.0          # added to the tagged gain, -12 to 12
replay_gain_prevent_clipping = true  # hold the gain back when a peak would clip
```

`auto` uses album gain while the queue is one unshuffled album and track gain
otherwise.

The offline library lives in `~/.local/share/nytra/`. Downloads are started
and removed from Settings.

## Development

```sh
cargo fmt --check && cargo test --workspace && cargo clippy --workspace --all-targets
cargo test --workspace -- --ignored    # live tests; need the NYTRA_* variables above
cargo build && scripts/smoke.sh        # offscreen UI run; screenshots in target/smoke/default/
```

The smoke run drives the real UI without showing a window and never touches
your config, keyring or library; `scripts/smoke.sh` and `app/src/smoke.rs`
document its options. `scripts/with-env.sh <command>` runs a command with the
`NYTRA_*` settings from a gitignored `.env`.

The workspace has five crates: `crates/subsonic` (API client),
`crates/library` (offline library), `crates/player` (queue and GStreamer
engine), `crates/ui` (the Slint UI) and `app` (the application). `AGENTS.md`
describes the architecture, conventions and how to keep `packaging/` in sync.

## License

MIT; see `LICENSE`. The crates and icons it includes keep their own licenses,
collected in `THIRD-PARTY-LICENSES.txt`.

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)
