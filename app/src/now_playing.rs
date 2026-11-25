//! The now playing view: the playing song filling the window, over whatever
//! page was open (still there when it closes). The cover large on a wash of
//! its colours, the song, the controls, and what's up next (all of it,
//! scrolling). Opened from the
//! bar's cover or title; Escape or the button at the top closes it, as does
//! playback ending with nothing left queued.

use dioxus::prelude::*;
use player::{Command, Entry, Repeat};

use subsonic::Client;

use crate::icons::{Icon, Svg};
use crate::offline::{Offline, Server};
use crate::views::{Cover, PlaybackControls, SeekBar, VolumeControl, WindowControls};
use crate::{NowPlaying, View, fmt_duration, use_player};

/// The size the view's cover is fetched at: 600 px (the album page's, and
/// downloaded albums') shows sharp at the size it's drawn, up to about 600 px;
/// a scaled-up (HiDPI) display needs more.
pub fn cover_size() -> u32 {
    if dioxus::desktop::window().scale_factor() > 1.25 {
        1000
    } else {
        600
    }
}

/// For the signed-in shell: fetches the view's cover for the song playing and
/// the one after it as soon as they're lined up, so opening the view, or
/// moving on with it open, doesn't wait on the server making that size.
pub fn use_cover_prefetch(client: Client, offline: Offline) {
    let np = use_context::<Signal<NowPlaying>>();
    let server = use_context::<Server>();
    let wanted = use_memo(move || {
        let q = np.read().queue.clone();
        [q.current_id(), q.next(false)]
            .into_iter()
            .flatten()
            .filter_map(|id| q.get(id)?.track.song.cover_art.clone())
            .collect::<Vec<_>>()
    });
    use_effect(move || {
        let size = cover_size();
        for id in wanted() {
            crate::offline::prefetch_cover(&client, &offline, server, &id, size);
        }
    });
}

/// Whether the now playing view is open.
#[derive(Clone, Copy)]
pub struct NowPlayingOpen(pub Signal<bool>);

/// The entries after the current one, in play order (wrapping to the start
/// when repeating the queue).
pub(crate) fn up_next(queue: &player::Queue) -> Vec<Entry> {
    let entries = queue.entries();
    let Some(cur) = queue.current_index() else {
        return Vec::new();
    };
    let after = entries[cur + 1..].iter();
    let wrapped = (queue.repeat() == Repeat::All).then(|| entries[..cur].iter());
    after
        .chain(wrapped.into_iter().flatten())
        .cloned()
        .collect()
}

/// A title up to its last word, and that word: the heart is kept with it.
fn split_last_word(title: &str) -> (&str, &str) {
    let title = title.trim_end();
    match title.rfind(char::is_whitespace) {
        Some(i) => {
            let w = i + title[i..].chars().next().map_or(1, char::len_utf8);
            (&title[..w], &title[w..])
        }
        None => ("", title),
    }
}

/// The title shown whole, smaller the longer it is, so a long one doesn't
/// crowd out the controls.
fn title_size(title: &str) -> &'static str {
    match title.chars().count() {
        0..=40 => "",
        41..=80 => "long",
        _ => "longer",
    }
}

#[component]
pub fn NowPlayingView() -> Element {
    let NowPlayingOpen(mut open) = use_context::<NowPlayingOpen>();
    let np = use_context::<Signal<NowPlaying>>();
    let mut view = use_context::<Signal<View>>();
    let player = use_player();
    // Nothing playing any more (the queue emptied or removed): close.
    use_effect(move || {
        if np.read().track.is_none() && *open.peek() {
            open.set(false);
        }
    });
    // Each new song starts up next from the top, where what follows it is.
    let current = use_memo(move || np.read().queue.current_id());
    use_effect(move || {
        current();
        _ = dioxus::document::eval("document.querySelector('.np-view-next ol')?.scrollTo(0, 0);");
    });
    if !open() {
        return rsx! {};
    }
    let NowPlaying { track, queue, .. } = np();
    let Some(t) = track else {
        return rsx! {};
    };
    let song = t.song;
    let (title_head, title_last) = split_last_word(&song.title);
    let next = up_next(&queue);
    let window = dioxus::desktop::use_window();
    let (w_drag, w_dbl) = (window.clone(), window);

    rsx! {
        div { class: "np-view", role: "dialog", aria_label: "Now playing", tabindex: "-1",
            onmounted: move |e| async move { _ = e.set_focus(true).await; },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Named(NamedKey::Escape) {
                    e.prevent_default();
                    open.set(false);
                }
            },
            // The cover's colours as gradients (app/assets/backdrop.js), from
            // the bar's copy, which it shows already.
            if let Some(cover) = &song.cover_art {
                div { key: "{cover}", class: "np-view-backdrop",
                    "data-wash": crate::offline::cover_src(cover, 96, song.album_id.as_deref()),
                }
            }
            // The window's titlebar while this is open: empty space drags.
            header { class: "np-view-bar",
                onmousedown: move |e: MouseEvent| {
                    if e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Primary) {
                        w_drag.drag();
                    }
                },
                ondoubleclick: move |_| w_dbl.toggle_maximized(),
                button { class: "icon-button flat np-view-close", title: "Close now playing",
                    onmousedown: |e| e.stop_propagation(),
                    ondoubleclick: |e| e.stop_propagation(),
                    onclick: move |_| open.set(false),
                    Svg { icon: Icon::ChevronDown }
                }
                div { class: "drag-space" }
                WindowControls {}
            }
            div { class: "np-view-main",
                div { class: "np-view-art",
                    // The bar's size, which it has, until this one comes.
                    Cover { cover: song.cover_art.clone(), size: cover_size(), album: song.album_id.clone(),
                        placeholder: 96 }
                }
                div { class: "np-view-side",
                    div { class: "np-view-details",
                        div { class: "np-view-song",
                            // The heart follows the title's last word, kept on its
                            // line, however the title wraps.
                            h1 { class: "np-view-title {title_size(&song.title)}",
                                "{title_head}"
                                // A word too long for a line may still break.
                                span { class: if title_last.chars().count() <= 24 { "np-view-title-end" },
                                    "{title_last}"
                                    crate::favourites::FavouriteButton { kind: library::StarKind::Song,
                                        id: song.id.clone(), album: song.album_id.clone(),
                                        class: "icon-button flat np-view-favourite" }
                                }
                            }
                            div { class: "np-view-artist", {song.artist.clone().unwrap_or_default()} }
                            if let (Some(album), Some(id)) = (&song.album, &song.album_id) {
                                button { class: "link np-view-album", title: "Open the album",
                                    onclick: {
                                        let id = id.clone();
                                        move |_| {
                                            view.set(View::Album(id.clone()));
                                            open.set(false);
                                        }
                                    },
                                    "{album}"
                                }
                            }
                        }
                        SeekBar { duration: song.duration.unwrap_or(0) }
                        PlaybackControls {}
                        div { class: "np-view-volume", VolumeControl {} }
                    }
                    if !next.is_empty() {
                        section { class: "np-view-next",
                            h2 { "Up next" }
                            ol {
                                for e in next {
                                    li { key: "{e.id}", class: "np-view-next-row", "data-entry": "{e.id}",
                                        title: "Play now",
                                        onclick: {
                                            let player = player.clone();
                                            let id = e.id;
                                            move |_| player.send(Command::Jump(id))
                                        },
                                        Cover { cover: e.track.song.cover_art.clone(), size: 96, album: e.track.song.album_id.clone() }
                                        div { class: "np-view-next-text",
                                            div { class: "title", "{e.track.song.title}" }
                                            div { class: "muted", {e.track.song.artist.clone().unwrap_or_default()} }
                                        }
                                        span { class: "muted dur", {fmt_duration(e.track.song.duration.unwrap_or(0))} }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(n: usize, current: usize) -> player::Queue {
        let mut q = player::Queue::new(1);
        q.replace(
            (0..n)
                .map(|i| player::Track {
                    song: subsonic::Song {
                        id: format!("s{i}"),
                        ..Default::default()
                    },
                    stream_url: String::new(),
                })
                .collect(),
            current,
        );
        q
    }

    fn ids(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|e| e.track.song.id.as_str()).collect()
    }

    #[test]
    fn the_title_splits_before_its_last_word() {
        assert_eq!(
            split_last_word("Tomorrow's Here Today"),
            ("Tomorrow's Here ", "Today")
        );
        assert_eq!(split_last_word("Solitude"), ("", "Solitude"));
        assert_eq!(split_last_word("Feijão  Dois "), ("Feijão  ", "Dois"));
    }

    #[test]
    fn up_next_follows_play_order() {
        let mut q = queue(6, 2);
        assert_eq!(ids(&up_next(&q)), ["s3", "s4", "s5"]);
        q.set_current(q.entries().get(4).map(|e| e.id));
        assert_eq!(ids(&up_next(&q)), ["s5"]);
        // Repeating the queue: it wraps round to the start.
        q.set_repeat(Repeat::All);
        assert_eq!(ids(&up_next(&q)), ["s5", "s0", "s1", "s2", "s3"]);
        q.set_current(None);
        assert!(up_next(&q).is_empty());
    }
}
