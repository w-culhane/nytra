//! The remembered login: server and username in `$XDG_STATE_HOME/nytra/account.toml`
//! (with `[account]` in `config.toml` acting as a declarative override when set,
//! e.g. from Home Manager), and the salted token (never the password) in the
//! system keyring.
//!
//! Smoke runs never read or write either, so they can't touch the real login.

use std::path::{Path, PathBuf};

use subsonic::{Client, SavedLogin};

use crate::config::{self, Account};

const APP: &str = "nytra";

/// Smoke runs: whether a save completed.
pub static SMOKE_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Persistence is off for smoke runs.
fn enabled() -> bool {
    crate::smoke::dir().is_none()
}

fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join(APP))
}

fn read_state(dir: &Path) -> Option<Account> {
    let text = std::fs::read_to_string(dir.join("account.toml")).ok()?;
    toml::from_str(&text)
        .inspect_err(|e| tracing::warn!("ignoring saved account state: {e}"))
        .ok()
}

fn write_state(dir: &Path, account: &Account) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = toml::to_string_pretty(account).map_err(std::io::Error::other)?;
    let tmp = dir.join("account.toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, dir.join("account.toml"))
}

fn remove_state(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join("account.toml")) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn remembered_account() -> Option<Account> {
    config::read()
        .account
        .or_else(|| state_dir().and_then(|dir| read_state(&dir)))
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
    let Some(Account { server, username }) = remembered_account() else {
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
    let account = Account {
        server: login.server.clone(),
        username: login.username.clone(),
    };
    let dir = state_dir().ok_or_else(|| "no home directory".to_owned())?;
    write_state(&dir, &account).map_err(|e| e.to_string())?;
    // Clear any legacy `[account]` from a writable config.toml so it doesn't
    // shadow the newly signed-in account on the next launch.
    if !config::is_read_only()
        && config::read().account.is_some()
        && let Err(e) = config::update(|c| c.account = None)
    {
        tracing::warn!("couldn't clear legacy account from config.toml: {e}");
    }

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

/// Signs out: removes the token from the keyring and the remembered account
/// state (plus any legacy `[account]` in a writable `config.toml`), keeping
/// the rest of the config.
pub async fn forget(login: &SavedLogin) {
    if !enabled() {
        return;
    }
    let deleted = async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        keyring
            .delete(&attributes(&login.server, &login.username))
            .await
    }
    .await;
    if let Err(e) = deleted {
        tracing::warn!("couldn't remove the saved token: {e}");
    }
    if let Some(dir) = state_dir()
        && let Err(e) = remove_state(&dir)
    {
        tracing::warn!("couldn't remove the saved account state: {e}");
    }
    if !config::is_read_only()
        && config::read().account.is_some()
        && let Err(e) = config::update(|c| c.account = None)
    {
        tracing::warn!("couldn't remove the account from the config: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nytra-account-{name}-{}", std::process::id()))
    }

    fn remembered_in(config_dir: &Path, state_dir: &Path) -> Option<Account> {
        config::read_from(config_dir)
            .account
            .or_else(|| read_state(state_dir))
    }

    #[test]
    fn state_account_round_trips_and_removes() {
        let dir = temp_dir("state");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read_state(&dir), None);

        let account = Account {
            server: "https://music.example.com".into(),
            username: "alice".into(),
        };
        write_state(&dir, &account).unwrap();
        assert_eq!(read_state(&dir), Some(account));

        remove_state(&dir).unwrap();
        assert_eq!(read_state(&dir), None);
        // Removing when already absent is a no-op.
        remove_state(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn declarative_config_account_overrides_state() {
        let root = temp_dir("precedence");
        let _ = std::fs::remove_dir_all(&root);
        let config_dir = root.join("config");
        let state_dir = root.join("state");

        let state_account = Account {
            server: "https://old.example.com".into(),
            username: "bob".into(),
        };
        write_state(&state_dir, &state_account).unwrap();
        assert_eq!(remembered_in(&config_dir, &state_dir), Some(state_account));

        let declared = Account {
            server: "https://music.example.com".into(),
            username: "alice".into(),
        };
        config::write_to(
            &config_dir,
            &config::Config {
                account: Some(declared.clone()),
                ..config::Config::default()
            },
        )
        .unwrap();
        assert_eq!(remembered_in(&config_dir, &state_dir), Some(declared));

        std::fs::remove_dir_all(&root).unwrap();
    }
}
