//! Contextual chronological progress across the play queue.
//!
//! Adapts to what is queued:
//! - One album: every track is a proportional segment.
//! - Several albums: all tracks with album boundaries when compact; when long,
//!   the current album stays expanded per-track while other albums collapse into
//!   single album blocks (clicking inside one still seeks to the exact track and
//!   offset).
//! - Shuffled or mixed tracks: every track is a proportional segment, scrolling
//!   horizontally when there are many so segments stay clickable.

use std::time::Duration;

use player::{Entry, EntryId, Queue};

/// Above this many tracks, a multi-album queue collapses non-current albums
/// into single blocks so the current album stays detailed and readable.
const COLLAPSE_THRESHOLD: usize = 30;
/// Above this many segments, the rail scrolls horizontally with a minimum
/// segment width rather than squeezing segments into unclickable slivers.
const SCROLL_THRESHOLD: usize = 36;
/// Minimum and maximum segments shown in a windowed timeline so duration
/// proportionality stays readable across narrow and ultrawide windows.
pub const MIN_WINDOW_SEGMENTS: usize = 9;
pub const MAX_WINDOW_SEGMENTS: usize = 36;
/// Target average segment width (px) and horizontal space reserved for end-caps.
const TARGET_SEGMENT_PX: f64 = 44.0;
const CAPS_RESERVE_PX: f64 = 140.0;
#[cfg(test)]
const MAX_SEGMENTS: usize = 64;

/// How many timeline segments fit comfortably at `width_px` (the timeline's
/// width) while keeping proportional track widths readable.
pub fn window_capacity(width_px: f64) -> usize {
    let usable = (width_px - CAPS_RESERVE_PX).max(0.0);
    ((usable / TARGET_SEGMENT_PX).floor() as usize).clamp(MIN_WINDOW_SEGMENTS, MAX_WINDOW_SEGMENTS)
}
/// Proportional weight (seconds) for tracks whose duration isn't known.
const FALLBACK_TRACK_SECS: u64 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineKind {
    /// Every entry in the queue belongs to the same album.
    Album,
    /// Multiple contiguous albums queued together.
    Albums,
    /// Shuffled or mixed single tracks without multi-track album runs.
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Played,
    Current,
    Upcoming,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollapsedTrack {
    pub entry_id: EntryId,
    pub title: String,
    pub duration_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentKind {
    Track {
        entry_id: EntryId,
        title: String,
        subtitle: String,
        duration_secs: u32,
    },
    Album {
        name: String,
        artist: String,
        tracks: Vec<CollapsedTrack>,
    },
    /// Hidden tracks before or after the windowed slice of a long queue.
    Ellipsis {
        /// Displayed on the end-cap pill (e.g. `"← 110"` or `"326 →"`).
        badge: String,
        /// Shown in the hover tooltip (e.g. `"110 earlier tracks"`).
        title: String,
        tracks: Vec<CollapsedTrack>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub standing: Standing,
    /// Proportional width weight (always >= 1).
    pub weight: u64,
    /// Cumulative known seconds before this segment starts.
    pub start_secs: u64,
    /// Known duration of this segment in seconds.
    pub duration_secs: u64,
    /// True on the first segment of a new album run (after the first) in
    /// multi-album queues, to draw a wider boundary gap.
    pub group_start: bool,
    pub kind: SegmentKind,
}

impl Segment {
    /// Resolves a normalized horizontal click position (`0.0..=1.0`) within
    /// this segment into the exact `(EntryId, Duration)` to jump and seek to.
    pub fn seek_at(&self, fraction: f64) -> Option<(EntryId, Duration)> {
        let f = fraction.clamp(0.0, 0.999);
        match &self.kind {
            SegmentKind::Track {
                entry_id,
                duration_secs,
                ..
            } => {
                let pos = if *duration_secs > 0 {
                    Duration::from_secs_f64((f * f64::from(*duration_secs)).floor())
                } else {
                    Duration::ZERO
                };
                Some((*entry_id, pos))
            }
            SegmentKind::Album { tracks, .. } | SegmentKind::Ellipsis { tracks, .. } => {
                let first = tracks.first()?;
                let total_known: u64 = tracks.iter().map(|t| u64::from(t.duration_secs)).sum();
                if total_known == 0 {
                    let idx = ((f * tracks.len() as f64) as usize).min(tracks.len() - 1);
                    return Some((tracks[idx].entry_id, Duration::ZERO));
                }
                let mut rem = f * total_known as f64;
                for track in tracks {
                    let d = f64::from(track.duration_secs);
                    if d > 0.0 && rem < d {
                        return Some((track.entry_id, Duration::from_secs_f64(rem.floor())));
                    }
                    rem = (rem - d).max(0.0);
                }
                let last = tracks.last().unwrap_or(first);
                let pos = Duration::from_secs(u64::from(last.duration_secs.saturating_sub(1)));
                Some((last.entry_id, pos))
            }
        }
    }

    pub fn title(&self) -> &str {
        match &self.kind {
            SegmentKind::Track { title, .. } => title,
            SegmentKind::Album { name, .. } => name,
            SegmentKind::Ellipsis { title, .. } => title,
        }
    }

    pub fn subtitle(&self) -> String {
        match &self.kind {
            SegmentKind::Track { subtitle, .. } => subtitle.clone(),
            SegmentKind::Album { artist, tracks, .. } => {
                let n = tracks.len();
                let count = if n == 1 {
                    "1 track".to_owned()
                } else {
                    format!("{n} tracks")
                };
                if artist.is_empty() {
                    count
                } else {
                    format!("{artist} · {count}")
                }
            }
            SegmentKind::Ellipsis { .. } => "Click to jump".to_owned(),
        }
    }

    #[cfg(test)]
    pub fn is_collapsed_album(&self) -> bool {
        matches!(self.kind, SegmentKind::Album { .. })
    }

    pub fn ellipsis_badge(&self) -> Option<&str> {
        match &self.kind {
            SegmentKind::Ellipsis { badge, .. } => Some(badge.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeline {
    pub kind: TimelineKind,
    pub segments: Vec<Segment>,
    /// Pinned summary cap for tracks hidden before the visible window.
    pub left_cap: Option<Segment>,
    /// Pinned summary cap for tracks hidden after the visible window.
    pub right_cap: Option<Segment>,
    pub before_current_secs: u64,
    pub current_track_secs: u32,
    pub total_secs: u64,
    pub label: String,
    pub scrollable: bool,
}

impl Timeline {
    /// Builds the contextual timeline for `queue`, or `None` when there is
    /// nothing playing or only a single track (already covered by the seek bar).
    #[cfg(test)]
    pub fn from_queue(queue: &Queue) -> Option<Self> {
        Self::from_queue_with_source(queue, None, MAX_SEGMENTS)
    }

    /// Like [`Self::from_queue`], using the active queue's `source` (e.g.
    /// `"playlist:favourites"`) so playlists stay flat rather than guessing
    /// multi-album structure from adjacent same-album tracks, and bounding the
    /// visible window to `max_segments`.
    pub fn from_queue_with_source(
        queue: &Queue,
        source: Option<&str>,
        max_segments: usize,
    ) -> Option<Self> {
        let entries = queue.entries();
        if entries.len() <= 1 {
            return None;
        }
        let cur = queue.current_index()?;
        let is_playlist = source.is_some_and(|s| s.starts_with("playlist:"));
        let runs = group_runs(entries);
        // Treat as multi-album only when not a playlist and album runs actually
        // dominate the queue (at least half the tracks live in multi-track album runs).
        let in_multi_track_runs: usize =
            runs.iter().filter(|r| r.len() > 1).map(AlbumRun::len).sum();
        let has_album_structure = !is_playlist && in_multi_track_runs * 2 >= entries.len();
        let kind = if !is_playlist && runs.len() == 1 && album_key(&entries[0]).is_some() {
            TimelineKind::Album
        } else if runs.len() > 1 && has_album_structure {
            TimelineKind::Albums
        } else {
            TimelineKind::Queue
        };
        let collapse_others = kind == TimelineKind::Albums && entries.len() > COLLAPSE_THRESHOLD;

        let mut segments = Vec::new();
        let mut cursor_secs: u64 = 0;
        let mut current_run_pos = 0usize;

        for (run_idx, run) in runs.iter().enumerate() {
            let contains_current = cur >= run.start && cur < run.end;
            if contains_current {
                current_run_pos = run_idx;
            }
            let group_start = kind == TimelineKind::Albums && run_idx > 0;
            if collapse_others && !contains_current && run.len() > 1 {
                let standing = if run.end <= cur {
                    Standing::Played
                } else {
                    Standing::Upcoming
                };
                let slice = &entries[run.start..run.end];
                let duration_secs: u64 = slice
                    .iter()
                    .map(|e| u64::from(e.track.song.duration.unwrap_or(0)))
                    .sum();
                let weight: u64 = slice.iter().map(track_weight).sum();
                let first = &slice[0].track.song;
                let name = first
                    .album
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Album".to_owned());
                let artist = first.artist.clone().unwrap_or_default();
                let tracks = slice
                    .iter()
                    .map(|e| CollapsedTrack {
                        entry_id: e.id,
                        title: e.track.song.title.clone(),
                        duration_secs: e.track.song.duration.unwrap_or(0),
                    })
                    .collect();
                segments.push(Segment {
                    standing,
                    weight: weight.max(1),
                    start_secs: cursor_secs,
                    duration_secs,
                    group_start,
                    kind: SegmentKind::Album {
                        name,
                        artist,
                        tracks,
                    },
                });
                cursor_secs += duration_secs;
            } else {
                for (offset, e) in entries[run.start..run.end].iter().enumerate() {
                    let idx = run.start + offset;
                    let standing = match idx.cmp(&cur) {
                        std::cmp::Ordering::Less => Standing::Played,
                        std::cmp::Ordering::Equal => Standing::Current,
                        std::cmp::Ordering::Greater => Standing::Upcoming,
                    };
                    let dur = e.track.song.duration.unwrap_or(0);
                    let subtitle = match kind {
                        TimelineKind::Album => String::new(),
                        TimelineKind::Albums | TimelineKind::Queue => e
                            .track
                            .song
                            .album
                            .clone()
                            .filter(|s| !s.is_empty())
                            .or_else(|| e.track.song.artist.clone())
                            .unwrap_or_default(),
                    };
                    segments.push(Segment {
                        standing,
                        weight: track_weight(e),
                        start_secs: cursor_secs,
                        duration_secs: u64::from(dur),
                        group_start: group_start && offset == 0,
                        kind: SegmentKind::Track {
                            entry_id: e.id,
                            title: e.track.song.title.clone(),
                            subtitle,
                            duration_secs: dur,
                        },
                    });
                    cursor_secs += u64::from(dur);
                }
            }
        }

        let before_current_secs: u64 = entries[..cur]
            .iter()
            .map(|e| u64::from(e.track.song.duration.unwrap_or(0)))
            .sum();
        let current_track_secs = entries[cur].track.song.duration.unwrap_or(0);
        let total_secs = cursor_secs;
        let n = entries.len();
        let label = match kind {
            TimelineKind::Album => format!("Track {} of {n}", cur + 1),
            TimelineKind::Albums => {
                format!(
                    "Album {} of {} · Track {} of {n}",
                    current_run_pos + 1,
                    runs.len(),
                    cur + 1
                )
            }
            TimelineKind::Queue => format!("{} of {n}", cur + 1),
        };
        let cap = max_segments.max(3);
        let (left_cap, right_cap) = if segments.len() > cap {
            let cur_seg = segments
                .iter()
                .position(|s| s.standing == Standing::Current)
                .unwrap_or(0);
            let half = cap / 2;
            let start = cur_seg.saturating_sub(half).min(segments.len() - cap);
            let end = start + cap;
            let left = (start > 0).then(|| collapse_ellipsis(&segments[..start], true));
            let right = (end < segments.len()).then(|| collapse_ellipsis(&segments[end..], false));
            segments = segments.drain(start..end).collect();
            (left, right)
        } else {
            (None, None)
        };
        let scrollable = segments.len() > SCROLL_THRESHOLD;

        Some(Self {
            kind,
            segments,
            left_cap,
            right_cap,
            before_current_secs,
            current_track_secs,
            total_secs,
            label,
            scrollable,
        })
    }
}

/// Elapsed seconds across the whole timeline given `track_pos` in the current
/// track.
pub fn elapsed_secs(before_current_secs: u64, current_track_secs: u32, track_pos: Duration) -> u64 {
    let pos = track_pos.as_secs();
    let clamped = if current_track_secs > 0 {
        pos.min(u64::from(current_track_secs))
    } else {
        pos
    };
    before_current_secs + clamped
}

/// Fill fraction (`0.0..=1.0`) for the current track's segment.
#[cfg(test)]
pub fn fill_fraction(current_track_secs: u32, track_pos: Duration) -> f64 {
    if current_track_secs == 0 {
        return 0.0;
    }
    (track_pos.as_secs_f64() / f64::from(current_track_secs)).clamp(0.0, 1.0)
}

/// Collapses hidden segments at the start or end of a windowed timeline into a
/// single clickable summary cap (`← N` or `N →`).
fn collapse_ellipsis(hidden: &[Segment], earlier: bool) -> Segment {
    let mut tracks = Vec::new();
    let mut duration_secs = 0u64;
    for seg in hidden {
        duration_secs += seg.duration_secs;
        match &seg.kind {
            SegmentKind::Track {
                entry_id,
                title,
                duration_secs,
                ..
            } => tracks.push(CollapsedTrack {
                entry_id: *entry_id,
                title: title.clone(),
                duration_secs: *duration_secs,
            }),
            SegmentKind::Album { tracks: ts, .. } | SegmentKind::Ellipsis { tracks: ts, .. } => {
                tracks.extend(ts.iter().cloned());
            }
        }
    }
    let n = tracks.len();
    let noun = if n == 1 { "track" } else { "tracks" };
    let (badge, title, standing) = if earlier {
        (
            format!("← {n}"),
            format!("{n} earlier {noun}"),
            Standing::Played,
        )
    } else {
        (
            format!("{n} →"),
            format!("{n} more {noun}"),
            Standing::Upcoming,
        )
    };
    Segment {
        standing,
        weight: 1,
        start_secs: hidden.first().map_or(0, |s| s.start_secs),
        duration_secs,
        group_start: false,
        kind: SegmentKind::Ellipsis {
            badge,
            title,
            tracks,
        },
    }
}

struct AlbumRun {
    start: usize,
    end: usize,
}

impl AlbumRun {
    fn len(&self) -> usize {
        self.end - self.start
    }
}

fn album_key(entry: &Entry) -> Option<&str> {
    let song = &entry.track.song;
    song.album_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| song.album.as_deref().filter(|s| !s.is_empty()))
}

fn track_weight(entry: &Entry) -> u64 {
    match entry.track.song.duration {
        Some(d) if d > 0 => u64::from(d),
        _ => FALLBACK_TRACK_SECS,
    }
}

fn group_runs(entries: &[Entry]) -> Vec<AlbumRun> {
    let mut runs: Vec<AlbumRun> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let key = album_key(e);
        let same_as_prev = runs
            .last()
            .and_then(|r| album_key(&entries[r.start]))
            .is_some_and(|prev| key == Some(prev));
        if same_as_prev {
            runs.last_mut().unwrap().end = i + 1;
        } else {
            runs.push(AlbumRun {
                start: i,
                end: i + 1,
            });
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use player::Track;
    use subsonic::Song;

    fn song(id: &str, album_id: Option<&str>, album: Option<&str>, dur: Option<u32>) -> Track {
        Track {
            song: Song {
                id: id.into(),
                title: format!("Title {id}"),
                album_id: album_id.map(str::to_owned),
                album: album.map(str::to_owned),
                artist: Some("Artist".into()),
                duration: dur,
                ..Default::default()
            },
            stream_url: String::new(),
            file: None,
        }
    }

    fn queue_of(tracks: Vec<Track>, current: usize) -> Queue {
        let mut q = Queue::new(1);
        q.replace(tracks, current);
        q
    }

    #[test]
    fn hides_for_empty_or_single_track() {
        let empty = Queue::new(1);
        assert!(Timeline::from_queue(&empty).is_none());

        let single = queue_of(vec![song("s1", Some("a1"), Some("Album 1"), Some(200))], 0);
        assert!(Timeline::from_queue(&single).is_none());
    }

    #[test]
    fn single_album_shows_all_tracks_proportionally() {
        let q = queue_of(
            vec![
                song("s1", Some("a1"), Some("A"), Some(100)),
                song("s2", Some("a1"), Some("A"), Some(200)),
                song("s3", Some("a1"), Some("A"), Some(300)),
            ],
            1,
        );
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.kind, TimelineKind::Album);
        assert_eq!(tl.segments.len(), 3);
        assert_eq!(tl.segments[0].standing, Standing::Played);
        assert_eq!(tl.segments[1].standing, Standing::Current);
        assert_eq!(tl.segments[2].standing, Standing::Upcoming);
        assert_eq!(tl.segments[0].weight, 100);
        assert_eq!(tl.segments[1].weight, 200);
        assert_eq!(tl.segments[2].weight, 300);
        assert!(!tl.segments.iter().any(|s| s.group_start));
        assert_eq!(tl.before_current_secs, 100);
        assert_eq!(tl.total_secs, 600);
        assert_eq!(
            elapsed_secs(
                tl.before_current_secs,
                tl.current_track_secs,
                Duration::from_secs(50),
            ),
            150
        );
        assert!(
            (fill_fraction(tl.current_track_secs, Duration::from_secs(50)) - 0.25).abs() < 1e-6
        );
        assert_eq!(tl.label, "Track 2 of 3");
    }

    #[test]
    fn compact_multi_album_marks_album_boundaries() {
        let q = queue_of(
            vec![
                song("s1", Some("a1"), Some("First"), Some(120)),
                song("s2", Some("a1"), Some("First"), Some(180)),
                song("s3", Some("a2"), Some("Second"), Some(240)),
                song("s4", Some("a2"), Some("Second"), Some(160)),
            ],
            2,
        );
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.kind, TimelineKind::Albums);
        assert_eq!(tl.segments.len(), 4);
        assert!(!tl.segments[0].group_start);
        assert!(!tl.segments[1].group_start);
        assert!(tl.segments[2].group_start);
        assert!(!tl.segments[3].group_start);
        assert_eq!(tl.label, "Album 2 of 2 · Track 3 of 4");
    }

    #[test]
    fn long_multi_album_collapses_non_current_albums_and_seeks_accurately() {
        // 3 albums of 12 tracks each (36 tracks > COLLAPSE_THRESHOLD).
        let mut tracks = Vec::new();
        for a in 0..3 {
            for t in 0..12 {
                tracks.push(song(
                    &format!("a{a}t{t}"),
                    Some(&format!("a{a}")),
                    Some(&format!("Album {a}")),
                    Some(100),
                ));
            }
        }
        let q = queue_of(tracks, 15); // inside album 1 (tracks 12..24)
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.kind, TimelineKind::Albums);
        // Album 0 collapsed (1) + Album 1 expanded (12) + Album 2 collapsed (1) = 14 segments.
        assert_eq!(tl.segments.len(), 14);
        assert!(tl.segments[0].is_collapsed_album());
        assert_eq!(tl.segments[0].standing, Standing::Played);
        assert_eq!(tl.segments[0].duration_secs, 1200);
        assert!(!tl.segments[1].is_collapsed_album());
        assert!(tl.segments[1].group_start);
        assert_eq!(tl.segments[4].standing, Standing::Current); // 1 + (15 - 12) = 4
        assert!(tl.segments[13].is_collapsed_album());
        assert_eq!(tl.segments[13].standing, Standing::Upcoming);

        // Seeking halfway through collapsed Album 0 (12 * 100s = 1200s -> 600s = start of track 6).
        let (id, pos) = tl.segments[0].seek_at(0.5).unwrap();
        assert_eq!(id, q.entries()[6].id);
        assert_eq!(pos, Duration::ZERO);

        // Seeking to 25% of collapsed Album 2 (300s = start of track 3 of Album 2 = index 27).
        let (id, pos) = tl.segments[13].seek_at(0.25).unwrap();
        assert_eq!(id, q.entries()[27].id);
        assert_eq!(pos, Duration::ZERO);

        // Seeking to 12.5% of collapsed Album 0 (150s = track 1 at 50s).
        let (id, pos) = tl.segments[0].seek_at(0.125).unwrap();
        assert_eq!(id, q.entries()[1].id);
        assert_eq!(pos, Duration::from_secs(50));
    }

    #[test]
    fn shuffled_or_mixed_queue_stays_flat_and_enables_scroll_when_large() {
        let tracks: Vec<Track> = (0..40)
            .map(|i| song(&format!("s{i}"), Some(&format!("a{i}")), None, Some(180)))
            .collect();
        let q = queue_of(tracks, 10);
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.kind, TimelineKind::Queue);
        assert_eq!(tl.segments.len(), 40);
        assert!(tl.scrollable);
        assert!(!tl.segments.iter().any(|s| s.group_start));
        assert_eq!(tl.label, "11 of 40");
    }

    #[test]
    fn unknown_duration_gets_fallback_weight_and_zero_seek() {
        let q = queue_of(
            vec![
                song("s1", Some("a1"), Some("A"), None),
                song("s2", Some("a1"), Some("A"), Some(0)),
            ],
            0,
        );
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.segments[0].weight, FALLBACK_TRACK_SECS);
        assert_eq!(tl.segments[1].weight, FALLBACK_TRACK_SECS);
        let (id, pos) = tl.segments[1].seek_at(0.5).unwrap();
        assert_eq!(id, q.entries()[1].id);
        assert_eq!(pos, Duration::ZERO);
    }

    #[test]
    fn mixed_playlist_with_incidental_pairs_stays_queue() {
        // 20 tracks: mostly distinct albums, with one incidental adjacent pair.
        let mut tracks: Vec<Track> = (0..20)
            .map(|i| song(&format!("s{i}"), Some(&format!("a{i}")), None, Some(180)))
            .collect();
        tracks[5] = song("s5", Some("a4"), Some("Album 4"), Some(180));
        let q = queue_of(tracks, 3);
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.kind, TimelineKind::Queue);
        assert_eq!(tl.label, "4 of 20");
    }

    #[test]
    fn long_queue_adds_clickable_ellipsis_end_caps() {
        let tracks: Vec<Track> = (0..150)
            .map(|i| song(&format!("s{i}"), Some(&format!("a{i}")), None, Some(100)))
            .collect();
        let q = queue_of(tracks, 75);
        let tl = Timeline::from_queue(&q).unwrap();
        assert_eq!(tl.kind, TimelineKind::Queue);
        assert_eq!(tl.total_secs, 15_000);
        assert_eq!(tl.before_current_secs, 7_500);
        // 64 windowed segments + pinned left/right end-caps.
        assert_eq!(tl.segments.len(), MAX_SEGMENTS);
        assert_eq!(
            tl.left_cap.as_ref().and_then(Segment::ellipsis_badge),
            Some("← 43")
        );
        assert_eq!(
            tl.right_cap.as_ref().and_then(Segment::ellipsis_badge),
            Some("43 →")
        );
        // Clicking the start of the left cap seeks to track 0.
        let (id, pos) = tl.left_cap.as_ref().unwrap().seek_at(0.0).unwrap();
        assert_eq!(id, q.entries()[0].id);
        assert_eq!(pos, Duration::ZERO);
        // Clicking halfway into the right cap jumps into the hidden tail.
        let (id, _) = tl.right_cap.as_ref().unwrap().seek_at(0.5).unwrap();
        let idx = q.entries().iter().position(|e| e.id == id).unwrap();
        assert!((107..150).contains(&idx), "jumped to {idx}");

        // A playlist source with consecutive album runs still stays TimelineKind::Queue.
        let mut album_heavy = Vec::new();
        for a in 0..4 {
            for t in 0..5 {
                album_heavy.push(song(
                    &format!("a{a}t{t}"),
                    Some(&format!("a{a}")),
                    Some(&format!("Album {a}")),
                    Some(120),
                ));
            }
        }
        let q = queue_of(album_heavy, 2);
        let tl = Timeline::from_queue_with_source(&q, Some("playlist:favourites"), MAX_SEGMENTS)
            .unwrap();
        assert_eq!(tl.kind, TimelineKind::Queue);
        assert_eq!(tl.label, "3 of 20");

        // Width-aware capacity scales cleanly with window width.
        assert_eq!(window_capacity(400.0), MIN_WINDOW_SEGMENTS);
        assert_eq!(window_capacity(800.0), 15);
        assert_eq!(window_capacity(1200.0), 24);
        assert_eq!(window_capacity(2400.0), MAX_WINDOW_SEGMENTS);
    }
}
