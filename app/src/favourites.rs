//! Favourites: songs and albums starred on the server, shown as hearts.
//!
//! What's starred comes from the offline library (`library::stars`), which
//! keeps it with the albums and songs and holds changes made here until the
//! server has them. A heart changes at once; the change is saved, then sent
//! ([`send`]): straight away, at startup, when the server is back after being
//! unreachable, and before every metadata sync.
//!
//! Without an offline library (it couldn't be opened), changes go straight to
//! the server and are undone if it refuses them, and what's starred is learnt
//! from the albums loaded.

use std::collections::HashSet;
use std::sync::Arc;

use library::{StarKind, Starred};
use subsonic::{AlbumWithSongs, Artist, Client};

use crate::catalog::Catalog;
use crate::state::{Popup, Shared};

pub fn has(starred: &Starred, kind: StarKind, id: &str) -> bool {
    match kind {
        StarKind::Album => starred.albums.contains(id),
        StarKind::Song => starred.songs.contains_key(id),
        StarKind::Artist => starred.artists.contains(id),
    }
}

fn set_starred_entry(
    starred: &mut Starred,
    kind: StarKind,
    id: &str,
    album: Option<&str>,
    on: bool,
) -> bool {
    if has(starred, kind, id) == on {
        return false;
    }
    match (kind, on) {
        (StarKind::Album, true) => {
            starred.albums.insert(id.to_owned());
        }
        (StarKind::Album, false) => {
            starred.albums.remove(id);
        }
        (StarKind::Song, true) => {
            starred
                .songs
                .insert(id.to_owned(), album.unwrap_or_default().to_owned());
        }
        (StarKind::Song, false) => {
            starred.songs.remove(id);
        }
        (StarKind::Artist, true) => {
            starred.artists.insert(id.to_owned());
        }
        (StarKind::Artist, false) => {
            starred.artists.remove(id);
        }
    }
    true
}

/// The albums the Favourites filter shows: those starred, and those with a
/// starred song.
pub fn albums(starred: &Starred) -> HashSet<String> {
    starred
        .albums
        .iter()
        .cloned()
        .chain(starred.songs.values().filter(|a| !a.is_empty()).cloned())
        .collect()
}

/// Reads what's starred again: from the offline library (after a sync, or
/// at startup), or else from the album list.
pub async fn reload(shared: &Arc<Shared>) {
    let offline = shared.offline();
    let Some(store) = offline.0 else {
        if let Catalog::Ready(albums) = shared.catalog() {
            shared.mutate_starred(|all| {
                let next: HashSet<String> = albums
                    .iter()
                    .filter(|a| a.starred.is_some())
                    .map(|a| a.id.clone())
                    .collect();
                if all.albums != next {
                    all.albums = next;
                    true
                } else {
                    false
                }
            });
        }
        return;
    };
    let session_gen = shared.generation();
    let read = tokio::task::spawn_blocking(move || {
        Ok::<_, library::Error>((store.starred()?, store.pending_star_count()?))
    })
    .await;
    if shared.generation() != session_gen {
        return;
    }
    match read {
        Ok(Ok((all, n))) => {
            shared.set_starred(Arc::new(all));
            shared.set_favourites_waiting(n);
        }
        Ok(Err(e)) => tracing::warn!("favourites: {e}"),
        Err(e) => tracing::warn!("favourites: {e}"),
    }
}

/// Without an offline library: takes what's starred on an album just loaded
/// from the server.
pub fn note_album(shared: &Arc<Shared>, album: &AlbumWithSongs) {
    let a = &album.album;
    shared.mutate_starred(|starred| {
        let mut changed =
            set_starred_entry(starred, StarKind::Album, &a.id, None, a.starred.is_some());
        for s in &album.song {
            if set_starred_entry(
                starred,
                StarKind::Song,
                &s.id,
                Some(&a.id),
                s.starred.is_some(),
            ) {
                changed = true;
            }
        }
        changed
    });
}

/// Without an offline library: takes what's starred on an artist just loaded
/// from the server.
pub fn note_artist(shared: &Arc<Shared>, artist: &Artist) {
    shared.mutate_starred(|starred| {
        set_starred_entry(
            starred,
            StarKind::Artist,
            &artist.id,
            None,
            artist.starred.is_some(),
        )
    });
}

/// Stars `id` if it isn't, else unstars it: shown at once, saved, and sent.
/// `album`: a song's album, for the Favourites filter.
pub fn toggle(shared: &Arc<Shared>, kind: StarKind, id: String, album: Option<String>) {
    let Some(client) = shared.client() else {
        return;
    };
    let offline = shared.offline();
    let starred_now = !has(&shared.starred(), kind, &id);
    shared.mutate_starred(|s| set_starred_entry(s, kind, &id, album.as_deref(), starred_now));
    let shared = Arc::clone(shared);
    let session_gen = shared.generation();
    crate::runtime::spawn(async move {
        let undo = |detail: String| {
            if shared.generation() == session_gen {
                shared.mutate_starred(|s| {
                    set_starred_entry(s, kind, &id, album.as_deref(), !starred_now)
                });
                shared.show_popup(Popup {
                    title: "Couldn't change your favourites".into(),
                    detail,
                    playback: false,
                });
            }
        };
        let Some(store) = offline.0.clone() else {
            match client.set_starred(kind, &id, starred_now).await {
                Ok(()) => shared.set_unreachable(false),
                Err(e) => {
                    if e.is_unreachable() {
                        shared.set_unreachable(true);
                    }
                    undo(e.describe());
                }
            }
            return;
        };
        let saved = {
            let id = id.clone();
            tokio::task::spawn_blocking(move || {
                store.set_starred(kind, &id, starred_now)?;
                store.pending_star_count()
            })
            .await
        };
        match saved {
            Ok(Ok(n)) => {
                if shared.generation() == session_gen {
                    shared.set_favourites_waiting(n);
                    send(&shared, client).await;
                }
            }
            Ok(Err(e)) => undo(e.describe()),
            Err(e) => undo(e.to_string()),
        }
    });
}

/// Sends the changes the server hasn't had (see `library::stars`). Records
/// whether it could be reached; what can't be sent waits for the next time.
pub async fn send(shared: &Arc<Shared>, client: Client) {
    let offline = shared.offline();
    let Some(store) = offline.0 else {
        return;
    };
    let session_gen = shared.generation();
    let count = store.clone();
    let result = tokio::spawn(async move { store.send_stars(&client).await }).await;
    if shared.generation() != session_gen {
        return;
    }
    match result {
        Ok(Ok(report)) => {
            if report.sent + report.dropped + report.failed > 0 {
                shared.set_unreachable(false);
            }
        }
        Ok(Err(e)) => {
            tracing::info!("favourites not sent: {e}");
            if matches!(&e, library::Error::Server(e) if e.is_unreachable()) {
                shared.set_unreachable(true);
            }
        }
        Err(e) => tracing::warn!("favourites not sent: {e}"),
    }
    match tokio::task::spawn_blocking(move || count.pending_star_count()).await {
        Ok(Ok(n)) => {
            if shared.generation() == session_gen {
                shared.set_favourites_waiting(n);
            }
        }
        Ok(Err(e)) => tracing::warn!("favourites waiting: {e}"),
        Err(e) => tracing::warn!("favourites waiting: {e}"),
    }
}

/// For the signed-in session: loads what's starred, then sends anything left
/// unsent, plays too.
pub fn start_session(shared: Arc<Shared>, client: Client) {
    shared.set_starred(Arc::default());
    shared.set_favourites_waiting(0);
    let session_gen = shared.generation();
    crate::runtime::spawn(async move {
        reload(&shared).await;
        if shared.generation() == session_gen && shared.favourites_waiting() > 0 {
            send(&shared, client.clone()).await;
        }
        crate::plays::send_waiting(&shared, &client).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_takes_albums_starred_or_with_a_starred_song() {
        let starred = Starred {
            albums: HashSet::from(["a".to_owned()]),
            songs: [("s1", "b"), ("s2", "b"), ("s3", "")]
                .into_iter()
                .map(|(s, a)| (s.to_owned(), a.to_owned()))
                .collect(),
            ..Starred::default()
        };
        assert_eq!(
            albums(&starred),
            HashSet::from(["a".to_owned(), "b".to_owned()])
        );
    }
}
