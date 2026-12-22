//! Adding to the play queue from anywhere: context-menu targets, destinations,
//! and async queue additions.

use std::sync::Arc;

use player::{Command, Place, Track};
use subsonic::Client;

use crate::offline::{load_album, load_playlist_by_id, to_tracks};
use crate::playlists::PlaylistId;
use crate::queues::QueueId;
use crate::state::{Popup, Shared};

/// What a menu adds.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// Tracks already at hand, and what to call them in messages; `from`: the
    /// one track's place in its album or playlist, for "Play from here".
    Tracks {
        tracks: Vec<Track>,
        name: String,
        from: Option<PlayFrom>,
    },
    /// An album, loaded when picked.
    Album { id: String, name: String },
    /// A playlist (or virtual Favourites playlist), loaded when picked.
    Playlist { id: PlaylistId, name: String },
}

/// A track's place in its album or playlist, for "Play from here".
#[derive(Debug, Clone, PartialEq)]
pub enum PlayFrom {
    Album { album: String, index: usize },
    Playlist { playlist: PlaylistId, index: usize },
}

/// Which submenu of the context menu is open, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuSubmenu {
    Queues,
    Playlists,
}

/// An open menu, at window coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub x: f64,
    pub y: f64,
    pub target: Target,
    pub submenu: Option<MenuSubmenu>,
}

/// Where a menu (or a key) adds to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dest {
    /// The queue played, at this place.
    Played(Place),
    /// The end of this (parked) queue.
    Queue(QueueId),
    /// A new queue, not played.
    New,
}

/// Adds `target` to `dest`, saying so (or why not).
pub async fn add(shared: Arc<Shared>, client: Client, target: Target, dest: Dest) {
    let Some(player) = shared.player().cloned() else {
        return;
    };
    let source = match &target {
        Target::Album { id, .. } => Some(format!("album:{id}")),
        Target::Playlist { id, .. } => Some(id.queue_source()),
        Target::Tracks { .. } => None,
    };
    let offline = shared.offline();
    let (tracks, name) = match target {
        Target::Tracks { tracks, name, .. } => (tracks, name),
        Target::Album { id, name } => match load_album(&client, &offline, Some(&shared), &id).await
        {
            _ if !shared.is_session(&client) => return,
            Ok(a) => (to_tracks(&client, &offline, &a.song), name),
            Err(e) => {
                shared.show_popup(Popup::load("Couldn't load this album", &e));
                return;
            }
        },
        Target::Playlist { id, name } => {
            match load_playlist_by_id(&client, &offline, Some(&shared), &id).await {
                _ if !shared.is_session(&client) => return,
                Ok(p) => (to_tracks(&client, &offline, &p.entry), name),
                Err(e) => {
                    shared.show_popup(Popup::load("Couldn't load this playlist", &e));
                    return;
                }
            }
        }
    };
    if tracks.is_empty() {
        return;
    }
    let text = match dest {
        Dest::Played(place) => {
            player.send(Command::Add { tracks, place });
            match place {
                Place::Next => format!("Playing next: {name}"),
                Place::End => format!("Added to queue: {name}"),
            }
        }
        Dest::Queue(id) => {
            let mut added_name = None;
            let active = shared.with_queues(|q| q.active());
            if active == id {
                player.send(Command::Add {
                    tracks,
                    place: Place::End,
                });
                added_name = shared.with_queues(|q| q.get(id).map(|s| s.name.clone()));
            } else {
                let ok = shared.update_queues(|q| q.add_to_parked(id, tracks));
                if ok {
                    added_name = shared.with_queues(|q| q.get(id).map(|s| s.name.clone()));
                }
            }
            let Some(queue) = added_name else {
                return;
            };
            format!("Added to {queue}: {name}")
        }
        Dest::New => {
            let mut q = player::Queue::new(crate::catalog::seed());
            q.add(tracks, Place::End);
            let queue = shared.update_queues(|queues| {
                let id = queues.park_new(&name, source, q);
                queues.get(id).map(|s| s.name.clone()).unwrap_or_default()
            });
            format!("New queue: {queue}")
        }
    };
    crate::queue_store::mark_dirty();
    shared.show_toast(text);
}

/// Adds `target` to the end of the queue played, as the `a` key and the add
/// buttons do.
pub fn enqueue(shared: Arc<Shared>, client: Client, target: Target) {
    crate::runtime::spawn(add(shared, client, target, Dest::Played(Place::End)));
}

/// Plays a track's album or playlist from that track, as double-clicking it does.
pub async fn play_from(shared: Arc<Shared>, client: Client, at: PlayFrom) {
    let offline = shared.offline();
    match at {
        PlayFrom::Album { album, index } => {
            match load_album(&client, &offline, Some(&shared), &album).await {
                _ if !shared.is_session(&client) => {}
                Ok(a) => crate::queues::play(
                    &shared,
                    to_tracks(&client, &offline, &a.song),
                    index,
                    None,
                    &a.album.name,
                    Some(format!("album:{}", a.album.id)),
                ),
                Err(e) => shared.show_popup(Popup::load("Couldn't load this album", &e)),
            }
        }
        PlayFrom::Playlist { playlist, index } => {
            match load_playlist_by_id(&client, &offline, Some(&shared), &playlist).await {
                _ if !shared.is_session(&client) => {}
                Ok(p) => crate::queues::play(
                    &shared,
                    to_tracks(&client, &offline, &p.entry),
                    index,
                    None,
                    &p.playlist.name,
                    Some(playlist.queue_source()),
                ),
                Err(e) => shared.show_popup(Popup::load("Couldn't load this playlist", &e)),
            }
        }
    }
}
