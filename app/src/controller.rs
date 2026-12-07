//! UI-thread Slint controller bridging [`Shared`] state, async tasks,
//! window chrome actions, and `.slint` view properties/callbacks.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use player::Command;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use subsonic::{Client, Credentials};

use crate::catalog::{self, Catalog, Sort};
use crate::covers::CoverCache;
use crate::offline::{self, Offline};
use crate::settings::SyncPhase;
use crate::state::{LoginForm, Popup, Shared, View, dirty};
use crate::{MainWindow, Theme, WindowActions, go_back, navigate};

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
    pub login_busy: bool,
    pub login_error: String,
    pub mpris_art_id: Option<player::EntryId>,
    pub mpris_art_task: Option<tokio::task::JoinHandle<()>>,
}

impl Controller {
    pub fn init(app: &MainWindow, shared: Arc<Shared>) -> Rc<RefCell<Self>> {
        let ctrl = Rc::new(RefCell::new(Self {
            shared: Arc::clone(&shared),
            covers: Arc::new(CoverCache::new()),
            window: app.as_weak(),
            view: View::Albums,
            history: Vec::new(),
            queue_open: false,
            help_open: false,
            active_session_gen: None,
            session_tasks: Vec::new(),
            login_busy: false,
            login_error: String::new(),
            mpris_art_id: None,
            mpris_art_task: None,
        }));

        Self::bind_window_actions(app, &shared);
        Self::bind_callbacks(app, &ctrl);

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

    fn bind_window_actions(app: &MainWindow, shared: &Arc<Shared>) {
        use slint::winit_030::{WinitWindowAccessor, winit::window::ResizeDirection as D};

        let actions = app.global::<WindowActions>();

        let weak = app.as_weak();
        actions.on_start_drag(move || {
            if let Some(app) = weak.upgrade() {
                app.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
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
            ctrl.sync_view_props();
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
            ctrl.sync_view_props();
        });

        let c = Rc::clone(ctrl);
        app.on_search_edited(move |q| {
            let ctrl = c.borrow();
            if ctrl.view == View::Albums {
                ctrl.shared.update_library(|lib| lib.query = q.into());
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
                app.set_help_open(ctrl.help_open);
            }
        });

        let c = Rc::clone(ctrl);
        app.on_toggle_queue(move || {
            let mut ctrl = c.borrow_mut();
            ctrl.queue_open = !ctrl.queue_open;
            if let Some(app) = ctrl.window.upgrade() {
                app.set_queue_open(ctrl.queue_open);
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
            ctrl.sync_view_props();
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
        theme.set_accent(Color::from_rgb_u8(
            look.accent[0],
            look.accent[1],
            look.accent[2],
        ));
        theme.set_on_accent(Color::from_rgb_u8(on[0], on[1], on[2]));
    }

    fn submit_login(&mut self) {
        if self.login_busy {
            return;
        }
        let Some(app) = self.window.upgrade() else {
            return;
        };
        let server: String = app.get_login_server().into();
        let username: String = app.get_login_username().into();
        let password: String = app.get_login_password().into();

        self.login_busy = true;
        self.login_error.clear();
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
        if bits & dirty::LOOK != 0 {
            self.apply_look();
        }
        if bits & dirty::SESSION != 0 {
            self.sync_session();
        }
        if bits & (dirty::CATALOG | dirty::SERVER | dirty::SYNC) != 0 {
            self.sync_toolbar();
        }
        if bits & dirty::POPUP != 0 {
            self.sync_popup();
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
            self.login_busy = false;
            self.view = View::Albums;
            self.history.clear();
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
        self.sync_view_props();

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
            async move {
                catalog::load(shared, client).await;
            }
        }));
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
            app.set_sync_progress(phase.progress().unwrap_or(-1.0) as f32);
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
