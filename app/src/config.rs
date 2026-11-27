//! `$XDG_CONFIG_HOME/nytra/config.toml` (else `~/.config/nytra/config.toml`):
//! the remembered account (see `account`) and the offline library's settings.
//! A change reads the file, changes its part and writes the whole file back,
//! so saving one part never loses another.
//!
//! Smoke runs never read or write it: they get the defaults, kept in memory.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};

const APP: &str = "nytra";

/// The bitrates offered for downloaded Opus files.
pub const KBPS_CHOICES: [u32; 3] = [96, 128, 192];

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub account: Option<Account>,
    #[serde(default)]
    pub offline: OfflineConfig,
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
    /// Bitrate of downloaded Opus files: one of [`KBPS_CHOICES`].
    pub kbps: u32,
}

impl Default for OfflineConfig {
    fn default() -> Self {
        Self { kbps: 128 }
    }
}

impl OfflineConfig {
    /// A hand-edited value that isn't offered falls back to the default.
    fn checked(self) -> Self {
        if KBPS_CHOICES.contains(&self.kbps) {
            self
        } else {
            tracing::warn!(
                kbps = self.kbps,
                "unsupported offline bitrate; using the default"
            );
            Self::default()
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

fn update_in(dir: &Path, change: impl FnOnce(&mut Config)) -> std::io::Result<()> {
    let mut config = read_from(dir);
    change(&mut config);
    write_to(dir, &config)
}

/// The offline settings now in use (read from the file on first use).
static OFFLINE: LazyLock<RwLock<OfflineConfig>> =
    LazyLock::new(|| RwLock::new(read().offline.checked()));

pub fn offline() -> OfflineConfig {
    *OFFLINE.read().unwrap_or_else(|e| e.into_inner())
}

/// Uses `settings` from now on and saves them. If saving fails they still
/// apply until Nytra quits.
pub fn set_offline(settings: OfflineConfig) -> std::io::Result<()> {
    *OFFLINE.write().unwrap_or_else(|e| e.into_inner()) = settings;
    update(|config| config.offline = settings)
}

fn read_from(dir: &Path) -> Config {
    let Ok(text) = std::fs::read_to_string(dir.join("config.toml")) else {
        return Config::default();
    };
    toml::from_str(&text).unwrap_or_else(|e| {
        tracing::warn!("couldn't read config.toml, so using the defaults: {e}");
        Config::default()
    })
}

fn write_to(dir: &Path, config: &Config) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = toml::to_string_pretty(config).map_err(std::io::Error::other)?;
    // Write then rename, so a crash never leaves a half-written file.
    let tmp = dir.join("config.toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, dir.join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nytra-config-{name}-{}", std::process::id()))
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
            offline: OfflineConfig { kbps: 192 },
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
                offline: OfflineConfig { kbps: 96 },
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
    }

    #[test]
    fn falls_back_from_unoffered_bitrates() {
        assert_eq!(OfflineConfig { kbps: 192 }.checked().kbps, 192);
        assert_eq!(OfflineConfig { kbps: 100 }.checked().kbps, 128);
    }
}
