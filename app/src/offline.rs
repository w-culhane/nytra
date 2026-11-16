//! App side of the offline library (`crates/library`): which account's store is
//! open, whether the server is reachable, album loading that falls back to the
//! store, and album downloads.

use std::collections::HashMap;
use std::sync::Arc;

use dioxus::prelude::*;
use library::Store;
use player::Track;
use subsonic::{AlbumWithSongs, Client, Song};

use crate::{Popup, Popups, show_popup};

/// Bitrate of downloaded Opus files.
pub const OPUS_KBPS: u32 = 128;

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
            dir
        } else {
            let login = client.login();
            let Some(dir) = library::default_dir(&login.server, &login.username) else {
                tracing::warn!("no home directory: offline library disabled");
                return Self(None);
            };
            dir
        };
        match Store::open(&dir) {
            Ok(store) => {
                tracing::info!(dir = %dir.display(), "offline library");
                Self(Some(Arc::new(store)))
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

/// How often to check whether an unreachable server is back.
const RECONNECT_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// While the server is unreachable, pings it now and then; once it answers,
/// refreshes the library, which also clears the Offline state. (Album pages
/// prefer saved copies while offline and so never find out on their own.)
pub async fn watch_reconnect(
    client: Client,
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
            }
            Err(e) => tracing::debug!("still offline: {e}"),
        }
    }
}

/// Albums being downloaded: album id → (songs done, songs total).
#[derive(Clone, Copy)]
pub struct Downloads(pub Signal<HashMap<String, (usize, usize)>>);

pub fn use_offline() -> Offline {
    use_context::<Offline>()
}

/// Queue entries for `songs`: downloaded files where there are some, else
/// streams from the server.
pub fn to_tracks(client: &Client, offline: &Offline, songs: &[Song]) -> Vec<Track> {
    songs
        .iter()
        .map(|s| Track {
            song: s.clone(),
            stream_url: offline
                .store()
                .and_then(|store| store.local_uri(&s.id))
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
