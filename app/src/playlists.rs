//! Playlists: listing, filtering, and detail view.

use dioxus::prelude::*;
use subsonic::{Playlist, Song, StarKind};

use crate::album;
use crate::artist;
use crate::favourites::FavouriteButton;
use crate::icons::{Icon, Svg};
use crate::offline::{
    self, LibrarySync, Server, cached_playlists, load_playlist, load_playlists, tracks_from,
    use_offline,
};
use crate::queue::{PlayFrom, Target, use_menus};
use crate::views::{ArtistCredits, Cover, LoadFailed, SavedBadge, play_playlist};
use crate::widgets::SearchField;
use crate::{
    NavHistory, NowPlaying, Popup, Popups, View, fmt_duration, navigate, show_popup, use_client,
};

/// Search query on the Playlists page, kept in context so it survives visiting a playlist.
#[derive(Clone, Copy)]
pub struct PlaylistQuery(pub Signal<String>);

/// Most recently loaded playlist list, shared so returning to Playlists is instant
/// and keyboard commands can resolve a playlist's name.
#[derive(Clone, Copy)]
pub struct PlaylistCache(pub Signal<Option<Vec<Playlist>>>);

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

/// Toolbar search field shown when viewing Playlists.
#[component]
pub fn PlaylistTools() -> Element {
    let PlaylistQuery(mut query) = use_context();
    rsx! {
        div { class: "library-tools",
            SearchField {
                value: query(),
                placeholder: "Search playlists…",
                on_input: move |q| query.set(q),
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
        (Some(list), _) => list,
        (None, Some(Ok(list))) => list,
        (None, Some(Err(_))) => {
            return rsx! { LoadFailed { what: "playlists", on_retry: move |_| loaded.restart() } };
        }
        (None, None) => {
            return rsx! { div { class: "page-loading muted", "Loading playlists…" } };
        }
    };

    if playlists.is_empty() {
        return rsx! {
            div { class: "empty muted", "No playlists yet." }
        };
    }

    let q = query();
    let visible = filter_and_sort(playlists, &q);
    if visible.is_empty() {
        return rsx! {
            div { class: "empty muted", "No playlists match “{q}”." }
        };
    }

    let me = client.login().username.clone();
    let offline_now = (server.unreachable)();

    rsx! {
        div { class: "playlists-page",
            div { class: "artist-grid playlist-grid", class: if offline_now { "offline" },
                for (idx, pl) in visible.into_iter().enumerate() {
                    {
                        let id = pl.id.clone();
                        let name = pl.name.clone();
                        let cover = pl.cover_art.clone();
                        let target = Target::Playlist {
                            id: id.clone(),
                            name: name.clone(),
                        };
                        let overlays = hovered.read().as_ref() == Some(&id)
                            || focused.read().as_ref() == Some(&id);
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
                                key: "{id}",
                                class: "card playlist-card",
                                tabindex: "-1",
                                "data-playlist": "{id}",
                                "data-index": "{idx}",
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
                                onfocusin: {
                                    let id = id.clone();
                                    move |_| focused.set(Some(id.clone()))
                                },
                                onfocusout: {
                                    let id = id.clone();
                                    move |_| {
                                        if focused.peek().as_ref() == Some(&id) {
                                            focused.set(None);
                                        }
                                    }
                                },
                                onclick: {
                                    let id = id.clone();
                                    move |_| navigate(view, history, View::Playlist(id.clone()))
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
                                                let (client, id) = (client.clone(), id.clone());
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    spawn(play_playlist(client.clone(), popups, id.clone(), false));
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

/// Detail page for a single playlist: cover & metadata on the left, track list on the right.
#[component]
pub fn PlaylistDetail(id: String) -> Element {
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

    let mut loaded = use_resource({
        let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
        move || {
            let (client, offline, id) = (client.clone(), offline.clone(), id.clone());
            async move { load_playlist(&client, &offline, Some(server), &id).await }
        }
    });

    use_effect(move || {
        if let Some(Err(e)) = &*loaded.read() {
            show_popup(popups, Popup::load("Couldn't load this playlist", e));
        }
    });

    let files = use_memo({
        let offline = offline.clone();
        move || {
            let _ = (sync.saved)();
            let binding = loaded.read();
            let Some(Ok(p)) = &*binding else {
                return Vec::new();
            };
            p.entry
                .iter()
                .map(|s| offline.store().and_then(|store| store.local_uri(&s.id)))
                .collect::<Vec<_>>()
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

    let files = files.read();
    let tracks = tracks_from(&client, &p.entry, &files);
    let offline_now = (server.unreachable)();
    let (name, source) = (
        p.playlist.name.clone(),
        Some(format!("playlist:{}", p.playlist.id)),
    );
    let play_from = {
        let (tracks, name, source) = (tracks.clone(), name.clone(), source.clone());
        move |start: usize| crate::queues::play(tracks.clone(), start, None, &name, source.clone())
    };
    let play = {
        let tracks = tracks.clone();
        move |shuffle: bool| {
            let (tracks, name, source) = (tracks.clone(), name.clone(), source.clone());
            move |_| {
                if tracks.is_empty() {
                    return;
                }
                let start = if shuffle {
                    (crate::catalog::seed() % tracks.len().max(1) as u64) as usize
                } else {
                    0
                };
                crate::queues::play(tracks.clone(), start, Some(shuffle), &name, source.clone());
            }
        }
    };

    let n = p.entry.len() as u32;
    let total_dur: u32 = if p.playlist.duration > 0 {
        p.playlist.duration
    } else {
        p.entry.iter().filter_map(|s| s.duration).sum()
    };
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

    rsx! {
        div { class: "album-page playlist-page",
            if let Some(cover) = &p.playlist.cover_art {
                div { key: "{cover}", class: "album-backdrop",
                    "data-wash": offline::cover_src(cover, 300, None),
                }
            }
            div { class: "album-side",
                Cover { cover: p.playlist.cover_art.clone(), size: 600, placeholder: 300 }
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
                                    p.playlist.id.clone(),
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
                    }
                }
            }
            section { class: "panel album-tracks",
                if p.entry.is_empty() {
                    div { class: "empty muted", "This playlist is empty." }
                } else {
                    table { class: "tracks remix-tracks playlist-tracks", class: if offline_now { "offline" },
                        colgroup {
                            col { class: "num" }
                            col { class: "art-col" }
                            col { class: "title" }
                            col { class: "artist" }
                            col { class: "album-col" }
                            col { class: "fav" }
                            col { class: "saved" }
                            col { class: "dur" }
                        }
                        for (i, s) in p.entry.iter().enumerate() {
                            {
                                let is_saved = files.get(i).is_some_and(Option::is_some);
                                let unavailable = offline_now && !is_saved;
                                let is_playing = playing_id.as_deref() == Some(s.id.as_str());
                                let target = one_playlist_track(&tracks, i, s, &p.playlist.id);
                                let (title_parts, extra_remixer) = artist::title_with_remixers(s);
                                let album_id = s.album_id.clone();
                                let album_name = s.album.clone().unwrap_or_default();
                                rsx! {
                                    tr {
                                        key: "{i}-{s.id}",
                                        class: if is_playing { "playing" },
                                        class: if unavailable { "unavailable" },
                                        tabindex: "-1",
                                        "data-track": "{i}",
                                        title: if unavailable { "Not synced yet: can't play while offline" },
                                        ondoubleclick: {
                                            let play_from = play_from.clone();
                                            move |_| play_from(i)
                                        },
                                        oncontextmenu: {
                                            let target = target.clone();
                                            move |e: MouseEvent| menus.open(&e, target.clone())
                                        },
                                        td { class: "num",
                                            span { class: "n", "{i + 1}" }
                                            button { class: "row-play", title: "Play",
                                                onclick: {
                                                    let play_from = play_from.clone();
                                                    move |_| play_from(i)
                                                },
                                                Svg { icon: Icon::Play }
                                            }
                                        }
                                        td { class: "art-cell",
                                            div { class: "remix-art",
                                                Cover {
                                                    cover: s.cover_art.clone(),
                                                    size: 96,
                                                    album: s.album_id.clone(),
                                                }
                                            }
                                        }
                                        td { class: "title",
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
                                        td { class: "muted artist",
                                            ArtistCredits {
                                                parts: artist::song_credits(s),
                                                class: "row-artist",
                                                stop_double_click: true,
                                            }
                                        }
                                        td { class: "muted album-col",
                                            if let Some(alb_id) = album_id {
                                                button {
                                                    class: "link row-artist",
                                                    title: "Open {album_name}",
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
                                        td { class: "fav",
                                            FavouriteButton {
                                                kind: StarKind::Song,
                                                id: s.id.clone(),
                                                album: s.album_id.clone(),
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
            }
        }
    }
}

fn one_playlist_track(tracks: &[player::Track], i: usize, song: &Song, playlist: &str) -> Target {
    Target::Tracks {
        tracks: tracks.get(i).cloned().into_iter().collect(),
        name: song.title.clone(),
        from: Some(PlayFrom::Playlist {
            playlist: playlist.to_owned(),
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
}
