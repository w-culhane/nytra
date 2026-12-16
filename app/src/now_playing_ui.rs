//! Fullscreen Now Playing overlay sync (wash, halo, timeline, Up Next, prefetch).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use library::StarKind;
use player::{Entry, EntryId, PlaybackState};
use slint::{Color, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::artist;
use crate::covers::{CoverCache, Shown};
use crate::library_ui::credit_parts_to_slint;
use crate::offline;
use crate::perf;
use crate::playback_ui::{PlaybackUiState, repeat_mode_str};
use crate::state::Shared;
use crate::timeline::{self, Segment, SegmentKind, Standing, Timeline};
use crate::{MainWindow, QueueTrackData, TimelineSegmentData, fmt_duration};

struct UpNextSnapshot {
    entries: Vec<Entry>,
    selected_entry: Option<EntryId>,
}

/// Virtualized Slint model for Now Playing's "Up next" list. Only fetches 96px
/// covers for rows actually visible in the `ListView` (~6-8 rows instead of 50).
pub struct UpNextModel {
    shared: Arc<Shared>,
    covers: Arc<CoverCache>,
    snapshot: RefCell<UpNextSnapshot>,
    pending_cover_rows: RefCell<HashSet<usize>>,
    notify: ModelNotify,
}

impl UpNextModel {
    pub fn new(shared: Arc<Shared>, covers: Arc<CoverCache>) -> Rc<Self> {
        Rc::new(Self {
            shared,
            covers,
            snapshot: RefCell::new(UpNextSnapshot {
                entries: Vec::new(),
                selected_entry: None,
            }),
            pending_cover_rows: RefCell::new(HashSet::new()),
            notify: ModelNotify::default(),
        })
    }

    pub fn update(&self, entries: Vec<Entry>, selected_entry: Option<EntryId>) {
        let mut snap = self.snapshot.borrow_mut();
        let same_ids = snap.entries.len() == entries.len()
            && snap
                .entries
                .iter()
                .zip(entries.iter())
                .all(|(a, b)| a.id == b.id);
        if same_ids && snap.selected_entry == selected_entry {
            return;
        }
        let (old_len, new_len) = (snap.entries.len(), entries.len());
        snap.entries = entries;
        snap.selected_entry = selected_entry;
        drop(snap);
        self.pending_cover_rows.borrow_mut().clear();
        crate::rows::notify_replaced(&self.notify, old_len, new_len);
    }

    pub fn notify_loaded_covers(&self) {
        let rows: Vec<usize> = self.pending_cover_rows.borrow_mut().drain().collect();
        if rows.is_empty() {
            return;
        }
        let count = self.row_count();
        for r in rows {
            if r < count {
                self.notify.row_changed(r);
            }
        }
    }
}

impl Model for UpNextModel {
    type Data = QueueTrackData;

    fn row_count(&self) -> usize {
        self.snapshot.borrow().entries.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let snap = self.snapshot.borrow();
        let entry = snap.entries.get(row)?;
        let song = &entry.track.song;
        let cover_opt = self.covers.get_or_load(
            &self.shared,
            song.cover_art.as_deref(),
            96,
            song.album_id.as_deref(),
            Shown::Px(36.0),
        );
        if cover_opt.is_none() && song.cover_art.as_deref().is_some_and(|s| !s.is_empty()) {
            self.pending_cover_rows.borrow_mut().insert(row);
        }
        Some(QueueTrackData {
            entry_id: entry.id.to_string().into(),
            index: row as i32,
            song_id: song.id.clone().into(),
            album_id: song.album_id.as_deref().unwrap_or("").into(),
            title: song.title.clone().into(),
            artist: song
                .display_artist
                .as_deref()
                .or(song.artist.as_deref())
                .unwrap_or("")
                .into(),
            artist_id: song.artist_id.as_deref().unwrap_or("").into(),
            artist_parts: ModelRc::default(),
            album_name: song.album.as_deref().unwrap_or("").into(),
            duration: song.duration.map(fmt_duration).unwrap_or_default().into(),
            current: false,
            playing: false,
            starred: false,
            selected: snap.selected_entry == Some(entry.id),
            cover: cover_opt.unwrap_or_default(),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

pub struct NowPlayingSyncResult {
    pub timeline: Option<Timeline>,
    pub timeline_model: Option<Rc<VecModel<TimelineSegmentData>>>,
    pub current_seg_idx: Option<usize>,
}

fn segment_to_slint(seg: &Segment, index: i32, cur_progress: f32) -> TimelineSegmentData {
    let standing = match seg.standing {
        Standing::Played => "played",
        Standing::Current => "current",
        Standing::Upcoming => "upcoming",
    };
    let is_ellipsis = matches!(seg.kind, SegmentKind::Ellipsis { .. });
    let is_album = matches!(seg.kind, SegmentKind::Album { .. });
    TimelineSegmentData {
        index,
        title: seg.title().into(),
        subtitle: seg.subtitle().into(),
        badge: seg.ellipsis_badge().unwrap_or("").into(),
        standing: standing.into(),
        is_ellipsis,
        is_album,
        group_start: seg.group_start,
        weight: seg.weight.max(1) as f32,
        progress: if seg.standing == Standing::Current {
            cur_progress
        } else if seg.standing == Standing::Played {
            1.0
        } else {
            0.0
        },
        duration_secs: seg.duration_secs.min(i32::MAX as u64) as i32,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn sync_now_playing_overlay(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    up_next_model: &UpNextModel,
    pb: &PlaybackUiState,
    selected_entry: Option<EntryId>,
    timeline_width_px: f32,
    open: bool,
) -> NowPlayingSyncResult {
    if !open {
        return NowPlayingSyncResult {
            timeline: None,
            timeline_model: None,
            current_seg_idx: None,
        };
    }
    let _scope = perf::Scope::start("sync_now_playing_overlay");

    let np = shared.now_playing();
    let look = shared.look();
    let vol = shared.volume();
    let starred = shared.starred();
    let pos_secs = shared.position().as_secs_f64();

    let (queue_name, queue_source) = shared.with_queues(|q| {
        let s = q.active_slot();
        (s.name.clone(), s.source.clone())
    });

    app.set_np_queue_name(queue_name.into());
    app.set_np_playing(matches!(
        np.state,
        PlaybackState::Playing | PlaybackState::Loading
    ));
    app.set_np_has_next(np.has_next());
    app.set_np_shuffle(np.queue.shuffle());
    app.set_np_repeat_mode(repeat_mode_str(np.queue.repeat()).into());
    app.set_np_volume(vol.level);
    app.set_np_muted(vol.muted);

    if let Some(track) = &np.track {
        let song = &track.song;
        let dur_u32 = song.duration.unwrap_or(0);
        let dur_secs = dur_u32 as f64;
        let shown_secs = pb.scrub_secs.unwrap_or_else(|| {
            if let (Some(eid), Some((peid, target, at))) = (np.queue.current_id(), pb.pending_seek)
                && eid == peid
                && at.elapsed() < std::time::Duration::from_millis(650)
                && (pos_secs - target).abs() > 1.5
            {
                target
            } else if dur_secs > 0.0 {
                pos_secs.clamp(0.0, dur_secs)
            } else {
                pos_secs.max(0.0)
            }
        });

        app.set_np_track_title(song.title.clone().into());
        app.set_np_artist_parts(credit_parts_to_slint(&artist::song_credits(song)));
        app.set_np_album_title(song.album.as_deref().unwrap_or("").into());
        app.set_np_album_id(song.album_id.as_deref().unwrap_or("").into());
        app.set_np_song_id(song.id.clone().into());
        app.set_np_starred(crate::favourites::has(&starred, StarKind::Song, &song.id));
        app.set_np_duration_secs(dur_secs as f32);
        app.set_np_seek_secs(shown_secs as f32);
        app.set_np_elapsed_text(fmt_duration(shown_secs.max(0.0).round() as u32).into());
        app.set_np_duration_text(fmt_duration(dur_u32).into());

        let large_size = crate::now_playing::cover_size();
        let cover = covers
            .get_or_load(
                shared,
                song.cover_art.as_deref(),
                large_size,
                song.album_id.as_deref(),
                Shown::NowPlaying,
            )
            .unwrap_or_default();
        app.set_np_cover(cover);

        if let Some((wash, halo)) = covers.wash_or_load(
            shared,
            song.cover_art.as_deref(),
            library::PINNED_COVER_SIZE,
            song.album_id.as_deref(),
            look.dark,
        ) {
            app.set_np_wash(wash);
            app.set_np_has_wash(true);
            app.set_np_halo(halo);
        } else {
            app.set_np_has_wash(false);
            app.set_np_halo(Color::from_rgb_u8(
                look.accent[0],
                look.accent[1],
                look.accent[2],
            ));
        }

        // Prefetch up to 2 upcoming distinct covers at full Now Playing resolution
        if let (Some(client), Some(cur_idx)) = (shared.client(), np.queue.current_index()) {
            let offline = shared.offline();
            let unreachable = shared.unreachable();
            let entries = np.queue.entries();
            let mut seen = Vec::new();
            for e in entries.iter().skip(cur_idx + 1) {
                if let Some(cid) = e.track.song.cover_art.as_deref()
                    && !cid.is_empty()
                    && !seen.contains(&cid.to_owned())
                {
                    seen.push(cid.to_owned());
                    offline::prefetch_cover(&client, &offline, unreachable, cid, large_size);
                    if seen.len() >= 2 {
                        break;
                    }
                }
            }
        }
    } else {
        app.set_np_track_title(SharedString::new());
        app.set_np_artist_parts(ModelRc::default());
        app.set_np_album_title(SharedString::new());
        app.set_np_album_id(SharedString::new());
        app.set_np_song_id(SharedString::new());
        app.set_np_starred(false);
        app.set_np_cover(slint::Image::default());
        app.set_np_has_wash(false);
        app.set_np_duration_secs(0.0);
        app.set_np_seek_secs(0.0);
        app.set_np_elapsed_text("0:00".into());
        app.set_np_duration_text("0:00".into());
    }

    // Up Next list (entries after current, wrapping on Repeat::All, capped at UP_NEXT_LIMIT)
    let (upcoming, more_count) = crate::now_playing::up_next_window(&np.queue);
    up_next_model.update(upcoming, selected_entry);
    app.set_np_up_next_more(more_count as i32);

    // Contextual Timeline
    let cap = timeline::window_capacity(timeline_width_px.max(360.0) as f64);
    let built = Timeline::from_queue_with_source(&np.queue, queue_source.as_deref(), cap);
    let mut timeline_model = None;
    let mut current_seg_idx = None;
    if let Some(ref tl) = built {
        let cur_dur = np.track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) as f64;
        let cur_progress = if cur_dur > 0.0 {
            (pos_secs / cur_dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let mut segs = Vec::with_capacity(tl.segments.len());
        for (i, s) in tl.segments.iter().enumerate() {
            if s.standing == Standing::Current {
                current_seg_idx = Some(i);
            }
            segs.push(segment_to_slint(s, i as i32, cur_progress));
        }
        let model = Rc::new(VecModel::from(segs));
        let elapsed_total = timeline::elapsed_secs(
            tl.before_current_secs,
            tl.current_track_secs,
            std::time::Duration::from_secs_f64(pos_secs.max(0.0)),
        )
        .min(u64::from(u32::MAX)) as u32;
        let total_str = fmt_duration(tl.total_secs.min(u64::from(u32::MAX)) as u32);
        app.set_np_timeline_times(format!("{} / {total_str}", fmt_duration(elapsed_total)).into());
        app.set_np_timeline_label(tl.label.clone().into());
        app.set_np_timeline_segments(ModelRc::from(model.clone()));
        timeline_model = Some(model);
        if let Some(ref lcap) = tl.left_cap {
            app.set_np_timeline_has_left_cap(true);
            app.set_np_timeline_left_cap(segment_to_slint(lcap, -1, 0.0));
        } else {
            app.set_np_timeline_has_left_cap(false);
        }
        if let Some(ref rcap) = tl.right_cap {
            app.set_np_timeline_has_right_cap(true);
            app.set_np_timeline_right_cap(segment_to_slint(rcap, -1, 0.0));
        } else {
            app.set_np_timeline_has_right_cap(false);
        }
    } else {
        app.set_np_timeline_times(SharedString::new());
        app.set_np_timeline_label(SharedString::new());
        app.set_np_timeline_segments(ModelRc::default());
        app.set_np_timeline_has_left_cap(false);
        app.set_np_timeline_has_right_cap(false);
    }

    NowPlayingSyncResult {
        timeline: built,
        timeline_model,
        current_seg_idx,
    }
}

/// Fast position-only update for `dirty::POSITION` ticks while Now Playing is
/// open: updates seek bar, elapsed time, and the single active timeline segment
/// in place with zero cover lookups or model rebuilds.
pub fn sync_now_playing_position(
    app: &MainWindow,
    shared: &Arc<Shared>,
    pb: &PlaybackUiState,
    last_timeline: Option<&Timeline>,
    timeline_model: Option<&Rc<VecModel<TimelineSegmentData>>>,
    current_seg_idx: Option<usize>,
) {
    let _scope = perf::Scope::start("sync_now_playing_position");
    let pos_secs = shared.position().as_secs_f64();
    let (current_eid, dur_secs) = shared.with_now_playing(|np| {
        (
            np.queue.current_id(),
            np.track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) as f64,
        )
    });
    if current_eid.is_none() {
        return;
    }
    let shown_secs = pb.scrub_secs.unwrap_or_else(|| {
        if let (Some(eid), Some((peid, target, at))) = (current_eid, pb.pending_seek)
            && eid == peid
            && at.elapsed() < std::time::Duration::from_millis(650)
            && (pos_secs - target).abs() > 1.5
        {
            target
        } else if dur_secs > 0.0 {
            pos_secs.clamp(0.0, dur_secs)
        } else {
            pos_secs.max(0.0)
        }
    });
    app.set_np_seek_secs(shown_secs as f32);
    app.set_np_elapsed_text(fmt_duration(shown_secs.max(0.0).round() as u32).into());

    if let Some(tl) = last_timeline {
        let elapsed_total = timeline::elapsed_secs(
            tl.before_current_secs,
            tl.current_track_secs,
            std::time::Duration::from_secs_f64(shown_secs.max(0.0)),
        )
        .min(u64::from(u32::MAX)) as u32;
        let total_str = fmt_duration(tl.total_secs.min(u64::from(u32::MAX)) as u32);
        app.set_np_timeline_times(format!("{} / {total_str}", fmt_duration(elapsed_total)).into());
    }

    if let (Some(model), Some(idx)) = (timeline_model, current_seg_idx)
        && let Some(mut seg) = model.row_data(idx)
    {
        let progress = if dur_secs > 0.0 {
            (shown_secs / dur_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        if (seg.progress - progress).abs() > 0.0005 {
            seg.progress = progress;
            model.set_row_data(idx, seg);
        }
    }
}
