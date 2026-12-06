//! App side of the offline library (`crates/library`): which account's store is
//! open, whether the server is reachable, album loading that falls back to the
//! store, syncing the whole library, and cover art served from disk.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use library::Store;
use player::Track;
use subsonic::{AlbumWithSongs, ArtistWithAlbums, Client, Playlist, PlaylistWithSongs, Song};

/// Downloads at once: bounds the load on the server, as a song can start a
/// transcode. (The bitrate is a setting: see `config::OfflineConfig`.)
pub const SYNC_PARALLEL: usize = 4;

/// The sizes the app shows covers at, but for the now playing view's
/// ([`crate::now_playing::cover_size`]): the album page's, the grid's, a row's.
pub const COVER_SIZES: [u32; 3] = [600, 300, 96];

/// Covers of albums that aren't downloaded are cached up to this size
/// (about 10,000 at grid size); the least recently used go first.
const COVER_CACHE_MAX: u64 = 300 * 1024 * 1024;

/// The signed-in account's offline library (for smoke runs, a fresh one in
/// their output directory). `None` if it couldn't be opened, with why in the
/// second field for Settings to show; everything still works online then.
#[derive(Clone, Default)]
pub struct Offline(pub Option<Arc<Store>>, pub Option<Arc<str>>);

impl Offline {
    pub fn open(client: &Client) -> Self {
        let dir = if let Some(smoke) = crate::smoke::dir() {
            // Smoke runs get a fresh library of their own, never the real one.
            let dir = smoke.join("library");
            let _ = std::fs::remove_dir_all(&dir);
            (dir.clone(), dir.join("cache"))
        } else {
            let login = client.login();
            let Some(dirs) = library::default_dirs(&login.server, &login.username) else {
                tracing::warn!("no home directory: offline library disabled");
                return Self(
                    None,
                    Some("there's no home directory to keep it in.".into()),
                );
            };
            dirs
        };
        match Store::open(&dir.0, &dir.1) {
            Ok(store) => {
                tracing::info!(dir = %dir.0.display(), cache = %dir.1.display(), "offline library");
                let store = Arc::new(store);
                let trim = store.clone();
                std::thread::spawn(move || {
                    if let Err(e) = trim.trim_cover_cache(COVER_CACHE_MAX) {
                        tracing::warn!("couldn't trim the cover cache: {e}");
                    }
                });
                Self(Some(store), None)
            }
            Err(e) => {
                tracing::warn!("offline library unavailable: {e}");
                Self(None, Some(format!("{e} ({})", dir.0.display()).into()))
            }
        }
    }

    pub fn store(&self) -> Option<&Store> {
        self.0.as_deref()
    }

    /// Why the library couldn't be opened, if it wasn't.
    pub fn problem(&self) -> Option<&str> {
        self.1.as_deref()
    }
}

/// What the app knows about the server connection.
#[derive(Clone, Copy)]
pub struct Server {
    /// The last request couldn't reach the server: prefer saved data, and say so.
    pub unreachable: Signal<bool>,
    /// The album list is being refreshed behind what's shown.
    pub refreshing: Signal<bool>,
}

/// Where long-running work (syncs) is spawned: the logged-in shell's scope.
/// Spawned from a page instead, it would be dropped when the page is left,
/// stopping the sync midway and leaving its state stuck as running.
#[derive(Clone, Copy)]
pub struct Background(pub ScopeId);

impl Background {
    /// Runs `fut` until it ends or the shell goes (sign-out).
    pub fn spawn(self, fut: impl Future<Output = ()> + 'static) {
        dioxus::core::Runtime::current().spawn(self.0, fut);
    }
}

/// What the file sync (Settings → Sync) is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncState {
    Idle,
    /// Bringing the metadata up to date first (see [`LibrarySync::metadata`]).
    Listing,
    Preparing,
    Downloading {
        done: usize,
        total: usize,
        /// On disk so far: songs and covers, including this sync's downloads.
        bytes: u64,
        /// Songs on disk so far, including this sync's downloads.
        songs: usize,
    },
    /// The last sync stopped with an error, and why.
    Failed(String),
}

impl SyncState {
    pub fn running(&self) -> bool {
        matches!(
            self,
            Self::Listing | Self::Preparing | Self::Downloading { .. }
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadActivity {
    pub skipped: usize,
    pub covers_remaining: usize,
    pub bytes_per_second: u64,
    pub waiting: bool,
    /// A connection failed; downloads resume once the server answers.
    pub reconnecting: bool,
    pub eta: Option<Duration>,
    pub tracks: Vec<Option<library::TrackDownload>>,
}

struct DownloadMeter {
    started: Instant,
    sample_at: Instant,
    last_data: Instant,
    received_bytes: u64,
    bytes_per_second: f64,
    downloaded: usize,
    eta_updated_at: Instant,
    eta_finish: Option<Instant>,
}

impl DownloadMeter {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            sample_at: now,
            last_data: now,
            received_bytes: 0,
            bytes_per_second: 0.0,
            downloaded: 0,
            eta_updated_at: now,
            eta_finish: None,
        }
    }

    fn sample(&mut self, now: Instant, p: library::DownloadProgress) -> DownloadActivity {
        let received = p.received_bytes - self.received_bytes;
        if received > 0 {
            self.last_data = now;
        }
        let waiting = now.duration_since(self.last_data) >= Duration::from_secs(3);
        let interval = now.duration_since(self.sample_at);
        if waiting {
            self.bytes_per_second = 0.0;
        }
        if interval >= Duration::from_millis(500) {
            let rate = received as f64 / interval.as_secs_f64();
            self.bytes_per_second = if self.bytes_per_second == 0.0 {
                rate
            } else {
                0.5 * (self.bytes_per_second + rate)
            };
            self.sample_at = now;
            self.received_bytes = p.received_bytes;
        }
        let remaining = p.total - p.downloaded - p.skipped;
        let reconnecting = p.waiting_for_server;
        let eta = self
            .eta(now, p.downloaded, remaining)
            .filter(|_| !waiting && !reconnecting);
        DownloadActivity {
            skipped: p.skipped,
            covers_remaining: p.covers_remaining,
            bytes_per_second: self.bytes_per_second.round() as u64,
            waiting,
            reconnecting,
            eta,
            tracks: p.tracks,
        }
    }

    fn eta(&mut self, now: Instant, downloaded: usize, remaining: usize) -> Option<Duration> {
        let song_finished = downloaded > self.downloaded;
        self.downloaded = downloaded;
        if remaining == 0 {
            return None;
        }

        let elapsed = now.duration_since(self.started);
        // Recalculate the finish time at a song completion, with enough history
        // to smooth out bursts of parallel downloads.
        if song_finished
            && downloaded >= 5
            && elapsed >= Duration::from_secs(10)
            && now.duration_since(self.eta_updated_at) >= Duration::from_secs(5)
        {
            let estimate = now + elapsed.mul_f64(remaining as f64 / downloaded as f64);
            self.eta_finish = Some(match self.eta_finish.filter(|&finish| finish > now) {
                Some(previous) if estimate > previous => previous + (estimate - previous) / 5,
                Some(previous) => previous - (previous - estimate) / 5,
                None => estimate,
            });
            self.eta_updated_at = now;
        }
        self.eta_finish?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }
}

/// How far a metadata sync has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataStep {
    /// Checking the server and listing albums (a moment; no measure of it).
    Starting,
    /// Listing songs: `done` of `total` (`done` can pass it).
    Songs { done: usize, total: usize },
    /// Saving the listing.
    Saving,
}

impl MetadataStep {
    /// How far along, from 0 to 1, if that can be measured.
    pub fn fraction(self) -> Option<f64> {
        match self {
            Self::Songs { done, total } if total > 0 => Some((done as f64 / total as f64).min(1.0)),
            _ => None,
        }
    }
}

/// What's syncing and how far along, for the toolbar's indicator and
/// Settings, and the offline library's size.
#[derive(Clone, Copy)]
pub struct LibrarySync {
    pub state: Signal<SyncState>,
    /// Live transfer details read by Settings.
    pub download_activity: Signal<DownloadActivity>,
    /// How far the metadata sync under way has got (Refresh's or the file
    /// sync's own; see [`Server::refreshing`]).
    pub metadata: Signal<MetadataStep>,
    /// Asked to stop the file sync under way.
    stop: Signal<bool>,
    /// `None` until first measured.
    pub usage: Signal<Option<library::Usage>>,
    /// Songs the last sync couldn't download: how many, and the first reason.
    pub skipped: Signal<Option<(usize, String)>>,
    /// Why the last automatic sync didn't download (see [`auto_sync`]).
    pub held: Signal<Option<Held>>,
    /// Albums with every song downloaded, for their badges. Also changes
    /// when songs are (see [`LibrarySync::refresh_saved`]).
    pub saved: Signal<Arc<HashSet<String>>>,
}

impl LibrarySync {
    pub fn new() -> Self {
        Self {
            state: Signal::new(SyncState::Idle),
            download_activity: Signal::new(DownloadActivity::default()),
            metadata: Signal::new(MetadataStep::Starting),
            stop: Signal::new(false),
            usage: Signal::new(None),
            skipped: Signal::new(None),
            held: Signal::new(None),
            saved: Signal::new(Arc::default()),
        }
    }

    /// Stops the sync under way (a Refresh's metadata sync, or Settings'
    /// sync). Songs already downloaded stay, and the next sync carries on.
    pub fn stop(mut self) {
        self.stop.set(true);
    }

    /// For a sync starting: clears any earlier stop and returns the signal
    /// that stops this one.
    pub fn begin(mut self) -> Signal<bool> {
        self.stop.set(false);
        self.stop
    }

    /// Looks up which albums are saved again (off the UI thread). Called
    /// when songs come or go: after a sync, a Refresh, and every few seconds
    /// during a file sync. Albums shown with badges change only if it did.
    pub async fn refresh_saved(mut self, offline: Offline) {
        let Some(store) = offline.0 else {
            return;
        };
        match tokio::task::spawn_blocking(move || store.saved_albums()).await {
            Ok(Ok(saved)) => {
                if **self.saved.peek() != saved {
                    self.saved.set(Arc::new(saved));
                }
            }
            Ok(Err(e)) => tracing::warn!("saved albums: {e}"),
            Err(e) => tracing::warn!("saved albums: {e}"),
        }
    }

    /// Measures the offline library again, and which albums are saved (off
    /// the UI thread).
    pub async fn refresh_usage(mut self, offline: Offline) {
        self.refresh_saved(offline.clone()).await;
        let Some(store) = offline.0.clone() else {
            return;
        };
        let kbps = crate::config::offline().kbps;
        match tokio::task::spawn_blocking(move || store.usage(kbps)).await {
            Ok(Ok(usage)) => self.usage.set(Some(usage)),
            Ok(Err(e)) => tracing::warn!("offline library size: {e}"),
            Err(e) => tracing::warn!("offline library size: {e}"),
        }
    }
}

fn sync_options() -> library::SyncOptions {
    library::SyncOptions {
        kbps: crate::config::offline().kbps,
        // Smoke runs check the mechanism; a whole library is far too big.
        // NYTRA_SMOKE_SYNC_LIMIT raises it (e.g. to measure the UI during a sync).
        limit: crate::smoke::dir().map(|_| {
            std::env::var("NYTRA_SMOKE_SYNC_LIMIT")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(3)
        }),
        parallel: SYNC_PARALLEL,
    }
}

/// Aborts a Tokio task when dropped, e.g. with the UI task that awaits it.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `work` (a sync) on a Tokio worker, passing its progress to `on_progress`
/// here. The work stops if this task is dropped (e.g. on sign-out), or, with
/// `stop`, when that's set: then this returns `None`. Stopping mid-file leaves
/// only a `.part` file, cleaned up when the library is next opened.
async fn on_worker<T, F>(
    work: impl FnOnce(tokio::sync::mpsc::UnboundedSender<library::SyncProgress>) -> F,
    mut on_progress: impl AsyncFnMut(library::SyncProgress),
    stop: Option<Signal<bool>>,
) -> Option<library::Result<T>>
where
    T: Send + 'static,
    F: Future<Output = library::Result<T>> + Send + 'static,
{
    let stopped = || stop.is_some_and(|s| *s.peek());
    if stopped() {
        return None;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(work(tx));
    let _abort = AbortOnDrop(task.abort_handle());
    loop {
        tokio::select! {
            p = rx.recv() => match p {
                Some(p) => on_progress(p).await,
                None => break,
            },
            _ = tokio::time::sleep(std::time::Duration::from_millis(150)), if stop.is_some() => {}
        }
        if stopped() {
            return None;
        }
    }
    Some(task.await.unwrap_or_else(|e| {
        Err(library::Error::Io(std::io::Error::other(format!(
            "the sync stopped unexpectedly ({e})"
        ))))
    }))
}

/// Metadata sync (see `library::sync`): makes the saved albums and songs match
/// the server's. The album list goes on screen as soon as it arrives (with a
/// loading screen's progress before, if nothing is shown yet), and
/// [`LibrarySync::metadata`] follows it. Records whether the server could
/// be reached. The caller makes sure only one runs at a time and sets
/// [`Server::refreshing`]. Returns `None` if `stop` stopped it.
pub async fn sync_metadata(
    client: &Client,
    store: Arc<library::Store>,
    server: Server,
    mut catalog: Signal<crate::catalog::Catalog>,
    sync: LibrarySync,
    stop: Option<Signal<bool>>,
) -> Option<library::Result<library::MetadataReport>> {
    use crate::catalog::Catalog;
    let showing = matches!(*catalog.peek(), Catalog::Ready(_));
    let mut step = sync.metadata;
    step.set(MetadataStep::Starting);
    let covers = (client.clone(), store.clone());
    let client = client.clone();
    let result = on_worker(
        move |tx| async move {
            store
                .sync_metadata(&client, |p| {
                    let _ = tx.send(p);
                })
                .await
        },
        async |p| match p {
            library::SyncProgress::Albums { done, total } if !showing => {
                catalog.set(Catalog::Loading {
                    done,
                    total: Some(total),
                    covers: None,
                });
            }
            library::SyncProgress::AlbumsListed(albums) => {
                if !showing {
                    first_covers(&covers.0, &covers.1, &albums, catalog).await;
                }
                if crate::smoke::dir().is_some() && !showing {
                    // Smoke runs only: libraries that load instantly would
                    // otherwise leave nothing of the loading screen to capture.
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                }
                catalog.set(Catalog::Ready(Arc::new(albums)));
            }
            library::SyncProgress::Songs { done, total } => {
                step.set(MetadataStep::Songs { done, total })
            }
            library::SyncProgress::Saving => step.set(MetadataStep::Saving),
            _ => {}
        },
        stop,
    )
    .await?;
    let mut unreachable = server.unreachable;
    unreachable.set(matches!(&result, Err(library::Error::Server(e)) if e.is_unreachable()));
    if let Ok(report) = &result {
        catalog.set(Catalog::Ready(Arc::new(report.albums.clone())));
        cache_album_covers(covers.0, covers.1, &report.albums);
    }
    // The sync sent any favourites waiting, and may have brought others.
    if let (Some(favourites), Some(offline)) = (
        try_consume_context::<crate::favourites::Favourites>(),
        try_consume_context::<Offline>(),
    ) {
        crate::favourites::reload(favourites, offline).await;
    }
    Some(result)
}

/// The album grid's cover size.
const GRID_COVER_SIZE: u32 = 300;

/// About how big a grid cover is (they average 30 KB): the background pass
/// ([`cache_album_covers`]) caches every album's only if they'd take at most
/// half of [`COVER_CACHE_MAX`], as trimming would only delete them again.
const GRID_COVER_BYTES: u64 = 40 * 1024;

/// Covers the background pass fetches at once, leaving most of the store's
/// turns (8) for covers on screen.
const ALBUM_COVERS_PARALLEL: usize = 2;

/// The covers the first time the library loads waits for: the grid's first
/// screen or so (a large window shows about 40).
const FIRST_COVERS: usize = 48;

/// The longest the loading screen waits for [`FIRST_COVERS`] (a slow or busy
/// server): the grid shows the rest as they arrive.
const FIRST_COVERS_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The albums' cover ids in the grid's order, as it's sorted now.
fn grid_covers(albums: &[subsonic::Album]) -> Vec<String> {
    let order = try_consume_context::<Signal<crate::Library>>()
        .map(|l| l.peek().order)
        .unwrap_or_default();
    crate::catalog::arrange(albums, order, "", None, None)
        .into_iter()
        .filter_map(|i| albums[i].cover_art.clone())
        .collect()
}

/// The first time the library loads: fetches the covers of its first screen,
/// all turns at once, with the loading screen counting them down (for at
/// most [`FIRST_COVERS_WAIT`]), so the grid opens with its covers showing.
async fn first_covers(
    client: &Client,
    store: &library::Store,
    albums: &[subsonic::Album],
    mut catalog: Signal<crate::catalog::Catalog>,
) {
    let ids = grid_covers(albums).into_iter().take(FIRST_COVERS);
    let n = albums.len();
    let mut of = 0;
    let fetch = store.cache_covers(client, ids, GRID_COVER_SIZE, FIRST_COVERS, |left| {
        of = of.max(left);
        if of > 0 {
            catalog.set(crate::catalog::Catalog::Loading {
                done: n,
                total: Some(n),
                covers: Some((of - left, of)),
            });
        }
    });
    match tokio::time::timeout(FIRST_COVERS_WAIT, fetch).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::info!("couldn't fetch the first covers: {e}"),
        Err(_) => tracing::info!("the first covers are slow; showing the library without them"),
    }
}

/// Caches the grid cover of every album that has none saved, in the
/// background and in the grid's order, so the whole grid shows at once and
/// offline. One pass at a time; not in smoke runs, whose timings it would
/// disturb.
fn cache_album_covers(client: Client, store: Arc<library::Store>, albums: &[subsonic::Album]) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if crate::smoke::dir().is_some() {
        return;
    }
    if albums.len() as u64 * GRID_COVER_BYTES > COVER_CACHE_MAX / 2 {
        tracing::info!(
            albums = albums.len(),
            "too many albums to cache every cover"
        );
        return;
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let ids = grid_covers(albums);
    tokio::spawn(async move {
        let cached = store
            .cache_covers(&client, ids, GRID_COVER_SIZE, ALBUM_COVERS_PARALLEL, |_| {})
            .await;
        if let Err(e) = cached {
            tracing::info!("stopped caching the albums' covers: {e}");
        }
        RUNNING.store(false, Ordering::SeqCst);
    });
}

/// Who started a sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTrigger {
    /// Sync in Settings.
    Manual,
    /// [`auto_sync`]: quiet about failures that only need waiting out, and
    /// downloads only when there's room and the connection isn't metered.
    Automatic,
}

/// Why an automatic sync updated the library but downloaded nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// The connection is metered (a phone's hotspot, say).
    Metered,
    /// The songs left wouldn't fit with [`FREE_SPACE_RESERVE`] to spare.
    Space { needed: u64, free: u64 },
}

/// Room always left free on the disk by automatic syncs.
const FREE_SPACE_RESERVE: u64 = 1 << 30;

/// Whether downloading `remaining` bytes leaves [`FREE_SPACE_RESERVE`] free.
/// If the free space isn't known, it's assumed to be enough.
fn held_for_space(free: Option<u64>, remaining: u64) -> Option<Held> {
    let free = free?;
    let needed = remaining.saturating_add(FREE_SPACE_RESERVE);
    (free < needed).then_some(Held::Space { needed, free })
}

/// Free space on the disk holding `dir`.
#[cfg(target_os = "linux")]
fn free_space(dir: &std::path::Path) -> Option<u64> {
    use gio::prelude::*;
    let free = gio::FILE_ATTRIBUTE_FILESYSTEM_FREE.as_str();
    let info = gio::File::for_path(dir)
        .query_filesystem_info(free, gio::Cancellable::NONE)
        .inspect_err(|e| tracing::debug!("couldn't ask for free space: {e}"))
        .ok()?;
    info.has_attribute(free)
        .then(|| info.attribute_uint64(free))
}

#[cfg(not(target_os = "linux"))]
fn free_space(_: &std::path::Path) -> Option<u64> {
    None
}

/// Whether the system says the connection is metered (NetworkManager's
/// setting, through GIO). Call on the UI thread.
#[cfg(target_os = "linux")]
fn metered() -> bool {
    use gio::prelude::*;
    gio::NetworkMonitor::default().is_network_metered()
}

#[cfg(not(target_os = "linux"))]
fn metered() -> bool {
    false
}

/// Why a sync stopped, and whether waiting will do (the server is away or
/// scanning, or its listing changed midway): automatic syncs only try again.
struct Stopped {
    why: String,
    passing: bool,
}

impl From<&library::Error> for Stopped {
    fn from(e: &library::Error) -> Self {
        Self {
            why: e.describe(),
            passing: e.is_network()
                || matches!(
                    e,
                    library::Error::Scanning | library::Error::Incomplete { .. }
                ),
        }
    }
}

/// A sync: metadata first, so the files match what the server has now, then
/// the files (see `library::sync`). Does nothing while one runs;
/// [`LibrarySync::stop`] stops it.
pub async fn run_sync(
    client: Client,
    offline: Offline,
    sync: LibrarySync,
    mut server: Server,
    catalog: Signal<crate::catalog::Catalog>,
    trigger: SyncTrigger,
) {
    let LibrarySync {
        mut state,
        mut download_activity,
        mut skipped,
        mut held,
        ..
    } = sync;
    let Some(store) = offline.0.clone() else {
        return;
    };
    if state.peek().running() {
        return;
    }
    let stop = sync.begin();
    skipped.set(None);
    state.set(SyncState::Listing);
    // A failure the person needn't hear about from an automatic sync leaves
    // it idle; the next one tries again.
    let mut fail = move |stopped: Stopped| {
        if trigger == SyncTrigger::Automatic && stopped.passing {
            tracing::info!(
                "automatic sync stopped; trying again later: {}",
                stopped.why
            );
            state.set(SyncState::Idle);
        } else {
            state.set(SyncState::Failed(stopped.why));
        }
    };
    let meta = if *server.refreshing.peek() {
        // A Refresh is already syncing the metadata: wait for it instead.
        while *server.refreshing.peek() && !*stop.peek() {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        if *stop.peek() {
            None
        } else if *server.unreachable.peek() {
            Some(Err(Stopped {
                why: "Couldn't reach the server. Check the address and your connection.".to_owned(),
                passing: true,
            }))
        } else {
            Some(Ok(()))
        }
    } else {
        server.refreshing.set(true);
        let meta = sync_metadata(&client, store.clone(), server, catalog, sync, Some(stop)).await;
        server.refreshing.set(false);
        meta.map(|m| {
            m.map(drop).map_err(|e| {
                tracing::warn!("metadata sync stopped: {e}");
                Stopped::from(&e)
            })
        })
    };
    match meta {
        None => {
            tracing::info!("sync stopped");
            state.set(SyncState::Idle);
            return;
        }
        Some(Err(stopped)) => {
            fail(stopped);
            sync.refresh_usage(offline).await;
            return;
        }
        Some(Ok(())) => {}
    }

    // Progress counts this sync's bytes; what was on disk before comes first.
    state.set(SyncState::Preparing);
    sync.refresh_usage(offline.clone()).await;
    if trigger == SyncTrigger::Automatic {
        let usage = sync.usage.peek().clone();
        // Downloads removed meanwhile: nothing to keep current anymore.
        if usage.as_ref().is_none_or(|u| u.offline == 0) {
            state.set(SyncState::Idle);
            return;
        }
        let remaining = usage.map_or(0, |u| u.remaining);
        let dir = store.media_dir().to_owned();
        let free = tokio::task::spawn_blocking(move || free_space(&dir))
            .await
            .ok()
            .flatten();
        let reason = if metered() {
            Some(Held::Metered)
        } else {
            held_for_space(free, remaining)
        };
        if let Some(reason) = reason {
            tracing::info!(
                ?reason,
                "automatic sync: library updated, nothing downloaded"
            );
            held.set(Some(reason));
            state.set(SyncState::Idle);
            return;
        }
    }
    held.set(None);
    let (before, songs_before) = sync
        .usage
        .peek()
        .as_ref()
        .map_or((0, 0), |u| (u.bytes, u.offline));
    // Badges follow the download, a few times a minute (each look-up
    // redraws the grid's albums).
    let mut badges_at = Instant::now();
    let mut badges_downloaded = 0;
    let mut meter = None;
    let result = on_worker(
        {
            let (store, client) = (store.clone(), client.clone());
            move |tx| async move {
                store
                    .sync_files(&client, &sync_options(), |p| {
                        let _ = tx.send(p);
                    })
                    .await
            }
        },
        async |p| {
            if let library::SyncProgress::Downloading(p) = p {
                let now = Instant::now();
                let downloaded = p.downloaded;
                let next = SyncState::Downloading {
                    done: p.downloaded + p.skipped,
                    total: p.total,
                    bytes: before + p.saved_bytes,
                    songs: songs_before + p.downloaded,
                };
                let activity = meter
                    .get_or_insert_with(|| DownloadMeter::new(now))
                    .sample(now, p);
                if *download_activity.peek() != activity {
                    download_activity.set(activity);
                }
                if *state.peek() != next {
                    state.set(next);
                }
                if downloaded != badges_downloaded && badges_at.elapsed() >= SAVED_BADGES_EVERY {
                    badges_at = now;
                    badges_downloaded = downloaded;
                    sync.refresh_saved(offline.clone()).await;
                }
            }
        },
        Some(stop),
    )
    .await;
    sync.refresh_usage(offline).await;
    match result {
        None => {
            tracing::info!("sync stopped");
            state.set(SyncState::Idle);
        }
        Some(Ok(report)) => {
            tracing::info!(
                downloaded = report.downloaded,
                skipped = report.skipped.len(),
                "files synced"
            );
            skipped.set(report.skipped.first().map(|(song, e)| {
                (
                    report.skipped.len(),
                    format!("{}: {}", song.title, e.describe()),
                )
            }));
            state.set(SyncState::Idle);
        }
        Some(Err(e)) => {
            tracing::warn!("file sync stopped: {e}");
            if e.is_network() {
                server.unreachable.set(true);
            }
            fail(Stopped::from(&e));
        }
    }
}

/// How long after the app starts the first automatic sync waits, so the
/// library shows and playback starts first.
const AUTO_SYNC_AFTER_START: Duration = Duration::from_secs(20);

/// How often an automatic sync runs while the app stays open.
pub const AUTO_SYNC_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// How often [`auto_sync`] looks whether one is due.
const AUTO_SYNC_CHECK: Duration = Duration::from_secs(15);

/// Keeps a started offline library (one with something downloaded) a mirror
/// of the server's: a sync shortly after start, every [`AUTO_SYNC_EVERY`],
/// and whenever the server answers again after being unreachable. Off with
/// `[offline] auto_sync = false`, and in smoke runs. A Sync started by hand
/// counts as the one due; a Refresh only puts it off until it's done.
pub async fn auto_sync(
    client: Client,
    offline: Offline,
    sync: LibrarySync,
    server: Server,
    catalog: Signal<crate::catalog::Catalog>,
) {
    if crate::smoke::dir().is_some() {
        return;
    }
    let Some(store) = offline.0.clone() else {
        return;
    };
    let mut due = Instant::now() + AUTO_SYNC_AFTER_START;
    let mut was_unreachable = false;
    loop {
        tokio::time::sleep(AUTO_SYNC_CHECK).await;
        let unreachable = *server.unreachable.peek();
        if std::mem::replace(&mut was_unreachable, unreachable) && !unreachable {
            due = Instant::now();
        }
        if sync.state.peek().running() {
            // That sync brings the files up to date: the next is due after it.
            due = Instant::now() + AUTO_SYNC_EVERY;
            continue;
        }
        if *server.refreshing.peek() {
            continue;
        }
        if unreachable || Instant::now() < due || !crate::config::offline().auto_sync {
            continue;
        }
        due = Instant::now() + AUTO_SYNC_EVERY;
        let started = {
            let store = store.clone();
            tokio::task::spawn_blocking(move || store.has_downloads()).await
        };
        if !matches!(started, Ok(Ok(true))) {
            continue;
        }
        tracing::info!("automatic sync");
        run_sync(
            client.clone(),
            offline.clone(),
            sync,
            server,
            catalog,
            SyncTrigger::Automatic,
        )
        .await;
    }
}

/// How often a file sync updates which albums show as saved.
const SAVED_BADGES_EVERY: std::time::Duration = std::time::Duration::from_secs(3);

/// How often to check whether an unreachable server is back.
const RECONNECT_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// While the server is unreachable, pings it now and then and clears the
/// Offline state once it answers, then sends the favourites changed meanwhile.
/// (Nothing else is synced: that's Refresh's job.)
pub async fn watch_reconnect(client: Client, mut server: Server) {
    loop {
        tokio::time::sleep(RECONNECT_EVERY).await;
        if !*server.unreachable.peek() || *server.refreshing.peek() {
            continue;
        }
        match client.ping().await {
            Ok(()) => {
                tracing::info!("server reachable again");
                server.unreachable.set(false);
                if let (Some(favourites), Some(offline)) = (
                    try_consume_context::<crate::favourites::Favourites>(),
                    try_consume_context::<Offline>(),
                ) && *favourites.waiting.peek() > 0
                {
                    crate::favourites::send(client.clone(), offline, server, favourites).await;
                }
            }
            Err(e) => tracing::debug!("still offline: {e}"),
        }
    }
}

pub fn use_offline() -> Offline {
    use_context::<Offline>()
}

/// Queue entries for `songs`: downloaded files where there are some, else
/// streams from the server.
pub fn to_tracks(client: &Client, offline: &Offline, songs: &[Song]) -> Vec<Track> {
    let files: Vec<_> = songs.iter().map(|s| local_uri(offline, &s.id)).collect();
    tracks_from(client, songs, &files)
}

/// The song's downloaded file, as a `file://` URI.
pub fn local_uri(offline: &Offline, song_id: &str) -> Option<String> {
    offline.store()?.local_uri(song_id)
}

/// Queue entries for `songs`, given each one's downloaded file (if any).
pub fn tracks_from(client: &Client, songs: &[Song], files: &[Option<String>]) -> Vec<Track> {
    songs
        .iter()
        .zip(files)
        .map(|(s, file)| Track {
            song: s.clone(),
            stream_url: file
                .clone()
                .unwrap_or_else(|| client.stream_url(&s.id).to_string()),
        })
        .collect()
}

/// An album with its songs: the saved copy (kept current by metadata sync),
/// else from the server, saving it. An album the server has added since the
/// last sync, for instance, isn't saved yet.
pub async fn load_album(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
    id: &str,
) -> Result<AlbumWithSongs, subsonic::Error> {
    if let Some(album) = offline.store().and_then(|s| {
        s.album(id)
            .inspect_err(|e| tracing::warn!("saved album: {e}"))
            .ok()
            .flatten()
    }) {
        return Ok(album);
    }
    match client.album(id).await {
        Ok(album) => {
            if let Some(mut server) = server {
                server.unreachable.set(false);
            }
            // As saved: with any favourites changed here and not sent yet.
            let album = match offline.store() {
                Some(store) => match store.save_album(&album).and_then(|()| store.album(id)) {
                    Ok(Some(saved)) => saved,
                    Ok(None) => album,
                    Err(e) => {
                        tracing::warn!("couldn't save album: {e}");
                        album
                    }
                },
                None => album,
            };
            crate::favourites::note_album(&album);
            Ok(album)
        }
        Err(e) => {
            if let Some(mut server) = server
                && e.is_unreachable()
            {
                server.unreachable.set(true);
            }
            Err(e)
        }
    }
}

/// Saved playlists from the offline library, if any.
pub async fn cached_playlists(offline: &Offline) -> Option<Vec<Playlist>> {
    let store = offline.0.clone()?;
    tokio::task::spawn_blocking(move || {
        store
            .playlists()
            .inspect_err(|e| tracing::warn!("saved playlists: {e}"))
            .ok()
    })
    .await
    .ok()
    .flatten()
}

/// Every playlist from the server (saving the listing), falling back to the
/// saved list when the server can't be reached.
pub async fn load_playlists(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
) -> Result<Vec<Playlist>, subsonic::Error> {
    if server.is_some_and(|s| *s.unreachable.peek())
        && let Some(saved) = cached_playlists(offline).await
    {
        return Ok(saved);
    }
    match client.playlists().await {
        Ok(playlists) => {
            if let Some(mut server) = server {
                server.unreachable.set(false);
            }
            if let Some(store) = offline.0.clone() {
                let to_save = playlists.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(e) = store.save_playlists(&to_save) {
                        tracing::warn!("couldn't save playlists: {e}");
                    }
                })
                .await;
            }
            Ok(playlists)
        }
        Err(e) => {
            if e.is_unreachable() {
                if let Some(mut server) = server {
                    server.unreachable.set(true);
                }
                if let Some(saved) = cached_playlists(offline).await {
                    return Ok(saved);
                }
            }
            Err(e)
        }
    }
}

/// A playlist with its tracks: the saved copy (kept current by metadata sync
/// and `load_playlists`), else from the server, saving it.
pub async fn load_playlist(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
    id: &str,
) -> Result<PlaylistWithSongs, subsonic::Error> {
    if let Some(store) = offline.0.clone() {
        let id_owned = id.to_owned();
        let saved = tokio::task::spawn_blocking(move || {
            store
                .playlist(&id_owned)
                .inspect_err(|e| tracing::warn!("saved playlist: {e}"))
                .ok()
                .flatten()
        })
        .await
        .ok()
        .flatten();
        if let Some(playlist) = saved {
            return Ok(playlist);
        }
    }
    match client.playlist(id).await {
        Ok(playlist) => {
            if let Some(mut server) = server {
                server.unreachable.set(false);
            }
            let playlist = match offline.0.clone() {
                Some(store) => {
                    let id_owned = id.to_owned();
                    let fetched = playlist.clone();
                    tokio::task::spawn_blocking(move || {
                        match store
                            .save_playlist(&fetched)
                            .and_then(|()| store.playlist(&id_owned))
                        {
                            Ok(Some(saved)) => saved,
                            Ok(None) => fetched,
                            Err(e) => {
                                tracing::warn!("couldn't save playlist: {e}");
                                fetched
                            }
                        }
                    })
                    .await
                    .unwrap_or(playlist)
                }
                None => playlist,
            };
            Ok(playlist)
        }
        Err(e) => {
            if let Some(mut server) = server
                && e.is_unreachable()
            {
                server.unreachable.set(true);
            }
            Err(e)
        }
    }
}

/// Builds the virtual Favourites playlist from starred songs: from the saved
/// library once metadata is synced (or while offline), else from the server.
pub async fn load_favourites_playlist(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
) -> Result<PlaylistWithSongs, subsonic::Error> {
    let synthesize = |entry: Vec<Song>| {
        let duration = entry.iter().filter_map(|s| s.duration).sum();
        let song_count = entry.len() as u32;
        PlaylistWithSongs {
            playlist: Playlist {
                id: String::new(),
                name: "Favourites".into(),
                song_count,
                duration,
                ..Default::default()
            },
            entry,
        }
    };
    let unreachable = server.is_some_and(|s| *s.unreachable.peek());
    if let Some(store) = offline.0.clone() {
        let local = tokio::task::spawn_blocking(move || {
            if store.metadata_synced() || unreachable {
                store
                    .starred_songs()
                    .inspect_err(|e| tracing::warn!("starred songs: {e}"))
                    .ok()
            } else {
                None
            }
        })
        .await
        .ok()
        .flatten();
        if let Some(songs) = local {
            return Ok(synthesize(songs));
        }
    }
    match client.starred_songs().await {
        Ok(mut songs) => {
            if let Some(mut server) = server {
                server.unreachable.set(false);
            }
            songs.sort_by(|a, b| b.starred.cmp(&a.starred).then_with(|| a.id.cmp(&b.id)));
            Ok(synthesize(songs))
        }
        Err(e) => {
            if e.is_unreachable() {
                if let Some(mut server) = server {
                    server.unreachable.set(true);
                }
                if let Some(store) = offline.0.clone()
                    && let Ok(Ok(songs)) =
                        tokio::task::spawn_blocking(move || store.starred_songs()).await
                {
                    return Ok(synthesize(songs));
                }
            }
            Err(e)
        }
    }
}

/// Loads either the virtual Favourites playlist or a server playlist.
pub async fn load_playlist_by_id(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
    id: &crate::playlists::PlaylistId,
) -> Result<PlaylistWithSongs, subsonic::Error> {
    match id {
        crate::playlists::PlaylistId::Favourites => {
            load_favourites_playlist(client, offline, server).await
        }
        crate::playlists::PlaylistId::Server(id) => {
            load_playlist(client, offline, server, id).await
        }
    }
}

/// Everything shown on an artist page: the artist with their own releases,
/// tracks by other artists they remixed, and albums where they are credited
/// on at least one track.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistPageData {
    pub artist: ArtistWithAlbums,
    pub remixes: Vec<library::RemixedTrack>,
    pub appears_on: Vec<subsonic::Album>,
}

async fn load_artist_extras(
    store: Option<Arc<Store>>,
    id: &str,
) -> (Vec<library::RemixedTrack>, Vec<subsonic::Album>) {
    let Some(store) = store else {
        return (Vec::new(), Vec::new());
    };
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        let remixes = store
            .artist_remixed_tracks(&id)
            .inspect_err(|e| tracing::warn!("artist remixes: {e}"))
            .unwrap_or_default();
        let appears_on = store
            .artist_appearances(&id)
            .inspect_err(|e| tracing::warn!("artist appearances: {e}"))
            .unwrap_or_default();
        (remixes, appears_on)
    })
    .await
    .unwrap_or_default()
}

/// An artist with their albums: the saved copy (kept current by metadata sync),
/// else from the server (saving it), falling back to saved albums or track
/// credits if the server is unreachable or doesn't list the artist.
pub async fn load_artist(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
    id: &str,
) -> Result<ArtistPageData, subsonic::Error> {
    if let Some(store) = offline.0.clone() {
        let id_owned = id.to_owned();
        let saved = tokio::task::spawn_blocking(move || {
            let artist = store
                .artist(&id_owned)
                .inspect_err(|e| tracing::warn!("saved artist: {e}"))
                .ok()
                .flatten()?;
            let remixes = store
                .artist_remixed_tracks(&id_owned)
                .inspect_err(|e| tracing::warn!("artist remixes: {e}"))
                .unwrap_or_default();
            let appears_on = store
                .artist_appearances(&id_owned)
                .inspect_err(|e| tracing::warn!("artist appearances: {e}"))
                .unwrap_or_default();
            Some(ArtistPageData {
                artist,
                remixes,
                appears_on,
            })
        })
        .await
        .ok()
        .flatten();
        if let Some(data) = saved {
            return Ok(data);
        }
    }
    match client.artist(id).await {
        Ok(artist) => {
            if let Some(mut server) = server {
                server.unreachable.set(false);
            }
            let artist = match offline.0.clone() {
                Some(store) => {
                    let id_owned = id.to_owned();
                    let fetched = artist.clone();
                    tokio::task::spawn_blocking(move || {
                        match store
                            .save_artist(&fetched)
                            .and_then(|()| store.artist(&id_owned))
                        {
                            Ok(Some(saved)) => saved,
                            Ok(None) => fetched,
                            Err(e) => {
                                tracing::warn!("couldn't save artist: {e}");
                                fetched
                            }
                        }
                    })
                    .await
                    .unwrap_or(artist)
                }
                None => artist,
            };
            crate::favourites::note_artist(&artist.artist);
            let (remixes, appears_on) = load_artist_extras(offline.0.clone(), id).await;
            Ok(ArtistPageData {
                artist,
                remixes,
                appears_on,
            })
        }
        Err(e) => {
            if let Some(mut server) = server
                && e.is_unreachable()
            {
                server.unreachable.set(true);
            }
            if let Some(store) = offline.0.clone() {
                let id_owned = id.to_owned();
                let fallback = tokio::task::spawn_blocking(move || {
                    let artist = store
                        .artist_from_albums(&id_owned)
                        .inspect_err(|e| tracing::warn!("saved artist fallback: {e}"))
                        .ok()
                        .flatten()?;
                    let remixes = store
                        .artist_remixed_tracks(&id_owned)
                        .inspect_err(|e| tracing::warn!("artist remixes: {e}"))
                        .unwrap_or_default();
                    let appears_on = store
                        .artist_appearances(&id_owned)
                        .inspect_err(|e| tracing::warn!("artist appearances: {e}"))
                        .unwrap_or_default();
                    Some(ArtistPageData {
                        artist,
                        remixes,
                        appears_on,
                    })
                })
                .await
                .ok()
                .flatten();
                if let Some(data) = fallback {
                    return Ok(data);
                }
            }
            Err(e)
        }
    }
}

/// Where the webview loads a cover from: [`use_cover_handler`], which serves
/// it from disk when it can. `album_id` names an album whose cover can stand
/// in (a song's own cover may not be saved, its album's is).
pub fn cover_src(cover_id: &str, size: u32, album_id: Option<&str>) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("id", cover_id)
        .append_pair("size", &size.to_string());
    if let Some(album) = album_id {
        q.append_pair("album", album);
    }
    format!("/cover/?{}", q.finish())
}

/// Serves `/cover/` requests ([`cover_src`]): the saved cover if there is one;
/// else the server's, cached; else, when the server can't be reached, the
/// nearest saved size or the album's cover.
pub fn use_cover_handler(client: Client, offline: Offline, server: Server) {
    dioxus::desktop::use_asset_handler("cover", move |request, responder| {
        let (client, offline) = (client.clone(), offline.clone());
        let query = request.uri().query().unwrap_or_default().to_owned();
        spawn(async move {
            responder.respond(serve_cover(&client, &offline, server, &query).await);
        });
    });
}

type HttpResponse = dioxus::desktop::wry::http::Response<Vec<u8>>;

async fn serve_cover(
    client: &Client,
    offline: &Offline,
    server: Server,
    query: &str,
) -> HttpResponse {
    let (mut id, mut size, mut album) = (None, 300, None);
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*k {
            "id" => id = Some(v.into_owned()),
            "size" => size = v.parse().unwrap_or(size),
            "album" => album = Some(v.into_owned()),
            _ => {}
        }
    }
    let Some(id) = id else {
        return not_found();
    };
    let Some(store) = offline.store() else {
        // No offline library: pass the server's through.
        let url = client.cover_art_url(&id, size);
        return match client.media(url.as_str()).await {
            Ok(resp) => match resp.bytes().await {
                Ok(bytes) => image(bytes.to_vec()),
                Err(_) => not_found(),
            },
            Err(_) => not_found(),
        };
    };
    if let Some((path, fetch_behind)) = from_disk(store, &id, size, album.as_deref()) {
        if fetch_behind
            && !*server.unreachable.peek()
            && let Some(store) = offline.0.clone()
        {
            fetch_cover_later(client.clone(), store, id, size);
        }
        return file(&path).await;
    }
    if !*server.unreachable.peek() {
        match store.fetch_cover(client, &id, size).await {
            Ok(path) => return file(&path).await,
            Err(e) => tracing::debug!(cover = %id, "couldn't fetch the cover: {e}"),
        }
    }
    match cached_cover(store, Some(&id), size, album.as_deref()) {
        Some(path) => file(&path).await,
        None => not_found(),
    }
}

/// What [`serve_cover`] can show at once, without asking the server: the
/// cover saved at `size`, else a saved size that may stand in for it, else
/// the same from the album's cover. A song's own cover (Navidrome's disc
/// covers, `dc-…`) is seldom saved, but its album's is when the album is
/// downloaded, and it's nearly always the same art. With whether to fetch
/// `id` at `size` behind it: when it's a stand-in, or old.
///
/// The album's cover at `size` comes before a smaller one of the song's own:
/// the now playing view's large cover is kept only for the album, and a
/// smaller copy of the song's (the queue's, an earlier version's) would show
/// blurry in its place.
fn from_disk(
    store: &Store,
    id: &str,
    size: u32,
    album: Option<&str>,
) -> Option<(std::path::PathBuf, bool)> {
    // Shown as it is; fetched again behind it once old, in case the server
    // changed the art but kept its id.
    if let Some(path) = store.cover(id, size) {
        let stale = store.cover_is_stale(&path);
        return Some((path, stale));
    }
    let other = album
        .and_then(|album| store.album_cover(album))
        .filter(|other| other != id);
    if let Some(path) = other.as_deref().and_then(|other| store.cover(other, size)) {
        return Some((path, true));
    }
    stand_in(store, id, size).or_else(|| {
        let (path, _) = stand_in(store, &other?, size)?;
        Some((path, true))
    })
}

/// A saved size of the cover `id` that may stand in for it at `size`, which
/// isn't saved; with whether to fetch it at `size` behind it.
fn stand_in(store: &Store, id: &str, size: u32) -> Option<(std::path::PathBuf, bool)> {
    // A synced cover stands in for every smaller size, without asking the
    // server: the nearest one, so the grid isn't given the large one.
    if let Some(path) = library::PINNED_COVER_SIZES
        .into_iter()
        .filter(|&pinned| pinned >= size)
        .find_map(|pinned| store.cover(id, pinned))
    {
        return Some((path, false));
    }
    // A saved size at least half as big shows at once (e.g. the grid's cover on
    // the album page) instead of waiting on the server, which may be busy
    // transcoding for a sync; the size asked for is fetched behind it for next
    // time.
    stand_in_sizes(size)
        .into_iter()
        .find_map(|s| store.cover(id, s))
        .map(|path| (path, true))
}

/// A cached or synced cover, with the album's cover as a fallback.
pub fn cached_cover(
    store: &Store,
    id: Option<&str>,
    size: u32,
    album: Option<&str>,
) -> Option<std::path::PathBuf> {
    nearest_cached_cover(store, id, size, album).map(|(path, _)| path)
}

/// [`cached_cover`], with the size it's saved at: `size` itself counts, so a
/// cover fetched at a size outside [`COVER_SIZES`] is found too. The album's
/// cover is used when it's the bigger of the two and the song's own falls
/// short of `size` (the now playing view's, kept only for the album).
pub fn nearest_cached_cover(
    store: &Store,
    id: Option<&str>,
    size: u32,
    album: Option<&str>,
) -> Option<(std::path::PathBuf, u32)> {
    let sizes: Vec<u32> = COVER_SIZES.iter().copied().chain([size]).collect();
    let own = id.and_then(|id| store.nearest_cover(id, size, &sizes));
    if own.as_ref().is_some_and(|(_, saved)| *saved >= size) {
        return own;
    }
    let albums = album
        .and_then(|album| store.album_cover(album))
        .filter(|other| Some(other.as_str()) != id)
        .and_then(|other| store.nearest_cover(&other, size, &sizes));
    match (own, albums) {
        (Some(own), Some(albums)) if albums.1 <= own.1 => Some(own),
        (own, albums) => albums.or(own),
    }
}

/// Saved sizes that may stand in for `size` while it's fetched: bigger ones,
/// closest first, then smaller ones down to half of it.
fn stand_in_sizes(size: u32) -> Vec<u32> {
    let mut sizes: Vec<u32> = COVER_SIZES
        .iter()
        .copied()
        .chain(library::PINNED_COVER_SIZES)
        .filter(|&s| s != size && s * 2 >= size)
        .collect();
    sizes.sort_unstable_by_key(|&s| (s < size, s.abs_diff(size)));
    sizes.dedup();
    sizes
}

/// Fetches a cover at `size` into the cache in the background, unless it's
/// saved already or the server can't be reached: so it shows at once when
/// it's wanted.
pub fn prefetch_cover(client: &Client, offline: &Offline, server: Server, id: &str, size: u32) {
    let Some(store) = offline.0.clone() else {
        return;
    };
    if *server.unreachable.peek()
        || store
            .cover(id, size)
            .is_some_and(|p| !store.cover_is_stale(&p))
    {
        return;
    }
    fetch_cover_later(client.clone(), store, id.to_owned(), size);
}

/// Fetches a cover into the cache in the background, once at a time per cover
/// and size.
fn fetch_cover_later(client: Client, store: Arc<Store>, id: String, size: u32) {
    static FETCHING: std::sync::Mutex<Vec<(String, u32)>> = std::sync::Mutex::new(Vec::new());
    let key = (id.clone(), size);
    {
        let mut fetching = FETCHING.lock().unwrap_or_else(|p| p.into_inner());
        if fetching.contains(&key) {
            return;
        }
        fetching.push(key.clone());
    }
    tokio::spawn(async move {
        if let Err(e) = store.fetch_cover(&client, &id, size).await {
            tracing::debug!(cover = %id, "couldn't fetch the cover: {e}");
        }
        FETCHING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|k| *k != key);
    });
}

async fn file(path: &std::path::Path) -> HttpResponse {
    match tokio::fs::read(path).await {
        Ok(bytes) => image(bytes),
        Err(e) => {
            tracing::warn!("couldn't read {}: {e}", path.display());
            not_found()
        }
    }
}

/// Covers are saved without an extension; the bytes say what they are.
fn image_type(b: &[u8]) -> &'static str {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if b.starts_with(b"\x89PNG") {
        "image/png"
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        "image/webp"
    } else if b.starts_with(b"GIF8") {
        "image/gif"
    } else {
        "application/octet-stream"
    }
}

fn image(bytes: Vec<u8>) -> HttpResponse {
    dioxus::desktop::wry::http::Response::builder()
        .header("Content-Type", image_type(&bytes))
        .header("Cache-Control", "max-age=3600")
        .body(bytes)
        .expect("valid response")
}

fn not_found() -> HttpResponse {
    dioxus::desktop::wry::http::Response::builder()
        .status(404)
        .body(Vec::new())
        .expect("valid response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_in_flight_bytes_and_recovers_from_a_stall() {
        let start = Instant::now();
        let mut meter = DownloadMeter::new(start);
        let mut progress = library::DownloadProgress {
            total: 15,
            received_bytes: 8000,
            ..Default::default()
        };
        let now = |seconds| start + Duration::from_secs(seconds);
        let activity = meter.sample(now(1), progress.clone());
        assert_eq!(activity.bytes_per_second, 8000);
        assert!(!activity.waiting);
        assert_eq!(activity.eta, None);

        let activity = meter.sample(now(4), progress.clone());
        assert!(activity.waiting);
        assert_eq!(activity.bytes_per_second, 0);

        progress.downloaded = 5;
        progress.skipped = 1;
        progress.received_bytes = 32_000;
        let activity = meter.sample(now(10), progress);
        assert!(!activity.waiting);
        assert_eq!(activity.bytes_per_second, 4000);
        assert_eq!(activity.eta, Some(Duration::from_secs(18)));
    }

    #[test]
    fn eta_counts_down_between_completions_and_smooths_corrections() {
        let start = Instant::now();
        let mut meter = DownloadMeter::new(start);
        let now = |seconds| start + Duration::from_secs(seconds);
        let left = |seconds| Some(Duration::from_secs(seconds));

        assert_eq!(meter.eta(now(9), 4, 96), None);
        assert_eq!(meter.eta(now(10), 5, 95), left(190));
        assert_eq!(meter.eta(now(14), 5, 95), left(186));

        // A slower sample projects 235 seconds. The forecast moves by one
        // fifth of the difference from the previous 185 seconds.
        assert_eq!(meter.eta(now(15), 6, 94), left(195));
        assert_eq!(meter.eta(now(16), 9, 91), left(194));
        assert_eq!(meter.eta(now(20), 10, 90), left(188));
        assert_eq!(meter.eta(now(208), 10, 90), None);
        assert_eq!(meter.eta(now(209), 100, 0), None);
    }

    #[test]
    fn automatic_syncs_leave_room_on_the_disk() {
        let gb = 1_000_000_000;
        assert_eq!(held_for_space(None, 500 * gb), None, "unknown: go ahead");
        assert_eq!(held_for_space(Some(10 * gb), 5 * gb), None);
        assert_eq!(held_for_space(Some(10 * gb), 0), None);
        assert_eq!(
            held_for_space(Some(5 * gb), 5 * gb),
            Some(Held::Space {
                needed: 5 * gb + FREE_SPACE_RESERVE,
                free: 5 * gb
            }),
            "keeps the reserve free"
        );
        assert!(held_for_space(Some(FREE_SPACE_RESERVE / 2), 0).is_some());
    }

    #[test]
    fn automatic_syncs_wait_out_only_passing_failures() {
        let passing = |e: library::Error| Stopped::from(&e).passing;
        assert!(passing(library::Error::Scanning));
        assert!(passing(library::Error::Stalled));
        assert!(passing(library::Error::Incomplete {
            got: 1,
            expected: 2
        }));
        assert!(!passing(library::Error::Io(std::io::Error::other(
            "disk full"
        ))));
    }

    #[test]
    fn cover_urls_round_trip() {
        let src = cover_src("al-1 &x", 300, Some("a/1"));
        assert_eq!(src, "/cover/?id=al-1+%26x&size=300&album=a%2F1");
        let q: Vec<_> = url::form_urlencoded::parse(src.split_once('?').unwrap().1.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(q[0], ("id".into(), "al-1 &x".into()));
        assert_eq!(image_type(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        // The album page's 600 px cover can start as the grid's 300; the
        // grid's 300 never as now playing's 96 (too blurry).
        assert_eq!(stand_in_sizes(600), [1200, 300]);
        assert_eq!(stand_in_sizes(300), [600, 1200]);
        assert_eq!(stand_in_sizes(96), [300, 600, 1200]);
        // Now playing's 1200 can start as the album page's 600, no smaller.
        assert_eq!(stand_in_sizes(1200), [600]);
        assert_eq!(image_type(b"\x89PNG\r\n"), "image/png");
    }

    #[test]
    fn a_songs_unsaved_cover_shows_its_albums_without_the_server() {
        let dir = std::env::temp_dir().join(format!("nytra-offline-cover-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
        let album: subsonic::Album = serde_json::from_value(
            serde_json::json!({"id": "a1", "name": "A", "coverArt": "al-1"}),
        )
        .unwrap();
        store
            .save_album(&subsonic::AlbumWithSongs {
                album,
                song: Vec::new(),
            })
            .unwrap();
        let pinned = dir
            .join("covers")
            .join(format!("al-1-{}", library::PINNED_COVER_SIZE));
        std::fs::write(&pinned, b"x").unwrap();

        // The album page's 600 px, now playing's 1200 (a library synced
        // before that one was kept) and a row's 96, of the song's disc cover.
        for size in [600, 1200, 96] {
            assert_eq!(
                from_disk(&store, "dc-1:1", size, Some("a1")),
                Some((pinned.clone(), true)),
                "{size} px"
            );
        }
        // The media controls' (mpris::use_cover_art), from disk only.
        assert_eq!(
            nearest_cached_cover(&store, Some("dc-1:1"), 1200, Some("a1")),
            Some((pinned.clone(), 600))
        );
        // A size outside the usual ones is looked for too.
        let odd = dir.join("covers").join("al-1-1000");
        std::fs::write(&odd, b"x").unwrap();
        assert_eq!(
            nearest_cached_cover(&store, Some("dc-1:1"), 1000, Some("a1")),
            Some((odd.clone(), 1000))
        );
        std::fs::remove_file(&odd).unwrap();
        // The album's own cover needs nothing fetched behind it.
        assert_eq!(
            from_disk(&store, "al-1", 600, Some("a1")),
            Some((pinned.clone(), false))
        );

        // Once the large cover is kept, now playing shows it, even with a
        // smaller copy of the song's own cached (the queue's row, the bar).
        let large = dir
            .join("covers")
            .join(format!("al-1-{}", library::PINNED_LARGE_COVER_SIZE));
        std::fs::write(&large, b"x").unwrap();
        let own = dir.join("cache/covers").join("dc-9-600");
        std::fs::write(&own, b"x").unwrap();
        assert_eq!(
            from_disk(&store, "dc-9", 1200, Some("a1")),
            Some((large.clone(), true))
        );
        assert_eq!(
            nearest_cached_cover(&store, Some("dc-9"), 1200, Some("a1")),
            Some((large.clone(), 1200))
        );
        assert_eq!(
            from_disk(&store, "al-1", 1200, Some("a1")),
            Some((large, false))
        );
        // The smaller sizes still get the smaller synced cover, not the large.
        for size in [300, 96] {
            assert_eq!(
                from_disk(&store, "al-1", size, Some("a1")),
                Some((pinned.clone(), false)),
                "{size} px"
            );
        }
        // Nothing saved for either: left to the server.
        assert_eq!(from_disk(&store, "dc-2:1", 600, Some("a2")), None);
        assert_eq!(from_disk(&store, "dc-2:1", 600, None), None);
        _ = std::fs::remove_dir_all(&dir);
    }
}
