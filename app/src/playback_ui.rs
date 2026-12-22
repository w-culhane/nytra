//! Playback bar, collapsible multi-queue drawer, context menu, and toast sync
//! for the Slint UI.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use library::StarKind;
use player::{Command, EntryId, PlaybackState, Queue, Repeat};
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::covers::{CoverCache, Shown};
use crate::offline::{load_album, load_playlist_by_id};
use crate::perf;
use crate::playlists::{self, PlaylistDialog};
use crate::queue::{self, Dest, Menu, MenuSubmenu, PlayFrom, Target};
use crate::queues::QueueId;
use crate::state::{Popup, Shared};
use crate::{MainWindow, MenuDestItem, QueueSlotData, QueueTrackData, fmt_duration};

struct QueueSnapshot {
    queue: Arc<Queue>,
    is_playing: bool,
    selected_entry: Option<EntryId>,
}

/// Virtualized Slint model for the queue panel's track list. Only materializes
/// rows (and fetches 96px covers) for entries actually visible in the `ListView`,
/// keeping queue panel open/close and track switches O(1) even on large queues.
pub struct QueueTrackModel {
    shared: Arc<Shared>,
    covers: Arc<CoverCache>,
    snapshot: RefCell<QueueSnapshot>,
    pending_cover_rows: RefCell<HashSet<usize>>,
    notify: ModelNotify,
}

impl QueueTrackModel {
    pub fn new(shared: Arc<Shared>, covers: Arc<CoverCache>) -> Rc<Self> {
        Rc::new(Self {
            shared,
            covers,
            snapshot: RefCell::new(QueueSnapshot {
                queue: Arc::new(Queue::default()),
                is_playing: false,
                selected_entry: None,
            }),
            pending_cover_rows: RefCell::new(HashSet::new()),
            notify: ModelNotify::default(),
        })
    }

    pub fn update(&self, queue: Arc<Queue>, is_playing: bool, selected_entry: Option<EntryId>) {
        let mut snap = self.snapshot.borrow_mut();
        let same_queue = Arc::ptr_eq(&snap.queue, &queue);
        if same_queue && snap.is_playing == is_playing && snap.selected_entry == selected_entry {
            return;
        }
        let old_len = snap.queue.len();
        let new_len = queue.len();
        snap.queue = queue;
        snap.is_playing = is_playing;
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

impl Model for QueueTrackModel {
    type Data = QueueTrackData;

    fn row_count(&self) -> usize {
        self.snapshot.borrow().queue.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let snap = self.snapshot.borrow();
        let entry = snap.queue.entries().get(row)?;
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
        let is_current = snap.queue.current_id() == Some(entry.id);
        Some(QueueTrackData {
            entry_id: entry.id.to_string().into(),
            index: row as i32,
            title: song.title.clone().into(),
            artist: song
                .display_artist
                .as_deref()
                .or(song.artist.as_deref())
                .unwrap_or("")
                .into(),
            duration: song.duration.map(fmt_duration).unwrap_or_default().into(),
            current: is_current,
            selected: snap.selected_entry == Some(entry.id),
            cover: cover_opt.unwrap_or_default(),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub menu: Menu,
    pub album_id: Option<String>,
    pub artist_id: Option<String>,
    pub fav: Option<(StarKind, String, Option<String>)>,
    /// `Some(h)`: only the playlist picker shows, hung from a button `h` tall
    /// whose top centre is at the menu's position.
    pub picker: Option<f32>,
    /// The keyboard's cursor: the item it's on, in the submenu if one is open.
    pub cursor: Option<usize>,
}

/// An item of the context menu, in [`ContextMenuState::items`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    PlayNext,
    AddToQueue,
    PlayFromHere,
    Queues,
    Playlists,
    GoAlbum,
    GoArtist,
    Favourite,
}

impl MenuItem {
    /// Its name in `ContextMenu.cursor` (overlays.slint).
    fn key(self) -> &'static str {
        match self {
            Self::PlayNext => "play-next",
            Self::AddToQueue => "add-to-queue",
            Self::PlayFromHere => "play-from-here",
            Self::Queues => "queues",
            Self::Playlists => "playlists",
            Self::GoAlbum => "go-album",
            Self::GoArtist => "go-artist",
            Self::Favourite => "fav",
        }
    }
}

impl ContextMenuState {
    /// The items shown, from top to bottom.
    pub fn items(&self) -> Vec<MenuItem> {
        let some = |id: &Option<String>| id.as_deref().is_some_and(|s| !s.is_empty());
        let play_from = matches!(&self.menu.target, Target::Tracks { from: Some(_), .. });
        [
            (MenuItem::PlayNext, true),
            (MenuItem::AddToQueue, true),
            (MenuItem::PlayFromHere, play_from),
            (MenuItem::Queues, true),
            (MenuItem::Playlists, true),
            (MenuItem::GoAlbum, some(&self.album_id)),
            (MenuItem::GoArtist, some(&self.artist_id)),
            (MenuItem::Favourite, self.fav.is_some()),
        ]
        .into_iter()
        .filter_map(|(item, shown)| shown.then_some(item))
        .collect()
    }

    /// Moves the cursor by `delta` among `len` items, stopping at the ends.
    /// Without one yet, down starts at the first and up at the last.
    pub fn move_cursor(&mut self, delta: i32, len: usize) {
        let Some(last) = len.checked_sub(1) else {
            return;
        };
        self.cursor = Some(match self.cursor {
            Some(i) => i.saturating_add_signed(delta as isize).min(last),
            None if delta == i32::MAX || (delta < 0 && delta != i32::MIN) => last,
            None => 0,
        });
    }

    /// Opens `submenu` with the cursor on its first item.
    pub fn open_submenu(&mut self, submenu: MenuSubmenu) {
        self.menu.submenu = Some(submenu);
        self.cursor = Some(0);
    }

    /// Closes the submenu, with the cursor on the item it opened from.
    pub fn close_submenu(&mut self) {
        let from = match self.menu.submenu.take() {
            Some(MenuSubmenu::Queues) => MenuItem::Queues,
            Some(MenuSubmenu::Playlists) => MenuItem::Playlists,
            None => return,
        };
        self.cursor = self.items().iter().position(|&item| item == from);
    }
}

#[derive(Default)]
pub struct PlaybackUiState {
    pub scrub_secs: Option<f64>,
    pub pending_seek: Option<(EntryId, f64, Instant)>,
    pub selected_entry: Option<EntryId>,
    pub context_menu: Option<ContextMenuState>,
}

pub fn repeat_mode_str(r: Repeat) -> &'static str {
    match r {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
    }
}

pub fn next_repeat(r: Repeat) -> Repeat {
    match r {
        Repeat::Off => Repeat::All,
        Repeat::All => Repeat::One,
        Repeat::One => Repeat::Off,
    }
}

pub fn sync_player_bar(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    pb: &mut PlaybackUiState,
) {
    let _scope = perf::Scope::start("sync_player_bar");
    let np = shared.now_playing();
    let vol = shared.volume();
    let starred = shared.starred();
    let pos_secs = shared.position().as_secs_f64();

    let playing = matches!(np.state, PlaybackState::Playing | PlaybackState::Loading);
    let shuffle = np.queue.shuffle();
    let repeat = np.queue.repeat();

    app.set_player_playing(playing);
    app.set_player_shuffle(shuffle);
    app.set_player_repeat_mode(repeat_mode_str(repeat).into());
    app.set_player_volume(vol.level);
    app.set_player_muted(vol.muted);

    if let Some(track) = &np.track {
        let song = &track.song;
        let current_eid = np.queue.current_id();
        let dur_u32 = song.duration.unwrap_or(0);
        let dur_secs = dur_u32 as f64;
        let cover = covers
            .get_or_load(
                shared,
                song.cover_art.as_deref(),
                128,
                song.album_id.as_deref(),
                Shown::Px(52.0),
            )
            .unwrap_or_default();

        let artist_name = song
            .display_artist
            .as_deref()
            .or(song.artist.as_deref())
            .unwrap_or("");
        let subtitle = match (artist_name, song.album.as_deref()) {
            ("", Some(album)) => album.to_owned(),
            (artist, Some(album)) if !album.is_empty() => format!("{artist} · {album}"),
            (artist, _) => artist.to_owned(),
        };

        // Now playing's cover, sharp by the time it opens.
        if let Some(id) = song.cover_art.as_deref().filter(|id| !id.is_empty()) {
            covers.preload(
                shared,
                id,
                crate::now_playing::cover_size(),
                song.album_id.as_deref(),
                Shown::NowPlaying,
            );
        }

        app.set_player_has_track(true);
        app.set_player_title(song.title.clone().into());
        app.set_player_subtitle(subtitle.into());
        app.set_player_song_id(song.id.clone().into());
        app.set_player_cover(cover);
        app.set_player_starred(crate::favourites::has(&starred, StarKind::Song, &song.id));
        app.set_player_duration_secs(dur_secs as f32);
        app.set_player_duration_text(fmt_duration(dur_u32).into());

        apply_player_position(app, current_eid, dur_secs, pos_secs, pb);
    } else {
        pb.scrub_secs = None;
        pb.pending_seek = None;
        app.set_player_has_track(false);
        app.set_player_title(SharedString::new());
        app.set_player_subtitle(SharedString::new());
        app.set_player_song_id(SharedString::new());
        app.set_player_cover(slint::Image::default());
        app.set_player_starred(false);
        app.set_player_duration_secs(0.0);
        app.set_player_duration_text("0:00".into());
        app.set_player_seek_secs(0.0);
        app.set_player_elapsed_text("0:00".into());
    }
}

/// Lightweight position-only update for `dirty::POSITION` ticks (no cover lookup
/// or model allocation).
pub fn sync_player_position(app: &MainWindow, shared: &Arc<Shared>, pb: &mut PlaybackUiState) {
    let pos_secs = shared.position().as_secs_f64();
    let (current_eid, dur_secs) = shared.with_now_playing(|np| {
        (
            np.queue.current_id(),
            np.track.as_ref().and_then(|t| t.song.duration).unwrap_or(0) as f64,
        )
    });
    if current_eid.is_some() {
        apply_player_position(app, current_eid, dur_secs, pos_secs, pb);
    }
}

fn apply_player_position(
    app: &MainWindow,
    current_eid: Option<EntryId>,
    dur_secs: f64,
    pos_secs: f64,
    pb: &mut PlaybackUiState,
) {
    let shown_secs = if let Some(s) = pb.scrub_secs {
        s
    } else if app.get_player_seek_dragging() {
        app.get_player_seek_secs() as f64
    } else if let (Some(eid), Some((peid, target, at))) = (current_eid, pb.pending_seek)
        && eid == peid
        && at.elapsed() < Duration::from_millis(650)
        && (pos_secs - target).abs() > 1.5
    {
        target
    } else {
        pb.pending_seek = None;
        let clamped = if dur_secs > 0.0 {
            pos_secs.clamp(0.0, dur_secs)
        } else {
            pos_secs.max(0.0)
        };
        app.set_player_seek_secs(clamped as f32);
        clamped
    };
    let clamped_display = shown_secs.max(0.0).round() as u32;
    app.set_player_elapsed_text(fmt_duration(clamped_display).into());
}

pub fn sync_queue_panel(
    app: &MainWindow,
    shared: &Arc<Shared>,
    queue_model: &QueueTrackModel,
    pb: &PlaybackUiState,
) {
    let _scope = perf::Scope::start("sync_queue_panel");
    let np = shared.now_playing();
    let active_len = np.queue.len();

    let (active_id_str, active_name, clearable, slot_rows) = shared.with_queues(|q| {
        let active_id = q.active();
        let active_name = q.active_slot().name.clone();
        let clearable = q.clearable(active_len);
        let rows: Vec<QueueSlotData> = q
            .slots()
            .iter()
            .map(|s| {
                let is_active = s.id == active_id;
                let count = if is_active {
                    active_len
                } else {
                    s.parked.as_ref().map_or(0, |p| p.queue.len())
                };
                QueueSlotData {
                    id: s.id.to_string().into(),
                    name: s.name.clone().into(),
                    count: count as i32,
                    active: is_active,
                    can_switch: q.can_switch_to(s.id),
                }
            })
            .collect();
        (active_id.to_string(), active_name, clearable, rows)
    });

    let total_secs: u64 = np
        .queue
        .entries()
        .iter()
        .map(|e| u64::from(e.track.song.duration.unwrap_or(0)))
        .sum();
    let summary = if active_len == 0 {
        String::new()
    } else {
        format!(
            "{active_len} {} · {}",
            if active_len == 1 { "track" } else { "tracks" },
            crate::album::length(
                total_secs.min(u64::from(u32::MAX)) as u32,
                active_len as u32
            ),
        )
    };

    app.set_queue_active_id(active_id_str.into());
    app.set_queue_active_name(active_name.into());
    app.set_queue_summary(summary.into());
    app.set_queue_clearable(clearable);
    app.set_queue_slots(crate::rows::sync(app.get_queue_slots(), slot_rows));

    let is_playing = np.state == PlaybackState::Playing;
    queue_model.update(np.queue, is_playing, pb.selected_entry);
}

pub fn sync_context_menu(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctx_opt: Option<&ContextMenuState>,
) {
    let Some(ctx) = ctx_opt else {
        app.set_context_menu_visible(false);
        return;
    };

    app.set_context_menu_visible(true);
    app.set_context_menu_x(ctx.menu.x as f32);
    app.set_context_menu_y(ctx.menu.y as f32);

    let items = ctx.items();
    app.set_context_menu_show_play_from(items.contains(&MenuItem::PlayFromHere));
    app.set_context_menu_show_go_album(items.contains(&MenuItem::GoAlbum));
    app.set_context_menu_show_go_artist(items.contains(&MenuItem::GoArtist));
    let (cursor, sub_cursor) = match (ctx.cursor, ctx.menu.submenu) {
        (Some(i), None) => (items.get(i).map_or("", |item| item.key()), -1),
        (Some(i), Some(_)) => ("", i as i32),
        (None, _) => ("", -1),
    };
    app.set_context_menu_cursor(cursor.into());
    app.set_context_menu_sub_cursor(sub_cursor);

    let starred = shared.starred();
    if let Some((kind, id, _)) = &ctx.fav {
        app.set_context_menu_show_fav(true);
        app.set_context_menu_is_fav(crate::favourites::has(&starred, *kind, id));
    } else {
        app.set_context_menu_show_fav(false);
        app.set_context_menu_is_fav(false);
    }

    let sub = match ctx.menu.submenu {
        Some(MenuSubmenu::Queues) => "queues",
        Some(MenuSubmenu::Playlists) => "playlists",
        None => "",
    };
    app.set_context_menu_submenu(sub.into());
    app.set_context_menu_picker_only(ctx.picker.is_some());
    app.set_context_menu_anchor_h(ctx.picker.unwrap_or(0.0));

    let queue_dests: Vec<MenuDestItem> = shared.with_queues(|q| {
        let active = q.active();
        q.slots()
            .iter()
            .map(|s| {
                let enabled = s.id == active || s.parked.is_some();
                let label = if s.id == active {
                    format!("{} (current)", s.name)
                } else {
                    s.name.clone()
                };
                MenuDestItem {
                    id: s.id.to_string().into(),
                    label: label.into(),
                    enabled,
                }
            })
            .collect()
    });
    app.set_context_menu_queues(ModelRc::new(VecModel::from(queue_dests)));

    let username = shared
        .client()
        .map(|c| c.login().username.clone())
        .unwrap_or_default();
    let playlist_dests: Vec<MenuDestItem> = shared
        .playlists()
        .unwrap_or_default()
        .into_iter()
        .filter(|pl| playlists::can_edit(pl, &username))
        .map(|pl| MenuDestItem {
            id: pl.id.into(),
            label: pl.name.into(),
            enabled: true,
        })
        .collect();
    app.set_context_menu_playlists(ModelRc::new(VecModel::from(playlist_dests)));
}

pub fn sync_toast(app: &MainWindow, shared: &Arc<Shared>) {
    app.set_toast_text(shared.toast().unwrap_or_default().into());
}

pub fn add_target_to_dest(shared: &Arc<Shared>, target: Target, dest: Dest) {
    let Some(client) = shared.client() else {
        return;
    };
    crate::runtime::spawn(queue::add(Arc::clone(shared), client, target, dest));
}

pub fn play_from_target(shared: &Arc<Shared>, target: &Target) {
    let Some(client) = shared.client() else {
        return;
    };
    let Target::Tracks { from: Some(at), .. } = target else {
        return;
    };
    crate::runtime::spawn(queue::play_from(Arc::clone(shared), client, at.clone()));
}

pub fn add_target_to_playlist(
    shared: Arc<Shared>,
    target: Target,
    playlist_id: String,
    playlist_name: String,
) {
    let Some(client) = shared.client() else {
        return;
    };
    crate::runtime::spawn_local(move || async move {
        let offline = shared.offline();
        let song_ids = match target {
            Target::Tracks { tracks, .. } => {
                tracks.into_iter().map(|t| t.song.id).collect::<Vec<_>>()
            }
            Target::Album { id, .. } => {
                match load_album(&client, &offline, Some(&shared), &id).await {
                    Ok(a) => a.song.into_iter().map(|s| s.id).collect(),
                    Err(e) => {
                        shared.show_popup(Popup::load("Couldn't load this album", &e));
                        return;
                    }
                }
            }
            Target::Playlist { id, .. } => {
                match load_playlist_by_id(&client, &offline, Some(&shared), &id).await {
                    Ok(p) => p.entry.into_iter().map(|s| s.id).collect(),
                    Err(e) => {
                        shared.show_popup(Popup::load("Couldn't load this playlist", &e));
                        return;
                    }
                }
            }
        };
        playlists::add_songs_to_playlist(shared, client, playlist_id, playlist_name, song_ids)
            .await;
    });
}

pub fn create_playlist_with_target(
    shared: Arc<Shared>,
    target: Target,
    on_ready: impl FnOnce(PlaylistDialog) + Send + 'static,
) {
    let suggested = match &target {
        Target::Tracks { name, .. }
        | Target::Album { name, .. }
        | Target::Playlist { name, .. } => name.clone(),
    };
    match target {
        Target::Tracks { tracks, .. } => {
            let song_ids: Vec<String> = tracks.into_iter().map(|t| t.song.id).collect();
            on_ready(PlaylistDialog::Create {
                song_ids,
                suggested_name: suggested,
                open_after: false,
            });
        }
        Target::Album { id, .. } => {
            let Some(client) = shared.client() else {
                return;
            };
            crate::runtime::spawn_local(move || async move {
                let offline = shared.offline();
                match load_album(&client, &offline, Some(&shared), &id).await {
                    Ok(a) => {
                        let song_ids = a.song.into_iter().map(|s| s.id).collect();
                        on_ready(PlaylistDialog::Create {
                            song_ids,
                            suggested_name: suggested,
                            open_after: false,
                        });
                    }
                    Err(e) => shared.show_popup(Popup::load("Couldn't load this album", &e)),
                }
            });
        }
        Target::Playlist { id, .. } => {
            let Some(client) = shared.client() else {
                return;
            };
            crate::runtime::spawn_local(move || async move {
                let offline = shared.offline();
                match load_playlist_by_id(&client, &offline, Some(&shared), &id).await {
                    Ok(p) => {
                        let song_ids = p.entry.into_iter().map(|s| s.id).collect();
                        on_ready(PlaylistDialog::Create {
                            song_ids,
                            suggested_name: suggested,
                            open_after: false,
                        });
                    }
                    Err(e) => shared.show_popup(Popup::load("Couldn't load this playlist", &e)),
                }
            });
        }
    }
}

pub fn send_queue_command(shared: &Arc<Shared>, cmd: Command) {
    if let Some(player) = shared.player() {
        player.send(cmd);
    }
}

pub fn toggle_mute(shared: &Arc<Shared>) {
    let cur = shared.volume();
    shared.update_volume(|v| v.muted = !v.muted);
    send_queue_command(shared, Command::SetMuted(!cur.muted));
}

pub fn set_volume_level(shared: &Arc<Shared>, level: f32) {
    let clamped = level.clamp(0.0, 1.0);
    shared.update_volume(|v| {
        v.level = clamped;
        if clamped > 0.0 {
            v.muted = false;
        }
    });
    send_queue_command(shared, Command::SetOutputVolume(clamped));
    crate::volume::remember(clamped);
}

pub fn cycle_repeat(shared: &Arc<Shared>) {
    let next = shared.with_now_playing(|np| next_repeat(np.queue.repeat()));
    send_queue_command(shared, Command::SetRepeat(next));
    crate::queue_store::mark_dirty();
}

pub fn toggle_shuffle(shared: &Arc<Shared>) {
    let next = shared.with_now_playing(|np| !np.queue.shuffle());
    send_queue_command(shared, Command::SetShuffle(next));
    crate::queue_store::mark_dirty();
}

pub fn jump_queue_entry(shared: &Arc<Shared>, entry_id_str: &str) {
    if let Ok(eid) = entry_id_str.parse::<EntryId>() {
        send_queue_command(shared, Command::Jump(eid));
    }
}

pub fn move_queue_entry(shared: &Arc<Shared>, entry_id_str: &str, to: i32) {
    if to >= 0
        && let Ok(eid) = entry_id_str.parse::<EntryId>()
    {
        send_queue_command(
            shared,
            Command::Move {
                id: eid,
                to: to as usize,
            },
        );
        crate::queue_store::mark_dirty();
    }
}

pub fn remove_queue_entry(shared: &Arc<Shared>, entry_id_str: &str) {
    if let Ok(eid) = entry_id_str.parse::<EntryId>() {
        send_queue_command(shared, Command::Remove(vec![eid]));
        crate::queue_store::mark_dirty();
    }
}

pub fn switch_queue_slot(shared: &Arc<Shared>, slot_id_str: &str) {
    if let Ok(id) = slot_id_str.parse::<QueueId>() {
        crate::queues::switch_to(shared, id);
    }
}

pub fn remove_queue_slot(shared: &Arc<Shared>, slot_id_str: &str) {
    if let Ok(id) = slot_id_str.parse::<QueueId>() {
        crate::queues::remove(shared, id);
    }
}

pub fn clear_all_queues(shared: &Arc<Shared>) {
    crate::queues::clear_all(shared);
}

pub fn parse_queue_id(id: &str) -> Option<QueueId> {
    id.parse().ok()
}

pub fn target_play_from_album_idx(album_id: &str, index: usize) -> PlayFrom {
    PlayFrom::Album {
        album: album_id.to_owned(),
        index,
    }
}
