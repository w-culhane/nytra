//! GStreamer-backed engine: one `playbin3` does HTTP streaming, buffering,
//! decoding (any codec GStreamer has: Opus, FLAC, MP3, AAC, …), seeking, volume
//! and gapless transitions. This module only translates between our
//! Command/Event protocol and the pipeline.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::replay_gain::{linear_gain, queue_is_album};
use crate::{
    Command, EntryId, Event, Msg, Output, PlaybackState, Queue, Repeat, ReplayGainConfig,
    SavedQueue, Track,
};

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
            format!(
                "Switch(token {token}, to {}, play {play})",
                saved_summary(to)
            )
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
/// generation it follows and its precomputed ReplayGain linear multiplier;
/// read from GStreamer's streaming thread in `about-to-finish`.
type NextUp = Arc<Mutex<Option<(u64, EntryId, Arc<Track>, f64)>>>;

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
    /// stopped), which discards what was in flight: a `Gapless` or `Bus`
    /// message from an older generation is stale. Shared with the bus handler,
    /// which stamps messages as they're posted.
    generation: Arc<AtomicU64>,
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
    seekable: bool,
    /// Whether what follows the current track may be handed over for a gapless
    /// transition. Not once that has failed: it's loaded when its turn comes.
    handoff: bool,
    /// Where playback was last seen, for when the pipeline can't say.
    last_position: Duration,
    replay_gain: ReplayGainConfig,
    playbin: gst::Element,
    rg_volume: gst::Element,
    /// Linear gain queued by `about-to-finish`, applied on the streaming thread
    /// at the exact `STREAM_START` boundary of the next gapless track.
    pending_gain: Arc<Mutex<Option<f64>>>,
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

        // ReplayGain runs in an audio-filter bin so it never alters the system
        // mixer volume.
        let rg_bin = gst::Bin::with_name("replaygain-bin");
        let rg_convert = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|e| format!("audioconvert unavailable: {e}"))?;
        let rg_volume = gst::ElementFactory::make("volume")
            .name("replaygain-volume")
            .property("volume", 1.0_f64)
            .build()
            .map_err(|e| format!("volume element unavailable: {e}"))?;
        rg_bin
            .add_many([&rg_convert, &rg_volume])
            .map_err(|e| format!("replaygain bin add: {e}"))?;
        rg_convert
            .link(&rg_volume)
            .map_err(|e| format!("replaygain bin link: {e}"))?;
        let rg_sink = rg_convert.static_pad("sink").expect("audioconvert sink");
        let rg_src = rg_volume.static_pad("src").expect("volume src");
        let ghost_sink = gst::GhostPad::with_target(&rg_sink)
            .map_err(|e| format!("replaygain ghost sink: {e}"))?;
        let ghost_src = gst::GhostPad::with_target(&rg_src)
            .map_err(|e| format!("replaygain ghost src: {e}"))?;
        rg_bin
            .add_pad(&ghost_sink)
            .map_err(|e| format!("replaygain add sink: {e}"))?;
        rg_bin
            .add_pad(&ghost_src)
            .map_err(|e| format!("replaygain add src: {e}"))?;
        playbin.set_property("audio-filter", &rg_bin);

        let pending_gain: Arc<Mutex<Option<f64>>> = Arc::default();
        {
            let pending_gain = pending_gain.clone();
            let rg_volume = rg_volume.clone();
            let vol_sink = rg_volume.static_pad("sink").expect("volume sink");
            vol_sink.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(ev) = info.event()
                    && let gst::EventView::StreamStart(_) = ev.view()
                    && let Some(gain) = pending_gain.lock().unwrap().take()
                {
                    rg_volume.set_property("volume", gain);
                }
                gst::PadProbeReturn::Ok
            });
        }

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
            let (next_up, pending_gain, tx) =
                (next_up.clone(), pending_gain.clone(), self_tx.clone());
            playbin.connect("about-to-finish", false, move |args| {
                let playbin = args[0].get::<gst::Element>().expect("playbin arg");
                if let Some((generation, id, track, gain)) = next_up.lock().unwrap().take() {
                    *pending_gain.lock().unwrap() = Some(gain);
                    // Sent before STREAM_START can be posted, so ordering holds.
                    let _ = tx.send(Msg::Gapless { generation, id });
                    playbin.set_property("uri", track.uri());
                }
                None
            });
        }

        // Forward bus messages into the engine's single queue.
        let bus = playbin.bus().expect("pipeline has a bus");
        let generation: Arc<AtomicU64> = Arc::default();
        let current = Arc::clone(&generation);
        bus.set_sync_handler(move |_, msg| {
            let _ = self_tx.send(Msg::Bus {
                generation: current.load(Ordering::SeqCst),
                msg: msg.clone(),
            });
            gst::BusSyncReply::Drop
        });

        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        Ok(Self {
            queue: Queue::new(seed),
            pending: None,
            generation,
            handoff: true,
            last_position: Duration::ZERO,
            resume: None,
            reported_volume: None,
            volume_set_until: None,
            state: PlaybackState::Stopped,
            want_playing: false,
            seeking_until: None,
            seek_target: Duration::ZERO,
            seekable: false,
            replay_gain: ReplayGainConfig::default(),
            playbin,
            rg_volume,
            pending_gain,
            next_up,
            events,
        })
    }

    pub fn run(mut self, rx: Receiver<Msg>) {
        let mut next_tick = Instant::now() + TICK;
        loop {
            if Instant::now() >= next_tick {
                self.tick();
                next_tick = Instant::now() + TICK;
            }
            match rx.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
                Ok(Msg::Cmd(cmd)) => {
                    // A slider being dragged sends these at every step.
                    if matches!(cmd, Command::SetOutputVolume(_) | Command::Seek(_)) {
                        tracing::trace!(cmd = %summary(&cmd), "player command");
                    } else {
                        tracing::debug!(cmd = %summary(&cmd), "player command");
                    }
                    self.command(cmd);
                }
                Ok(msg) => self.notified(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Handles a message from GStreamer, unless it's about a track no longer loaded.
    fn notified(&mut self, msg: Msg) {
        match msg {
            Msg::Bus { generation, msg } if generation == self.current_generation() => {
                self.bus(&msg);
            }
            Msg::Gapless { generation, id } if generation == self.current_generation() => {
                self.pending = Some(Pending::Gapless(id));
            }
            _ => {}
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
                    self.queue
                        .set_current(self.queue.entries().first().map(|e| e.id));
                }
                self.edited();
            }
            Command::Remove(ids) => {
                let playing = self.want_playing;
                if self.queue.remove(&ids) {
                    match self.queue.current_id() {
                        Some(id) if playing => return self.load(id),
                        Some(_) => self.stop(),
                        // It was the last one: go on as if it had ended.
                        None => {
                            let first = self.queue.entries().first().map(|e| e.id);
                            return match first {
                                Some(id) if playing && self.queue.repeat() != Repeat::Off => {
                                    self.load(id)
                                }
                                _ => self.end(),
                            };
                        }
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
            Command::JumpTo { id, position } => {
                if self.queue.current_id() == Some(id)
                    && matches!(self.state, PlaybackState::Playing | PlaybackState::Paused)
                {
                    self.seek(position);
                } else if self.queue.get(id).is_some() {
                    self.resume = (!position.is_zero()).then_some((id, position));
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
                self.resume = None;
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
            Command::Play => self.play(),
            Command::Pause => self.pause(),
            Command::TogglePause if self.want_playing => self.pause(),
            Command::TogglePause => self.play(),
            Command::Next => match self.queue.next(false) {
                Some(id) => self.load(id),
                None => self.end(),
            },
            Command::Previous => match self.queue.previous() {
                Some(id)
                    if self.state == PlaybackState::Stopped
                        || self.resume_point() < RESTART_THRESHOLD =>
                {
                    self.load(id)
                }
                _ => self.seek(Duration::ZERO),
            },
            Command::Seek(pos) => self.seek(pos),
            Command::Skip { forward } => self.skip(forward),
            Command::SeekRelative(offset) if self.can_seek() => {
                let position = self.resume_point().as_micros() as i128 + i128::from(offset);
                let target = Duration::from_micros(position.clamp(0, i128::from(u64::MAX)) as u64);
                if self.duration().is_some_and(|duration| target > duration) {
                    self.skip(true);
                } else {
                    self.seek(target);
                }
            }
            Command::SeekTo { entry, position }
                if self.queue.current_id() == Some(entry)
                    && self.duration().is_none_or(|duration| position <= duration)
                    && self.can_seek() =>
            {
                self.seek(position);
            }
            Command::SeekRelative(_) | Command::SeekTo { .. } => {}
            Command::SetMuted(m) => {
                self.playbin.set_property("mute", m);
                if self.reported_volume.is_some() {
                    self.volume_set(|r| r.1 = m);
                } else {
                    self.volume_set_until = Some(Instant::now() + VOLUME_SETTLE);
                    self.emit(Event::Muted(m));
                }
            }
            Command::SetOutputVolume(v) => {
                let v = v.clamp(0.0, 1.0);
                self.playbin.set_property("volume", f64::from(v).powi(3));
                if v > 0.0 {
                    self.playbin.set_property("mute", false);
                }
                self.volume_set(|r| {
                    r.0 = v;
                    r.1 &= v == 0.0;
                });
            }
            Command::SetReplayGain(cfg) => {
                self.replay_gain = cfg;
                self.apply_current_gain();
                self.update_next_up();
            }
            Command::Stop if self.state != PlaybackState::Stopped => {
                self.resume = None;
                self.stop();
            }
            Command::Stop => {}
        }
    }

    fn play(&mut self) {
        match self.state {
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
        }
    }

    fn pause(&mut self) {
        if self.want_playing {
            let position = self.resume_point();
            self.want_playing = false;
            self.pipeline(gst::State::Paused);
            self.emit(Event::Position(position));
            self.set_state(PlaybackState::Paused);
        }
    }

    fn skip(&mut self, forward: bool) {
        let target = if forward {
            self.queue.next(false)
        } else {
            self.queue.previous()
        };
        let Some(id) = target else { return };
        self.resume = None;
        match self.state {
            PlaybackState::Stopped => {
                self.queue.set_current(Some(id));
                self.edited();
                self.emit(Event::Position(Duration::ZERO));
            }
            PlaybackState::Paused => self.load_with_intent(id, false),
            _ => self.load(id),
        }
    }

    fn duration(&self) -> Option<Duration> {
        self.playbin
            .query_duration::<gst::ClockTime>()
            .map(|duration| Duration::from_nanos(duration.nseconds()))
            .or_else(|| {
                self.queue
                    .current()?
                    .track
                    .song
                    .duration
                    .map(|seconds| Duration::from_secs(seconds.into()))
            })
    }

    fn can_seek(&self) -> bool {
        if !matches!(self.state, PlaybackState::Playing | PlaybackState::Paused) {
            return false;
        }
        let mut query = gst::query::Seeking::new(gst::Format::Time);
        self.playbin.query(&mut query) && query.result().0
    }

    fn set_seekable(&mut self, seekable: bool) {
        if self.seekable != seekable {
            self.seekable = seekable;
            self.emit(Event::Seekable(seekable));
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
        self.apply_current_gain();
        self.update_next_up();
        self.emit_queue();
    }

    fn gain_for(&self, track: &Track) -> f64 {
        linear_gain(&track.song, self.replay_gain, queue_is_album(&self.queue))
    }

    fn apply_current_gain(&self) {
        let gain = self
            .queue
            .current()
            .map_or(1.0, |e| self.gain_for(&e.track));
        self.rg_volume.set_property("volume", gain);
    }

    /// Discards whatever playbin was doing, including a gapless hand-off.
    fn reset(&mut self) {
        self.pipeline(gst::State::Ready);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.handoff = true;
        self.pending = None;
        *self.pending_gain.lock().unwrap() = None;
        self.seeking_until = None;
        self.set_seekable(false);
    }

    fn load(&mut self, id: EntryId) {
        self.load_with_intent(id, true);
    }

    fn load_with_intent(&mut self, id: EntryId, play: bool) {
        let Some(track) = self.queue.get(id).map(|e| e.track.clone()) else {
            return self.end();
        };
        self.reset();
        // A restored entry resumes where it was (seeking once it plays).
        self.resume = self.resume.filter(|(r, _)| *r == id);
        let start = self.resume.map_or(Duration::ZERO, |(_, p)| p);
        self.playbin.set_property("uri", track.uri());
        self.queue.set_current(Some(id));
        self.rg_volume.set_property("volume", self.gain_for(&track));
        self.pending = Some(Pending::Loaded);
        self.want_playing = play;
        self.update_next_up();
        self.last_position = start;
        self.emit_queue();
        self.emit(Event::Position(start));
        if play {
            self.set_state(PlaybackState::Loading);
            self.pipeline(gst::State::Playing);
        } else {
            self.set_state(PlaybackState::Paused);
            self.pipeline(gst::State::Paused);
        }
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
        let Ok(nanos) = i64::try_from(pos.as_nanos()) else {
            return;
        };
        if self.playbin.current_state() < gst::State::Paused {
            // Still loading: start there instead, once it plays.
            self.resume = self.queue.current_id().map(|id| (id, pos));
            self.emit(Event::Position(pos));
            self.emit(Event::Seeked(pos));
            return;
        }
        let target = gst::ClockTime::from_nseconds(nanos as u64);
        if let Err(e) = self
            .playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, target)
        {
            // E.g. a song the server converts as it sends it (no byte ranges
            // until it has the whole file): it plays on from where it is, and
            // the seek bar goes back there.
            tracing::warn!("couldn't seek: {e}");
            self.set_seekable(false);
            self.emit(Event::Position(self.position()));
            self.emit(Event::Error {
                title: "Couldn't seek".into(),
                detail: "This stream can't be skipped through (the server may be \
                         converting it as it plays). It plays on from where it was."
                    .into(),
                track: None,
            });
            return;
        }
        self.seeking_until = Some(Instant::now() + SEEK_SETTLE);
        self.seek_target = pos;
        self.last_position = pos;
        self.resume = None;
        self.emit(Event::Position(pos));
        self.emit(Event::Seeked(pos));
    }

    /// Keeps the gapless hand-off pointed at what follows the current entry.
    /// Only while a track is loaded: otherwise there is nothing to follow.
    fn update_next_up(&self) {
        let loaded = self.state != PlaybackState::Stopped || self.want_playing;
        let next = (loaded && self.handoff)
            .then(|| self.queue.next(true))
            .flatten()
            .and_then(|id| self.queue.get(id))
            .map(|e| {
                (
                    self.current_generation(),
                    e.id,
                    Arc::clone(&e.track),
                    self.gain_for(&e.track),
                )
            });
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
                            let again = self.queue.current_id() == Some(id);
                            self.last_position = Duration::ZERO;
                            self.queue.set_current(Some(id));
                            self.set_seekable(false);
                            self.edited();
                            self.emit(Event::Position(Duration::ZERO));
                            if again {
                                // Repeated: only the position shows that it started over.
                                self.emit(Event::Seeked(Duration::ZERO));
                            }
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
                // While the next track is being handed over, it's most likely the
                // one that failed. Let the current one finish: the next is
                // loaded after it, and if it fails again, stops there.
                if let (Some(Pending::Gapless(next)), Some(current)) =
                    (self.pending, self.queue.current_id())
                {
                    if self.seekable {
                        let at = Some(self.position())
                            .filter(|p| !p.is_zero())
                            .unwrap_or(self.last_position);
                        self.resume = Some((current, at));
                        self.load_with_intent(current, self.want_playing);
                        self.handoff = false;
                        self.update_next_up();
                        return;
                    }
                    // It can't be picked up where it was, so on to the next.
                    self.queue.set_current(Some(next));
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
        let mut volume = self.reported_volume.unwrap_or_else(|| {
            let linear: f64 = self.playbin.property("volume");
            (linear.max(0.0).cbrt() as f32, self.playbin.property("mute"))
        });
        change(&mut volume);
        if self.reported_volume != Some(volume) {
            self.reported_volume = Some(volume);
            let (level, muted) = volume;
            self.emit(Event::Volume { level, muted });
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
        self.set_seekable(self.can_seek());
        if self.seeking_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.seeking_until = None;
        if self.state == PlaybackState::Playing {
            self.last_position = self.position();
            self.emit(Event::Position(self.last_position));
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
    use super::*;
    use crate::ReplayGainMode;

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

    #[test]
    fn messages_about_an_earlier_track_are_ignored() {
        let (msg_tx, _msg_rx) = mpsc::channel();
        let (evt_tx, _evt_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine = Engine::new(Output::Null, msg_tx, evt_tx).expect("gstreamer engine");
        let track = |id: &str| Track {
            song: subsonic::Song {
                id: id.into(),
                ..Default::default()
            },
            stream_url: format!("file:///nonexistent/{id}.opus"),
            file: None,
        };
        let playing = |e: &Engine| e.queue.current().unwrap().track.song.id.clone();
        let ended = |generation| Msg::Bus {
            generation,
            msg: gst::message::Eos::new(),
        };
        engine.command(Command::PlayQueue {
            tracks: vec![track("a")],
            start: 0,
        });
        let before = engine.current_generation();
        engine.command(Command::PlayQueue {
            tracks: vec![track("x"), track("y")],
            start: 0,
        });
        engine.notified(ended(before));
        assert_eq!(playing(&engine), "x");
        engine.notified(ended(engine.current_generation()));
        assert_eq!(playing(&engine), "y");
    }

    #[test]
    fn replay_gain_filter_updates_without_touching_mixer() {
        let (msg_tx, _msg_rx) = mpsc::channel();
        let (evt_tx, _evt_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine = Engine::new(Output::Null, msg_tx, evt_tx).expect("gstreamer engine");
        let mixer_before: f64 = engine.playbin.property("volume");

        let make_track = |id: &str| Track {
            song: subsonic::Song {
                id: id.into(),
                title: id.into(),
                album_id: Some("alb-1".into()),
                replay_gain: Some(subsonic::ReplayGain {
                    track_gain: Some(-6.0),
                    album_gain: Some(-12.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
            stream_url: format!("file:///nonexistent/{id}.opus"),
            file: None,
        };

        engine.command(Command::Restore(SavedQueue {
            tracks: vec![make_track("s1"), make_track("s2")],
            current: Some(0),
            unshuffled: None,
            repeat: crate::Repeat::Off,
            position: Duration::ZERO,
        }));

        // Default mode is Auto: unshuffled single-album queue uses album gain.
        let gain: f64 = engine.rg_volume.property("volume");
        assert!((gain - 10f64.powf(-12.0 / 20.0)).abs() < 1e-4, "got {gain}");

        // Shuffling switches Auto to track gain immediately.
        engine.command(Command::SetShuffle(true));
        let gain: f64 = engine.rg_volume.property("volume");
        assert!((gain - 10f64.powf(-6.0 / 20.0)).abs() < 1e-4, "got {gain}");

        // Turning ReplayGain off restores unity gain.
        engine.command(Command::SetReplayGain(ReplayGainConfig {
            mode: ReplayGainMode::Off,
            ..ReplayGainConfig::default()
        }));
        let gain: f64 = engine.rg_volume.property("volume");
        assert!((gain - 1.0).abs() < 1e-6, "got {gain}");

        // System mixer volume on playbin was never altered.
        let mixer_after: f64 = engine.playbin.property("volume");
        assert_eq!(mixer_before, mixer_after);
    }
}
