//! Playback queue and audio engine.
//!
//! The engine runs on its own thread and is driven purely by messages: the UI
//! sends [`Command`]s through a [`PlayerHandle`] and receives [`Event`]s. That
//! keeps it UI-agnostic, so the same events can feed the Slint UI and MPRIS.
//!
//! Audio is handled by GStreamer (`playbin3`): HTTP streaming, decoding of any
//! format GStreamer supports (Opus, FLAC, MP3, AAC, …), seeking and gapless
//! playback. See `engine.rs`.

mod engine;
mod queue;
mod replay_gain;

pub use queue::{Entry, EntryId, Place, Queue, Repeat};
pub use replay_gain::{MAX_PREAMP_DB, MIN_PREAMP_DB, ReplayGainConfig, ReplayGainMode};

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use subsonic::Song;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// A queued track: metadata plus where to play it from.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub song: Song,
    /// Authenticated, so never to be logged or saved.
    pub stream_url: String,
    /// Its downloaded file, as a `file://` URI, if it had one when queued.
    pub file: Option<String>,
}

impl Track {
    /// Where to play it from now: the downloaded file, or the server if there
    /// is none or it has been deleted since the track was queued.
    pub fn uri(&self) -> &str {
        let exists = |uri: &str| {
            gstreamer::glib::filename_from_uri(uri).is_ok_and(|(path, _)| path.is_file())
        };
        match &self.file {
            Some(file) if self.stream_url.is_empty() || exists(file) => file,
            _ => &self.stream_url,
        }
    }
}

/// A queue that isn't being played, to play again: its tracks in play order,
/// the current one and how far into it, the unshuffled order if shuffled (as
/// from [`Queue::unshuffled_indices`]; one that doesn't list every track
/// exactly once means unshuffled), and the repeat mode.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedQueue {
    pub tracks: Vec<Track>,
    pub current: Option<usize>,
    pub unshuffled: Option<Vec<usize>>,
    pub repeat: Repeat,
    pub position: Duration,
}

impl SavedQueue {
    /// `queue` as it stands, `position` into its current entry.
    pub fn of(queue: &Queue, position: Duration) -> Self {
        Self {
            tracks: queue
                .entries()
                .iter()
                .map(|e| Track::clone(&e.track))
                .collect(),
            current: queue.current_index(),
            unshuffled: queue.unshuffled_indices(),
            repeat: queue.repeat(),
            position,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Replace the queue and start playing at `start`. With shuffle on, `start`
    /// plays first and the rest follow shuffled.
    PlayQueue {
        tracks: Vec<Track>,
        start: usize,
    },
    /// Add tracks without interrupting playback.
    Add {
        tracks: Vec<Track>,
        place: Place,
    },
    /// Remove entries. If the current one goes, the next remaining one takes
    /// its place (playing, if the removed one was).
    Remove(Vec<EntryId>),
    /// Move an entry to this index of the play order.
    Move {
        id: EntryId,
        to: usize,
    },
    /// Play this entry now.
    Jump(EntryId),
    /// Play this entry starting at `position` (or seek directly if it is
    /// already playing or paused).
    JumpTo {
        id: EntryId,
        position: Duration,
    },
    /// Stop and empty the queue.
    Clear,
    /// Replace the queue with a saved one, stopped: Play starts the current
    /// entry at its position.
    Restore(SavedQueue),
    /// Put `to` in place of the queue being played, keeping both intact: the
    /// outgoing queue comes back in [`Event::SwitchedOut`], tagged `token`,
    /// with where it had got to. `to` then waits on its current entry at its
    /// position (as with `Restore`), or with `play`, plays from there.
    Switch {
        token: u64,
        to: SavedQueue,
        play: bool,
    },
    SetShuffle(bool),
    SetRepeat(Repeat),
    Play,
    Pause,
    TogglePause,
    Next,
    /// Restarts the current track if past the first few seconds, else goes back one.
    Previous,
    Seek(Duration),
    /// Change tracks without starting playback if paused or stopped.
    Skip {
        forward: bool,
    },
    /// Seek relative to the engine's current position, in signed microseconds.
    SeekRelative(i64),
    /// Seek only if this queue entry is still current.
    SeekTo {
        entry: EntryId,
        position: Duration,
    },
    SetMuted(bool),
    /// This app's volume in the system mixer (not a separate one in the app),
    /// unmuting if it's above zero: 0.0..=1.0 on the cubic scale desktop volume
    /// controls show, so 0.5 here is 50% in GNOME's mixer.
    SetOutputVolume(f32),
    /// Configure ReplayGain loudness normalization. Applies immediately to the
    /// current track and any upcoming gapless transition.
    SetReplayGain(ReplayGainConfig),
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The queue, its current entry or its modes changed. A snapshot: entries
    /// share their tracks, so it is cheap to send.
    QueueChanged(Arc<Queue>),
    StateChanged(PlaybackState),
    /// The queue that was being played when a [`Command::Switch`] arrived,
    /// exactly as it stood then, and how far into its current entry it was.
    SwitchedOut {
        token: u64,
        queue: Arc<Queue>,
        position: Duration,
    },
    /// Emitted a few times a second while playing, and after a seek.
    Position(Duration),
    /// A successful seek changed the position discontinuously.
    Seeked(Duration),
    Seekable(bool),
    /// This app's volume in the system mixer (cubic, as `SetOutputVolume`), when it
    /// is first known (once audio is playing, since the system restores it per
    /// app) and whenever it changes, from here or the desktop's mixer.
    Volume {
        level: f32,
        muted: bool,
    },
    /// Mute changed before the mixer reported its volume level.
    Muted(bool),
    /// Something went wrong. Playback errors have already stopped playback;
    /// a seek that couldn't be done leaves it playing.
    Error {
        title: String,
        detail: String,
        /// The track that failed to play, if any, so the caller can ask the server why.
        track: Option<Box<Track>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    #[default]
    Stopped,
    /// A track was requested and is being fetched/probed.
    Loading,
    Playing,
    Paused,
}

/// Where decoded audio goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Output {
    /// The system's default output device.
    #[default]
    Device,
    /// Consumed in real time and discarded: the full pipeline runs, but silently.
    /// For tests and smoke runs.
    Null,
}

/// Messages into the engine thread: user commands plus GStreamer notifications.
enum Msg {
    Cmd(Command),
    /// `generation` says which loaded track it is about (see `Engine::generation`).
    Bus {
        generation: u64,
        msg: gstreamer::Message,
    },
    /// playbin accepted the next queue entry for a gapless transition.
    /// `generation` says which loaded track it follows (see `Engine::generation`).
    Gapless {
        generation: u64,
        id: EntryId,
    },
}

#[derive(Clone)]
pub struct PlayerHandle {
    tx: mpsc::Sender<Msg>,
}

impl PlayerHandle {
    pub fn send(&self, cmd: Command) {
        // Only fails if the engine thread is gone, i.e. on shutdown.
        let _ = self.tx.send(Msg::Cmd(cmd));
    }
}

/// Spawns the engine thread. Returns the command handle and an async event stream
/// (the engine thread sends synchronously; the UI side `.recv().await`s).
pub fn spawn(output: Output) -> (PlayerHandle, UnboundedReceiver<Event>) {
    let (msg_tx, msg_rx) = mpsc::channel();
    let (evt_tx, evt_rx) = unbounded_channel();
    let self_tx = msg_tx.clone();
    thread::Builder::new()
        .name("nytra-player".into())
        .spawn(
            move || match engine::Engine::new(output, self_tx, evt_tx.clone()) {
                Ok(engine) => engine.run(msg_rx),
                Err(e) => {
                    tracing::error!("player unavailable: {e}");
                    let _ = evt_tx.send(Event::Error {
                        title: "Audio unavailable".into(),
                        detail: e,
                        track: None,
                    });
                }
            },
        )
        .expect("spawn player thread");
    (PlayerHandle { tx: msg_tx }, evt_rx)
}
