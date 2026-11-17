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

use crate::{Command, Event, EntryId, Msg, Output, PlaybackState, Queue, SavedQueue, Track};

/// A loggable description of `cmd`. Never the tracks themselves: their stream
/// URLs carry the auth token.
fn summary(cmd: &Command) -> String {
    match cmd {
        Command::PlayQueue { tracks, start } => {
            format!("PlayQueue({} tracks, start {start})", tracks.len())
        }
        Command::Add { tracks, place } => format!("Add({} tracks, {place:?})", tracks.len()),
        Command::Restore(q) => format!("Restore({})", saved_summary(q)),
        Command::Switch { token, to, play } => {
            format!("Switch(token {token}, to {}, play {play})", saved_summary(to))
        }
        other => format!("{other:?}"),
    }
}

fn saved_summary(q: &SavedQueue) -> String {
    format!(
        "{} tracks, current {:?} at {:?}",
        q.tracks.len(),
        q.current,
        q.position
    )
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
/// After the app sets the volume, how long the mixer may still report the old one.
const VOLUME_SETTLE: Duration = Duration::from_millis(600);
/// `Previous` restarts the current track if we're further in than this.
const RESTART_THRESHOLD: Duration = Duration::from_secs(3);

/// The entry playbin should roll into at the end of the current one, with the
/// generation it follows; read from GStreamer's streaming thread in
/// `about-to-finish`.
type NextUp = Arc<Mutex<Option<(u64, EntryId, String)>>>;

/// An entry playbin is switching to, adopted as current on STREAM_START.
#[derive(Debug, Clone, Copy)]
enum Pending {
    /// Loaded on request; already current.
    Loaded,
    /// Handed over for a gapless transition; only right if it is still what
    /// follows the current entry when it starts (the queue may have changed).
    Gapless(EntryId),
}

pub struct Engine {
    queue: Queue,
    pending: Option<Pending>,
    /// Bumped whenever the pipeline is reset (a track loaded, playback
    /// stopped), which discards any gapless hand-off in flight: a `Gapless`
    /// message from an older generation is stale.
    generation: u64,
    state: PlaybackState,
    /// The user wants audio (vs paused/stopped). Buffering may temporarily pause
    /// the pipeline without changing this.
    want_playing: bool,
    /// A restored entry and where it had got to: playing it starts there.
    resume: Option<(EntryId, Duration)>,
    /// Volume and mute as last reported, to report only changes.
    reported_volume: Option<(f32, bool)>,
    /// The app set the volume or mute; until then the mixer may not show it yet.
    volume_set_until: Option<Instant>,
    /// A seek is in flight until this deadline (or GStreamer's ASYNC_DONE): position
    /// queries may still answer with the old position, so they aren't reported.
    seeking_until: Option<Instant>,
    /// Where the last seek went.
    seek_target: Duration,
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
        // No soft-volume: volume is the output stream's own (pulsesink's), the
        // one the desktop's mixer shows and the system restores per app, so
        // there's one volume, not the app's times the mixer's.
        playbin.set_property_from_str("flags", "audio");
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
                if let Some((generation, id, uri)) = next_up.lock().unwrap().take() {
                    // Sent before STREAM_START can be posted, so ordering holds.
                    let _ = tx.send(Msg::Gapless { generation, id });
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

        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        Ok(Self {
            queue: Queue::new(seed),
            pending: None,
            generation: 0,
            resume: None,
            reported_volume: None,
            volume_set_until: None,
            state: PlaybackState::Stopped,
            want_playing: false,
            seeking_until: None,
            seek_target: Duration::ZERO,
            playbin,
            next_up,
            events,
        })
    }

    pub fn run(mut self, rx: Receiver<Msg>) {
        loop {
            match rx.recv_timeout(TICK) {
                Ok(Msg::Cmd(cmd)) => {
                    // A slider being dragged sends these at every step.
                    if matches!(cmd, Command::SetVolume(_) | Command::Seek(_)) {
                        tracing::trace!(cmd = %summary(&cmd), "player command");
                    } else {
                        tracing::debug!(cmd = %summary(&cmd), "player command");
                    }
                    self.command(cmd);
                }
                Ok(Msg::Bus(msg)) => self.bus(&msg),
                Ok(Msg::Gapless { generation, id }) if generation == self.generation => {
                    self.pending = Some(Pending::Gapless(id));
                }
                Ok(Msg::Gapless { .. }) => {}
                Err(RecvTimeoutError::Timeout) => self.tick(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn emit_queue(&self) {
        self.emit(Event::QueueChanged(Arc::new(self.queue.clone())));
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
            Command::PlayQueue { tracks, start } => match self.queue.replace(tracks, start) {
                Some(id) => self.load(id),
                None => {
                    self.stop();
                    self.emit_queue();
                }
            },
            Command::Add { tracks, place } => {
                let was_empty = self.queue.is_empty();
                self.queue.add(tracks, place);
                if was_empty {
                    // Something to resume from: Play starts here.
                    self.queue.set_current(self.queue.entries().first().map(|e| e.id));
                }
                self.edited();
            }
            Command::Remove(ids) => {
                let playing = self.want_playing;
                if self.queue.remove(&ids) {
                    match self.queue.current_id() {
                        Some(id) if playing => return self.load(id),
                        Some(_) => self.stop(),
                        None => return self.end(),
                    }
                }
                self.edited();
            }
            Command::Move { id, to } => {
                if self.queue.move_to(id, to) {
                    self.edited();
                }
            }
            Command::Jump(id) => {
                if self.queue.get(id).is_some() {
                    self.load(id);
                }
            }
            Command::Restore(saved) => self.restore(saved),
            Command::Switch { token, to, play } => {
                let position = self.resume_point();
                self.emit(Event::SwitchedOut {
                    token,
                    queue: Arc::new(self.queue.clone()),
                    position,
                });
                if !play {
                    return self.restore(to);
                }
                // Straight from one track to the other: no stop in between.
                self.queue
                    .restore(to.tracks, to.current, to.unshuffled, to.repeat);
                let first = self.queue.entries().first().map(|e| e.id);
                match self.queue.current_id().or(first) {
                    Some(id) => {
                        self.resume = Some((id, to.position));
                        self.load(id);
                    }
                    None => {
                        self.stop();
                        self.edited();
                    }
                }
            }
            Command::Clear => {
                self.stop();
                self.queue.clear();
                self.edited();
            }
            Command::SetShuffle(on) => {
                self.queue.set_shuffle(on);
                self.edited();
            }
            Command::SetRepeat(r) => {
                self.queue.set_repeat(r);
                self.edited();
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
                PlaybackState::Stopped => {
                    let first = self.queue.entries().first().map(|e| e.id);
                    if let Some(id) = self.queue.current_id().or(first) {
                        self.load(id);
                    }
                }
                _ => {}
            },
            Command::Next => match self.queue.next(false) {
                Some(id) => self.load(id),
                None => self.end(),
            },
            Command::Previous => match self.queue.previous() {
                Some(id) if self.position() < RESTART_THRESHOLD => self.load(id),
                _ => self.seek(Duration::ZERO),
            },
            Command::Seek(pos) => self.seek(pos),
            Command::SetVolume(v) => {
                let v = v.clamp(0.0, 1.0);
                self.playbin.set_property("volume", f64::from(v).powi(3));
                self.volume_set(|r| r.0 = v);
            }
            Command::SetMuted(m) => {
                self.playbin.set_property("mute", m);
                self.volume_set(|r| r.1 = m);
            }
            Command::Stop => self.stop(),
        }
    }

    /// Replaces the queue with `saved`, stopped on its current entry.
    fn restore(&mut self, saved: SavedQueue) {
        self.stop();
        self.queue
            .restore(saved.tracks, saved.current, saved.unshuffled, saved.repeat);
        self.resume = self.queue.current_id().map(|id| (id, saved.position));
        self.edited();
        if self.resume.is_some() {
            self.emit(Event::Position(saved.position));
        }
    }

    /// How far into the current entry playing it again should start: where a
    /// restored entry is waiting to resume, where a seek under way is going,
    /// or where playback is.
    fn resume_point(&self) -> Duration {
        match self.resume {
            Some((id, pos)) if self.queue.current_id() == Some(id) => pos,
            _ if self.state == PlaybackState::Stopped => Duration::ZERO,
            _ if self.seeking_until.is_some() => self.seek_target,
            _ => self.position(),
        }
    }

    /// After the queue changed without a new track loading.
    fn edited(&self) {
        self.update_next_up();
        self.emit_queue();
    }

    /// Discards whatever playbin was doing, including a gapless hand-off.
    fn reset(&mut self) {
        self.pipeline(gst::State::Ready);
        self.generation += 1;
        self.pending = None;
    }

    fn load(&mut self, id: EntryId) {
        let Some(track) = self.queue.get(id).map(|e| e.track.clone()) else {
            return self.end();
        };
        self.reset();
        // A restored entry resumes where it was (seeking once it plays).
        self.resume = self.resume.filter(|(r, _)| *r == id);
        let start = self.resume.map_or(Duration::ZERO, |(_, p)| p);
        self.playbin.set_property("uri", &track.stream_url);
        self.queue.set_current(Some(id));
        self.pending = Some(Pending::Loaded);
        self.want_playing = true;
        self.update_next_up();
        self.emit_queue();
        self.emit(Event::Position(start));
        self.set_state(PlaybackState::Loading);
        self.pipeline(gst::State::Playing);
    }

    fn stop(&mut self) {
        self.reset();
        self.want_playing = false;
        self.set_state(PlaybackState::Stopped);
        self.emit(Event::Position(Duration::ZERO));
    }

    /// Ran off the end of the queue: stop, ready to play it again from the top.
    fn end(&mut self) {
        self.stop();
        self.queue
            .set_current(self.queue.entries().first().map(|e| e.id));
        self.edited();
    }

    fn seek(&mut self, pos: Duration) {
        if self.queue.current_id().is_none() || self.state == PlaybackState::Stopped {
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
        self.seek_target = pos;
        self.emit(Event::Position(pos));
    }

    /// Keeps the gapless hand-off pointed at what follows the current entry.
    /// Only while a track is loaded: otherwise there is nothing to follow.
    fn update_next_up(&self) {
        let next = (self.state != PlaybackState::Stopped || self.want_playing)
            .then(|| self.queue.next(true))
            .flatten()
            .and_then(|id| self.queue.get(id))
            .map(|e| (self.generation, e.id, e.track.stream_url.clone()));
        *self.next_up.lock().unwrap() = next;
    }

    fn bus(&mut self, msg: &gst::Message) {
        use gst::MessageView as M;
        match msg.view() {
            // A flushing seek has completed; positions are current again.
            M::AsyncDone(_) => self.seeking_until = None,
            M::StreamStart(_) => {
                // A track (user-requested or gapless) actually started.
                if let Some(Pending::Gapless(id)) = self.pending.take() {
                    match self.queue.next(true) {
                        Some(next) if next == id => {
                            self.queue.set_current(Some(id));
                            self.edited();
                            self.emit(Event::Position(Duration::ZERO));
                        }
                        // The queue changed after the hand-off: play what
                        // follows now instead.
                        Some(next) => self.load(next),
                        None => self.end(),
                    }
                }
            }
            M::StateChanged(sc) if msg.src() == Some(self.playbin.upcast_ref()) => {
                if sc.current() == gst::State::Playing && self.want_playing {
                    self.set_state(PlaybackState::Playing);
                    if let Some((id, pos)) = self.resume.take()
                        && self.queue.current_id() == Some(id)
                        && !pos.is_zero()
                    {
                        self.seek(pos);
                    }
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
            // No gapless hand-off was waiting. Something may have been added since.
            M::Eos(_) => match self.queue.next(true) {
                Some(id) => self.load(id),
                None => self.end(),
            },
            M::Error(err) => {
                let details = err.debug().map(|d| redact(&d)).unwrap_or_default();
                tracing::warn!(%details, "gstreamer error");
                // One failure can post several errors; the first one stopped us.
                if self.state == PlaybackState::Stopped {
                    return;
                }
                let track = self.queue.current().map(|e| Track::clone(&e.track));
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

    /// The app changed volume or mute: that is what's reported until the mixer
    /// has caught up, so a slider being dragged isn't pulled back.
    fn volume_set(&mut self, change: impl FnOnce(&mut (f32, bool))) {
        if let Some(r) = &mut self.reported_volume {
            change(r);
        }
        self.volume_set_until = Some(Instant::now() + VOLUME_SETTLE);
    }

    /// Reports volume and mute when they change. Only while a stream is open:
    /// before that, the sink only knows what it was last told, not what the
    /// system will restore. (pulsesink doesn't notify of restores or of mixer
    /// changes, hence polling.)
    fn report_volume(&mut self) {
        if !matches!(self.state, PlaybackState::Playing | PlaybackState::Paused)
            || self.volume_set_until.is_some_and(|t| Instant::now() < t)
        {
            return;
        }
        self.volume_set_until = None;
        let linear: f64 = self.playbin.property("volume");
        let muted: bool = self.playbin.property("mute");
        let level = linear.max(0.0).cbrt() as f32;
        let changed = self
            .reported_volume
            .is_none_or(|(l, m)| (l - level).abs() > 0.005 || m != muted);
        if changed {
            self.reported_volume = Some((level, muted));
            self.emit(Event::Volume { level, muted });
        }
    }

    fn tick(&mut self) {
        self.report_volume();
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
