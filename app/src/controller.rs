//! UI-thread Slint controller bridging [`Shared`] state, async tasks,
//! window chrome actions, and `.slint` view properties/callbacks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak as RcWeak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use library::StarKind;
use player::{Command, EntryId, Place};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};
use subsonic::{Client, Credentials};

use crate::artist::{self, Filter};
use crate::catalog::{self, Catalog, Sort};
use crate::config::{self, KBPS_CHOICES, REPLAY_GAIN_MODES};
use crate::covers::CoverCache;
use crate::keys_ui;
use crate::library_ui::{
    self, AlbumGridModel, AlbumPageState, ArtistPageState, DEFAULT_COLUMNS, PageStash, PageStatus,
};
use crate::now_playing_ui::{self, UpNextModel};
use crate::offline::{self, Offline, SyncTrigger};
use crate::perf;
use crate::playback_ui::{self, ContextMenuState, PlaybackUiState, QueueTrackModel};
use crate::playlists::{self, PlaylistDialog, PlaylistId};
use crate::playlists_ui::{self, PlaylistDialogState, PlaylistPageState, PlaylistTrackModel};
use crate::queue::{self, Dest, Menu, MenuSubmenu, Target};
use crate::settings::SyncPhase;
use crate::settings_ui;
use crate::state::{LoginForm, Popup, Shared, View, dirty};
use crate::timeline::Timeline;
use crate::{
    MainWindow, Theme, TimelineSegmentData, WindowActions, fmt_duration, go_back, navigate, queues,
};

thread_local! {
    static UI_CTRL: RefCell<Option<RcWeak<RefCell<Controller>>>> = const { RefCell::new(None) };
}

/// Posts a closure to run on the UI thread with mutable access to [`Controller`].
pub fn post_to_ui(f: impl FnOnce(&mut Controller) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let rc = UI_CTRL.with(|cell| cell.borrow().as_ref().and_then(RcWeak::upgrade));
        if let Some(ctrl) = rc
            && let Ok(mut guard) = ctrl.try_borrow_mut()
        {
            f(&mut guard);
        }
    });
}

pub struct Controller {
    pub shared: Arc<Shared>,
    pub covers: Arc<CoverCache>,
    pub window: Weak<MainWindow>,
    pub view: View,
    pub history: Vec<View>,
    pub queue_open: bool,
    pub help_open: bool,
    pub active_session_gen: Option<u64>,
    pub session_tasks: Vec<tokio::task::JoinHandle<()>>,
    pub mpris_art_id: Option<player::EntryId>,
    pub mpris_art_task: Option<tokio::task::JoinHandle<()>>,

    pub album_grid: Rc<AlbumGridModel>,
    pub artist_grid: Rc<AlbumGridModel>,
    pub queue_model: Rc<QueueTrackModel>,
    pub playlist_track_model: Rc<PlaylistTrackModel>,
    pub up_next_model: Rc<UpNextModel>,
    pub library_view_stale: bool,
    pub grid_columns: usize,
    pub remixers: Option<HashMap<String, String>>,
    pub view_req_seq: u64,
    pub album_page: Option<AlbumPageState>,
    pub artist_page: Option<ArtistPageState>,
    /// Album and artist pages navigated away from, for instant back.
    album_stash: PageStash<AlbumPageState>,
    artist_stash: PageStash<ArtistPageState>,
    pub playback_ui: PlaybackUiState,

    pub playlist_query: String,
    pub selected_playlist_key: Option<String>,
    pub playlist_page: Option<PlaylistPageState>,
    pub playlist_dialog: Option<PlaylistDialogState>,
    pub now_playing_open: bool,
    pub timeline_width_px: f32,
    pub last_timeline: Option<Timeline>,
    pub timeline_model: Option<Rc<VecModel<TimelineSegmentData>>>,
    pub timeline_cur_seg_idx: Option<usize>,
    pub confirm_remove_downloads: bool,
    pub cover_cache_bytes: Option<u64>,

    pub selected_album_id: Option<String>,
    pub np_selected_entry: Option<player::EntryId>,
    pub palette_open: bool,
    pub palette_query: String,
    pub palette_selected: usize,
    /// The commands the palette lists, as shown.
    pub palette_commands: Vec<crate::keys::Command>,
    pub g_pressed_at: Option<Instant>,
}

/// The tracks remixed by the artist loaded, in the order shown.
fn remix_tracks(client: &Client, loaded: &library_ui::ArtistLoaded) -> Vec<player::Track> {
    let remixes = &loaded.data.remixes;
    let files: HashMap<&str, &Option<String>> = remixes
        .iter()
        .map(|r| r.song.id.as_str())
        .zip(&loaded.remix_files)
        .collect();
    let (songs, files): (Vec<_>, Vec<_>) = artist::sort_remixed_tracks(remixes)
        .into_iter()
        .map(|r| {
            let file = files.get(r.song.id.as_str()).copied().cloned().flatten();
            (r.song.clone(), file)
        })
        .unzip();
    offline::tracks_from(client, &songs, &files)
}

impl Controller {
    pub fn init(app: &MainWindow, shared: Arc<Shared>) -> Rc<RefCell<Self>> {
        let covers = Arc::new(CoverCache::new());
        let album_grid = AlbumGridModel::new(Arc::clone(&shared), Arc::clone(&covers));
        app.set_album_rows(ModelRc::from(album_grid.clone()));
        let artist_grid = AlbumGridModel::new(Arc::clone(&shared), Arc::clone(&covers));
        app.set_artist_album_rows(ModelRc::from(artist_grid.clone()));
        let queue_model = QueueTrackModel::new(Arc::clone(&shared), Arc::clone(&covers));
        app.set_queue_tracks(ModelRc::from(queue_model.clone()));
        let playlist_track_model =
            PlaylistTrackModel::new(Arc::clone(&shared), Arc::clone(&covers));
        app.set_playlist_tracks(ModelRc::from(playlist_track_model.clone()));
        let up_next_model = UpNextModel::new(Arc::clone(&shared), Arc::clone(&covers));
        app.set_np_up_next(ModelRc::from(up_next_model.clone()));

        let ctrl = Rc::new(RefCell::new(Self {
            shared: Arc::clone(&shared),
            covers,
            window: app.as_weak(),
            view: View::Albums,
            history: Vec::new(),
            queue_open: false,
            help_open: false,
            active_session_gen: None,
            session_tasks: Vec::new(),
            mpris_art_id: None,
            mpris_art_task: None,
            album_grid,
            artist_grid,
            queue_model,
            playlist_track_model,
            up_next_model,
            library_view_stale: false,
            grid_columns: DEFAULT_COLUMNS,
            remixers: None,
            view_req_seq: 0,
            album_page: None,
            artist_page: None,
            album_stash: PageStash::new(),
            artist_stash: PageStash::new(),
            playback_ui: PlaybackUiState::default(),
            playlist_query: String::new(),
            selected_playlist_key: None,
            playlist_page: None,
            playlist_dialog: None,
            now_playing_open: false,
            timeline_width_px: 680.0,
            last_timeline: None,
            timeline_model: None,
            timeline_cur_seg_idx: None,
            confirm_remove_downloads: false,
            cover_cache_bytes: None,
            selected_album_id: None,
            np_selected_entry: None,
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            palette_commands: Vec::new(),
            g_pressed_at: None,
        }));

        UI_CTRL.with(|cell| {
            *cell.borrow_mut() = Some(Rc::downgrade(&ctrl));
        });

        Self::bind_window_actions(app, &shared);
        Self::bind_callbacks(app, &ctrl);
        Self::bind_cover_sizes(app, &ctrl);

        let weak_ctrl = Rc::downgrade(&ctrl);
        crate::state::set_ui_wake(move |bits| {
            if let Some(ctrl) = weak_ctrl.upgrade() {
                ctrl.borrow_mut().sync_dirty(bits);
            }
        });

        // Apply initial look, form, and sort options.
        {
            let mut c = ctrl.borrow_mut();
            c.apply_look();
            c.sync_sort_options();
            c.sync_dirty(dirty::ALL);
        }

        // Watch desktop look changes live.
        let look_shared = Arc::clone(&shared);
        crate::runtime::spawn(crate::look::Look::watch(move |look| {
            look_shared.set_look(look);
        }));

        // Restore remembered login from state + system keyring.
        let restore_shared = Arc::clone(&shared);
        crate::runtime::spawn(async move {
            match crate::account::restore().await {
                crate::account::Restored::Client(client) => {
                    restore_shared.set_session(Some(client));
                }
                crate::account::Restored::Partial { server, username } => {
                    restore_shared.set_form(LoginForm {
                        server,
                        username,
                        note: Some("Sign in again: your saved password isn't available.".into()),
                    });
                }
                crate::account::Restored::Nothing => {}
            }
            restore_shared.set_restoring(false);
        });

        ctrl
    }

    /// Keeps covers decoded at the size they're drawn (see `covers::Shown`):
    /// once a view's cover size or the window's scale crosses a step, the
    /// views showing covers sync again and ask for them at the new size.
    fn bind_cover_sizes(app: &MainWindow, ctrl: &Rc<RefCell<Self>>) {
        let weak = app.as_weak();
        let c = Rc::downgrade(ctrl);
        app.global::<crate::CoverSizes>().on_resized(move || {
            let Some(app) = weak.upgrade() else { return };
            let sizes = app.global::<crate::CoverSizes>();
            let changed = crate::covers::set_shown_sizes(crate::covers::ShownSizes {
                scale: app.window().scale_factor(),
                grid: sizes.get_grid(),
                album_page: sizes.get_album_page(),
                now_playing: sizes.get_now_playing(),
            });
            if !changed {
                return;
            }
            // After the Slint change that called this has settled, outside
            // any borrow of the controller.
            let c = c.clone();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                let Some(ctrl) = c.upgrade() else { return };
                let ctrl = ctrl.borrow();
                if !ctrl.now_playing_open {
                    ctrl.sync_current_library_view();
                }
                ctrl.shared.notify(dirty::COVERS);
            });
        });
    }

    fn bind_window_actions(app: &MainWindow, shared: &Arc<Shared>) {
        use slint::winit_030::{WinitWindowAccessor, winit::window::ResizeDirection as D};

        /// Wayland compositors consume the pointer release that ends an
        /// interactive move or resize, which would leave Slint's grab on the
        /// TouchArea that started it and swallow the next click. Clear it
        /// with a synthetic exit — but only once the current pointer event
        /// has finished dispatching: these callbacks run inside that
        /// dispatch, and Slint restores its mouse state (grab included) when
        /// it returns, undoing an exit sent from here directly.
        fn release_pointer_grab(app: &MainWindow) {
            let weak = app.as_weak();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(app) = weak.upgrade() {
                    app.window()
                        .dispatch_event(slint::platform::WindowEvent::PointerExited);
                }
            });
        }

        let actions = app.global::<WindowActions>();

        let weak = app.as_weak();
        actions.on_start_drag(move || {
            if let Some(app) = weak.upgrade() {
                app.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
                release_pointer_grab(&app);
            }
        });

        let weak = app.as_weak();
        actions.on_start_resize(move |dir| {
            let dir = match dir.as_str() {
                "n" => D::North,
                "s" => D::South,
                "e" => D::East,
                "w" => D::West,
                "ne" => D::NorthEast,
                "nw" => D::NorthWest,
                "se" => D::SouthEast,
                "sw" => D::SouthWest,
                _ => return,
            };
            if let Some(app) = weak.upgrade() {
                app.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(dir);
                });
                release_pointer_grab(&app);
            }
        });

        let weak = app.as_weak();
        actions.on_minimize(move || {
            if let Some(app) = weak.upgrade() {
                app.window().with_winit_window(|w| w.set_minimized(true));
            }
        });

        let weak = app.as_weak();
        actions.on_toggle_maximize(move || {
            if let Some(app) = weak.upgrade() {
                app.window().with_winit_window(|w| {
                    w.set_maximized(!w.is_maximized());
                });
            }
        });

        let weak = app.as_weak();
        let close_shared = Arc::clone(shared);
        actions.on_close_window(move || {
            crate::save_queues_before_close(&close_shared);
            if let Some(app) = weak.upgrade() {
                let _ = app.hide();
            }
        });

        let req_shared = Arc::clone(shared);
        app.window().on_close_requested(move || {
            crate::save_queues_before_close(&req_shared);
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn bind_callbacks(app: &MainWindow, ctrl: &Rc<RefCell<Self>>) {
        let c = Rc::clone(ctrl);
        app.on_login_submit(move || {
            c.borrow_mut().submit_login();
        });

        let c = Rc::clone(ctrl);
        app.on_sign_out(move || {
            let shared = Arc::clone(&c.borrow().shared);
            crate::runtime::spawn(async move {
                crate::sign_out(shared, None).await;
            });
        });

        let c = Rc::clone(ctrl);
        app.on_go_back(move || {
            let mut ctrl = c.borrow_mut();
            let c = &mut *ctrl;
            go_back(&mut c.history, &mut c.view);
            ctrl.on_view_changed();
        });

        let c = Rc::clone(ctrl);
        app.on_switch_tab(move |tab| {
            let mut ctrl = c.borrow_mut();
            let to = match tab.as_str() {
                "playlists" => View::Playlists,
                _ => View::Albums,
            };
            let c = &mut *ctrl;
            navigate(&mut c.history, &mut c.view, to);
            ctrl.on_view_changed();
        });

        let c = Rc::clone(ctrl);
        app.on_search_edited(move |q| {
            let mut ctrl = c.borrow_mut();
            match ctrl.view {
                View::Albums => {
                    ctrl.shared.update_library(|lib| lib.query = q.into());
                }
                View::Playlists => {
                    ctrl.playlist_query = q.into();
                    ctrl.sync_current_library_view();
                }
                _ => {}
            }
        });

        let c = Rc::clone(ctrl);
        app.on_sort_selected(move |idx| {
            let ctrl = c.borrow();
            if let Some(&by) = Sort::ALL.get(idx as usize) {
                ctrl.shared.update_library(|lib| lib.order.by = by);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_sort_dir(move || {
            c.borrow()
                .shared
                .update_library(|lib| lib.order.reversed = !lib.order.reversed);
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_favourites_only(move || {
            c.borrow()
                .shared
                .update_library(|lib| lib.favourites = !lib.favourites);
        });

        let c = Rc::clone(ctrl);
        app.on_refresh(move || {
            let shared = Arc::clone(&c.borrow().shared);
            if let Some(client) = shared.client() {
                crate::runtime::spawn(catalog::refresh(shared, client));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_stop_sync(move || {
            c.borrow().shared.stop_sync();
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_help(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.help_open = !ctrl.help_open;
            if let Some(app) = ctrl.window.upgrade() {
                keys_ui::sync_help_overlay(&app, &ctrl);
                if !ctrl.help_open {
                    app.invoke_focus_root();
                }
            }
        });

        let c = Rc::clone(ctrl);
        app.on_handle_key_pressed(move |text, shift, ctrl_key, alt, meta, repeat| {
            let mut ctrl = c.borrow_mut();
            let Some(app) = ctrl.window.upgrade() else {
                return false;
            };
            let mut stroke =
                keys_ui::key_event_to_stroke(text.as_str(), shift, ctrl_key, alt, meta, repeat);
            if app.get_search_has_focus() {
                stroke.editing = true;
                stroke.search = true;
            }
            if ctrl.playback_ui.context_menu.is_some() {
                stroke.overlay = true;
            }
            keys_ui::dispatch(&mut ctrl, stroke, &app)
        });

        let c = Rc::clone(ctrl);
        app.on_search_down(move || {
            let mut ctrl = c.borrow_mut();
            if let Some(app) = ctrl.window.upgrade() {
                app.invoke_focus_root();
                keys_ui::run_command(&mut ctrl, crate::keys::Command::Down);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_palette_dismiss(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.palette_open = false;
            ctrl.palette_query.clear();
            ctrl.palette_selected = 0;
            if let Some(app) = ctrl.window.upgrade() {
                keys_ui::sync_palette(&app, &mut ctrl);
                app.invoke_focus_root();
            }
        });

        let c = Rc::clone(ctrl);
        app.on_palette_query_edited(move |q| {
            let mut ctrl = c.borrow_mut();
            ctrl.palette_query = q.into();
            ctrl.palette_selected = 0;
            if let Some(app) = ctrl.window.upgrade() {
                keys_ui::sync_palette(&app, &mut ctrl);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_palette_move_selection(move |delta| {
            let mut ctrl = c.borrow_mut();
            let count = ctrl
                .window
                .upgrade()
                .map(|app| app.get_palette_items().row_count())
                .unwrap_or(0);
            if count > 0 {
                let next = (ctrl.palette_selected as isize + delta as isize)
                    .clamp(0, count as isize - 1) as usize;
                ctrl.palette_selected = next;
                if let Some(app) = ctrl.window.upgrade() {
                    app.set_palette_selected_index(next as i32);
                }
            }
        });

        let c = Rc::clone(ctrl);
        app.on_palette_run_item(move |idx| {
            if idx >= 0 {
                keys_ui::run_palette_index(&mut c.borrow_mut(), idx as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_queue(move || {
            let _scope = perf::Scope::start("on_toggle_queue");
            let mut ctrl = c.borrow_mut();
            ctrl.queue_open = !ctrl.queue_open;
            if !ctrl.queue_open {
                ctrl.playback_ui.selected_entry = None;
            }
            if let Some(app) = ctrl.window.upgrade() {
                app.set_queue_open(ctrl.queue_open);
                if ctrl.queue_open {
                    playback_ui::sync_queue_panel(
                        &app,
                        &ctrl.shared,
                        &ctrl.queue_model,
                        &ctrl.playback_ui,
                    );
                }
            }
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_settings(move || {
            let mut ctrl = c.borrow_mut();
            let c = &mut *ctrl;
            if c.view == View::Settings {
                go_back(&mut c.history, &mut c.view);
            } else {
                navigate(&mut c.history, &mut c.view, View::Settings);
            }
            ctrl.on_view_changed();
        });

        let c = Rc::clone(ctrl);
        app.on_close_popup(move || {
            c.borrow().shared.clear_popup();
        });

        let c = Rc::clone(ctrl);
        app.on_popup_play_next(move || {
            let shared = Arc::clone(&c.borrow().shared);
            shared.clear_popup();
            if let Some(player) = shared.player() {
                player.send(Command::Next);
            }
        });

        // ---- Phase 3: Library Views (Albums, Album, Artist) ----

        let c = Rc::clone(ctrl);
        app.on_grid_viewport_width_changed(move |w| {
            let mut ctrl = c.borrow_mut();
            let cols = library_ui::columns_for_width(w);
            if ctrl.grid_columns != cols {
                ctrl.grid_columns = cols;
                ctrl.sync_current_library_view();
            }
        });

        let c = Rc::clone(ctrl);
        app.on_retry_view(move || {
            c.borrow_mut().retry_active_view();
        });

        // A list answering the first arrow key with the row to start from.
        let c = Rc::clone(ctrl);
        let weak = app.as_weak();
        app.global::<crate::Steer>().on_place(move |row| {
            if let Some(app) = weak.upgrade() {
                keys_ui::place_cursor(&mut c.borrow_mut(), &app, row.max(0) as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_open_album(move |id| {
            let mut ctrl = c.borrow_mut();
            // The keys pick up from the album last opened in the grid.
            if matches!(ctrl.view, View::Albums) {
                ctrl.selected_album_id = Some(id.to_string());
            }
            ctrl.navigate_to(View::Album(id.into()));
        });

        let c = Rc::clone(ctrl);
        app.on_open_artist(move |id| {
            if !id.is_empty() {
                c.borrow_mut().navigate_to(View::Artist(id.into()));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_play_album(move |id| {
            let id: String = id.into();
            let ctrl = c.borrow();
            let name = ctrl.album_name_for(&id);
            library_ui::play_album_by_id(Arc::clone(&ctrl.shared), id, name, false, 0);
        });

        let c = Rc::clone(ctrl);
        app.on_enqueue_album(move |id| {
            let id: String = id.into();
            let ctrl = c.borrow();
            let shared = Arc::clone(&ctrl.shared);
            if let Some(client) = shared.client() {
                let name = ctrl.album_name_for(&id);
                queue::enqueue(shared, client, Target::Album { id, name });
            }
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_album_fav(move |id| {
            crate::favourites::toggle(&c.borrow().shared, StarKind::Album, id.into(), None);
        });

        let c = Rc::clone(ctrl);
        app.on_album_play(move || {
            c.borrow().play_loaded_album(0, Some(false));
        });

        let c = Rc::clone(ctrl);
        app.on_album_shuffle(move || {
            c.borrow().play_loaded_album(0, Some(true));
        });

        let c = Rc::clone(ctrl);
        app.on_album_enqueue(move || {
            c.borrow().enqueue_loaded_album();
        });

        let c = Rc::clone(ctrl);
        app.on_album_toggle_fav(move || {
            let ctrl = c.borrow();
            if let View::Album(id) = &ctrl.view {
                crate::favourites::toggle(&ctrl.shared, StarKind::Album, id.clone(), None);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_album_play_track(move |idx| {
            if idx >= 0 {
                c.borrow().play_loaded_album(idx as usize, None);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_album_enqueue_track(move |idx| {
            if idx >= 0 {
                c.borrow().enqueue_loaded_album_track(idx as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_track_fav(move |song_id, album_id| {
            let shared = Arc::clone(&c.borrow().shared);
            let aid: String = album_id.into();
            crate::favourites::toggle(
                &shared,
                StarKind::Song,
                song_id.into(),
                (!aid.is_empty()).then_some(aid),
            );
        });

        let c = Rc::clone(ctrl);
        app.on_artist_select_tab(move |key| {
            let mut ctrl = c.borrow_mut();
            if let (Some(page), Some(filter)) = (
                ctrl.artist_page.as_mut(),
                library_ui::key_to_filter(key.as_str()),
            ) {
                page.filter = Some(filter);
                page.selected_album = None;
                page.selected_remix = None;
                ctrl.sync_current_library_view();
            }
        });

        let c = Rc::clone(ctrl);
        app.on_artist_play(move || {
            c.borrow().play_loaded_artist(false);
        });

        let c = Rc::clone(ctrl);
        app.on_artist_shuffle(move || {
            c.borrow().play_loaded_artist(true);
        });

        let c = Rc::clone(ctrl);
        app.on_artist_toggle_fav(move || {
            let ctrl = c.borrow();
            if let View::Artist(id) = &ctrl.view {
                crate::favourites::toggle(&ctrl.shared, StarKind::Artist, id.clone(), None);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_artist_play_remix(move |orig_idx| {
            if orig_idx >= 0 {
                c.borrow().play_loaded_artist_remix(orig_idx as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_artist_enqueue_remix(move |orig_idx| {
            if orig_idx >= 0 {
                c.borrow().enqueue_loaded_artist_remix(orig_idx as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_album_context_menu(move |id, x, y| {
            c.borrow_mut().open_album_context_menu(id.into(), x, y);
        });

        let c = Rc::clone(ctrl);
        app.on_album_track_context_menu(move |idx, x, y| {
            if idx >= 0 {
                c.borrow_mut()
                    .open_album_track_context_menu(idx as usize, x, y);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_artist_remix_context_menu(move |idx, x, y| {
            if idx >= 0 {
                c.borrow_mut()
                    .open_artist_remix_context_menu(idx as usize, x, y);
            }
        });

        // ---- Phase 4: Player Bar, Queue Panel & Context Menu ----

        let c = Rc::clone(ctrl);
        app.on_player_open_now_playing(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.now_playing_open = !ctrl.now_playing_open;
            ctrl.sync_now_playing_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_player_toggle_fav(move || {
            let shared = Arc::clone(&c.borrow().shared);
            let song = shared.with_now_playing(|np| {
                np.track
                    .as_ref()
                    .map(|t| (t.song.id.clone(), t.song.album_id.clone()))
            });
            if let Some((sid, aid)) = song {
                crate::favourites::toggle(&shared, StarKind::Song, sid, aid);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_player_add_to_playlist(move |x, y, h| {
            c.borrow_mut().open_playing_playlist_picker(x, y, h);
        });

        let c = Rc::clone(ctrl);
        app.on_player_toggle_pause(move || {
            playback_ui::send_queue_command(&c.borrow().shared, Command::TogglePause);
        });

        let c = Rc::clone(ctrl);
        app.on_player_prev(move || {
            playback_ui::send_queue_command(&c.borrow().shared, Command::Previous);
        });

        let c = Rc::clone(ctrl);
        app.on_player_next(move || {
            playback_ui::send_queue_command(&c.borrow().shared, Command::Next);
        });

        let c = Rc::clone(ctrl);
        app.on_player_toggle_shuffle(move || {
            playback_ui::toggle_shuffle(&c.borrow().shared);
        });

        let c = Rc::clone(ctrl);
        app.on_player_cycle_repeat(move || {
            playback_ui::cycle_repeat(&c.borrow().shared);
        });

        let c = Rc::clone(ctrl);
        app.on_player_seek_preview(move |secs| {
            let mut ctrl = c.borrow_mut();
            let s = secs.max(0.0) as f64;
            ctrl.playback_ui.scrub_secs = Some(s);
            if let Some(app) = ctrl.window.upgrade() {
                app.set_player_elapsed_text(fmt_duration(s.round() as u32).into());
            }
        });

        let c = Rc::clone(ctrl);
        app.on_player_seek_commit(move |secs| {
            let mut ctrl = c.borrow_mut();
            let s = secs.max(0.0) as f64;
            ctrl.playback_ui.scrub_secs = None;
            let entry = ctrl.shared.with_now_playing(|np| np.queue.current_id());
            if let Some(eid) = entry {
                ctrl.playback_ui.pending_seek = Some((eid, s, Instant::now()));
                playback_ui::send_queue_command(
                    &ctrl.shared,
                    Command::SeekTo {
                        entry: eid,
                        position: Duration::from_secs_f64(s),
                    },
                );
            }
            if let Some(app) = ctrl.window.upgrade() {
                app.set_player_seek_secs(s as f32);
                app.set_player_elapsed_text(fmt_duration(s.round() as u32).into());
            }
        });

        let c = Rc::clone(ctrl);
        app.on_player_seek_scrolled(move |dy| {
            let delta_us = if dy > 0.0 { 5_000_000 } else { -5_000_000 };
            playback_ui::send_queue_command(&c.borrow().shared, Command::SeekRelative(delta_us));
        });

        let c = Rc::clone(ctrl);
        app.on_player_toggle_mute(move || {
            playback_ui::toggle_mute(&c.borrow().shared);
        });

        let c = Rc::clone(ctrl);
        app.on_player_volume_changed(move |v| {
            playback_ui::set_volume_level(&c.borrow().shared, v);
        });

        let c = Rc::clone(ctrl);
        app.on_player_volume_scrolled(move |dy| {
            let shared = Arc::clone(&c.borrow().shared);
            let cur = shared.volume().level;
            let step = if dy > 0.0 { 0.05 } else { -0.05 };
            playback_ui::set_volume_level(&shared, cur + step);
        });

        let c = Rc::clone(ctrl);
        app.on_queue_select_slot(move |id| {
            playback_ui::switch_queue_slot(&c.borrow().shared, id.as_str());
        });

        let c = Rc::clone(ctrl);
        app.on_queue_remove_slot(move |id| {
            playback_ui::remove_queue_slot(&c.borrow().shared, id.as_str());
        });

        let c = Rc::clone(ctrl);
        app.on_queue_clear_all(move || {
            playback_ui::clear_all_queues(&c.borrow().shared);
        });

        let c = Rc::clone(ctrl);
        app.on_queue_save_as_playlist(move || {
            let mut ctrl = c.borrow_mut();
            let song_ids: Vec<String> = ctrl.shared.with_now_playing(|np| {
                np.queue
                    .entries()
                    .iter()
                    .map(|e| e.track.song.id.clone())
                    .collect()
            });
            if song_ids.is_empty() {
                return;
            }
            let queue_name = ctrl.shared.with_queues(|q| q.active_slot().name.clone());
            let suggested_name = if queue_name == queues::DEFAULT_NAME {
                String::new()
            } else {
                queue_name
            };
            ctrl.playlist_dialog = Some(PlaylistDialogState {
                dialog: PlaylistDialog::Create {
                    song_ids,
                    suggested_name,
                    open_after: false,
                },
                busy: false,
            });
            ctrl.sync_playlist_dialog_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_queue_jump_entry(move |id| {
            playback_ui::jump_queue_entry(&c.borrow().shared, id.as_str());
        });

        let c = Rc::clone(ctrl);
        app.on_queue_move_entry(move |id, to| {
            playback_ui::move_queue_entry(&c.borrow().shared, id.as_str(), to);
        });

        let c = Rc::clone(ctrl);
        app.on_queue_remove_entry(move |id| {
            playback_ui::remove_queue_entry(&c.borrow().shared, id.as_str());
        });

        let c = Rc::clone(ctrl);
        app.on_queue_context_menu(move |id, x, y| {
            c.borrow_mut().open_queue_context_menu(id.as_str(), x, y);
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_dismiss(move || {
            c.borrow_mut().dismiss_context_menu();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_play_next(move || {
            let mut ctrl = c.borrow_mut();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take() {
                playback_ui::add_target_to_dest(
                    &ctrl.shared,
                    ctx.menu.target,
                    Dest::Played(Place::Next),
                );
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_add_to_queue(move || {
            let mut ctrl = c.borrow_mut();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take() {
                playback_ui::add_target_to_dest(
                    &ctrl.shared,
                    ctx.menu.target,
                    Dest::Played(Place::End),
                );
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_play_from_here(move || {
            let mut ctrl = c.borrow_mut();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take() {
                playback_ui::play_from_target(&ctrl.shared, &ctx.menu.target);
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_toggle_submenu(move |sub| {
            let mut ctrl = c.borrow_mut();
            if let Some(ctx) = ctrl.playback_ui.context_menu.as_mut() {
                let target_sub = match sub.as_str() {
                    "queues" => Some(MenuSubmenu::Queues),
                    "playlists" => Some(MenuSubmenu::Playlists),
                    _ => None,
                };
                ctx.menu.submenu = if ctx.menu.submenu == target_sub {
                    None
                } else {
                    target_sub
                };
                ctx.cursor = None;
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_add_to_parked_queue(move |id| {
            let mut ctrl = c.borrow_mut();
            if let Some(qid) = playback_ui::parse_queue_id(id.as_str())
                && let Some(ctx) = ctrl.playback_ui.context_menu.take()
            {
                playback_ui::add_target_to_dest(&ctrl.shared, ctx.menu.target, Dest::Queue(qid));
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_add_to_new_queue(move || {
            let mut ctrl = c.borrow_mut();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take() {
                playback_ui::add_target_to_dest(&ctrl.shared, ctx.menu.target, Dest::New);
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_add_to_playlist(move |pl_id| {
            let mut ctrl = c.borrow_mut();
            let pl_id: String = pl_id.into();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take() {
                let pl_name = ctrl
                    .shared
                    .playlists()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|p| p.id == pl_id)
                    .map(|p| p.name)
                    .unwrap_or_default();
                playback_ui::add_target_to_playlist(
                    Arc::clone(&ctrl.shared),
                    ctx.menu.target,
                    pl_id,
                    pl_name,
                );
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_new_playlist(move || {
            let mut ctrl = c.borrow_mut();
            let gen_id = ctrl.shared.generation();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take() {
                playback_ui::create_playlist_with_target(
                    Arc::clone(&ctrl.shared),
                    ctx.menu.target,
                    move |dlg| {
                        post_to_ui(move |ctrl| {
                            if ctrl.shared.generation() != gen_id {
                                return;
                            }
                            ctrl.playlist_dialog = Some(PlaylistDialogState {
                                dialog: dlg,
                                busy: false,
                            });
                            ctrl.sync_playlist_dialog_ui();
                        });
                    },
                );
            }
            ctrl.sync_context_menu_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_go_album(move || {
            let mut ctrl = c.borrow_mut();
            let album_id = ctrl
                .playback_ui
                .context_menu
                .take()
                .and_then(|c| c.album_id);
            ctrl.sync_context_menu_ui();
            if let Some(id) = album_id {
                ctrl.navigate_to(View::Album(id));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_go_artist(move || {
            let mut ctrl = c.borrow_mut();
            let artist_id = ctrl
                .playback_ui
                .context_menu
                .take()
                .and_then(|c| c.artist_id);
            ctrl.sync_context_menu_ui();
            if let Some(id) = artist_id {
                ctrl.navigate_to(View::Artist(id));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_context_menu_toggle_fav(move || {
            let mut ctrl = c.borrow_mut();
            if let Some(ctx) = ctrl.playback_ui.context_menu.take()
                && let Some((kind, id, album_id)) = ctx.fav
            {
                crate::favourites::toggle(&ctrl.shared, kind, id, album_id);
            }
            ctrl.sync_context_menu_ui();
        });

        // ---- Phase 5: Playlists, Now Playing Overlay & Settings ----

        let c = Rc::clone(ctrl);
        app.on_playlists_create(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.playlist_dialog = Some(PlaylistDialogState {
                dialog: PlaylistDialog::Create {
                    song_ids: Vec::new(),
                    suggested_name: String::new(),
                    open_after: true,
                },
                busy: false,
            });
            ctrl.sync_playlist_dialog_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_open_playlist(move |key| {
            if let Some(id) = PlaylistId::from_dom_key(key.as_str()) {
                c.borrow_mut().navigate_to(View::Playlist(id));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_play_playlist(move |key| {
            let ctrl = c.borrow();
            let name = ctrl.playlist_name_for_key(key.as_str());
            playlists_ui::play_playlist_by_key(
                Arc::clone(&ctrl.shared),
                key.as_str(),
                name,
                false,
                0,
            );
        });

        let c = Rc::clone(ctrl);
        app.on_enqueue_playlist(move |key| {
            let ctrl = c.borrow();
            if let (Some(id), Some(client)) =
                (PlaylistId::from_dom_key(key.as_str()), ctrl.shared.client())
            {
                let name = ctrl.playlist_name_for_key(key.as_str());
                queue::enqueue(
                    Arc::clone(&ctrl.shared),
                    client,
                    Target::Playlist { id, name },
                );
            }
        });

        let c = Rc::clone(ctrl);
        app.on_edit_playlist(move |id| {
            c.borrow_mut().open_edit_playlist_dialog(id.as_str());
        });

        let c = Rc::clone(ctrl);
        app.on_delete_playlist(move |id| {
            c.borrow_mut().open_delete_playlist_dialog(id.as_str());
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_context_menu(move |key, x, y| {
            c.borrow_mut()
                .open_playlist_context_menu(key.as_str(), x, y);
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_play(move || {
            c.borrow().play_loaded_playlist(0, Some(false));
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_shuffle(move || {
            c.borrow().play_loaded_playlist(0, Some(true));
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_enqueue(move || {
            c.borrow().enqueue_loaded_playlist();
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_edit_current(move || {
            let mut ctrl = c.borrow_mut();
            if let View::Playlist(PlaylistId::Server(id)) = ctrl.view.clone() {
                ctrl.open_edit_playlist_dialog(&id);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_delete_current(move || {
            let mut ctrl = c.borrow_mut();
            if let View::Playlist(PlaylistId::Server(id)) = ctrl.view.clone() {
                ctrl.open_delete_playlist_dialog(&id);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_play_track(move |idx| {
            if idx >= 0 {
                c.borrow().play_loaded_playlist(idx as usize, None);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_enqueue_track(move |idx| {
            if idx >= 0 {
                c.borrow().enqueue_loaded_playlist_track(idx as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_move_track_up(move |idx| {
            if idx > 0 {
                c.borrow_mut()
                    .move_loaded_playlist_track(idx as usize, idx as usize - 1);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_move_track_down(move |idx| {
            if idx >= 0 {
                c.borrow_mut()
                    .move_loaded_playlist_track(idx as usize, idx as usize + 1);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_remove_track(move |idx| {
            if idx >= 0 {
                c.borrow_mut().remove_loaded_playlist_track(idx as usize);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_track_context_menu(move |idx, x, y| {
            if idx >= 0 {
                c.borrow_mut()
                    .open_playlist_track_context_menu(idx as usize, x, y);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_dialog_dismiss(move || {
            let mut ctrl = c.borrow_mut();
            if ctrl.playlist_dialog.as_ref().is_some_and(|d| !d.busy) {
                ctrl.playlist_dialog = None;
                ctrl.sync_playlist_dialog_ui();
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_dialog_create(move |name| {
            let mut ctrl = c.borrow_mut();
            let shared = Arc::clone(&ctrl.shared);
            let Some(state) = ctrl.playlist_dialog.as_mut() else {
                return;
            };
            if state.busy {
                return;
            }
            if let PlaylistDialog::Create {
                song_ids,
                open_after,
                ..
            } = state.dialog.clone()
            {
                state.busy = true;
                ctrl.sync_playlist_dialog_ui();
                playlists_ui::submit_create_playlist(shared, name.into(), song_ids, open_after);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_dialog_edit(move |name, comment, public| {
            let mut ctrl = c.borrow_mut();
            let shared = Arc::clone(&ctrl.shared);
            let Some(state) = ctrl.playlist_dialog.as_mut() else {
                return;
            };
            if state.busy {
                return;
            }
            if let PlaylistDialog::Edit { id, .. } = state.dialog.clone() {
                state.busy = true;
                ctrl.sync_playlist_dialog_ui();
                playlists_ui::submit_edit_playlist(shared, id, name.into(), comment.into(), public);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_playlist_dialog_delete(move || {
            let mut ctrl = c.borrow_mut();
            let shared = Arc::clone(&ctrl.shared);
            let Some(state) = ctrl.playlist_dialog.as_mut() else {
                return;
            };
            if state.busy {
                return;
            }
            if let PlaylistDialog::Delete { id, name } = state.dialog.clone() {
                state.busy = true;
                ctrl.sync_playlist_dialog_ui();
                playlists_ui::submit_delete_playlist(shared, id, name);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_np_close(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.now_playing_open = false;
            ctrl.sync_now_playing_ui();
        });

        let c = Rc::clone(ctrl);
        app.on_np_timeline_width_changed(move |w| {
            let mut ctrl = c.borrow_mut();
            if (ctrl.timeline_width_px - w).abs() > 2.0 {
                ctrl.timeline_width_px = w;
                ctrl.sync_now_playing_ui();
            }
        });

        let c = Rc::clone(ctrl);
        app.on_np_timeline_seek_segment(move |idx, frac| {
            let ctrl = c.borrow();
            if let Some(tl) = &ctrl.last_timeline
                && let Some(seg) = tl.segments.get(idx as usize)
                && let Some((id, position)) = seg.seek_at(frac as f64)
            {
                playback_ui::send_queue_command(&ctrl.shared, Command::JumpTo { id, position });
            }
        });

        let c = Rc::clone(ctrl);
        app.on_np_timeline_seek_cap(move |is_left, frac| {
            let ctrl = c.borrow();
            if let Some(tl) = &ctrl.last_timeline {
                let cap = if is_left {
                    tl.left_cap.as_ref()
                } else {
                    tl.right_cap.as_ref()
                };
                if let Some(seg) = cap
                    && let Some((id, position)) = seg.seek_at(frac as f64)
                {
                    playback_ui::send_queue_command(&ctrl.shared, Command::JumpTo { id, position });
                }
            }
        });

        let c = Rc::clone(ctrl);
        app.on_settings_set_replay_gain_mode(move |idx| {
            let ctrl = c.borrow();
            if let Some(&mode) = REPLAY_GAIN_MODES.get(idx as usize) {
                let mut cfg = config::playback();
                cfg.replay_gain = mode;
                if let Err(e) = config::set_playback(cfg) {
                    ctrl.shared.show_popup(Popup {
                        title: "Couldn't save setting".into(),
                        detail: e.to_string(),
                        playback: false,
                    });
                } else if let Some(player) = ctrl.shared.player() {
                    player.send(Command::SetReplayGain(cfg.replay_gain_config()));
                }
                ctrl.sync_current_library_view();
            }
        });

        let c = Rc::clone(ctrl);
        app.on_settings_set_preamp_db(move |db, save| {
            let ctrl = c.borrow();
            let mut cfg = config::playback();
            cfg.replay_gain_preamp_db = db;
            if !save {
                config::preview_playback(cfg);
            } else if let Err(e) = config::set_playback(cfg) {
                ctrl.shared.show_popup(Popup {
                    title: "Couldn't save setting".into(),
                    detail: e.to_string(),
                    playback: false,
                });
            }
            if let Some(player) = ctrl.shared.player() {
                player.send(Command::SetReplayGain(cfg.replay_gain_config()));
            }
            if let Some(app) = ctrl.window.upgrade() {
                app.set_settings_preamp_label(settings_ui::format_preamp_db(db).into());
            }
        });

        let c = Rc::clone(ctrl);
        app.on_settings_set_prevent_clipping(move |on| {
            let ctrl = c.borrow();
            let mut cfg = config::playback();
            cfg.replay_gain_prevent_clipping = on;
            if let Err(e) = config::set_playback(cfg) {
                ctrl.shared.show_popup(Popup {
                    title: "Couldn't save setting".into(),
                    detail: e.to_string(),
                    playback: false,
                });
            } else if let Some(player) = ctrl.shared.player() {
                player.send(Command::SetReplayGain(cfg.replay_gain_config()));
            }
            ctrl.sync_current_library_view();
        });

        let c = Rc::clone(ctrl);
        app.on_settings_start_sync(move || {
            let ctrl = c.borrow();
            if let Some(client) = ctrl.shared.client() {
                let shared = Arc::clone(&ctrl.shared);
                crate::runtime::spawn(offline::run_sync(shared, client, SyncTrigger::Manual));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_settings_convert_downloads(move || {
            let ctrl = c.borrow();
            if let Some(client) = ctrl.shared.client() {
                let shared = Arc::clone(&ctrl.shared);
                crate::runtime::spawn(offline::run_sync(shared, client, SyncTrigger::Convert));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_settings_set_auto_sync(move |on| {
            let ctrl = c.borrow();
            let mut cfg = config::offline();
            cfg.auto_sync = on;
            if let Err(e) = config::set_offline(cfg) {
                ctrl.shared.show_popup(Popup {
                    title: "Couldn't save setting".into(),
                    detail: e.to_string(),
                    playback: false,
                });
            }
            ctrl.sync_current_library_view();
        });

        let c = Rc::clone(ctrl);
        app.on_settings_set_kbps(move |idx| {
            let ctrl = c.borrow();
            if let Some(&kbps) = KBPS_CHOICES.get(idx as usize) {
                let mut cfg = config::offline();
                if cfg.kbps == kbps {
                    return;
                }
                cfg.kbps = kbps;
                if let Err(e) = config::set_offline(cfg) {
                    ctrl.shared.show_popup(Popup {
                        title: "Couldn't save setting".into(),
                        detail: e.to_string(),
                        playback: false,
                    });
                }
                ctrl.sync_current_library_view();
                // What's left to download is measured at the chosen quality.
                offline::refresh_usage(Arc::clone(&ctrl.shared));
            }
        });

        let c = Rc::clone(ctrl);
        app.on_settings_request_remove_downloads(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.confirm_remove_downloads = true;
            ctrl.sync_current_library_view();
        });

        let c = Rc::clone(ctrl);
        app.on_settings_cancel_remove_downloads(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.confirm_remove_downloads = false;
            ctrl.sync_current_library_view();
        });

        let c = Rc::clone(ctrl);
        app.on_settings_confirm_remove_downloads_now(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.confirm_remove_downloads = false;
            let shared = Arc::clone(&ctrl.shared);
            let offline = shared.offline();
            let Some(store) = offline.0 else {
                return;
            };
            ctrl.sync_current_library_view();
            crate::runtime::spawn(async move {
                let res = tokio::task::spawn_blocking(move || store.remove_downloads()).await;
                match res {
                    Ok(Ok(())) => {
                        offline::refresh_saved(&shared).await;
                        shared.notify(dirty::PAGES);
                        offline::refresh_usage_now(&shared).await;
                        shared.show_toast("Downloads removed");
                    }
                    Ok(Err(e)) => shared.show_popup(Popup {
                        title: "Couldn't remove downloads".into(),
                        detail: e.to_string(),
                        playback: false,
                    }),
                    Err(e) => tracing::warn!("remove downloads: {e}"),
                }
            });
        });

        let c = Rc::clone(ctrl);
        app.on_settings_clear_cover_cache(move || {
            let ctrl = c.borrow();
            let shared = Arc::clone(&ctrl.shared);
            let covers = Arc::clone(&ctrl.covers);
            let gen_id = shared.generation();
            let offline = shared.offline();
            let Some(store) = offline.0 else {
                return;
            };
            crate::runtime::spawn(async move {
                let res = tokio::task::spawn_blocking(move || store.trim_cover_cache(0)).await;
                match res {
                    Ok(Ok(())) => {
                        covers.clear();
                        shared.notify(crate::state::dirty::COVERS);
                        shared.show_toast("Cover cache cleared");
                        post_to_ui(move |ctrl| {
                            if ctrl.shared.generation() == gen_id {
                                ctrl.cover_cache_bytes = Some(0);
                                ctrl.sync_current_library_view();
                            }
                        });
                    }
                    Ok(Err(e)) => shared.show_popup(Popup {
                        title: "Couldn't clear cover cache".into(),
                        detail: e.to_string(),
                        playback: false,
                    }),
                    Err(e) => tracing::warn!("clear cover cache: {e}"),
                }
            });
        });

        let c = Rc::clone(ctrl);
        app.on_settings_retry_favourites_sync(move || {
            let ctrl = c.borrow();
            if let Some(client) = ctrl.shared.client() {
                let shared = Arc::clone(&ctrl.shared);
                crate::runtime::spawn(async move {
                    crate::favourites::send(&shared, client).await;
                });
            }
        });
    }

    fn sync_sort_options(&self) {
        if let Some(app) = self.window.upgrade() {
            let items: Vec<SharedString> = Sort::ALL
                .iter()
                .map(|s| SharedString::from(s.label()))
                .collect();
            app.set_sort_options(ModelRc::new(VecModel::from(items)));
        }
    }

    fn apply_look(&self) {
        let Some(app) = self.window.upgrade() else {
            return;
        };
        let look = self.shared.look();
        let on = look.on_accent();
        let theme = app.global::<Theme>();
        theme.set_dark(look.dark);
        theme.set_reduced_motion(look.reduced_motion);
        theme.set_accent(Color::from_rgb_u8(
            look.accent[0],
            look.accent[1],
            look.accent[2],
        ));
        theme.set_on_accent(Color::from_rgb_u8(on[0], on[1], on[2]));
    }

    fn submit_login(&mut self) {
        let Some(app) = self.window.upgrade() else {
            return;
        };
        if app.get_login_busy() {
            return;
        }
        let server: String = app.get_login_server().into();
        let username: String = app.get_login_username().into();
        let password: String = app.get_login_password().into();

        app.set_login_busy(true);
        app.set_login_error(SharedString::new());

        let weak = self.window.clone();
        let shared = Arc::clone(&self.shared);

        let creds = Credentials {
            server,
            username,
            password,
        };
        crate::runtime::spawn(async move {
            let result = async {
                let client = Client::new(creds)?;
                client.ping().await?;
                Ok::<_, subsonic::Error>(client)
            }
            .await;

            match result {
                Ok(client) => {
                    let saved = client.clone();
                    let popup_shared = Arc::clone(&shared);
                    crate::runtime::spawn(async move {
                        if let Err(e) = crate::account::save(&saved).await {
                            popup_shared.show_popup(Popup {
                                title: "Couldn't save your login".into(),
                                detail: format!("You'll need to sign in again next time. ({e})"),
                                playback: false,
                            });
                        }
                    });
                    shared.set_session(Some(client));
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak.upgrade() {
                            app.set_login_busy(false);
                            app.set_login_password(SharedString::new());
                        }
                    });
                }
                Err(e) => {
                    let msg = e.describe();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak.upgrade() {
                            app.set_login_busy(false);
                            app.set_login_error(msg.into());
                        }
                    });
                }
            }
        });
    }

    pub fn sync_dirty(&mut self, bits: u32) {
        let _scope = perf::Scope::start_with("sync_dirty", || format!("bits=0x{bits:x}"));
        if bits & dirty::LOOK != 0 {
            self.apply_look();
        }
        if bits & dirty::SESSION != 0 {
            self.sync_session();
        }
        if bits & (dirty::CATALOG | dirty::SERVER | dirty::SYNC) != 0 {
            self.sync_toolbar();
        }
        if bits & dirty::PAGES != 0 && self.active_session_gen.is_some() {
            self.refresh_remixers();
            self.album_stash.clear();
            self.artist_stash.clear();
            self.reload_pages();
        }
        if bits & dirty::PLAYLISTS != 0 {
            self.reload_playlist_page();
        }
        if bits & dirty::FAVOURITES != 0
            && self.view != View::Playlist(PlaylistId::Favourites)
            && self
                .playlist_page
                .as_ref()
                .is_some_and(|p| p.id == PlaylistId::Favourites)
        {
            self.playlist_page = None;
        }
        let view_dirty = bits
            & (dirty::CATALOG
                | dirty::FAVOURITES
                | dirty::PLAYLISTS
                | dirty::SERVER
                | dirty::PLAYER
                | dirty::LOOK)
            != 0
            || (bits & dirty::SYNC != 0 && self.view == View::Settings);
        if view_dirty {
            if self.now_playing_open {
                self.library_view_stale = true;
            } else {
                self.sync_current_library_view();
            }
        } else if bits & dirty::COVERS != 0 && !self.now_playing_open {
            match &self.view {
                View::Albums => self.album_grid.notify_loaded_covers(),
                View::Playlist(_) => self.playlist_track_model.notify_loaded_covers(),
                View::Album(_) | View::Artist(_) | View::Playlists => {
                    self.sync_current_library_view()
                }
                View::Settings => {}
            }
        }
        if bits & dirty::POPUP != 0 {
            self.sync_popup();
        }
        if bits & dirty::TOAST != 0
            && let Some(app) = self.window.upgrade()
        {
            playback_ui::sync_toast(&app, &self.shared);
        }
        let player_full =
            bits & (dirty::PLAYER | dirty::FAVOURITES | dirty::COVERS | dirty::LOOK) != 0;
        let covers_only_player = bits & (dirty::PLAYER | dirty::FAVOURITES | dirty::LOOK) == 0
            && bits & dirty::COVERS != 0;
        if (player_full || bits & dirty::POSITION != 0)
            && let Some(app) = self.window.upgrade()
        {
            if player_full {
                playback_ui::sync_player_bar(
                    &app,
                    &self.shared,
                    &self.covers,
                    &mut self.playback_ui,
                );
                if self.queue_open {
                    if covers_only_player {
                        self.queue_model.notify_loaded_covers();
                    } else {
                        playback_ui::sync_queue_panel(
                            &app,
                            &self.shared,
                            &self.queue_model,
                            &self.playback_ui,
                        );
                    }
                }
                if self.now_playing_open {
                    if covers_only_player {
                        self.up_next_model.notify_loaded_covers();
                    }
                    self.sync_now_playing_ui();
                }
            } else {
                playback_ui::sync_player_position(&app, &self.shared, &mut self.playback_ui);
                if self.now_playing_open {
                    now_playing_ui::sync_now_playing_position(
                        &app,
                        &self.shared,
                        &self.playback_ui,
                        self.last_timeline.as_ref(),
                        self.timeline_model.as_ref(),
                        self.timeline_cur_seg_idx,
                    );
                }
            }
        }
        if bits & (dirty::FAVOURITES | dirty::PLAYLISTS | dirty::PLAYER) != 0
            && self.playback_ui.context_menu.is_some()
        {
            self.sync_context_menu_ui();
        }
        if bits & dirty::PLAYER != 0 {
            #[cfg(target_os = "linux")]
            crate::mpris::sync_cover_art(
                &self.shared,
                &mut self.mpris_art_id,
                &mut self.mpris_art_task,
            );
            if self.shared.popup().is_some() {
                self.sync_popup();
            }
        }
    }

    fn sync_session(&mut self) {
        let Some(app) = self.window.upgrade() else {
            return;
        };
        let restoring = self.shared.restoring();
        let client = self.shared.client();
        app.set_restoring(restoring);
        app.set_signed_in(client.is_some());

        #[cfg(target_os = "linux")]
        if let Some(mpris) = self.shared.mpris() {
            mpris.set_signed_in(client.is_some());
        }

        if let Some(client) = client {
            let gen_id = self.shared.generation();
            if self.active_session_gen != Some(gen_id) {
                self.start_session(client, gen_id);
            }
        } else {
            self.stop_session_tasks();
            self.active_session_gen = None;
            self.view = View::Albums;
            self.history.clear();
            self.album_page = None;
            self.artist_page = None;
            self.album_stash.clear();
            self.artist_stash.clear();
            self.playlist_page = None;
            self.playlist_dialog = None;
            self.playlist_query.clear();
            self.selected_playlist_key = None;
            self.selected_album_id = None;
            self.np_selected_entry = None;
            self.palette_open = false;
            self.palette_query.clear();
            self.palette_selected = 0;
            self.g_pressed_at = None;
            self.now_playing_open = false;
            self.last_timeline = None;
            self.timeline_model = None;
            self.timeline_cur_seg_idx = None;
            self.confirm_remove_downloads = false;
            self.cover_cache_bytes = None;
            self.remixers = None;
            self.playback_ui = PlaybackUiState::default();
            self.sync_context_menu_ui();
            self.sync_playlist_dialog_ui();
            self.sync_now_playing_ui();
            keys_ui::sync_help_overlay(&app, self);
            app.set_palette_open(false);
            self.covers.clear();
            let form = self.shared.form();
            app.set_login_server(form.server.into());
            app.set_login_username(form.username.into());
            app.set_login_password(std::env::var("NYTRA_PASS").unwrap_or_default().into());
            app.set_login_note(form.note.unwrap_or_default().into());
            app.set_login_error(SharedString::new());
            app.set_login_busy(false);
            if !restoring {
                app.invoke_focus_login();
            }
            self.sync_view_props();
        }
    }

    fn start_session(&mut self, client: Client, gen_id: u64) {
        self.stop_session_tasks();
        self.active_session_gen = Some(gen_id);
        self.view = View::Albums;
        self.history.clear();
        self.album_page = None;
        self.artist_page = None;
        self.album_stash.clear();
        self.artist_stash.clear();
        self.remixers = None;
        self.sync_view_props();
        if let Some(app) = self.window.upgrade() {
            app.set_albums_scroll_y(0.0);
            app.invoke_focus_root();
        }

        let offline = Offline::open(&client);
        self.shared.set_offline(offline.clone());
        self.shared.set_catalog(Catalog::Loading {
            done: 0,
            total: None,
            covers: None,
        });

        crate::favourites::start_session(Arc::clone(&self.shared), client.clone());
        self.session_tasks.push(crate::queue_store::start_session(
            Arc::clone(&self.shared),
            &client,
            &offline,
        ));
        self.session_tasks.push(crate::runtime::spawn({
            let shared = Arc::clone(&self.shared);
            async move {
                offline::refresh_saved(&shared).await;
            }
        }));
        self.session_tasks.push(crate::runtime::spawn({
            let shared = Arc::clone(&self.shared);
            let client = client.clone();
            async move {
                offline::watch_reconnect(shared, client).await;
            }
        }));
        self.session_tasks.push(crate::runtime::spawn({
            let shared = Arc::clone(&self.shared);
            let client = client.clone();
            async move {
                offline::auto_sync(shared, client).await;
            }
        }));
        self.session_tasks.push(crate::runtime::spawn({
            let shared = Arc::clone(&self.shared);
            let client = client.clone();
            async move {
                if let Some(cached) = offline::cached_playlists(&shared.offline()).await
                    && shared.generation() == gen_id
                {
                    shared.set_playlists(Some(cached));
                }
                if let Ok(list) =
                    offline::load_playlists(&client, &shared.offline(), Some(&shared)).await
                    && shared.generation() == gen_id
                {
                    shared.set_playlists(Some(list));
                }
            }
        }));
        self.session_tasks.push(crate::runtime::spawn({
            let shared = Arc::clone(&self.shared);
            async move {
                catalog::load(shared, client).await;
            }
        }));
        self.refresh_remixers();
    }

    fn stop_session_tasks(&mut self) {
        for task in self.session_tasks.drain(..) {
            task.abort();
        }
        if let Some(t) = self.mpris_art_task.take() {
            t.abort();
        }
        self.mpris_art_id = None;
    }

    pub(crate) fn navigate_to(&mut self, to: View) {
        let mut cur = self.view.clone();
        navigate(&mut self.history, &mut cur, to);
        self.view = cur;
        self.on_view_changed();
    }

    pub(crate) fn on_view_changed(&mut self) {
        self.ensure_active_view_loaded();
        self.sync_view_props();
        self.sync_toolbar();
        self.sync_current_library_view();
    }

    /// Loads the page shown again, as what it was loaded from changed, and
    /// forgets the others, to load when they're next opened.
    fn reload_pages(&mut self) {
        match self.view.clone() {
            View::Album(id) => self.start_album_load(id),
            _ => self.album_page = None,
        }
        match self.view.clone() {
            View::Artist(id) => self.start_artist_load(id),
            _ => self.artist_page = None,
        }
        self.reload_playlist_page();
    }

    fn reload_playlist_page(&mut self) {
        match self.view.clone() {
            View::Playlist(id) => self.start_playlist_load(id),
            _ => self.playlist_page = None,
        }
    }

    fn ensure_active_view_loaded(&mut self) {
        match &self.view {
            // A loaded page being replaced is stashed rather than dropped, so
            // that going back to it later needs no reload.
            View::Album(id) => {
                let need = self
                    .album_page
                    .as_ref()
                    .is_none_or(|p| &p.id != id || matches!(p.status, PageStatus::Failed));
                if need {
                    let id = id.clone();
                    if let Some(old) = self.album_page.take()
                        && matches!(old.status, PageStatus::Ready(_))
                    {
                        self.album_stash.put(old.id.clone(), old);
                    }
                    match self.album_stash.take(&id) {
                        Some(page) => self.album_page = Some(page),
                        None => self.start_album_load(id),
                    }
                }
            }
            View::Artist(id) => {
                let need = self
                    .artist_page
                    .as_ref()
                    .is_none_or(|p| &p.id != id || matches!(p.status, PageStatus::Failed));
                if need {
                    let id = id.clone();
                    if let Some(old) = self.artist_page.take()
                        && matches!(old.status, PageStatus::Ready(_))
                    {
                        self.artist_stash.put(old.id.clone(), old);
                    }
                    match self.artist_stash.take(&id) {
                        Some(page) => self.artist_page = Some(page),
                        None => self.start_artist_load(id),
                    }
                }
            }
            View::Playlists => {
                if self.shared.playlists().is_none() {
                    self.refresh_playlists_list();
                }
            }
            View::Playlist(id) => {
                let need = self
                    .playlist_page
                    .as_ref()
                    .is_none_or(|p| &p.id != id || matches!(p.status, PageStatus::Failed));
                if need {
                    self.start_playlist_load(id.clone());
                }
            }
            View::Settings => {
                offline::refresh_usage(Arc::clone(&self.shared));
                self.refresh_cover_cache_bytes();
            }
            View::Albums => {}
        }
    }

    fn retry_active_view(&mut self) {
        match self.view.clone() {
            View::Albums => {
                if let Some(client) = self.shared.client() {
                    let shared = Arc::clone(&self.shared);
                    crate::runtime::spawn(catalog::load(shared, client));
                }
            }
            View::Album(id) => self.start_album_load(id),
            View::Artist(id) => self.start_artist_load(id),
            View::Playlists => self.refresh_playlists_list(),
            View::Playlist(id) => self.start_playlist_load(id),
            View::Settings => {}
        }
    }

    fn start_album_load(&mut self, id: String) {
        let Some(client) = self.shared.client() else {
            return;
        };
        self.view_req_seq += 1;
        let seq = self.view_req_seq;
        let gen_id = self.shared.generation();
        // A page loaded again shows what it had, with its cursor, meanwhile.
        match self.album_page.as_mut() {
            Some(page) if page.id == id && matches!(page.status, PageStatus::Ready(_)) => {
                page.req_seq = seq;
            }
            _ => {
                self.album_page = Some(AlbumPageState {
                    id: id.clone(),
                    req_seq: seq,
                    status: PageStatus::Loading,
                    selected_track: None,
                });
            }
        }
        let shared = Arc::clone(&self.shared);
        crate::runtime::spawn(async move {
            let res = library_ui::fetch_album_page(shared, client, id.clone()).await;
            post_to_ui(move |ctrl| {
                if ctrl.shared.generation() != gen_id {
                    return;
                }
                let Some(page) = ctrl.album_page.as_mut() else {
                    return;
                };
                if page.id != id || page.req_seq != seq {
                    return;
                }
                match res {
                    Ok(loaded) => {
                        page.selected_track =
                            page.selected_track.filter(|&i| i < loaded.data.song.len());
                        page.status = PageStatus::Ready(loaded);
                    }
                    // Loading it again failed: what's shown is better than nothing.
                    Err(_) if matches!(page.status, PageStatus::Ready(_)) => {}
                    Err(_) => page.status = PageStatus::Failed,
                }
                ctrl.sync_current_library_view();
            });
        });
    }

    fn start_artist_load(&mut self, id: String) {
        let Some(client) = self.shared.client() else {
            return;
        };
        self.view_req_seq += 1;
        let seq = self.view_req_seq;
        let gen_id = self.shared.generation();
        // A page loaded again shows what it had, with its cursor, meanwhile.
        match self.artist_page.as_mut() {
            Some(page) if page.id == id && matches!(page.status, PageStatus::Ready(_)) => {
                page.req_seq = seq;
            }
            _ => {
                self.artist_page = Some(ArtistPageState {
                    id: id.clone(),
                    req_seq: seq,
                    status: PageStatus::Loading,
                    filter: None,
                    selected_album: None,
                    selected_remix: None,
                });
            }
        }
        let shared = Arc::clone(&self.shared);
        crate::runtime::spawn(async move {
            let res = library_ui::fetch_artist_page(shared, client, id.clone()).await;
            post_to_ui(move |ctrl| {
                if ctrl.shared.generation() != gen_id {
                    return;
                }
                let Some(page) = ctrl.artist_page.as_mut() else {
                    return;
                };
                if page.id != id || page.req_seq != seq {
                    return;
                }
                match res {
                    Ok(loaded) => {
                        page.selected_remix = page
                            .selected_remix
                            .filter(|&i| i < loaded.data.remixes.len());
                        page.status = PageStatus::Ready(loaded);
                    }
                    // Loading it again failed: what's shown is better than nothing.
                    Err(_) if matches!(page.status, PageStatus::Ready(_)) => {}
                    Err(_) => page.status = PageStatus::Failed,
                }
                ctrl.sync_current_library_view();
            });
        });
    }

    fn refresh_remixers(&mut self) {
        let Some(gen_id) = self.active_session_gen else {
            return;
        };
        let offline = self.shared.offline();
        crate::runtime::spawn(async move {
            let map = library_ui::fetch_album_remixers(offline).await;
            post_to_ui(move |ctrl| {
                if ctrl.shared.generation() != gen_id {
                    return;
                }
                ctrl.remixers = Some(map);
                if ctrl.view == View::Albums {
                    ctrl.sync_current_library_view();
                }
            });
        });
    }

    pub(crate) fn sync_current_library_view(&self) {
        let _scope = perf::Scope::start("sync_current_library_view");
        let Some(app) = self.window.upgrade() else {
            return;
        };
        if self.shared.client().is_none() || self.shared.restoring() {
            return;
        }
        match &self.view {
            View::Albums => library_ui::sync_albums_view(
                &app,
                &self.shared,
                &self.album_grid,
                self.grid_columns,
                self.remixers.as_ref(),
                self.selected_album_id.as_deref(),
            ),
            View::Album(id) => {
                if let Some(page) = self.album_page.as_ref().filter(|p| &p.id == id) {
                    library_ui::sync_album_view(&app, &self.shared, &self.covers, page);
                }
            }
            View::Artist(id) => {
                if let Some(page) = self.artist_page.as_ref().filter(|p| &p.id == id) {
                    library_ui::sync_artist_view(
                        &app,
                        &self.shared,
                        &self.covers,
                        &self.artist_grid,
                        page,
                        self.grid_columns,
                    );
                }
            }
            View::Playlists => playlists_ui::sync_playlists_view(
                &app,
                &self.shared,
                &self.covers,
                &self.playlist_query,
                self.selected_playlist_key.as_deref(),
            ),
            View::Playlist(id) => {
                if let Some(page) = self.playlist_page.as_ref().filter(|p| &p.id == id) {
                    playlists_ui::sync_playlist_detail_view(
                        &app,
                        &self.shared,
                        &self.covers,
                        &self.playlist_track_model,
                        page,
                    );
                }
            }
            View::Settings => settings_ui::sync_settings_view(
                &app,
                &self.shared,
                self.confirm_remove_downloads,
                self.cover_cache_bytes,
            ),
        }
    }

    pub(crate) fn album_name_for(&self, id: &str) -> String {
        if let Catalog::Ready(albums) = self.shared.catalog()
            && let Some(a) = albums.iter().find(|a| a.id == id)
        {
            return a.name.clone();
        }
        String::new()
    }

    pub(crate) fn play_loaded_album(&self, start: usize, shuffle: Option<bool>) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.album_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let tracks = offline::tracks_from(&client, &loaded.data.song, &loaded.files);
        let id = &loaded.data.album.id;
        queues::play(
            &self.shared,
            tracks,
            start,
            shuffle,
            &loaded.data.album.name,
            Some(format!("album:{id}")),
        );
    }

    fn enqueue_loaded_album(&self) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.album_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let tracks = offline::tracks_from(&client, &loaded.data.song, &loaded.files);
        queue::enqueue(
            Arc::clone(&self.shared),
            client,
            Target::Tracks {
                tracks,
                name: loaded.data.album.name.clone(),
                from: None,
            },
        );
    }

    fn enqueue_loaded_album_track(&self, idx: usize) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.album_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let Some(song) = loaded.data.song.get(idx) else {
            return;
        };
        let file = loaded.files.get(idx).cloned().unwrap_or(None);
        let tracks = offline::tracks_from(&client, std::slice::from_ref(song), &[file]);
        queue::enqueue(
            Arc::clone(&self.shared),
            client,
            Target::Tracks {
                tracks,
                name: song.title.clone(),
                from: None,
            },
        );
    }

    pub(crate) fn play_loaded_artist(&self, shuffle: bool) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.artist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let data = &loaded.data;
        let sections = artist::sections(&data.artist.album);
        let tabs = artist::tabs(&sections, data.remixes.len(), data.appears_on.len());
        let active = library_ui::active_artist_filter(page.filter, &tabs);

        let info = &data.artist.artist;
        match active {
            Some(Filter::Remixed) => {
                queues::play(
                    &self.shared,
                    remix_tracks(&client, loaded),
                    0,
                    Some(shuffle),
                    &info.name,
                    Some(format!("artist:{}", info.id)),
                );
            }
            Some(_) => {
                let ids: Vec<String> = library_ui::artist_grid_albums(data, active)
                    .into_iter()
                    .map(|a| a.id.clone())
                    .collect();
                library_ui::play_artist_releases(
                    Arc::clone(&self.shared),
                    info.name.clone(),
                    info.id.clone(),
                    ids,
                    shuffle,
                );
            }
            None => {}
        }
    }

    pub(crate) fn play_loaded_artist_remix(&self, orig_idx: usize) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.artist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let Some(target) = loaded.data.remixes.get(orig_idx) else {
            return;
        };
        let sorted = artist::sort_remixed_tracks(&loaded.data.remixes);
        let start = sorted
            .iter()
            .position(|r| r.song.id == target.song.id)
            .unwrap_or(0);
        let tracks = remix_tracks(&client, loaded);
        let info = &loaded.data.artist.artist;
        queues::play(
            &self.shared,
            tracks,
            start,
            None,
            &info.name,
            Some(format!("artist:{}", info.id)),
        );
    }

    /// The remix shown at `row`, as its index in what was loaded.
    pub(crate) fn remix_at_row(&self, row: usize) -> Option<usize> {
        let PageStatus::Ready(loaded) = &self.artist_page.as_ref()?.status else {
            return None;
        };
        let remixes = &loaded.data.remixes;
        let id = &artist::sort_remixed_tracks(remixes).get(row)?.song.id;
        remixes.iter().position(|r| r.song.id == *id)
    }

    pub(crate) fn remix_target(&self, orig_idx: usize) -> Option<Target> {
        let client = self.shared.client()?;
        let PageStatus::Ready(loaded) = &self.artist_page.as_ref()?.status else {
            return None;
        };
        let song = &loaded.data.remixes.get(orig_idx)?.song;
        let file = loaded.remix_files.get(orig_idx).cloned().flatten();
        Some(Target::Tracks {
            tracks: offline::tracks_from(&client, std::slice::from_ref(song), &[file]),
            name: song.title.clone(),
            from: None,
        })
    }

    fn enqueue_loaded_artist_remix(&self, orig_idx: usize) {
        if let (Some(client), Some(target)) = (self.shared.client(), self.remix_target(orig_idx)) {
            queue::enqueue(Arc::clone(&self.shared), client, target);
        }
    }

    pub(crate) fn open_album_context_menu(&mut self, id: String, x: f32, y: f32) {
        if id.is_empty() {
            return;
        }
        let mut name = self.album_name_for(&id);
        let mut artist_id = None;
        if let Catalog::Ready(albums) = self.shared.catalog()
            && let Some(a) = albums.iter().find(|a| a.id == id)
        {
            name = a.name.clone();
            artist_id = a
                .artist_id
                .clone()
                .or_else(|| a.artists.first().map(|ar| ar.id.clone()));
        }
        if name.is_empty()
            && let Some(page) = self.album_page.as_ref()
            && let PageStatus::Ready(loaded) = &page.status
            && loaded.data.album.id == id
        {
            let a = &loaded.data.album;
            name = a.name.clone();
            artist_id = a
                .artist_id
                .clone()
                .or_else(|| a.artists.first().map(|ar| ar.id.clone()));
        }
        let go_album = if self.view == View::Album(id.clone()) {
            None
        } else {
            Some(id.clone())
        };
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target: Target::Album {
                    id: id.clone(),
                    name,
                },
                submenu: None,
            },
            album_id: go_album,
            artist_id,
            fav: Some((StarKind::Album, id, None)),
            picker: None,
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    pub(crate) fn open_album_track_context_menu(&mut self, idx: usize, x: f32, y: f32) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.album_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let Some(song) = loaded.data.song.get(idx) else {
            return;
        };
        let file = loaded.files.get(idx).cloned().unwrap_or(None);
        let tracks = offline::tracks_from(&client, std::slice::from_ref(song), &[file]);
        let aid = loaded.data.album.id.clone();
        let artist_id = song
            .artist_id
            .clone()
            .or_else(|| song.artists.first().map(|a| a.id.clone()))
            .or_else(|| loaded.data.album.artist_id.clone());
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target: Target::Tracks {
                    tracks,
                    name: song.title.clone(),
                    from: Some(playback_ui::target_play_from_album_idx(&aid, idx)),
                },
                submenu: None,
            },
            album_id: None,
            artist_id,
            fav: Some((StarKind::Song, song.id.clone(), Some(aid))),
            picker: None,
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    pub(crate) fn open_artist_remix_context_menu(&mut self, orig_idx: usize, x: f32, y: f32) {
        let Some(target) = self.remix_target(orig_idx) else {
            return;
        };
        let Some(page) = self.artist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let Some(item) = loaded.data.remixes.get(orig_idx) else {
            return;
        };
        let artist_id = item
            .song
            .artist_id
            .clone()
            .or_else(|| item.song.artists.first().map(|a| a.id.clone()));
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target,
                submenu: None,
            },
            album_id: Some(item.album.id.clone()),
            artist_id,
            fav: Some((
                StarKind::Song,
                item.song.id.clone(),
                Some(item.album.id.clone()),
            )),
            picker: None,
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    pub(crate) fn open_queue_context_menu(&mut self, entry_id_str: &str, x: f32, y: f32) {
        let Ok(eid) = entry_id_str.parse::<EntryId>() else {
            return;
        };
        let found = self.shared.with_now_playing(|np| {
            np.queue
                .entries()
                .iter()
                .find(|e| e.id == eid)
                .map(|e| (*e.track).clone())
        });
        let Some(track) = found else {
            return;
        };
        let song = &track.song;
        let album_id = song.album_id.clone();
        let artist_id = song
            .artist_id
            .clone()
            .or_else(|| song.artists.first().map(|a| a.id.clone()));
        let sid = song.id.clone();
        let sname = song.title.clone();
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target: Target::Tracks {
                    tracks: vec![track],
                    name: sname,
                    from: None,
                },
                submenu: None,
            },
            album_id: album_id.clone(),
            artist_id,
            fav: Some((StarKind::Song, sid, album_id)),
            picker: None,
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    /// Opens the playlist picker alone for the playing song, hung from the
    /// button whose top centre is at `x`, `y` and which is `h` tall.
    pub(crate) fn open_playing_playlist_picker(&mut self, x: f32, y: f32, h: f32) {
        let Some(track) = self.shared.with_now_playing(|np| np.track.clone()) else {
            return;
        };
        let name = track.song.title.clone();
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target: Target::Tracks {
                    tracks: vec![track],
                    name,
                    from: None,
                },
                submenu: Some(MenuSubmenu::Playlists),
            },
            album_id: None,
            artist_id: None,
            fav: None,
            picker: Some(h),
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    pub(crate) fn dismiss_context_menu(&mut self) {
        if self.playback_ui.context_menu.take().is_some() {
            self.sync_context_menu_ui();
        }
    }

    pub(crate) fn sync_context_menu_ui(&self) {
        if let Some(app) = self.window.upgrade() {
            playback_ui::sync_context_menu(
                &app,
                &self.shared,
                self.playback_ui.context_menu.as_ref(),
            );
        }
    }

    pub(crate) fn sync_playlist_dialog_ui(&self) {
        if let Some(app) = self.window.upgrade() {
            playlists_ui::sync_playlist_dialog(&app, self.playlist_dialog.as_ref());
        }
    }

    pub(crate) fn sync_now_playing_ui(&mut self) {
        if let Some(app) = self.window.upgrade() {
            app.set_np_open(self.now_playing_open);
            let res = now_playing_ui::sync_now_playing_overlay(
                &app,
                &self.shared,
                &self.covers,
                &self.up_next_model,
                &self.playback_ui,
                self.np_selected_entry,
                self.timeline_width_px,
                self.now_playing_open,
            );
            self.last_timeline = res.timeline;
            self.timeline_model = res.timeline_model;
            self.timeline_cur_seg_idx = res.current_seg_idx;
        }
        if !self.now_playing_open && self.library_view_stale {
            self.library_view_stale = false;
            self.sync_current_library_view();
        }
    }

    fn refresh_playlists_list(&self) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let gen_id = shared.generation();
        crate::runtime::spawn(async move {
            if let Ok(list) =
                offline::load_playlists(&client, &shared.offline(), Some(&shared)).await
                && shared.generation() == gen_id
            {
                shared.set_playlists(Some(list));
            }
        });
    }

    fn refresh_cover_cache_bytes(&self) {
        let offline = self.shared.offline();
        let Some(store) = offline.0 else {
            return;
        };
        let gen_id = self.shared.generation();
        crate::runtime::spawn(async move {
            if let Ok(bytes) = tokio::task::spawn_blocking(move || store.cover_cache_bytes()).await
            {
                post_to_ui(move |ctrl| {
                    if ctrl.shared.generation() == gen_id {
                        ctrl.cover_cache_bytes = Some(bytes);
                        if ctrl.view == View::Settings {
                            ctrl.sync_current_library_view();
                        }
                    }
                });
            }
        });
    }

    fn start_playlist_load(&mut self, id: PlaylistId) {
        let Some(client) = self.shared.client() else {
            return;
        };
        self.view_req_seq += 1;
        let seq = self.view_req_seq;
        let gen_id = self.shared.generation();
        // A page loaded again shows what it had, with its cursor, meanwhile.
        match self.playlist_page.as_mut() {
            Some(page) if page.id == id && matches!(page.status, PageStatus::Ready(_)) => {
                page.req_seq = seq;
            }
            _ => {
                self.playlist_page = Some(PlaylistPageState {
                    id: id.clone(),
                    req_seq: seq,
                    status: PageStatus::Loading,
                    selected_track: None,
                });
            }
        }
        let shared = Arc::clone(&self.shared);
        crate::runtime::spawn(async move {
            let res = playlists_ui::fetch_playlist_page(shared, client, id.clone()).await;
            post_to_ui(move |ctrl| {
                if ctrl.shared.generation() != gen_id {
                    return;
                }
                let Some(page) = ctrl.playlist_page.as_mut() else {
                    return;
                };
                if page.id != id || page.req_seq != seq {
                    return;
                }
                match res {
                    Ok(loaded) => {
                        // Removing the last track leaves the cursor on the one before.
                        page.selected_track = match (page.selected_track, loaded.data.entry.len()) {
                            (Some(i), len) if len > 0 => Some(i.min(len - 1)),
                            _ => None,
                        };
                        page.status = PageStatus::Ready(loaded);
                    }
                    // Loading it again failed: what's shown is better than nothing.
                    Err(_) if matches!(page.status, PageStatus::Ready(_)) => {}
                    Err(_) => page.status = PageStatus::Failed,
                }
                ctrl.sync_current_library_view();
            });
        });
    }

    pub(crate) fn playlist_name_for_key(&self, key: &str) -> String {
        match PlaylistId::from_dom_key(key) {
            Some(PlaylistId::Favourites) => "Favourites".into(),
            Some(PlaylistId::Server(id)) => self
                .shared
                .playlists()
                .unwrap_or_default()
                .into_iter()
                .find(|p| p.id == id)
                .map(|p| p.name)
                .unwrap_or_default(),
            None => String::new(),
        }
    }

    fn open_edit_playlist_dialog(&mut self, id: &str) {
        let Some(pl) = self
            .shared
            .playlists()
            .unwrap_or_default()
            .into_iter()
            .find(|p| p.id == id)
        else {
            return;
        };
        self.playlist_dialog = Some(PlaylistDialogState {
            dialog: PlaylistDialog::Edit {
                id: pl.id,
                name: pl.name,
                comment: pl.comment.unwrap_or_default(),
                public: pl.public,
            },
            busy: false,
        });
        self.sync_playlist_dialog_ui();
    }

    fn open_delete_playlist_dialog(&mut self, id: &str) {
        let Some(pl) = self
            .shared
            .playlists()
            .unwrap_or_default()
            .into_iter()
            .find(|p| p.id == id)
        else {
            return;
        };
        self.playlist_dialog = Some(PlaylistDialogState {
            dialog: PlaylistDialog::Delete {
                id: pl.id,
                name: pl.name,
            },
            busy: false,
        });
        self.sync_playlist_dialog_ui();
    }

    pub(crate) fn open_playlist_context_menu(&mut self, key: &str, x: f32, y: f32) {
        let Some(id) = PlaylistId::from_dom_key(key) else {
            return;
        };
        let name = self.playlist_name_for_key(key);
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target: Target::Playlist { id, name },
                submenu: None,
            },
            album_id: None,
            artist_id: None,
            fav: None,
            picker: None,
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    pub(crate) fn play_loaded_playlist(&self, start: usize, shuffle: Option<bool>) {
        let Some(page) = self.playlist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        queues::play(
            &self.shared,
            loaded.tracks.clone(),
            start,
            shuffle,
            &loaded.data.playlist.name,
            Some(page.id.queue_source()),
        );
    }

    fn enqueue_loaded_playlist(&self) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.playlist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        queue::enqueue(
            Arc::clone(&self.shared),
            client,
            Target::Tracks {
                tracks: loaded.tracks.clone(),
                name: loaded.data.playlist.name.clone(),
                from: None,
            },
        );
    }

    fn enqueue_loaded_playlist_track(&self, idx: usize) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.playlist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let Some(song) = loaded.data.entry.get(idx) else {
            return;
        };
        queue::enqueue(
            Arc::clone(&self.shared),
            client,
            playlists::track_target(&loaded.tracks, idx, song, &page.id),
        );
    }

    /// Returns whether the track moved.
    pub(crate) fn move_loaded_playlist_track(&mut self, from: usize, to: usize) -> bool {
        let Some(client) = self.shared.client() else {
            return false;
        };
        let Some(page) = self.playlist_page.as_mut() else {
            return false;
        };
        let PlaylistId::Server(pid) = page.id.clone() else {
            return false;
        };
        let PageStatus::Ready(loaded) = &mut page.status else {
            return false;
        };
        if !playlists::move_entry(&mut loaded.data.entry, from, to) {
            return false;
        }
        playlists::move_entry(&mut loaded.files, from, to);
        playlists::move_entry(&mut loaded.tracks, from, to);
        // A load underway has the list from before this change.
        self.view_req_seq += 1;
        page.req_seq = self.view_req_seq;
        let song_ids: Vec<String> = loaded.data.entry.iter().map(|s| s.id.clone()).collect();
        self.sync_current_library_view();
        let shared = Arc::clone(&self.shared);
        crate::runtime::spawn_local(move || async move {
            playlists::reorder_playlist_songs(shared, client, pid, song_ids).await;
        });
        true
    }

    pub(crate) fn remove_loaded_playlist_track(&mut self, idx: usize) {
        let Some(client) = self.shared.client() else {
            return;
        };
        let Some(page) = self.playlist_page.as_mut() else {
            return;
        };
        let PlaylistId::Server(pid) = page.id.clone() else {
            return;
        };
        let PageStatus::Ready(loaded) = &mut page.status else {
            return;
        };
        if idx >= loaded.data.entry.len() {
            return;
        }
        loaded.data.entry.remove(idx);
        if idx < loaded.files.len() {
            loaded.files.remove(idx);
        }
        if idx < loaded.tracks.len() {
            loaded.tracks.remove(idx);
        }
        let last = loaded.data.entry.len().checked_sub(1);
        page.selected_track = page
            .selected_track
            .and_then(|i| last.map(|last| i.min(last)));
        // A load underway has the list from before this change.
        self.view_req_seq += 1;
        page.req_seq = self.view_req_seq;
        self.sync_current_library_view();
        let shared = Arc::clone(&self.shared);
        crate::runtime::spawn_local(move || async move {
            playlists::remove_playlist_song(shared, client, pid, idx).await;
        });
    }

    pub(crate) fn open_playlist_track_context_menu(&mut self, idx: usize, x: f32, y: f32) {
        let Some(page) = self.playlist_page.as_ref() else {
            return;
        };
        let PageStatus::Ready(loaded) = &page.status else {
            return;
        };
        let Some(song) = loaded.data.entry.get(idx) else {
            return;
        };
        let artist_id = song
            .artist_id
            .clone()
            .or_else(|| song.artists.first().map(|a| a.id.clone()));
        let album_id = song.album_id.clone();
        self.playback_ui.context_menu = Some(ContextMenuState {
            menu: Menu {
                x: x as f64,
                y: y as f64,
                target: playlists::track_target(&loaded.tracks, idx, song, &page.id),
                submenu: None,
            },
            album_id: album_id.clone(),
            artist_id,
            fav: Some((StarKind::Song, song.id.clone(), album_id)),
            picker: None,
            cursor: None,
        });
        self.sync_context_menu_ui();
    }

    fn sync_view_props(&self) {
        let Some(app) = self.window.upgrade() else {
            return;
        };
        let name = match &self.view {
            View::Albums => "albums",
            View::Playlists => "playlists",
            View::Album(_) => "album",
            View::Playlist(_) => "playlist",
            View::Artist(_) => "artist",
            View::Settings => "settings",
        };
        app.set_active_view(name.into());
    }

    fn sync_toolbar(&self) {
        let Some(app) = self.window.upgrade() else {
            return;
        };
        let lib = self.shared.library();
        let sort_idx = Sort::ALL
            .iter()
            .position(|&s| s == lib.order.by)
            .unwrap_or(0) as i32;
        if app.get_search_query().as_str() != lib.query && self.view == View::Albums {
            app.set_search_query(lib.query.into());
        } else if app.get_search_query().as_str() != self.playlist_query
            && self.view == View::Playlists
        {
            app.set_search_query(self.playlist_query.clone().into());
        }
        app.set_sort_index(sort_idx);
        app.set_sort_reversed(lib.order.reversed);
        app.set_favourites_only(lib.favourites);

        let unreachable = self.shared.unreachable();
        let refreshing = self.shared.refreshing();
        let sync_state = self.shared.sync_state();
        let step = self.shared.metadata_step();
        let loading = matches!(self.shared.catalog(), Catalog::Loading { .. });
        let can_refresh = !loading && !refreshing && !sync_state.running();

        app.set_server_unreachable(unreachable);
        app.set_can_refresh(can_refresh);

        if let Some(phase) = SyncPhase::of(&sync_state, refreshing, step) {
            let failed = matches!(phase, SyncPhase::Failed(_));
            let active = !failed;
            app.set_sync_active(active);
            app.set_sync_failed(failed);
            app.set_sync_label(phase.label().into());
            app.set_sync_progress(phase.progress().map_or(-1.0, |p| p as f32));
        } else {
            app.set_sync_active(false);
            app.set_sync_failed(false);
            app.set_sync_label(SharedString::new());
            app.set_sync_progress(-1.0);
        }
    }

    fn sync_popup(&self) {
        let Some(app) = self.window.upgrade() else {
            return;
        };
        if let Some(popup) = self.shared.popup() {
            let has_next = self.shared.with_now_playing(|np| np.has_next());
            app.set_popup_visible(true);
            app.set_popup_title(popup.title.into());
            app.set_popup_detail(popup.detail.into());
            app.set_popup_playback(popup.playback && has_next);
        } else {
            app.set_popup_visible(false);
        }
    }
}
