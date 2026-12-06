//! Remembering the queues across restarts: each one's songs in play order,
//! the current one and how far into it, shuffle and repeat, plus its name and
//! which is played, in `$XDG_STATE_HOME/nytra/queues.json`. (`queue.json`,
//! from before there were several, is read as one queue if that's all there
//! is.) Songs only, never stream URLs (they carry the login token): those
//! are made again on restore, from downloaded files where there are some.
//! Tied to the account, so another server's queues aren't restored.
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
use crate::queues::{DEFAULT_NAME, Parked, Queues, Slot};
use crate::{NowPlaying, Position, Session, use_player};

/// How often the position is saved while playing (queue changes are saved
/// within a second).
const SAVE_EVERY: Duration = Duration::from_secs(15);

/// Saving is allowed once this session's queue has been heard from: before
/// that, the UI's queue is the empty one it starts with, and saving it would
/// overwrite the queues being restored.
static READY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SavedRepeat {
    Off,
    All,
    One,
}

impl From<Repeat> for SavedRepeat {
    fn from(r: Repeat) -> Self {
        match r {
            Repeat::Off => Self::Off,
            Repeat::All => Self::All,
            Repeat::One => Self::One,
        }
    }
}

impl From<SavedRepeat> for Repeat {
    fn from(r: SavedRepeat) -> Self {
        match r {
            SavedRepeat::Off => Self::Off,
            SavedRepeat::All => Self::All,
            SavedRepeat::One => Self::One,
        }
    }
}

/// One queue.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct SavedOne {
    #[serde(default)]
    name: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    used: u64,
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

impl SavedOne {
    fn of(slot: &Slot, queue: &Queue, position: Duration) -> Self {
        Self {
            name: slot.name.clone(),
            source: slot.source.clone(),
            used: slot.used,
            songs: queue
                .entries()
                .iter()
                .map(|e| e.track.song.clone())
                .collect(),
            current: queue.current_index(),
            unshuffled: queue.unshuffled_indices(),
            repeat: queue.repeat().into(),
            position_ms: position.as_millis() as u64,
        }
    }

    fn saved_queue(self, client: &Client, offline: &Offline) -> SavedQueue {
        SavedQueue {
            tracks: to_tracks(client, offline, &self.songs),
            current: self.current,
            unshuffled: self.unshuffled,
            repeat: self.repeat.into(),
            position: Duration::from_millis(self.position_ms),
        }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    server: String,
    username: String,
    queues: Vec<SavedOne>,
    /// Index into `queues` of the one played.
    active: usize,
}

/// The file from before there were several queues: one, no name.
#[derive(Debug, Deserialize)]
struct SavedSingle {
    server: String,
    username: String,
    #[serde(flatten)]
    queue: SavedOne,
}

impl Saved {
    /// `None` while a switch is under way (a queue is in neither place).
    fn of(client: &Client, queues: &Queues, played: &Queue, position: Duration) -> Option<Self> {
        if !queues.settled() {
            return None;
        }
        let login = client.login();
        let saved = queues
            .slots()
            .iter()
            .map(|slot| match &slot.parked {
                Some(p) => Some(SavedOne::of(slot, &p.queue, p.position)),
                None if slot.id == queues.active() => Some(SavedOne::of(slot, played, position)),
                None => None,
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            server: login.server.clone(),
            username: login.username.clone(),
            active: queues
                .slots()
                .iter()
                .position(|s| s.id == queues.active())?,
            queues: saved,
        })
    }
}

/// `<smoke dir>/state/<name>` in smoke runs, else
/// `$XDG_STATE_HOME/nytra/<name>` (default `~/.local/state`).
fn path_of(name: &str) -> Option<PathBuf> {
    if let Some(smoke) = crate::smoke::dir() {
        return Some(smoke.join("state").join(name));
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("nytra").join(name))
}

pub fn path() -> Option<PathBuf> {
    path_of("queues.json")
}

fn write(saved: &Saved) -> Result<(), String> {
    let path = path().ok_or("no home directory")?;
    let dir = path.parent().expect("has a parent");
    let text = serde_json::to_string(saved).map_err(|e| e.to_string())?;
    // Write then rename, so a crash never leaves a half-written file.
    let tmp = dir.join("queues.json.tmp");
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| e.to_string())
}

fn read() -> Option<Saved> {
    if let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) {
        return serde_json::from_str(&text)
            .inspect_err(|e| tracing::warn!("ignoring the saved queues: {e}"))
            .ok();
    }
    let text = std::fs::read_to_string(path_of("queue.json")?).ok()?;
    let single: SavedSingle = serde_json::from_str(&text)
        .inspect_err(|e| tracing::warn!("ignoring the saved queue: {e}"))
        .ok()?;
    Some(Saved {
        server: single.server,
        username: single.username,
        queues: vec![single.queue],
        active: 0,
    })
}

/// Saves the queues as the UI last heard them, now. Does nothing before this
/// session's queue has been heard from, when signed out, or while a switch is
/// under way (the next save catches up).
pub fn save_now() -> Result<(), String> {
    if !READY.load(Ordering::SeqCst) {
        return Ok(());
    }
    let (Some(session), Some(np), Some(queues), Some(Position(position))) = (
        try_consume_context::<Session>(),
        try_consume_context::<Signal<NowPlaying>>(),
        try_consume_context::<Signal<Queues>>(),
        try_consume_context::<Position>(),
    ) else {
        return Ok(());
    };
    let Some(client) = session.peek().clone() else {
        return Ok(());
    };
    let played = np.peek().queue.clone();
    match Saved::of(&client, &queues.peek(), &played, *position.peek()) {
        Some(saved) => write(&saved),
        None => Err("a queue switch is under way".into()),
    }
}

/// Snapshots the current queue handles (`Arc::clone` only — cheap on the UI
/// thread) and serializes + writes `queues.json` on a background blocking thread.
async fn save_async() -> Result<(), String> {
    if !READY.load(Ordering::SeqCst) {
        return Ok(());
    }
    let (Some(session), Some(np), Some(queues), Some(Position(position))) = (
        try_consume_context::<Session>(),
        try_consume_context::<Signal<NowPlaying>>(),
        try_consume_context::<Signal<Queues>>(),
        try_consume_context::<Position>(),
    ) else {
        return Ok(());
    };
    let Some(client) = session.peek().clone() else {
        return Ok(());
    };
    let queues_snapshot = queues.peek().clone();
    let played = np.peek().queue.clone();
    let pos = *position.peek();
    tokio::task::spawn_blocking(
        move || match Saved::of(&client, &queues_snapshot, &played, pos) {
            Some(saved) => write(&saved),
            None => Err("a queue switch is under way".into()),
        },
    )
    .await
    .map_err(|e| e.to_string())?
}

/// Restores the saved queues, if there are some for this account: the played
/// one to the player, the rest kept parked. Returns whether there were.
pub fn restore(
    client: &Client,
    offline: &Offline,
    player: &PlayerHandle,
    mut queues: Signal<Queues>,
) -> bool {
    let Some(saved) = read() else {
        return false;
    };
    let login = client.login();
    if saved.server != login.server || saved.username != login.username || saved.queues.is_empty() {
        return false;
    }
    let active = saved.active.min(saved.queues.len() - 1);
    let mut played = None;
    let slots = saved
        .queues
        .into_iter()
        .enumerate()
        .map(|(i, one)| {
            let name = if one.name.is_empty() {
                DEFAULT_NAME.to_owned()
            } else {
                one.name.clone()
            };
            let (source, used) = (one.source.clone(), one.used);
            let q = one.saved_queue(client, offline);
            let parked = if i == active {
                played = Some(q);
                None
            } else {
                let mut queue = Queue::new(crate::catalog::seed());
                queue.restore(q.tracks, q.current, q.unshuffled, q.repeat);
                Some(Parked {
                    queue: Arc::new(queue),
                    position: q.position,
                })
            };
            Slot {
                id: 0,
                name,
                source,
                used,
                parked,
            }
        })
        .collect();
    queues.write().restore(slots, active);
    if let Some(q) = played {
        player.send(Command::Restore(q));
    }
    true
}

/// For the signed-in shell: restores the saved queues (if the player has
/// nothing queued yet and there's only the one queue), then saves them
/// whenever they change and the position every so often while playing.
pub fn use_queue_store(client: Client, offline: Offline) {
    let np = use_context::<Signal<NowPlaying>>();
    let queues = use_context::<Signal<Queues>>();
    let player = use_player();
    // The queue the UI started with (or had at sign-in), to tell when the
    // player has reported one since.
    let initial = use_hook(|| np.peek().queue.clone());
    use_hook(|| {
        READY.store(false, Ordering::SeqCst);
        let empty = np.peek().queue.is_empty() && queues.peek().slots().len() == 1;
        if crate::smoke::dir().is_none() && empty {
            restore(&client, &offline, &player, queues);
        }
    });
    let dirty = use_hook(|| Rc::new(Cell::new(false)));
    use_effect({
        let dirty = dirty.clone();
        move || {
            // Any change to the queues (a switch, a rename) is one to save.
            queues.read();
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
                    saved_at = Instant::now();
                    if !queues.peek().settled() {
                        // Mid-switch: try again next time round.
                        dirty.set(true);
                        continue;
                    }
                    dirty.set(false);
                    if let Err(e) = save_async().await {
                        tracing::warn!("couldn't save the queues: {e}");
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        Client::new(subsonic::Credentials {
            server: "https://music.example.com".into(),
            username: "alice".into(),
            password: "secret".into(),
        })
        .unwrap()
    }

    fn queue(client: &Client, n: usize) -> Queue {
        let mut q = Queue::new(5);
        let tracks: Vec<player::Track> = (0..n)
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
        q
    }

    #[test]
    fn saved_queues_round_trip_without_urls() {
        let client = client();
        let mut played = queue(&client, 4);
        played.set_shuffle(true);
        played.set_repeat(Repeat::All);
        let mut queues = Queues::new();
        let token = queues.start("Abbey Road", Some("album:1".into()));
        // Mid-switch: nothing to save yet.
        assert!(Saved::of(&client, &queues, &played, Duration::ZERO).is_none());
        queues.switched_out(token, Arc::new(queue(&client, 2)), Duration::from_secs(3));
        queues.queue_seen();

        let saved = Saved::of(&client, &queues, &played, Duration::from_millis(61_500)).unwrap();
        let text = serde_json::to_string(&saved).unwrap();
        let login = client.login();
        assert!(
            !text.contains(&login.token) && !text.contains(&login.salt) && !text.contains("secret"),
            "{text}"
        );
        let back: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(back, saved);
        assert_eq!(back.active, 1);
        let [first, second] = &back.queues[..] else {
            panic!("two queues");
        };
        assert_eq!((first.name.as_str(), first.songs.len()), ("Queue", 2));
        assert_eq!(first.position_ms, 3000);
        assert_eq!(second.name, "Abbey Road");
        assert_eq!(second.source.as_deref(), Some("album:1"));
        assert_eq!((second.current, second.repeat), (Some(1), SavedRepeat::All));
        assert_eq!(second.position_ms, 61_500);
        assert!(second.unshuffled.is_some());
    }

    #[test]
    fn reads_the_single_queue_file() {
        let text = r#"{"server":"s","username":"u","songs":[{"id":"a","title":"A"}],
            "current":0,"unshuffled":null,"repeat":"one","position_ms":1200}"#;
        let single: SavedSingle = serde_json::from_str(text).unwrap();
        assert_eq!(
            (single.server.as_str(), single.username.as_str()),
            ("s", "u")
        );
        assert_eq!(single.queue.name, "");
        assert_eq!(single.queue.songs.len(), 1);
        assert_eq!(single.queue.repeat, SavedRepeat::One);
        assert_eq!(single.queue.position_ms, 1200);
    }
}
