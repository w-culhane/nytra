//! Several play queues. The player plays one queue at a
//! time; the others are kept here, each as it was left: songs, current song,
//! how far into it, shuffle and repeat. Switching hands the player another
//! queue and gets the one it was playing back (`Command::Switch`).
//!
//! Playing an album starts a new queue named after it, unless the queue being
//! played came from that album or is empty: then it's replaced, as before.
//! The [`MAX_QUEUES`] most recently used are kept; starting another drops the
//! one used longest ago.

use std::sync::Arc;
use std::time::Duration;

use player::{Command, PlaybackState, Queue, SavedQueue, Track};

use crate::state::{NowPlaying, Shared};

pub const MAX_QUEUES: usize = 20;

/// The first queue's name, and an emptied one's.
pub const DEFAULT_NAME: &str = "Queue";

/// Identifies a queue for as long as it's kept. Never reused.
pub type QueueId = u64;

/// A queue not being played, and how far into its current song it was.
#[derive(Debug, Clone, PartialEq)]
pub struct Parked {
    pub queue: Arc<Queue>,
    pub position: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub id: QueueId,
    pub name: String,
    /// What started it (`album:<id>`): playing that again while this queue
    /// plays replaces it instead of starting another.
    pub source: Option<String>,
    /// Higher was used more recently.
    pub used: u64,
    /// The queue, while another is played. `None` for the one being played,
    /// and for one just switched away from until the player hands it back.
    pub parked: Option<Parked>,
}

/// Every queue, in the order they were started.
#[derive(Debug, Clone, PartialEq)]
pub struct Queues {
    slots: Vec<Slot>,
    active: QueueId,
    next_id: QueueId,
    clock: u64,
    /// Switches sent that the player hasn't answered yet.
    in_flight: usize,
    /// The player answered a switch, but hasn't sent the new queue yet: until
    /// it does, `NowPlaying` still shows the old one.
    view_stale: bool,
    /// Queues in the order they were last played, the most recent last.
    played: Vec<QueueId>,
}

impl Default for Queues {
    fn default() -> Self {
        Self::new()
    }
}

impl Queues {
    /// One empty queue, being played.
    pub fn new() -> Self {
        Self {
            slots: vec![Slot {
                id: 1,
                name: DEFAULT_NAME.into(),
                source: None,
                used: 1,
                parked: None,
            }],
            active: 1,
            next_id: 2,
            clock: 1,
            in_flight: 0,
            view_stale: false,
            played: vec![1],
        }
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn active(&self) -> QueueId {
        self.active
    }

    pub fn active_slot(&self) -> &Slot {
        self.get(self.active).expect("the active queue is kept")
    }

    pub fn get(&self, id: QueueId) -> Option<&Slot> {
        self.slots.iter().find(|s| s.id == id)
    }

    fn get_mut(&mut self, id: QueueId) -> Option<&mut Slot> {
        self.slots.iter_mut().find(|s| s.id == id)
    }

    /// No switch under way: every queue but the one played is parked, and
    /// `NowPlaying` shows the one played. Only then can the queues be saved.
    pub fn settled(&self) -> bool {
        self.in_flight == 0 && !self.view_stale
    }

    /// Whether `id` can be switched to now (it's parked).
    pub fn can_switch_to(&self, id: QueueId) -> bool {
        id != self.active && self.get(id).is_some_and(|s| s.parked.is_some())
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// `base`, or `base 2`, `base 3`… if another queue has that name.
    fn unique_name(&self, base: &str, except: QueueId) -> String {
        let taken = |n: &str| self.slots.iter().any(|s| s.id != except && s.name == n);
        if !taken(base) {
            return base.to_owned();
        }
        (2..)
            .map(|i| format!("{base} {i}"))
            .find(|n| !taken(n))
            .expect("some number is free")
    }

    /// Renames the queue being played (it's being replaced by `source`).
    pub fn rename_active(&mut self, name: &str, source: Option<String>) {
        let name = self.unique_name(name, self.active);
        let used = self.tick();
        let slot = self.get_mut(self.active).expect("the active queue is kept");
        slot.name = name;
        slot.source = source;
        slot.used = used;
    }

    /// Starts a new queue and makes it the one played; the caller sends the
    /// player its songs in a switch tagged with the returned token (the
    /// queue that was played).
    pub fn start(&mut self, name: &str, source: Option<String>) -> QueueId {
        let id = self.push(name, source, None);
        let token = self.active;
        self.active = id;
        self.played.push(id);
        self.in_flight += 1;
        token
    }

    /// Keeps `queue` as a new queue, not played. Returns its id.
    pub fn park_new(&mut self, name: &str, source: Option<String>, queue: Queue) -> QueueId {
        let parked = Parked {
            queue: Arc::new(queue),
            position: Duration::ZERO,
        };
        self.push(name, source, Some(parked))
    }

    /// Adds `tracks` at the end of parked queue `id`; false if it isn't parked.
    pub fn add_to_parked(&mut self, id: QueueId, tracks: Vec<Track>) -> bool {
        let used = self.tick();
        let Some(slot) = self.get_mut(id) else {
            return false;
        };
        let Some(parked) = &mut slot.parked else {
            return false;
        };
        Arc::make_mut(&mut parked.queue).add(tracks, player::Place::End);
        slot.used = used;
        true
    }

    /// Adds a queue, first dropping the one used longest ago if there would
    /// be more than [`MAX_QUEUES`].
    fn push(&mut self, name: &str, source: Option<String>, parked: Option<Parked>) -> QueueId {
        while self.slots.len() >= MAX_QUEUES {
            let Some(oldest) = self
                .slots
                .iter()
                .filter(|s| s.parked.is_some())
                .min_by_key(|s| s.used)
                .map(|s| s.id)
            else {
                break;
            };
            self.slots.retain(|s| s.id != oldest);
            self.played.retain(|&p| p != oldest);
        }
        let id = self.next_id;
        self.next_id += 1;
        let used = self.tick();
        self.slots.push(Slot {
            id,
            name: self.unique_name(name, id),
            source,
            used,
            parked,
        });
        id
    }

    /// Makes parked queue `id` the one played: returns the token to tag the
    /// switch with and the queue to send. `None` if it isn't parked.
    pub fn switch_to(&mut self, id: QueueId) -> Option<(QueueId, Parked)> {
        if !self.can_switch_to(id) {
            return None;
        }
        let used = self.tick();
        let slot = self.get_mut(id).expect("checked");
        let parked = slot.parked.take().expect("checked");
        slot.used = used;
        let token = std::mem::replace(&mut self.active, id);
        self.played.retain(|&p| p != id);
        self.played.push(id);
        self.in_flight += 1;
        Some((token, parked))
    }

    /// The player handed back the queue switched away from in the switch
    /// tagged `token`. (Dropped if that queue has been removed meanwhile.)
    pub fn switched_out(&mut self, token: QueueId, queue: Arc<Queue>, position: Duration) {
        self.in_flight = self.in_flight.saturating_sub(1);
        self.view_stale = true;
        if token != self.active
            && let Some(slot) = self.get_mut(token)
        {
            slot.parked = Some(Parked { queue, position });
        }
    }

    /// The player sent its queue: `NowPlaying` shows the one played again
    /// (once no switch is in flight).
    pub fn queue_seen(&mut self) {
        if self.in_flight == 0 {
            self.view_stale = false;
        }
    }

    /// Removes queue `id`. If it's the one played, the parked queue played
    /// most recently (or, if none was, used most recently) takes its place:
    /// the switch to send is returned (the
    /// removed queue comes back tagged with a token no longer kept, and is
    /// dropped). If it's the only queue, it stays, emptied and renamed: the
    /// caller clears the player's queue (`Removed::Cleared`).
    pub fn remove(&mut self, id: QueueId) -> Removed {
        if id != self.active {
            self.slots.retain(|s| s.id != id);
            self.played.retain(|&p| p != id);
            return Removed::Parked;
        }
        let parked = |q: &QueueId| self.get(*q).is_some_and(|s| s.parked.is_some());
        let next = self.played.iter().rev().copied().find(parked).or_else(|| {
            self.slots
                .iter()
                .filter(|s| s.parked.is_some())
                .max_by_key(|s| s.used)
                .map(|s| s.id)
        });
        match next.and_then(|n| self.switch_to(n)) {
            Some((token, parked)) => {
                self.slots.retain(|s| s.id != token);
                self.played.retain(|&p| p != token);
                Removed::Switch(token, parked)
            }
            None => {
                self.rename_active(DEFAULT_NAME, None);
                Removed::Cleared
            }
        }
    }

    /// The queue `step` places from the one played in the switcher's order
    /// (wrapping round), skipping any not ready to switch to. `None` with
    /// only one queue.
    pub fn neighbour(&self, step: isize) -> Option<QueueId> {
        let n = self.slots.len() as isize;
        let at = self.slots.iter().position(|s| s.id == self.active)? as isize;
        (1..n)
            .map(|k| self.slots[(at + step.signum() * k).rem_euclid(n) as usize].id)
            .find(|&id| self.can_switch_to(id))
    }

    /// Whether there's anything for [`Queues::clear_all`] to clear, with
    /// `played_len` songs in the queue played.
    pub fn clearable(&self, played_len: usize) -> bool {
        self.slots.len() > 1 || played_len > 0 || self.active_slot().name != DEFAULT_NAME
    }

    /// Drops every parked queue and keeps the one played, renamed as the
    /// first queue is: the caller clears the player's queue. A queue still
    /// on its way back from a switch is dropped when it arrives.
    pub fn clear_all(&mut self) {
        let active = self.active;
        self.slots.retain(|s| s.id == active);
        self.played = vec![active];
        self.rename_active(DEFAULT_NAME, None);
    }

    /// Replaces everything with restored queues: `active` is an index into
    /// `slots` (whose ids are ignored and reassigned). Nothing if `slots` is
    /// empty.
    pub fn restore(&mut self, slots: Vec<Slot>, active: usize) {
        if slots.is_empty() {
            return;
        }
        let active = active.min(slots.len() - 1);
        *self = Self::new();
        self.slots = slots
            .into_iter()
            .enumerate()
            .map(|(i, mut s)| {
                s.id = i as QueueId + 1;
                if i == active {
                    s.parked = None;
                }
                s
            })
            .collect();
        self.active = active as QueueId + 1;
        self.next_id = self.slots.len() as QueueId + 1;
        self.clock = self.slots.iter().map(|s| s.used).max().unwrap_or(0) + 1;
        // Last played, as near as is saved: by when last used.
        let mut by_use: Vec<&Slot> = self.slots.iter().collect();
        by_use.sort_by_key(|s| s.used);
        self.played = by_use.iter().map(|s| s.id).collect();
        self.played.retain(|&p| p != self.active);
        self.played.push(self.active);
    }
}

/// What [`Queues::remove`] needs the player to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Removed {
    /// Nothing: a parked queue was removed.
    Parked,
    /// Switch, tagged with this token, to this queue (stopped).
    Switch(QueueId, Parked),
    /// Clear the player's queue.
    Cleared,
}

/// The new queue, `start` current, shuffled (`start` first) or not.
fn new_queue(tracks: Vec<Track>, start: usize, shuffle: bool) -> SavedQueue {
    let mut q = Queue::new(crate::catalog::seed());
    q.set_shuffle(shuffle);
    q.replace(tracks, start);
    SavedQueue::of(&q, Duration::ZERO)
}

/// Whether the player is playing (or about to), so a switch keeps playing.
fn playing(np: &NowPlaying) -> bool {
    matches!(np.state, PlaybackState::Playing | PlaybackState::Loading)
}

/// Plays `tracks` from `start`, as `name` (from `source`): in a new queue,
/// unless the queue being played came from the same source or is empty, which
/// is replaced. `shuffle`: whether to shuffle (`None`: a new queue isn't,
/// a replaced one keeps its setting).
pub fn play(
    shared: &Arc<Shared>,
    tracks: Vec<Track>,
    start: usize,
    shuffle: Option<bool>,
    name: &str,
    source: Option<String>,
) {
    if tracks.is_empty() {
        return;
    }
    let Some(player) = shared.player() else {
        return;
    };
    let replace = shared.with_queues(|q| {
        let active = q.active_slot();
        (source.is_some() && active.source == source)
            || shared.with_now_playing(|np| np.queue.is_empty())
    });
    if replace {
        shared.update_queues(|q| q.rename_active(name, source));
        if let Some(on) = shuffle {
            player.send(Command::SetShuffle(on));
        }
        player.send(Command::PlayQueue { tracks, start });
    } else {
        let token = shared.update_queues(|q| q.start(name, source));
        player.send(Command::Switch {
            token,
            to: new_queue(tracks, start, shuffle.unwrap_or(false)),
            play: true,
        });
    }
    crate::queue_store::mark_dirty();
}

/// Plays parked queue `id` in place of the one played: it carries on from
/// where it was if the player is playing, else waits there.
pub fn switch_to(shared: &Arc<Shared>, id: QueueId) {
    let Some(player) = shared.player() else {
        return;
    };
    let Some((token, parked)) = shared.update_queues(|q| q.switch_to(id)) else {
        return;
    };
    let is_playing = shared.with_now_playing(playing);
    player.send(Command::Switch {
        token,
        to: SavedQueue::of(&parked.queue, parked.position),
        play: is_playing,
    });
    crate::queue_store::mark_dirty();
}

/// Removes queue `id` (see [`Queues::remove`]).
pub fn remove(shared: &Arc<Shared>, id: QueueId) {
    let Some(player) = shared.player() else {
        return;
    };
    let removed = shared.update_queues(|q| q.remove(id));
    match removed {
        Removed::Parked => {}
        Removed::Switch(token, parked) => player.send(Command::Switch {
            token,
            to: SavedQueue::of(&parked.queue, parked.position),
            play: false,
        }),
        Removed::Cleared => player.send(Command::Clear),
    }
    crate::queue_store::mark_dirty();
}

/// Drops every queue but one, emptied, and stops the player.
pub fn clear_all(shared: &Arc<Shared>) {
    let Some(player) = shared.player() else {
        return;
    };
    shared.update_queues(|q| q.clear_all());
    player.send(Command::Clear);
    crate::queue_store::mark_dirty();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parked(n: usize) -> Arc<Queue> {
        let mut q = Queue::new(1);
        q.replace(
            (0..n)
                .map(|i| Track {
                    song: subsonic::Song {
                        id: format!("s{i}"),
                        ..Default::default()
                    },
                    stream_url: String::new(),
                    file: None,
                })
                .collect(),
            0,
        );
        Arc::new(q)
    }

    /// Starts a queue and answers the switch as the player would.
    fn start(qs: &mut Queues, name: &str, source: &str, out: usize) -> QueueId {
        let token = qs.start(name, Some(source.into()));
        qs.switched_out(token, parked(out), Duration::from_secs(5));
        qs.queue_seen();
        qs.active()
    }

    fn names(qs: &Queues) -> Vec<&str> {
        qs.slots().iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn starting_parks_the_played_queue_once_handed_back() {
        let mut qs = Queues::new();
        let first = qs.active();
        let token = qs.start("Abbey Road", Some("album:1".into()));
        assert_eq!(token, first);
        assert!(!qs.settled());
        assert!(!qs.can_switch_to(first), "not handed back yet");
        qs.switched_out(token, parked(3), Duration::from_secs(7));
        assert!(!qs.settled(), "NowPlaying not updated yet");
        qs.queue_seen();
        assert!(qs.settled());
        let p = qs.get(first).unwrap().parked.as_ref().unwrap();
        assert_eq!((p.queue.len(), p.position), (3, Duration::from_secs(7)));
        assert_eq!(qs.active_slot().name, "Abbey Road");
        assert!(qs.active_slot().parked.is_none());
    }

    #[test]
    fn names_are_numbered_when_taken() {
        let mut qs = Queues::new();
        start(&mut qs, "Help!", "album:1", 1);
        start(&mut qs, "Help!", "album:1", 1);
        start(&mut qs, "Help!", "album:1", 1);
        assert_eq!(names(&qs), ["Queue", "Help!", "Help! 2", "Help! 3"]);
        // Renaming the played queue to its own name keeps it.
        qs.rename_active("Help! 3", None);
        assert_eq!(qs.active_slot().name, "Help! 3");
    }

    #[test]
    fn switching_swaps_parked_and_played() {
        let mut qs = Queues::new();
        let a = qs.active();
        let b = start(&mut qs, "B", "album:b", 2);
        let (token, p) = qs.switch_to(a).unwrap();
        assert_eq!((token, p.queue.len()), (b, 2));
        assert_eq!(qs.active(), a);
        assert!(qs.switch_to(b).is_none(), "B not handed back yet");
        qs.switched_out(token, parked(4), Duration::ZERO);
        qs.queue_seen();
        assert!(qs.can_switch_to(b));
        assert!(!qs.can_switch_to(a), "already played");
        assert!(qs.switch_to(a).is_none());
    }

    #[test]
    fn keeps_the_most_recently_used() {
        let mut qs = Queues::new();
        let first = qs.active();
        let second = start(&mut qs, "Q", "album:0", 1);
        // Use the first again, so the second is the oldest.
        let (t, _) = qs.switch_to(first).unwrap();
        qs.switched_out(t, parked(1), Duration::ZERO);
        qs.queue_seen();
        for i in 1..MAX_QUEUES {
            start(&mut qs, "Q", &format!("album:{i}"), 1);
        }
        assert_eq!(qs.slots().len(), MAX_QUEUES);
        assert!(qs.get(second).is_none(), "the oldest went");
        assert!(qs.get(first).is_some());
    }

    #[test]
    fn removing() {
        let mut qs = Queues::new();
        let a = qs.active();
        let b = start(&mut qs, "B", "album:b", 1);
        let c = start(&mut qs, "C", "album:c", 1);
        // A parked one: just gone.
        assert_eq!(qs.remove(a), Removed::Parked);
        assert!(qs.get(a).is_none());
        // The played one: the most recent parked one (B) takes over.
        let Removed::Switch(token, p) = qs.remove(c) else {
            panic!("expected a switch");
        };
        assert_eq!((token, qs.active(), p.queue.len()), (c, b, 1));
        assert!(qs.get(c).is_none());
        // C handed back after its removal: dropped.
        qs.switched_out(token, parked(9), Duration::ZERO);
        qs.queue_seen();
        assert_eq!(names(&qs), ["B"]);
        // The last one: emptied, renamed.
        assert_eq!(qs.remove(b), Removed::Cleared);
        assert_eq!(names(&qs), [DEFAULT_NAME]);
        assert_eq!(qs.active_slot().source, None);
    }

    #[test]
    fn removing_the_played_one_goes_back_to_the_one_played_before() {
        let mut qs = Queues::new();
        let a = qs.active();
        let b = start(&mut qs, "B", "album:b", 1);
        // Back to A, then to B again: A was played before B.
        let (t, _) = qs.switch_to(a).unwrap();
        qs.switched_out(t, parked(1), Duration::ZERO);
        qs.queue_seen();
        let (t, _) = qs.switch_to(b).unwrap();
        qs.switched_out(t, parked(1), Duration::ZERO);
        qs.queue_seen();
        // C: added to (used) after A was played, but never played.
        let c = qs.park_new("C", None, Queue::new(1));
        assert!(qs.add_to_parked(c, Vec::new()));
        let Removed::Switch(_, _) = qs.remove(b) else {
            panic!("expected a switch");
        };
        assert_eq!(qs.active(), a, "A, played before B, not C");
    }

    #[test]
    fn adding_to_parked_queues() {
        let mut qs = Queues::new();
        let a = qs.active();
        let mut q = Queue::new(1);
        q.add(
            parked(2)
                .entries()
                .iter()
                .map(|e| Track::clone(&e.track))
                .collect(),
            player::Place::End,
        );
        let b = qs.park_new("Help!", Some("album:h".into()), q);
        assert_eq!(qs.active(), a, "not played");
        assert!(qs.can_switch_to(b));
        let more: Vec<Track> = parked(3)
            .entries()
            .iter()
            .map(|e| Track::clone(&e.track))
            .collect();
        assert!(qs.add_to_parked(b, more.clone()));
        assert_eq!(qs.get(b).unwrap().parked.as_ref().unwrap().queue.len(), 5);
        assert!(!qs.add_to_parked(a, more), "the played one isn't parked");
        assert_eq!(names(&qs), ["Queue", "Help!"]);
    }

    #[test]
    fn neighbours_wrap_round() {
        let mut qs = Queues::new();
        assert_eq!(qs.neighbour(1), None);
        let first = qs.active();
        let second = start(&mut qs, "B", "album:b", 1);
        let third = start(&mut qs, "C", "album:c", 1);
        assert_eq!(qs.neighbour(1), Some(first));
        assert_eq!(qs.neighbour(-1), Some(second));
        // One not handed back yet is skipped.
        let (token, _) = qs.switch_to(first).unwrap();
        assert_eq!(qs.neighbour(-1), Some(second));
        qs.switched_out(token, parked(1), Duration::ZERO);
        qs.queue_seen();
        assert_eq!(qs.neighbour(1), Some(second));
        assert_eq!(qs.neighbour(-1), Some(third));
    }

    #[test]
    fn clearing_all() {
        let mut qs = Queues::new();
        assert!(!qs.clearable(0));
        assert!(qs.clearable(3));
        start(&mut qs, "A", "album:a", 0);
        start(&mut qs, "B", "album:b", 2);
        // A switch the player hasn't answered yet.
        let token = qs.start("C", Some("album:c".into()));
        let c = qs.active();
        assert!(qs.clearable(0));
        qs.clear_all();
        assert_eq!(names(&qs), ["Queue"]);
        assert_eq!(qs.active(), c);
        assert_eq!(qs.active_slot().source, None);
        assert!(!qs.clearable(0));
        // The queue switched away from comes back: it's gone, so it's dropped.
        qs.switched_out(token, parked(2), Duration::ZERO);
        qs.queue_seen();
        assert_eq!(qs.slots().len(), 1);
        assert!(qs.settled());
        let b = c;
        // Removing the one left still just empties it.
        assert_eq!(qs.remove(b), Removed::Cleared);
    }

    #[test]
    fn restore_reassigns_ids() {
        let mut qs = Queues::new();
        let slot = |name: &str, used| Slot {
            id: 99,
            name: name.into(),
            source: None,
            used,
            parked: Some(Parked {
                queue: parked(1),
                position: Duration::ZERO,
            }),
        };
        qs.restore(vec![slot("A", 4), slot("B", 9)], 1);
        assert_eq!(names(&qs), ["A", "B"]);
        assert_eq!(qs.active_slot().name, "B");
        assert!(qs.active_slot().parked.is_none());
        assert!(qs.can_switch_to(qs.slots()[0].id));
        let c = qs.start("C", None);
        assert_ne!(c, qs.slots()[0].id);
        assert!(qs.active_slot().used > 9);
    }
}
