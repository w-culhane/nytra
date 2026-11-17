//! The volume the bar shows: this app's volume in the system mixer, as the
//! player reports it. The player only learns it once audio plays (the system
//! restores it then), so the last level seen is kept in
//! `$XDG_STATE_HOME/nytra/volume` and shown until then.
//!
//! Smoke runs never read or write the file.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// 0.0..=1.0 on the mixer's (cubic) scale, and whether it's muted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    pub level: f32,
    pub muted: bool,
}

impl Volume {
    /// What to show at startup: the level last seen, else full.
    pub fn initial() -> Self {
        Self {
            level: saved().unwrap_or(1.0),
            muted: false,
        }
    }
}

fn enabled() -> bool {
    crate::smoke::dir().is_none()
}

/// `$XDG_STATE_HOME/nytra/volume`, else `~/.local/state/nytra/volume`.
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("nytra").join("volume"))
}

fn parse(text: &str) -> Option<f32> {
    text.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| (0.0..=1.0).contains(v))
}

fn saved() -> Option<f32> {
    if !enabled() {
        return None;
    }
    parse(&std::fs::read_to_string(path()?).ok()?)
}

/// The level waiting to be written; a write is scheduled while it's `Some`.
static PENDING: Mutex<Option<f32>> = Mutex::new(None);

/// Remembers `level` for the next start. Writes at most once a second, so a
/// slider being dragged doesn't write on every step.
pub fn remember(level: f32) {
    if !enabled() {
        return;
    }
    let scheduled = PENDING.lock().unwrap().replace(level).is_some();
    if scheduled {
        return;
    }
    dioxus::dioxus_core::spawn_forever(async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(level) = PENDING.lock().unwrap().take() else {
            return;
        };
        if let Err(e) = write(level) {
            tracing::warn!("couldn't save the volume: {e}");
        }
    });
}

fn write(level: f32) -> std::io::Result<()> {
    let path = path().ok_or_else(|| std::io::Error::other("no home directory"))?;
    let dir = path.parent().expect("has a parent");
    std::fs::create_dir_all(dir)?;
    // Write then rename, so a crash never leaves a half-written file.
    let tmp = dir.join("volume.tmp");
    std::fs::write(&tmp, format!("{level:.3}\n"))?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn parses_only_levels() {
        assert_eq!(parse("0.610\n"), Some(0.61));
        assert_eq!(parse("1"), Some(1.0));
        assert_eq!(parse("1.5"), None);
        assert_eq!(parse("-0.1"), None);
        assert_eq!(parse("loud"), None);
        assert_eq!(parse(""), None);
    }
}
