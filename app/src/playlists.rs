//! Playlists: listing, filtering, server mutations, and detail model helpers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use subsonic::{Client, Playlist, PlaylistUpdate, Song};

use crate::offline::Offline;
use crate::queue::{PlayFrom, Target};
use crate::state::{Popup, Shared, dirty};

/// Identifies either the virtual Favourites playlist or a server playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistId {
    Favourites,
    Server(String),
}

impl PlaylistId {
    /// Non-colliding key for playlist identifiers.
    pub fn dom_key(&self) -> String {
        match self {
            Self::Favourites => "favourites".to_owned(),
            Self::Server(id) => format!("id:{id}"),
        }
    }

    pub fn from_dom_key(key: &str) -> Option<Self> {
        if key == "favourites" {
            Some(Self::Favourites)
        } else {
            key.strip_prefix("id:")
                .map(|id| Self::Server(id.to_owned()))
        }
    }

    pub fn queue_source(&self) -> String {
        match self {
            Self::Favourites => "playlist:favourites".to_owned(),
            Self::Server(id) => format!("playlist:{id}"),
        }
    }
}

/// Whether the virtual Favourites playlist matches the playlist search query.
pub fn matches_favourites(query: &str) -> bool {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return true;
    }
    const HAYSTACK: &str = "favourites favorites starred liked";
    words.iter().all(|w| HAYSTACK.contains(w.as_str()))
}

/// Active playlist modal dialog (create, edit metadata, or confirm delete).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistDialog {
    Create {
        song_ids: Vec<String>,
        suggested_name: String,
        open_after: bool,
    },
    Edit {
        id: String,
        name: String,
        comment: String,
        public: bool,
    },
    Delete {
        id: String,
        name: String,
    },
}

/// Whether the signed-in user owns `playlist` (and can edit/delete it).
pub fn can_edit(playlist: &Playlist, username: &str) -> bool {
    playlist
        .owner
        .as_deref()
        .is_none_or(|o| o.is_empty() || o == username)
}

/// Moves the item at `from` to `to` in `entries`. Returns `true` if moved.
pub fn move_entry<T>(entries: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from == to || from >= entries.len() || to >= entries.len() {
        return false;
    }
    let item = entries.remove(from);
    entries.insert(to, item);
    true
}

/// Changes to playlists' tracks, sent one at a time and in the order they were
/// made: each is worked out on the list the ones before it leave.
static EDITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static EDITS_LEFT: AtomicUsize = AtomicUsize::new(0);

/// A turn to change a playlist's tracks, held until dropped.
struct EditTurn(#[allow(dead_code)] tokio::sync::MutexGuard<'static, ()>);

impl EditTurn {
    async fn wait() -> Self {
        EDITS_LEFT.fetch_add(1, Ordering::AcqRel);
        Self(EDITS.lock().await)
    }

    /// Whether no other change waits. While one does, what the server has is
    /// behind what's shown, so there's no point in reading it.
    fn is_last(&self) -> bool {
        EDITS_LEFT.load(Ordering::Acquire) == 1
    }
}

impl Drop for EditTurn {
    fn drop(&mut self) {
        EDITS_LEFT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Refreshes cached playlist data from the server after a mutation and has
/// open views reload.
pub(crate) async fn sync_after_mutation(
    shared: &Arc<Shared>,
    client: &Client,
    offline: &Offline,
    updated_id: Option<&str>,
) {
    if let Some(id) = updated_id
        && let Ok(full) = client.playlist(id).await
        && let Some(store) = offline.0.clone()
    {
        let _ = tokio::task::spawn_blocking(move || store.save_playlist(&full)).await;
    }
    if let Ok(list) = client.playlists().await {
        if let Some(store) = offline.0.clone() {
            let to_save = list.clone();
            let _ = tokio::task::spawn_blocking(move || store.save_playlists(&to_save)).await;
        }
        if shared.is_session(client) {
            shared.set_playlists(Some(list));
        }
    }
    shared.notify(dirty::PLAYLISTS);
}

/// Appends `song_ids` to server playlist `playlist_id` and updates local state.
pub async fn add_songs_to_playlist(
    shared: Arc<Shared>,
    client: Client,
    playlist_id: String,
    playlist_name: String,
    song_ids: Vec<String>,
) {
    if song_ids.is_empty() {
        return;
    }
    let turn = EditTurn::wait().await;
    let offline = shared.offline();
    let update = PlaylistUpdate {
        song_ids_to_add: &song_ids,
        ..Default::default()
    };
    match client.update_playlist(&playlist_id, &update).await {
        Ok(()) => {
            let n = song_ids.len();
            let msg = if n == 1 {
                format!("Added to {playlist_name}")
            } else {
                format!("Added {n} tracks to {playlist_name}")
            };
            shared.show_toast(msg);
            if !turn.is_last() {
                return;
            }
            sync_after_mutation(&shared, &client, &offline, Some(&playlist_id)).await;
        }
        Err(e) => shared.show_popup(Popup::load("Couldn't update playlist", &e)),
    }
}

/// Removes the track at `index` from server playlist `playlist_id`.
pub async fn remove_playlist_song(
    shared: Arc<Shared>,
    client: Client,
    playlist_id: String,
    index: usize,
) {
    let turn = EditTurn::wait().await;
    let offline = shared.offline();
    let indices = [index];
    let update = PlaylistUpdate {
        song_indices_to_remove: &indices,
        ..Default::default()
    };
    match client.update_playlist(&playlist_id, &update).await {
        Ok(()) => {
            shared.show_toast("Removed from playlist");
            if !turn.is_last() {
                return;
            }
            sync_after_mutation(&shared, &client, &offline, Some(&playlist_id)).await;
        }
        Err(e) => {
            shared.show_popup(Popup::load("Couldn't remove track", &e));
            shared.notify(dirty::PLAYLISTS);
        }
    }
}

/// Persists a reordered track list for server playlist `playlist_id`.
pub async fn reorder_playlist_songs(
    shared: Arc<Shared>,
    client: Client,
    playlist_id: String,
    song_ids: Vec<String>,
) {
    let turn = EditTurn::wait().await;
    let offline = shared.offline();
    match client.replace_playlist_songs(&playlist_id, &song_ids).await {
        Ok(_) if !turn.is_last() => {}
        Ok(Some(full)) => {
            if let Some(store) = offline.0.clone() {
                let _ = tokio::task::spawn_blocking(move || store.save_playlist(&full)).await;
            }
            sync_after_mutation(&shared, &client, &offline, None).await;
        }
        Ok(None) => {
            sync_after_mutation(&shared, &client, &offline, Some(&playlist_id)).await;
        }
        Err(e) => {
            shared.show_popup(Popup::load("Couldn't reorder playlist", &e));
            shared.notify(dirty::PLAYLISTS);
        }
    }
}

/// Filters `playlists` by every whitespace-separated word in `query` (matching
/// name, comment, or owner) and sorts them alphabetically by name.
pub fn filter_and_sort<'a>(playlists: &'a [Playlist], query: &str) -> Vec<&'a Playlist> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut list: Vec<&Playlist> = playlists
        .iter()
        .filter(|pl| {
            if words.is_empty() {
                return true;
            }
            let name = pl.name.to_lowercase();
            let comment = pl.comment.as_deref().unwrap_or_default().to_lowercase();
            let owner = pl.owner.as_deref().unwrap_or_default().to_lowercase();
            words
                .iter()
                .all(|w| name.contains(w) || comment.contains(w) || owner.contains(w))
        })
        .collect();
    list.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

pub fn track_target(
    tracks: &[player::Track],
    i: usize,
    song: &Song,
    playlist: &PlaylistId,
) -> Target {
    Target::Tracks {
        tracks: tracks.get(i).cloned().into_iter().collect(),
        name: song.title.clone(),
        from: Some(PlayFrom::Playlist {
            playlist: playlist.clone(),
            index: i,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pl(id: &str, name: &str, comment: Option<&str>, owner: Option<&str>) -> Playlist {
        Playlist {
            id: id.into(),
            name: name.into(),
            comment: comment.map(str::to_owned),
            owner: owner.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn filters_and_sorts_playlists() {
        let list = vec![
            pl("2", "Zebra", Some("ambient"), Some("alice")),
            pl("1", "alpha", Some("dub techno"), Some("bob")),
            pl("3", "Beta", None, Some("alice")),
        ];
        let all: Vec<&str> = filter_and_sort(&list, "")
            .into_iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(all, ["alpha", "Beta", "Zebra"]);

        let matched: Vec<&str> = filter_and_sort(&list, "alice ambient")
            .into_iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(matched, ["Zebra"]);
    }

    #[test]
    fn playlist_id_dom_key_round_trips_without_collision() {
        assert_eq!(
            PlaylistId::from_dom_key(&PlaylistId::Favourites.dom_key()),
            Some(PlaylistId::Favourites)
        );
        // Even a server playlist literally named/id'd "favourites" cannot collide.
        let server = PlaylistId::Server("favourites".into());
        assert_ne!(server.dom_key(), PlaylistId::Favourites.dom_key());
        assert_eq!(PlaylistId::from_dom_key(&server.dom_key()), Some(server));
        assert!(matches_favourites(""));
        assert!(matches_favourites("fav"));
        assert!(matches_favourites("liked"));
        assert!(!matches_favourites("ambient"));
    }

    #[test]
    fn move_entry_and_can_edit() {
        let mut items = vec!["a", "b", "c", "d"];
        assert!(move_entry(&mut items, 0, 2));
        assert_eq!(items, ["b", "c", "a", "d"]);
        assert!(move_entry(&mut items, 3, 1));
        assert_eq!(items, ["b", "d", "c", "a"]);
        assert!(!move_entry(&mut items, 1, 1));
        assert!(!move_entry(&mut items, 9, 0));

        let owned = pl("1", "Mine", None, Some("alice"));
        let other = pl("2", "Theirs", None, Some("bob"));
        let unowned = pl("3", "Legacy", None, None);
        assert!(can_edit(&owned, "alice"));
        assert!(!can_edit(&other, "alice"));
        assert!(can_edit(&unowned, "alice"));
    }
}
