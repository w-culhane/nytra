//! The now playing view: cover size, prefetching, and the "Up next" order.

use player::{Entry, Repeat};
use subsonic::Client;

use crate::offline::Offline;
use crate::state::Shared;

/// The size the view's cover is fetched at: the large one kept with
/// downloaded albums, so it's the same picture offline.
pub fn cover_size() -> u32 {
    library::PINNED_LARGE_COVER_SIZE
}

/// Prefetches the large cover for the currently playing track and the next one.
pub fn prefetch_covers(shared: &Shared, client: &Client, offline: &Offline) {
    let queue = shared.with_now_playing(|np| np.queue.clone());
    let unreachable = shared.unreachable();
    let size = cover_size();
    for id in [queue.current_id(), queue.next(false)]
        .into_iter()
        .flatten()
    {
        if let Some(cover_id) = queue.get(id).and_then(|e| e.track.song.cover_art.clone()) {
            crate::offline::prefetch_cover(client, offline, unreachable, &cover_id, size);
        }
    }
}

/// Maximum "Up next" rows rendered in the Now Playing view so large queues
/// (such as a Favourites playlist) toggle open and closed instantaneously.
pub const UP_NEXT_LIMIT: usize = 50;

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

#[cfg(test)]
pub(crate) fn up_next(queue: &player::Queue) -> Vec<Entry> {
    up_next_window(queue).0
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
