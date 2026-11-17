//! Adding to the play queue from anywhere: a right-click menu ("Play next",
//! "Add to queue") shown over the page, and a short message saying what was
//! added.

use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use player::{Command, Entry, EntryId, Place, PlayerHandle, Track};
use subsonic::Client;

use crate::icons::{Icon, Svg};
use crate::offline::{Offline, Server, load_album, to_tracks};
use crate::queues::{QueueId, Queues};
use crate::{NowPlaying, Popup, Popups, show_popup, use_client, use_player};

/// What a menu adds.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// Tracks already at hand, and what to call them in messages.
    Tracks { tracks: Vec<Track>, name: String },
    /// An album, loaded when picked.
    Album { id: String, name: String },
}

/// An open menu, at window coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub x: f64,
    pub y: f64,
    pub target: Target,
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
        }));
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

/// Adds `target` at `place`, saying so (or why not).
async fn add(
    client: Client,
    player: PlayerHandle,
    popups: Popups,
    toasts: Toasts,
    target: Target,
    place: Place,
) {
    let (tracks, name) = match target {
        Target::Tracks { tracks, name } => (tracks, name),
        Target::Album { id, name } => {
            let offline = try_consume_context::<Offline>().unwrap_or(Offline(None));
            let server = try_consume_context::<Server>();
            match load_album(&client, &offline, server, &id).await {
                Ok(a) => (to_tracks(&client, &offline, &a.song), name),
                Err(e) => {
                    return show_popup(popups, Popup::load("Couldn't load this album", &e));
                }
            }
        }
    };
    if tracks.is_empty() {
        return;
    }
    player.send(Command::Add { tracks, place });
    toasts.show(match place {
        Place::Next => format!("Playing next: {name}"),
        Place::End => format!("Added to queue: {name}"),
    });
}

/// The open menu, over everything but popups. Clicking outside it, right-
/// clicking anywhere, or Escape closes it.
#[component]
pub fn MenuLayer() -> Element {
    let Menus(mut menu) = use_menus();
    let Some(Menu { x, y, target }) = menu() else {
        return rsx! {};
    };
    let client = use_client();
    let player = use_player();
    let popups = use_context::<Popups>();
    let toasts = use_context::<Toasts>();
    let item = move |place: Place| {
        let (client, player, target) = (client.clone(), player.clone(), target.clone());
        move |_| {
            menu.set(None);
            spawn(add(
                client.clone(),
                player.clone(),
                popups,
                toasts,
                target.clone(),
                place,
            ));
        }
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
        div { class: "context-menu", role: "menu",
            style: "left: min({x}px, calc(100vw - var(--menu-w) - 8px)); \
                    top: min({y}px, calc(100vh - var(--menu-h) - 8px));",
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Named(NamedKey::Escape) {
                    e.prevent_default();
                    menu.set(None);
                }
            },
            button { class: "menu-item play-next-item", role: "menuitem",
                onmounted: move |e| async move { _ = e.set_focus(true).await; },
                onclick: item(Place::Next),
                "Play next"
            }
            button { class: "menu-item add-to-queue-item", role: "menuitem",
                onclick: item(Place::End),
                "Add to queue"
            }
        }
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

/// Beside the page: the whole queue, in play order. Double-click plays an
/// entry, × removes it, and dragging a row (anywhere on it) moves it; holding
/// a drag at the top or bottom edge scrolls. Played entries are dimmed; the
/// current one is in the accent colour and scrolled to.
#[component]
pub fn QueuePanel() -> Element {
    let QueueOpen(mut open) = use_context::<QueueOpen>();
    let np = use_context::<Signal<NowPlaying>>();
    let player = use_player();
    let mut drag = use_signal(|| None::<Drag>);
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
    let queue = np.read().queue.clone();
    let current = queue.current_index();
    let total: u64 = queue
        .entries()
        .iter()
        .map(|e| u64::from(e.track.song.duration.unwrap_or(0)))
        .sum();
    let n = queue.len();
    let summary = format!(
        "{n} {} · {}",
        if n == 1 { "track" } else { "tracks" },
        crate::album::length(total.min(u64::from(u32::MAX)) as u32, n as u32),
    );
    let dragging = drag().filter(|d| d.moved);
    let mut end_drag = move || {
        drag.set(None);
        edge.set(0);
    };
    let drop = {
        let player = player.clone();
        move |_| {
            if let Some(d) = drag()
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
            // The queue's name (the switcher) and Close; under them, its
            // length and Clear, when there's something in it.
            div { class: "queue-head",
                QueueSwitcher {}
                button { class: "icon-button flat", title: "Close the queue",
                    onclick: move |_| open.set(false),
                    Svg { icon: Icon::Close }
                }
            }
            if n > 0 {
                div { class: "queue-subhead",
                    span { class: "muted queue-summary", "{summary}" }
                    button { class: "flat clear-queue",
                        onclick: {
                            let player = player.clone();
                            move |_| player.send(Command::Clear)
                        },
                        "Clear"
                    }
                }
            }
            if n == 0 {
                p { class: "muted queue-empty", "Nothing queued. Right-click a track or an album to add it." }
            } else {
                div { class: "queue-body", class: if dragging.is_some() { "dragging" },
                    onmouseup: drop,
                    // Let go outside: no move.
                    onmouseleave: move |_| {
                        if drag.peek().is_some() {
                            end_drag();
                        }
                    },
                    ol { class: "queue-list",
                        for (i, e) in queue.entries().iter().enumerate() {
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

    rsx! {
        div { class: "dropdown queue-switcher", class: if open() { "open" },
            button { class: "dropdown-field", r#type: "button", title: "Switch queue",
                aria_haspopup: "listbox",
                aria_expanded: "{open}",
                onclick: move |_| open.toggle(),
                onkeydown: move |e: KeyboardEvent| {
                    if e.key() == Key::Named(NamedKey::Escape) && open() {
                        e.prevent_default();
                        open.set(false);
                    }
                },
                span { class: "dropdown-label", "{name}" }
                Svg { icon: Icon::ChevronDown }
            }
            if open() {
                div { class: "dropdown-backdrop", onclick: move |_| open.set(false) }
                div { class: "dropdown-menu queue-menu", role: "listbox",
                    for (id, name, count, can) in rows {
                        div { key: "{id}",
                            class: "option queue-option",
                            class: if id == active { "active" },
                            class: if id != active && !can { "waiting" },
                            role: "option",
                            aria_selected: "{id == active}",
                            "data-queue": "{id}",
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
