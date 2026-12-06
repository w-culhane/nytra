//! Adding to the play queue from anywhere: a right-click menu for an album or
//! a track (play it, "Play next", "Add to queue", or another queue) shown over
//! the page, and a short message saying what was added.

use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use player::{Command, Entry, EntryId, Place, PlayerHandle, Track};
use subsonic::{Client, StarKind};

use crate::icons::{Icon, Svg};
use crate::offline::{Offline, Server, load_album, load_playlist_by_id, to_tracks};
use crate::playlists::PlaylistId;
use crate::queues::{QueueId, Queues};
use crate::{NowPlaying, Popup, Popups, show_popup, use_player};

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

/// The open menu, if any. One at a time.
#[derive(Clone, Copy)]
pub struct Menus(pub Signal<Option<Menu>>);

impl Menus {
    /// Opens a menu for `target` where the right-click `e` happened.
    pub fn open(mut self, e: &MouseEvent, target: Target) {
        e.prevent_default();
        e.stop_propagation();
        let p = e.client_coordinates();
        self.0.set(Some(Menu {
            x: p.x,
            y: p.y,
            target,
            submenu: None,
        }));
    }

    /// Out of a submenu, back to the menu's own items. False if none was open.
    pub fn back(mut self) -> bool {
        let in_sub = self.0.peek().as_ref().is_some_and(|m| m.submenu.is_some());
        if in_sub && let Some(m) = self.0.write().as_mut() {
            m.submenu = None;
        }
        in_sub
    }
}

/// A short message near the bottom of the window; the newest replaces any
/// other. The number tells messages apart, so an old one's timer can't clear a
/// newer one. [`ToastLayer`] shows it and clears it after a while.
#[derive(Clone, Copy)]
pub struct Toasts(pub Signal<Option<(u64, String)>>);

/// How long a message stays.
const TOAST_FOR: Duration = Duration::from_millis(2500);

impl Toasts {
    pub fn show(mut self, text: String) {
        let n = self.0.peek().as_ref().map_or(0, |(n, _)| n + 1);
        self.0.set(Some((n, text)));
    }
}

pub fn use_menus() -> Menus {
    use_context::<Menus>()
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
pub async fn add(
    client: Client,
    player: PlayerHandle,
    popups: Popups,
    toasts: Toasts,
    target: Target,
    dest: Dest,
) {
    let source = match &target {
        Target::Album { id, .. } => Some(format!("album:{id}")),
        Target::Playlist { id, .. } => Some(id.queue_source()),
        Target::Tracks { .. } => None,
    };
    let (tracks, name) = match target {
        Target::Tracks { tracks, name, .. } => (tracks, name),
        Target::Album { id, name } => {
            let offline = try_consume_context::<Offline>().unwrap_or_default();
            let server = try_consume_context::<Server>();
            match load_album(&client, &offline, server, &id).await {
                Ok(a) => (to_tracks(&client, &offline, &a.song), name),
                Err(e) => {
                    return show_popup(popups, Popup::load("Couldn't load this album", &e));
                }
            }
        }
        Target::Playlist { id, name } => {
            let offline = try_consume_context::<Offline>().unwrap_or_default();
            let server = try_consume_context::<Server>();
            match load_playlist_by_id(&client, &offline, server, &id).await {
                Ok(p) => (to_tracks(&client, &offline, &p.entry), name),
                Err(e) => {
                    return show_popup(popups, Popup::load("Couldn't load this playlist", &e));
                }
            }
        }
    };
    if tracks.is_empty() {
        return;
    }
    let mut queues = consume_context::<Signal<Queues>>();
    let text = match dest {
        Dest::Played(place) => {
            player.send(Command::Add { tracks, place });
            match place {
                Place::Next => format!("Playing next: {name}"),
                Place::End => format!("Added to queue: {name}"),
            }
        }
        Dest::Queue(id) => {
            // It may have become the one played since the menu opened.
            if queues.peek().active() == id {
                player.send(Command::Add {
                    tracks,
                    place: Place::End,
                });
            } else if !queues.write().add_to_parked(id, tracks) {
                return;
            }
            let queue = queues
                .peek()
                .get(id)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            format!("Added to {queue}: {name}")
        }
        Dest::New => {
            let mut q = player::Queue::new(crate::catalog::seed());
            q.add(tracks, Place::End);
            let id = queues.write().park_new(&name, source, q);
            let queue = queues
                .peek()
                .get(id)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            format!("New queue: {queue}")
        }
    };
    toasts.show(text);
}

/// Adds `target` to the end of the queue played, as the `a` key and the add
/// buttons do.
pub fn enqueue(client: Client, target: Target) {
    spawn(add(
        client,
        consume_context::<PlayerHandle>(),
        consume_context::<Popups>(),
        consume_context::<Toasts>(),
        target,
        Dest::Played(Place::End),
    ));
}

/// Plays a track's album or playlist from that track, as double-clicking it does.
async fn play_from(client: Client, popups: Popups, at: PlayFrom) {
    let offline = try_consume_context::<Offline>().unwrap_or_default();
    let server = try_consume_context::<Server>();
    match at {
        PlayFrom::Album { album, index } => {
            match load_album(&client, &offline, server, &album).await {
                Ok(a) => crate::queues::play(
                    to_tracks(&client, &offline, &a.song),
                    index,
                    None,
                    &a.album.name,
                    Some(format!("album:{}", a.album.id)),
                ),
                Err(e) => show_popup(popups, Popup::load("Couldn't load this album", &e)),
            }
        }
        PlayFrom::Playlist { playlist, index } => {
            match load_playlist_by_id(&client, &offline, server, &playlist).await {
                Ok(p) => crate::queues::play(
                    to_tracks(&client, &offline, &p.entry),
                    index,
                    None,
                    &p.playlist.name,
                    Some(playlist.queue_source()),
                ),
                Err(e) => show_popup(popups, Popup::load("Couldn't load this playlist", &e)),
            }
        }
    }
}

/// What a menu item does.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    /// The album, from the start or shuffled.
    Play {
        shuffle: bool,
    },
    /// The track's album, from the track.
    PlayFrom,
    Open,
    Add(Dest),
}

/// Heights of a menu row (item or heading), a separator, and the menu's
/// border (both sides), in px: to size the menu for keeping it in the window.
const ITEM_H: usize = 30;
const SEP_H: usize = 9;
const MENU_BORDER: usize = 2;

/// The open menu, over everything but popups: under the name of what it's
/// for, ways to play it, then to add it to a queue, with the keys that do the
/// same. With several queues, "Add to other queue…" shows them instead (and
/// "New queue"), to pick which; Back, Escape or ← return. Clicking outside it
/// or Escape closes it; right-clicking elsewhere opens that menu instead
/// (app/assets/context-menu.js).
#[component]
pub fn MenuLayer() -> Element {
    let menus = use_menus();
    let Menus(mut menu) = menus;
    // Before signing in there's no client, and no menu.
    let session = use_context::<crate::Session>();
    let player = use_player();
    let popups = use_context::<Popups>();
    let toasts = use_context::<Toasts>();
    let queues = use_context::<Signal<Queues>>();
    let view = use_context::<Signal<crate::View>>();
    let history = use_context::<crate::NavHistory>();
    let favourites = use_context::<crate::favourites::Favourites>();
    let playlist_cache = use_context::<crate::playlists::PlaylistCache>();
    let crate::playlists::PlaylistDialogs(mut playlist_dialogs) = use_context();
    let offline_now = try_consume_context::<Server>().is_some_and(|s| (s.unreachable)());
    let (
        Some(Menu {
            x,
            y,
            target,
            submenu,
        }),
        Some(client),
    ) = (menu(), session.read().clone())
    else {
        return rsx! {};
    };
    let can_add_to_playlist = matches!(target, Target::Album { .. } | Target::Tracks { .. });
    let editable_playlists: Vec<(String, String)> = playlist_cache
        .0
        .read()
        .as_ref()
        .map(|list| {
            let mut items: Vec<(String, String)> = list
                .iter()
                .filter(|pl| crate::playlists::can_edit(pl, &client.login().username))
                .map(|pl| (pl.id.clone(), pl.name.clone()))
                .collect();
            items.sort_by_key(|a| a.1.to_lowercase());
            items
        })
        .unwrap_or_default();
    let (name, collection, open_label, from) = match &target {
        Target::Album { name, .. } => (name.clone(), true, "Open album", false),
        Target::Playlist { name, .. } => (name.clone(), true, "Open playlist", false),
        Target::Tracks { name, from, .. } => (name.clone(), false, "", from.is_some()),
    };
    // An album or one song can be a favourite.
    let favourite = match &target {
        Target::Album { id, .. } => Some((StarKind::Album, id.clone(), None)),
        Target::Tracks { tracks, .. } if tracks.len() == 1 => {
            let song = &tracks[0].song;
            Some((StarKind::Song, song.id.clone(), song.album_id.clone()))
        }
        Target::Tracks { .. } | Target::Playlist { .. } => None,
    };
    let item = {
        let (client, player, target) = (client.clone(), player.clone(), target.clone());
        move |act: Act| {
            let (client, player, target) = (client.clone(), player.clone(), target.clone());
            move |_| {
                menu.set(None);
                let (client, target) = (client.clone(), target.clone());
                match (act, target) {
                    (Act::Add(dest), target) => {
                        spawn(add(client, player.clone(), popups, toasts, target, dest));
                    }
                    (Act::Play { shuffle }, Target::Album { id, .. }) => {
                        spawn(crate::views::play_album(client, popups, id, shuffle));
                    }
                    (Act::Play { shuffle }, Target::Playlist { id, .. }) => {
                        spawn(crate::views::play_playlist(client, popups, id, shuffle));
                    }
                    (Act::Open, Target::Album { id, .. }) => {
                        crate::navigate(view, history, crate::View::Album(id));
                    }
                    (Act::Open, Target::Playlist { id, .. }) => {
                        crate::navigate(view, history, crate::View::Playlist(id));
                    }
                    (Act::PlayFrom, Target::Tracks { from: Some(at), .. }) => {
                        spawn(play_from(client, popups, at));
                    }
                    _ => {}
                }
            }
        }
    };
    let qs = queues.read();
    let several = qs.slots().len() > 1;
    let active = qs.active();
    // (id, name, can add: played or parked)
    let rows: Vec<(QueueId, String, bool)> = qs
        .slots()
        .iter()
        .map(|s| (s.id, s.name.clone(), s.id == active || s.parked.is_some()))
        .collect();
    drop(qs);
    // Rows and separators, for the height.
    let (items, seps) = match submenu {
        Some(MenuSubmenu::Queues) => (rows.len() + 2, 1),
        Some(MenuSubmenu::Playlists) => (editable_playlists.len() + 2, 1),
        None if collection => (7 + usize::from(can_add_to_playlist), 1),
        None if from => (5 + usize::from(can_add_to_playlist), 1),
        None => (4 + usize::from(can_add_to_playlist), 0),
    };
    // Below the queue items: a separator and the favourite item.
    let (items, seps) = match favourite {
        Some(_) if submenu.is_none() => (items + 1, seps + 1),
        _ => (items, seps),
    };
    let starred = favourite
        .as_ref()
        .is_some_and(|(kind, id, _)| favourites.has(*kind, id));
    let height = items * ITEM_H + seps * SEP_H + MENU_BORDER;
    let focus = |e: MountedEvent| async move {
        _ = e.set_focus(true).await;
    };

    rsx! {
        div { class: "menu-backdrop",
            onclick: move |_| menu.set(None),
            oncontextmenu: move |e| {
                e.prevent_default();
                menu.set(None);
            },
        }
        // Kept inside the window: menus near its right or bottom edge open
        // leftward or upward of the pointer instead.
        div { class: "context-menu", role: "menu", aria_label: "{name}",
            style: "--menu-h: min({height}px, calc(100vh - 16px)); \
                    left: min({x}px, calc(100vw - var(--menu-w) - 8px)); \
                    top: min({y}px, calc(100vh - var(--menu-h) - 8px));",
            if submenu == Some(MenuSubmenu::Queues) {
                button { class: "menu-item menu-back", role: "menuitem",
                    onclick: move |_| { menus.back(); },
                    Svg { icon: Icon::Back }
                    span { class: "menu-item-text", "Add to queue" }
                }
                div { class: "menu-sep", role: "separator" }
                for (i, (id, name, can)) in rows.into_iter().enumerate() {
                    button { key: "{id}", class: "menu-item queue-item", role: "menuitem",
                        class: if id == active { "playing" },
                        "data-queue": "{id}",
                        disabled: !can,
                        onmounted: move |e| async move {
                            if i == 0 {
                                focus(e).await;
                            }
                        },
                        onclick: item(Act::Add(Dest::Queue(id))),
                        span { class: "menu-item-text", "{name}" }
                        if id == active {
                            span { class: "menu-item-note", "playing" }
                        }
                    }
                }
                button { class: "menu-item new-queue-item", role: "menuitem",
                    onclick: item(Act::Add(Dest::New)),
                    "New queue"
                }
            } else if submenu == Some(MenuSubmenu::Playlists) {
                button { class: "menu-item menu-back", role: "menuitem",
                    onclick: move |_| { menus.back(); },
                    Svg { icon: Icon::Back }
                    span { class: "menu-item-text", "Add to playlist" }
                }
                div { class: "menu-sep", role: "separator" }
                for (i, (pl_id, pl_name)) in editable_playlists.into_iter().enumerate() {
                    button { key: "{pl_id}", class: "menu-item playlist-pick-item", role: "menuitem",
                        onmounted: move |e| async move {
                            if i == 0 {
                                focus(e).await;
                            }
                        },
                        onclick: {
                            let (client, target, pl_id, pl_name) =
                                (client.clone(), target.clone(), pl_id.clone(), pl_name.clone());
                            move |_| {
                                menu.set(None);
                                let (client, target, pl_id, pl_name) = (
                                    client.clone(),
                                    target.clone(),
                                    pl_id.clone(),
                                    pl_name.clone(),
                                );
                                spawn(async move {
                                    let song_ids = target_song_ids(&client, popups, target).await;
                                    if !song_ids.is_empty() {
                                        crate::playlists::add_songs_to_playlist(
                                            client, popups, toasts, pl_id, pl_name, song_ids,
                                        )
                                        .await;
                                    }
                                });
                            }
                        },
                        span { class: "menu-item-text", "{pl_name}" }
                    }
                }
                button { class: "menu-item new-playlist-item", role: "menuitem",
                    onclick: {
                        let (client, target, suggested) = (client.clone(), target.clone(), name.clone());
                        move |_| {
                            menu.set(None);
                            let (client, target, suggested) =
                                (client.clone(), target.clone(), suggested.clone());
                            spawn(async move {
                                let song_ids = target_song_ids(&client, popups, target).await;
                                if !song_ids.is_empty() {
                                    playlist_dialogs.set(Some(crate::playlists::PlaylistDialog::Create {
                                        song_ids,
                                        suggested_name: suggested,
                                        open_after: false,
                                    }));
                                }
                            });
                        }
                    },
                    "New playlist…"
                }
            } else {
                div { class: "menu-label muted", title: "{name}", "{name}" }
                if collection {
                    button { class: "menu-item play-item", role: "menuitem",
                        onmounted: focus,
                        onclick: item(Act::Play { shuffle: false }),
                        span { class: "menu-item-text", "Play" }
                        span { class: "menu-item-key", "p" }
                    }
                    button { class: "menu-item shuffle-item", role: "menuitem",
                        onclick: item(Act::Play { shuffle: true }),
                        span { class: "menu-item-text", "Shuffle" }
                        span { class: "menu-item-key", "P" }
                    }
                    button { class: "menu-item open-item", role: "menuitem",
                        onclick: item(Act::Open),
                        span { class: "menu-item-text", "{open_label}" }
                        span { class: "menu-item-key", "Enter" }
                    }
                    div { class: "menu-sep", role: "separator" }
                } else if from {
                    button { class: "menu-item play-from-item", role: "menuitem",
                        onmounted: focus,
                        onclick: item(Act::PlayFrom),
                        span { class: "menu-item-text", "Play from here" }
                        span { class: "menu-item-key", "Enter" }
                    }
                    div { class: "menu-sep", role: "separator" }
                }
                button { class: "menu-item play-next-item", role: "menuitem",
                    onmounted: move |e| async move {
                        if !collection && !from {
                            focus(e).await;
                        }
                    },
                    onclick: item(Act::Add(Dest::Played(Place::Next))),
                    span { class: "menu-item-text", "Play next" }
                    span { class: "menu-item-key", "A" }
                }
                button { class: "menu-item add-to-queue-item", role: "menuitem",
                    onclick: item(Act::Add(Dest::Played(Place::End))),
                    span { class: "menu-item-text", "Add to queue" }
                    span { class: "menu-item-key", "a" }
                }
                if several {
                    button { class: "menu-item pick-queue-item", role: "menuitem",
                        onclick: move |_| {
                            if let Some(m) = menu.write().as_mut() {
                                m.submenu = Some(MenuSubmenu::Queues);
                            }
                        },
                        span { class: "menu-item-text", "Add to other queue…" }
                    }
                } else {
                    button { class: "menu-item new-queue-item", role: "menuitem",
                        onclick: item(Act::Add(Dest::New)),
                        span { class: "menu-item-text", "Add to new queue" }
                        span { class: "menu-item-key", "N" }
                    }
                }
                if can_add_to_playlist {
                    button {
                        class: "menu-item pick-playlist-item",
                        role: "menuitem",
                        disabled: offline_now,
                        onclick: {
                            let client = client.clone();
                            move |_| {
                                if playlist_cache.0.peek().is_none() {
                                    let client = client.clone();
                                    let offline = try_consume_context::<Offline>().unwrap_or_default();
                                    let server = try_consume_context::<Server>();
                                    let mut cache = playlist_cache.0;
                                    spawn(async move {
                                        if let Ok(list) =
                                            crate::offline::load_playlists(&client, &offline, server).await
                                        {
                                            cache.set(Some(list));
                                        }
                                    });
                                }
                                if let Some(m) = menu.write().as_mut() {
                                    m.submenu = Some(MenuSubmenu::Playlists);
                                }
                            }
                        },
                        span { class: "menu-item-text", "Add to playlist…" }
                    }
                }
                if let Some((kind, id, album)) = favourite {
                    div { class: "menu-sep", role: "separator" }
                    button { class: "menu-item favourite-item", role: "menuitem",
                        onclick: move |_| {
                            menu.set(None);
                            crate::favourites::toggle(kind, id.clone(), album.clone());
                        },
                        span { class: "menu-item-text",
                            if starred { "Remove from favourites" } else { "Add to favourites" }
                        }
                        span { class: "menu-item-key", "f" }
                    }
                }
            }
        }
    }
}

/// Resolves the ordered song IDs of `target` for adding to a playlist.
async fn target_song_ids(client: &Client, popups: Popups, target: Target) -> Vec<String> {
    match target {
        Target::Tracks { tracks, .. } => tracks.into_iter().map(|t| t.song.id).collect(),
        Target::Album { id, .. } => {
            let offline = try_consume_context::<Offline>().unwrap_or_default();
            let server = try_consume_context::<Server>();
            match load_album(client, &offline, server, &id).await {
                Ok(a) => a.song.into_iter().map(|s| s.id).collect(),
                Err(e) => {
                    show_popup(popups, Popup::load("Couldn't load this album", &e));
                    Vec::new()
                }
            }
        }
        Target::Playlist { .. } => Vec::new(),
    }
}

/// The current message, if any.
#[component]
pub fn ToastLayer() -> Element {
    let Toasts(mut toast) = use_context::<Toasts>();
    // Each new message clears itself. The timer runs in this component, which
    // sits under the one owning the signal (a detached task would trip
    // Dioxus's ownership warnings).
    use_effect(move || {
        if let Some((n, _)) = *toast.read() {
            spawn(async move {
                tokio::time::sleep(TOAST_FOR).await;
                if toast.peek().as_ref().is_some_and(|(m, _)| *m == n) {
                    toast.set(None);
                }
            });
        }
    });
    match toast() {
        Some((n, text)) => rsx! {
            div { key: "{n}", class: "toast", role: "status", "{text}" }
        },
        None => rsx! {},
    }
}

// ---- Queue panel -----------------------------------------------------------

/// Whether the queue panel is open.
#[derive(Clone, Copy)]
pub struct QueueOpen(pub Signal<bool>);

/// A row held down: which entry, where it started, the row the pointer is over
/// now, and whether it has left its own row (only then is it a drag, so a
/// double-click still just plays it).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drag {
    id: EntryId,
    from: usize,
    to: usize,
    moved: bool,
}

/// Where a row stands relative to the current entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Played,
    Current,
    Upcoming,
}

/// How a row looks during a drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    None,
    /// The row being moved.
    Dragged,
    /// It will land just above this row,
    Above,
    /// or just below it.
    Below,
}

/// Pixels per step (about 60 a second) when a drag holds at the list's edge.
const EDGE_SCROLL: i32 = 14;
/// Fixed row height (px) for `.queue-row` (matches main.css).
const QUEUE_ROW_H: usize = 48;
/// Initial window size (rows) around the current entry (~2.5 screens at 48px).
const QUEUE_WINDOW_SIZE: usize = 36;

/// Pointer-equality wrapper for `Arc<Queue>` so `use_memo` never deep-compares
/// thousands of songs when `NowPlaying` changes.
#[derive(Clone)]
struct QueueRef(std::sync::Arc<player::Queue>);

impl PartialEq for QueueRef {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

fn window_around(current: Option<usize>, len: usize) -> (usize, usize) {
    let center = current.unwrap_or(0).min(len.saturating_sub(1));
    let first = center.saturating_sub(QUEUE_WINDOW_SIZE / 3);
    let end = (first + QUEUE_WINDOW_SIZE).min(len);
    (first, end)
}

/// Watches `.queue-list` scroll/resize and reports `(first, end)` row indices
/// whenever the visible window moves by a step.
async fn listen_queue_window(mut window: Signal<Option<(usize, usize)>>) {
    let mut eval = dioxus::document::eval(
        r#"
        const ROW_H = 48, OVERSCAN = 10, STEP = 6;
        let sent = null, el = null, ro = null;
        const report = () => {
            if (!el) return;
            const topRow = Math.floor(el.scrollTop / ROW_H);
            const vis = Math.max(8, Math.ceil(el.clientHeight / ROW_H));
            const first = Math.max(0, Math.floor(topRow / STEP) * STEP - OVERSCAN);
            const end = Math.ceil((topRow + vis + OVERSCAN) / STEP) * STEP;
            if (!sent || sent[0] !== first || sent[1] !== end) {
                sent = [first, end];
                dioxus.send(sent);
            }
        };
        const attach = () => {
            const next = document.querySelector('.queue-list');
            if (next === el) return;
            if (el) el.removeEventListener('scroll', report);
            if (ro) ro.disconnect();
            sent = null;
            el = next;
            if (el) {
                el.addEventListener('scroll', report, { passive: true });
                ro = new ResizeObserver(() => { if (el.scrollTop > 0) report(); });
                ro.observe(el);
            }
        };
        const mo = new MutationObserver(attach);
        mo.observe(document.documentElement, { subtree: true, childList: true });
        attach();
        await new Promise(() => {});
        "#,
    );
    while let Ok(w) = eval.recv::<(usize, usize)>().await {
        if *window.peek() != Some(w) {
            window.set(Some(w));
        }
    }
}

/// Beside the page: the whole queue, in play order. Double-click plays an
/// entry, × removes it, and dragging a row (anywhere on it) moves it; holding
/// a drag at the top or bottom edge scrolls. Played entries are dimmed; the
/// current one is in the accent colour and scrolled to. At the bottom, "Clear
/// all queues" leaves one, empty.
#[component]
pub fn QueuePanel() -> Element {
    let QueueOpen(open) = use_context::<QueueOpen>();
    let np = use_context::<Signal<NowPlaying>>();
    let queue_memo = use_memo(move || QueueRef(np.read().queue.clone()));
    let queues = use_context::<Signal<Queues>>();
    let player = use_player();
    let mut drag = use_signal(|| None::<Drag>);
    let mut window = use_signal(|| None::<(usize, usize)>);
    use_hook(|| spawn(listen_queue_window(window)));
    // Reset to the current-track window whenever the panel closes or switches queues.
    let active_queue_id = use_memo(move || queues.read().active());
    use_effect(move || {
        let is_open = open();
        let _ = active_queue_id();
        if !is_open || window.peek().is_some() {
            window.set(None);
        }
    });
    // -1 / 1 while a drag holds at the top / bottom edge.
    let mut edge = use_signal(|| 0_i32);
    use_effect(move || {
        let dir = edge();
        if dir != 0 {
            spawn(async move {
                while *edge.peek() == dir {
                    _ = dioxus::document::eval(&format!(
                        "document.querySelector('.queue-list')?.scrollBy(0, {});",
                        dir * EDGE_SCROLL
                    ));
                    tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                }
            });
        }
    });
    if !open() {
        return rsx! {};
    }
    let QueueRef(queue) = queue_memo();
    let (active, several, clearable) = {
        let qs = queues.read();
        (qs.active(), qs.slots().len() > 1, qs.clearable(queue.len()))
    };
    let current = queue.current_index();
    let n = queue.len();
    let total: u64 = queue
        .entries()
        .iter()
        .map(|e| u64::from(e.track.song.duration.unwrap_or(0)))
        .sum();
    let summary = format!(
        "{n} {} · {}",
        if n == 1 { "track" } else { "tracks" },
        crate::album::length(total.min(u64::from(u32::MAX)) as u32, n as u32),
    );
    let dragging = drag().filter(|d| d.moved);
    let mut end_drag = move || {
        if drag.peek().is_some() {
            drag.set(None);
        }
        if *edge.peek() != 0 {
            edge.set(0);
        }
    };
    let drop = {
        let player = player.clone();
        move |_| {
            let held = *drag.peek();
            if let Some(d) = held
                && d.moved
                && d.from != d.to
            {
                player.send(Command::Move { id: d.id, to: d.to });
            }
            end_drag();
        }
    };

    rsx! {
        aside { class: "panel queue-panel", aria_label: "Queue",
            // The queue's name (the switcher) and × to remove it (the bar's
            // queue button closes the panel); under them, its length.
            div { class: "queue-head",
                QueueSwitcher {}
                button { class: "icon-button flat remove-active-queue", title: "Remove this queue",
                    disabled: n == 0 && !several,
                    onclick: move |_| crate::queues::remove(active),
                    Svg { icon: Icon::Close }
                }
            }
            if n > 0 {
                div { class: "queue-subhead",
                    span { class: "muted queue-summary", "{summary}" }
                    {
                        let offline_now = try_consume_context::<Server>()
                            .is_some_and(|s| (s.unreachable)());
                        let crate::playlists::PlaylistDialogs(mut playlist_dialogs) = use_context();
                        rsx! {
                            button {
                                class: "queue-save-playlist",
                                r#type: "button",
                                disabled: offline_now,
                                title: if offline_now { "Unavailable while offline" } else { "Save queue as playlist" },
                                onclick: move |_| {
                                    let song_ids: Vec<String> = np
                                        .peek()
                                        .queue
                                        .entries()
                                        .iter()
                                        .map(|e| e.track.song.id.clone())
                                        .collect();
                                    let queue_name = queues.peek().active_slot().name.clone();
                                    let suggested = if queue_name == crate::queues::DEFAULT_NAME {
                                        String::new()
                                    } else {
                                        queue_name
                                    };
                                    playlist_dialogs.set(Some(crate::playlists::PlaylistDialog::Create {
                                        song_ids,
                                        suggested_name: suggested,
                                        open_after: false,
                                    }));
                                },
                                Svg { icon: Icon::Plus }
                                "Save"
                            }
                        }
                    }
                }
            }
            if n > 0 {
                div { class: "queue-body", class: if dragging.is_some() { "dragging" },
                    onmouseup: drop,
                    // Let go outside: no move.
                    onmouseleave: move |_| {
                        if drag.peek().is_some() {
                            end_drag();
                        }
                    },
                    {
                        let entries = queue.entries();
                        let (win_first, win_end) =
                            window().unwrap_or_else(|| window_around(current, n));
                        let first = win_first.min(n);
                        let end = win_end.min(n);
                        let pad_top = first * QUEUE_ROW_H;
                        let pad_bot = (n - end) * QUEUE_ROW_H;
                        rsx! {
                            ol { class: "queue-list",
                                if pad_top > 0 {
                                    li { class: "queue-spacer", aria_hidden: "true", style: "height: {pad_top}px;" }
                                }
                                for i in first..end {
                                    {
                                        let e = &entries[i];
                                        rsx! {
                                            QueueRow { key: "{e.id}",
                                                entry: e.clone(),
                                                index: i,
                                                standing: match current {
                                                    Some(c) if i < c => Standing::Played,
                                                    Some(c) if i == c => Standing::Current,
                                                    _ => Standing::Upcoming,
                                                },
                                                mark: match dragging {
                                                    Some(d) if d.from == i => Mark::Dragged,
                                                    Some(d) if d.to == i && d.from < i => Mark::Below,
                                                    Some(d) if d.to == i && d.from > i => Mark::Above,
                                                    _ => Mark::None,
                                                },
                                                drag,
                                            }
                                        }
                                    }
                                }
                                if pad_bot > 0 {
                                    li { class: "queue-spacer", aria_hidden: "true", style: "height: {pad_bot}px;" }
                                }
                            }
                        }
                    }
                    if dragging.is_some() {
                        div { class: "queue-edge top",
                            onmouseenter: move |_| edge.set(-1),
                            onmouseleave: move |_| edge.set(0),
                        }
                        div { class: "queue-edge bottom",
                            onmouseenter: move |_| edge.set(1),
                            onmouseleave: move |_| edge.set(0),
                        }
                    }
                }
            }
            div { class: "queue-foot",
                button { class: "queue-clear-all", r#type: "button",
                    disabled: !clearable,
                    onclick: move |_| crate::queues::clear_all(),
                    "Clear all queues"
                }
            }
        }
    }
}

#[component]
fn QueueRow(
    entry: Entry,
    index: usize,
    standing: Standing,
    mark: Mark,
    drag: Signal<Option<Drag>>,
) -> Element {
    let player = use_player();
    let id = entry.id;
    let song = &entry.track.song;
    let class = match standing {
        Standing::Played => "played",
        Standing::Current => "current",
        Standing::Upcoming => "",
    };
    let mark = match mark {
        Mark::None => "",
        Mark::Dragged => "dragged",
        Mark::Above => "drop-above",
        Mark::Below => "drop-below",
    };

    rsx! {
        li { class: "queue-row {class} {mark}",
            "data-entry": "{id}",
            // Its place in the queue, not among the rows rendered (keys.js).
            "data-index": "{index}",
            // Selectable from the keyboard (keys.rs), not a Tab stop.
            tabindex: "-1",
            onmounted: move |e| async move {
                // Bring the current entry into view when the panel opens or
                // the queue is replaced.
                if standing == Standing::Current {
                    _ = e.scroll_to(ScrollBehavior::Instant).await;
                }
            },
            onmousedown: move |e: MouseEvent| {
                if e.trigger_button() == Some(MouseButton::Primary) {
                    // No text selection or native drag while reordering.
                    e.prevent_default();
                    drag.set(Some(Drag { id, from: index, to: index, moved: false }));
                }
            },
            onmouseover: move |_| {
                let held = *drag.peek();
                if let Some(d) = held
                    && d.to != index
                {
                    drag.set(Some(Drag { to: index, moved: true, ..d }));
                }
            },
            ondoubleclick: {
                let player = player.clone();
                move |_| player.send(Command::Jump(id))
            },
            span { class: "grip", title: "Drag to reorder", Svg { icon: Icon::Grip } }
            crate::views::Cover { cover: song.cover_art.clone(), size: 96, album: song.album_id.clone() }
            div { class: "queue-text",
                div { class: "title", title: "{song.title}", "{song.title}" }
                div { class: "muted", {song.artist.clone().unwrap_or_default()} }
            }
            span { class: "muted dur", {crate::fmt_duration(song.duration.unwrap_or(0))} }
            button { class: "icon-button flat remove", title: "Remove from queue",
                // A press here is a click, not the start of a drag.
                onmousedown: |e| e.stop_propagation(),
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    player.send(Command::Remove(vec![id]));
                },
                Svg { icon: Icon::Close }
            }
        }
    }
}

/// The queue played, by name; open, every queue (in the order they were
/// started), with its length: picking one plays it in place of this one (it
/// carries on where it was), and × removes one. Switching waits while a switch
/// is under way (a moment).
#[component]
fn QueueSwitcher() -> Element {
    let queues = use_context::<Signal<Queues>>();
    let np = use_context::<Signal<NowPlaying>>();
    let mut open = use_signal(|| false);
    let mut highlighted = use_signal(|| 0_usize);
    let qs = queues.read();
    let active = qs.active();
    let name = qs.active_slot().name.clone();
    let played_len = np.read().queue.len();
    let rows: Vec<(QueueId, String, String, bool)> = qs
        .slots()
        .iter()
        .map(|s| {
            let n = match &s.parked {
                Some(p) => p.queue.len(),
                None if s.id == active => played_len,
                None => 0,
            };
            let count = format!("{n} {}", if n == 1 { "track" } else { "tracks" });
            (s.id, s.name.clone(), count, qs.can_switch_to(s.id))
        })
        .collect();
    drop(qs);
    let n = rows.len();
    let active_idx = rows.iter().position(|(id, ..)| *id == active).unwrap_or(0);
    let current_hi = highlighted().min(n.saturating_sub(1));
    let keys_rows: Vec<(QueueId, bool)> = rows.iter().map(|(id, _, _, can)| (*id, *can)).collect();

    rsx! {
        div { class: "dropdown queue-switcher", class: if open() { "open" },
            button { class: "dropdown-field", r#type: "button", title: "Switch queue",
                aria_haspopup: "listbox",
                aria_expanded: "{open}",
                onclick: move |_| {
                    highlighted.set(active_idx);
                    open.toggle();
                },
                onkeydown: move |e: KeyboardEvent| {
                    let step = |from: usize, down: bool| -> usize {
                        if n == 0 {
                            0
                        } else if down {
                            (from + 1) % n
                        } else {
                            (from + n - 1) % n
                        }
                    };
                    match e.key() {
                        Key::Named(NamedKey::ArrowDown) => {
                            e.prevent_default();
                            if open() {
                                highlighted.set(step(current_hi, true));
                            } else {
                                highlighted.set(active_idx);
                                open.set(true);
                            }
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            e.prevent_default();
                            if open() {
                                highlighted.set(step(current_hi, false));
                            } else {
                                highlighted.set(active_idx);
                                open.set(true);
                            }
                        }
                        Key::Character(ref c) if open() && c == "j" => {
                            e.prevent_default();
                            highlighted.set(step(current_hi, true));
                        }
                        Key::Character(ref c) if open() && c == "k" => {
                            e.prevent_default();
                            highlighted.set(step(current_hi, false));
                        }
                        Key::Named(NamedKey::Home) if open() => {
                            e.prevent_default();
                            highlighted.set(0);
                        }
                        Key::Named(NamedKey::End) if open() => {
                            e.prevent_default();
                            highlighted.set(n.saturating_sub(1));
                        }
                        Key::Named(NamedKey::Enter) if open() => {
                            e.prevent_default();
                            if let Some(&(id, can)) = keys_rows.get(current_hi) {
                                open.set(false);
                                if can {
                                    crate::queues::switch_to(id);
                                }
                            }
                        }
                        Key::Character(ref c) if c == " " && open() => {
                            e.prevent_default();
                            if let Some(&(id, can)) = keys_rows.get(current_hi) {
                                open.set(false);
                                if can {
                                    crate::queues::switch_to(id);
                                }
                            }
                        }
                        Key::Named(NamedKey::Delete) if open() => {
                            e.prevent_default();
                            if let Some(&(id, _)) = keys_rows.get(current_hi) {
                                crate::queues::remove(id);
                            }
                        }
                        Key::Character(ref c) if open() && c == "x" => {
                            e.prevent_default();
                            if let Some(&(id, _)) = keys_rows.get(current_hi) {
                                crate::queues::remove(id);
                            }
                        }
                        Key::Named(NamedKey::Escape) if open() => {
                            e.prevent_default();
                            open.set(false);
                        }
                        _ => {}
                    }
                },
                span { class: "dropdown-label", "{name}" }
                Svg { icon: Icon::ChevronDown }
            }
            if open() {
                div { class: "dropdown-backdrop", onclick: move |_| open.set(false) }
                div { class: "dropdown-menu queue-menu", role: "listbox",
                    for (i, (id, name, count, can)) in rows.into_iter().enumerate() {
                        div { key: "{id}",
                            class: "option queue-option",
                            class: if id == active { "active" },
                            class: if i == current_hi { "highlighted" },
                            class: if id != active && !can { "waiting" },
                            role: "option",
                            aria_selected: "{id == active}",
                            "data-queue": "{id}",
                            onmouseenter: move |_| highlighted.set(i),
                            onclick: move |_| {
                                open.set(false);
                                if can {
                                    crate::queues::switch_to(id);
                                }
                            },
                            span { class: "queue-name", "{name}" }
                            span { class: "queue-count", "{count}" }
                            button { class: "icon-button flat remove-queue",
                                title: "Remove this queue",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    crate::queues::remove(id);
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
