//! `$XDG_CONFIG_HOME/nytra/config.toml` (else `~/.config/nytra/config.toml`):
//! optional declarative account (`[account]`, e.g. from Home Manager) and the
//! offline library's settings (`[offline]`). A change reads the file, changes
//! its part and writes the whole file back, so saving one part never loses
//! another. Read-only files (such as a Home Manager symlink into `/nix/store`)
//! are never overwritten.
//!
//! Smoke runs never read or write it: they get the defaults, kept in memory.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};

const APP: &str = "nytra";

/// The bitrates offered for downloaded Opus files. `config.toml` can also ask
/// for the others in [`library::BITRATES`].
pub const KBPS_CHOICES: [u32; 3] = [96, 128, 160];

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub account: Option<Account>,
    #[serde(default)]
    pub offline: OfflineConfig,
    #[serde(default)]
    pub playback: PlaybackConfig,
}

/// ReplayGain loudness normalization mode in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplayGainMode {
    #[default]
    Auto,
    Album,
    Track,
    Off,
}

pub const REPLAY_GAIN_MODES: [ReplayGainMode; 4] = [
    ReplayGainMode::Auto,
    ReplayGainMode::Album,
    ReplayGainMode::Track,
    ReplayGainMode::Off,
];

impl From<ReplayGainMode> for player::ReplayGainMode {
    fn from(mode: ReplayGainMode) -> Self {
        match mode {
            ReplayGainMode::Auto => Self::Auto,
            ReplayGainMode::Album => Self::Album,
            ReplayGainMode::Track => Self::Track,
            ReplayGainMode::Off => Self::Off,
        }
    }
}

/// `[playback]`: audio playback settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    pub replay_gain: ReplayGainMode,
    /// Pre-amplification in dB (`player::MIN_PREAMP_DB..=player::MAX_PREAMP_DB`).
    pub replay_gain_preamp_db: f32,
    /// Reduce gain when peak metadata indicates clipping would occur.
    pub replay_gain_prevent_clipping: bool,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            replay_gain: ReplayGainMode::Auto,
            replay_gain_preamp_db: 0.0,
            replay_gain_prevent_clipping: true,
        }
    }
}

impl PlaybackConfig {
    fn checked(self) -> Self {
        let preamp = if self.replay_gain_preamp_db.is_finite() {
            self.replay_gain_preamp_db
                .clamp(player::MIN_PREAMP_DB, player::MAX_PREAMP_DB)
        } else {
            0.0
        };
        Self {
            replay_gain_preamp_db: preamp,
            ..self
        }
    }

    pub fn replay_gain_config(self) -> player::ReplayGainConfig {
        let checked = self.checked();
        player::ReplayGainConfig {
            mode: checked.replay_gain.into(),
            preamp_db: checked.replay_gain_preamp_db,
            prevent_clipping: checked.replay_gain_prevent_clipping,
        }
    }
}

/// Server and username; the token is in the keyring, never here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub server: String,
    pub username: String,
}

/// `[offline]`: how the offline library downloads. Read when a sync starts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OfflineConfig {
    /// Bitrate of downloaded Opus files: one of [`library::BITRATES`].
    pub kbps: u32,
    /// Once something is downloaded, sync on its own (at start, every few
    /// hours, and when the server is back) so the offline library mirrors
    /// the server's (see `offline::auto_sync`).
    pub auto_sync: bool,
}

impl Default for OfflineConfig {
    fn default() -> Self {
        Self {
            kbps: 128,
            auto_sync: true,
        }
    }
}

impl OfflineConfig {
    /// A hand-edited value that isn't supported falls back to the default.
    fn checked(self) -> Self {
        if library::BITRATES.contains(&self.kbps) {
            self
        } else {
            tracing::warn!(
                kbps = self.kbps,
                "unsupported offline bitrate; using the default"
            );
            Self {
                kbps: Self::default().kbps,
                ..self
            }
        }
    }
}

fn enabled() -> bool {
    crate::smoke::dir().is_none()
}

fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(APP))
}

/// Whether `config.toml` is read-only (for instance, a Home Manager symlink
/// into `/nix/store`) and must not be overwritten.
pub fn is_read_only() -> bool {
    dir()
        .filter(|_| enabled())
        .is_some_and(|dir| is_read_only_in(&dir))
}

pub(crate) fn is_read_only_in(dir: &Path) -> bool {
    let path = dir.join("config.toml");
    std::fs::metadata(&path).is_ok_and(|meta| meta.permissions().readonly())
}

/// The config as saved; the defaults for smoke runs, or if there is none.
pub fn read() -> Config {
    match dir().filter(|_| enabled()) {
        Some(dir) => read_from(&dir),
        None => Config::default(),
    }
}

/// Changes the saved config with `change`. Smoke runs save nothing.
pub fn update(change: impl FnOnce(&mut Config)) -> std::io::Result<()> {
    if !enabled() {
        return Ok(());
    }
    let dir = dir().ok_or_else(|| std::io::Error::other("no home directory"))?;
    update_in(&dir, change)
}

pub(crate) fn update_in(dir: &Path, change: impl FnOnce(&mut Config)) -> std::io::Result<()> {
    // Unlike `read_from`, never take a file that can't be read for an empty
    // one: writing that back would drop everything in it.
    let mut config = match std::fs::read_to_string(dir.join("config.toml")) {
        Ok(text) => toml::from_str(&text).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("config.toml has a mistake in it, so it was left as it is: {e}"),
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e),
    };
    change(&mut config);
    write_to(dir, &config)
}

/// The offline settings now in use (read from the file on first use).
static OFFLINE: LazyLock<RwLock<OfflineConfig>> =
    LazyLock::new(|| RwLock::new(read().offline.checked()));

pub fn offline() -> OfflineConfig {
    *OFFLINE.read().unwrap_or_else(|e| e.into_inner())
}

/// Uses `settings` from now on and saves them. Refuses to change them when
/// `config.toml` is read-only; if saving fails for another reason they still
/// apply until Nytra quits.
pub fn set_offline(settings: OfflineConfig) -> std::io::Result<()> {
    if is_read_only() {
        return Err(read_only_error());
    }
    *OFFLINE.write().unwrap_or_else(|e| e.into_inner()) = settings;
    update(|config| config.offline = settings)
}

/// The playback settings now in use (read from the file on first use).
static PLAYBACK: LazyLock<RwLock<PlaybackConfig>> =
    LazyLock::new(|| RwLock::new(read().playback.checked()));

pub fn playback() -> PlaybackConfig {
    *PLAYBACK.read().unwrap_or_else(|e| e.into_inner())
}

/// Uses `settings` from now on without saving them, as a slider is dragged.
pub fn preview_playback(settings: PlaybackConfig) {
    *PLAYBACK.write().unwrap_or_else(|e| e.into_inner()) = settings.checked();
}

/// Uses `settings` from now on and saves them. Refuses to change them when
/// `config.toml` is read-only; if saving fails for another reason they still
/// apply until Nytra quits.
pub fn set_playback(settings: PlaybackConfig) -> std::io::Result<()> {
    if is_read_only() {
        return Err(read_only_error());
    }
    let settings = settings.checked();
    *PLAYBACK.write().unwrap_or_else(|e| e.into_inner()) = settings;
    update(|config| config.playback = settings)
}

pub(crate) fn read_from(dir: &Path) -> Config {
    let Ok(text) = std::fs::read_to_string(dir.join("config.toml")) else {
        return Config::default();
    };
    toml::from_str(&text).unwrap_or_else(|e| {
        tracing::warn!("couldn't read config.toml, so using the defaults: {e}");
        Config::default()
    })
}

fn read_only_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "config.toml is read-only and managed externally",
    )
}

pub(crate) fn write_to(dir: &Path, config: &Config) -> std::io::Result<()> {
    if is_read_only_in(dir) {
        return Err(read_only_error());
    }
    std::fs::create_dir_all(dir)?;
    let text = toml::to_string_pretty(config).map_err(std::io::Error::other)?;
    // Write then rename, so a crash never leaves a half-written file. A
    // symlink (from a dotfile manager) stays one: its target is replaced.
    let path = dir.join("config.toml");
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nytra-config-{name}-{}", std::process::id()))
    }

    #[test]
    fn a_file_with_a_mistake_is_not_overwritten() {
        let dir = temp_dir("mistake");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let text = "# mine\n[offline]\nkbps = \"128\"\n";
        std::fs::write(&path, text).unwrap();
        assert_eq!(read_from(&dir), Config::default());
        let err = update_in(&dir, |c| c.offline.auto_sync = false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_file_stays_one() {
        let dir = temp_dir("symlink");
        let dotfiles = dir.join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let target = dotfiles.join("nytra.toml");
        std::fs::write(&target, "").unwrap();
        let link = dir.join("config.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        update_in(&dir, |c| c.offline.auto_sync = false).unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert!(!read_from(&dotfiles.join("..")).offline.auto_sync);
        assert!(
            std::fs::read_to_string(&target)
                .unwrap()
                .contains("auto_sync")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn round_trips() {
        let dir = temp_dir("round-trip");
        assert_eq!(
            read_from(&dir),
            Config::default(),
            "missing file reads as empty"
        );
        let config = Config {
            account: Some(Account {
                server: "https://music.example.com".into(),
                username: "alice".into(),
            }),
            offline: OfflineConfig {
                kbps: 192,
                auto_sync: false,
            },
            playback: PlaybackConfig {
                replay_gain: ReplayGainMode::Track,
                replay_gain_preamp_db: -2.5,
                replay_gain_prevent_clipping: false,
            },
        };
        write_to(&dir, &config).unwrap();
        assert_eq!(read_from(&dir), config);
        let text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
        assert!(!text.contains("token") && !text.contains("salt"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn signing_out_keeps_the_offline_settings() {
        let dir = temp_dir("sign-out");
        update_in(&dir, |c| c.offline.kbps = 96).unwrap();
        update_in(&dir, |c| {
            c.account = Some(Account {
                server: "http://moth:4533".into(),
                username: "alice".into(),
            })
        })
        .unwrap();
        update_in(&dir, |c| c.account = None).unwrap();
        assert_eq!(
            read_from(&dir),
            Config {
                account: None,
                offline: OfflineConfig {
                    kbps: 96,
                    ..OfflineConfig::default()
                },
                playback: PlaybackConfig::default(),
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_files_from_before_offline_settings() {
        let config: Config =
            toml::from_str("[account]\nserver = \"http://moth:4533\"\nusername = \"alice\"\n")
                .unwrap();
        assert_eq!(config.offline, OfflineConfig::default());
        assert_eq!(config.account.unwrap().username, "alice");
        let empty: Config = toml::from_str("[offline]\n").unwrap();
        assert_eq!(empty.offline.kbps, 128);
        assert!(empty.offline.auto_sync, "on unless turned off");
        let off: Config = toml::from_str("[offline]\nauto_sync = false\n").unwrap();
        assert_eq!(
            off.offline,
            OfflineConfig {
                kbps: 128,
                auto_sync: false
            }
        );
    }

    #[test]
    fn falls_back_from_unoffered_bitrates() {
        let at = |kbps| OfflineConfig {
            kbps,
            auto_sync: false,
        };
        assert_eq!(at(192).checked(), at(192));
        assert_eq!(at(100).checked(), at(128), "keeps the rest");
    }

    #[test]
    fn clamps_and_parses_playback_settings() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.playback.replay_gain, ReplayGainMode::Auto);
        assert_eq!(defaults.playback.replay_gain_preamp_db, 0.0);
        assert!(defaults.playback.replay_gain_prevent_clipping);

        let parsed: Config = toml::from_str(
            "[playback]\nreplay_gain = \"album\"\nreplay_gain_preamp_db = 20.0\nreplay_gain_prevent_clipping = false\n",
        )
        .unwrap();
        let rg = parsed.playback.replay_gain_config();
        assert_eq!(rg.mode, player::ReplayGainMode::Album);
        assert_eq!(rg.preamp_db, player::MAX_PREAMP_DB);
        assert!(!rg.prevent_clipping);
    }

    #[test]
    fn refuses_to_overwrite_read_only_config() {
        let dir = temp_dir("read-only");
        let _ = std::fs::remove_dir_all(&dir);
        let original = Config {
            account: None,
            offline: OfflineConfig {
                kbps: 192,
                ..OfflineConfig::default()
            },
            playback: PlaybackConfig::default(),
        };
        write_to(&dir, &original).unwrap();
        let path = dir.join("config.toml");
        let orig_perms = std::fs::metadata(&path).unwrap().permissions();
        let mut perms = orig_perms.clone();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        assert!(is_read_only_in(&dir));
        let err = update_in(&dir, |c| c.offline.kbps = 96).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(read_from(&dir), original);

        std::fs::set_permissions(&path, orig_perms).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_overwrite_read_only_symlink() {
        let dir = temp_dir("read-only-symlink");
        let _ = std::fs::remove_dir_all(&dir);
        let target_dir = dir.join("store");
        let config_dir = dir.join("config");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();

        let target = target_dir.join("nytra-config.toml");
        std::fs::write(&target, "[offline]\nkbps = 96\n").unwrap();
        let orig_perms = std::fs::metadata(&target).unwrap().permissions();
        let mut perms = orig_perms.clone();
        perms.set_readonly(true);
        std::fs::set_permissions(&target, perms).unwrap();
        std::os::unix::fs::symlink(&target, config_dir.join("config.toml")).unwrap();

        assert!(is_read_only_in(&config_dir));
        let err = update_in(&config_dir, |c| c.offline.kbps = 192).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            std::fs::symlink_metadata(config_dir.join("config.toml"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(read_from(&config_dir).offline.kbps, 96);

        std::fs::set_permissions(&target, orig_perms).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
