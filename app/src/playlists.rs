//! Playlists: listing, filtering, and detail view.

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use subsonic::{Client, Playlist, PlaylistUpdate, Song, StarKind};

use crate::album;
use crate::artist;
use crate::favourites::{FavouriteButton, Favourites};
use crate::icons::{Icon, Svg};
use crate::offline::{
    self, LibrarySync, Offline, Server, cached_playlists, load_playlist_by_id, load_playlists,
    tracks_from, use_offline,
};
use crate::queue::{PlayFrom, Target, Toasts, use_menus};
use crate::views::{ArtistCredits, Cover, LoadFailed, SavedBadge, play_playlist};
use crate::widgets::SearchField;
use crate::{
    NavHistory, NowPlaying, Popup, Popups, Session, View, fmt_duration, navigate, show_popup,
    use_client,
};

/// Identifies either the virtual Favourites playlist or a server playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistId {
    Favourites,
    Server(String),
}

impl PlaylistId {
    /// Non-colliding key for DOM attributes (`data-playlist`) and Dioxus keys.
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

/// Search query on the Playlists page, kept in context so it survives visiting a playlist.
#[derive(Clone, Copy)]
pub struct PlaylistQuery(pub Signal<String>);

/// Most recently loaded playlist list, shared so returning to Playlists is instant
/// and keyboard commands can resolve a playlist's name.
#[derive(Clone, Copy)]
pub struct PlaylistCache(pub Signal<Option<Vec<Playlist>>>);

/// Bumped whenever a playlist is created, edited, deleted, or reordered so
/// open playlist views stay in sync.
#[derive(Clone, Copy)]
pub struct PlaylistRevision(pub Signal<u64>);

impl PlaylistRevision {
    pub fn bump(mut self) {
        let next = self.0.peek().wrapping_add(1);
        self.0.set(next);
    }
}

/// Active playlist modal dialog (create, edit metadata, or confirm delete).
#[derive(Debug, Clone, PartialEq)]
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

#[derive(Clone, Copy)]
pub struct PlaylistDialogs(pub Signal<Option<PlaylistDialog>>);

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

/// Refreshes cached playlist data from the server after a mutation and bumps
/// `revision` so open views reload.
async fn sync_after_mutation(
    client: &Client,
    offline: &Offline,
    mut cache: PlaylistCache,
    revision: PlaylistRevision,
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
        cache.0.set(Some(list));
    }
    revision.bump();
}

/// Appends `song_ids` to server playlist `playlist_id` and updates local state.
pub async fn add_songs_to_playlist(
    client: Client,
    popups: Popups,
    toasts: Toasts,
    playlist_id: String,
    playlist_name: String,
    song_ids: Vec<String>,
) {
    if song_ids.is_empty() {
        return;
    }
    let offline = try_consume_context::<Offline>().unwrap_or_default();
    let cache = try_consume_context::<PlaylistCache>();
    let revision = try_consume_context::<PlaylistRevision>();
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
            toasts.show(msg);
            if let (Some(cache), Some(revision)) = (cache, revision) {
                sync_after_mutation(&client, &offline, cache, revision, Some(&playlist_id)).await;
            }
        }
        Err(e) => show_popup(popups, Popup::load("Couldn't update playlist", &e)),
    }
}

/// Removes the track at `index` from server playlist `playlist_id`.
pub async fn remove_playlist_song(
    client: Client,
    popups: Popups,
    toasts: Toasts,
    playlist_id: String,
    index: usize,
) {
    let offline = try_consume_context::<Offline>().unwrap_or_default();
    let cache = try_consume_context::<PlaylistCache>();
    let revision = try_consume_context::<PlaylistRevision>();
    let indices = [index];
    let update = PlaylistUpdate {
        song_indices_to_remove: &indices,
        ..Default::default()
    };
    match client.update_playlist(&playlist_id, &update).await {
        Ok(()) => {
            toasts.show("Removed from playlist".into());
            if let (Some(cache), Some(revision)) = (cache, revision) {
                sync_after_mutation(&client, &offline, cache, revision, Some(&playlist_id)).await;
            }
        }
        Err(e) => {
            show_popup(popups, Popup::load("Couldn't remove track", &e));
            if let Some(revision) = revision {
                revision.bump();
            }
        }
    }
}

/// Persists a reordered track list for server playlist `playlist_id`.
pub async fn reorder_playlist_songs(
    client: Client,
    popups: Popups,
    playlist_id: String,
    song_ids: Vec<String>,
) {
    let offline = try_consume_context::<Offline>().unwrap_or_default();
    let cache = try_consume_context::<PlaylistCache>();
    let revision = try_consume_context::<PlaylistRevision>();
    match client.replace_playlist_songs(&playlist_id, &song_ids).await {
        Ok(Some(full)) => {
            if let Some(store) = offline.0.clone() {
                let _ = tokio::task::spawn_blocking(move || store.save_playlist(&full)).await;
            }
            if let (Some(cache), Some(revision)) = (cache, revision) {
                sync_after_mutation(&client, &offline, cache, revision, None).await;
            }
        }
        Ok(None) => {
            if let (Some(cache), Some(revision)) = (cache, revision) {
                sync_after_mutation(&client, &offline, cache, revision, Some(&playlist_id)).await;
            }
        }
        Err(e) => {
            show_popup(popups, Popup::load("Couldn't reorder playlist", &e));
            if let Some(revision) = revision {
                revision.bump();
            }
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

/// Toolbar search field and "New playlist" button shown when viewing Playlists.
#[component]
pub fn PlaylistTools() -> Element {
    let PlaylistQuery(mut query) = use_context();
    let PlaylistDialogs(mut dialog) = use_context();
    let server = use_context::<Server>();
    let offline_now = (server.unreachable)();
    rsx! {
        div { class: "library-tools",
            SearchField {
                value: query(),
                placeholder: "Search playlists…",
                on_input: move |q| query.set(q),
            }
            button {
                class: "new-playlist-btn",
                disabled: offline_now,
                title: if offline_now { "Unavailable while offline" } else { "New playlist" },
                onclick: move |_| {
                    dialog.set(Some(PlaylistDialog::Create {
                        song_ids: Vec::new(),
                        suggested_name: String::new(),
                        open_after: true,
                    }));
                },
                Svg { icon: Icon::Plus }
                "New playlist"
            }
        }
    }
}

/// Top-level playlists grid.
#[component]
pub fn PlaylistsView() -> Element {
    let client = use_client();
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let popups = use_context::<Popups>();
    let menus = use_menus();
    let offline = use_offline();
    let server = use_context::<Server>();
    let PlaylistQuery(query) = use_context();
    let PlaylistCache(mut cache) = use_context();
    let mut hovered = use_signal(|| None::<String>);
    let mut focused = use_signal(|| None::<String>);

    let mut loaded = use_resource({
        let (client, offline) = (client.clone(), offline.clone());
        move || {
            // Re-run whenever a library refresh finishes.
            let _ = (server.refreshing)();
            let (client, offline) = (client.clone(), offline.clone());
            async move {
                if cache.peek().is_none()
                    && let Some(saved) = cached_playlists(&offline).await
                    && !saved.is_empty()
                {
                    cache.set(Some(saved));
                }
                match load_playlists(&client, &offline, Some(server)).await {
                    Ok(list) => {
                        cache.set(Some(list.clone()));
                        Ok(list)
                    }
                    Err(e) => Err(e),
                }
            }
        }
    });

    use_effect(move || {
        if let Some(Err(e)) = &*loaded.read()
            && cache.peek().is_none()
        {
            show_popup(popups, Popup::load("Couldn't load playlists", e));
        }
    });

    let cached = cache();
    let loaded_read = loaded.read();
    let playlists = match (&cached, &*loaded_read) {
        (Some(list), _) => list.as_slice(),
        (None, Some(Ok(list))) => list.as_slice(),
        (None, Some(Err(_))) => {
            return rsx! { LoadFailed { what: "playlists", on_retry: move |_| loaded.restart() } };
        }
        (None, None) => {
            return rsx! { div { class: "page-loading muted", "Loading playlists…" } };
        }
    };

    let q = query();
    let show_favourites = matches_favourites(&q);
    let visible = filter_and_sort(playlists, &q);
    if !show_favourites && visible.is_empty() {
        return rsx! {
            div { class: "empty muted", "No playlists match “{q}”." }
        };
    }

    let fav_count = use_context::<Favourites>().starred.read().songs.len();
    let fav_key = PlaylistId::Favourites.dom_key();
    let fav_overlays =
        hovered.read().as_ref() == Some(&fav_key) || focused.read().as_ref() == Some(&fav_key);
    let fav_target = Target::Playlist {
        id: PlaylistId::Favourites,
        name: "Favourites".into(),
    };
    let fav_byline = if fav_count == 1 {
        "1 track".to_owned()
    } else {
        format!("{fav_count} tracks")
    };

    let me = client.login().username.clone();
    let offline_now = (server.unreachable)();

    rsx! {
        div { class: "playlists-page",
            div { class: "artist-grid playlist-grid", class: if offline_now { "offline" },
                if show_favourites {
                    div {
                        key: "{fav_key}",
                        class: "card playlist-card favourites-card",
                        tabindex: "-1",
                        "data-playlist": "{fav_key}",
                        "data-index": "0",
                        onmouseenter: {
                            let fav_key = fav_key.clone();
                            move |_| hovered.set(Some(fav_key.clone()))
                        },
                        onmouseleave: {
                            let fav_key = fav_key.clone();
                            move |_| {
                                if hovered.peek().as_ref() == Some(&fav_key) {
                                    hovered.set(None);
                                }
                            }
                        },
                        onfocusin: {
                            let fav_key = fav_key.clone();
                            move |_| focused.set(Some(fav_key.clone()))
                        },
                        onfocusout: {
                            let fav_key = fav_key.clone();
                            move |_| {
                                if focused.peek().as_ref() == Some(&fav_key) {
                                    focused.set(None);
                                }
                            }
                        },
                        onclick: move |_| navigate(view, history, View::Playlist(PlaylistId::Favourites)),
                        oncontextmenu: {
                            let fav_target = fav_target.clone();
                            move |e: MouseEvent| menus.open(&e, fav_target.clone())
                        },
                        div { class: "art",
                            div { class: "cover favourites-cover",
                                Svg { icon: Icon::Heart }
                            }
                            if fav_overlays && fav_count > 0 {
                                button { class: "play-overlay", title: "Play",
                                    onclick: {
                                        let client = client.clone();
                                        move |e: MouseEvent| {
                                            e.stop_propagation();
                                            spawn(play_playlist(
                                                client.clone(),
                                                popups,
                                                PlaylistId::Favourites,
                                                false,
                                            ));
                                        }
                                    },
                                    Svg { icon: Icon::Play }
                                }
                                button { class: "enqueue-overlay", title: "Add to queue",
                                    onclick: {
                                        let (client, fav_target) = (client.clone(), fav_target.clone());
                                        move |e: MouseEvent| {
                                            e.stop_propagation();
                                            crate::queue::enqueue(client.clone(), fav_target.clone());
                                        }
                                    },
                                    Svg { icon: Icon::AddToQueue }
                                }
                            }
                        }
                        div { class: "caption",
                            div { class: "title", title: "Favourites", "Favourites" }
                            div { class: "muted byline",
                                span { class: "card-meta", "{fav_byline}" }
                            }
                        }
                    }
                }
                for (idx, pl) in visible.into_iter().enumerate() {
                    {
                        let pl_id = PlaylistId::Server(pl.id.clone());
                        let dom_key = pl_id.dom_key();
                        let name = pl.name.clone();
                        let cover = pl.cover_art.clone();
                        let target = Target::Playlist {
                            id: pl_id.clone(),
                            name: name.clone(),
                        };
                        let overlays = hovered.read().as_ref() == Some(&dom_key)
                            || focused.read().as_ref() == Some(&dom_key);
                        let card_index = idx + usize::from(show_favourites);
                        let tracks_label = if pl.song_count == 1 {
                            "1 track".to_owned()
                        } else {
                            format!("{} tracks", pl.song_count)
                        };
                        let byline = match pl.owner.as_deref().filter(|o| !o.is_empty() && *o != me) {
                            Some(owner) => format!("{tracks_label} · {owner}"),
                            None if pl.duration > 0 => {
                                format!("{tracks_label} · {}", album::length(pl.duration, pl.song_count))
                            }
                            None => tracks_label,
                        };
                        rsx! {
                            div {
                                key: "{dom_key}",
                                class: "card playlist-card",
                                tabindex: "-1",
                                "data-playlist": "{dom_key}",
                                "data-index": "{card_index}",
                                onmouseenter: {
                                    let dom_key = dom_key.clone();
                                    move |_| hovered.set(Some(dom_key.clone()))
                                },
                                onmouseleave: {
                                    let dom_key = dom_key.clone();
                                    move |_| {
                                        if hovered.peek().as_ref() == Some(&dom_key) {
                                            hovered.set(None);
                                        }
                                    }
                                },
                                onfocusin: {
                                    let dom_key = dom_key.clone();
                                    move |_| focused.set(Some(dom_key.clone()))
                                },
                                onfocusout: {
                                    let dom_key = dom_key.clone();
                                    move |_| {
                                        if focused.peek().as_ref() == Some(&dom_key) {
                                            focused.set(None);
                                        }
                                    }
                                },
                                onclick: {
                                    let pl_id = pl_id.clone();
                                    move |_| navigate(view, history, View::Playlist(pl_id.clone()))
                                },
                                oncontextmenu: {
                                    let target = target.clone();
                                    move |e: MouseEvent| menus.open(&e, target.clone())
                                },
                                div { class: "art",
                                    Cover { cover, lazy: false }
                                    if overlays {
                                        button { class: "play-overlay", title: "Play",
                                            onclick: {
                                                let (client, pl_id) = (client.clone(), pl_id.clone());
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    spawn(play_playlist(client.clone(), popups, pl_id.clone(), false));
                                                }
                                            },
                                            Svg { icon: Icon::Play }
                                        }
                                        button { class: "enqueue-overlay", title: "Add to queue",
                                            onclick: {
                                                let (client, target) = (client.clone(), target.clone());
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    crate::queue::enqueue(client.clone(), target.clone());
                                                }
                                            },
                                            Svg { icon: Icon::AddToQueue }
                                        }
                                    }
                                }
                                div { class: "caption",
                                    div { class: "title", title: "{name}", "{name}" }
                                    div { class: "muted byline",
                                        span { class: "card-meta", "{byline}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A track row held down for drag-reordering in an editable playlist.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PlaylistDrag {
    from: usize,
    to: usize,
    moved: bool,
}

/// Fixed row height (px) for the virtualized playlist track list (matches main.css).
const PLAYLIST_ROW_H: usize = 44;
/// Initial visible window before the scroll listener reports the exact viewport.
const INITIAL_WINDOW: (usize, usize) = (0, 60);

/// Listens for scroll/resize on `.playlist-tracks-pane` and reports `(first, end)`
/// row indices whenever the visible window moves by a step.
async fn listen_playlist_window(mut window: Signal<(usize, usize)>) {
    let mut eval = dioxus::document::eval(
        r#"
        const ROW_H = 44, OVERSCAN = 18, STEP = 6;
        let sent = null, el = null, ro = null;
        const report = () => {
            if (!el) return;
            const topRow = Math.floor(el.scrollTop / ROW_H);
            const vis = Math.max(10, Math.ceil(el.clientHeight / ROW_H));
            const first = Math.max(0, Math.floor(topRow / STEP) * STEP - OVERSCAN);
            const end = Math.ceil((topRow + vis + OVERSCAN) / STEP) * STEP;
            if (!sent || sent[0] !== first || sent[1] !== end) {
                sent = [first, end];
                dioxus.send(sent);
            }
        };
        const attach = () => {
            const next = document.querySelector('.playlist-tracks-pane');
            if (next === el) return;
            if (el) el.removeEventListener('scroll', report);
            if (ro) ro.disconnect();
            el = next;
            if (el) {
                el.addEventListener('scroll', report, { passive: true });
                ro = new ResizeObserver(report);
                ro.observe(el);
                report();
            }
        };
        const mo = new MutationObserver(attach);
        mo.observe(document.documentElement, { subtree: true, childList: true });
        attach();
        await new Promise(() => {});
        "#,
    );
    while let Ok(w) = eval.recv::<(usize, usize)>().await {
        if *window.peek() != w {
            window.set(w);
        }
    }
}

/// Detail page for a single playlist (or the virtual Favourites playlist):
/// cover & metadata on the left, virtualized track list on the right.
#[component]
pub fn PlaylistDetail(id: PlaylistId) -> Element {
    let client = use_client();
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let now_playing = use_context::<Signal<NowPlaying>>();
    // Memoize the playing song id so Loading/Playing/Paused transitions don't re-render rows.
    let playing_id = use_memo(move || now_playing.read().track.as_ref().map(|t| t.song.id.clone()));
    let menus = use_menus();
    let popups = use_context::<Popups>();
    let toasts = use_context::<Toasts>();
    let offline = use_offline();
    let server = use_context::<Server>();
    let sync = use_context::<LibrarySync>();
    let favourites = use_context::<Favourites>();
    let revision = use_context::<PlaylistRevision>();
    let PlaylistDialogs(mut dialogs) = use_context();
    let is_favourites = id == PlaylistId::Favourites;
    let mut drag = use_signal(|| None::<PlaylistDrag>);
    let mut optimistic = use_signal(|| None::<Vec<Song>>);
    let window = use_signal(|| INITIAL_WINDOW);
    use_hook(|| spawn(listen_playlist_window(window)));

    let mut loaded = use_resource({
        let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
        move || {
            let _ = (revision.0)();
            // Live-update Favourites whenever a song is starred or unstarred.
            if id == PlaylistId::Favourites {
                let _ = (favourites.starred)();
            }
            let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
            async move { load_playlist_by_id(&client, &offline, Some(server), &id).await }
        }
    });

    use_effect(move || {
        let _ = loaded.read();
        optimistic.set(None);
    });

    use_effect(move || {
        if let Some(Err(e)) = &*loaded.read() {
            show_popup(popups, Popup::load("Couldn't load this playlist", e));
        }
    });

    let local_uris = use_resource({
        let offline = offline.clone();
        move || {
            let _ = (sync.saved)();
            let store = offline.0.clone();
            async move {
                let store = store?;
                tokio::task::spawn_blocking(move || store.local_uris().ok())
                    .await
                    .ok()
                    .flatten()
                    .map(std::sync::Arc::new)
            }
        }
    });

    let binding = loaded.read();
    let p = match &*binding {
        None => return rsx! { div { class: "page-loading muted", "Loading playlist…" } },
        Some(Err(_)) => {
            return rsx! { LoadFailed { what: "this playlist", on_retry: move |_| loaded.restart() } };
        }
        Some(Ok(p)) => p,
    };

    let opt_entries = optimistic();
    let entries: &[Song] = opt_entries.as_deref().unwrap_or(&p.entry);
    let uri_binding = local_uris.read();
    let uri_map = uri_binding.as_ref().and_then(|u| u.as_ref());
    let files: Vec<Option<String>> = entries
        .iter()
        .map(|s| uri_map.and_then(|m| m.get(&s.id).cloned()))
        .collect();
    let tracks = std::sync::Arc::new(tracks_from(&client, entries, &files));
    let playing_now = playing_id();
    let offline_now = (server.unreachable)();
    let editable = !is_favourites && can_edit(&p.playlist, &client.login().username);
    let can_mutate = editable && !offline_now;
    let server_id = match &id {
        PlaylistId::Server(s) => Some(s.clone()),
        PlaylistId::Favourites => None,
    };
    let play_ctx =
        std::sync::Arc::new((tracks.clone(), p.playlist.name.clone(), id.queue_source()));
    let play_from = {
        let play_ctx = play_ctx.clone();
        move |start: usize| {
            let (tracks, name, source) = &*play_ctx;
            crate::queues::play((**tracks).clone(), start, None, name, Some(source.clone()));
        }
    };
    let play = {
        let play_ctx = play_ctx.clone();
        move |shuffle: bool| {
            let play_ctx = play_ctx.clone();
            move |_| {
                let (tracks, name, source) = &*play_ctx;
                if tracks.is_empty() {
                    return;
                }
                let start = if shuffle {
                    (crate::catalog::seed() % tracks.len().max(1) as u64) as usize
                } else {
                    0
                };
                crate::queues::play(
                    (**tracks).clone(),
                    start,
                    Some(shuffle),
                    name,
                    Some(source.clone()),
                );
            }
        }
    };

    let n = entries.len() as u32;
    let total_dur: u32 = entries.iter().filter_map(|s| s.duration).sum();
    let mut facts = Vec::new();
    if let Some(owner) = p
        .playlist
        .owner
        .as_deref()
        .filter(|o| !o.is_empty() && *o != client.login().username)
    {
        facts.push(format!("By {owner}"));
    }
    facts.push(format!(
        "{n} {} · {}",
        if n == 1 { "track" } else { "tracks" },
        album::length(total_dur, n),
    ));
    let comment = p
        .playlist
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);

    let dragging = drag().filter(|d| d.moved);
    let current_entries = std::sync::Arc::new(entries.to_vec());
    let drop_drag = {
        let (client, server_id, current_entries) =
            (client.clone(), server_id.clone(), current_entries.clone());
        move |_| {
            let active = *drag.peek();
            if let Some(d) = active {
                if d.moved
                    && d.from != d.to
                    && let Some(pl_id) = server_id.clone()
                {
                    let mut reordered = (*current_entries).clone();
                    if move_entry(&mut reordered, d.from, d.to) {
                        let song_ids: Vec<String> =
                            reordered.iter().map(|s| s.id.clone()).collect();
                        optimistic.set(Some(reordered));
                        spawn(reorder_playlist_songs(
                            client.clone(),
                            popups,
                            pl_id,
                            song_ids,
                        ));
                    }
                }
                drag.set(None);
            }
        }
    };

    rsx! {
        div { class: "album-page playlist-page",
            if let Some(cover) = &p.playlist.cover_art {
                div { key: "{cover}", class: "album-backdrop",
                    "data-wash": offline::cover_src(cover, 300, None),
                }
            }
            div { class: "album-side",
                if is_favourites {
                    div { class: "cover favourites-cover",
                        Svg { icon: Icon::Heart }
                    }
                } else {
                    Cover { cover: p.playlist.cover_art.clone(), size: 600, placeholder: 300 }
                }
                div { class: "album-info",
                    div { class: "album-heading",
                        div { class: "album-kicker",
                            span { class: "release-type playlist", "Playlist" }
                            if p.playlist.public {
                                span { "Public" }
                            }
                        }
                        h1 { "{p.playlist.name}" }
                    }
                    if let Some(comment) = comment {
                        p { class: "playlist-comment muted", "{comment}" }
                    }
                    div { class: "album-facts muted",
                        for line in facts {
                            div { "{line}" }
                        }
                    }
                    div { class: "actions playlist-actions",
                        button {
                            class: "primary play-album",
                            disabled: tracks.is_empty(),
                            onclick: play(false),
                            Svg { icon: Icon::Play }
                            "Play"
                        }
                        button {
                            class: "shuffle-album",
                            disabled: tracks.is_empty(),
                            onclick: play(true),
                            Svg { icon: Icon::Shuffle }
                            "Shuffle"
                        }
                        button {
                            class: "enqueue-album",
                            disabled: tracks.is_empty(),
                            onclick: {
                                let (client, id, name) = (
                                    client.clone(),
                                    id.clone(),
                                    p.playlist.name.clone(),
                                );
                                move |_| {
                                    crate::queue::enqueue(
                                        client.clone(),
                                        Target::Playlist {
                                            id: id.clone(),
                                            name: name.clone(),
                                        },
                                    );
                                }
                            },
                            Svg { icon: Icon::AddToQueue }
                            "Add to queue"
                        }
                        if editable {
                            div { class: "playlist-manage",
                                button {
                                    class: "edit-playlist",
                                    disabled: offline_now,
                                    title: if offline_now { "Unavailable while offline" } else { "Edit playlist" },
                                    onclick: {
                                        let pl = p.playlist.clone();
                                        move |_| {
                                            dialogs.set(Some(PlaylistDialog::Edit {
                                                id: pl.id.clone(),
                                                name: pl.name.clone(),
                                                comment: pl.comment.clone().unwrap_or_default(),
                                                public: pl.public,
                                            }));
                                        }
                                    },
                                    Svg { icon: Icon::Pencil }
                                    "Edit"
                                }
                                button {
                                    class: "delete-playlist danger",
                                    disabled: offline_now,
                                    title: if offline_now { "Unavailable while offline" } else { "Delete playlist" },
                                    onclick: {
                                        let pl = p.playlist.clone();
                                        move |_| {
                                            dialogs.set(Some(PlaylistDialog::Delete {
                                                id: pl.id.clone(),
                                                name: pl.name.clone(),
                                            }));
                                        }
                                    },
                                    Svg { icon: Icon::Trash }
                                    "Delete"
                                }
                            }
                        }
                    }
                }
            }
            section {
                class: "panel album-tracks playlist-tracks-pane",
                class: if dragging.is_some() { "dragging" },
                onmouseup: drop_drag,
                onmouseleave: move |_| {
                    if drag.peek().is_some() {
                        drag.set(None);
                    }
                },
                if entries.is_empty() {
                    div { class: "empty muted",
                        if is_favourites {
                            "No favourite songs yet. Star a song to add it here."
                        } else {
                            "This playlist is empty."
                        }
                    }
                } else {
                    {
                        let (win_first, win_end) = window();
                        let total = entries.len();
                        let first = win_first.min(total);
                        let end = win_end.min(total);
                        let pad_top = first * PLAYLIST_ROW_H;
                        let pad_bot = (total - end) * PLAYLIST_ROW_H;
                        rsx! {
                            ol {
                                class: "tracks playlist-list",
                                class: if offline_now { "offline" },
                                class: if can_mutate { "editable" },
                                style: "padding-top: {pad_top}px; padding-bottom: {pad_bot}px;",
                                for i in first..end {
                                    {
                                        let s = &entries[i];
                                        let is_saved = files.get(i).is_some_and(Option::is_some);
                                        let unavailable = offline_now && !is_saved;
                                        let is_playing = playing_now.as_deref() == Some(s.id.as_str());
                                        let target = one_playlist_track(&tracks, i, s, &id);
                                        let (title_parts, extra_remixer) = artist::title_with_remixers(s);
                                        let album_id = s.album_id.clone();
                                        let album_name = s.album.clone().unwrap_or_default();
                                        let row_drag_class = match dragging {
                                            Some(d) if d.from == i => "dragged",
                                            Some(d) if d.to == i && d.to < d.from => "drop-above",
                                            Some(d) if d.to == i && d.to > d.from => "drop-below",
                                            _ => "",
                                        };
                                        rsx! {
                                            li {
                                                key: "{i}-{s.id}",
                                                class: "playlist-row {row_drag_class}",
                                                class: if is_playing { "playing" },
                                                class: if unavailable { "unavailable" },
                                                tabindex: "-1",
                                                "data-track": "{i}",
                                                title: if unavailable { "Not synced yet: can't play while offline" },
                                                onmousedown: move |e: MouseEvent| {
                                                    if can_mutate && e.trigger_button() == Some(MouseButton::Primary) {
                                                        drag.set(Some(PlaylistDrag { from: i, to: i, moved: false }));
                                                    }
                                                },
                                                onmouseenter: move |_| {
                                                    if let Some(mut d) = drag() {
                                                        d.to = i;
                                                        d.moved |= d.to != d.from;
                                                        drag.set(Some(d));
                                                    }
                                                },
                                                ondoubleclick: {
                                                    let play_from = play_from.clone();
                                                    move |_| play_from(i)
                                                },
                                                oncontextmenu: {
                                                    let target = target.clone();
                                                    move |e: MouseEvent| menus.open(&e, target.clone())
                                                },
                                                if can_mutate {
                                                    div { class: "pl-cell grip-cell",
                                                        span { class: "grip", title: "Drag to reorder",
                                                            Svg { icon: Icon::Grip }
                                                        }
                                                    }
                                                }
                                                div { class: "pl-cell num",
                                                    span { class: "n", "{i + 1}" }
                                                    button { class: "row-play", title: "Play",
                                                        onmousedown: |e| e.stop_propagation(),
                                                        onclick: {
                                                            let play_from = play_from.clone();
                                                            move |_| play_from(i)
                                                        },
                                                        Svg { icon: Icon::Play }
                                                    }
                                                }
                                                div { class: "pl-cell art-cell",
                                                    div { class: "remix-art",
                                                        Cover {
                                                            cover: s.cover_art.clone(),
                                                            size: 96,
                                                            album: s.album_id.clone(),
                                                        }
                                                    }
                                                }
                                                div { class: "pl-cell title",
                                                    ArtistCredits {
                                                        parts: title_parts,
                                                        class: "title-artist",
                                                        stop_double_click: true,
                                                    }
                                                    if let Some(remixer) = extra_remixer {
                                                        span { class: "guest muted",
                                                            ArtistCredits {
                                                                parts: remixer,
                                                                class: "row-artist",
                                                                stop_double_click: true,
                                                            }
                                                        }
                                                    }
                                                }
                                                div { class: "pl-cell muted artist",
                                                    ArtistCredits {
                                                        parts: artist::song_credits(s),
                                                        class: "row-artist",
                                                        stop_double_click: true,
                                                    }
                                                }
                                                div { class: "pl-cell muted album-col",
                                                    if let Some(alb_id) = album_id {
                                                        button {
                                                            class: "link row-artist",
                                                            title: "Open {album_name}",
                                                            onmousedown: |e| e.stop_propagation(),
                                                            ondoubleclick: |e| e.stop_propagation(),
                                                            onclick: move |e: MouseEvent| {
                                                                e.stop_propagation();
                                                                navigate(view, history, View::Album(alb_id.clone()));
                                                            },
                                                            "{album_name}"
                                                        }
                                                    } else {
                                                        "{album_name}"
                                                    }
                                                }
                                                div { class: "pl-cell fav",
                                                    onmousedown: |e| e.stop_propagation(),
                                                    FavouriteButton {
                                                        kind: StarKind::Song,
                                                        id: s.id.clone(),
                                                        album: s.album_id.clone(),
                                                        class: "row-favourite",
                                                    }
                                                }
                                                div { class: "pl-cell saved", if is_saved { SavedBadge {} } }
                                                div { class: "pl-cell muted dur",
                                                    button { class: "row-enqueue", title: "Add to queue",
                                                        onmousedown: |e| e.stop_propagation(),
                                                        ondoubleclick: |e| e.stop_propagation(),
                                                        onclick: {
                                                            let (client, target) = (client.clone(), target.clone());
                                                            move |_| crate::queue::enqueue(client.clone(), target.clone())
                                                        },
                                                        Svg { icon: Icon::AddToQueue }
                                                    }
                                                    {fmt_duration(s.duration.unwrap_or(0))}
                                                }
                                                if can_mutate {
                                                    div { class: "pl-cell remove-cell",
                                                        button {
                                                            class: "icon-button flat row-remove",
                                                            title: "Remove from playlist",
                                                            onmousedown: |e| e.stop_propagation(),
                                                            ondoubleclick: |e| e.stop_propagation(),
                                                            onclick: {
                                                                let (client, server_id, current_entries) = (
                                                                    client.clone(),
                                                                    server_id.clone(),
                                                                    current_entries.clone(),
                                                                );
                                                                move |e: MouseEvent| {
                                                                    e.stop_propagation();
                                                                    if let Some(pl_id) = server_id.clone() {
                                                                        let mut next = (*current_entries).clone();
                                                                        if i < next.len() {
                                                                            next.remove(i);
                                                                            optimistic.set(Some(next));
                                                                        }
                                                                        spawn(remove_playlist_song(
                                                                            client.clone(),
                                                                            popups,
                                                                            toasts,
                                                                            pl_id,
                                                                            i,
                                                                        ));
                                                                    }
                                                                }
                                                            },
                                                            Svg { icon: Icon::Close }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Modal dialog layer for creating, editing, and deleting playlists.
#[component]
pub fn PlaylistDialogLayer() -> Element {
    let PlaylistDialogs(mut dialogs) = use_context();
    let session = use_context::<Session>();
    let Some((dialog, client)) = dialogs().zip(session.read().clone()) else {
        return rsx! {};
    };
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let popups = use_context::<Popups>();
    let toasts = use_context::<Toasts>();
    let cache = use_context::<PlaylistCache>();
    let revision = use_context::<PlaylistRevision>();
    let offline = try_consume_context::<Offline>().unwrap_or_default();

    match dialog {
        PlaylistDialog::Create {
            song_ids,
            suggested_name,
            open_after,
        } => {
            let mut name = use_signal(move || suggested_name);
            let mut busy = use_signal(|| false);
            let count = song_ids.len();
            let submit = move |e: FormEvent| {
                e.prevent_default();
                let trimmed = name.peek().trim().to_owned();
                if trimmed.is_empty() || *busy.peek() {
                    return;
                }
                let (client, offline, song_ids) =
                    (client.clone(), offline.clone(), song_ids.clone());
                spawn(async move {
                    busy.set(true);
                    match client.create_playlist(&trimmed, &song_ids).await {
                        Ok(created) => {
                            let created_id = created.as_ref().map(|p| p.playlist.id.clone());
                            if let Some(full) = created
                                && let Some(store) = offline.0.clone()
                            {
                                let _ =
                                    tokio::task::spawn_blocking(move || store.save_playlist(&full))
                                        .await;
                            }
                            sync_after_mutation(&client, &offline, cache, revision, None).await;
                            dialogs.set(None);
                            toasts.show(format!("Created playlist: {trimmed}"));
                            if open_after && let Some(id) = created_id {
                                navigate(view, history, View::Playlist(PlaylistId::Server(id)));
                            }
                        }
                        Err(e) => {
                            busy.set(false);
                            show_popup(popups, Popup::load("Couldn't create playlist", &e));
                        }
                    }
                });
            };
            rsx! {
                div { class: "dialog-layer",
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Named(NamedKey::Escape) {
                            e.prevent_default();
                            dialogs.set(None);
                        }
                    },
                    div { class: "dialog-backdrop", onclick: move |_| dialogs.set(None) }
                    form { class: "panel dialog-panel", onsubmit: submit,
                        h2 { "New playlist" }
                        if count > 0 {
                            p { class: "muted dialog-note",
                                if count == 1 { "1 track will be added." } else { "{count} tracks will be added." }
                            }
                        }
                        label { "Name"
                            input {
                                value: "{name}",
                                placeholder: "Playlist name",
                                onmounted: move |e| async move { _ = e.set_focus(true).await; },
                                oninput: move |e| name.set(e.value()),
                            }
                        }
                        div { class: "dialog-actions",
                            button { r#type: "button", onclick: move |_| dialogs.set(None), "Cancel" }
                            button {
                                class: "primary",
                                r#type: "submit",
                                disabled: busy() || name().trim().is_empty(),
                                if busy() { "Creating…" } else { "Create" }
                            }
                        }
                    }
                }
            }
        }
        PlaylistDialog::Edit {
            id,
            name: initial_name,
            comment: initial_comment,
            public: initial_public,
        } => {
            let mut name = use_signal(move || initial_name);
            let mut comment = use_signal(move || initial_comment);
            let mut public = use_signal(move || initial_public);
            let mut busy = use_signal(|| false);
            let submit = move |e: FormEvent| {
                e.prevent_default();
                let trimmed = name.peek().trim().to_owned();
                if trimmed.is_empty() || *busy.peek() {
                    return;
                }
                let comment_val = comment.peek().trim().to_owned();
                let public_val = *public.peek();
                let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
                spawn(async move {
                    busy.set(true);
                    let update = PlaylistUpdate {
                        name: Some(&trimmed),
                        comment: Some(&comment_val),
                        public: Some(public_val),
                        ..Default::default()
                    };
                    match client.update_playlist(&id, &update).await {
                        Ok(()) => {
                            sync_after_mutation(&client, &offline, cache, revision, Some(&id))
                                .await;
                            dialogs.set(None);
                            toasts.show(format!("Updated {trimmed}"));
                        }
                        Err(e) => {
                            busy.set(false);
                            show_popup(popups, Popup::load("Couldn't update playlist", &e));
                        }
                    }
                });
            };
            rsx! {
                div { class: "dialog-layer",
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Named(NamedKey::Escape) {
                            e.prevent_default();
                            dialogs.set(None);
                        }
                    },
                    div { class: "dialog-backdrop", onclick: move |_| dialogs.set(None) }
                    form { class: "panel dialog-panel", onsubmit: submit,
                        h2 { "Edit playlist" }
                        label { "Name"
                            input {
                                value: "{name}",
                                onmounted: move |e| async move { _ = e.set_focus(true).await; },
                                oninput: move |e| name.set(e.value()),
                            }
                        }
                        label { "Comment"
                            input {
                                value: "{comment}",
                                placeholder: "Optional description",
                                oninput: move |e| comment.set(e.value()),
                            }
                        }
                        label { class: "dialog-checkbox",
                            input {
                                r#type: "checkbox",
                                checked: public(),
                                onchange: move |e| public.set(e.checked()),
                            }
                            "Public playlist"
                        }
                        div { class: "dialog-actions",
                            button { r#type: "button", onclick: move |_| dialogs.set(None), "Cancel" }
                            button {
                                class: "primary",
                                r#type: "submit",
                                disabled: busy() || name().trim().is_empty(),
                                if busy() { "Saving…" } else { "Save" }
                            }
                        }
                    }
                }
            }
        }
        PlaylistDialog::Delete { id, name } => {
            let mut busy = use_signal(|| false);
            let confirm = {
                let (client, offline, id, name) =
                    (client.clone(), offline.clone(), id.clone(), name.clone());
                move |_| {
                    if *busy.peek() {
                        return;
                    }
                    let (client, offline, id, name) =
                        (client.clone(), offline.clone(), id.clone(), name.clone());
                    spawn(async move {
                        busy.set(true);
                        match client.delete_playlist(&id).await {
                            Ok(()) => {
                                if let Some(store) = offline.0.clone() {
                                    let del_id = id.clone();
                                    let _ = tokio::task::spawn_blocking(move || {
                                        store.delete_playlist(&del_id)
                                    })
                                    .await;
                                }
                                sync_after_mutation(&client, &offline, cache, revision, None).await;
                                dialogs.set(None);
                                toasts.show(format!("Deleted {name}"));
                                navigate(view, history, View::Playlists);
                            }
                            Err(e) => {
                                busy.set(false);
                                show_popup(popups, Popup::load("Couldn't delete playlist", &e));
                            }
                        }
                    });
                }
            };
            rsx! {
                div { class: "dialog-layer",
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Named(NamedKey::Escape) {
                            e.prevent_default();
                            dialogs.set(None);
                        }
                    },
                    div { class: "dialog-backdrop", onclick: move |_| dialogs.set(None) }
                    div { class: "panel dialog-panel", role: "alertdialog",
                        h2 { "Delete playlist?" }
                        p { class: "muted dialog-note",
                            "Delete “{name}”? This can't be undone."
                        }
                        div { class: "dialog-actions",
                            button {
                                onmounted: move |e| async move { _ = e.set_focus(true).await; },
                                onclick: move |_| dialogs.set(None),
                                "Cancel"
                            }
                            button {
                                class: "danger",
                                disabled: busy(),
                                onclick: confirm,
                                if busy() { "Deleting…" } else { "Delete" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn one_playlist_track(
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
