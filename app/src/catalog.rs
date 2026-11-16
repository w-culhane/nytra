//! The whole album library, from the offline library (or the server when
//! nothing is saved yet), sorted and searched locally — instant, like soltra's
//! library.

use std::cmp::Reverse;
use std::sync::Arc;

use dioxus::prelude::*;
use subsonic::{Album, AlbumListType, Client};

use crate::offline::{LibrarySync, Offline, Server};
use crate::{Form, Popup, Popups, Session, show_popup};

#[derive(Debug, Clone, PartialEq)]
pub enum Catalog {
    /// `total` is known after the first request.
    Loading {
        done: usize,
        total: Option<usize>,
    },
    Ready(Arc<Vec<Album>>),
    Failed,
}

/// At startup: shows the saved library at once. Only when metadata has never
/// been fully synced (first launch, new account, or a library saved before
/// metadata sync existed) does it also run a metadata sync; otherwise nothing
/// contacts the server until Refresh.
pub async fn load(client: Client, mut catalog: Signal<Catalog>, popups: Popups) {
    if let Some(store) = try_consume_context::<Offline>().and_then(|o| o.0) {
        let saved = tokio::task::spawn_blocking(move || {
            store
                .albums()
                .map(|albums| (albums, store.metadata_synced()))
        })
        .await;
        match saved {
            Ok(Ok((albums, synced))) => {
                if !albums.is_empty() {
                    catalog.set(Catalog::Ready(Arc::new(albums)));
                }
                if synced {
                    return;
                }
            }
            Ok(Err(e)) => tracing::warn!("saved library: {e}"),
            Err(e) => tracing::warn!("saved library: {e}"),
        }
    }
    refresh(client, catalog, popups).await;
}

/// Refresh: a metadata sync (see `library::sync`), which updates the saved
/// albums and songs and the library shown. If the server can't be reached,
/// what's shown stays and the toolbar says Offline. Without an offline
/// library, just the album list is fetched.
pub async fn refresh(client: Client, mut catalog: Signal<Catalog>, popups: Popups) {
    let store = try_consume_context::<Offline>().and_then(|o| o.0);
    let Some(mut server) = try_consume_context::<Server>() else {
        return;
    };
    if *server.refreshing.peek()
        || try_consume_context::<LibrarySync>().is_some_and(|s| s.state.peek().running())
    {
        return;
    }
    server.refreshing.set(true);
    let showing = matches!(*catalog.peek(), Catalog::Ready(_));
    if !showing {
        catalog.set(Catalog::Loading {
            done: 0,
            total: None,
        });
    }
    let result = match (store, try_consume_context::<LibrarySync>()) {
        (Some(store), Some(sync)) => {
            let stop = sync.begin();
            match crate::offline::sync_metadata(&client, store, server, catalog, sync, Some(stop))
                .await
            {
                Some(result) => result.map(drop),
                None => {
                    tracing::info!("refresh stopped");
                    if !matches!(*catalog.peek(), Catalog::Ready(_)) {
                        catalog.set(Catalog::Failed);
                    }
                    Ok(())
                }
            }
        }
        _ => fetch_albums(&client, catalog, showing).await,
    };
    server.refreshing.set(false);
    // The songs known changed, and with them Settings' estimate.
    if let (Some(sync), Some(offline)) = (
        try_consume_context::<LibrarySync>(),
        try_consume_context::<Offline>(),
    ) {
        spawn(sync.refresh_usage(offline));
    }
    let Err(e) = result else {
        return;
    };
    let server_error = match &e {
        library::Error::Server(e) => Some(e),
        _ => None,
    };
    if let Some(e) = server_error.filter(|e| e.is_auth()) {
        // A saved login that stopped working (e.g. the password changed).
        let contexts = (
            try_consume_context::<Session>(),
            try_consume_context::<Form>(),
            try_consume_context::<player::PlayerHandle>(),
        );
        if let (Some(session), Some(form), Some(player)) = contexts {
            let note = format!("{} Sign in again.", e.describe());
            crate::sign_out(session, form, player, Some(note)).await;
        }
        return;
    }
    let popup = |title: &str| Popup {
        title: title.to_owned(),
        detail: e.describe(),
        playback: false,
    };
    if showing && server_error.is_some_and(|e| e.is_unreachable()) {
        // Offline with a saved library: keep showing it (the toolbar says offline).
        tracing::info!("server unreachable, showing the saved library: {e}");
    } else if matches!(*catalog.peek(), Catalog::Ready(_)) {
        show_popup(popups, popup("Couldn't refresh the library"));
    } else {
        catalog.set(Catalog::Failed);
        show_popup(popups, popup("Couldn't load the library"));
    }
}

/// The album list alone, with progress, for when there's no offline library.
async fn fetch_albums(
    client: &Client,
    mut catalog: Signal<Catalog>,
    showing: bool,
) -> library::Result<()> {
    let mut progress = move |done, total| {
        if !showing {
            catalog.set(Catalog::Loading { done, total });
        }
    };
    let total = client.album_count().await?;
    progress(0, Some(total));
    let albums = client
        .all_albums(|done| progress(done, Some(total.max(done))))
        .await?;
    catalog.set(Catalog::Ready(Arc::new(albums)));
    Ok(())
}

/// Indices into `albums` in display order: those matching every word of `query`
/// (in name or artist), sorted by `sort`. `seed` fixes the Random order.
pub fn arrange(albums: &[Album], sort: AlbumListType, query: &str, seed: u64) -> Vec<usize> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut shown: Vec<usize> = (0..albums.len())
        .filter(|&i| {
            if terms.is_empty() {
                return true;
            }
            let a = &albums[i];
            let hay = format!("{} {}", a.name, a.artist.as_deref().unwrap_or("")).to_lowercase();
            terms.iter().all(|t| hay.contains(t.as_str()))
        })
        .collect();

    let name = |a: &Album| a.sort_name.as_deref().unwrap_or(&a.name).to_lowercase();
    match sort {
        AlbumListType::AlphabeticalByArtist => shown.sort_by_cached_key(|&i| {
            let a = &albums[i];
            (
                a.artist.as_deref().unwrap_or("").to_lowercase(),
                a.year,
                name(a),
            )
        }),
        // ISO 8601 timestamps sort chronologically as text; never-played last.
        AlbumListType::Newest => shown.sort_by_cached_key(|&i| Reverse(albums[i].created.clone())),
        AlbumListType::Recent => shown.sort_by_cached_key(|&i| Reverse(albums[i].played.clone())),
        AlbumListType::Frequent => {
            shown.sort_by_cached_key(|&i| (Reverse(albums[i].play_count), name(&albums[i])))
        }
        AlbumListType::Random => shuffle(&mut shown, seed),
        _ => shown.sort_by_cached_key(|&i| name(&albums[i])),
    }
    shown
}

/// Fisher–Yates with a seeded xorshift: the same seed gives the same order.
pub fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut s = seed | 1;
    for i in (1..v.len()).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        v.swap(i, (s % (i as u64 + 1)) as usize);
    }
}

/// A fresh seed for Random order or shuffled playback.
pub fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(name: &str, artist: &str, created: &str, plays: u64) -> Album {
        serde_json::from_value(serde_json::json!({
            "id": name, "name": name, "artist": artist, "created": created, "playCount": plays,
        }))
        .unwrap()
    }

    #[test]
    fn sorts_and_searches_locally() {
        let albums = vec![
            album("beta", "Zed", "2024-01-01T00:00:00Z", 5),
            album("Alpha", "Polish Ambassador", "2025-01-01T00:00:00Z", 1),
            album("gamma", "Abe", "2023-01-01T00:00:00Z", 9),
        ];
        let names = |idx: Vec<usize>| {
            idx.iter()
                .map(|&i| albums[i].name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(arrange(&albums, AlbumListType::AlphabeticalByName, "", 1)),
            ["Alpha", "beta", "gamma"]
        );
        assert_eq!(
            names(arrange(&albums, AlbumListType::AlphabeticalByArtist, "", 1)),
            ["gamma", "Alpha", "beta"]
        );
        assert_eq!(
            names(arrange(&albums, AlbumListType::Newest, "", 1)),
            ["Alpha", "beta", "gamma"]
        );
        assert_eq!(
            names(arrange(&albums, AlbumListType::Frequent, "", 1)),
            ["gamma", "beta", "Alpha"]
        );
        // Every word must match, in name or artist, ignoring case.
        assert_eq!(
            names(arrange(
                &albums,
                AlbumListType::AlphabeticalByName,
                "polish al",
                1
            )),
            ["Alpha"]
        );
        assert!(arrange(&albums, AlbumListType::AlphabeticalByName, "nothing", 1).is_empty());
        // Random is stable for a seed.
        let r = arrange(&albums, AlbumListType::Random, "", 42);
        assert_eq!(r, arrange(&albums, AlbumListType::Random, "", 42));
    }
}
