//! The whole album library, loaded once (with progress) and then sorted and
//! searched locally — instant, like soltra's library.

use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

use dioxus::prelude::*;
use subsonic::{Album, AlbumListType, Client};

use crate::offline::{Offline, Server};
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

/// (Re)loads the library into `catalog`. The saved copy (offline library) is
/// shown at once if there is one, and the server's list replaces it when it
/// arrives; without a saved copy, progress is shown as pages arrive. If the
/// server can't be reached, the saved copy stays and the toolbar says so.
pub async fn load(client: Client, mut catalog: Signal<Catalog>, popups: Popups) {
    let offline = try_consume_context::<Offline>();
    let store = offline.as_ref().and_then(|o| o.0.clone());
    let server = try_consume_context::<Server>();
    if let Some(mut server) = server {
        if *server.refreshing.peek() {
            return;
        }
        server.refreshing.set(true);
    }

    let mut showing = matches!(*catalog.peek(), Catalog::Ready(_));
    if !showing && let Some(store) = store.clone() {
        match tokio::task::spawn_blocking(move || store.albums()).await {
            Ok(Ok(saved)) if !saved.is_empty() => {
                catalog.set(Catalog::Ready(Arc::new(saved)));
                showing = true;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!("saved library: {e}"),
            Err(e) => tracing::warn!("saved library: {e}"),
        }
    }
    let mut progress = move |done, total| {
        if !showing {
            catalog.set(Catalog::Loading { done, total });
        }
    };
    progress(0, None);

    let result = async {
        let total = client.album_count().await?;
        progress(0, Some(total));
        let albums = client
            .all_albums(|done| progress(done, Some(total.max(done))))
            .await?;
        if crate::smoke::dir().is_some() {
            // Smoke runs only: libraries that load instantly would otherwise
            // leave nothing of the loading screen to capture.
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        Ok::<_, subsonic::Error>(albums)
    }
    .await;
    if let Some(mut server) = server {
        server.refreshing.set(false);
        if let Err(e) = &result {
            server.unreachable.set(e.is_unreachable());
        } else {
            server.unreachable.set(false);
        }
    }
    match result {
        Ok(albums) => {
            let albums = Arc::new(albums);
            catalog.set(Catalog::Ready(albums.clone()));
            if let Some(store) = store {
                match tokio::task::spawn_blocking(move || store.replace_albums(&albums)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => tracing::warn!("couldn't save the library: {e}"),
                    Err(e) => tracing::warn!("couldn't save the library: {e}"),
                }
            }
        }
        Err(e) if e.is_auth() => {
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
        }
        // Offline with a saved library: keep showing it (the toolbar says offline).
        Err(e) if showing && e.is_unreachable() => {
            tracing::info!("server unreachable, showing the saved library: {e}");
        }
        Err(e) if showing => {
            show_popup(popups, Popup::load("Couldn't refresh the library", &e));
        }
        Err(e) => {
            catalog.set(Catalog::Failed);
            show_popup(popups, Popup::load("Couldn't load the library", &e));
        }
    }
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
