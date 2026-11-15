//! Playback queue and audio engine.
//!
//! The engine runs on its own thread and is driven purely by messages:
//! the UI sends [`Command`]s through a [`PlayerHandle`] and receives [`Event`]s.
//! That keeps it UI-agnostic, so the same events can feed Dioxus signals and MPRIS.
//!
//! TODO(engine): real audio output. Plan: `stream-download` for HTTP range-seekable
//! buffering → `symphonia` decode → `cpal` output, with gapless pre-decode of the
//! next track and ReplayGain from `Song::replay_gain`. Needs `alsa-lib-devel` on Fedora.

use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender as Sender, unbounded_channel};

use subsonic::Song;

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
    Previous,
    Seek(Duration),
    SetVolume(f32),
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    TrackChanged { index: usize, track: Track },
    StateChanged(PlaybackState),
    Position(Duration),
    QueueChanged(Vec<Track>),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone)]
pub struct PlayerHandle {
    tx: mpsc::Sender<Command>,
}

impl PlayerHandle {
    pub fn send(&self, cmd: Command) {
        // The engine thread only exits if the receiver is dropped, i.e. on shutdown.
        let _ = self.tx.send(cmd);
    }
}

/// Spawns the engine thread. Returns the command handle and an async event stream
/// (the engine thread sends synchronously; the UI side `.recv().await`s).
pub fn spawn() -> (PlayerHandle, UnboundedReceiver<Event>) {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (evt_tx, evt_rx) = unbounded_channel();
    thread::Builder::new()
        .name("nytra-player".into())
        .spawn(move || Engine::default().run(cmd_rx, evt_tx))
        .expect("spawn player thread");
    (PlayerHandle { tx: cmd_tx }, evt_rx)
}

#[derive(Default)]
struct Engine {
    queue: Vec<Track>,
    current: Option<usize>,
    state: PlaybackState,
}

impl Engine {
    fn run(mut self, rx: Receiver<Command>, tx: Sender<Event>) {
        while let Ok(cmd) = rx.recv() {
            tracing::debug!(?cmd, "player command");
            self.handle(cmd, &tx);
        }
    }

    fn handle(&mut self, cmd: Command, tx: &Sender<Event>) {
        let emit = |e| {
            let _ = tx.send(e);
        };
        match cmd {
            Command::PlayQueue { tracks, start } => {
                self.queue = tracks;
                emit(Event::QueueChanged(self.queue.clone()));
                self.jump(start, tx);
            }
            Command::Enqueue(tracks) => {
                self.queue.extend(tracks);
                emit(Event::QueueChanged(self.queue.clone()));
            }
            Command::TogglePause => {
                self.state = match self.state {
                    PlaybackState::Playing => PlaybackState::Paused,
                    PlaybackState::Paused => PlaybackState::Playing,
                    PlaybackState::Stopped => PlaybackState::Stopped,
                };
                emit(Event::StateChanged(self.state));
            }
            Command::Next => {
                if let Some(i) = self.current {
                    self.jump(i + 1, tx);
                }
            }
            Command::Previous => {
                if let Some(i) = self.current {
                    self.jump(i.saturating_sub(1), tx);
                }
            }
            Command::Seek(pos) => emit(Event::Position(pos)),
            Command::SetVolume(_) => {}
            Command::Stop => {
                self.current = None;
                self.state = PlaybackState::Stopped;
                emit(Event::StateChanged(self.state));
            }
        }
    }

    fn jump(&mut self, index: usize, tx: &Sender<Event>) {
        let Some(track) = self.queue.get(index).cloned() else {
            self.current = None;
            self.state = PlaybackState::Stopped;
            let _ = tx.send(Event::StateChanged(self.state));
            return;
        };
        self.current = Some(index);
        self.state = PlaybackState::Playing;
        tracing::info!(title = %track.song.title, url = %track.stream_url, "would play (engine not implemented)");
        let _ = tx.send(Event::TrackChanged { index, track });
        let _ = tx.send(Event::StateChanged(self.state));
    }
}
