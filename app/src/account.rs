//! The remembered login: server and username in `~/.config/nytra/config.toml`,
//! the salted token (never the password) in the system keyring.
//!
//! Smoke runs never read or write either, so they can't touch the real login.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use subsonic::{Client, SavedLogin};

const APP: &str = "nytra";

/// Smoke runs: whether a save completed.
pub static SMOKE_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Persistence is off for smoke runs.
fn enabled() -> bool {
    crate::smoke::dir().is_none()
}

/// `$XDG_CONFIG_HOME/nytra`, else `~/.config/nytra`.
fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(APP))
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Config {
    account: Option<Account>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Account {
    server: String,
    username: String,
}

fn read_config(dir: &Path) -> Config {
    std::fs::read_to_string(dir.join("config.toml"))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_config(dir: &Path, config: &Config) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = toml::to_string_pretty(config).map_err(std::io::Error::other)?;
    // Write then rename, so a crash never leaves a half-written file.
    let tmp = dir.join("config.toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, dir.join("config.toml"))
}

/// Keyring item for one server + user.
fn attributes(server: &str, username: &str) -> [(&'static str, String); 3] {
    [
        ("application", APP.to_owned()),
        ("server", server.to_owned()),
        ("username", username.to_owned()),
    ]
}

/// What startup finds.
pub enum Restored {
    /// Nothing saved: show the login form.
    Nothing,
    /// Ready to use, without asking the server (so it works offline).
    Client(Client),
    /// Server and username are known but the token isn't (keyring unavailable
    /// or emptied): log in again with them filled in.
    Partial { server: String, username: String },
}

pub async fn restore() -> Restored {
    if !enabled() {
        return Restored::Nothing;
    }
    let Some(Account { server, username }) = config_dir().and_then(|d| read_config(&d).account)
    else {
        return Restored::Nothing;
    };
    match load_token(&server, &username).await {
        Ok(Some((salt, token))) => {
            let login = SavedLogin {
                server: server.clone(),
                username: username.clone(),
                salt,
                token,
            };
            match Client::from_login(login) {
                Ok(client) => Restored::Client(client),
                Err(_) => Restored::Partial { server, username },
            }
        }
        Ok(None) => Restored::Partial { server, username },
        Err(e) => {
            tracing::warn!("keyring unavailable: {e}");
            Restored::Partial { server, username }
        }
    }
}

/// Stored as `salt:token` (neither contains ':').
async fn load_token(server: &str, username: &str) -> Result<Option<(String, String)>, String> {
    let found = async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        let items = keyring.search_items(&attributes(server, username)).await?;
        match items.into_iter().next() {
            Some(item) => {
                // KeePassXC can leave individual entries locked even when the
                // collection is unlocked. Request access before reading one.
                item.unlock().await?;
                item.secret().await.map(Some)
            }
            None => Ok(None),
        }
    }
    .await
    .map_err(|e: oo7::Error| e.to_string())?;
    let Some(secret) = found else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&secret);
    Ok(text
        .split_once(':')
        .map(|(salt, token)| (salt.to_owned(), token.to_owned())))
}

/// Remembers `client`'s login. The server and username are always saved; the
/// error says the token couldn't be (so the password will be asked next time).
pub async fn save(client: &Client) -> Result<(), String> {
    if !enabled() {
        // Smoke runs: suspend once, as the keyring call would, then record that
        // the save ran to completion (a cancelled save task never gets here).
        tokio::task::yield_now().await;
        SMOKE_SAVED.store(true, std::sync::atomic::Ordering::SeqCst);
        return Ok(());
    }
    let login = client.login();
    let dir = config_dir().ok_or("no home directory")?;
    let account = Account {
        server: login.server.clone(),
        username: login.username.clone(),
    };
    write_config(
        &dir,
        &Config {
            account: Some(account),
        },
    )
    .map_err(|e| e.to_string())?;

    async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        keyring
            .create_item(
                &format!("Nytra: {} on {}", login.username, login.server),
                &attributes(&login.server, &login.username),
                format!("{}:{}", login.salt, login.token),
                true,
            )
            .await
    }
    .await
    .map_err(|e| e.to_string())
}

/// Signs out: removes the token from the keyring and the account from the config.
pub async fn forget(login: &SavedLogin) {
    if !enabled() {
        return;
    }
    let deleted = async {
        let keyring = oo7::Keyring::new().await?;
        keyring
            .delete(&attributes(&login.server, &login.username))
            .await
    }
    .await;
    if let Err(e) = deleted {
        tracing::warn!("couldn't remove the saved token: {e}");
    }
    if let Some(dir) = config_dir()
        && let Err(e) = write_config(&dir, &Config::default())
    {
        tracing::warn!("couldn't clear the config: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips() {
        let dir = std::env::temp_dir().join(format!("nytra-config-test-{}", std::process::id()));
        assert_eq!(
            read_config(&dir),
            Config::default(),
            "missing file reads as empty"
        );
        let config = Config {
            account: Some(Account {
                server: "https://music.example.com".into(),
                username: "alice".into(),
            }),
        };
        write_config(&dir, &config).unwrap();
        assert_eq!(read_config(&dir), config);
        let text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
        assert!(!text.contains("token") && !text.contains("salt"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
