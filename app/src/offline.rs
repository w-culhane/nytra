//! App side of the offline library (`crates/library`): which account's store is
//! open, whether the server is reachable, album loading that falls back to the
//! store, syncing the whole library, album downloads, and cover art served
//! from disk.

use std::collections::HashMap;
use std::sync::Arc;

use dioxus::prelude::*;
use library::Store;
use player::Track;
use subsonic::{AlbumWithSongs, Client, Song};

use crate::{Popup, Popups, show_popup};

/// Bitrate of downloaded Opus files.
pub const OPUS_KBPS: u32 = 128;

/// The sizes the app shows covers at (album page, grid, now playing).
pub const COVER_SIZES: [u32; 3] = [600, 300, 96];

/// Covers of albums that aren't downloaded are cached up to this size
/// (about 10,000 at grid size); the oldest go first.
const COVER_CACHE_MAX: u64 = 300 * 1024 * 1024;

/// The signed-in account's offline library (for smoke runs, a fresh one in
/// their output directory). `None` if it couldn't be opened; everything still
/// works online then.
#[derive(Clone)]
pub struct Offline(pub Option<Arc<Store>>);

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
                return Self(None);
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
                Self(Some(store))
            }
            Err(e) => {
                tracing::warn!("offline library unavailable: {e}");
                Self(None)
            }
        }
    }

    pub fn store(&self) -> Option<&Store> {
        self.0.as_deref()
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

/// How often to sync while the app is open (once syncing has been started).
const SYNC_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// What the library sync is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncState {
    Idle,
    /// Listing the server's library (songs so far).
    Listing(usize),
    Downloading {
        done: usize,
        total: usize,
        bytes: u64,
    },
    /// The last sync stopped early, and why (for Settings).
    Failed(String),
}

impl SyncState {
    pub fn running(&self) -> bool {
        matches!(self, Self::Listing(_) | Self::Downloading { .. })
    }
}

/// The library sync's state, and the offline library's size for Settings.
#[derive(Clone, Copy)]
pub struct LibrarySync {
    pub state: Signal<SyncState>,
    /// `None` until first measured.
    pub usage: Signal<Option<library::Usage>>,
    /// Songs the last sync couldn't download: how many, and the first reason.
    pub skipped: Signal<Option<(usize, String)>>,
}

impl LibrarySync {
    pub fn new() -> Self {
        Self {
            state: Signal::new(SyncState::Idle),
            usage: Signal::new(None),
            skipped: Signal::new(None),
        }
    }

    /// Measures the offline library again (off the UI thread).
    pub async fn refresh_usage(mut self, offline: Offline) {
        let Some(store) = offline.0.clone() else {
            return;
        };
        match tokio::task::spawn_blocking(move || store.usage(OPUS_KBPS)).await {
            Ok(Ok(usage)) => self.usage.set(Some(usage)),
            Ok(Err(e)) => tracing::warn!("offline library size: {e}"),
            Err(e) => tracing::warn!("offline library size: {e}"),
        }
    }
}

fn sync_options() -> library::SyncOptions {
    library::SyncOptions {
        kbps: OPUS_KBPS,
        // Smoke runs check the mechanism; a whole library is far too big.
        limit: crate::smoke::dir().map(|_| 3),
        parallel: 2,
    }
}

/// Aborts a Tokio task when dropped, e.g. with the UI task that awaits it.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Syncs the whole library (see `library::sync`), if syncing has been started:
/// `manual` (Sync now in Settings) starts it. Does nothing while a sync runs.
/// The sync itself runs on a Tokio worker and stops if this task is dropped
/// (e.g. on sign-out).
pub async fn run_sync(
    client: Client,
    offline: Offline,
    sync: LibrarySync,
    server: Server,
    catalog: Signal<crate::catalog::Catalog>,
    manual: bool,
) {
    let LibrarySync {
        mut state,
        mut skipped,
        ..
    } = sync;
    let Some(store) = offline.0.clone() else {
        return;
    };
    if state.peek().running() {
        return;
    }
    if manual {
        if let Err(e) = store.set_sync_enabled(true) {
            state.set(SyncState::Failed(e.describe()));
            return;
        }
    } else if !store.sync_enabled() {
        return;
    }
    state.set(SyncState::Listing(0));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn({
        let (store, client) = (store.clone(), client.clone());
        async move {
            store
                .sync(&client, &sync_options(), |p| {
                    let _ = tx.send(p);
                })
                .await
        }
    });
    let _abort = AbortOnDrop(task.abort_handle());
    let mut measured = 0;
    while let Some(p) = rx.recv().await {
        match p {
            library::SyncProgress::Listing { songs } => state.set(SyncState::Listing(songs)),
            library::SyncProgress::Downloading { done, total, bytes } => {
                state.set(SyncState::Downloading { done, total, bytes });
                // Now and then, so Settings shows the size growing.
                if done >= measured + 20 {
                    measured = done;
                    spawn(sync.refresh_usage(offline.clone()));
                }
            }
        }
    }
    let result = match task.await {
        Ok(result) => result,
        Err(e) => {
            state.set(SyncState::Failed(format!(
                "The sync stopped unexpectedly ({e})."
            )));
            return;
        }
    };
    match result {
        Ok(report) => {
            tracing::info!(
                changes = ?report.changes,
                downloaded = report.downloaded,
                skipped = report.skipped.len(),
                "library synced"
            );
            let mut unreachable = server.unreachable;
            unreachable.set(false);
            let mut catalog = catalog;
            catalog.set(crate::catalog::Catalog::Ready(Arc::new(report.albums)));
            skipped.set(report.skipped.first().map(|(song, e)| {
                (
                    report.skipped.len(),
                    format!("{}: {}", song.title, e.describe()),
                )
            }));
            state.set(SyncState::Idle);
        }
        Err(e) => {
            tracing::warn!("sync stopped: {e}");
            if let library::Error::Server(e) = &e
                && e.is_unreachable()
            {
                let mut unreachable = server.unreachable;
                unreachable.set(true);
            }
            state.set(SyncState::Failed(e.describe()));
        }
    }
    if let Some(downloaded) = try_consume_context::<Downloaded>() {
        downloaded.refresh(&offline);
    }
    sync.refresh_usage(offline).await;
}

/// Syncs at startup and then every few hours, once syncing has been started.
pub async fn sync_periodically(
    client: Client,
    offline: Offline,
    sync_state: LibrarySync,
    server: Server,
    catalog: Signal<crate::catalog::Catalog>,
) {
    loop {
        run_sync(
            client.clone(),
            offline.clone(),
            sync_state,
            server,
            catalog,
            false,
        )
        .await;
        tokio::time::sleep(SYNC_EVERY).await;
    }
}

/// How often to check whether an unreachable server is back.
const RECONNECT_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// While the server is unreachable, pings it now and then; once it answers,
/// refreshes the library, which also clears the Offline state. (Album pages
/// prefer saved copies while offline and so never find out on their own.)
pub async fn watch_reconnect(
    client: Client,
    offline: Offline,
    sync: LibrarySync,
    server: Server,
    catalog: Signal<crate::catalog::Catalog>,
    popups: Popups,
) {
    loop {
        tokio::time::sleep(RECONNECT_EVERY).await;
        if !*server.unreachable.peek() || *server.refreshing.peek() {
            continue;
        }
        match client.ping().await {
            Ok(()) => {
                tracing::info!("server reachable again");
                crate::catalog::load(client.clone(), catalog, popups).await;
                // Carry on with a sync the outage stopped.
                spawn(run_sync(
                    client.clone(),
                    offline.clone(),
                    sync,
                    server,
                    catalog,
                    false,
                ));
            }
            Err(e) => tracing::debug!("still offline: {e}"),
        }
    }
}

/// Albums being downloaded: album id → (songs done, songs total).
#[derive(Clone, Copy)]
pub struct Downloads(pub Signal<HashMap<String, (usize, usize)>>);

/// Albums with downloaded songs: album id → (songs downloaded, songs).
/// Refreshed by [`Downloaded::refresh`] whenever downloads change.
#[derive(Clone, Copy)]
pub struct Downloaded(pub Signal<Arc<HashMap<String, (usize, usize)>>>);

impl Downloaded {
    pub fn refresh(mut self, offline: &Offline) {
        let Some(store) = offline.store() else {
            return;
        };
        match store.download_counts() {
            Ok(counts) => self.0.set(Arc::new(counts)),
            Err(e) => tracing::warn!("downloaded albums: {e}"),
        }
    }

    /// Whether every song of the album is downloaded.
    pub fn complete(counts: &HashMap<String, (usize, usize)>, album_id: &str) -> bool {
        counts
            .get(album_id)
            .is_some_and(|&(done, total)| done == total)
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

/// An album with its songs: from the server (saving it for offline use), or
/// the saved copy when the server can't be reached. While the server is known
/// to be unreachable the saved copy comes first, so pages open without waiting
/// for a connection to time out.
pub async fn load_album(
    client: &Client,
    offline: &Offline,
    server: Option<Server>,
    id: &str,
) -> Result<AlbumWithSongs, subsonic::Error> {
    let saved = || {
        offline
            .store()
            .and_then(|s| {
                s.album(id)
                    .inspect_err(|e| tracing::warn!("saved album: {e}"))
                    .ok()
            })
            .flatten()
    };
    if let Some(server) = server
        && *server.unreachable.peek()
        && let Some(album) = saved()
    {
        return Ok(album);
    }
    match client.album(id).await {
        Ok(album) => {
            if let Some(mut server) = server {
                server.unreachable.set(false);
            }
            if let Some(store) = offline.store()
                && let Err(e) = store.save_album(&album)
            {
                tracing::warn!("couldn't save album: {e}");
            }
            Ok(album)
        }
        Err(e) if e.is_unreachable() => {
            if let Some(mut server) = server {
                server.unreachable.set(true);
            }
            saved().ok_or(e)
        }
        Err(e) => Err(e),
    }
}

/// Downloads every song of the album that isn't downloaded yet, reporting
/// progress in `downloads`.
pub async fn download(
    client: Client,
    offline: Offline,
    Downloads(mut downloads): Downloads,
    downloaded: Downloaded,
    popups: Popups,
    album: AlbumWithSongs,
) {
    let Some(store) = offline.0.clone() else {
        return;
    };
    let id = album.album.id.clone();
    if downloads.peek().contains_key(&id) {
        return;
    }
    downloads.write().insert(id.clone(), (0, album.song.len()));
    // Fresh song list first, so the files match what the server has now.
    let album = match client.album(&id).await {
        Ok(fresh) => fresh,
        Err(e) if e.is_unreachable() => {
            downloads.write().remove(&id);
            show_popup(popups, Popup::load("Couldn't download this album", &e));
            return;
        }
        Err(_) => album,
    };
    let result = store
        .download_album(&client, &album, OPUS_KBPS, |done, total| {
            downloads.write().insert(id.clone(), (done, total));
        })
        .await;
    downloaded.refresh(&offline);
    downloads.write().remove(&id);
    let name = &album.album.name;
    match result {
        Ok(skipped) if skipped.is_empty() => {}
        Ok(skipped) => {
            let (song, e) = &skipped[0];
            let detail = if skipped.len() == 1 {
                format!("{}: {}", song.title, e.describe())
            } else {
                format!(
                    "{} of {} songs, including {}: {} The rest are downloaded.",
                    skipped.len(),
                    album.song.len(),
                    song.title,
                    e.describe()
                )
            };
            show_popup(
                popups,
                Popup {
                    title: format!("Couldn't download all of {name}"),
                    detail,
                    playback: false,
                },
            );
        }
        Err(e) => {
            tracing::error!(album = %name, "download failed: {e}");
            show_popup(
                popups,
                Popup {
                    title: format!("Couldn't download {name}"),
                    detail: e.describe(),
                    playback: false,
                },
            );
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
    if let Some(path) = store.cover(&id, size) {
        return file(&path).await;
    }
    if !*server.unreachable.peek() {
        match store.fetch_cover(client, &id, size).await {
            Ok(path) => return file(&path).await,
            Err(e) => tracing::debug!(cover = %id, "couldn't fetch the cover: {e}"),
        }
    }
    let stand_in = store.nearest_cover(&id, size, &COVER_SIZES).or_else(|| {
        let other = store.album_cover(album.as_deref()?)?;
        (other != id).then(|| store.nearest_cover(&other, size, &COVER_SIZES))?
    });
    match stand_in {
        Some(path) => file(&path).await,
        None => not_found(),
    }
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
    fn cover_urls_round_trip() {
        let src = cover_src("al-1 &x", 300, Some("a/1"));
        assert_eq!(src, "/cover/?id=al-1+%26x&size=300&album=a%2F1");
        let q: Vec<_> = url::form_urlencoded::parse(src.split_once('?').unwrap().1.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(q[0], ("id".into(), "al-1 &x".into()));
        assert_eq!(image_type(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(image_type(b"\x89PNG\r\n"), "image/png");
    }
}
