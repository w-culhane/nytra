//! GStreamer-backed engine: one `playbin3` does HTTP streaming, buffering,
//! decoding (any codec GStreamer has: Opus, FLAC, MP3, AAC, …), seeking, volume
//! and gapless transitions. This module only translates between our
//! Command/Event protocol and the pipeline.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::{Command, Event, Msg, Output, PlaybackState, Track};

/// A loggable description of `cmd`. Never the tracks themselves: their stream
/// URLs carry the auth token.
fn summary(cmd: &Command) -> String {
    match cmd {
        Command::PlayQueue { tracks, start } => {
            format!("PlayQueue({} tracks, start {start})", tracks.len())
        }
        Command::Enqueue(tracks) => format!("Enqueue({} tracks)", tracks.len()),
        other => format!("{other:?}"),
    }
}

/// Masks Subsonic auth parameters (`t` token, `s` salt, `p` password) in text
/// that may quote a stream URL, such as GStreamer error details.
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['?', '&']) {
        out.push_str(&rest[..=i]);
        rest = &rest[i + 1..];
        if let Some(key) = ["t=", "s=", "p="].iter().find(|k| rest.starts_with(**k)) {
            out.push_str(key);
            out.push('…');
            let end = rest.find(|c: char| c == '&' || c == '"' || c == '\'' || c.is_whitespace());
            rest = &rest[end.unwrap_or(rest.len())..];
        }
    }
    out.push_str(rest);
    out
}

/// How often position is reported while playing.
const TICK: Duration = Duration::from_millis(200);
/// Longest a seek may hold back position reports if ASYNC_DONE never comes.
const SEEK_SETTLE: Duration = Duration::from_secs(2);
/// `Previous` restarts the current track if we're further in than this.
const RESTART_THRESHOLD: Duration = Duration::from_secs(3);

/// The track playbin should roll into at the end of the current one, read from
/// GStreamer's streaming thread in `about-to-finish`.
type NextUp = Arc<Mutex<Option<(usize, String)>>>;

pub struct Engine {
    queue: Vec<Track>,
    current: Option<usize>,
    /// Track that playbin is switching to; adopted as `current` on STREAM_START.
    pending: Option<usize>,
    state: PlaybackState,
    /// The user wants audio (vs paused/stopped). Buffering may temporarily pause
    /// the pipeline without changing this.
    want_playing: bool,
    /// A seek is in flight until this deadline (or GStreamer's ASYNC_DONE): position
    /// queries may still answer with the old position, so they aren't reported.
    seeking_until: Option<Instant>,
    playbin: gst::Element,
    next_up: NextUp,
    events: UnboundedSender<Event>,
}

impl Engine {
    pub fn new(
        output: Output,
        self_tx: mpsc::Sender<Msg>,
        events: UnboundedSender<Event>,
    ) -> Result<Self, String> {
        gst::init().map_err(|e| format!("gstreamer init: {e}"))?;

        let playbin = gst::ElementFactory::make("playbin3")
            .build()
            .map_err(|e| format!("playbin3 unavailable: {e}"))?;
        // Audio only (embedded cover art would otherwise become a video stream).
        playbin.set_property_from_str("flags", "audio+soft-volume");
        if output == Output::Null {
            // Consumes buffers at real-time pace and discards them.
            let sink = gst::ElementFactory::make("fakesink")
                .property("sync", true)
                .build()
                .map_err(|e| e.to_string())?;
            playbin.set_property("audio-sink", &sink);
        }

        // Gapless: hand playbin the next URI just before the current one ends.
        let next_up: NextUp = Arc::default();
        {
            let (next_up, tx) = (next_up.clone(), self_tx.clone());
            playbin.connect("about-to-finish", false, move |args| {
                let playbin = args[0].get::<gst::Element>().expect("playbin arg");
                if let Some((index, uri)) = next_up.lock().unwrap().take() {
                    // Sent before STREAM_START can be posted, so ordering holds.
                    let _ = tx.send(Msg::Gapless(index));
                    playbin.set_property("uri", uri);
                }
                None
            });
        }

        // Forward bus messages into the engine's single queue.
        let bus = playbin.bus().expect("pipeline has a bus");
        bus.set_sync_handler(move |_, msg| {
            let _ = self_tx.send(Msg::Bus(msg.clone()));
            gst::BusSyncReply::Drop
        });

        Ok(Self {
            queue: Vec::new(),
            current: None,
            pending: None,
            state: PlaybackState::Stopped,
            want_playing: false,
            seeking_until: None,
            playbin,
            next_up,
            events,
        })
    }

    pub fn run(mut self, rx: Receiver<Msg>) {
        loop {
            match rx.recv_timeout(TICK) {
                Ok(Msg::Cmd(cmd)) => {
                    tracing::debug!(cmd = %summary(&cmd), "player command");
                    self.command(cmd);
                }
                Ok(Msg::Bus(msg)) => self.bus(&msg),
                Ok(Msg::Gapless(index)) => self.pending = Some(index),
                Err(RecvTimeoutError::Timeout) => self.tick(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn set_state(&mut self, s: PlaybackState) {
        if self.state != s {
            self.state = s;
            self.emit(Event::StateChanged(s));
        }
    }

    fn pipeline(&self, s: gst::State) {
        if let Err(e) = self.playbin.set_state(s) {
            tracing::warn!("set_state({s:?}): {e}");
        }
    }

    fn position(&self) -> Duration {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map_or(Duration::ZERO, |t| Duration::from_nanos(t.nseconds()))
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::PlayQueue { tracks, start } => {
                self.queue = tracks;
                self.emit(Event::QueueChanged(self.queue.clone()));
                self.load(start);
            }
            Command::Enqueue(tracks) => {
                self.queue.extend(tracks);
                self.emit(Event::QueueChanged(self.queue.clone()));
                self.update_next_up();
            }
            Command::TogglePause => match self.state {
                PlaybackState::Playing | PlaybackState::Loading if self.want_playing => {
                    self.want_playing = false;
                    self.pipeline(gst::State::Paused);
                    self.set_state(PlaybackState::Paused);
                }
                PlaybackState::Paused => {
                    self.want_playing = true;
                    self.pipeline(gst::State::Playing);
                    self.set_state(PlaybackState::Playing);
                }
                PlaybackState::Stopped if !self.queue.is_empty() => {
                    self.load(self.current.unwrap_or(0));
                }
                _ => {}
            },
            Command::Next => self.advance(),
            Command::Previous => match self.current {
                Some(i) if i > 0 && self.position() < RESTART_THRESHOLD => self.load(i - 1),
                Some(_) => self.seek(Duration::ZERO),
                None => {}
            },
            Command::Seek(pos) => self.seek(pos),
            Command::SetVolume(v) => self
                .playbin
                .set_property("volume", f64::from(v.clamp(0.0, 1.0))),
            Command::Stop => self.stop(),
        }
    }

    fn load(&mut self, index: usize) {
        let Some(track) = self.queue.get(index).cloned() else {
            return self.stop();
        };
        self.pipeline(gst::State::Ready);
        self.playbin.set_property("uri", &track.stream_url);
        self.current = Some(index);
        self.pending = Some(index);
        self.want_playing = true;
        self.update_next_up();
        self.emit(Event::TrackChanged {
            index,
            track: Box::new(track),
        });
        self.emit(Event::Position(Duration::ZERO));
        self.set_state(PlaybackState::Loading);
        self.pipeline(gst::State::Playing);
    }

    fn advance(&mut self) {
        match self.current {
            Some(i) if i + 1 < self.queue.len() => self.load(i + 1),
            _ => self.stop(),
        }
    }

    fn stop(&mut self) {
        self.pipeline(gst::State::Ready);
        self.want_playing = false;
        self.pending = None;
        self.set_state(PlaybackState::Stopped);
        self.emit(Event::Position(Duration::ZERO));
    }

    fn seek(&mut self, pos: Duration) {
        if self.current.is_none() || self.state == PlaybackState::Stopped {
            return;
        }
        let target = gst::ClockTime::from_nseconds(pos.as_nanos() as u64);
        if let Err(e) = self
            .playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, target)
        {
            self.fail("Couldn't seek", e.to_string(), None);
            return;
        }
        self.seeking_until = Some(Instant::now() + SEEK_SETTLE);
        self.emit(Event::Position(pos));
    }

    /// Keeps the gapless hand-off pointed at the track after `current`.
    fn update_next_up(&self) {
        let next = self
            .current
            .map(|i| i + 1)
            .and_then(|i| self.queue.get(i).map(|t| (i, t.stream_url.clone())));
        *self.next_up.lock().unwrap() = next;
    }

    fn bus(&mut self, msg: &gst::Message) {
        use gst::MessageView as M;
        match msg.view() {
            // A flushing seek has completed; positions are current again.
            M::AsyncDone(_) => self.seeking_until = None,
            M::StreamStart(_) => {
                // A track (user-requested or gapless) actually started.
                if let Some(i) = self.pending.take()
                    && self.current != Some(i)
                {
                    self.current = Some(i);
                    self.update_next_up();
                    if let Some(t) = self.queue.get(i).cloned() {
                        self.emit(Event::TrackChanged {
                            index: i,
                            track: Box::new(t),
                        });
                    }
                    self.emit(Event::Position(Duration::ZERO));
                }
            }
            M::StateChanged(sc) if msg.src() == Some(self.playbin.upcast_ref()) => {
                if sc.current() == gst::State::Playing && self.want_playing {
                    self.set_state(PlaybackState::Playing);
                }
            }
            M::Buffering(b) => {
                // Network streams: hold the pipeline until the buffer refills.
                if !self.want_playing {
                    return;
                }
                if b.percent() < 100 {
                    self.pipeline(gst::State::Paused);
                    self.set_state(PlaybackState::Loading);
                } else {
                    self.pipeline(gst::State::Playing);
                }
            }
            M::Eos(_) => self.stop(), // end of the queue (gapless covers the rest)
            M::Error(err) => {
                let details = err.debug().map(|d| redact(&d)).unwrap_or_default();
                tracing::warn!(%details, "gstreamer error");
                // One failure can post several errors; the first one stopped us.
                if self.state == PlaybackState::Stopped {
                    return;
                }
                let track = self.current.and_then(|i| self.queue.get(i)).cloned();
                let title = track.as_ref().map_or_else(
                    || "Couldn't play".to_owned(),
                    |t| format!("Couldn't play {}", t.song.title),
                );
                self.fail(&title, redact(&err.error().to_string()), track);
            }
            _ => {}
        }
    }

    /// Any playback error stops playback (keeping the track and queue, so Play
    /// retries and Next continues) and is reported for the user to see.
    fn fail(&mut self, title: &str, detail: String, track: Option<Track>) {
        self.stop();
        self.emit(Event::Error {
            title: title.to_owned(),
            detail,
            track: track.map(Box::new),
        });
    }

    fn tick(&mut self) {
        if self.seeking_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.seeking_until = None;
        if self.state == PlaybackState::Playing {
            self.emit(Event::Position(self.position()));
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn redacts_auth_params() {
        let url = "Not found: https://x/rest/stream?u=me&t=abc123&s=salt&v=1&id=9 (more)";
        assert_eq!(
            redact(url),
            "Not found: https://x/rest/stream?u=me&t=…&s=…&v=1&id=9 (more)"
        );
        assert_eq!(redact("no url here"), "no url here");
        assert_eq!(redact("?p=secret"), "?p=…");
    }
}
