//! Playlist list, playlist detail view-model builders, and async CRUD helpers.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use library::StarKind;
use player::Track;
use slint::{Image, Model, ModelNotify, ModelRc, ModelTracker, SharedString};
use subsonic::{Client, PlaylistUpdate, PlaylistWithSongs, Song};

use crate::artist;
use crate::controller::post_to_ui;
use crate::covers::{CoverCache, Shown};
use crate::library_ui::{PageStatus, credit_parts_to_slint, local_files_for_songs};
use crate::offline;
use crate::playlists::{self, PlaylistDialog, PlaylistId};
use crate::state::{Popup, Shared, View};
use crate::{MainWindow, PlaylistCardData, TrackRowData, album, fmt_duration, queues};

struct PlaylistTrackSnapshot {
    songs: Vec<Song>,
    files: Vec<Option<String>>,
    playing_id: Option<String>,
    offline_mode: bool,
    selected_track: Option<usize>,
}

/// Virtualized Slint model for playlist detail tracks. Only materializes rows
/// and fetches 96px covers for entries actually visible in the `ListView`,
/// preventing O(N) UI stalls and cover-fetch storms on large playlists.
pub struct PlaylistTrackModel {
    shared: Arc<Shared>,
    covers: Arc<CoverCache>,
    snapshot: RefCell<PlaylistTrackSnapshot>,
    pending_cover_rows: RefCell<HashSet<usize>>,
    notify: ModelNotify,
}

impl PlaylistTrackModel {
    pub fn new(shared: Arc<Shared>, covers: Arc<CoverCache>) -> Rc<Self> {
        Rc::new(Self {
            shared,
            covers,
            snapshot: RefCell::new(PlaylistTrackSnapshot {
                songs: Vec::new(),
                files: Vec::new(),
                playing_id: None,
                offline_mode: false,
                selected_track: None,
            }),
            pending_cover_rows: RefCell::new(HashSet::new()),
            notify: ModelNotify::default(),
        })
    }

    pub fn update(
        &self,
        songs: &[Song],
        files: &[Option<String>],
        playing_id: Option<String>,
        offline_mode: bool,
        selected_track: Option<usize>,
    ) {
        let mut snap = self.snapshot.borrow_mut();
        let old_len = snap.songs.len();
        snap.songs.clear();
        snap.songs.extend_from_slice(songs);
        snap.files.clear();
        snap.files.extend_from_slice(files);
        snap.playing_id = playing_id;
        snap.offline_mode = offline_mode;
        snap.selected_track = selected_track;
        drop(snap);
        self.pending_cover_rows.borrow_mut().clear();
        crate::rows::notify_replaced(&self.notify, old_len, songs.len());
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

impl Model for PlaylistTrackModel {
    type Data = TrackRowData;

    fn row_count(&self) -> usize {
        self.snapshot.borrow().songs.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let snap = self.snapshot.borrow();
        let song = snap.songs.get(row)?;
        let starred = self.shared.starred();
        let cover_opt = self.covers.get_or_load(
            &self.shared,
            song.cover_art.as_deref(),
            96,
            song.album_id.as_deref(),
            Shown::Px(34.0),
        );
        if cover_opt.is_none() && song.cover_art.as_deref().is_some_and(|s| !s.is_empty()) {
            self.pending_cover_rows.borrow_mut().insert(row);
        }
        let downloaded = snap.files.get(row).and_then(|f| f.as_ref()).is_some();
        Some(TrackRowData {
            index: row as i32,
            is_disc_header: false,
            disc_label: SharedString::new(),
            song_id: song.id.clone().into(),
            album_id: song.album_id.as_deref().unwrap_or("").into(),
            track_num: (row + 1).to_string().into(),
            title: song.title.clone().into(),
            title_parts: ModelRc::default(),
            extra_parts: ModelRc::default(),
            artist: song
                .display_artist
                .as_deref()
                .or(song.artist.as_deref())
                .unwrap_or("")
                .into(),
            artist_id: song.artist_id.as_deref().unwrap_or("").into(),
            artist_parts: credit_parts_to_slint(&artist::song_credits(song)),
            album_name: song.album.as_deref().unwrap_or("").into(),
            year_label: SharedString::new(),
            duration: song.duration.map(fmt_duration).unwrap_or_default().into(),
            playing: snap.playing_id.as_deref() == Some(song.id.as_str()),
            unavailable: snap.offline_mode && !downloaded,
            starred: crate::favourites::has(&starred, StarKind::Song, &song.id),
            saved: downloaded,
            selected: snap.selected_track == Some(row),
            cover: cover_opt.unwrap_or_default(),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

pub struct PlaylistLoaded {
    pub data: PlaylistWithSongs,
    pub files: Vec<Option<String>>,
    pub tracks: Vec<Track>,
}

pub struct PlaylistPageState {
    pub id: PlaylistId,
    pub req_seq: u64,
    pub status: PageStatus<PlaylistLoaded>,
    pub selected_track: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct PlaylistDialogState {
    pub dialog: PlaylistDialog,
    pub busy: bool,
}

pub async fn fetch_playlist_page(
    shared: Arc<Shared>,
    client: Client,
    id: PlaylistId,
) -> Result<PlaylistLoaded, subsonic::Error> {
    let offline = shared.offline();
    let data = offline::load_playlist_by_id(&client, &offline, Some(&shared), &id).await?;
    let songs = data.entry.clone();
    let offline_clone = offline.clone();
    let files = tokio::task::spawn_blocking(move || local_files_for_songs(&offline_clone, &songs))
        .await
        .unwrap_or_else(|_| vec![None; data.entry.len()]);
    let tracks = offline::tracks_from(&client, &data.entry, &files);
    Ok(PlaylistLoaded {
        data,
        files,
        tracks,
    })
}

pub fn sync_playlists_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    query: &str,
    selected_key: Option<&str>,
) {
    let username = shared
        .client()
        .map(|c| c.login().username.clone())
        .unwrap_or_default();
    let starred = shared.starred();
    let list_opt = shared.playlists();
    let unreachable = shared.unreachable();

    let Some(list) = list_opt else {
        if unreachable && !playlists::matches_favourites(query) {
            app.set_playlists_status("failed".into());
            return;
        }
        // Still loading server playlists; show virtual Favourites if available or loading
        if list_opt.is_none() && shared.playlists().is_none() {
            app.set_playlists_status("loading".into());
            return;
        }
        app.set_playlists_status("failed".into());
        return;
    };

    app.set_playlists_status("ready".into());
    let mut cards = Vec::new();

    if playlists::matches_favourites(query) {
        let fav_count = starred.songs.len();
        let meta = if fav_count == 1 {
            "1 track".to_owned()
        } else {
            format!("{fav_count} tracks")
        };
        let key = PlaylistId::Favourites.dom_key();
        cards.push(PlaylistCardData {
            selected: selected_key == Some(key.as_str()),
            key: key.into(),
            id: SharedString::new(),
            name: "Favourites".into(),
            meta: meta.into(),
            comment: "All starred tracks".into(),
            cover: Image::default(),
            is_favourites: true,
            can_edit: false,
        });
    }

    for pl in playlists::filter_and_sort(&list, query) {
        let cover = covers
            .get_or_load(shared, pl.cover_art.as_deref(), 128, None, Shown::Px(24.0))
            .unwrap_or_default();
        let n = pl.song_count;
        let track_word = if n == 1 { "track" } else { "tracks" };
        let meta = if pl.duration > 0 {
            format!("{n} {track_word} · {}", album::length(pl.duration, n))
        } else {
            format!("{n} {track_word}")
        };
        let key = PlaylistId::Server(pl.id.clone()).dom_key();
        cards.push(PlaylistCardData {
            selected: selected_key == Some(key.as_str()),
            key: key.into(),
            id: pl.id.clone().into(),
            name: pl.name.clone().into(),
            meta: meta.into(),
            comment: pl.comment.clone().unwrap_or_default().into(),
            cover,
            is_favourites: false,
            can_edit: playlists::can_edit(pl, &username),
        });
    }

    let empty_text = if cards.is_empty() {
        if query.trim().is_empty() {
            "No playlists yet."
        } else {
            "No playlists match that search."
        }
    } else {
        ""
    };
    app.set_playlists_empty_text(empty_text.into());
    app.set_playlist_cards(crate::rows::sync(app.get_playlist_cards(), cards));
}

pub fn sync_playlist_detail_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    track_model: &PlaylistTrackModel,
    state: &PlaylistPageState,
) {
    app.set_offline_mode(shared.unreachable());
    match &state.status {
        PageStatus::Loading => app.set_playlist_status("loading".into()),
        PageStatus::Failed => app.set_playlist_status("failed".into()),
        PageStatus::Ready(loaded) => {
            app.set_playlist_status("ready".into());
            let pl = &loaded.data.playlist;
            let entries = &loaded.data.entry;
            let offline_mode = shared.unreachable();
            let username = shared
                .client()
                .map(|c| c.login().username.clone())
                .unwrap_or_default();
            let playing_id =
                shared.with_now_playing(|np| np.track.as_ref().map(|t| t.song.id.clone()));

            let is_fav = state.id == PlaylistId::Favourites;
            let can_edit = !is_fav && playlists::can_edit(pl, &username);

            app.set_playlist_title(pl.name.clone().into());
            app.set_playlist_comment(pl.comment.clone().unwrap_or_default().into());
            app.set_playlist_is_favourites(is_fav);
            app.set_playlist_can_edit(can_edit);

            let total_secs: u32 = entries
                .iter()
                .map(|s| s.duration.unwrap_or(0))
                .fold(0u32, u32::saturating_add);
            let n = entries.len() as u32;
            let track_word = if n == 1 { "track" } else { "tracks" };
            let summary = if total_secs > 0 {
                format!("{n} {track_word} · {}", album::length(total_secs, n))
            } else {
                format!("{n} {track_word}")
            };
            app.set_playlist_summary_line(summary.into());

            let cover = if is_fav {
                Image::default()
            } else {
                pl.cover_art
                    .as_deref()
                    .and_then(|c| {
                        covers.get_or_load(
                            shared,
                            Some(c),
                            library::PINNED_COVER_SIZE,
                            None,
                            Shown::Px(72.0),
                        )
                    })
                    .or_else(|| {
                        entries.first().and_then(|s| {
                            covers.get_or_load(
                                shared,
                                s.cover_art.as_deref(),
                                library::PINNED_COVER_SIZE,
                                s.album_id.as_deref(),
                                Shown::Px(72.0),
                            )
                        })
                    })
                    .unwrap_or_default()
            };
            app.set_playlist_cover(cover);

            track_model.update(
                entries,
                &loaded.files,
                playing_id,
                offline_mode,
                state.selected_track,
            );
        }
    }
}

pub fn sync_playlist_dialog(app: &MainWindow, state: Option<&PlaylistDialogState>) {
    let Some(state) = state else {
        app.set_playlist_dialog_visible(false);
        app.set_playlist_dialog_busy(false);
        return;
    };
    app.set_playlist_dialog_visible(true);
    app.set_playlist_dialog_busy(state.busy);
    match &state.dialog {
        PlaylistDialog::Create { suggested_name, .. } => {
            app.set_playlist_dialog_mode("create".into());
            app.set_playlist_dialog_name(suggested_name.clone().into());
            app.set_playlist_dialog_comment(SharedString::new());
            app.set_playlist_dialog_public(false);
            app.set_playlist_dialog_target_name(SharedString::new());
        }
        PlaylistDialog::Edit {
            name,
            comment,
            public,
            ..
        } => {
            app.set_playlist_dialog_mode("edit".into());
            app.set_playlist_dialog_name(name.clone().into());
            app.set_playlist_dialog_comment(comment.clone().into());
            app.set_playlist_dialog_public(*public);
            app.set_playlist_dialog_target_name(SharedString::new());
        }
        PlaylistDialog::Delete { name, .. } => {
            app.set_playlist_dialog_mode("delete".into());
            app.set_playlist_dialog_target_name(name.clone().into());
        }
    }
}

pub fn play_playlist_by_key(
    shared: Arc<Shared>,
    key: &str,
    name: String,
    shuffle: bool,
    start: usize,
) {
    let Some(id) = PlaylistId::from_dom_key(key) else {
        return;
    };
    let Some(client) = shared.client() else {
        return;
    };
    crate::runtime::spawn(async move {
        let offline = shared.offline();
        match offline::load_playlist_by_id(&client, &offline, Some(&shared), &id).await {
            Ok(pl) => {
                let tracks = offline::to_tracks(&client, &offline, &pl.entry);
                let title = if name.is_empty() {
                    pl.playlist.name.clone()
                } else {
                    name
                };
                queues::play(
                    &shared,
                    tracks,
                    start,
                    Some(shuffle),
                    &title,
                    Some(id.queue_source()),
                );
            }
            Err(e) => shared.show_popup(Popup::load("Couldn't load this playlist", &e)),
        }
    });
}

pub fn submit_create_playlist(
    shared: Arc<Shared>,
    name: String,
    song_ids: Vec<String>,
    open_after: bool,
) {
    let Some(client) = shared.client() else {
        return;
    };
    let gen_id = shared.generation();
    crate::runtime::spawn_local(move || async move {
        let offline = shared.offline();
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        match client.create_playlist(&trimmed, &song_ids).await {
            Ok(created) => {
                let created_id = created.as_ref().map(|p| p.playlist.id.clone());
                if let Some(full) = created
                    && let Some(store) = offline.0.clone()
                {
                    let _ = tokio::task::spawn_blocking(move || store.save_playlist(&full)).await;
                }
                playlists::sync_after_mutation(&shared, &client, &offline, created_id.as_deref())
                    .await;
                shared.show_toast(format!("Created playlist {trimmed}"));
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() != gen_id {
                        return;
                    }
                    ctrl.playlist_dialog = None;
                    ctrl.sync_playlist_dialog_ui();
                    if open_after && let Some(id) = created_id {
                        ctrl.navigate_to(View::Playlist(PlaylistId::Server(id)));
                    }
                });
            }
            Err(e) => {
                shared.show_popup(Popup::load("Couldn't create playlist", &e));
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() == gen_id
                        && let Some(d) = ctrl.playlist_dialog.as_mut()
                    {
                        d.busy = false;
                        ctrl.sync_playlist_dialog_ui();
                    }
                });
            }
        }
    });
}

pub fn submit_edit_playlist(
    shared: Arc<Shared>,
    id: String,
    name: String,
    comment: String,
    public: bool,
) {
    let Some(client) = shared.client() else {
        return;
    };
    let gen_id = shared.generation();
    crate::runtime::spawn_local(move || async move {
        let offline = shared.offline();
        let trimmed = name.trim().to_owned();
        let update = PlaylistUpdate {
            name: Some(trimmed.as_str()),
            comment: Some(comment.as_str()),
            public: Some(public),
            ..Default::default()
        };
        match client.update_playlist(&id, &update).await {
            Ok(()) => {
                playlists::sync_after_mutation(&shared, &client, &offline, Some(&id)).await;
                shared.show_toast("Playlist updated");
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() == gen_id {
                        ctrl.playlist_dialog = None;
                        ctrl.sync_playlist_dialog_ui();
                    }
                });
            }
            Err(e) => {
                shared.show_popup(Popup::load("Couldn't update playlist", &e));
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() == gen_id
                        && let Some(d) = ctrl.playlist_dialog.as_mut()
                    {
                        d.busy = false;
                        ctrl.sync_playlist_dialog_ui();
                    }
                });
            }
        }
    });
}

pub fn submit_delete_playlist(shared: Arc<Shared>, id: String, name: String) {
    let Some(client) = shared.client() else {
        return;
    };
    let gen_id = shared.generation();
    crate::runtime::spawn_local(move || async move {
        let offline = shared.offline();
        match client.delete_playlist(&id).await {
            Ok(()) => {
                if let Some(store) = offline.0.clone() {
                    let del_id = id.clone();
                    let _ =
                        tokio::task::spawn_blocking(move || store.delete_playlist(&del_id)).await;
                }
                playlists::sync_after_mutation(&shared, &client, &offline, None).await;
                shared.show_toast(format!("Deleted {name}"));
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() != gen_id {
                        return;
                    }
                    ctrl.playlist_dialog = None;
                    ctrl.sync_playlist_dialog_ui();
                    if ctrl.view == View::Playlist(PlaylistId::Server(id)) {
                        ctrl.navigate_to(View::Playlists);
                    }
                });
            }
            Err(e) => {
                shared.show_popup(Popup::load("Couldn't delete playlist", &e));
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() == gen_id
                        && let Some(d) = ctrl.playlist_dialog.as_mut()
                    {
                        d.busy = false;
                        ctrl.sync_playlist_dialog_ui();
                    }
                });
            }
        }
    });
}
