//! The now playing view: the playing song filling the window, over whatever
//! page was open (still there when it closes). The cover large on a wash of
//! its colours, the song, the controls, and what's up next (all of it,
//! scrolling). Opened from the
//! bar's cover or title; Escape or the button at the top closes it, as does
//! playback ending with nothing left queued.

use std::rc::Rc;

use dioxus::prelude::*;
use player::{Command, Entry, Queue, Repeat};

use subsonic::Client;

use crate::artist::CreditPart;
use crate::icons::{Icon, Svg};
use crate::offline::{Offline, Server};
use crate::timeline::{Segment, Standing, Timeline};
use crate::views::{
    ArtistCredits, Cover, PlaybackControls, SeekBar, VolumeControl, WindowControls,
};
use crate::{NavHistory, NowPlaying, Position, View, fmt_duration, navigate, use_player};

/// The size the view's cover is fetched at: the large one kept with
/// downloaded albums, so it's the same picture offline. The cover is drawn at
/// over half the window's height (`.np-view-art`), well past the album page's
/// 600 px in a large window.
pub fn cover_size() -> u32 {
    library::PINNED_LARGE_COVER_SIZE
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

/// Maximum "Up next" rows rendered in the Now Playing view so large queues
/// (such as a Favourites playlist) toggle open and closed instantaneously.
const UP_NEXT_LIMIT: usize = 50;

/// Up to [`UP_NEXT_LIMIT`] entries after the current one, in play order
/// (wrapping to the start when repeating the queue), plus how many more follow.
pub(crate) fn up_next_window(queue: &player::Queue) -> (Vec<Entry>, usize) {
    let entries = queue.entries();
    let Some(cur) = queue.current_index() else {
        return (Vec::new(), 0);
    };
    let after = entries[cur + 1..].iter();
    let wrapped = (queue.repeat() == Repeat::All).then(|| entries[..cur].iter());
    let total = entries.len() - cur - 1
        + if queue.repeat() == Repeat::All {
            cur
        } else {
            0
        };
    let shown: Vec<Entry> = after
        .chain(wrapped.into_iter().flatten())
        .take(UP_NEXT_LIMIT)
        .cloned()
        .collect();
    let more = total.saturating_sub(shown.len());
    (shown, more)
}

pub(crate) fn up_next(queue: &player::Queue) -> Vec<Entry> {
    up_next_window(queue).0
}

/// A title's parts up to its last word, and that word: the heart is kept with
/// it. A linked artist's name is never split, so a title ending in one (or in
/// one and a bracket, as `"… (Burial)"`) keeps the whole name as its last word.
fn split_last_word(mut parts: Vec<CreditPart>) -> (Vec<CreditPart>, Vec<CreditPart>) {
    if let Some(CreditPart::Text(t)) = parts.last_mut() {
        t.truncate(t.trim_end().len());
    }
    let mut tail = Vec::new();
    while let Some(part) = parts.pop() {
        let CreditPart::Text(t) = part else {
            tail.push(part);
            continue;
        };
        let word = t
            .rfind(char::is_whitespace)
            .map_or(0, |i| i + t[i..].chars().next().map_or(1, char::len_utf8));
        if word < t.len() {
            tail.push(CreditPart::Text(t[word..].to_owned()));
        }
        if word > 0 {
            parts.push(CreditPart::Text(t[..word].to_owned()));
            break;
        }
    }
    tail.reverse();
    (parts, tail)
}

/// How many characters the parts show.
fn shown_len(parts: &[CreditPart]) -> usize {
    parts
        .iter()
        .map(|p| match p {
            CreditPart::Text(t) | CreditPart::Artist { name: t, .. } => t.chars().count(),
        })
        .sum()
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
    let view = use_context::<Signal<View>>();
    let history = use_context::<NavHistory>();
    let player = use_player();
    // Nothing playing any more (the queue emptied or removed): close.
    use_effect(move || {
        if np.read().track.is_none() && *open.peek() {
            open.set(false);
        }
    });
    // Each new song starts up next from the top, where what follows it is, and
    // keeps the active timeline segment centered if the timeline scrolls.
    let current = use_memo(move || np.read().queue.current_id());
    use_effect(move || {
        current();
        _ = dioxus::document::eval(
            "document.querySelector('.np-view-next ol')?.scrollTo(0, 0); \
             document.querySelector('.np-tl-rail.scrollable .np-tl-seg.current')\
               ?.scrollIntoView({ block: 'nearest', inline: 'center' });",
        );
    });
    if !open() {
        return rsx! {};
    }
    let NowPlaying { track, queue, .. } = np();
    let Some(t) = track else {
        return rsx! {};
    };
    let song = t.song;
    // Remixers the title names link from it; any others follow the artist.
    let (title_parts, extra_remixer) = crate::artist::title_with_remixers(&song);
    let (title_head, title_last) = split_last_word(title_parts);
    let title_end = if shown_len(&title_last) <= 24 {
        "np-view-title-end"
    } else {
        ""
    };
    let (next, more_in_queue) = up_next_window(&queue);
    let window = dioxus::desktop::use_window();
    let (w_drag, w_dbl) = (window.clone(), window);

    rsx! {
        div { class: "np-view", role: "dialog", aria_label: "Now playing", tabindex: "-1",
            onmounted: move |e| async move { _ = e.set_focus(true).await; },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Named(NamedKey::Escape) {
                    e.prevent_default();
                    open.set(false);
                    _ = dioxus::document::eval("window.__keys?.restoreNp();");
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
                    onclick: move |_| {
                        open.set(false);
                        _ = dioxus::document::eval("window.__keys?.restoreNp();");
                    },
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
                                ArtistCredits {
                                    parts: title_head,
                                    class: "np-view-artist-link",
                                    close_now_playing: true,
                                    wraps: true,
                                }
                                // A word too long for a line may still break.
                                span { class: title_end,
                                    ArtistCredits {
                                        parts: title_last,
                                        class: "np-view-artist-link",
                                        close_now_playing: true,
                                        wraps: true,
                                    }
                                    crate::favourites::FavouriteButton { kind: library::StarKind::Song,
                                        id: song.id.clone(), album: song.album_id.clone(),
                                        class: "icon-button flat np-view-favourite" }
                                }
                            }
                            div { class: "np-view-artist",
                                ArtistCredits {
                                    parts: crate::artist::song_credits(&song),
                                    class: "np-view-artist-link",
                                    close_now_playing: true,
                                }
                                if let Some(remixer) = extra_remixer {
                                    span { class: "np-view-remixer muted",
                                        ArtistCredits {
                                            parts: remixer,
                                            class: "np-view-artist-link",
                                            close_now_playing: true,
                                        }
                                    }
                                }
                            }
                            if let (Some(album), Some(id)) = (&song.album, &song.album_id) {
                                button { class: "link np-view-album", title: "Open the album",
                                    onclick: {
                                        let id = id.clone();
                                        move |_| {
                                            navigate(view, history, View::Album(id.clone()));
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
                                    li { key: "{e.id}", class: "np-view-next-row",
                                        "data-entry": "{e.id}",
                                        tabindex: "-1",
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
                                if more_in_queue > 0 {
                                    li { class: "np-view-next-more muted",
                                        "+{crate::views::count(more_in_queue)} more in queue"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            QueueTimeline { queue: QueueProp(queue) }
        }
    }
}

/// Watches `.np-tl`'s width and updates `capacity` whenever the segment count
/// that fits comfortably changes.
async fn listen_timeline_capacity(mut capacity: Signal<usize>) {
    let mut eval = dioxus::document::eval(
        r#"
        let sent = null, el = null, ro = null;
        const report = () => {
            if (!el) return;
            const w = el.getBoundingClientRect().width;
            if (w <= 0) return;
            const n = Math.max(9, Math.min(36, Math.floor(Math.max(0, w - 140) / 44)));
            if (n !== sent) {
                sent = n;
                dioxus.send(n);
            }
        };
        const attach = () => {
            const next = document.querySelector('.np-tl');
            if (next === el) return;
            if (ro) ro.disconnect();
            el = next;
            if (el) {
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
    while let Ok(n) = eval.recv::<usize>().await {
        if *capacity.peek() != n {
            capacity.set(n);
        }
    }
}

/// Pointer-equality wrapper so Dioxus props diffing on `QueueTimeline` is O(1).
#[derive(Clone)]
struct QueueProp(std::sync::Arc<Queue>);

impl PartialEq for QueueProp {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Chronological progress across the queue/album, along the bottom of the now
/// playing view. Clicking any point seeks directly to that track and offset.
#[component]
fn QueueTimeline(queue: QueueProp) -> Element {
    let QueueProp(queue) = queue;
    let queues = use_context::<Signal<crate::queues::Queues>>();
    let source = queues.read().active_slot().source.clone();
    let capacity = use_signal(|| {
        let win = dioxus::desktop::window();
        let width = win.inner_size().to_logical::<f64>(win.scale_factor()).width;
        crate::timeline::window_capacity(width)
    });
    use_hook(|| spawn(listen_timeline_capacity(capacity)));
    let Some(tl) = Timeline::from_queue_with_source(&queue, source.as_deref(), capacity()) else {
        return rsx! {};
    };
    let total = fmt_duration(tl.total_secs.min(u64::from(u32::MAX)) as u32);
    let scrollable = tl.scrollable;

    rsx! {
        section { class: "np-tl", aria_label: "Queue progress",
            div { class: "np-tl-tip", "aria-hidden": "true",
                div { class: "np-tl-tip-head",
                    span { class: "np-tl-tip-title" }
                    span { class: "np-tl-tip-time" }
                }
                div { class: "np-tl-tip-sub muted" }
            }
            div { class: "np-tl-meta muted",
                span { class: "np-tl-times",
                    TimelineElapsed {
                        before_current_secs: tl.before_current_secs,
                        current_track_secs: tl.current_track_secs,
                    }
                    " / {total}"
                }
                span { class: "np-tl-label", "{tl.label}" }
            }
            div { class: "np-tl-row",
                if let Some(cap) = tl.left_cap {
                    TimelineSegment {
                        seg: cap,
                        current_track_secs: tl.current_track_secs,
                    }
                }
                div { class: "np-tl-rail", class: if scrollable { "scrollable" },
                    for (i, seg) in tl.segments.into_iter().enumerate() {
                        TimelineSegment {
                            key: "{i}-{seg.start_secs}-{seg.duration_secs}",
                            seg,
                            current_track_secs: tl.current_track_secs,
                        }
                    }
                }
                if let Some(cap) = tl.right_cap {
                    TimelineSegment {
                        seg: cap,
                        current_track_secs: tl.current_track_secs,
                    }
                }
            }
        }
    }
}

#[component]
fn TimelineElapsed(before_current_secs: u64, current_track_secs: u32) -> Element {
    let Position(position) = use_context::<Position>();
    let elapsed = crate::timeline::elapsed_secs(before_current_secs, current_track_secs, position())
        .min(u64::from(u32::MAX)) as u32;
    rsx! { span { class: "np-tl-elapsed", {fmt_duration(elapsed)} } }
}

#[component]
fn TimelineCurrentFill(current_track_secs: u32) -> Element {
    let Position(position) = use_context::<Position>();
    let fill = crate::timeline::fill_fraction(current_track_secs, position());
    rsx! {
        span { class: "np-tl-fill", style: "transform: scaleX({fill:.4});" }
    }
}

#[component]
fn TimelineSegment(seg: Segment, current_track_secs: u32) -> Element {
    let player = use_player();
    let mut el = use_signal(|| None::<Rc<MountedData>>);
    let standing_class = match seg.standing {
        Standing::Played => "played",
        Standing::Current => "current",
        Standing::Upcoming => "upcoming",
    };
    let group_class = if seg.group_start { "group-start" } else { "" };
    let album_class = if seg.is_collapsed_album() {
        "album"
    } else {
        ""
    };
    let ellipsis_badge = seg.ellipsis_badge().map(str::to_owned);
    let ellipsis_class = if ellipsis_badge.is_some() {
        "ellipsis"
    } else {
        ""
    };
    let title = seg.title().to_owned();
    let subtitle = seg.subtitle();
    let dur = seg.duration_secs;
    let start = seg.start_secs;
    let weight = seg.weight;
    let is_current = seg.standing == Standing::Current;

    rsx! {
        button {
            class: "np-tl-seg {standing_class} {group_class} {album_class} {ellipsis_class}",
            r#type: "button",
            style: if ellipsis_badge.is_none() { format!("flex-grow: {weight};") },
            aria_label: "{title}",
            "data-title": "{title}",
            "data-sub": "{subtitle}",
            "data-dur": "{dur}",
            "data-start": "{start}",
            onmounted: move |m| el.set(Some(m.data())),
            onclick: move |e: MouseEvent| {
                let click_x = e.client_coordinates().x;
                let seg = seg.clone();
                let player = player.clone();
                spawn(async move {
                    let frac = if let Some(node) = el.peek().clone()
                        && let Ok(rect) = node.get_client_rect().await
                        && rect.width() > 0.0
                    {
                        ((click_x - rect.min_x()) / rect.width()).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    if let Some((id, position)) = seg.seek_at(frac) {
                        player.send(Command::JumpTo { id, position });
                    }
                });
            },
            if let Some(ref badge) = ellipsis_badge {
                span { class: "np-tl-cap", "{badge}" }
            } else {
                span { class: "np-tl-bar",
                    if is_current {
                        TimelineCurrentFill { current_track_secs }
                    } else if seg.standing == Standing::Played {
                        span { class: "np-tl-fill full" }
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

    fn text(s: &str) -> CreditPart {
        CreditPart::Text(s.into())
    }

    fn link(name: &str) -> CreditPart {
        CreditPart::Artist {
            id: name.into(),
            name: name.into(),
        }
    }

    #[test]
    fn the_title_splits_before_its_last_word() {
        let split = |t: &str| split_last_word(vec![text(t)]);
        assert_eq!(
            split("Tomorrow's Here Today"),
            (vec![text("Tomorrow's Here ")], vec![text("Today")])
        );
        assert_eq!(split("Solitude"), (vec![], vec![text("Solitude")]));
        assert_eq!(
            split("Feijão  Dois "),
            (vec![text("Feijão  ")], vec![text("Dois")])
        );
    }

    #[test]
    fn a_linked_remixer_stays_whole_in_the_last_word() {
        // The link is mid-title: only the text after it splits.
        assert_eq!(
            split_last_word(vec![
                text("C O S M ("),
                link("Daniel Avery"),
                text(" remix)")
            ]),
            (
                vec![text("C O S M ("), link("Daniel Avery"), text(" ")],
                vec![text("remix)")]
            )
        );
        // The link ends the title: it and the brackets around it are the word.
        let parts = vec![
            text("Glitter ("),
            link("Factory Floor"),
            text(" & "),
            link("Burial"),
            text(")"),
        ];
        assert_eq!(
            split_last_word(parts),
            (
                vec![text("Glitter ("), link("Factory Floor"), text(" & ")],
                vec![link("Burial"), text(")")]
            )
        );
        assert_eq!(
            split_last_word(vec![text("Glitter ("), link("Burial"), text(")")]),
            (
                vec![text("Glitter ")],
                vec![text("("), link("Burial"), text(")")]
            )
        );
        assert_eq!(shown_len(&[text("("), link("Feijão"), text(")")]), 8);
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
