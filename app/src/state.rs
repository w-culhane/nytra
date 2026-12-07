//! Shared UI-agnostic application state and coalesced UI-thread notification.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use library::Starred;
use player::{PlaybackState, PlayerHandle, Queue, Track};
use subsonic::Client;

use crate::catalog::{Catalog, SortOrder};
use crate::look::Look;
use crate::offline::{DownloadActivity, Held, MetadataStep, Offline, SyncState};
use crate::playlists::PlaylistId;
use crate::queues::Queues;
use crate::volume::Volume;

/// Dirty bitmask flags passed to the UI thread when [`Shared`] changes.
pub mod dirty {
    pub const LOOK: u32 = 1 << 0;
    pub const SESSION: u32 = 1 << 1;
    pub const CATALOG: u32 = 1 << 2;
    pub const SERVER: u32 = 1 << 3;
    pub const SYNC: u32 = 1 << 4;
    pub const FAVOURITES: u32 = 1 << 5;
    pub const PLAYER: u32 = 1 << 6;
    pub const POSITION: u32 = 1 << 7;
    pub const POPUP: u32 = 1 << 8;
    pub const COVERS: u32 = 1 << 9;
    pub const TOAST: u32 = 1 << 10;
    pub const PLAYLISTS: u32 = 1 << 11;
    pub const ALL: u32 = u32::MAX;
}

/// What the main pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Albums,
    Playlists,
    Album(String),
    Playlist(PlaylistId),
    Artist(String),
    Settings,
}

/// What the album grid shows. Kept outside the grid so it survives visiting an album.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Library {
    pub order: SortOrder,
    /// Non-empty → only albums matching every word.
    pub query: String,
    /// Only favourites: albums starred, or with a starred song.
    pub favourites: bool,
}

/// UI-side mirror of player state, fed by player events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowPlaying {
    /// The queue's current entry.
    pub track: Option<Track>,
    pub state: PlaybackState,
    pub queue: Arc<Queue>,
}

impl NowPlaying {
    /// Whether Next would play something.
    pub fn has_next(&self) -> bool {
        self.queue.next(false).is_some()
    }
}

/// An error waiting for the user to read it. One at a time: errors that arrive
/// while one is shown are dropped (they are almost always the same failure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    pub title: String,
    pub detail: String,
    /// From playback (which has stopped): offer to continue with the next track.
    pub playback: bool,
}

impl Popup {
    /// A library request failed; playback is unaffected.
    pub fn load(title: &str, error: &subsonic::Error) -> Self {
        Self {
            title: title.to_owned(),
            detail: error.describe(),
            playback: false,
        }
    }
}

/// What the login form starts with: the last server and user, and why it's shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginForm {
    pub server: String,
    pub username: String,
    pub note: Option<String>,
}

type UiWake = Box<dyn Fn(u32)>;

thread_local! {
    static UI_WAKE: std::cell::RefCell<Option<UiWake>> = const { std::cell::RefCell::new(None) };
}

/// Registers a UI-thread callback invoked whenever [`Shared`] notifies dirty bits.
pub fn set_ui_wake(wake: impl Fn(u32) + 'static) {
    UI_WAKE.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(wake));
    });
}

/// Thread-safe application state shared between background Tokio tasks and the
/// Slint UI thread.
pub struct Shared {
    dirty: AtomicU32,
    notify_pending: AtomicBool,

    generation: AtomicU64,
    look: Mutex<Look>,
    session: RwLock<Option<Client>>,
    restoring: AtomicBool,
    form: Mutex<LoginForm>,
    offline: RwLock<Offline>,

    unreachable: AtomicBool,
    refreshing: AtomicBool,
    catalog: RwLock<Catalog>,
    library: RwLock<Library>,

    sync_state: Mutex<SyncState>,
    download_activity: Mutex<DownloadActivity>,
    metadata_step: Mutex<MetadataStep>,
    sync_stop: AtomicBool,
    usage: Mutex<Option<library::Usage>>,
    skipped: Mutex<Option<(usize, String)>>,
    held: Mutex<Option<Held>>,
    saved: RwLock<Arc<HashSet<String>>>,

    starred: RwLock<Arc<Starred>>,
    favourites_waiting: AtomicUsize,

    now_playing: RwLock<NowPlaying>,
    position: Mutex<Duration>,
    queues: Mutex<Queues>,
    volume: Mutex<Volume>,

    popup: Mutex<Option<Popup>>,
    toast: Mutex<Option<(u64, String)>>,
    toast_seq: AtomicU64,

    playlists: RwLock<Option<Vec<subsonic::Playlist>>>,
    playlist_revision: AtomicU64,

    player: OnceLock<PlayerHandle>,
    #[cfg(target_os = "linux")]
    mpris: Mutex<Option<crate::mpris::Mpris>>,
}

impl Shared {
    pub fn new(look: Look, form: LoginForm, volume: Volume) -> Arc<Self> {
        Arc::new(Self {
            dirty: AtomicU32::new(0),
            notify_pending: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            look: Mutex::new(look),
            session: RwLock::new(None),
            restoring: AtomicBool::new(true),
            form: Mutex::new(form),
            offline: RwLock::new(Offline::default()),
            unreachable: AtomicBool::new(false),
            refreshing: AtomicBool::new(false),
            catalog: RwLock::new(Catalog::Loading {
                done: 0,
                total: None,
                covers: None,
            }),
            library: RwLock::new(Library::default()),
            sync_state: Mutex::new(SyncState::Idle),
            download_activity: Mutex::new(DownloadActivity::default()),
            metadata_step: Mutex::new(MetadataStep::Starting),
            sync_stop: AtomicBool::new(false),
            usage: Mutex::new(None),
            skipped: Mutex::new(None),
            held: Mutex::new(None),
            saved: RwLock::new(Arc::default()),
            starred: RwLock::new(Arc::default()),
            favourites_waiting: AtomicUsize::new(0),
            now_playing: RwLock::new(NowPlaying::default()),
            position: Mutex::new(Duration::ZERO),
            queues: Mutex::new(Queues::new()),
            volume: Mutex::new(volume),
            popup: Mutex::new(None),
            toast: Mutex::new(None),
            toast_seq: AtomicU64::new(0),
            playlists: RwLock::new(None),
            playlist_revision: AtomicU64::new(0),
            player: OnceLock::new(),
            #[cfg(target_os = "linux")]
            mpris: Mutex::new(None),
        })
    }

    pub fn notify(self: &Arc<Self>, bits: u32) {
        self.dirty.fetch_or(bits, Ordering::Release);
        if self.notify_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let shared = Arc::clone(self);
        if slint::invoke_from_event_loop(move || {
            shared.drain_notifications();
        })
        .is_err()
        {
            self.notify_pending.store(false, Ordering::Release);
        }
    }

    pub fn drain_notifications(&self) {
        self.notify_pending.store(false, Ordering::Release);
        let bits = self.dirty.swap(0, Ordering::AcqRel);
        if bits == 0 {
            return;
        }
        UI_WAKE.with(|cell| {
            let guard = cell.borrow();
            if let Some(wake) = guard.as_ref() {
                wake(bits);
            }
        });
    }

    pub fn take_dirty(&self) -> u32 {
        self.dirty.swap(0, Ordering::AcqRel)
    }

    // ---- Session & Generation ----

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn client(&self) -> Option<Client> {
        self.session.read().unwrap().clone()
    }

    pub fn set_session(self: &Arc<Self>, client: Option<Client>) {
        *self.session.write().unwrap() = client;
        self.notify(dirty::SESSION);
    }

    pub fn restoring(&self) -> bool {
        self.restoring.load(Ordering::Acquire)
    }

    pub fn set_restoring(self: &Arc<Self>, value: bool) {
        self.restoring.store(value, Ordering::Release);
        self.notify(dirty::SESSION);
    }

    pub fn form(&self) -> LoginForm {
        self.form.lock().unwrap().clone()
    }

    pub fn set_form(self: &Arc<Self>, form: LoginForm) {
        *self.form.lock().unwrap() = form;
        self.notify(dirty::SESSION);
    }

    // ---- Look ----

    pub fn look(&self) -> Look {
        *self.look.lock().unwrap()
    }

    pub fn set_look(self: &Arc<Self>, look: Look) {
        *self.look.lock().unwrap() = look;
        self.notify(dirty::LOOK);
    }

    // ---- Offline & Server ----

    pub fn offline(&self) -> Offline {
        self.offline.read().unwrap().clone()
    }

    pub fn set_offline(self: &Arc<Self>, offline: Offline) {
        *self.offline.write().unwrap() = offline;
        self.notify(dirty::SYNC | dirty::SERVER);
    }

    pub fn unreachable(&self) -> bool {
        self.unreachable.load(Ordering::Acquire)
    }

    pub fn set_unreachable(self: &Arc<Self>, value: bool) {
        if self.unreachable.swap(value, Ordering::AcqRel) != value {
            self.notify(dirty::SERVER);
        }
    }

    pub fn refreshing(&self) -> bool {
        self.refreshing.load(Ordering::Acquire)
    }

    pub fn set_refreshing(self: &Arc<Self>, value: bool) {
        if self.refreshing.swap(value, Ordering::AcqRel) != value {
            self.notify(dirty::SERVER | dirty::SYNC);
        }
    }

    // ---- Catalog & Library ----

    pub fn catalog(&self) -> Catalog {
        self.catalog.read().unwrap().clone()
    }

    pub fn set_catalog(self: &Arc<Self>, catalog: Catalog) {
        *self.catalog.write().unwrap() = catalog;
        self.notify(dirty::CATALOG);
    }

    pub fn library(&self) -> Library {
        self.library.read().unwrap().clone()
    }

    pub fn update_library(self: &Arc<Self>, f: impl FnOnce(&mut Library)) {
        {
            let mut lib = self.library.write().unwrap();
            f(&mut lib);
        }
        self.notify(dirty::CATALOG);
    }

    // ---- Sync ----

    pub fn sync_state(&self) -> SyncState {
        self.sync_state.lock().unwrap().clone()
    }

    pub fn set_sync_state(self: &Arc<Self>, next: SyncState) {
        let mut guard = self.sync_state.lock().unwrap();
        if *guard != next {
            *guard = next;
            drop(guard);
            self.notify(dirty::SYNC);
        }
    }

    pub fn download_activity(&self) -> DownloadActivity {
        self.download_activity.lock().unwrap().clone()
    }

    pub fn set_download_activity(self: &Arc<Self>, next: DownloadActivity) {
        let mut guard = self.download_activity.lock().unwrap();
        if *guard != next {
            *guard = next;
            drop(guard);
            self.notify(dirty::SYNC);
        }
    }

    pub fn metadata_step(&self) -> MetadataStep {
        *self.metadata_step.lock().unwrap()
    }

    pub fn set_metadata_step(self: &Arc<Self>, step: MetadataStep) {
        let mut guard = self.metadata_step.lock().unwrap();
        if *guard != step {
            *guard = step;
            drop(guard);
            self.notify(dirty::SYNC);
        }
    }

    pub fn stop_sync(&self) {
        self.sync_stop.store(true, Ordering::Release);
    }

    pub fn begin_sync(&self) {
        self.sync_stop.store(false, Ordering::Release);
    }

    pub fn sync_stopped(&self) -> bool {
        self.sync_stop.load(Ordering::Acquire)
    }

    pub fn usage(&self) -> Option<library::Usage> {
        self.usage.lock().unwrap().clone()
    }

    pub fn set_usage(self: &Arc<Self>, usage: Option<library::Usage>) {
        *self.usage.lock().unwrap() = usage;
        self.notify(dirty::SYNC);
    }

    pub fn skipped(&self) -> Option<(usize, String)> {
        self.skipped.lock().unwrap().clone()
    }

    pub fn set_skipped(self: &Arc<Self>, skipped: Option<(usize, String)>) {
        *self.skipped.lock().unwrap() = skipped;
        self.notify(dirty::SYNC);
    }

    pub fn held(&self) -> Option<Held> {
        self.held.lock().unwrap().clone()
    }

    pub fn set_held(self: &Arc<Self>, held: Option<Held>) {
        *self.held.lock().unwrap() = held;
        self.notify(dirty::SYNC);
    }

    pub fn saved(&self) -> Arc<HashSet<String>> {
        self.saved.read().unwrap().clone()
    }

    pub fn set_saved(self: &Arc<Self>, next: Arc<HashSet<String>>) {
        let mut guard = self.saved.write().unwrap();
        if **guard != *next {
            *guard = next;
            drop(guard);
            self.notify(dirty::SYNC | dirty::CATALOG);
        }
    }

    pub fn reset_sync(self: &Arc<Self>) {
        *self.sync_state.lock().unwrap() = SyncState::Idle;
        *self.download_activity.lock().unwrap() = DownloadActivity::default();
        *self.metadata_step.lock().unwrap() = MetadataStep::Starting;
        self.sync_stop.store(false, Ordering::Release);
        *self.usage.lock().unwrap() = None;
        *self.skipped.lock().unwrap() = None;
        *self.held.lock().unwrap() = None;
        *self.saved.write().unwrap() = Arc::default();
        self.unreachable.store(false, Ordering::Release);
        self.refreshing.store(false, Ordering::Release);
        self.notify(dirty::SYNC | dirty::SERVER);
    }

    // ---- Favourites ----

    pub fn starred(&self) -> Arc<Starred> {
        self.starred.read().unwrap().clone()
    }

    pub fn set_starred(self: &Arc<Self>, next: Arc<Starred>) {
        let mut guard = self.starred.write().unwrap();
        if **guard != *next {
            *guard = next;
            drop(guard);
            self.notify(dirty::FAVOURITES | dirty::CATALOG);
        }
    }

    pub fn mutate_starred(self: &Arc<Self>, f: impl FnOnce(&mut Starred) -> bool) {
        let changed = {
            let mut guard = self.starred.write().unwrap();
            let starred = Arc::make_mut(&mut *guard);
            f(starred)
        };
        if changed {
            self.notify(dirty::FAVOURITES | dirty::CATALOG);
        }
    }

    pub fn favourites_waiting(&self) -> usize {
        self.favourites_waiting.load(Ordering::Acquire)
    }

    pub fn set_favourites_waiting(self: &Arc<Self>, n: usize) {
        if self.favourites_waiting.swap(n, Ordering::AcqRel) != n {
            self.notify(dirty::FAVOURITES);
        }
    }

    // ---- Player, Queues, Position & Volume ----

    pub fn init_player(&self, handle: PlayerHandle) {
        let _ = self.player.set(handle);
    }

    pub fn player(&self) -> Option<&PlayerHandle> {
        self.player.get()
    }

    #[cfg(target_os = "linux")]
    pub fn set_mpris(&self, mpris: Option<crate::mpris::Mpris>) {
        *self.mpris.lock().unwrap() = mpris;
    }

    #[cfg(target_os = "linux")]
    pub fn mpris(&self) -> Option<crate::mpris::Mpris> {
        self.mpris.lock().unwrap().clone()
    }

    pub fn now_playing(&self) -> NowPlaying {
        self.now_playing.read().unwrap().clone()
    }

    pub fn with_now_playing<R>(&self, f: impl FnOnce(&NowPlaying) -> R) -> R {
        f(&self.now_playing.read().unwrap())
    }

    pub fn update_now_playing(self: &Arc<Self>, f: impl FnOnce(&mut NowPlaying)) {
        {
            let mut np = self.now_playing.write().unwrap();
            f(&mut np);
        }
        self.notify(dirty::PLAYER);
    }

    pub fn position(&self) -> Duration {
        *self.position.lock().unwrap()
    }

    pub fn set_position(self: &Arc<Self>, pos: Duration) {
        *self.position.lock().unwrap() = pos;
        self.notify(dirty::POSITION);
    }

    pub fn queues(&self) -> Queues {
        self.queues.lock().unwrap().clone()
    }

    pub fn with_queues<R>(&self, f: impl FnOnce(&Queues) -> R) -> R {
        f(&self.queues.lock().unwrap())
    }

    pub fn update_queues<R>(self: &Arc<Self>, f: impl FnOnce(&mut Queues) -> R) -> R {
        let out = {
            let mut q = self.queues.lock().unwrap();
            f(&mut q)
        };
        self.notify(dirty::PLAYER);
        out
    }

    pub fn volume(&self) -> Volume {
        *self.volume.lock().unwrap()
    }

    pub fn update_volume(self: &Arc<Self>, f: impl FnOnce(&mut Volume)) {
        {
            let mut v = self.volume.lock().unwrap();
            f(&mut v);
        }
        self.notify(dirty::PLAYER);
    }

    // ---- Popups & Toasts ----

    pub fn popup(&self) -> Option<Popup> {
        self.popup.lock().unwrap().clone()
    }

    pub fn show_popup(self: &Arc<Self>, popup: Popup) {
        tracing::error!(title = %popup.title, detail = %popup.detail, "error");
        let mut guard = self.popup.lock().unwrap();
        if guard.is_none() {
            *guard = Some(popup);
            drop(guard);
            self.notify(dirty::POPUP);
        }
    }

    pub fn clear_popup(self: &Arc<Self>) {
        if self.popup.lock().unwrap().take().is_some() {
            self.notify(dirty::POPUP);
        }
    }

    pub fn toast(&self) -> Option<String> {
        self.toast.lock().unwrap().as_ref().map(|(_, s)| s.clone())
    }

    pub fn show_toast(self: &Arc<Self>, message: impl Into<String>) {
        let seq = self.toast_seq.fetch_add(1, Ordering::AcqRel) + 1;
        *self.toast.lock().unwrap() = Some((seq, message.into()));
        self.notify(dirty::TOAST);
        let shared = Arc::clone(self);
        crate::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let mut guard = shared.toast.lock().unwrap();
            if guard.as_ref().is_some_and(|(s, _)| *s == seq) {
                *guard = None;
                drop(guard);
                shared.notify(dirty::TOAST);
            }
        });
    }

    // ---- Playlists ----

    pub fn playlists(&self) -> Option<Vec<subsonic::Playlist>> {
        self.playlists.read().unwrap().clone()
    }

    pub fn set_playlists(self: &Arc<Self>, list: Option<Vec<subsonic::Playlist>>) {
        *self.playlists.write().unwrap() = list;
        self.notify(dirty::PLAYLISTS);
    }

    pub fn bump_playlist_revision(self: &Arc<Self>) -> u64 {
        let rev = self.playlist_revision.fetch_add(1, Ordering::AcqRel) + 1;
        self.notify(dirty::PLAYLISTS);
        rev
    }

    pub fn playlist_revision(&self) -> u64 {
        self.playlist_revision.load(Ordering::Acquire)
    }
}
