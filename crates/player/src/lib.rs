//! Playback queue and audio engine.
//!
//! The engine runs on its own thread and is driven purely by messages: the UI
//! sends [`Command`]s through a [`PlayerHandle`] and receives [`Event`]s. That
//! keeps it UI-agnostic, so the same events can feed Dioxus signals and MPRIS.
//!
//! Audio is handled by GStreamer (`playbin3`): HTTP streaming, decoding of any
//! format GStreamer supports (Opus, FLAC, MP3, AAC, …), seeking and gapless
//! playback. See `engine.rs`.

mod engine;

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use subsonic::Song;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// A queued track: metadata plus the authenticated stream URL to fetch it from.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub song: Song,
    pub stream_url: String,
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Replace the queue and start playing at `start`.
    PlayQueue {
        tracks: Vec<Track>,
        start: usize,
    },
    Enqueue(Vec<Track>),
    TogglePause,
    Next,
    /// Restarts the current track if past the first few seconds, else goes back one.
    Previous,
    Seek(Duration),
    /// Linear gain, 0.0..=1.0.
    SetVolume(f32),
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    TrackChanged {
        index: usize,
        track: Box<Track>,
    },
    StateChanged(PlaybackState),
    /// Emitted a few times a second while playing, and after a seek.
    Position(Duration),
    QueueChanged(Vec<Track>),
    /// Something went wrong. Playback errors have already stopped playback.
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
    Bus(gstreamer::Message),
    /// playbin accepted the next queue entry for a gapless transition.
    Gapless(usize),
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
