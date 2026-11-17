//! Remembering the queue across restarts: its songs in play order, the current
//! one and how far into it, shuffle and repeat, in
//! `$XDG_STATE_HOME/nytra/queue.json`. Songs only, never stream URLs (they
//! carry the login token): those are made again on restore, from downloaded
//! files where there are some. Tied to the account, so another server's queue
//! isn't restored.
//!
//! Smoke runs keep it in their own directory and never restore at startup.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use player::{Command, PlaybackState, PlayerHandle, Queue, Repeat, SavedQueue};
use serde::{Deserialize, Serialize};
use subsonic::{Client, Song};

use crate::offline::{Offline, to_tracks};
use crate::{NowPlaying, Position, Session, use_player};

/// How often the position is saved while playing (queue changes are saved
/// within a second).
const SAVE_EVERY: Duration = Duration::from_secs(15);

/// Saving is allowed once this session's queue has been heard from: before
/// that, the UI's queue is the empty one it starts with, and saving it would
/// overwrite the queue being restored.
static READY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SavedRepeat {
    Off,
    All,
    One,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    server: String,
    username: String,
    /// In play order.
    songs: Vec<Song>,
    current: Option<usize>,
    /// With shuffle on: the unshuffled order, as indices into `songs`.
    #[serde(default)]
    unshuffled: Option<Vec<usize>>,
    repeat: SavedRepeat,
    /// Into the current song.
    position_ms: u64,
}

impl Saved {
    fn of(client: &Client, queue: &Queue, position: Duration) -> Self {
        let login = client.login();
        Self {
            server: login.server.clone(),
            username: login.username.clone(),
            songs: queue.entries().iter().map(|e| e.track.song.clone()).collect(),
            current: queue.current_index(),
            unshuffled: queue.unshuffled_indices(),
            repeat: match queue.repeat() {
                Repeat::Off => SavedRepeat::Off,
                Repeat::All => SavedRepeat::All,
                Repeat::One => SavedRepeat::One,
            },
            position_ms: position.as_millis() as u64,
        }
    }
}

/// `<smoke dir>/state/queue.json` in smoke runs, else
/// `$XDG_STATE_HOME/nytra/queue.json` (default `~/.local/state`).
fn path() -> Option<PathBuf> {
    if let Some(smoke) = crate::smoke::dir() {
        return Some(smoke.join("state").join("queue.json"));
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("nytra").join("queue.json"))
}

fn write(saved: &Saved) -> Result<(), String> {
    let path = path().ok_or("no home directory")?;
    let dir = path.parent().expect("has a parent");
    let text = serde_json::to_string(saved).map_err(|e| e.to_string())?;
    // Write then rename, so a crash never leaves a half-written file.
    let tmp = dir.join("queue.json.tmp");
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| e.to_string())
}

fn read() -> Option<Saved> {
    let text = std::fs::read_to_string(path()?).ok()?;
    serde_json::from_str(&text)
        .inspect_err(|e| tracing::warn!("ignoring the saved queue: {e}"))
        .ok()
}

/// Saves the queue as the UI last heard it, now. Does nothing before this
/// session's queue has been heard from, or when signed out.
pub fn save_now() -> Result<(), String> {
    if !READY.load(Ordering::SeqCst) {
        return Ok(());
    }
    let (Some(session), Some(np), Some(Position(position))) = (
        try_consume_context::<Session>(),
        try_consume_context::<Signal<NowPlaying>>(),
        try_consume_context::<Position>(),
    ) else {
        return Ok(());
    };
    let Some(client) = session.peek().clone() else {
        return Ok(());
    };
    let queue = np.peek().queue.clone();
    write(&Saved::of(&client, &queue, *position.peek()))
}

/// Sends the saved queue to the player, if there is one for this account.
/// Returns whether there was.
pub fn restore(client: &Client, offline: &Offline, player: &PlayerHandle) -> bool {
    let Some(saved) = read() else {
        return false;
    };
    let login = client.login();
    if saved.server != login.server || saved.username != login.username || saved.songs.is_empty()
    {
        return false;
    }
    player.send(Command::Restore(SavedQueue {
        tracks: to_tracks(client, offline, &saved.songs),
        current: saved.current,
        unshuffled: saved.unshuffled,
        repeat: match saved.repeat {
            SavedRepeat::Off => Repeat::Off,
            SavedRepeat::All => Repeat::All,
            SavedRepeat::One => Repeat::One,
        },
        position: Duration::from_millis(saved.position_ms),
    }));
    true
}

/// For the signed-in shell: restores the saved queue (if the player has
/// nothing queued yet), then saves the queue whenever it changes and the
/// position every so often while playing.
pub fn use_queue_store(client: Client, offline: Offline) {
    let np = use_context::<Signal<NowPlaying>>();
    let player = use_player();
    // The queue the UI started with (or had at sign-in), to tell when the
    // player has reported one since.
    let initial = use_hook(|| np.peek().queue.clone());
    use_hook(|| {
        READY.store(false, Ordering::SeqCst);
        let empty = np.peek().queue.is_empty();
        if crate::smoke::dir().is_none() && empty {
            restore(&client, &offline, &player);
        }
    });
    let dirty = use_hook(|| Rc::new(Cell::new(false)));
    use_effect({
        let dirty = dirty.clone();
        move || {
            if !Arc::ptr_eq(&np.read().queue, &initial) {
                READY.store(true, Ordering::SeqCst);
                dirty.set(true);
            }
        }
    });
    use_future(move || {
        let dirty = dirty.clone();
        async move {
            let mut saved_at = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let playing = np.peek().state == PlaybackState::Playing;
                if dirty.get() || (playing && saved_at.elapsed() >= SAVE_EVERY) {
                    dirty.set(false);
                    saved_at = Instant::now();
                    if let Err(e) = save_now() {
                        tracing::warn!("couldn't save the queue: {e}");
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_queue_round_trips_without_urls() {
        let client = Client::new(subsonic::Credentials {
            server: "https://music.example.com".into(),
            username: "alice".into(),
            password: "secret".into(),
        })
        .unwrap();
        let mut q = Queue::new(5);
        let tracks: Vec<player::Track> = (0..4)
            .map(|n| player::Track {
                song: Song {
                    id: format!("s{n}"),
                    title: format!("Song {n}"),
                    ..Default::default()
                },
                stream_url: client.stream_url(&format!("s{n}")).to_string(),
            })
            .collect();
        q.replace(tracks, 1);
        q.set_shuffle(true);
        q.set_repeat(Repeat::All);
        let saved = Saved::of(&client, &q, Duration::from_millis(61_500));
        let text = serde_json::to_string(&saved).unwrap();
        let login = client.login();
        assert!(
            !text.contains(&login.token) && !text.contains(&login.salt) && !text.contains("secret"),
            "{text}"
        );
        let back: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(back, saved);
        assert_eq!(back.current, Some(1));
        assert_eq!(back.repeat, SavedRepeat::All);
        assert_eq!(back.position_ms, 61_500);
        assert!(back.unshuffled.is_some());
    }
}
