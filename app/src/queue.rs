//! Adding to the play queue from anywhere: a right-click menu ("Play next",
//! "Add to queue") shown over the page, and a short message saying what was
//! added.

use std::time::Duration;

use dioxus::prelude::*;
use player::{Command, Place, PlayerHandle, Track};
use subsonic::Client;

use crate::offline::{Offline, Server, load_album, to_tracks};
use crate::{Popup, Popups, show_popup, use_client, use_player};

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
/// newer one.
#[derive(Clone, Copy)]
pub struct Toasts(pub Signal<Option<(u64, String)>>);

/// How long a message stays.
const TOAST_FOR: Duration = Duration::from_millis(2500);

impl Toasts {
    pub fn show(mut self, text: String) {
        let n = self.0.peek().as_ref().map_or(0, |(n, _)| n + 1);
        self.0.set(Some((n, text)));
        dioxus::dioxus_core::spawn_forever(async move {
            tokio::time::sleep(TOAST_FOR).await;
            if self.0.peek().as_ref().is_some_and(|(m, _)| *m == n) {
                self.0.set(None);
            }
        });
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
    let Toasts(toast) = use_context::<Toasts>();
    match toast() {
        Some((n, text)) => rsx! {
            div { key: "{n}", class: "toast", role: "status", "{text}" }
        },
        None => rsx! {},
    }
}
