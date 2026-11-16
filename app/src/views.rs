use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use player::{Command, PlaybackState, Track};
use subsonic::{AlbumListType, Client, Credentials};

use crate::{NowPlaying, Position, Session, View, fmt_duration, use_client, use_player};

/// Login form. Prefilled from NYTRA_SERVER / NYTRA_USER / NYTRA_PASS for dev.
/// TODO: persist server + user, store password in the system keyring.
#[component]
pub fn Login() -> Element {
    let mut session = use_context::<Session>();
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let mut server = use_signal(|| env("NYTRA_SERVER"));
    let mut username = use_signal(|| env("NYTRA_USER"));
    let mut password = use_signal(|| env("NYTRA_PASS"));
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
            let result = async {
                let client = Client::new(creds)?;
                client.ping().await?;
                Ok::<_, subsonic::Error>(client)
            }
            .await;
            busy.set(false);
            match result {
                Ok(c) => session.set(Some(c)),
                Err(e) => error.set(Some(e.to_string())),
            }
        });
    };

    rsx! {
        div { class: "login",
            form { onsubmit: submit,
                h1 { "Nytra" }
                input { placeholder: "https://music.example.com", value: "{server}",
                    oninput: move |e| server.set(e.value()) }
                input { placeholder: "Username", value: "{username}",
                    oninput: move |e| username.set(e.value()) }
                input { r#type: "password", placeholder: "Password", value: "{password}",
                    oninput: move |e| password.set(e.value()) }
                button { r#type: "submit", disabled: busy(),
                    if busy() { "Connecting…" } else { "Connect" }
                }
                if let Some(err) = error() {
                    p { class: "error", "{err}" }
                }
            }
        }
    }
}

/// Replaces the native window decorations: drag to move, double-click to
/// maximize, and minimize/maximize/close buttons on the right.
#[component]
pub fn Titlebar() -> Element {
    let window = dioxus::desktop::use_window();
    let (w_drag, w_dbl, w_min, w_max, w_close) = (
        window.clone(),
        window.clone(),
        window.clone(),
        window.clone(),
        window,
    );
    // Keep presses on the buttons from starting a window drag.
    let stop = |e: MouseEvent| e.stop_propagation();

    rsx! {
        header { class: "titlebar",
            onmousedown: move |e: MouseEvent| {
                if e.trigger_button() == Some(MouseButton::Primary) {
                    w_drag.drag();
                }
            },
            ondoubleclick: move |_| w_dbl.toggle_maximized(),
            span { class: "app-name", "Nytra" }
            div { class: "window-controls", onmousedown: stop, ondoubleclick: stop,
                button { title: "Minimize", onclick: move |_| w_min.set_minimized(true),
                    svg { view_box: "0 0 10 10", path { d: "M1 5h8" } }
                }
                button { title: "Maximize", onclick: move |_| w_max.toggle_maximized(),
                    svg { view_box: "0 0 10 10", rect { x: "1.5", y: "1.5", width: "7", height: "7" } }
                }
                button { class: "close", title: "Close", onclick: move |_| w_close.close(),
                    svg { view_box: "0 0 10 10", path { d: "M1.5 1.5l7 7M8.5 1.5l-7 7" } }
                }
            }
        }
    }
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

/// Logged-in layout: sidebar, main pane, now-playing bar.
#[component]
pub fn Shell() -> Element {
    let mut view = use_context::<Signal<View>>();
    rsx! {
        div { class: "shell",
            nav { class: "sidebar",
                a { class: if matches!(*view.read(), View::Albums) { "active" },
                    onclick: move |_| view.set(View::Albums), "Albums" }
                // TODO: Artists, Playlists, Starred, Search
            }
            main { class: "content",
                match view() {
                    View::Albums => rsx! { AlbumGrid {} },
                    View::Album(id) => rsx! { AlbumDetail { id } },
                }
            }
            NowPlayingBar {}
        }
    }
}

/// TODO: paginate / virtualize. Only fetches the first page for now.
#[component]
fn AlbumGrid() -> Element {
    let client = use_client();
    let mut view = use_context::<Signal<View>>();
    let albums = use_resource({
        let client = client.clone();
        move || {
            let client = client.clone();
            async move { client.album_list(AlbumListType::Newest, 100, 0).await }
        }
    });

    match &*albums.read() {
        None => rsx! { p { class: "muted", "Loading…" } },
        Some(Err(e)) => rsx! { p { class: "error", "{e}" } },
        Some(Ok(list)) => rsx! {
            div { class: "grid",
                for album in list.iter() {
                    div { key: "{album.id}", class: "card",
                        onclick: {
                            let id = album.id.clone();
                            move |_| view.set(View::Album(id.clone()))
                        },
                        Cover { client: client.clone(), cover: album.cover_art.clone() }
                        div { class: "title", "{album.name}" }
                        div { class: "muted", {album.artist.clone().unwrap_or_default()} }
                    }
                }
            }
        },
    }
}

#[component]
fn AlbumDetail(id: String) -> Element {
    let client = use_client();
    let player = use_player();
    let now_playing = use_context::<Signal<NowPlaying>>();
    let playing_id = now_playing.read().track.as_ref().map(|t| t.song.id.clone());
    let album = use_resource({
        let client = client.clone();
        move || {
            let (client, id) = (client.clone(), id.clone());
            async move { client.album(&id).await }
        }
    });

    match &*album.read() {
        None => rsx! { p { class: "muted", "Loading…" } },
        Some(Err(e)) => rsx! { p { class: "error", "{e}" } },
        Some(Ok(a)) => {
            let tracks: Vec<Track> = a
                .song
                .iter()
                .map(|s| Track {
                    song: s.clone(),
                    stream_url: client.stream_url(&s.id).to_string(),
                })
                .collect();
            rsx! {
                header { class: "album-header",
                    Cover { client: client.clone(), cover: a.album.cover_art.clone(), size: 300 }
                    div {
                        h1 { "{a.album.name}" }
                        p { {a.album.artist.clone().unwrap_or_default()} }
                        p { class: "muted",
                            {a.album.year.map(|y| format!("{y} · ")).unwrap_or_default()}
                            "{a.album.song_count} tracks · {fmt_duration(a.album.duration)}"
                        }
                    }
                }
                table { class: "tracks",
                    for (i, s) in a.song.iter().enumerate() {
                        tr { key: "{s.id}",
                            class: if playing_id.as_deref() == Some(s.id.as_str()) { "playing" },
                            ondoubleclick: {
                                let (player, tracks) = (player.clone(), tracks.clone());
                                move |_| player.send(Command::PlayQueue { tracks: tracks.clone(), start: i })
                            },
                            td { class: "muted", {s.track.map(|t| t.to_string()).unwrap_or_default()} }
                            td { "{s.title}" }
                            td { class: "muted", {s.artist.clone().unwrap_or_default()} }
                            td { class: "muted right", {fmt_duration(s.duration.unwrap_or(0))} }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Cover(client: Client, cover: Option<String>, #[props(default = 200)] size: u32) -> Element {
    match cover {
        Some(id) => {
            rsx! { img { class: "cover", loading: "lazy", src: "{client.cover_art_url(&id, size)}" } }
        }
        None => rsx! { div { class: "cover placeholder" } },
    }
}

#[component]
fn NowPlayingBar() -> Element {
    let client = use_client();
    let np = use_context::<Signal<NowPlaying>>();
    let player = use_player();
    let NowPlaying {
        track,
        state,
        error,
    } = np();
    let send = {
        let player = player.clone();
        move |cmd: Command| {
            let player = player.clone();
            move |_| player.send(cmd.clone())
        }
    };
    let mut volume = use_signal(|| 1.0_f32);

    rsx! {
        footer { class: "now-playing",
            div { class: "np-info",
                if let Some(t) = &track {
                    Cover { client: client.clone(), cover: t.song.cover_art.clone(), size: 96 }
                    div { class: "np-text",
                        div { class: "title", "{t.song.title}" }
                        div { class: "muted", {t.song.artist.clone().unwrap_or_default()} }
                        if let Some(e) = &error {
                            div { class: "error", title: "{e}", "{e}" }
                        }
                    }
                } else {
                    div { class: "muted", "Nothing playing" }
                }
            }
            div { class: "np-center",
                div { class: "np-controls",
                    button { title: "Previous", onclick: send(Command::Previous), "⏮" }
                    button { class: "play", title: "Play/Pause", onclick: send(Command::TogglePause),
                        match state {
                            PlaybackState::Playing => "⏸",
                            PlaybackState::Loading => "…",
                            _ => "▶",
                        }
                    }
                    button { title: "Next", onclick: send(Command::Next), "⏭" }
                }
                SeekBar { duration: track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) }
            }
            div { class: "np-volume",
                span { class: "muted", "🔈" }
                input {
                    r#type: "range", min: "0", max: "1", step: "0.01", value: "{volume}",
                    oninput: move |e| {
                        if let Ok(v) = e.value().parse::<f32>() {
                            volume.set(v);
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
    let shown = scrub().unwrap_or_else(|| position().as_secs_f64());

    rsx! {
        div { class: "seek",
            span { class: "np-elapsed muted", {fmt_duration(shown as u32)} }
            input {
                r#type: "range", min: "0", max: "{duration}", step: "1", value: "{shown}",
                disabled: duration == 0,
                oninput: move |e| scrub.set(e.value().parse().ok()),
                onchange: move |e| {
                    if let Ok(v) = e.value().parse::<f64>() {
                        player.send(Command::Seek(Duration::from_secs_f64(v)));
                    }
                    scrub.set(None);
                },
            }
            span { class: "muted", {fmt_duration(duration)} }
        }
    }
}
