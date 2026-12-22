mod account;
mod album;
mod artist;
mod catalog;
mod config;
mod controller;
mod covers;
mod favourites;
mod input;
mod keys;
mod keys_ui;
mod library_ui;
mod look;
#[cfg(target_os = "linux")]
mod mpris;
mod now_playing;
mod now_playing_ui;
mod offline;
mod perf;
mod playback_ui;
mod playlists;
mod playlists_ui;
mod plays;
mod queue;
mod queue_store;
mod queues;
mod rows;
mod runtime;
mod settings;
mod settings_ui;
mod smoke;
mod state;
mod timeline;
mod views;
mod volume;

use std::sync::Arc;

use player::{Command, Event, Output, Track};
use slint::ComponentHandle;

use crate::state::{LoginForm, Popup, Shared, View};

pub use ui::*;

/// Desktop application ID. GNOME on Wayland finds the window's icon and
/// launcher through it; it must equal the installed `.desktop` file's name
/// (`packaging/linux/`).
pub const APP_ID: &str = "com.nytra.desktop";

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,nytra=debug,player=debug".into()),
        )
        .init();

    let _ = runtime::init();

    let look = look::Look::detect();
    tracing::info!(?look, "desktop look");

    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let shared = Shared::new(
        look,
        LoginForm {
            server: env("NYTRA_SERVER"),
            username: env("NYTRA_USER"),
            note: None,
        },
        volume::Volume::initial(),
    );

    let output = if smoke::dir().is_some() {
        Output::Null
    } else {
        Output::Device
    };
    let smoke_session = smoke::install_platform();
    let (player_handle, mut events) = player::spawn(output);
    player_handle.send(Command::SetReplayGain(
        config::playback().replay_gain_config(),
    ));
    shared.init_player(player_handle.clone());

    let app = MainWindow::new().expect("create Slint MainWindow");
    app.set_version(env!("CARGO_PKG_VERSION").into());
    if smoke_session.is_none() {
        let _ = slint::set_xdg_app_id(APP_ID);
        input::install(&app);
    }
    let ctrl = controller::Controller::init(&app, Arc::clone(&shared));

    #[cfg(target_os = "linux")]
    if output == Output::Device {
        let weak_win = app.as_weak();
        let quit_shared = Arc::clone(&shared);
        let m = mpris::Mpris::start(player_handle, shared.volume(), move |action| match action {
            mpris::WindowAction::Raise => {
                let w = weak_win.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    use slint::winit_030::WinitWindowAccessor;
                    if let Some(app) = w.upgrade() {
                        let _ = app.show();
                        app.window().with_winit_window(|win| {
                            win.set_minimized(false);
                            win.focus_window();
                        });
                    }
                });
            }
            mpris::WindowAction::Quit => {
                let s = Arc::clone(&quit_shared);
                let _ = slint::invoke_from_event_loop(move || {
                    save_queues_before_close(&s);
                    let _ = slint::quit_event_loop();
                });
            }
        });
        shared.set_mpris(Some(m));
    }

    let event_shared = Arc::clone(&shared);
    runtime::spawn(async move {
        let mut plays = plays::Plays::default();
        while let Some(ev) = events.recv().await {
            plays.event(&event_shared, &ev);
            #[cfg(target_os = "linux")]
            if let Some(mpris) = event_shared.mpris() {
                mpris.event(&ev);
            }
            match ev {
                Event::QueueChanged(q) => {
                    event_shared.update_now_playing(|np| {
                        np.track = q.current().map(|e| Track::clone(&e.track));
                        np.queue = q;
                    });
                    event_shared.update_queues(|qs| {
                        if !qs.settled() {
                            qs.queue_seen();
                        }
                    });
                    queue_store::mark_ready();
                }
                Event::SwitchedOut {
                    token,
                    queue,
                    position,
                } => {
                    event_shared.update_queues(|qs| qs.switched_out(token, queue, position));
                    queue_store::mark_dirty();
                }
                Event::StateChanged(s) => event_shared.update_now_playing(|np| np.state = s),
                Event::Position(p) => event_shared.set_position(p),
                Event::Seeked(_) | Event::Seekable(_) => {}
                Event::Volume { level, muted } => {
                    event_shared.update_volume(|v| *v = volume::Volume { level, muted });
                    volume::remember(level);
                }
                Event::Muted(muted) => event_shared.update_volume(|v| v.muted = muted),
                Event::Error {
                    title,
                    detail,
                    track,
                } => {
                    let client = event_shared.client();
                    let shared_err = Arc::clone(&event_shared);
                    runtime::spawn(async move {
                        let detail = match (track, client) {
                            (Some(t), _) if t.uri() != t.stream_url => detail,
                            (Some(t), Some(c)) => c
                                .check_stream(&t.stream_url)
                                .await
                                .map_or(detail, |e| e.describe()),
                            _ => detail,
                        };
                        shared_err.show_popup(Popup {
                            title,
                            detail,
                            playback: true,
                        });
                    });
                }
            }
        }
    });

    if let Some(session) = smoke_session {
        if let Err(e) = smoke::run(&app, &shared, &ctrl, session) {
            eprintln!("smoke failed: {e}");
            save_queues_before_close(&shared);
            std::process::exit(1);
        }
        save_queues_before_close(&shared);
        return;
    }

    app.run().expect("run Slint event loop");
    save_queues_before_close(&shared);
}

/// Ends the session: saves and unloads its queues, forgets the login, and
/// returns to the login form with the server and user still filled in.
pub async fn sign_out(shared: Arc<Shared>, note: Option<String>) {
    let Some(client) = shared.client() else {
        return;
    };
    #[cfg(target_os = "linux")]
    if let Some(mpris) = shared.mpris() {
        mpris.set_signed_in(false);
    }
    save_queues_before_close(&shared);
    if let Some(player) = shared.player() {
        player.send(Command::Stop);
    }
    account::forget(client.login()).await;
    if shared.client().as_ref() != Some(&client) {
        return;
    }
    // The session ends before the generation changes, so that nothing takes the
    // old one for a new session to start.
    shared.set_session(None);
    shared.bump_generation();
    shared.set_form(LoginForm {
        server: client.login().server.clone(),
        username: client.login().username.clone(),
        note,
    });
    shared.clear_popup();
    shared.set_offline(offline::Offline::default());
    shared.reset_sync();
    if let Some(player) = shared.player() {
        player.send(Command::Clear);
    }
    shared.update_queues(|q| *q = queues::Queues::new());
    shared.set_playlists(None);
}

pub(crate) fn save_queues_before_close(shared: &Shared) {
    if let Err(e) = queue_store::save_now(shared) {
        tracing::warn!("couldn't save the queue: {e}");
    }
}

pub fn navigate(history: &mut Vec<View>, current: &mut View, to: View) {
    if *current == to {
        return;
    }
    if matches!(to, View::Albums | View::Playlists) {
        history.clear();
    } else if *current != View::Settings {
        history.push(current.clone());
        if history.len() > 32 {
            let drain = history.len() - 32;
            history.drain(..drain);
        }
    }
    *current = to;
}

pub fn go_back(history: &mut Vec<View>, current: &mut View) -> View {
    let dest = history.pop().unwrap_or(View::Albums);
    *current = dest.clone();
    dest
}

pub fn fmt_duration(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
