//! Screens and widgets. Layout follows soltra: one toolbar row on top (which is
//! also the window's drag area and holds the window controls), the page below,
//! and a now-playing panel at the bottom. No sidebar.

use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use player::{Command, PlaybackState, PlayerHandle};
use subsonic::{AlbumListType, Client, Credentials, Song};

use crate::album;
use crate::catalog::{self, Catalog};
use crate::icons::{Icon, Svg};
use crate::offline::{
    self, Downloaded, Downloads, LibrarySync, Offline, Server, SyncState, download, load_album,
    to_tracks, tracks_from, use_offline,
};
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
    actions: Option<Element>,
    #[props(default)] grow: bool,
    #[props(default = true)] logo: bool,
) -> Element {
    let window = dioxus::desktop::use_window();
    let (w_drag, w_dbl) = (window.clone(), window);
    rsx! {
        header { class: "toolbar",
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
fn WindowControls() -> Element {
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
                onclick: move |_| w_close.close(), Svg { icon: Icon::Close } }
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
    use_context_provider(|| Downloads(Signal::new(Default::default())));
    let downloaded = use_context_provider(|| Downloaded(Signal::new(Default::default())));
    use_hook({
        let offline = offline.clone();
        move || downloaded.refresh(&offline)
    });
    offline::use_cover_handler(client.clone(), offline.clone(), server);
    let catalog = use_context_provider(|| {
        Signal::new(Catalog::Loading {
            done: 0,
            total: None,
        })
    });
    let sync = use_context_provider(LibrarySync::new);
    use_hook({
        let (client, offline) = (client.clone(), offline.clone());
        || {
            spawn(offline::watch_reconnect(
                client, offline, sync, server, catalog, popups,
            ))
        }
    });
    use_hook({
        let (client, offline) = (client.clone(), offline.clone());
        || {
            spawn(offline::sync_periodically(
                client, offline, sync, server, catalog,
            ))
        }
    });
    use_hook(|| spawn(catalog::load(client, catalog, popups)));
    rsx! {
        match view() {
            View::Albums => rsx! { LibraryToolbar {} },
            View::Album(_) | View::Settings => rsx! { BackToolbar {} },
        }
        main { class: "page",
            match view() {
                View::Albums => rsx! { AlbumGrid {} },
                View::Album(id) => rsx! { AlbumDetail { id } },
                View::Settings => rsx! { Settings {} },
            }
        }
        NowPlayingBar {}
    }
}

const SORTS: [(AlbumListType, &str); 6] = [
    (AlbumListType::Newest, "Recently added"),
    (AlbumListType::Recent, "Recently played"),
    (AlbumListType::Frequent, "Most played"),
    (AlbumListType::AlphabeticalByName, "Name"),
    (AlbumListType::AlphabeticalByArtist, "Artist"),
    (AlbumListType::Random, "Random"),
];

#[component]
fn LibraryToolbar() -> Element {
    let mut library = use_context::<Signal<Library>>();
    let mut view = use_context::<Signal<View>>();
    let catalog = use_context::<Signal<Catalog>>();
    let client = use_client();
    let popups = use_context::<Popups>();
    let server = use_context::<Server>();
    let Library {
        sort,
        query,
        downloaded_only,
        ..
    } = library();
    let has_downloads = use_offline().store().is_some();
    let loading = matches!(catalog(), Catalog::Loading { .. }) || (server.refreshing)();
    let actions = rsx! {
        if (server.unreachable)() {
            span { class: "offline-badge", title: "Can't reach the server: showing the saved library",
                Svg { icon: Icon::Offline }
                "Offline"
            }
        }
        if has_downloads {
            button { class: "icon-button toggle", title: "Show only downloaded albums",
                aria_pressed: "{downloaded_only}",
                onclick: move |_| {
                    let mut l = library.write();
                    l.downloaded_only = !l.downloaded_only;
                },
                Svg { icon: Icon::Downloaded }
            }
        }
        button { class: "icon-button", title: "Refresh library", disabled: loading,
            onclick: move |_| {
                spawn(catalog::load(client.clone(), catalog, popups));
            },
            Svg { icon: Icon::Refresh }
        }
        button { class: "icon-button", title: "Settings",
            onclick: move |_| view.set(View::Settings),
            Svg { icon: Icon::Settings }
        }
    };
    rsx! {
        Toolbar { grow: true, actions,
            SearchField {
                value: query.clone(),
                placeholder: "Search albums…",
                on_input: move |q| library.write().query = q,
            }
            Dropdown {
                class: "sort",
                title: "Sort albums",
                options: SORTS.iter().map(|(_, label)| *label).collect::<Vec<_>>(),
                selected: SORTS.iter().position(|(s, _)| *s == sort).unwrap_or(0),
                on_select: move |i: usize| {
                    let mut l = library.write();
                    l.sort = SORTS[i].0;
                    if l.sort == AlbumListType::Random {
                        l.seed = catalog::seed();
                    }
                },
            }
        }
    }
}

#[component]
fn BackToolbar() -> Element {
    let mut view = use_context::<Signal<View>>();
    rsx! {
        Toolbar { logo: false,
            button { class: "back", onclick: move |_| view.set(View::Albums),
                Svg { icon: Icon::Back } "Albums"
            }
        }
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

/// The offline library: its size, the sync's progress, and Sync now.
#[component]
fn OfflineSettings() -> Element {
    let client = use_client();
    let offline = use_offline();
    let sync = use_context::<LibrarySync>();
    let server = use_context::<Server>();
    let catalog = use_context::<Signal<Catalog>>();
    use_hook({
        let offline = offline.clone();
        move || spawn(sync.refresh_usage(offline))
    });
    let Some(store) = offline.store() else {
        return rsx! {
            section { class: "panel settings",
                h2 { "Offline library" }
                p { class: "muted", "The offline library couldn't be opened; see the log." }
            }
        };
    };
    let state = (sync.state)();
    let usage = (sync.usage)();
    let started = store.sync_enabled();
    // Before the first sync, the whole library's size comes from the album list.
    let whole_library = match &*catalog.read() {
        Catalog::Ready(albums) => albums
            .iter()
            .map(|a| u64::from(a.duration) * u64::from(offline::OPUS_KBPS) * 125)
            .sum(),
        _ => 0,
    };
    let status = match &state {
        SyncState::Idle => None,
        SyncState::Listing(n) => Some(format!("Listing the server's library… {} songs", count(*n))),
        SyncState::Downloading { done, total, bytes } => Some(format!(
            "Downloading {} of {} songs ({} so far)…",
            count(*done),
            count(*total),
            fmt_bytes(*bytes)
        )),
        SyncState::Failed(why) => Some(format!("The last sync stopped: {why}")),
    };
    let pct = match state {
        SyncState::Downloading { done, total, .. } if total > 0 => {
            Some(done as f64 / total as f64 * 100.0)
        }
        _ => None,
    };
    rsx! {
        section { class: "panel settings offline-settings",
            h2 { "Offline library" }
            p { class: "muted",
                "Nytra keeps your whole library on this computer as Opus ({offline::OPUS_KBPS} kbps), "
                "so it plays without the server. Each sync adds new music, applies fixed tags "
                "and removes what the server no longer has."
            }
            dl {
                dt { "On disk" }
                dd { class: "offline-size",
                    {usage.as_ref().map_or("…".into(), |u| fmt_bytes(u.bytes))}
                }
                if let Some(u) = usage.as_ref().filter(|u| started && u.songs > 0) {
                    dt { "Songs" }
                    dd { class: "offline-count", "{count(u.offline)} of {count(u.songs)} offline" }
                }
                if let Some(u) = usage.as_ref().filter(|u| started && u.remaining > 0) {
                    dt { "Still to download" }
                    dd { "About {fmt_bytes(u.remaining)}" }
                }
                if !started && whole_library > 0 {
                    dt { "Whole library" }
                    dd { "About {fmt_bytes(whole_library)}" }
                }
                if let Some(t) = usage.as_ref().and_then(|u| u.last_sync) {
                    dt { "Last sync" }
                    dd { class: "last-sync", {ago(t)} }
                }
            }
            if let Some(status) = status {
                p { class: "sync-status muted", "{status}" }
            }
            if let Some(pct) = pct {
                div { class: "progress", role: "progressbar",
                    aria_valuemin: "0", aria_valuemax: "100", aria_valuenow: "{pct:.0}",
                    div { class: "bar", style: "width: {pct}%" }
                }
            }
            if let Some((n, why)) = (sync.skipped)() {
                p { class: "muted",
                    if n == 1 { "1 song couldn't be downloaded (it's tried again next sync): {why}" }
                    else { "{count(n)} songs couldn't be downloaded (they're tried again next sync), e.g. {why}" }
                }
            }
            div { class: "actions",
                button { class: "primary sync-now", disabled: state.running(),
                    onclick: move |_| {
                        spawn(offline::run_sync(client.clone(), offline.clone(), sync, server, catalog, true));
                    },
                    if started { "Sync now" } else { "Start syncing" }
                }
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

/// A Unix time as "5 minutes ago".
fn ago(unix: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let secs = (now - unix).max(0);
    let (n, unit) = match secs {
        0..60 => return "Just now".into(),
        60..3600 => (secs / 60, "minute"),
        3600..86400 => (secs / 3600, "hour"),
        _ => (secs / 86400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

// ---- Album grid ------------------------------------------------------------

/// The whole library, arranged locally (instant sort and search).
/// TODO: virtualize for libraries of many thousands of albums.
#[component]
fn AlbumGrid() -> Element {
    let client = use_client();
    let player = use_player();
    let library = use_context::<Signal<Library>>();
    let mut view = use_context::<Signal<View>>();
    let popups = use_context::<Popups>();
    let catalog = use_context::<Signal<Catalog>>();
    let Downloaded(downloaded) = use_context::<Downloaded>();
    let order = use_memo(move || match &*catalog.read() {
        Catalog::Ready(albums) => {
            let l = library.read();
            let mut order = catalog::arrange(albums, l.sort, &l.query, l.seed);
            if l.downloaded_only {
                let downloaded = downloaded.read();
                order.retain(|&i| Downloaded::complete(&downloaded, &albums[i].id));
            }
            order
        }
        _ => Vec::new(),
    });
    let downloaded = downloaded.read();

    let albums = match catalog() {
        Catalog::Loading { done, total } => return rsx! { LibraryLoading { done, total } },
        Catalog::Failed => {
            return rsx! {
                LoadFailed {
                    what: "the library",
                    on_retry: move |_| {
                        spawn(catalog::load(client.clone(), catalog, popups));
                    },
                }
            };
        }
        Catalog::Ready(albums) => albums,
    };
    if order.read().is_empty() {
        let none = if library.read().downloaded_only && library.read().query.is_empty() {
            "No downloaded albums yet."
        } else {
            "No albums found."
        };
        return rsx! { p { class: "empty muted", "{none}" } };
    }

    rsx! {
        div { class: "grid",
            for album in order.read().iter().map(|&i| &albums[i]) {
                div { key: "{album.id}", class: "card album", tabindex: "0",
                    onclick: {
                        let id = album.id.clone();
                        move |_| view.set(View::Album(id.clone()))
                    },
                    div { class: "art",
                        Cover { cover: album.cover_art.clone() }
                        if Downloaded::complete(&downloaded, &album.id) {
                            span { class: "downloaded-mark", title: "Downloaded",
                                Svg { icon: Icon::Downloaded }
                            }
                        }
                        button { class: "play-overlay", title: "Play",
                            onclick: {
                                let (client, player, id) = (client.clone(), player.clone(), album.id.clone());
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    spawn(play_album(client.clone(), player.clone(), popups, id.clone()));
                                }
                            },
                            Svg { icon: Icon::Play }
                        }
                    }
                    div { class: "caption",
                        div { class: "title", title: "{album.name}", "{album.name}" }
                        div { class: "muted", {album.artist.clone().unwrap_or_default()} }
                    }
                }
            }
        }
    }
}

/// soltra's first-load screen: centered title, a bar filling as albums arrive,
/// and the count.
#[component]
fn LibraryLoading(done: usize, total: Option<usize>) -> Element {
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
                if let Some(t) = total { "{count(done)} of {count(t)} albums" }
            }
        }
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
    let player = use_player();
    let now_playing = use_context::<Signal<NowPlaying>>();
    let playing_id = now_playing.read().track.as_ref().map(|t| t.song.id.clone());
    let popups = use_context::<Popups>();
    let offline = use_offline();
    let server = use_context::<Server>();
    let downloads = use_context::<Downloads>();
    let downloaded = use_context::<Downloaded>();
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

    // What's downloaded, looked up (SQLite, and a check that each file is
    // there) only when the album loads or a download starts, progresses or ends.
    let saved = use_memo({
        let offline = offline.clone();
        move || {
            let _ = (downloads.0.read(), downloaded.0.read(), (sync.state)());
            let binding = loaded.read();
            let Some(Ok(a)) = &*binding else {
                return None;
            };
            let store = offline.store()?;
            let files: Vec<_> = a.song.iter().map(|s| store.local_uri(&s.id)).collect();
            let counts = store.album_downloads(&a.album.id).unwrap_or_default();
            Some((files, counts))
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
    let downloading = downloads.0.read().get(&a.album.id).copied();
    let saved = saved.read();
    let no_files = vec![None; a.song.len()];
    let files = saved.as_ref().map_or(&no_files, |(files, _)| files);
    let tracks = tracks_from(&client, &a.song, files);
    // Songs that aren't downloaded can't play while the server is unreachable.
    let offline_now = (server.unreachable)();
    let download_button = saved.as_ref().map(|&(_, saved)| {
        let complete = saved.1 > 0 && saved.0 == saved.1 && saved.1 == a.song.len();
        match downloading {
            Some((done, total)) => rsx! {
                button { class: "wide", disabled: true,
                    Svg { icon: Icon::Download } "Downloading {done} of {total}…"
                }
            },
            None if complete => {
                let (offline, id) = (offline.clone(), a.album.id.clone());
                rsx! {
                    button { class: "wide", title: "Delete the downloaded files",
                        onclick: move |_| {
                            if let Some(store) = offline.store() {
                                if let Err(e) = store.remove_downloads(&id) {
                                    tracing::warn!("couldn't remove downloads: {e}");
                                }
                                downloaded.refresh(&offline);
                            }
                        },
                        Svg { icon: Icon::Downloaded } "Downloaded · Remove"
                    }
                }
            }
            None => {
                let (client, offline, album) = (client.clone(), offline.clone(), a.clone());
                let label = if saved.0 > 0 { "Download the rest" } else { "Download" };
                rsx! {
                    button { class: "wide", title: "Keep this album on this computer, as Opus",
                        onclick: move |_| {
                            spawn(download(client.clone(), offline.clone(), downloads, downloaded, popups, album.clone()));
                        },
                        Svg { icon: Icon::Download } "{label}"
                    }
                }
            }
        }
    });
    let artist_column = album::artist_column(a);
    let play_from = {
        let (player, tracks) = (player.clone(), tracks.clone());
        move |start: usize| {
            player.send(Command::PlayQueue {
                tracks: tracks.clone(),
                start,
            })
        }
    };
    let play = {
        let (player, tracks) = (player.clone(), tracks.clone());
        move |shuffle: bool| {
            let (player, tracks) = (player.clone(), tracks.clone());
            move |_| {
                let mut tracks = tracks.clone();
                if shuffle {
                    catalog::shuffle(&mut tracks, catalog::seed());
                }
                player.send(Command::PlayQueue { tracks, start: 0 });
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
    let columns = if artist_column { 4 } else { 3 };

    // Side by side: the release on the left stays put while the tracks scroll.
    rsx! {
        div { class: "album-page",
            // The cover, blurred into a wash of its colours behind the page.
            if let Some(cover) = &a.album.cover_art {
                div { class: "album-backdrop",
                    img { src: offline::cover_src(cover, 600, None), draggable: "false" }
                }
            }
            div { class: "album-side",
                Cover { cover: a.album.cover_art.clone(), size: 600 }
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
                        button { class: "primary", onclick: play(false), Svg { icon: Icon::Play } "Play" }
                        button { onclick: play(true), Svg { icon: Icon::Shuffle } "Shuffle" }
                        {download_button}
                    }
                }
            }
            section { class: "panel album-tracks",
                table { class: "tracks",
                    // Fixed layout takes widths from the first row, which may be a
                    // disc heading spanning them all, so the columns set them.
                    colgroup {
                        col { class: "num" }
                        col { class: "title" }
                        if artist_column { col { class: "artist" } }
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
                                song: s.clone(),
                                guest: if artist_column { None } else { album::guest(s, a.album.artist.as_deref()) },
                                artist_column,
                                playing: playing_id.as_deref() == Some(s.id.as_str()),
                                unavailable: offline_now && files[i].is_none(),
                                on_play: {
                                    let play_from = play_from.clone();
                                    move |_| play_from(i)
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

/// One track: number (a play button on hover), title with any guest artist, the
/// artist when the album has an artist column, and duration. Double-click plays.
#[component]
fn TrackRow(
    song: Song,
    guest: Option<String>,
    artist_column: bool,
    playing: bool,
    /// Not downloaded, and the server can't be reached.
    unavailable: bool,
    on_play: EventHandler<()>,
) -> Element {
    rsx! {
        tr { class: if playing { "playing" }, class: if unavailable { "unavailable" },
            title: if unavailable { "Not downloaded: can't play while offline" },
            ondoubleclick: move |_| on_play.call(()),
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
            td { class: "muted dur", {fmt_duration(song.duration.unwrap_or(0))} }
        }
    }
}

async fn play_album(client: Client, player: PlayerHandle, popups: Popups, id: String) {
    let offline = try_consume_context::<Offline>().unwrap_or(Offline(None));
    let server = try_consume_context::<Server>();
    match load_album(&client, &offline, server, &id).await {
        Ok(a) => player.send(Command::PlayQueue {
            tracks: to_tracks(&client, &offline, &a.song),
            start: 0,
        }),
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
fn Cover(
    cover: Option<String>,
    #[props(default = 300)] size: u32,
    #[props(default)] album: Option<String>,
) -> Element {
    match cover {
        Some(id) => rsx! {
            img { class: "cover", loading: "lazy", draggable: "false",
                src: offline::cover_src(&id, size, album.as_deref()),
            }
        },
        None => rsx! { div { class: "cover placeholder" } },
    }
}

// ---- Now playing -----------------------------------------------------------

#[component]
fn NowPlayingBar() -> Element {
    let np = use_context::<Signal<NowPlaying>>();
    let player = use_player();
    let NowPlaying { track, state, .. } = np();
    let send = {
        let player = player.clone();
        move |cmd: Command| {
            let player = player.clone();
            move |_| player.send(cmd.clone())
        }
    };
    let mut volume = use_signal(|| 1.0_f32);
    let mut muted_from = use_signal(|| None::<f32>);
    let idle = track.is_none();

    rsx! {
        footer { class: "now-playing panel", class: if idle { "idle" },
            div { class: "np-info",
                if let Some(t) = &track {
                    Cover { cover: t.song.cover_art.clone(), size: 96, album: t.song.album_id.clone() }
                    div { class: "np-text",
                        div { class: "title", title: "{t.song.title}", "{t.song.title}" }
                        div { class: "muted",
                            {t.song.artist.clone().unwrap_or_default()}
                            if let Some(album) = &t.song.album { " · {album}" }
                        }
                    }
                }
            }
            div { class: "np-center",
                div { class: "np-controls",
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
                }
                SeekBar { duration: track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) }
            }
            div { class: "np-volume",
                button { class: "icon-button flat", title: "Mute",
                    onclick: {
                        let player = player.clone();
                        move |_| {
                            let v = match muted_from() {
                                Some(prev) => { muted_from.set(None); prev }
                                None => { muted_from.set(Some(volume())); 0.0 }
                            };
                            volume.set(v);
                            player.send(Command::SetVolume(v));
                        }
                    },
                    if volume() == 0.0 { Svg { icon: Icon::Muted } } else { Svg { icon: Icon::Volume } }
                }
                input {
                    class: "slider", r#type: "range", min: "0", max: "1", step: "0.01",
                    value: "{volume}", style: "--fill: {volume() * 100.0}%",
                    oninput: move |e| {
                        if let Ok(v) = e.value().parse::<f32>() {
                            volume.set(v);
                            muted_from.set(None);
                            player.send(Command::SetVolume(v));
                        }
                    },
                }
            }
        }
    }
}

/// Elapsed / slider / total. While dragging, the slider shows the drag position
/// and ignores playback updates; the seek is sent on release.
#[component]
fn SeekBar(duration: u32) -> Element {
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
    fn formats_sizes() {
        assert_eq!(super::fmt_bytes(999), "999 bytes");
        assert_eq!(super::fmt_bytes(1_234_567), "1.2 MB");
        assert_eq!(super::fmt_bytes(24_467_888_000), "24 GB");
        assert_eq!(super::fmt_bytes(512_000_000), "512 MB");
    }
}
