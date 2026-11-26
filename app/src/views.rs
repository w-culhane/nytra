//! Screens and widgets. Layout follows soltra: one toolbar row on top (which is
//! also the window's drag area and holds the window controls), the page below,
//! and a now-playing panel at the bottom. No sidebar.

use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use player::{Command, PlaybackState, Repeat, Track};
use subsonic::{Client, Credentials, Song, StarKind};

use crate::album;
use crate::catalog::{self, Catalog};
use crate::favourites::{FavouriteBadge, FavouriteButton, Favourites};
use crate::icons::{Icon, Svg};
use crate::offline::{
    self, Background, LibrarySync, MetadataStep, Offline, Server, SyncState, load_album, to_tracks,
    tracks_from, use_offline,
};
use crate::queue::{Target, use_menus};
use crate::volume::Volume;
use crate::widgets::{Dropdown, SearchField};
use crate::{
    Form, Library, LoginForm, NowPlaying, Popup, Popups, Position, Session, View, fmt_duration,
    show_popup, sign_out, use_client, use_player,
};

// ---- Window chrome ---------------------------------------------------------

/// Top row of every screen, and the window's titlebar: the logo, `children`, a
/// drag area, `actions` right-aligned, then the window controls. Everything that
/// isn't a control drags the window (double-click maximizes): the logo, the
/// gaps, the strip along the top window edge, and any free space.
///
/// With `grow`, `children` take the free width (a search field that resizes with
/// the window, as in soltra), so there is no free space left to drag by.
#[component]
fn Toolbar(
    children: Element,
    /// A space of fixed width before `actions`, kept even when empty so the
    /// actions never move (the sync status). Empty space in it drags the window.
    status: Option<Element>,
    actions: Option<Element>,
    #[props(default)] grow: bool,
    #[props(default = true)] logo: bool,
    /// The library is away (an album or Settings in its place): main.css
    /// then shows the shell toolbar's way back instead of its library tools.
    #[props(default)]
    away: bool,
) -> Element {
    let window = dioxus::desktop::use_window();
    let (w_drag, w_dbl) = (window.clone(), window);
    rsx! {
        header { class: "toolbar", class: if away { "away" },
            onmousedown: move |e: MouseEvent| {
                if e.trigger_button() == Some(MouseButton::Primary) {
                    w_drag.drag();
                }
            },
            ondoubleclick: move |_| w_dbl.toggle_maximized(),
            if logo {
                Logo {}
            }
            // Interactive children must not start a window drag.
            div { class: "tools", class: if grow { "grow" },
                onmousedown: |e| e.stop_propagation(),
                ondoubleclick: |e| e.stop_propagation(),
                {children}
            }
            // Empty space: presses here bubble to the header and move the window.
            div { class: "drag-space" }
            if let Some(status) = status {
                div { class: "status-slot", {status} }
            }
            if let Some(actions) = actions {
                div { class: "tools actions",
                    onmousedown: |e| e.stop_propagation(),
                    ondoubleclick: |e| e.stop_propagation(),
                    {actions}
                }
            }
            WindowControls {}
        }
    }
}

#[component]
pub(crate) fn WindowControls() -> Element {
    let window = dioxus::desktop::use_window();
    let (w_min, w_max, w_close) = (window.clone(), window.clone(), window);
    rsx! {
        div { class: "window-controls",
            onmousedown: |e| e.stop_propagation(),
            ondoubleclick: |e| e.stop_propagation(),
            button { class: "icon-button flat", title: "Minimize",
                onclick: move |_| w_min.set_minimized(true), Svg { icon: Icon::Minimize } }
            button { class: "icon-button flat", title: "Maximize",
                onclick: move |_| w_max.toggle_maximized(), Svg { icon: Icon::Maximize } }
            button { class: "icon-button flat close", title: "Close",
                onclick: move |_| {
                    // Closing this way may skip CloseRequested (see main.rs).
                    crate::save_queues_before_close();
                    w_close.close();
                },
                Svg { icon: Icon::Close } }
        }
    }
}

/// The app icon (app/assets/nytra.svg). Shown as an image rather than inline SVG,
/// so several on screen at once (e.g. behind a popup) can't clash over SVG ids.
#[component]
fn Logo() -> Element {
    static URL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let svg = include_str!("../assets/nytra.svg");
        let mut url = String::from("data:image/svg+xml,");
        for c in svg.chars() {
            match c {
                '%' => url.push_str("%25"),
                '#' => url.push_str("%23"),
                '<' => url.push_str("%3C"),
                '>' => url.push_str("%3E"),
                '"' => url.push('\''),
                '\n' | '\r' => url.push(' '),
                c => url.push(c),
            }
        }
        url
    });
    // Not draggable as an image, so pressing it still moves the window.
    let src: &str = &URL;
    rsx! { img { class: "logo", src, alt: "", draggable: "false" } }
}

/// Invisible strips along the window edges/corners that hand off to the window
/// manager's native resize, since undecorated windows get no resize borders.
#[component]
pub fn ResizeHandles() -> Element {
    use dioxus::desktop::tao::window::ResizeDirection as D;
    let window = dioxus::desktop::use_window();
    let handles = [
        ("n", D::North),
        ("s", D::South),
        ("e", D::East),
        ("w", D::West),
        ("ne", D::NorthEast),
        ("nw", D::NorthWest),
        ("se", D::SouthEast),
        ("sw", D::SouthWest),
    ];
    rsx! {
        for (edge, dir) in handles {
            div {
                key: "{edge}",
                class: "resize resize-{edge}",
                onmousedown: {
                    let window = window.clone();
                    move |e: MouseEvent| {
                        e.stop_propagation();
                        if e.trigger_button() == Some(MouseButton::Primary) {
                            let _ = window.drag_resize_window(dir);
                        }
                    }
                },
            }
        }
    }
}

// ---- Popup -----------------------------------------------------------------

/// soltra's popup: the window gives way to one centered, bordered panel with a
/// heading, the details and the choices; "Close · Esc" has focus. It covers the
/// page instead of replacing it, so closing returns exactly where you were.
#[component]
pub fn PopupLayer() -> Element {
    let mut popups = use_context::<Popups>();
    let Some(popup) = popups() else {
        return rsx! {};
    };
    let player = use_player();
    let has_next = use_context::<Signal<NowPlaying>>().read().has_next();
    let mut close = move || popups.set(None);

    rsx! {
        div { class: "popup-layer",
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Named(NamedKey::Escape) {
                    e.prevent_default();
                    close();
                }
            },
            // Keeps the window movable and closable while the popup is up.
            Toolbar {}
            div { class: "popup-center",
                div { class: "popup", role: "alertdialog", aria_labelledby: "popup-title",
                    h1 { id: "popup-title", "{popup.title}" }
                    p { class: "detail", "{popup.detail}" }
                    div { class: "choices",
                        button { class: "primary close",
                            onmounted: move |e| async move { _ = e.set_focus(true).await; },
                            onclick: move |_| close(),
                            "Close · Esc"
                        }
                        if popup.playback && has_next {
                            button { class: "play-next",
                                onclick: move |_| {
                                    close();
                                    player.send(Command::Next);
                                },
                                "Play next"
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---- Login -----------------------------------------------------------------

/// Login form. Prefilled from NYTRA_SERVER / NYTRA_USER / NYTRA_PASS for dev.
/// Successful login saves the account and keyring token for the next launch.
#[component]
pub fn Login() -> Element {
    let mut session = use_context::<Session>();
    let mut view = use_context::<Signal<View>>();
    let popups = use_context::<Popups>();
    let form = use_context::<Form>();
    let LoginForm { note, .. } = form();
    let mut server = use_signal(|| form.peek().server.clone());
    let mut username = use_signal(|| form.peek().username.clone());
    // NYTRA_PASS prefills for development; it is never saved.
    let mut password = use_signal(|| std::env::var("NYTRA_PASS").unwrap_or_default());
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);

    let submit = move |e: FormEvent| {
        e.prevent_default();
        let creds = Credentials {
            server: server(),
            username: username(),
            password: password(),
        };
        spawn(async move {
            busy.set(true);
            error.set(None);
            let result = async {
                let client = Client::new(creds)?;
                client.ping().await?;
                Ok::<_, subsonic::Error>(client)
            }
            .await;
            busy.set(false);
            match result {
                Ok(c) => {
                    // Saving must outlive this form, which logging in removes
                    // (and with it any task it spawned).
                    let saved = c.clone();
                    dioxus::dioxus_core::spawn_forever(async move {
                        if let Err(e) = crate::account::save(&saved).await {
                            show_popup(
                                popups,
                                Popup {
                                    title: "Couldn't save your login".into(),
                                    detail: format!(
                                        "You'll need to sign in again next time. ({e})"
                                    ),
                                    playback: false,
                                },
                            );
                        }
                    });
                    view.set(View::Albums);
                    session.set(Some(c));
                }
                Err(e) => error.set(Some(e.describe())),
            }
        });
    };

    rsx! {
        Toolbar {}
        main { class: "page login",
            form { class: "panel", onsubmit: submit,
                h1 { Logo {} "Nytra" }
                if let Some(note) = note {
                    p { class: "note", "{note}" }
                }
                label { "Server"
                    input { placeholder: "https://music.example.com", value: "{server}",
                        oninput: move |e| server.set(e.value()) }
                }
                label { "Username"
                    input { value: "{username}", oninput: move |e| username.set(e.value()) }
                }
                label { "Password"
                    input { r#type: "password", value: "{password}",
                        oninput: move |e| password.set(e.value()) }
                }
                button { class: "primary", r#type: "submit", disabled: busy(),
                    if busy() { "Connecting…" } else { "Connect" }
                }
                if let Some(err) = error() {
                    p { class: "error", "{err}" }
                }
            }
        }
    }
}

/// While the saved login is looked up (a moment): just the window chrome.
#[component]
pub fn Blank() -> Element {
    rsx! {
        Toolbar {}
        main { class: "page" }
    }
}

// ---- Logged-in shell -------------------------------------------------------

#[component]
pub fn Shell() -> Element {
    let view = use_context::<Signal<View>>();
    let client = use_client();
    let popups = use_context::<Popups>();
    let offline = use_context_provider({
        let client = client.clone();
        move || Offline::open(&client)
    });
    let server = use_context_provider(|| Server {
        unreachable: Signal::new(false),
        refreshing: Signal::new(false),
    });
    offline::use_cover_handler(client.clone(), offline.clone(), server);
    let catalog = use_context_provider(|| {
        Signal::new(Catalog::Loading {
            done: 0,
            total: None,
            covers: None,
        })
    });
    let sync = use_context_provider(LibrarySync::new);
    use_hook(|| crate::smoke::register_shell(sync));
    use_context_provider(|| Background(dioxus::core::current_scope_id()));
    use_hook({
        let offline = offline.clone();
        || spawn(sync.refresh_saved(offline))
    });
    use_hook({
        let client = client.clone();
        || spawn(offline::watch_reconnect(client, server))
    });
    use_hook({
        let client = client.clone();
        || spawn(catalog::load(client, catalog, popups))
    });
    crate::favourites::use_favourites(client.clone(), offline.clone(), server);
    crate::now_playing::use_cover_prefetch(client.clone(), offline.clone());
    #[cfg(target_os = "linux")]
    crate::mpris::use_cover_art(offline.clone());
    crate::queue_store::use_queue_store(client, offline);
    use_album_order(catalog);
    use_context_provider(crate::keys::Keys::new);
    let library_shown = view() == View::Albums;
    rsx! {
        ShellToolbar { library_shown }
        // Sizes the queue panel from here on (app/assets/queue-fit.js).
        div { class: "workspace",
            onmounted: |_| { _ = dioxus::document::eval("window.__fitQueue?.();"); },
            main { class: "page",
                // The library stays while an album or Settings is shown in
                // its place, hidden, so going back shows it as it was, at
                // once (app/assets/grid-window.js puts the page back where
                // it was).
                div { class: "library", class: if !library_shown { "away" },
                    AlbumGrid { shown: library_shown }
                }
                match view() {
                    View::Albums => rsx! {},
                    View::Album(id) => rsx! { AlbumDetail { id } },
                    View::Settings => rsx! { Settings {} },
                }
            }
            crate::queue::QueuePanel {}
        }
        NowPlayingBar {}
        crate::now_playing::NowPlayingView {}
        crate::keys::Keyboard {}
    }
}

/// The toolbar: the library's tools (search, order, filter) or, with an album
/// or Settings in the library's place, the way back. One toolbar with both,
/// as the library stays while away: going back shows its tools in the same
/// frame as the library (grid-window.js's `returnNow`), not when the app's
/// render arrives.
#[component]
fn ShellToolbar(library_shown: bool) -> Element {
    let mut view = use_context::<Signal<View>>();
    rsx! {
        Toolbar { grow: true, away: !library_shown,
            status: rsx! { SyncIndicator {} }, actions: rsx! { ToolbarActions {} },
            LibraryTools {}
            button { class: "back", onclick: move |_| view.set(View::Albums),
                Svg { icon: Icon::Back } "Albums"
            }
        }
    }
}

#[component]
fn LibraryTools() -> Element {
    let mut library = use_context::<Signal<Library>>();
    let Library {
        order,
        query,
        favourites,
    } = library();
    // A new order starts from the top, as soltra's.
    let mut set_order = move |o: catalog::SortOrder| {
        library.write().order = o;
        _ = dioxus::document::eval("document.querySelector('main.page')?.scrollTo(0, 0);");
    };
    let direction = order.by.direction(order.reversed);
    rsx! {
        div { class: "library-tools",
            SearchField {
                value: query.clone(),
                placeholder: "Search albums…",
                on_input: move |q| library.write().query = q,
            }
            // The order, and its direction (soltra's toggle: the arrow shows
            // which way it runs; hover says so in words); then the filter.
            div { class: "sort",
                Dropdown {
                    class: "sort-by",
                    title: "Sort albums",
                    options: catalog::Sort::ALL.iter().map(|s| s.label()).collect::<Vec<_>>(),
                    selected: catalog::Sort::ALL.iter().position(|s| *s == order.by).unwrap_or(0),
                    on_select: move |i: usize| set_order(catalog::Sort::ALL[i].into()),
                }
                button { class: "icon-button sort-direction", title: "{direction}",
                    aria_label: "Reverse the order ({direction})",
                    onclick: move |_| set_order(catalog::SortOrder { reversed: !order.reversed, ..order }),
                    Svg { icon: if order.descending() { Icon::SortDescending } else { Icon::SortAscending } }
                }
                // Only favourites (pressed while on).
                button { class: "icon-button toggle favourites-only",
                    title: if favourites { "Showing favourites only (F)" } else { "Show favourites only (F)" },
                    aria_pressed: "{favourites}",
                    onclick: move |_| {
                        library.write().favourites = !favourites;
                        _ = dioxus::document::eval("document.querySelector('main.page')?.scrollTo(0, 0);");
                    },
                    Svg { icon: Icon::Heart }
                }
            }
        }
    }
}

/// Refresh, Settings and keyboard help, at the right of every toolbar, in the
/// same place.
#[component]
fn ToolbarActions() -> Element {
    let mut view = use_context::<Signal<View>>();
    let catalog = use_context::<Signal<Catalog>>();
    let client = use_client();
    let popups = use_context::<Popups>();
    let server = use_context::<Server>();
    let sync = use_context::<LibrarySync>();
    let refreshing = (server.refreshing)();
    let busy =
        matches!(catalog(), Catalog::Loading { .. }) || refreshing || (sync.state)().running();
    let in_settings = view() == View::Settings;
    rsx! {
        button { class: "icon-button", class: if refreshing { "spinning" },
            title: if refreshing { "Refreshing metadata…" } else { "Refresh library" },
            disabled: busy,
            onclick: move |_| {
                consume_context::<Background>().spawn(catalog::refresh(client.clone(), catalog, popups));
            },
            Svg { icon: Icon::Refresh }
        }
        // In Settings it shows as pressed, and takes you back to the albums.
        button { class: "icon-button toggle", title: "Settings",
            aria_pressed: "{in_settings}",
            onclick: move |_| view.set(if in_settings { View::Albums } else { View::Settings }),
            Svg { icon: Icon::Settings }
        }
        crate::keys::HelpControl {}
    }
}

// ---- Settings --------------------------------------------------------------

/// soltra-style panels; for now just the account.
#[component]
fn Settings() -> Element {
    let client = use_client();
    let session = use_context::<Session>();
    let form = use_context::<Form>();
    let player = use_player();
    let login = client.login();
    rsx! {
        div { class: "settings-page",
        OfflineSettings {}
        section { class: "panel settings",
            h2 { "Account" }
            dl {
                dt { "Server" }
                dd { "{login.server}" }
                dt { "User" }
                dd { "{login.username}" }
            }
            p { class: "muted",
                "Your password isn't stored: Nytra keeps a login token in the system keyring."
            }
            div { class: "actions",
                button { class: "danger",
                    onclick: move |_| {
                        spawn(sign_out(session, form, player.clone(), None));
                    },
                    "Sign out"
                }
            }
        }
        }
    }
}

/// The offline library's size, sync progress, and controls.
#[component]
fn OfflineSettings() -> Element {
    let client = use_client();
    let offline = use_offline();
    let sync = use_context::<LibrarySync>();
    let server = use_context::<Server>();
    let catalog = use_context::<Signal<Catalog>>();
    let waiting = (use_context::<Favourites>().waiting)();
    use_hook({
        let offline = offline.clone();
        // While a sync runs, it keeps the figures current itself.
        move || (!sync.state.peek().running()).then(|| spawn(sync.refresh_usage(offline)))
    });
    if offline.store().is_none() {
        return rsx! {
            section { class: "panel settings",
                h2 { "Offline library" }
                p { class: "muted", "The offline library couldn't be opened; see the log." }
            }
        };
    }
    let state = (sync.state)();
    let usage = (sync.usage)();
    // The whole library's size once synced: what's here plus what's left once
    // every song is known (after a metadata sync), else estimated from the
    // album list.
    let synced = match (&usage, &*catalog.read()) {
        (Some(u), _) if u.metadata_synced => Some(u.bytes + u.remaining),
        (_, Catalog::Ready(albums)) => Some(
            albums
                .iter()
                .map(|a| u64::from(a.duration) * u64::from(offline::OPUS_KBPS) * 125)
                .sum(),
        ),
        _ => None,
    };
    let mut status = sync_status(&state, (server.refreshing)(), (sync.metadata)())
        .or_else(|| {
            (sync.skipped)().map(|(n, why)| match n {
                1 => format!("1 song skipped: {why}"),
                _ => format!("{} songs skipped, e.g. {why}", count(n)),
            })
        })
        .or_else(|| {
            usage
                .as_ref()
                .filter(|u| u.metadata_synced && u.songs > 0 && u.offline == u.songs)
                .map(|_| "Up to date".to_owned())
        })
        .or_else(|| {
            usage.as_ref().filter(|u| u.metadata_synced).map(|u| {
                format!(
                    "{} of {} songs downloaded",
                    count(u.offline),
                    count(u.songs)
                )
            })
        })
        .unwrap_or_default();
    // Idle, when the files were last synced (replaced while one runs).
    let mut transfer = match usage.as_ref() {
        Some(u) => match u.last_file_sync {
            Some(at) => format!("Last synced {}", ago(at)),
            None => "Not synced yet".to_owned(),
        },
        None => String::new(),
    };
    let mut tracks = Vec::new();
    if let SyncState::Downloading { done, total, .. } = state {
        let activity = (sync.download_activity)();
        let remaining = total - done;
        status = if remaining == 0 && activity.covers_remaining > 0 {
            match activity.covers_remaining {
                1 => "Downloading cover art · 1 cover left".into(),
                n => format!("Downloading cover art · {} covers left", count(n)),
            }
        } else {
            format!(
                "{} songs downloaded · {} skipped · {} remaining",
                count(done - activity.skipped),
                count(activity.skipped),
                count(remaining)
            )
        };
        transfer = if activity.reconnecting {
            "Connection lost · waiting for the server…".into()
        } else if remaining == 0 && activity.covers_remaining == 0 {
            "Finishing sync…".into()
        } else if activity.waiting {
            "Waiting for data…".into()
        } else if activity.bytes_per_second > 0 {
            format!("{}/s", fmt_bytes(activity.bytes_per_second))
        } else {
            "Measuring transfer speed…".into()
        };
        if let Some(eta) = activity.eta {
            let minutes = eta.as_secs().div_ceil(60);
            let left = match minutes {
                _ if eta.as_secs() < 60 => "Less than a minute left".into(),
                1..60 => format!("About {minutes} min left"),
                n if n % 60 == 0 => format!("About {} h left", n / 60),
                _ => format!("About {} h {} min left", minutes / 60, minutes % 60),
            };
            transfer.push_str(" · ");
            transfer.push_str(&left);
        }
        tracks = activity.tracks;
    }
    // During downloads, from the bytes the sync reports (no disk walk).
    let local = match state {
        SyncState::Downloading { bytes, .. } => Some(bytes),
        _ => usage.as_ref().map(|u| u.bytes),
    };
    // Shown empty until both sizes are known, so it doesn't pop in.
    let pct = match (local, synced) {
        (Some(local), Some(synced)) if synced > 0 => {
            (local as f64 / synced as f64 * 100.0).min(100.0)
        }
        _ => 0.0,
    };
    let slots = tracks
        .into_iter()
        .chain(std::iter::repeat(None))
        .take(offline::SYNC_PARALLEL)
        .enumerate();
    rsx! {
        section { class: "panel settings offline-settings",
            h2 { "Offline library" }
            dl {
                dt { "Local" }
                dd { class: "offline-local",
                    {local.map_or("…".into(), fmt_bytes)}
                    if let Some(synced) = synced {
                        " of about {fmt_bytes(synced)}"
                    }
                }
            }
            div { class: "progress", role: "progressbar", aria_label: "Offline storage",
                aria_valuemin: "0", aria_valuemax: "100", aria_valuenow: "{pct:.0}",
                div { class: "bar", style: "width: {pct}%" }
            }
            div { class: "sync-details",
                p { class: "sync-status muted", title: "{status}", "{status}" }
                p { class: "sync-transfer muted", title: "{transfer}", "{transfer}" }
                if waiting > 0 {
                    p { class: "favourites-waiting muted",
                        if waiting == 1 {
                            "1 change to your favourites waiting to be sent"
                        } else {
                            "{count(waiting)} changes to your favourites waiting to be sent"
                        }
                    }
                }
                div { class: "sync-tracks",
                    for (slot, track) in slots {
                        div { key: "{slot}", class: "sync-track",
                            SyncTrackProgress { track }
                        }
                    }
                }
            }
            div { class: "actions",
                button { class: "primary sync-now",
                    disabled: state.running() || (server.refreshing)(),
                    onclick: move |_| {
                        consume_context::<Background>().spawn(offline::run_sync(client.clone(), offline.clone(), sync, server, catalog));
                    },
                    "Sync"
                }
                if state.running() || (server.refreshing)() {
                    button { class: "stop-sync", onclick: move |_| sync.stop(), "Stop" }
                }
            }
        }
    }
}

#[component]
fn SyncTrackProgress(track: Option<library::TrackDownload>) -> Element {
    let Some(track) = track else {
        // A free slot: an empty bar with placeholders, the same size as a busy one.
        return rsx! {
            span { class: "sync-track-title muted", "Idle" }
            div { class: "progress sync-track-progress", aria_hidden: "true",
                div { class: "bar", style: "width: 0%" }
            }
            span { class: "sync-track-bytes muted", aria_hidden: "true", "—" }
        };
    };
    let title = track.title.as_str();
    let pct = track.percent();
    let received = fmt_bytes(track.received_bytes);
    let detail = match (pct, track.size) {
        (Some(pct), Some(library::DownloadSize::Estimated(_))) => {
            format!("~{:.0}% · {received}", pct.floor())
        }
        (Some(pct), _) => format!("{:.0}% · {received}", pct.floor()),
        _ if track.received_bytes == 0 => "Waiting…".into(),
        _ => received,
    };
    let fill = pct.map(|pct| format!("width: {pct}%"));
    rsx! {
        span { class: "sync-track-title", title, "{title}" }
        div {
            class: "progress sync-track-progress",
            class: if pct.is_none() { "indeterminate" },
            role: "progressbar", aria_label: title, aria_valuetext: "{detail}",
            aria_valuemin: "0", aria_valuemax: "100",
            aria_valuenow: pct.map(|n| format!("{:.0}", n.floor())),
            div { class: "bar", style: fill }
        }
        span { class: "sync-track-bytes muted", title: "{detail}", "{detail}" }
    }
}

/// What's syncing, in a few words: a metadata sync (`refreshing`, with songs
/// listed so far) or the file sync's state. `None` when nothing is.
fn sync_status(state: &SyncState, refreshing: bool, metadata: MetadataStep) -> Option<String> {
    match state {
        SyncState::Downloading { done, total, .. } => Some(format!(
            "Downloading {} of {}…",
            count(*done),
            count(*total)
        )),
        SyncState::Failed(why) => Some(format!("Sync stopped: {why}")),
        SyncState::Preparing => Some("Preparing downloads…".into()),
        _ if refreshing || *state == SyncState::Listing => Some(match metadata {
            MetadataStep::Starting => "Refreshing metadata…".to_owned(),
            MetadataStep::Songs { done, total } => format!(
                "Refreshing metadata… {} of {} songs",
                count(done),
                count(total)
            ),
            MetadataStep::Saving => "Saving metadata…".to_owned(),
        }),
        _ => None,
    }
}

/// In every toolbar's status slot while something syncs: "Refreshing…" during a
/// metadata sync, "Syncing 120 / 5,784" (with a progress fill) during a file
/// sync, which it can stop, and "Sync stopped" after one failed. Opens
/// Settings, which has the details.
#[component]
fn SyncIndicator() -> Element {
    let sync = use_context::<LibrarySync>();
    let server = use_context::<Server>();
    let mut view = use_context::<Signal<View>>();
    let state = (sync.state)();
    let refreshing = (server.refreshing)();
    let metadata = (sync.metadata)();
    let detail = sync_status(&state, refreshing, metadata).unwrap_or_default();
    // The label, and how far along (`None`: under way, amount unknown).
    let (label, progress) = match &state {
        SyncState::Downloading { done, total, .. } => (
            format!("Syncing {} / {}", count(*done), count(*total)),
            (*total > 0).then(|| (*done as f64 / *total as f64).min(1.0)),
        ),
        SyncState::Failed(_) => {
            return rsx! {
                div { class: "sync-pill failed", role: "status",
                    onmousedown: |e| e.stop_propagation(),
                    ondoubleclick: |e| e.stop_propagation(),
                    button { class: "sync-pill-main", title: "{detail}",
                        onclick: move |_| view.set(View::Settings),
                        Svg { icon: Icon::Warning }
                        span { class: "sync-pill-label", "Sync stopped" }
                    }
                }
            };
        }
        SyncState::Preparing => ("Preparing downloads…".into(), None),
        _ if refreshing || state == SyncState::Listing => match metadata {
            MetadataStep::Songs { done, total } => (
                format!("Refreshing {} / {}", count(done), count(total)),
                metadata.fraction(),
            ),
            MetadataStep::Saving => ("Saving metadata…".to_owned(), None),
            MetadataStep::Starting => ("Refreshing…".to_owned(), None),
        },
        // Nothing syncing: the same space says whether the server is reachable.
        _ if (server.unreachable)() => {
            return rsx! {
                span { class: "offline-badge",
                    title: "Can't reach the server: showing the saved library",
                    Svg { icon: Icon::Offline }
                    "Offline"
                }
            };
        }
        _ => return rsx! {},
    };
    rsx! {
        div { class: "sync-pill running", role: "status",
            // A control, not part of the titlebar's drag area.
            onmousedown: |e| e.stop_propagation(),
            ondoubleclick: |e| e.stop_propagation(),
            button { class: "sync-pill-main", title: "{detail}",
                onclick: move |_| view.set(View::Settings),
                ProgressRing { progress }
                span { class: "sync-pill-label", "{label}" }
            }
            button { class: "sync-pill-stop", title: "Stop syncing",
                onclick: move |_| sync.stop(),
                Svg { icon: Icon::Stop }
            }
        }
    }
}

/// A small circle that fills clockwise with `progress` (0 to 1); `None`
/// turns a short arc instead: under way, amount unknown.
#[component]
fn ProgressRing(progress: Option<f64>) -> Element {
    // r = 6 in a 16 × 16 box.
    const CIRCUMFERENCE: f64 = 2.0 * std::f64::consts::PI * 6.0;
    let arc = progress.map_or(CIRCUMFERENCE / 4.0, |p| p.clamp(0.0, 1.0) * CIRCUMFERENCE);
    rsx! {
        svg { class: "progress-ring", class: if progress.is_none() { "indeterminate" },
            view_box: "0 0 16 16", width: "14", height: "14",
            role: "progressbar",
            "aria-valuemin": "0", "aria-valuemax": "100",
            "aria-valuenow": progress.map(|p| format!("{:.0}", p * 100.0)),
            circle { class: "track", cx: "8", cy: "8", r: "6" }
            circle { class: "arc", cx: "8", cy: "8", r: "6",
                stroke_dasharray: "{arc:.2} {CIRCUMFERENCE:.2}",
            }
        }
    }
}

/// 1234567 → "1.2 MB" (decimal units, as file managers show them).
fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{n} bytes"),
        _ if v < 10.0 => format!("{v:.1} {}", UNITS[unit]),
        _ => format!("{v:.0} {}", UNITS[unit]),
    }
}

// ---- Album grid ------------------------------------------------------------

/// The albums shown, as indices into the catalog, in order: searched,
/// filtered and sorted locally (instant, as soltra's library).
#[derive(Clone, Copy)]
pub struct AlbumOrder(pub Memo<Vec<usize>>);

fn use_album_order(catalog: Signal<Catalog>) {
    let library = use_context::<Signal<Library>>();
    let starred = use_context::<Favourites>().starred;
    let order = use_memo(move || match &*catalog.read() {
        Catalog::Ready(albums) => {
            let l = library.read();
            let only = l
                .favourites
                .then(|| crate::favourites::albums(&starred.read()));
            catalog::arrange(albums, l.order, &l.query, only.as_ref())
        }
        _ => Vec::new(),
    });
    use_context_provider(|| AlbumOrder(order));
}

/// Which albums of [`AlbumOrder`] the grid renders: those in view and a
/// screen either side, as app/assets/grid-window.js reports them.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
struct GridWindow {
    first: usize,
    count: usize,
}

/// Until the script has measured the grid: enough to fill a screen.
const FIRST_WINDOW: GridWindow = GridWindow {
    first: 0,
    count: 60,
};

/// Feeds grid-window.js's reports to `window` until the grid goes.
async fn listen_grid_window(mut window: Signal<GridWindow>) {
    loop {
        // As keys.rs's listener: the script holds on to `dioxus`, so the page
        // keeps this eval's channel (WORKAROUND(dioxus-eval-gc) in smoke.rs);
        // if it's lost anyway, listen again.
        let mut eval = dioxus::document::eval(
            "window.__grid.listen(m => dioxus.send(m)); await new Promise(() => {});",
        );
        loop {
            match eval.recv::<GridWindow>().await {
                Ok(w) => {
                    if *window.peek() != w {
                        window.set(w);
                    }
                }
                Err(e) => {
                    tracing::warn!("album grid: lost the window channel ({e}); listening again");
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The whole library, a window of it at a time: only the albums in view and
/// a screen either side are on the page, so neither scrolling nor showing it
/// costs anything for the rest (app/assets/grid-window.js keeps the space
/// for them and says which to render). Kept while the library is away
/// (`shown` false): its grid then isn't `.grid`, so nothing looking for the
/// album grid finds it hidden.
#[component]
fn AlbumGrid(shown: bool) -> Element {
    let client = use_client();
    let library = use_context::<Signal<Library>>();
    let popups = use_context::<Popups>();
    let catalog = use_context::<Signal<Catalog>>();
    let saved = (use_context::<LibrarySync>().saved)();
    let offline_now = (use_context::<Server>().unreachable)();
    let starred = (use_context::<Favourites>().starred)();
    let AlbumOrder(order) = use_context::<AlbumOrder>();
    let window = use_signal(|| FIRST_WINDOW);
    // The card under the pointer, and the one last given focus: only they
    // have their overlays (see AlbumCard).
    let hovered = use_signal(|| None::<String>);
    let focused = use_signal(|| None::<String>);
    use_hook(|| spawn(listen_grid_window(window)));
    use_drop(|| {
        _ = dioxus::document::eval("window.__grid?.listen(null);");
    });

    let albums = match catalog() {
        Catalog::Loading {
            done,
            total,
            covers,
        } => return rsx! { LibraryLoading { done, total, covers } },
        Catalog::Failed => {
            return rsx! {
                LoadFailed {
                    what: "the library",
                    on_retry: move |_| {
                        consume_context::<Background>().spawn(catalog::refresh(client.clone(), catalog, popups));
                    },
                }
            };
        }
        Catalog::Ready(albums) => albums,
    };
    let order = order.read();
    if order.is_empty() {
        let none = if library.read().favourites && library.read().query.trim().is_empty() {
            "No favourites yet. Add albums and songs with their ♥ buttons, or f."
        } else {
            "No albums found."
        };
        return rsx! { p { class: "empty muted", "{none}" } };
    }
    let n = order.len();
    let GridWindow { first, count } = window();
    let first = first.min(n);
    let end = first.saturating_add(count).min(n);

    rsx! {
        // Its height, and the grid's padding above the first album rendered,
        // are grid-window.js's: the space every album takes.
        div { class: "grid-window", "data-count": "{n}",
            div { class: if shown { "grid" } else { "grid-away" },
                class: if offline_now { "offline" },
                "data-first": "{first}",
                for (index, album) in (first..end).map(|i| (i, &albums[order[i]])) {
                    AlbumCard {
                        key: "{album.id}",
                        index,
                        overlays: hovered.read().as_ref() == Some(&album.id)
                            || focused.read().as_ref() == Some(&album.id),
                        hovered,
                        focused,
                        id: album.id.clone(),
                        name: album.name.clone(),
                        artist: album.artist.clone(),
                        cover: album.cover_art.clone(),
                        starred: starred.albums.contains(&album.id),
                        saved: saved.contains(&album.id),
                    }
                }
            }
        }
    }
}

/// One album in the grid. Its own component, with only what it shows: when
/// the grid renders again (a search, a saved badge, a heart), cards whose
/// props are the same don't.
#[component]
fn AlbumCard(
    /// Its place in the whole grid ([`AlbumOrder`]), for the keyboard.
    index: usize,
    /// Its Play and Add to queue buttons, over the cover: only on the card
    /// under the pointer or last given focus (they're a third of a card's
    /// elements, and each card scrolled into the window makes them).
    overlays: bool,
    hovered: Signal<Option<String>>,
    focused: Signal<Option<String>>,
    id: String,
    name: String,
    artist: Option<String>,
    cover: Option<String>,
    starred: bool,
    saved: bool,
) -> Element {
    let client = use_client();
    let mut view = use_context::<Signal<View>>();
    let popups = use_context::<Popups>();
    let menus = use_menus();
    let target = Target::Album {
        id: id.clone(),
        name: name.clone(),
    };
    let (mut hovered, mut focused) = (hovered, focused);
    rsx! {
        div { class: "card album", tabindex: "0",
            // The keyboard's selection (app/assets/keys.js).
            "data-album": "{id}",
            "data-index": "{index}",
            onmouseenter: {
                let id = id.clone();
                move |_| hovered.set(Some(id.clone()))
            },
            onmouseleave: {
                let id = id.clone();
                move |_| {
                    if hovered.peek().as_ref() == Some(&id) {
                        hovered.set(None);
                    }
                }
            },
            // Kept when focus leaves: going from the card to its own buttons
            // must not take them away (CSS hides them on a card without it).
            onfocusin: {
                let id = id.clone();
                move |_| {
                    if focused.peek().as_ref() != Some(&id) {
                        focused.set(Some(id.clone()));
                    }
                }
            },
            onclick: {
                let id = id.clone();
                move |_| view.set(View::Album(id.clone()))
            },
            oncontextmenu: {
                let target = target.clone();
                move |e: MouseEvent| menus.open(&e, target.clone())
            },
            div { class: "art",
                // Not lazy: the cards a screen either side are there so
                // their covers are ready before they scroll into view.
                Cover { cover, lazy: false }
                if overlays {
                    button { class: "play-overlay", title: "Play",
                        onclick: {
                            let (client, id) = (client.clone(), id.clone());
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                spawn(play_album(client.clone(), popups, id.clone(), false));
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
                    span { {artist.unwrap_or_default()} }
                    if starred { FavouriteBadge {} }
                    if saved { SavedBadge {} }
                }
            }
        }
    }
}

/// soltra's first-load screen: centered title, a bar filling as albums arrive,
/// and the count.
#[component]
fn LibraryLoading(done: usize, total: Option<usize>, covers: Option<(usize, usize)>) -> Element {
    // The covers' step, once the albums are in, gets a bar of its own.
    let (done, total) = match covers {
        Some((fetched, of)) => (fetched, Some(of)),
        None => (done, total),
    };
    let pct = match total {
        Some(t) if t > 0 => (done as f64 / t as f64 * 100.0).min(100.0),
        _ => 0.0,
    };
    rsx! {
        div { class: "library-loading",
            h2 { "Loading library…" }
            div { class: "progress", role: "progressbar",
                aria_valuemin: "0", aria_valuemax: "100", aria_valuenow: "{pct:.0}",
                div { class: "bar", style: "width: {pct}%" }
            }
            p { class: "muted count",
                if let Some((fetched, of)) = covers {
                    match of - fetched {
                        1 => "Loading covers · 1 left".to_owned(),
                        left => format!("Loading covers · {} left", count(left)),
                    }
                } else if let Some(t) = total {
                    "{count(done)} of {count(t)} albums"
                }
            }
        }
    }
}

/// How long ago Unix time `at` was, e.g. "5 min ago".
fn ago(at: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    ago_from(now, at)
}

fn ago_from(now: i64, at: i64) -> String {
    let secs = (now - at).max(0);
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        86400..172800 => "yesterday".to_owned(),
        _ => format!("{} days ago", secs / 86400),
    }
}

/// 4321 → "4,321".
fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---- Album page ------------------------------------------------------------

#[component]
fn AlbumDetail(id: String) -> Element {
    let client = use_client();
    let now_playing = use_context::<Signal<NowPlaying>>();
    let playing_id = now_playing.read().track.as_ref().map(|t| t.song.id.clone());
    let menus = use_menus();
    let popups = use_context::<Popups>();
    let offline = use_offline();
    let server = use_context::<Server>();
    let sync = use_context::<LibrarySync>();
    let mut loaded = use_resource({
        let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
        move || {
            let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
            async move { load_album(&client, &offline, Some(server), &id).await }
        }
    });

    use_effect(move || {
        if let Some(Err(e)) = &*loaded.read() {
            show_popup(popups, Popup::load("Couldn't load this album", e));
        }
    });

    // Which songs are synced, looked up (SQLite, and a check that each file
    // is there) only when the album loads or the saved songs change (every
    // few seconds during a file sync, after a Refresh).
    let files = use_memo({
        let offline = offline.clone();
        move || {
            let _ = (sync.saved)();
            let binding = loaded.read();
            let Some(Ok(a)) = &*binding else {
                return Vec::new();
            };
            a.song
                .iter()
                .map(|s| offline.store().and_then(|store| store.local_uri(&s.id)))
                .collect::<Vec<_>>()
        }
    });

    let binding = loaded.read();
    let a = match &*binding {
        // Shown only if loading takes a moment (CSS delay), so fast loads don't flash.
        None => return rsx! { div { class: "page-loading muted", "Loading album…" } },
        Some(Err(_)) => {
            return rsx! { LoadFailed { what: "this album", on_retry: move |_| loaded.restart() } };
        }
        Some(Ok(a)) => a,
    };
    let files = files.read();
    let tracks = tracks_from(&client, &a.song, &files);
    // Songs not synced yet can't play while the server is unreachable.
    let offline_now = (server.unreachable)();
    let artist_column = album::artist_column(a);
    // Each plays in a new queue named after the album, unless the queue
    // played came from it (see queues::play).
    let (name, source) = (a.album.name.clone(), Some(format!("album:{}", a.album.id)));
    let play_from = {
        let (tracks, name, source) = (tracks.clone(), name.clone(), source.clone());
        move |start: usize| crate::queues::play(tracks.clone(), start, None, &name, source.clone())
    };
    let play = {
        let tracks = tracks.clone();
        move |shuffle: bool| {
            let (tracks, name, source) = (tracks.clone(), name.clone(), source.clone());
            move |_| {
                // Play is in album order; Shuffle turns shuffle on and starts
                // anywhere. Either way the bar's shuffle button shows which.
                let start = if shuffle {
                    (catalog::seed() % tracks.len().max(1) as u64) as usize
                } else {
                    0
                };
                crate::queues::play(tracks.clone(), start, Some(shuffle), &name, source.clone());
            }
        }
    };
    // Above the title, the release type as a colour-coded badge and the year;
    // below the tags, short facts that suit the narrow column: when it came
    // out, the label, and its size.
    let release = album::release_label(&a.album);
    let year = album::year(&a.album);
    let genres = album::genres(&a.album);
    let n = a.album.song_count;
    let mut facts = album::release_lines(&a.album);
    facts.push(format!(
        "{n} {} · {}",
        if n == 1 { "track" } else { "tracks" },
        album::length(a.album.duration, n),
    ));
    let columns = if artist_column { 6 } else { 5 };

    // Side by side: the release on the left stays put while the tracks scroll.
    rsx! {
        div { class: "album-page",
            // The cover's colours as a wash behind the page, made of
            // gradients (app/assets/backdrop.js) from the grid's copy (as the
            // grid asks for it), which the webview likely has already.
            if let Some(cover) = &a.album.cover_art {
                div { key: "{cover}", class: "album-backdrop",
                    "data-wash": offline::cover_src(cover, 300, None),
                }
            }
            div { class: "album-side",
                Cover { cover: a.album.cover_art.clone(), size: 600, placeholder: 300 }
                div { class: "album-info",
                    div { class: "album-heading",
                        if release.is_some() || year.is_some() {
                            div { class: "album-kicker",
                                if let Some(release) = release {
                                    span { class: "release-type {release.to_ascii_lowercase()}", "{release}" }
                                }
                                if let Some(year) = year { span { "{year}" } }
                            }
                        }
                        h1 { "{a.album.name}" }
                        if let Some(artist) = &a.album.artist {
                            div { class: "album-artist", "{artist}" }
                        }
                    }
                    if !genres.is_empty() {
                        div { class: "tags",
                            for g in genres {
                                span { class: "tag", "{g}" }
                            }
                        }
                    }
                    div { class: "album-facts muted",
                        for line in facts {
                            div { "{line}" }
                        }
                    }
                    div { class: "actions",
                        button { class: "primary play-album", onclick: play(false), Svg { icon: Icon::Play } "Play" }
                        button { class: "shuffle-album", onclick: play(true), Svg { icon: Icon::Shuffle } "Shuffle" }
                        button { class: "enqueue-album",
                            onclick: {
                                let (client, id, name) = (client.clone(), a.album.id.clone(), a.album.name.clone());
                                move |_| crate::queue::enqueue(client.clone(), Target::Album { id: id.clone(), name: name.clone() })
                            },
                            Svg { icon: Icon::AddToQueue }
                            "Add to queue"
                        }
                        FavouriteButton { kind: StarKind::Album, id: a.album.id.clone(),
                            class: "icon-button favourite-album" }
                    }
                }
            }
            section { class: "panel album-tracks",
                table { class: "tracks", class: if offline_now { "offline" },
                    // Fixed layout takes widths from the first row, which may be a
                    // disc heading spanning them all, so the columns set them.
                    colgroup {
                        col { class: "num" }
                        col { class: "title" }
                        if artist_column { col { class: "artist" } }
                        col { class: "fav" }
                        col { class: "saved" }
                        col { class: "dur" }
                    }
                    for disc in album::discs(a) {
                        if let Some(heading) = disc.heading {
                            tr { key: "{heading}", class: "disc",
                                td { colspan: columns, "{heading}" }
                            }
                        }
                        for (i, s) in disc.songs {
                            TrackRow { key: "{s.id}",
                                index: i,
                                song: s.clone(),
                                album_id: a.album.id.clone(),
                                guest: if artist_column { None } else { album::guest(s, a.album.artist.as_deref()) },
                                artist_column,
                                playing: playing_id.as_deref() == Some(s.id.as_str()),
                                saved: files.get(i).is_some_and(Option::is_some),
                                unavailable: offline_now && files.get(i).is_none_or(Option::is_none),
                                on_play: {
                                    let play_from = play_from.clone();
                                    move |_| play_from(i)
                                },
                                on_menu: {
                                    let target = one_track(&tracks, i, s, &a.album.id);
                                    move |e: MouseEvent| menus.open(&e, target.clone())
                                },
                                on_enqueue: {
                                    let (client, target) = (client.clone(), one_track(&tracks, i, s, &a.album.id));
                                    move |_| crate::queue::enqueue(client.clone(), target.clone())
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Track `i` of an album (`tracks` as played, `song` as listed), for its menu
/// and its add button.
fn one_track(tracks: &[Track], i: usize, song: &Song, album: &str) -> Target {
    Target::Tracks {
        tracks: tracks.get(i).cloned().into_iter().collect(),
        name: song.title.clone(),
        from: Some(crate::queue::InAlbum {
            album: album.to_owned(),
            index: i,
        }),
    }
}

/// Marks an album or track kept on this computer. Muted, as every one is once
/// the library is synced; in the accent colour while offline, when it says
/// what will play.
#[component]
fn SavedBadge() -> Element {
    rsx! {
        span { class: "saved-badge", title: "Saved on this computer",
            role: "img", aria_label: "Saved on this computer",
            Svg { icon: Icon::Saved }
        }
    }
}

/// One track: number (a play button on hover), title with any guest artist, the
/// artist when the album has an artist column, and duration (an add-to-queue
/// button beside it on hover). Double-click plays.
#[component]
fn TrackRow(
    /// Its place in the album, which the keyboard's selection names.
    index: usize,
    song: Song,
    album_id: String,
    guest: Option<String>,
    artist_column: bool,
    playing: bool,
    /// Downloaded: plays without the server.
    saved: bool,
    /// Not synced yet, and the server can't be reached.
    unavailable: bool,
    on_play: EventHandler<()>,
    /// Right-click: the queue menu.
    on_menu: EventHandler<MouseEvent>,
    /// Its add-to-queue button.
    on_enqueue: EventHandler<()>,
) -> Element {
    rsx! {
        // Selectable from the keyboard (j/k), not a Tab stop.
        tr { class: if playing { "playing" }, class: if unavailable { "unavailable" },
            tabindex: "-1", "data-track": "{index}",
            title: if unavailable { "Not synced yet: can't play while offline" },
            ondoubleclick: move |_| on_play.call(()),
            oncontextmenu: move |e| on_menu.call(e),
            td { class: "num",
                span { class: "n", {song.track.map(|t| t.to_string()).unwrap_or_default()} }
                button { class: "row-play", title: "Play", onclick: move |_| on_play.call(()),
                    Svg { icon: Icon::Play }
                }
            }
            td { class: "title",
                "{song.title}"
                if let Some(guest) = &guest {
                    span { class: "guest muted", "{guest}" }
                }
            }
            if artist_column {
                td { class: "muted artist", {song.artist.clone().unwrap_or_default()} }
            }
            td { class: "fav",
                FavouriteButton { kind: StarKind::Song, id: song.id.clone(), album: Some(album_id),
                    class: "row-favourite" }
            }
            td { class: "saved", if saved { SavedBadge {} } }
            td { class: "muted dur",
                button { class: "row-enqueue", title: "Add to queue",
                    // Not a double-click on the row (which plays it).
                    ondoubleclick: |e| e.stop_propagation(),
                    onclick: move |_| on_enqueue.call(()),
                    Svg { icon: Icon::AddToQueue }
                }
                {fmt_duration(song.duration.unwrap_or(0))}
            }
        }
    }
}

/// Plays album `id`: in album order, or shuffled from anywhere in it.
pub(crate) async fn play_album(client: Client, popups: Popups, id: String, shuffle: bool) {
    let offline = try_consume_context::<Offline>().unwrap_or(Offline(None));
    let server = try_consume_context::<Server>();
    match load_album(&client, &offline, server, &id).await {
        Ok(a) => {
            // As the album page's Play and Shuffle buttons.
            let start = if shuffle {
                (catalog::seed() % a.song.len().max(1) as u64) as usize
            } else {
                0
            };
            crate::queues::play(
                to_tracks(&client, &offline, &a.song),
                start,
                Some(shuffle),
                &a.album.name,
                Some(format!("album:{}", a.album.id)),
            );
        }
        Err(e) => show_popup(popups, Popup::load("Couldn't load this album", &e)),
    }
}

/// What a page shows after its load failed (the popup explained why).
#[component]
fn LoadFailed(what: &'static str, on_retry: EventHandler<()>) -> Element {
    rsx! {
        div { class: "load-failed",
            p { class: "muted", "Couldn't load {what}." }
            button { onclick: move |_| on_retry.call(()), "Retry" }
        }
    }
}

/// `album` names an album whose cover may stand in when offline.
#[component]
pub(crate) fn Cover(
    cover: Option<String>,
    #[props(default = 300)] size: u32,
    #[props(default)] album: Option<String>,
    /// A smaller size the app likely has already (the grid's, the bar's),
    /// shown at once behind this one: the server can take a second or more
    /// to make a size it hasn't before, and this one paints over it when it
    /// arrives.
    #[props(default)]
    placeholder: Option<u32>,
    /// Loaded only once near the view (the default). Not lazy: loaded at once
    /// and decoded as it's drawn, so it never shows blank while its pixels
    /// are decoded again (the album grid, where decoding them in the
    /// background made covers flicker while scrolling quickly).
    #[props(default = true)]
    lazy: bool,
) -> Element {
    match cover {
        Some(id) => {
            let behind = placeholder.map(|p| {
                format!(
                    "background-image: url('{}');",
                    offline::cover_src(&id, p, album.as_deref())
                )
            });
            rsx! {
                img { class: "cover", draggable: "false",
                    loading: if lazy { "lazy" } else { "eager" },
                    decoding: if lazy { "auto" } else { "sync" },
                    src: offline::cover_src(&id, size, album.as_deref()),
                    style: behind,
                }
            }
        }
        None => rsx! { div { class: "cover placeholder" } },
    }
}

// ---- Now playing -----------------------------------------------------------

#[component]
fn NowPlayingBar() -> Element {
    let np = use_context::<Signal<NowPlaying>>();
    let NowPlaying { track, .. } = np();
    let crate::queue::QueueOpen(mut queue_open) = use_context();
    let crate::now_playing::NowPlayingOpen(mut view_open) = use_context();
    let idle = track.is_none();

    rsx! {
        footer { class: "now-playing panel", class: if idle { "idle" },
            div { class: "np-info",
                if let Some(t) = &track {
                    // The cover and title open the now playing view.
                    button { class: "np-open", title: "Now playing",
                        onclick: move |_| view_open.set(true),
                        Cover { cover: t.song.cover_art.clone(), size: 96, album: t.song.album_id.clone() }
                        div { class: "np-text",
                            div { class: "title", title: "{t.song.title}", "{t.song.title}" }
                            div { class: "muted",
                                {t.song.artist.clone().unwrap_or_default()}
                                if let Some(album) = &t.song.album { " · {album}" }
                            }
                        }
                    }
                    FavouriteButton { kind: StarKind::Song, id: t.song.id.clone(), album: t.song.album_id.clone(),
                        class: "icon-button flat np-favourite" }
                }
            }
            div { class: "np-center",
                PlaybackControls {}
                SeekBar { duration: track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) }
            }
            div { class: "np-volume",
                button { class: "icon-button flat toggle queue-toggle", title: "Queue",
                    aria_pressed: "{queue_open}",
                    onclick: move |_| queue_open.toggle(),
                    Svg { icon: Icon::Queue }
                }
                VolumeControl {}
            }
        }
    }
}

/// Shuffle, previous, play/pause, next and repeat: the bar's, and the now
/// playing view's.
#[component]
pub(crate) fn PlaybackControls() -> Element {
    let np = use_context::<Signal<NowPlaying>>();
    let player = use_player();
    let NowPlaying {
        track,
        state,
        queue,
    } = np();
    let (shuffle, repeat) = (queue.shuffle(), queue.repeat());
    let (repeat_title, next_repeat) = match repeat {
        Repeat::Off => ("Repeat: off", Repeat::All),
        Repeat::All => ("Repeat: all", Repeat::One),
        Repeat::One => ("Repeat: this track", Repeat::Off),
    };
    let send = move |cmd: Command| {
        let player = player.clone();
        move |_| player.send(cmd.clone())
    };
    let idle = track.is_none();
    rsx! {
        div { class: "np-controls",
            button { class: "icon-button flat toggle mode shuffle", title: "Shuffle",
                aria_pressed: "{shuffle}",
                onclick: send(Command::SetShuffle(!shuffle)), Svg { icon: Icon::Shuffle } }
            button { class: "icon-button", title: "Previous", disabled: idle,
                onclick: send(Command::Previous), Svg { icon: Icon::SkipBack } }
            button { class: "icon-button primary play", title: "Play/Pause", disabled: idle,
                onclick: send(Command::TogglePause),
                if matches!(state, PlaybackState::Playing | PlaybackState::Loading) {
                    Svg { icon: Icon::Pause }
                } else {
                    Svg { icon: Icon::Play }
                }
            }
            button { class: "icon-button", title: "Next", disabled: idle,
                onclick: send(Command::Next), Svg { icon: Icon::SkipForward } }
            button { class: "icon-button flat toggle mode repeat", title: repeat_title,
                aria_pressed: "{repeat != Repeat::Off}",
                onclick: send(Command::SetRepeat(next_repeat)),
                if repeat == Repeat::One { Svg { icon: Icon::RepeatOne } } else { Svg { icon: Icon::Repeat } }
            }
        }
    }
}

/// Mute and the volume slider: the bar's, and the now playing view's.
#[component]
pub(crate) fn VolumeControl() -> Element {
    let player = use_player();
    let mut volume = use_context::<Signal<Volume>>();
    let Volume { level, muted } = volume();
    // Muted shows as an empty slider; the level comes back on unmuting.
    let shown = if muted { 0.0 } else { level };
    rsx! {
        button { class: "icon-button flat mute", title: if muted { "Unmute" } else { "Mute" },
            aria_pressed: "{muted}",
            onclick: {
                let player = player.clone();
                move |_| {
                    volume.write().muted = !muted;
                    player.send(Command::SetMuted(!muted));
                }
            },
            if shown == 0.0 { Svg { icon: Icon::Muted } } else { Svg { icon: Icon::Volume } }
        }
        input {
            class: "slider volume", r#type: "range", min: "0", max: "1", step: "0.01",
            title: "Volume: {shown * 100.0:.0}%",
            value: "{shown}", style: "--fill: {shown * 100.0}%",
            oninput: move |e| {
                if let Ok(v) = e.value().parse::<f32>() {
                    volume.set(Volume { level: v, muted: false });
                    if muted {
                        player.send(Command::SetMuted(false));
                    }
                    player.send(Command::SetVolume(v));
                    crate::volume::remember(v);
                }
            },
        }
    }
}

/// Elapsed / slider / total. While dragging, the slider shows the drag position
/// and ignores playback updates; the seek is sent on release.
#[component]
pub(crate) fn SeekBar(duration: u32) -> Element {
    let Position(position) = use_context::<Position>();
    let player = use_player();
    let mut scrub = use_signal(|| None::<f64>);
    // After release, the chosen position stays until playback reports reaching
    // it, so the dot doesn't flick back to the old position meanwhile.
    let mut pending = use_signal(|| None::<f64>);
    use_effect(move || {
        let pos = position().as_secs_f64();
        if pending.peek().is_some_and(|t| (pos - t).abs() < 1.5) {
            pending.set(None);
        }
    });
    let shown = scrub()
        .or(pending())
        .unwrap_or_else(|| position().as_secs_f64());
    let fill = if duration > 0 {
        (shown / f64::from(duration) * 100.0).min(100.0)
    } else {
        0.0
    };

    rsx! {
        div { class: "seek",
            span { class: "np-elapsed muted", {fmt_duration(shown as u32)} }
            input {
                class: "slider", r#type: "range", min: "0", max: "{duration}", step: "1",
                value: "{shown}", style: "--fill: {fill}%", disabled: duration == 0,
                oninput: move |e| scrub.set(e.value().parse().ok()),
                onchange: move |e| {
                    if let Ok(v) = e.value().parse::<f64>() {
                        pending.set(Some(v));
                        player.send(Command::Seek(Duration::from_secs_f64(v)));
                        // Don't hold forever if playback never gets there.
                        spawn(async move {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            if *pending.peek() == Some(v) {
                                pending.set(None);
                            }
                        });
                    }
                    scrub.set(None);
                },
            }
            span { class: "muted", {fmt_duration(duration)} }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_with_separators() {
        assert_eq!(super::count(0), "0");
        assert_eq!(super::count(999), "999");
        assert_eq!(super::count(4321), "4,321");
        assert_eq!(super::count(1_234_567), "1,234,567");
    }

    #[test]
    fn says_how_long_ago() {
        let ago = super::ago_from;
        assert_eq!(ago(1000, 1000), "just now");
        assert_eq!(ago(1000, 2000), "just now");
        assert_eq!(ago(10_000, 10_000 - 59), "just now");
        assert_eq!(ago(10_000, 10_000 - 125), "2 min ago");
        assert_eq!(ago(100_000, 100_000 - 7300), "2 h ago");
        assert_eq!(ago(200_000, 200_000 - 90_000), "yesterday");
        assert_eq!(ago(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
    }

    #[test]
    fn describes_what_is_syncing() {
        use crate::offline::{MetadataStep, SyncState};
        let status = super::sync_status;
        let songs = MetadataStep::Songs {
            done: 3500,
            total: 5784,
        };
        assert_eq!(status(&SyncState::Idle, false, songs), None);
        assert_eq!(
            status(&SyncState::Idle, true, songs).as_deref(),
            Some("Refreshing metadata… 3,500 of 5,784 songs")
        );
        assert_eq!(
            status(&SyncState::Listing, false, MetadataStep::Starting).as_deref(),
            Some("Refreshing metadata…")
        );
        assert_eq!(
            status(&SyncState::Idle, true, MetadataStep::Saving).as_deref(),
            Some("Saving metadata…")
        );
        let downloading = SyncState::Downloading {
            done: 1234,
            total: 5784,
            bytes: 1,
        };
        // Downloading wins over a Refresh running alongside.
        assert_eq!(
            status(&downloading, true, songs).as_deref(),
            Some("Downloading 1,234 of 5,784…")
        );
        assert_eq!(
            status(&SyncState::Failed("Disk full.".into()), false, songs).as_deref(),
            Some("Sync stopped: Disk full.")
        );
        // Progress is capped when more songs turn up than expected.
        assert_eq!(
            MetadataStep::Songs { done: 10, total: 8 }.fraction(),
            Some(1.0)
        );
        assert_eq!(MetadataStep::Saving.fraction(), None);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(super::fmt_bytes(999), "999 bytes");
        assert_eq!(super::fmt_bytes(1_234_567), "1.2 MB");
        assert_eq!(super::fmt_bytes(24_467_888_000), "24 GB");
        assert_eq!(super::fmt_bytes(512_000_000), "512 MB");
    }
}
