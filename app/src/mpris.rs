//! Linux desktop media controls backed by the app's player event stream.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use futures_util::future::{Either, select};
use mpris_server::{
    LoopStatus, Metadata, PlaybackStatus, PlayerInterface, Property, RootInterface, Server, Time,
    TrackId,
    zbus::{self, fdo},
};
use player::{Command, EntryId, Event, PlaybackState, PlayerHandle, Queue, Repeat};
use tokio::sync::{mpsc, watch};

use crate::{NowPlaying, offline::Offline, volume::Volume};

const PLAYER_NAME: &str = "nytra";
const TRACK_PATH: &str = "/com/nytra/desktop/track/";

#[derive(Clone)]
pub struct Mpris {
    state: Arc<Mutex<State>>,
    player: PlayerHandle,
    notices: mpsc::UnboundedSender<Notice>,
    changes: watch::Sender<()>,
    setters: Arc<tokio::sync::Mutex<()>>,
}

enum Notice {
    Properties(Vec<Property>),
    Seeked(Time),
    Raise,
    Quit,
}

struct State {
    signed_in: bool,
    queue: Arc<Queue>,
    playback: PlaybackState,
    position: Duration,
    sampled_at: Instant,
    seekable: bool,
    volume: Volume,
    art_url: Option<String>,
}

impl State {
    fn status(&self) -> PlaybackStatus {
        match (self.signed_in, self.playback) {
            (false, _) | (_, PlaybackState::Stopped) => PlaybackStatus::Stopped,
            (_, PlaybackState::Loading | PlaybackState::Playing) => PlaybackStatus::Playing,
            (_, PlaybackState::Paused) => PlaybackStatus::Paused,
        }
    }

    fn position(&self) -> Duration {
        if !self.signed_in || self.queue.current_id().is_none() {
            return Duration::ZERO;
        }
        let position = if self.playback == PlaybackState::Playing {
            self.position + self.sampled_at.elapsed()
        } else {
            self.position
        };
        self.queue
            .current()
            .and_then(|entry| entry.track.song.duration)
            .map_or(position, |seconds| {
                position.min(Duration::from_secs(seconds.into()))
            })
    }

    fn can_play(&self) -> bool {
        self.signed_in && !self.queue.is_empty()
    }

    fn can_seek(&self) -> bool {
        self.signed_in && self.seekable
    }

    fn can_skip(&self, forward: bool) -> bool {
        self.signed_in
            && if forward {
                self.queue.next(false).is_some()
            } else {
                self.queue.previous().is_some()
            }
    }

    fn shuffle(&self) -> bool {
        self.signed_in && self.queue.shuffle()
    }

    fn loop_status(&self) -> LoopStatus {
        if !self.signed_in {
            return LoopStatus::None;
        }
        match self.queue.repeat() {
            Repeat::Off => LoopStatus::None,
            Repeat::One => LoopStatus::Track,
            Repeat::All => LoopStatus::Playlist,
        }
    }

    fn volume(&self) -> f64 {
        if self.volume.muted {
            0.0
        } else {
            self.volume.level.into()
        }
    }

    fn metadata(&self) -> Metadata {
        let Some(entry) = self.queue.current().filter(|_| self.signed_in) else {
            return Metadata::new();
        };
        let song = &entry.track.song;
        let mut metadata = Metadata::builder()
            .trackid(
                TrackId::try_from(format!("{TRACK_PATH}{}", entry.id)).expect("valid track path"),
            )
            .title(&song.title);
        if let Some(artist) = &song.artist {
            metadata = metadata.artist([artist]);
        }
        if let Some(album) = &song.album {
            metadata = metadata.album(album);
        }
        if let Some(seconds) = song.duration {
            metadata = metadata.length(Time::from_secs(seconds.into()));
        }
        if let Some(art_url) = &self.art_url {
            metadata = metadata.art_url(art_url);
        }
        metadata.build()
    }

    fn properties(&self) -> [Property; 10] {
        [
            Property::PlaybackStatus(self.status()),
            Property::LoopStatus(self.loop_status()),
            Property::Shuffle(self.shuffle()),
            Property::Metadata(self.metadata()),
            Property::Volume(self.volume()),
            Property::CanGoNext(self.can_skip(true)),
            Property::CanGoPrevious(self.can_skip(false)),
            Property::CanPlay(self.can_play()),
            Property::CanPause(self.can_play()),
            Property::CanSeek(self.can_seek()),
        ]
    }
}

impl Mpris {
    pub fn start(
        player: PlayerHandle,
        volume: Volume,
        window: dioxus::desktop::DesktopContext,
    ) -> Self {
        let (mpris, notices) = Self::new(player, volume);
        let handle = mpris.clone();
        spawn(async move {
            let outcome = handle
                .run(notices, |notice| match notice {
                    Notice::Raise => {
                        window.set_minimized(false);
                        window.set_focus();
                    }
                    Notice::Quit => {
                        crate::save_queues_before_close();
                        window.close();
                    }
                    _ => {}
                })
                .await;
            if let Err(err) = outcome {
                tracing::warn!(%err, "MPRIS unavailable");
            }
        });
        mpris
    }

    fn new(player: PlayerHandle, volume: Volume) -> (Self, mpsc::UnboundedReceiver<Notice>) {
        let (notices, receiver) = mpsc::unbounded_channel();
        let (changes, _) = watch::channel(());
        let mpris = Self {
            state: Arc::new(Mutex::new(State {
                signed_in: false,
                queue: Arc::default(),
                playback: PlaybackState::Stopped,
                position: Duration::ZERO,
                sampled_at: Instant::now(),
                seekable: false,
                volume,
                art_url: None,
            })),
            player,
            notices,
            changes,
            setters: Arc::default(),
        };
        (mpris, receiver)
    }

    async fn run(
        self,
        mut notices: mpsc::UnboundedReceiver<Notice>,
        mut window_action: impl FnMut(Notice),
    ) -> zbus::Result<()> {
        let server = match Server::new(PLAYER_NAME, self.clone()).await {
            Err(zbus::Error::NameTaken) => {
                Server::new(
                    &format!("{PLAYER_NAME}.instance{}", std::process::id()),
                    self,
                )
                .await?
            }
            result => result?,
        };
        while let Some(notice) = notices.recv().await {
            match notice {
                Notice::Properties(properties) => server.properties_changed(properties).await?,
                Notice::Seeked(position) => {
                    server
                        .emit(mpris_server::Signal::Seeked { position })
                        .await?
                }
                Notice::Raise | Notice::Quit => window_action(notice),
            }
        }
        Ok(())
    }

    fn update(&self, update: impl FnOnce(&mut State)) {
        let mut state = self.state.lock().unwrap();
        let before = state.properties();
        update(&mut state);
        let changed: Vec<_> = before
            .into_iter()
            .zip(state.properties())
            .filter_map(|(old, new)| (old != new).then_some(new))
            .collect();
        if !changed.is_empty() {
            let _ = self.notices.send(Notice::Properties(changed));
        }
        self.changes.send_replace(());
    }

    pub fn set_signed_in(&self, signed_in: bool) {
        self.update(|state| {
            state.signed_in = signed_in;
            if !signed_in {
                state.art_url = None;
            }
        });
    }

    pub fn event(&self, event: &Event) {
        match event {
            Event::QueueChanged(queue) => self.update(|state| {
                if state.queue.current_id() != queue.current_id() {
                    state.art_url = None;
                    state.position = Duration::ZERO;
                    state.sampled_at = Instant::now();
                }
                state.queue = queue.clone();
            }),
            Event::StateChanged(playback) => self.update(|state| {
                state.sampled_at = Instant::now();
                state.playback = *playback;
            }),
            Event::Volume { level, muted } => self.update(|state| {
                state.volume = Volume {
                    level: *level,
                    muted: *muted,
                };
            }),
            Event::Muted(muted) => self.update(|state| state.volume.muted = *muted),
            Event::Position(position) => {
                let mut state = self.state.lock().unwrap();
                state.position = *position;
                state.sampled_at = Instant::now();
            }
            Event::Seeked(position) if self.state.lock().unwrap().signed_in => {
                let _ = self.notices.send(Notice::Seeked(as_time(*position)));
            }
            Event::Seekable(seekable) => self.update(|state| state.seekable = *seekable),
            _ => {}
        }
    }

    fn set_art(&self, id: EntryId, url: String) {
        self.update(|state| {
            if state.queue.current_id() == Some(id) {
                state.art_url = Some(url);
            }
        });
    }

    fn send(&self, command: Command) {
        if self.state.lock().unwrap().signed_in {
            self.player.send(command);
        }
    }

    // Let the engine publish the authoritative value before returning from a
    // setter. The D-Bus binding reads the getter to announce the result.
    async fn set(
        &self,
        command: Command,
        requires_login: bool,
        applied: impl Fn(&State) -> bool + Send,
    ) -> zbus::Result<()> {
        let _setter = self.setters.lock().await;
        let mut changes = self.changes.subscribe();
        {
            let state = self.state.lock().unwrap();
            if requires_login && !state.signed_in {
                return Err(fdo::Error::NotSupported("No account is signed in".into()).into());
            }
            self.player.send(command);
        }
        let wait = async {
            loop {
                {
                    let state = self.state.lock().unwrap();
                    if requires_login && !state.signed_in {
                        return Err(
                            fdo::Error::NotSupported("No account is signed in".into()).into()
                        );
                    }
                    if applied(&state) {
                        return Ok(());
                    }
                }
                let _ = changes.changed().await;
            }
        };
        // zbus dispatches calls on its async-io executor, outside Dioxus's runtime.
        let deadline = async_io::Timer::after(Duration::from_secs(2));
        match select(std::pin::pin!(wait), deadline).await {
            Either::Left((result, _)) => result,
            Either::Right(_) => {
                Err(fdo::Error::Failed("Player did not apply the change".into()).into())
            }
        }
    }
}

fn as_time(position: Duration) -> Time {
    Time::from_micros(i64::try_from(position.as_micros()).unwrap_or(i64::MAX))
}

impl RootInterface for Mpris {
    async fn raise(&self) -> fdo::Result<()> {
        let _ = self.notices.send(Notice::Raise);
        Ok(())
    }

    async fn quit(&self) -> fdo::Result<()> {
        let _ = self.notices.send(Notice::Quit);
        Ok(())
    }

    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn set_fullscreen(&self, _: bool) -> zbus::Result<()> {
        Ok(())
    }
    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn identity(&self) -> fdo::Result<String> {
        Ok("Nytra".into())
    }
    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok(crate::APP_ID.into())
    }
    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

impl PlayerInterface for Mpris {
    async fn next(&self) -> fdo::Result<()> {
        self.send(Command::Skip { forward: true });
        Ok(())
    }

    async fn previous(&self) -> fdo::Result<()> {
        self.send(Command::Skip { forward: false });
        Ok(())
    }

    async fn pause(&self) -> fdo::Result<()> {
        self.send(Command::Pause);
        Ok(())
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        let state = self.state.lock().unwrap();
        if !state.can_play() {
            return Err(fdo::Error::NotSupported("No track is queued".into()));
        }
        self.player.send(Command::TogglePause);
        Ok(())
    }

    async fn stop(&self) -> fdo::Result<()> {
        self.send(Command::Stop);
        Ok(())
    }

    async fn play(&self) -> fdo::Result<()> {
        self.send(Command::Play);
        Ok(())
    }

    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        self.send(Command::SeekRelative(offset.as_micros()));
        Ok(())
    }

    async fn set_position(&self, track: TrackId, position: Time) -> fdo::Result<()> {
        if let Some(entry) = track
            .as_str()
            .strip_prefix(TRACK_PATH)
            .and_then(|id| id.parse().ok())
            && let Ok(micros) = u64::try_from(position.as_micros())
        {
            self.send(Command::SeekTo {
                entry,
                position: Duration::from_micros(micros),
            });
        }
        Ok(())
    }

    async fn open_uri(&self, _: String) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported(
            "Nytra plays tracks from its library".into(),
        ))
    }

    async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
        Ok(self.state.lock().unwrap().status())
    }

    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(self.state.lock().unwrap().loop_status())
    }

    async fn set_loop_status(&self, status: LoopStatus) -> zbus::Result<()> {
        let repeat = match status {
            LoopStatus::None => Repeat::Off,
            LoopStatus::Track => Repeat::One,
            LoopStatus::Playlist => Repeat::All,
        };
        self.set(Command::SetRepeat(repeat), true, |state| {
            state.loop_status() == status
        })
        .await
    }

    async fn rate(&self) -> fdo::Result<f64> {
        Ok(1.0)
    }
    async fn minimum_rate(&self) -> fdo::Result<f64> {
        Ok(1.0)
    }
    async fn maximum_rate(&self) -> fdo::Result<f64> {
        Ok(1.0)
    }

    async fn set_rate(&self, rate: f64) -> zbus::Result<()> {
        match rate {
            0.0 => self.send(Command::Pause),
            1.0 => {}
            _ => return Err(fdo::Error::NotSupported("Nytra plays at normal speed".into()).into()),
        }
        Ok(())
    }

    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(self.state.lock().unwrap().shuffle())
    }

    async fn set_shuffle(&self, shuffle: bool) -> zbus::Result<()> {
        self.set(Command::SetShuffle(shuffle), true, |state| {
            state.shuffle() == shuffle
        })
        .await
    }

    async fn metadata(&self) -> fdo::Result<Metadata> {
        Ok(self.state.lock().unwrap().metadata())
    }

    async fn volume(&self) -> fdo::Result<f64> {
        Ok(self.state.lock().unwrap().volume())
    }

    async fn set_volume(&self, volume: f64) -> zbus::Result<()> {
        if !volume.is_finite() {
            return Err(fdo::Error::InvalidArgs("Expected a finite volume".into()).into());
        }
        let level = volume.clamp(0.0, 1.0) as f32;
        self.set(Command::SetOutputVolume(level), false, |state| {
            (state.volume() - f64::from(level)).abs() < 0.000_001
        })
        .await
    }

    async fn position(&self) -> fdo::Result<Time> {
        Ok(as_time(self.state.lock().unwrap().position()))
    }

    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(self.state.lock().unwrap().can_skip(true))
    }

    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(self.state.lock().unwrap().can_skip(false))
    }

    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(self.state.lock().unwrap().can_play())
    }

    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(self.state.lock().unwrap().can_play())
    }

    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(self.state.lock().unwrap().can_seek())
    }

    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

/// The UI already requests the current cover: small for the player bar, and
/// at [`crate::now_playing::cover_size`] ahead of the now playing view. Export
/// only local file paths: whatever is cached first, so the controls show art at
/// once, then the big one when it lands (as long as that can take:
/// [`library::STALL_LIMIT`], when the server is slow), since desktop media
/// controls draw it well above thumbnail size.
pub fn use_cover_art(offline: Offline) {
    let mpris = use_context::<Option<Mpris>>();
    let now_playing = use_context::<Signal<NowPlaying>>();
    let current = use_memo(move || now_playing.read().queue.current_id());
    use_resource(move || {
        let id = current();
        let wanted = crate::now_playing::cover_size();
        let job = mpris
            .clone()
            .zip(offline.0.clone())
            .zip(id)
            .and_then(|((mpris, store), id)| {
                let queue = &now_playing.peek().queue;
                let song = &queue.get(id)?.track.song;
                if song.cover_art.is_none() && song.album_id.is_none() {
                    return None;
                }
                Some((
                    mpris,
                    store,
                    id,
                    song.cover_art.clone(),
                    song.album_id.clone(),
                ))
            });
        async move {
            let Some((mpris, store, id, cover, album)) = job else {
                return;
            };
            let give_up = Instant::now() + library::STALL_LIMIT + Duration::from_secs(5);
            let mut shown = None;
            while Instant::now() < give_up {
                if let Some((path, size)) = crate::offline::nearest_cached_cover(
                    &store,
                    cover.as_deref(),
                    wanted,
                    album.as_deref(),
                ) && shown.as_ref() != Some(&path)
                    && let Ok(url) = url::Url::from_file_path(&path)
                {
                    mpris.set_art(id, url.into());
                    shown = Some(path);
                    if size >= wanted {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    });
}

#[cfg(test)]
mod tests;
