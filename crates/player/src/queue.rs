//! The play queue as data: what plays in what order, independent of GStreamer.
//!
//! Entries have stable ids, so edits (insert, remove, move) never confuse which
//! entry is current or lined up next, and the same song can be queued twice.
//! `entries` is always the play order. With shuffle on, the order from before
//! shuffling is kept so turning shuffle off restores it.

use std::collections::HashMap;
use std::sync::Arc;

use crate::Track;

/// Identifies one queue entry for as long as it stays queued. Never reused.
pub type EntryId = u64;

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: EntryId,
    pub track: Arc<Track>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && (Arc::ptr_eq(&self.track, &other.track) || self.track == other.track)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Off,
    /// After the last entry, start again from the first.
    All,
    /// Play the current entry again when it ends. Next/Previous still move on.
    One,
}

/// Where added tracks go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Right after the current entry (at the front if there is none).
    Next,
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Queue {
    entries: Vec<Entry>,
    current: Option<EntryId>,
    /// With shuffle on: every entry's id in unshuffled order.
    unshuffled: Option<Vec<EntryId>>,
    repeat: Repeat,
    next_id: EntryId,
    rng: u64,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new(1)
    }
}

impl Queue {
    /// `seed` drives shuffling: the same seed and edits give the same order.
    pub fn new(seed: u64) -> Self {
        Self {
            entries: Vec::new(),
            current: None,
            unshuffled: None,
            repeat: Repeat::Off,
            next_id: 1,
            rng: seed | 1,
        }
    }

    // ---- Reading -------------------------------------------------------------

    /// In play order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, id: EntryId) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn index_of(&self, id: EntryId) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    /// The entry playing, loading, or ready to resume.
    pub fn current(&self) -> Option<&Entry> {
        self.current.and_then(|id| self.get(id))
    }

    pub fn current_id(&self) -> Option<EntryId> {
        self.current
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current.and_then(|id| self.index_of(id))
    }

    pub fn shuffle(&self) -> bool {
        self.unshuffled.is_some()
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// With shuffle on, the unshuffled order as indices into [`entries`](Self::entries),
    /// to save and [`restore`](Self::restore) it.
    pub fn unshuffled_indices(&self) -> Option<Vec<usize>> {
        let order = self.unshuffled.as_ref()?;
        let index: HashMap<EntryId, usize> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id, i))
            .collect();
        order.iter().map(|id| index.get(id).copied()).collect()
    }

    /// What follows the current entry: when it ends (`auto`), or on Next.
    pub fn next(&self, auto: bool) -> Option<EntryId> {
        let i = self.current_index()?;
        if auto && self.repeat == Repeat::One {
            return self.current;
        }
        match self.entries.get(i + 1) {
            Some(e) => Some(e.id),
            None if self.repeat != Repeat::Off => self.entries.first().map(|e| e.id),
            None => None,
        }
    }

    /// What Previous goes back to (wrapping to the last entry when repeating).
    pub fn previous(&self) -> Option<EntryId> {
        let i = self.current_index()?;
        match i.checked_sub(1) {
            Some(p) => Some(self.entries[p].id),
            None if self.repeat != Repeat::Off => self.entries.last().map(|e| e.id),
            None => None,
        }
    }

    // ---- Editing -------------------------------------------------------------

    /// Replaces everything with `tracks`, making `start` current. With shuffle
    /// on, `start` comes first and the rest follow in random order. Returns the
    /// current entry (None if `tracks` is empty).
    pub fn replace(&mut self, tracks: Vec<Track>, start: usize) -> Option<EntryId> {
        self.entries = self.make_entries(tracks);
        let start = self
            .entries
            .get(start)
            .or(self.entries.first())
            .map(|e| e.id);
        self.current = start;
        if self.unshuffled.is_some() {
            self.unshuffled = Some(self.ids());
            if let Some(i) = self.current_index() {
                let e = self.entries.remove(i);
                self.entries.insert(0, e);
            }
            self.shuffle_from(1);
        }
        start
    }

    /// Replaces everything with a saved queue: `tracks` in play order, the
    /// current one, the unshuffled order if shuffled (as from
    /// [`unshuffled_indices`](Self::unshuffled_indices); one that doesn't list
    /// every track exactly once means unshuffled), and the repeat mode.
    pub fn restore(
        &mut self,
        tracks: Vec<Track>,
        current: Option<usize>,
        unshuffled: Option<Vec<usize>>,
        repeat: Repeat,
    ) {
        self.entries = self.make_entries(tracks);
        self.current = current.and_then(|i| self.entries.get(i)).map(|e| e.id);
        self.unshuffled = unshuffled.and_then(|order| {
            let mut seen = vec![false; self.entries.len()];
            let ok = order.len() == seen.len()
                && order
                    .iter()
                    .all(|&i| i < seen.len() && !std::mem::replace(&mut seen[i], true));
            ok.then(|| order.iter().map(|&i| self.entries[i].id).collect())
        });
        self.repeat = repeat;
    }

    /// Adds `tracks` in order at `place`. Returns their ids.
    pub fn add(&mut self, tracks: Vec<Track>, place: Place) -> Vec<EntryId> {
        let new = self.make_entries(tracks);
        let ids: Vec<EntryId> = new.iter().map(|e| e.id).collect();
        let at = match place {
            Place::Next => self.current_index().map_or(0, |i| i + 1),
            Place::End => self.entries.len(),
        };
        self.entries.splice(at..at, new);
        if let Some(order) = &mut self.unshuffled {
            let at = match place {
                Place::Next => self
                    .current
                    .and_then(|c| order.iter().position(|&id| id == c))
                    .map_or(0, |i| i + 1),
                Place::End => order.len(),
            };
            order.splice(at..at, ids.iter().copied());
        }
        ids
    }

    /// Removes the given entries (unknown ids are ignored). If that includes the
    /// current entry, the first remaining entry after it becomes current (none,
    /// if nothing remains after it). Returns whether the current entry changed.
    pub fn remove(&mut self, ids: &[EntryId]) -> bool {
        let gone = |id: &EntryId| ids.contains(id);
        let mut changed = false;
        if let Some(i) = self.current_index()
            && gone(&self.entries[i].id)
        {
            self.current = self.entries[i..].iter().map(|e| e.id).find(|id| !gone(id));
            changed = true;
        }
        self.entries.retain(|e| !gone(&e.id));
        if let Some(order) = &mut self.unshuffled {
            order.retain(|id| !gone(id));
        }
        changed
    }

    /// Moves an entry so that it ends up at index `to` of the play order
    /// (clamped to the end). With shuffle on, the unshuffled order is unchanged.
    /// Returns false if there is no such entry.
    pub fn move_to(&mut self, id: EntryId, to: usize) -> bool {
        let Some(from) = self.index_of(id) else {
            return false;
        };
        let e = self.entries.remove(from);
        self.entries.insert(to.min(self.entries.len()), e);
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.current = None;
        if let Some(order) = &mut self.unshuffled {
            order.clear();
        }
    }

    /// Makes `id` current, or nothing (an unknown id means nothing).
    pub fn set_current(&mut self, id: Option<EntryId>) {
        self.current = id.filter(|&id| self.get(id).is_some());
    }

    /// Turning shuffle on keeps what has played (up to and including the
    /// current entry) and shuffles what follows; with nothing current, it
    /// shuffles everything. Turning it off restores the unshuffled order.
    pub fn set_shuffle(&mut self, on: bool) {
        match (on, self.unshuffled.take()) {
            (true, None) => {
                self.unshuffled = Some(self.ids());
                self.shuffle_from(self.current_index().map_or(0, |i| i + 1));
            }
            (false, Some(order)) => {
                let rank: HashMap<EntryId, usize> =
                    order.iter().enumerate().map(|(i, &id)| (id, i)).collect();
                self.entries.sort_by_key(|e| rank.get(&e.id).copied());
            }
            (_, kept) => self.unshuffled = kept,
        }
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    // ---- Internals -----------------------------------------------------------

    fn ids(&self) -> Vec<EntryId> {
        self.entries.iter().map(|e| e.id).collect()
    }

    fn make_entries(&mut self, tracks: Vec<Track>) -> Vec<Entry> {
        tracks
            .into_iter()
            .map(|t| {
                let id = self.next_id;
                self.next_id += 1;
                Entry {
                    id,
                    track: Arc::new(t),
                }
            })
            .collect()
    }

    /// Fisher–Yates over `entries[from..]`, with xorshift.
    fn shuffle_from(&mut self, from: usize) {
        let Some(tail) = self.entries.get_mut(from..) else {
            return;
        };
        for i in (1..tail.len()).rev() {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            tail.swap(i, (self.rng % (i as u64 + 1)) as usize);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(n: usize) -> Track {
        Track {
            song: subsonic::Song {
                id: format!("s{n}"),
                title: format!("Song {n}"),
                ..Default::default()
            },
            stream_url: format!("http://x/{n}"),
            file: None,
        }
    }

    fn tracks(n: usize) -> Vec<Track> {
        (0..n).map(track).collect()
    }

    /// Song numbers in play order.
    fn order(q: &Queue) -> Vec<usize> {
        q.entries()
            .iter()
            .map(|e| e.track.song.id[1..].parse().unwrap())
            .collect()
    }

    fn song_of(q: &Queue, id: Option<EntryId>) -> Option<usize> {
        id.map(|id| q.get(id).unwrap().track.song.id[1..].parse().unwrap())
    }

    fn current_song(q: &Queue) -> Option<usize> {
        song_of(q, q.current_id())
    }

    #[test]
    fn replace_sets_current() {
        let mut q = Queue::new(1);
        let id = q.replace(tracks(3), 1);
        assert_eq!(id, q.current_id());
        assert_eq!(current_song(&q), Some(1));
        assert_eq!(order(&q), [0, 1, 2]);
        // Out of range starts at the first; empty has nothing current.
        q.replace(tracks(3), 9);
        assert_eq!(current_song(&q), Some(0));
        assert_eq!(q.replace(Vec::new(), 0), None);
        assert_eq!(q.current_id(), None);
    }

    #[test]
    fn ids_are_unique_even_for_the_same_song() {
        let mut q = Queue::new(1);
        q.replace(vec![track(0), track(0)], 0);
        q.add(vec![track(0)], Place::End);
        let mut ids: Vec<_> = q.entries().iter().map(|e| e.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn next_and_previous_with_repeat() {
        let mut q = Queue::new(1);
        q.replace(tracks(3), 2);
        assert_eq!(q.next(true), None);
        assert_eq!(q.next(false), None);
        q.set_repeat(Repeat::All);
        assert_eq!(song_of(&q, q.next(true)), Some(0));
        q.set_repeat(Repeat::One);
        assert_eq!(song_of(&q, q.next(true)), Some(2), "track end repeats");
        assert_eq!(song_of(&q, q.next(false)), Some(0), "Next moves on");

        q.set_current(Some(q.entries()[0].id));
        assert_eq!(song_of(&q, q.previous()), Some(2));
        q.set_repeat(Repeat::Off);
        assert_eq!(q.previous(), None);
        assert_eq!(song_of(&q, q.next(false)), Some(1));
    }

    #[test]
    fn add_next_and_end() {
        let mut q = Queue::new(1);
        q.add(vec![track(9)], Place::Next);
        assert_eq!(order(&q), [9], "nothing current: at the front");
        q.replace(tracks(3), 1);
        q.add(vec![track(7), track(8)], Place::Next);
        q.add(vec![track(9)], Place::End);
        assert_eq!(order(&q), [0, 1, 7, 8, 2, 9]);
        assert_eq!(song_of(&q, q.next(true)), Some(7));
    }

    #[test]
    fn remove_current_moves_to_the_following_entry() {
        let mut q = Queue::new(1);
        q.replace(tracks(5), 1);
        let ids: Vec<_> = q.entries().iter().map(|e| e.id).collect();
        assert!(!q.remove(&[ids[3]]));
        assert_eq!(current_song(&q), Some(1));
        assert!(q.remove(&[ids[1], ids[2]]));
        assert_eq!(current_song(&q), Some(4));
        assert_eq!(order(&q), [0, 4]);
        assert!(q.remove(&[ids[4]]));
        assert_eq!(q.current_id(), None, "nothing after it");
        assert_eq!(order(&q), [0]);
    }

    #[test]
    fn move_keeps_current_by_id() {
        let mut q = Queue::new(1);
        q.replace(tracks(4), 1);
        let last = q.entries()[3].id;
        assert!(q.move_to(last, 0));
        assert_eq!(order(&q), [3, 0, 1, 2]);
        assert_eq!(current_song(&q), Some(1));
        assert_eq!(q.current_index(), Some(2));
        assert!(q.move_to(last, 99));
        assert_eq!(order(&q), [0, 1, 2, 3]);
        assert!(!q.move_to(12345, 0));
    }

    #[test]
    fn shuffle_keeps_history_and_restores_order() {
        let mut q = Queue::new(42);
        q.replace(tracks(20), 4);
        q.set_shuffle(true);
        let shuffled = order(&q);
        assert_eq!(&shuffled[..5], [0, 1, 2, 3, 4], "played part untouched");
        assert_ne!(&shuffled[5..], (5..20).collect::<Vec<_>>(), "rest shuffled");
        let mut sorted = shuffled.clone();
        sorted.sort();
        assert_eq!(sorted, (0..20).collect::<Vec<_>>());
        assert_eq!(current_song(&q), Some(4));

        q.set_shuffle(true); // already on: no reshuffle
        assert_eq!(order(&q), shuffled);

        // Move on, then turn it off: original order, same current entry.
        q.set_current(Some(q.entries()[10].id));
        let cur = current_song(&q);
        q.set_shuffle(false);
        assert_eq!(order(&q), (0..20).collect::<Vec<_>>());
        assert_eq!(current_song(&q), cur);
    }

    #[test]
    fn edits_while_shuffled_survive_unshuffling() {
        let mut q = Queue::new(7);
        q.replace(tracks(6), 2);
        q.set_shuffle(true);
        q.add(vec![track(10)], Place::Next);
        q.add(vec![track(11)], Place::End);
        assert_eq!(song_of(&q, q.next(true)), Some(10));
        let id5 = q
            .entries()
            .iter()
            .find(|e| e.track.song.id == "s5")
            .unwrap()
            .id;
        q.remove(&[id5]);
        q.move_to(q.entries()[0].id, 3); // reordering play order only
        q.set_shuffle(false);
        assert_eq!(order(&q), [0, 1, 2, 10, 3, 4, 11]);
    }

    #[test]
    fn replace_while_shuffled_plays_start_first() {
        let mut q = Queue::new(3);
        q.set_shuffle(true);
        q.replace(tracks(10), 6);
        assert_eq!(order(&q)[0], 6);
        assert_eq!(q.current_index(), Some(0));
        q.set_shuffle(false);
        assert_eq!(order(&q), (0..10).collect::<Vec<_>>());
        assert_eq!(current_song(&q), Some(6));
    }

    #[test]
    fn saves_and_restores() {
        let mut q = Queue::new(9);
        q.replace(tracks(8), 3);
        q.set_shuffle(true);
        q.set_repeat(Repeat::One);
        let saved: Vec<Track> = q.entries().iter().map(|e| Track::clone(&e.track)).collect();
        let (current, order) = (q.current_index(), q.unshuffled_indices());

        let mut r = Queue::new(1);
        r.restore(saved.clone(), current, order, Repeat::One);
        assert_eq!(order_of(&r), order_of(&q));
        assert_eq!(current_song(&r), current_song(&q));
        assert!(r.shuffle());
        assert_eq!(r.repeat(), Repeat::One);
        r.set_shuffle(false);
        assert_eq!(order_of(&r), (0..8).collect::<Vec<_>>());

        // A broken unshuffled order (not each index once) means unshuffled.
        for bad in [
            vec![0, 0, 1, 2, 3, 4, 5, 6],
            vec![0, 1],
            vec![0, 1, 2, 3, 4, 5, 6, 99],
        ] {
            r.restore(saved.clone(), Some(99), Some(bad), Repeat::Off);
            assert!(!r.shuffle());
            assert_eq!(r.current_id(), None, "out-of-range current");
        }
    }

    fn order_of(q: &Queue) -> Vec<usize> {
        order(q)
    }

    #[test]
    fn clear_keeps_modes() {
        let mut q = Queue::new(1);
        q.set_shuffle(true);
        q.set_repeat(Repeat::All);
        q.replace(tracks(3), 0);
        q.clear();
        assert!(q.is_empty());
        assert_eq!(q.current_id(), None);
        assert!(q.shuffle());
        assert_eq!(q.repeat(), Repeat::All);
        assert_eq!(q.next(true), None);
    }
}
