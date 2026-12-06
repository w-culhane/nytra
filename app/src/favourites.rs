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

use dioxus::prelude::*;
use library::{StarKind, Starred};
use subsonic::{AlbumWithSongs, Artist, Client};

use crate::catalog::Catalog;
use crate::icons::{Icon, Svg};
use crate::offline::{Background, Offline, Server};
use crate::{Popup, Popups, show_popup};

/// Provided by the app (for the menus), filled by the signed-in shell
/// ([`use_favourites`]).
#[derive(Clone, Copy)]
pub struct Favourites {
    pub starred: Signal<Arc<Starred>>,
    /// Changes the server hasn't had yet.
    pub waiting: Signal<usize>,
}

impl Favourites {
    pub fn new() -> Self {
        Self {
            starred: Signal::new(Arc::default()),
            waiting: Signal::new(0),
        }
    }

    /// Whether `id` is starred (read, so the caller follows changes).
    pub fn has(&self, kind: StarKind, id: &str) -> bool {
        contains(&self.starred.read(), kind, id)
    }

    /// Shows `id` starred or not, at once.
    fn show(mut self, kind: StarKind, id: &str, album: Option<&str>, starred: bool) {
        if contains(&self.starred.peek(), kind, id) == starred {
            return;
        }
        let mut all = self.starred.write();
        let all = Arc::make_mut(&mut all);
        match (kind, starred) {
            (StarKind::Album, true) => {
                all.albums.insert(id.to_owned());
            }
            (StarKind::Album, false) => {
                all.albums.remove(id);
            }
            (StarKind::Song, true) => {
                all.songs
                    .insert(id.to_owned(), album.unwrap_or_default().to_owned());
            }
            (StarKind::Song, false) => {
                all.songs.remove(id);
            }
            (StarKind::Artist, true) => {
                all.artists.insert(id.to_owned());
            }
            (StarKind::Artist, false) => {
                all.artists.remove(id);
            }
        }
    }
}

fn contains(starred: &Starred, kind: StarKind, id: &str) -> bool {
    match kind {
        StarKind::Album => starred.albums.contains(id),
        StarKind::Song => starred.songs.contains_key(id),
        StarKind::Artist => starred.artists.contains(id),
    }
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
pub async fn reload(favourites: Favourites, offline: Offline) {
    let Favourites {
        mut starred,
        mut waiting,
    } = favourites;
    let Some(store) = offline.0 else {
        if let Some(Catalog::Ready(albums)) =
            try_consume_context::<Signal<Catalog>>().map(|c| c.peek().clone())
        {
            let mut all = (**starred.peek()).clone();
            all.albums = albums
                .iter()
                .filter(|a| a.starred.is_some())
                .map(|a| a.id.clone())
                .collect();
            starred.set(Arc::new(all));
        }
        return;
    };
    let read = tokio::task::spawn_blocking(move || {
        Ok::<_, library::Error>((store.starred()?, store.pending_star_count()?))
    })
    .await;
    match read {
        Ok(Ok((all, n))) => {
            if **starred.peek() != all {
                starred.set(Arc::new(all));
            }
            waiting.set(n);
        }
        Ok(Err(e)) => tracing::warn!("favourites: {e}"),
        Err(e) => tracing::warn!("favourites: {e}"),
    }
}

/// Without an offline library: takes what's starred on an album just loaded
/// from the server.
pub fn note_album(album: &AlbumWithSongs) {
    let Some(favourites) = try_consume_context::<Favourites>() else {
        return;
    };
    let a = &album.album;
    favourites.show(StarKind::Album, &a.id, None, a.starred.is_some());
    for s in &album.song {
        favourites.show(StarKind::Song, &s.id, Some(&a.id), s.starred.is_some());
    }
}

/// Without an offline library: takes what's starred on an artist just loaded
/// from the server.
pub fn note_artist(artist: &Artist) {
    let Some(favourites) = try_consume_context::<Favourites>() else {
        return;
    };
    favourites.show(StarKind::Artist, &artist.id, None, artist.starred.is_some());
}

/// Stars `id` if it isn't, else unstars it: shown at once, saved, and sent.
/// `album`: a song's album, for the Favourites filter.
pub fn toggle(kind: StarKind, id: String, album: Option<String>) {
    let favourites = consume_context::<Favourites>();
    let Some(client) = consume_context::<crate::Session>().peek().clone() else {
        return;
    };
    let offline = consume_context::<Offline>();
    let mut server = consume_context::<Server>();
    let popups = consume_context::<Popups>();
    let starred = !contains(&favourites.starred.peek(), kind, &id);
    favourites.show(kind, &id, album.as_deref(), starred);
    let shown = (id.clone(), album);
    let undo = move |detail: String| {
        favourites.show(kind, &shown.0, shown.1.as_deref(), !starred);
        show_popup(
            popups,
            Popup {
                title: "Couldn't change your favourites".into(),
                detail,
                playback: false,
            },
        );
    };
    consume_context::<Background>().spawn(async move {
        let Some(store) = offline.0.clone() else {
            match client.set_starred(kind, &id, starred).await {
                Ok(()) => server.unreachable.set(false),
                Err(e) => {
                    if e.is_unreachable() {
                        server.unreachable.set(true);
                    }
                    undo(e.describe());
                }
            }
            return;
        };
        let saved = {
            let id = id.clone();
            tokio::task::spawn_blocking(move || {
                store.set_starred(kind, &id, starred)?;
                store.pending_star_count()
            })
            .await
        };
        match saved {
            Ok(Ok(n)) => {
                let mut waiting = favourites.waiting;
                waiting.set(n);
                send(client, offline, server, favourites).await;
            }
            Ok(Err(e)) => undo(e.describe()),
            Err(e) => undo(e.to_string()),
        }
    });
}

/// Sends the changes the server hasn't had (see `library::stars`). Records
/// whether it could be reached; what can't be sent waits for the next time.
pub async fn send(client: Client, offline: Offline, server: Server, favourites: Favourites) {
    let Some(store) = offline.0 else {
        return;
    };
    let count = store.clone();
    // On a worker: it outlives the page that asked for it.
    let result = tokio::spawn(async move { store.send_stars(&client).await }).await;
    let mut unreachable = server.unreachable;
    match result {
        Ok(Ok(report)) => {
            if report.sent + report.dropped + report.failed > 0 {
                unreachable.set(false);
            }
        }
        Ok(Err(e)) => {
            tracing::info!("favourites not sent: {e}");
            if matches!(&e, library::Error::Server(e) if e.is_unreachable()) {
                unreachable.set(true);
            }
        }
        Err(e) => tracing::warn!("favourites not sent: {e}"),
    }
    let mut waiting = favourites.waiting;
    match tokio::task::spawn_blocking(move || count.pending_star_count()).await {
        Ok(Ok(n)) => waiting.set(n),
        Ok(Err(e)) => tracing::warn!("favourites waiting: {e}"),
        Err(e) => tracing::warn!("favourites waiting: {e}"),
    }
}

/// For the signed-in shell: what's starred, then anything left unsent last time.
pub fn use_favourites(client: Client, offline: Offline, server: Server) {
    let favourites = use_context::<Favourites>();
    use_hook(move || {
        // Nothing from an account signed out of.
        let (mut starred, mut waiting) = (favourites.starred, favourites.waiting);
        starred.set(Arc::default());
        waiting.set(0);
        spawn(async move {
            reload(favourites, offline.clone()).await;
            if *favourites.waiting.peek() > 0 {
                send(client, offline, server, favourites).await;
            }
        })
    });
}

/// What a heart is for, in its tooltip.
fn title(on: bool) -> &'static str {
    if on {
        "Remove from favourites"
    } else {
        "Add to favourites"
    }
}

/// A heart that stars or unstars `id`: filled while it's starred.
#[component]
pub fn FavouriteButton(
    kind: StarKind,
    id: String,
    /// A song's album.
    #[props(default)]
    album: Option<String>,
    #[props(default)] class: String,
) -> Element {
    let favourites = use_context::<Favourites>();
    let on = favourites.has(kind, &id);
    let title = title(on);
    rsx! {
        button { class: "favourite {class}", class: if on { "starred" },
            title, aria_label: title, aria_pressed: "{on}",
            // Not a double-click on a track row (which plays it).
            ondoubleclick: |e| e.stop_propagation(),
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                toggle(kind, id.clone(), album.clone());
            },
            Svg { icon: Icon::Heart }
        }
    }
}

/// Marks an album card starred.
#[component]
pub fn FavouriteBadge() -> Element {
    rsx! {
        span { class: "favourite-badge", title: "In your favourites",
            role: "img", aria_label: "In your favourites",
            Svg { icon: Icon::Heart }
        }
    }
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
