//! Fullscreen Now Playing overlay sync (wash, halo, timeline, Up Next, prefetch).

use std::sync::Arc;

use library::StarKind;
use player::{EntryId, PlaybackState, Track};
use slint::{Color, ModelRc, SharedString, VecModel};

use crate::artist;
use crate::covers::CoverCache;
use crate::library_ui::credit_parts_to_slint;
use crate::offline;
use crate::playback_ui::{PlaybackUiState, repeat_mode_str};
use crate::state::Shared;
use crate::timeline::{self, Segment, SegmentKind, Standing, Timeline};
use crate::{MainWindow, QueueTrackData, TimelineSegmentData, fmt_duration};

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
    }
}

pub fn sync_now_playing_overlay(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    pb: &PlaybackUiState,
    selected_entry: Option<EntryId>,
    timeline_width_px: f32,
    open: bool,
) -> Option<Timeline> {
    if !open {
        return None;
    }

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
    app.set_np_playing(np.state == PlaybackState::Playing);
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

        let cover = covers
            .get_or_load(
                shared,
                song.cover_art.as_deref(),
                600,
                song.album_id.as_deref(),
            )
            .unwrap_or_default();
        app.set_np_cover(cover);

        if let Some((wash, halo)) = covers.wash_or_load(
            shared,
            song.cover_art.as_deref(),
            600,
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

        // Prefetch up to 2 upcoming distinct covers at 600px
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
                    offline::prefetch_cover(&client, &offline, unreachable, cid, 600);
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

    // Queue list (Up Next panel)
    let current_id = np.queue.current_id();
    let is_playing = np.state == PlaybackState::Playing;
    let queue_rows: Vec<QueueTrackData> = np
        .queue
        .entries()
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let song = &entry.track.song;
            let cover = covers
                .get_or_load(
                    shared,
                    song.cover_art.as_deref(),
                    96,
                    song.album_id.as_deref(),
                )
                .unwrap_or_default();
            let is_cur = current_id == Some(entry.id);
            QueueTrackData {
                entry_id: entry.id.to_string().into(),
                index: i as i32,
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
                artist_parts: credit_parts_to_slint(&artist::song_credits(song)),
                album_name: song.album.as_deref().unwrap_or("").into(),
                duration: song.duration.map(fmt_duration).unwrap_or_default().into(),
                current: is_cur,
                playing: is_cur && is_playing,
                starred: crate::favourites::has(&starred, StarKind::Song, &song.id),
                selected: selected_entry == Some(entry.id),
                cover,
            }
        })
        .collect();
    app.set_np_up_next(ModelRc::new(VecModel::from(queue_rows)));

    // Contextual Timeline
    let cap = timeline::window_capacity(timeline_width_px.max(360.0) as f64);
    let built = Timeline::from_queue_with_source(&np.queue, queue_source.as_deref(), cap);
    if let Some(ref tl) = built {
        let cur_dur = np.track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) as f64;
        let cur_progress = if cur_dur > 0.0 {
            (pos_secs / cur_dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let segs: Vec<TimelineSegmentData> = tl
            .segments
            .iter()
            .enumerate()
            .map(|(i, s)| segment_to_slint(s, i as i32, cur_progress))
            .collect();
        app.set_np_timeline_label(tl.label.clone().into());
        app.set_np_timeline_segments(ModelRc::new(VecModel::from(segs)));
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
        app.set_np_timeline_label(SharedString::new());
        app.set_np_timeline_segments(ModelRc::default());
        app.set_np_timeline_has_left_cap(false);
        app.set_np_timeline_has_right_cap(false);
    }

    built
}

pub fn cover_of_track(track: &Track) -> Option<&str> {
    track.song.cover_art.as_deref()
}
