//! Screens and widgets. The layout: one toolbar row on top (which is
//! also the window's drag area and holds the window controls), the page below,
//! and a now-playing panel at the bottom. No sidebar.

use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use player::{Command, PlaybackState, Repeat, Track};
use subsonic::{Client, Credentials, Song, StarKind};

use crate::album;
use crate::artist;
use crate::catalog::{self, Catalog};
use crate::favourites::{FavouriteBadge, FavouriteButton, Favourites};
use crate::icons::{Icon, Svg};
use crate::offline::{
    self, Background, LibrarySync, Offline, Server, load_album, load_artist, load_playlist_by_id,
    to_tracks, tracks_from, use_offline,
};
use crate::queue::{Target, use_menus};
use crate::settings::SyncPhase;
use crate::volume::Volume;
use crate::widgets::{Dropdown, SearchField};
use crate::{
    Form, Library, LoginForm, NavHistory, NowPlaying, Popup, Popups, Position, Session, View,
    fmt_duration, go_back, navigate, show_popup, use_client, use_player,
};

// ---- Window chrome ---------------------------------------------------------

/// Top row of every screen, and the window's titlebar: the logo, `children`, a
/// drag area, `actions` right-aligned, then the window controls. Everything that
/// isn't a control drags the window (double-click maximizes): the logo, the
/// gaps, the strip along the top window edge, and any free space.
///
/// With `grow`, `children` take the free width (a search field that resizes with
/// the window), so there is no free space left to drag by.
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

/// The popup: the window gives way to one centered, bordered panel with a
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
                    dioxus::core::spawn_forever(async move {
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

    let focus_server = server.peek().is_empty();
    let focus_user = !focus_server && username.peek().is_empty();
    let focus_pass = !focus_server && !focus_user;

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
                        onmounted: move |e| async move {
                            if focus_server {
                                _ = e.set_focus(true).await;
                            }
                        },
                        oninput: move |e| server.set(e.value()) }
                }
                label { "Username"
                    input { value: "{username}",
                        onmounted: move |e| async move {
                            if focus_user {
                                _ = e.set_focus(true).await;
                            }
                        },
                        oninput: move |e| username.set(e.value()) }
                }
                label { "Password"
                    input { r#type: "password", value: "{password}",
                        onmounted: move |e| async move {
                            if focus_pass {
                                _ = e.set_focus(true).await;
                            }
                        },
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
        let (client, offline) = (client.clone(), offline.clone());
        || spawn(offline::auto_sync(client, offline, sync, server, catalog))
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
    let current_view = view();
    let library_shown = current_view == View::Albums;
    rsx! {
        ShellToolbar { current_view: current_view.clone() }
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
                match current_view {
                    View::Albums => rsx! {},
                    View::Playlists => rsx! { crate::playlists::PlaylistsView {} },
                    View::Album(id) => rsx! { AlbumDetail { key: "{id}", id } },
                    View::Playlist(id) => {
                        let key = id.dom_key();
                        rsx! { crate::playlists::PlaylistDetail { key: "{key}", id } }
                    }
                    View::Artist(id) => rsx! { ArtistDetail { key: "{id}", id } },
                    View::Settings => rsx! { crate::settings::Settings {} },
                }
            }
            crate::queue::QueuePanel {}
        }
        NowPlayingBar {}
        crate::now_playing::NowPlayingView {}
        crate::keys::Keyboard {}
    }
}

/// The toolbar: the library's tools (Albums/Playlists switch, search, order,
/// filter) or, with an album, playlist, artist, or Settings in its place, the
/// way back. One toolbar with both, as the library stays while away: going
/// back shows its tools in the same frame as the library (grid-window.js's
/// `returnNow`), not when the app's render arrives.
#[component]
fn ShellToolbar(current_view: View) -> Element {
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let at_root = matches!(current_view, View::Albums | View::Playlists);
    let on_playlists = current_view == View::Playlists;
    let back_dest = history.0.read().last().cloned();
    let returns_library = back_dest.as_ref().is_none_or(|v| *v == View::Albums);
    let back_label = match back_dest {
        None | Some(View::Albums) => "Albums",
        Some(View::Playlists) => "Playlists",
        _ => "Back",
    };
    rsx! {
        Toolbar { grow: true, away: !at_root,
            status: rsx! { SyncIndicator {} }, actions: rsx! { ToolbarActions {} },
            div { class: "view-switch", role: "tablist", aria_label: "Library view",
                button {
                    class: "view-tab",
                    role: "tab",
                    aria_selected: "{!on_playlists}",
                    onclick: move |_| navigate(view, history, View::Albums),
                    "Albums"
                }
                button {
                    class: "view-tab",
                    role: "tab",
                    aria_selected: "{on_playlists}",
                    onclick: move |_| navigate(view, history, View::Playlists),
                    "Playlists"
                }
            }
            if on_playlists {
                crate::playlists::PlaylistTools {}
            } else {
                LibraryTools {}
            }
            button { class: "back",
                "data-returns-library": if returns_library { "true" } else { "false" },
                onclick: move |_| { go_back(view, history); },
                Svg { icon: Icon::Back }
                "{back_label}"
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
    // A new order starts from the top.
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
            // The order, and its direction (a toggle: the arrow shows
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
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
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
            onclick: move |_| {
                if in_settings {
                    navigate(view, history, View::Albums);
                } else {
                    navigate(view, history, View::Settings);
                }
            },
            Svg { icon: Icon::Settings }
        }
        crate::keys::HelpControl {}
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
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let Some(phase) = SyncPhase::of(&(sync.state)(), (server.refreshing)(), (sync.metadata)())
    else {
        // Nothing syncing: the same space says whether the server is reachable.
        if (server.unreachable)() {
            return rsx! {
                span { class: "offline-badge",
                    title: "Can't reach the server: showing the saved library",
                    Svg { icon: Icon::Offline }
                    "Offline"
                }
            };
        }
        return rsx! {};
    };
    let detail = phase.detail();
    let label = phase.label();
    if let SyncPhase::Failed(_) = phase {
        return rsx! {
            div { class: "sync-pill failed", role: "status",
                onmousedown: |e| e.stop_propagation(),
                ondoubleclick: |e| e.stop_propagation(),
                button { class: "sync-pill-main", title: "{detail}",
                    onclick: move |_| navigate(view, history, View::Settings),
                    Svg { icon: Icon::Warning }
                    span { class: "sync-pill-label", "{label}" }
                }
            }
        };
    }
    let progress = phase.progress();
    rsx! {
        div { class: "sync-pill running", role: "status",
            // A control, not part of the titlebar's drag area.
            onmousedown: |e| e.stop_propagation(),
            ondoubleclick: |e| e.stop_propagation(),
            button { class: "sync-pill-main", title: "{detail}",
                onclick: move |_| navigate(view, history, View::Settings),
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

// ---- Album grid ------------------------------------------------------------

/// The albums shown, as indices into the catalog, in order: searched,
/// filtered and sorted locally (so instantly).
#[derive(Clone, Copy)]
pub struct AlbumOrder(pub Memo<Vec<usize>>);

fn use_album_order(catalog: Signal<Catalog>) {
    let library = use_context::<Signal<Library>>();
    let starred = use_context::<Favourites>().starred;
    let offline = use_offline();
    let remixers = use_resource(move || {
        let ready = matches!(*catalog.read(), Catalog::Ready(_));
        let store = offline.0.clone();
        async move {
            if !ready {
                return None;
            }
            let store = store?;
            tokio::task::spawn_blocking(move || store.album_remixers().ok())
                .await
                .ok()
                .flatten()
                .map(std::sync::Arc::new)
        }
    });
    let order = use_memo(move || match &*catalog.read() {
        Catalog::Ready(albums) => {
            let l = library.read();
            let only = l
                .favourites
                .then(|| crate::favourites::albums(&starred.read()));
            let remixer_map = remixers.read();
            let remixer_ref = remixer_map.as_ref().and_then(|r| r.as_deref());
            catalog::arrange(albums, l.order, &l.query, only.as_ref(), remixer_ref)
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
                        credits: artist::album_credits(album),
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
    #[props(default)] credits: Vec<artist::CreditPart>,
    /// Shown in the byline when `credits` is empty (on an artist page).
    #[props(default)]
    year: Option<u32>,
    /// Optional `(label, css_class)` shown alongside `year` in the unified
    /// artist discography view (e.g. `("EP", "ep")`).
    #[props(default)]
    release_kind: Option<(&'static str, &'static str)>,
    cover: Option<String>,
    starred: bool,
    saved: bool,
) -> Element {
    let client = use_client();
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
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
                move |_| navigate(view, history, View::Album(id.clone()))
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
                    if !credits.is_empty() {
                        span { class: "card-artists",
                            ArtistCredits {
                                parts: credits,
                                class: "card-artist",
                                stop_propagation: true,
                            }
                        }
                    } else if year.is_some() || release_kind.is_some() {
                        span { class: "card-meta",
                            if let Some(y) = year {
                                "{y}"
                            }
                            if year.is_some() && release_kind.is_some() {
                                " · "
                            }
                            if let Some((label, kind_class)) = release_kind {
                                span { class: "card-kind {kind_class}", "{label}" }
                            }
                        }
                    } else {
                        span {}
                    }
                    if starred { FavouriteBadge {} }
                    if saved { SavedBadge {} }
                }
            }
        }
    }
}

/// The first-load screen: centered title, a bar filling as albums arrive,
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

/// 4321 → "4,321".
pub(crate) fn count(n: usize) -> String {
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
    let remix = album::is_remix(&a.album);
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
                        if release.is_some() || remix || year.is_some() {
                            div { class: "album-kicker",
                                if let Some(release) = release {
                                    span { class: "release-type {release.to_ascii_lowercase()}", "{release}" }
                                }
                                if remix {
                                    span { class: "release-type remix", "Remix" }
                                }
                                if let Some(year) = year { span { "{year}" } }
                            }
                        }
                        h1 { "{a.album.name}" }
                        {
                            let credits = artist::album_credits(&a.album);
                            if !credits.is_empty() {
                                rsx! {
                                    div { class: "album-artist",
                                        ArtistCredits { parts: credits, class: "album-artist-link" }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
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
                                guest: if artist_column { None } else { artist::guest_credits(s, &a.album) },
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
        from: Some(crate::queue::PlayFrom::Album {
            album: album.to_owned(),
            index: i,
        }),
    }
}

/// Marks an album or track kept on this computer. Muted, as every one is once
/// the library is synced; in the accent colour while offline, when it says
/// what will play.
#[component]
pub(crate) fn SavedBadge() -> Element {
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
    guest: Option<Vec<artist::CreditPart>>,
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
                {
                    let (title_parts, extra_remixer) = artist::title_with_remixers(&song);
                    rsx! {
                        ArtistCredits {
                            parts: title_parts,
                            class: "title-artist",
                            stop_double_click: true,
                        }
                        if let Some(guest) = guest {
                            span { class: "guest muted",
                                ArtistCredits {
                                    parts: guest,
                                    class: "row-artist",
                                    stop_double_click: true,
                                }
                            }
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
                }
            }
            if artist_column {
                td { class: "muted artist",
                    ArtistCredits {
                        parts: artist::song_credits(&song),
                        class: "row-artist",
                        stop_double_click: true,
                    }
                }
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
    let offline = try_consume_context::<Offline>().unwrap_or_default();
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

/// Plays playlist `id` (or the virtual Favourites playlist): in order, or shuffled.
pub(crate) async fn play_playlist(
    client: Client,
    popups: Popups,
    id: crate::playlists::PlaylistId,
    shuffle: bool,
) {
    let offline = try_consume_context::<Offline>().unwrap_or_default();
    let server = try_consume_context::<Server>();
    match load_playlist_by_id(&client, &offline, server, &id).await {
        Ok(p) => {
            if p.entry.is_empty() {
                return;
            }
            let start = if shuffle {
                (catalog::seed() % p.entry.len() as u64) as usize
            } else {
                0
            };
            crate::queues::play(
                to_tracks(&client, &offline, &p.entry),
                start,
                Some(shuffle),
                &p.playlist.name,
                Some(id.queue_source()),
            );
        }
        Err(e) => show_popup(popups, Popup::load("Couldn't load this playlist", &e)),
    }
}

// ---- Artist page -----------------------------------------------------------

#[component]
fn ArtistDetail(id: String) -> Element {
    let client = use_client();
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let now_playing = use_context::<Signal<NowPlaying>>();
    let playing_id = now_playing.read().track.as_ref().map(|t| t.song.id.clone());
    let menus = use_menus();
    let popups = use_context::<Popups>();
    let offline = use_offline();
    let server = use_context::<Server>();
    let sync = use_context::<LibrarySync>();
    let saved = (sync.saved)();
    let starred = (use_context::<Favourites>().starred)();
    let hovered = use_signal(|| None::<String>);
    let focused = use_signal(|| None::<String>);
    let mut filter = use_signal(|| None::<artist::Filter>);
    let mut loaded = use_resource({
        let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
        move || {
            let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
            async move { load_artist(&client, &offline, Some(server), &id).await }
        }
    });

    use_effect(move || {
        if let Some(Err(e)) = &*loaded.read() {
            show_popup(popups, Popup::load("Couldn't load this artist", e));
        }
    });

    let binding = loaded.read();
    let data = match &*binding {
        None => return rsx! { div { class: "page-loading muted", "Loading artist…" } },
        Some(Err(_)) => {
            return rsx! { LoadFailed { what: "this artist", on_retry: move |_| loaded.restart() } };
        }
        Some(Ok(data)) => data,
    };
    let a = &data.artist;

    let offline_now = (server.unreachable)();
    let sections = artist::sections(&a.album);
    let remixed = artist::sort_remixed_tracks(&data.remixes);
    let appearances = artist::sort_appearances(&data.appears_on);
    let ordered_ids: Vec<String> = sections
        .iter()
        .flat_map(|s| s.albums.iter().map(|alb| alb.id.clone()))
        .collect();
    // Prefer the artist's own cover art, falling back to their newest release's cover.
    let hero_cover = a
        .artist
        .cover_art
        .clone()
        .or_else(|| {
            sections
                .iter()
                .flat_map(|s| &s.albums)
                .find_map(|alb| alb.cover_art.clone())
        })
        .or_else(|| {
            remixed.iter().find_map(|t| {
                t.song
                    .cover_art
                    .clone()
                    .or_else(|| t.album.cover_art.clone())
            })
        })
        .or_else(|| appearances.iter().find_map(|alb| alb.cover_art.clone()));
    let summary = if !a.album.is_empty() {
        Some(artist::summary(&a.album))
    } else if !data.remixes.is_empty() {
        Some(artist::remixes_summary(&data.remixes))
    } else {
        None
    };
    let genres = {
        let own = artist::genres(&a.album, 5);
        if own.is_empty() {
            artist::genres_from_remixes(&data.remixes, 5)
        } else {
            own
        }
    };

    let tabs = artist::tabs(&sections, remixed.len(), appearances.len());
    let active_filter = filter()
        .filter(|f| tabs.iter().any(|t| t.filter == *f))
        .or_else(|| tabs.first().map(|t| t.filter));
    let (own_tabs, aux_tabs): (Vec<_>, Vec<_>) = tabs.iter().copied().partition(|t| !t.auxiliary);
    let showing_remixed = active_filter == Some(artist::Filter::Remixed);

    let remixed_songs: Vec<Song> = remixed.iter().map(|t| t.song.clone()).collect();
    let remixed_files: Vec<Option<String>> = if showing_remixed {
        remixed_songs
            .iter()
            .map(|s| offline.store().and_then(|store| store.local_uri(&s.id)))
            .collect()
    } else {
        Vec::new()
    };
    let remixed_tracks: Vec<Track> = if showing_remixed {
        tracks_from(&client, &remixed_songs, &remixed_files)
    } else {
        Vec::new()
    };
    let remix_queue_name = format!("{} · Remixes", a.artist.name);
    let remix_queue_source = Some(format!("artist-remixes:{}", a.artist.id));

    let play_remixes_from = {
        let (tracks, name, source) = (
            remixed_tracks.clone(),
            remix_queue_name.clone(),
            remix_queue_source.clone(),
        );
        move |start: usize| crate::queues::play(tracks.clone(), start, None, &name, source.clone())
    };

    let play_remixes = showing_remixed || (ordered_ids.is_empty() && !remixed.is_empty());
    let can_play = if play_remixes {
        !remixed.is_empty()
    } else {
        !ordered_ids.is_empty()
    };
    let play = |shuffle: bool| {
        let (client, offline, id, name, album_ids, remixed_songs, remix_name, remix_source) = (
            client.clone(),
            offline.clone(),
            a.artist.id.clone(),
            a.artist.name.clone(),
            ordered_ids.clone(),
            remixed_songs.clone(),
            remix_queue_name.clone(),
            remix_queue_source.clone(),
        );
        move |_| {
            if play_remixes {
                if remixed_songs.is_empty() {
                    return;
                }
                let start = if shuffle {
                    (catalog::seed() % remixed_songs.len() as u64) as usize
                } else {
                    0
                };
                crate::queues::play(
                    to_tracks(&client, &offline, &remixed_songs),
                    start,
                    Some(shuffle),
                    &remix_name,
                    remix_source.clone(),
                );
            } else {
                spawn(play_artist(
                    client.clone(),
                    popups,
                    id.clone(),
                    name.clone(),
                    album_ids.clone(),
                    shuffle,
                ));
            }
        }
    };

    let (visible_albums, show_credits, show_kind) = match active_filter {
        Some(artist::Filter::All) => (artist::all_newest_first(&a.album), false, true),
        Some(artist::Filter::Group(g)) => (
            sections
                .iter()
                .find(|s| s.group == g)
                .map(|s| s.albums.clone())
                .unwrap_or_default(),
            false,
            false,
        ),
        Some(artist::Filter::AppearsOn) => (appearances, true, false),
        Some(artist::Filter::Remixed) | None => (Vec::new(), false, false),
    };

    rsx! {
        div { class: "artist-page",
            if let Some(cover) = &hero_cover {
                div { key: "{cover}", class: "album-backdrop",
                    "data-wash": offline::cover_src(cover, 300, None),
                }
            }
            header { class: "artist-header",
                div { class: "artist-art",
                    Cover { cover: hero_cover.clone(), size: 600, placeholder: 300 }
                }
                div { class: "artist-info",
                    h1 { "{a.artist.name}" }
                    if let Some(summary) = summary {
                        div { class: "artist-facts muted", "{summary}" }
                    }
                    if !genres.is_empty() {
                        div { class: "tags",
                            for g in genres {
                                span { class: "tag", "{g}" }
                            }
                        }
                    }
                    div { class: "actions",
                        button { class: "primary play-artist", disabled: !can_play,
                            onclick: play(false),
                            Svg { icon: Icon::Play } "Play"
                        }
                        button { class: "shuffle-artist", disabled: !can_play,
                            onclick: play(true),
                            Svg { icon: Icon::Shuffle } "Shuffle"
                        }
                        FavouriteButton { kind: StarKind::Artist, id: a.artist.id.clone(),
                            class: "icon-button favourite-artist" }
                    }
                }
            }
            if tabs.is_empty() {
                p { class: "empty muted", "No releases in your library." }
            } else {
                section { class: "artist-section",
                    if tabs.len() > 1 {
                        div { class: "artist-filters", role: "tablist", aria_label: "Release types",
                            for tab in own_tabs.iter().copied() {
                                button {
                                    key: "{tab.label}",
                                    class: "artist-filter",
                                    role: "tab",
                                    aria_selected: if active_filter == Some(tab.filter) { "true" } else { "false" },
                                    onclick: move |_| filter.set(Some(tab.filter)),
                                    "{tab.label}"
                                    span { class: "artist-filter-count", "{tab.count}" }
                                }
                            }
                            if !own_tabs.is_empty() && !aux_tabs.is_empty() {
                                span { class: "artist-filter-sep", aria_hidden: "true" }
                            }
                            for tab in aux_tabs.iter().copied() {
                                button {
                                    key: "{tab.label}",
                                    class: "artist-filter",
                                    role: "tab",
                                    aria_selected: if active_filter == Some(tab.filter) { "true" } else { "false" },
                                    onclick: move |_| filter.set(Some(tab.filter)),
                                    "{tab.label}"
                                    span { class: "artist-filter-count", "{tab.count}" }
                                }
                            }
                        }
                    } else {
                        h2 { class: "artist-section-heading",
                            "{tabs[0].label}"
                            span { class: "muted artist-section-count", "{tabs[0].count}" }
                        }
                    }
                    if showing_remixed {
                        section { class: "panel artist-remixes",
                            table { class: "tracks remix-tracks", class: if offline_now { "offline" },
                                colgroup {
                                    col { class: "art-col" }
                                    col { class: "title" }
                                    col { class: "artist" }
                                    col { class: "album-col" }
                                    col { class: "fav" }
                                    col { class: "saved" }
                                    col { class: "dur" }
                                }
                                for (i, item) in remixed.iter().enumerate() {
                                    {
                                        let s = &item.song;
                                        let alb = &item.album;
                                        let playing = playing_id.as_deref() == Some(s.id.as_str());
                                        let is_saved = remixed_files.get(i).is_some_and(Option::is_some);
                                        let unavailable = offline_now && !is_saved;
                                        let cover = s.cover_art.clone().or_else(|| alb.cover_art.clone());
                                        let target = Target::Tracks {
                                            tracks: remixed_tracks.get(i).cloned().into_iter().collect(),
                                            name: s.title.clone(),
                                            from: None,
                                        };
                                        let year = album::year(alb);
                                        rsx! {
                                            tr {
                                                key: "{s.id}",
                                                class: if playing { "playing" },
                                                class: if unavailable { "unavailable" },
                                                tabindex: "-1",
                                                "data-track": "{i}",
                                                title: if unavailable { "Not synced yet: can't play while offline" },
                                                ondoubleclick: {
                                                    let play_remixes_from = play_remixes_from.clone();
                                                    move |_| play_remixes_from(i)
                                                },
                                                oncontextmenu: {
                                                    let target = target.clone();
                                                    move |e: MouseEvent| menus.open(&e, target.clone())
                                                },
                                                td { class: "art-cell",
                                                    div { class: "remix-art",
                                                        Cover { cover, size: 96, album: Some(alb.id.clone()) }
                                                        button { class: "remix-row-play", title: "Play",
                                                            ondoubleclick: |e| e.stop_propagation(),
                                                            onclick: {
                                                                let play_remixes_from = play_remixes_from.clone();
                                                                move |e: MouseEvent| {
                                                                    e.stop_propagation();
                                                                    play_remixes_from(i);
                                                                }
                                                            },
                                                            Svg { icon: Icon::Play }
                                                        }
                                                    }
                                                }
                                                td { class: "title", title: "{s.title}", "{s.title}" }
                                                td { class: "muted artist",
                                                    ArtistCredits {
                                                        parts: artist::song_credits(s),
                                                        class: "row-artist",
                                                        stop_double_click: true,
                                                    }
                                                }
                                                td { class: "muted album-cell",
                                                    button {
                                                        class: "link row-artist",
                                                        title: "Open {alb.name}",
                                                        ondoubleclick: |e| e.stop_propagation(),
                                                        onclick: {
                                                            let alb_id = alb.id.clone();
                                                            move |e: MouseEvent| {
                                                                e.stop_propagation();
                                                                navigate(view, history, View::Album(alb_id.clone()));
                                                            }
                                                        },
                                                        "{alb.name}"
                                                    }
                                                    if let Some(y) = year {
                                                        span { class: "remix-year", " · {y}" }
                                                    }
                                                }
                                                td { class: "fav",
                                                    FavouriteButton {
                                                        kind: StarKind::Song,
                                                        id: s.id.clone(),
                                                        album: Some(alb.id.clone()),
                                                        class: "row-favourite",
                                                    }
                                                }
                                                td { class: "saved", if is_saved { SavedBadge {} } }
                                                td { class: "muted dur",
                                                    button { class: "row-enqueue", title: "Add to queue",
                                                        ondoubleclick: |e| e.stop_propagation(),
                                                        onclick: {
                                                            let (client, target) = (client.clone(), target.clone());
                                                            move |_| crate::queue::enqueue(client.clone(), target.clone())
                                                        },
                                                        Svg { icon: Icon::AddToQueue }
                                                    }
                                                    {fmt_duration(s.duration.unwrap_or(0))}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "artist-grid", class: if offline_now { "offline" },
                            for (idx, alb) in visible_albums.into_iter().enumerate() {
                                AlbumCard {
                                    key: "{alb.id}",
                                    index: idx,
                                    overlays: hovered.read().as_ref() == Some(&alb.id)
                                        || focused.read().as_ref() == Some(&alb.id),
                                    hovered,
                                    focused,
                                    id: alb.id.clone(),
                                    name: alb.name.clone(),
                                    credits: if show_credits { artist::album_credits(alb) } else { Vec::new() },
                                    year: if show_credits { None } else { album::year(alb) },
                                    release_kind: if show_kind { artist::Group::of(alb).card_kind() } else { None },
                                    cover: alb.cover_art.clone(),
                                    starred: starred.albums.contains(&alb.id),
                                    saved: saved.contains(&alb.id),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Renders one or more artist credits (with their original joiners) as
/// individual clickable links to each artist's page.
#[component]
pub(crate) fn ArtistCredits(
    parts: Vec<artist::CreditPart>,
    class: &'static str,
    #[props(default)] stop_propagation: bool,
    #[props(default)] stop_double_click: bool,
    #[props(default)] close_now_playing: bool,
    /// Links that wrap mid-name with the text around them (a button never
    /// breaks across lines): for names inside a title that wraps.
    #[props(default)]
    wraps: bool,
) -> Element {
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let mut np_open = use_context::<crate::now_playing::NowPlayingOpen>().0;
    let mut open_artist = move |id: &str| {
        navigate(view, history, View::Artist(id.to_owned()));
        if close_now_playing {
            np_open.set(false);
        }
    };
    rsx! {
        for (i, part) in parts.into_iter().enumerate() {
            match part {
                artist::CreditPart::Artist { id, name } if wraps => rsx! {
                    span {
                        key: "{i}-{id}",
                        class: "link {class}",
                        role: "link",
                        tabindex: "0",
                        title: "Open {name}",
                        onkeydown: {
                            let id = id.clone();
                            move |e: KeyboardEvent| {
                                if e.key() == Key::Named(NamedKey::Enter) {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    open_artist(&id);
                                }
                            }
                        },
                        onclick: move |_| open_artist(&id),
                        "{name}"
                    }
                },
                artist::CreditPart::Artist { id, name } => rsx! {
                    button {
                        key: "{i}-{id}",
                        class: "link {class}",
                        title: "Open {name}",
                        ondoubleclick: move |e: MouseEvent| {
                            if stop_double_click {
                                e.stop_propagation();
                            }
                        },
                        onclick: move |e: MouseEvent| {
                            if stop_propagation {
                                e.stop_propagation();
                            }
                            open_artist(&id);
                        },
                        "{name}"
                    }
                },
                artist::CreditPart::Text(text) => rsx! {
                    span { key: "{i}", class: "artist-sep", "{text}" }
                },
            }
        }
    }
}

/// Plays an artist's releases in discography order, or shuffled.
pub(crate) async fn play_artist(
    client: Client,
    popups: Popups,
    artist_id: String,
    artist_name: String,
    album_ids: Vec<String>,
    shuffle: bool,
) {
    let offline = try_consume_context::<Offline>().unwrap_or_default();
    let server = try_consume_context::<Server>();
    let mut songs = Vec::new();
    for id in &album_ids {
        match load_album(&client, &offline, server, id).await {
            Ok(a) => songs.extend(a.song),
            Err(e) => {
                return show_popup(popups, Popup::load("Couldn't load this artist", &e));
            }
        }
    }
    if songs.is_empty() {
        return;
    }
    let start = if shuffle {
        (catalog::seed() % songs.len() as u64) as usize
    } else {
        0
    };
    crate::queues::play(
        to_tracks(&client, &offline, &songs),
        start,
        Some(shuffle),
        &artist_name,
        Some(format!("artist:{artist_id}")),
    );
}

/// What a page shows after its load failed (the popup explained why).
#[component]
pub(crate) fn LoadFailed(what: &'static str, on_retry: EventHandler<()>) -> Element {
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
                        onclick: move |_| {
                            _ = dioxus::document::eval("window.__keys?.saveNp();");
                            view_open.set(true);
                        },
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
}
