mod account;
mod album;
mod artist;
mod catalog;
mod config;
mod favourites;
mod icons;
mod keys;
mod look;
#[cfg(target_os = "linux")]
mod mpris;
mod now_playing;
mod offline;
mod playlists;
mod queue;
mod queue_store;
mod queues;
mod settings;
mod smoke;
mod timeline;
mod views;
mod volume;
mod widgets;

use dioxus::prelude::*;
use std::time::Duration;

use player::{Command, Event, Output, PlaybackState, PlayerHandle, Queue, Track};
use subsonic::Client;

const CSS: &str = include_str!("../assets/main.css");
/// Scrolls further per mouse-wheel click than WebKitGTK does (see the file).
const WHEEL_JS: &str = include_str!("../assets/wheel.js");
/// Renders the album grid a window at a time, and keeps your place in it
/// (see the file).
const GRID_WINDOW_JS: &str = include_str!("../assets/grid-window.js");
/// Sizes the queue panel to whole album columns (see the file).
const QUEUE_FIT_JS: &str = include_str!("../assets/queue-fit.js");
/// No browser context menu outside text fields (see the file).
const CONTEXT_MENU_JS: &str = include_str!("../assets/context-menu.js");
/// The now playing view's backdrop, as gradients (see the file).
const BACKDROP_JS: &str = include_str!("../assets/backdrop.js");
/// Holds the Now Playing controls in place during pointer interaction.
const NOW_PLAYING_JS: &str = include_str!("../assets/now-playing.js");
/// Keyboard shortcuts' key reports and selection (see the file, and keys.rs).
const KEYS_JS: &str = include_str!("../assets/keys.js");

/// The desktop look at startup, read before the window opens so the first frame
/// (and the native background) already match it.
static INITIAL_LOOK: std::sync::OnceLock<look::Look> = std::sync::OnceLock::new();

/// Desktop application ID. GNOME on Wayland finds the window's icon and
/// launcher through it; it must equal the installed `.desktop` file's name
/// (`packaging/linux/`).
pub const APP_ID: &str = "com.nytra.desktop";

fn main() {
    // GTK3 takes the Wayland app_id (and X11 WM_CLASS) from the program name.
    // tao's own app-id setting isn't reachable through Dioxus, so set it here,
    // before GTK starts.
    #[cfg(target_os = "linux")]
    gtk::glib::set_prgname(Some(APP_ID));
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,nytra=debug,player=debug".into()),
        )
        .init();

    let look = *INITIAL_LOOK.get_or_init(look::Look::detect);
    tracing::info!(?look, "desktop look");
    let bg = look.background();

    dioxus::LaunchBuilder::desktop()
        .with_cfg(
            dioxus::desktop::Config::new()
                // WebKit's DMABUF renderer composites on the GPU, so scrolling
                // moves tiles already painted instead of painting the page
                // again every frame (rescaling every cover in view: scrolling
                // the album grid took twice the CPU). Dioxus turns it off on
                // any Wayland session for bugs seen with NVIDIA's driver
                // (DioxusLabs/dioxus#3667); off there only, and in smoke runs
                // rendering offscreen, where GTK can't make a GL context.
                // Setting WEBKIT_DISABLE_DMABUF_RENDERER=1 turns it off anywhere.
                .with_disable_dma_buf_on_wayland(
                    nvidia_driver() || (smoke::dir().is_some() && !smoke::headless()),
                )
                // Dioxus adds a default Window/Edit menu bar; we don't want one.
                .with_menu(None)
                .with_custom_head(format!(
                    "<script>{WHEEL_JS}</script><script>{GRID_WINDOW_JS}</script><script>{QUEUE_FIT_JS}</script>\
                     <script>{CONTEXT_MENU_JS}</script><script>{BACKDROP_JS}</script>\
                     <script>{NOW_PLAYING_JS}</script><script>{KEYS_JS}</script>"
                ))
                // X11 shows this; Wayland uses the installed icon for APP_ID.
                .with_icon(
                    dioxus::desktop::icon_from_memory(include_bytes!("../assets/nytra.png"))
                        .expect("bundled icon decodes"),
                )
                .with_background_color(bg)
                .with_window(
                    dioxus::desktop::WindowBuilder::new()
                        .with_title("Nytra")
                        // The toolbar doubles as the titlebar (views::Toolbar).
                        .with_decorations(false)
                        // Smoke runs render offscreen: never map the window,
                        // unless on a headless compositor (smoke::headless).
                        .with_visible(smoke::dir().is_none() || smoke::headless())
                        .with_background_color(bg)
                        .with_inner_size(dioxus::desktop::LogicalSize::new(1200.0, 800.0)),
                ),
        )
        .launch(App);
}

/// What the main pane shows.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Albums,
    Playlists,
    Album(String),
    Playlist(playlists::PlaylistId),
    Artist(String),
    Settings,
}

/// Previous views for Back navigation (e.g. Artist → Album → Back → Artist).
#[derive(Clone, Copy)]
pub struct NavHistory(pub Signal<Vec<View>>);

/// Navigates to `to`, recording the current view in `history` unless returning
/// to a top-level view (Albums or Playlists) or leaving Settings.
pub fn navigate(mut view: Signal<View>, mut history: NavHistory, to: View) {
    let current = view.peek().clone();
    if current == to {
        return;
    }
    if matches!(to, View::Albums | View::Playlists) {
        history.0.write().clear();
    } else if current != View::Settings {
        let mut stack = history.0.write();
        stack.push(current);
        if stack.len() > 32 {
            let drain = stack.len() - 32;
            stack.drain(..drain);
        }
    }
    view.set(to);
}

/// Pops the previous view from `history` (defaulting to `View::Albums`), sets
/// `view` to it, and returns the destination.
pub fn go_back(mut view: Signal<View>, mut history: NavHistory) -> View {
    let dest = history.0.write().pop().unwrap_or(View::Albums);
    view.set(dest.clone());
    dest
}

/// What the album grid shows. Kept outside the grid so it survives visiting an album.
#[derive(Debug, Clone, PartialEq)]
pub struct Library {
    pub order: catalog::SortOrder,
    /// Non-empty → only albums matching every word.
    pub query: String,
    /// Only favourites: albums starred, or with a starred song.
    pub favourites: bool,
}

/// UI-side mirror of player state, fed by player events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowPlaying {
    /// The queue's current entry.
    pub track: Option<Track>,
    pub state: PlaybackState,
    pub queue: std::sync::Arc<Queue>,
}

impl NowPlaying {
    /// Whether Next would play something.
    pub fn has_next(&self) -> bool {
        self.queue.next(false).is_some()
    }
}

/// An error waiting for the user to read it. One at a time: errors that arrive
/// while one is shown are dropped (they are almost always the same failure).
#[derive(Debug, Clone, PartialEq)]
pub struct Popup {
    pub title: String,
    pub detail: String,
    /// From playback (which has stopped): offer to continue with the next track.
    pub playback: bool,
}

impl Popup {
    /// A library request failed; playback is unaffected.
    pub fn load(title: &str, error: &subsonic::Error) -> Self {
        Self {
            title: title.to_owned(),
            detail: error.describe(),
            playback: false,
        }
    }
}

pub type Popups = Signal<Option<Popup>>;

/// Shows `popup` unless one is already up.
pub fn show_popup(mut popups: Popups, popup: Popup) {
    tracing::error!(title = %popup.title, detail = %popup.detail, "error");
    if popups.peek().is_none() {
        popups.set(Some(popup));
    }
}

/// Playback position. Separate from [`NowPlaying`] because it ticks several times
/// a second and only the seek bar cares.
#[derive(Clone, Copy)]
pub struct Position(pub Signal<Duration>);

/// Set once login succeeds. `None` → show the login screen.
pub type Session = Signal<Option<Client>>;

/// What the login form starts with: the last server and user, and why it's shown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoginForm {
    pub server: String,
    pub username: String,
    pub note: Option<String>,
}

pub type Form = Signal<LoginForm>;

/// Ends the session: saves and unloads its queues, forgets the login, and returns to the
/// login form with the server and user still filled in.
pub async fn sign_out(
    mut session: Session,
    mut form: Form,
    player: PlayerHandle,
    note: Option<String>,
) {
    let Some(client) = session.peek().clone() else {
        return;
    };
    #[cfg(target_os = "linux")]
    if let Some(Some(mpris)) = try_consume_context::<Option<mpris::Mpris>>() {
        mpris.set_signed_in(false);
    }
    save_queues_before_close();
    player.send(Command::Stop);
    account::forget(client.login()).await;
    if session.peek().as_ref() != Some(&client) {
        return;
    }
    form.set(LoginForm {
        server: client.login().server.clone(),
        username: client.login().username.clone(),
        note,
    });
    session.set(None);
    player.send(Command::Clear);
    if let Some(mut queues) = try_consume_context::<Signal<queues::Queues>>() {
        queues.set(queues::Queues::new());
    }
    if let Some(mut cache) = try_consume_context::<playlists::PlaylistCache>() {
        cache.0.set(None);
    }
    if let Some(mut dialogs) = try_consume_context::<playlists::PlaylistDialogs>() {
        dialogs.0.set(None);
    }
}

pub(crate) fn save_queues_before_close() {
    if let Err(e) = queue_store::save_now() {
        tracing::warn!("couldn't save the queue: {e}");
    }
}

/// Panics if called outside the logged-in tree.
pub fn use_client() -> Client {
    use_context::<Session>()
        .read()
        .clone()
        .expect("client available after login")
}

#[component]
fn App() -> Element {
    let mut session: Session = use_context_provider(|| Signal::new(None));
    // NYTRA_SERVER / NYTRA_USER prefill the form for development.
    let mut form: Form = use_context_provider(|| {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        Signal::new(LoginForm {
            server: env("NYTRA_SERVER"),
            username: env("NYTRA_USER"),
            note: None,
        })
    });
    // Until the saved login has been looked up, show neither form nor library.
    let mut restoring = use_signal(|| true);
    use_hook(|| {
        spawn(async move {
            match account::restore().await {
                account::Restored::Client(c) => session.set(Some(c)),
                account::Restored::Partial { server, username } => form.set(LoginForm {
                    server,
                    username,
                    note: Some("Sign in again: your saved password isn't available.".into()),
                }),
                account::Restored::Nothing => {}
            }
            restoring.set(false);
        })
    });
    let mut now_playing = use_context_provider(|| Signal::new(NowPlaying::default()));
    let mut queues = use_context_provider(|| Signal::new(queues::Queues::new()));
    let Position(mut position) = use_context_provider(|| Position(Signal::new(Duration::ZERO)));
    let popups: Popups = use_context_provider(|| Signal::new(None));
    use_context_provider(|| queue::Menus(Signal::new(None)));
    use_context_provider(|| queue::Toasts(Signal::new(None)));
    use_context_provider(|| queue::QueueOpen(Signal::new(false)));
    // Here, not in the signed-in shell, for the right-click menus above it.
    use_context_provider(favourites::Favourites::new);
    use_context_provider(|| now_playing::NowPlayingOpen(Signal::new(false)));
    // However the window closes, the queue and its position are saved first.
    dioxus::desktop::use_wry_event_handler(|event, _| {
        if let dioxus::desktop::tao::event::Event::WindowEvent {
            event: dioxus::desktop::tao::event::WindowEvent::CloseRequested,
            ..
        } = event
        {
            save_queues_before_close();
        }
    });
    let mut volume = use_context_provider(|| Signal::new(volume::Volume::initial()));
    use_context_provider(|| Signal::new(View::Albums));
    use_context_provider(|| NavHistory(Signal::new(Vec::new())));
    use_context_provider(|| {
        Signal::new(Library {
            order: catalog::SortOrder::default(),
            query: String::new(),
            favourites: false,
        })
    });
    use_context_provider(|| playlists::PlaylistQuery(Signal::new(String::new())));
    use_context_provider(|| playlists::PlaylistCache(Signal::new(None)));
    use_context_provider(|| playlists::PlaylistDialogs(Signal::new(None)));
    use_context_provider(|| playlists::PlaylistRevision(Signal::new(0)));

    // Start the engine once and pump its events into the NowPlaying signal.
    #[cfg(target_os = "linux")]
    let window = dioxus::desktop::use_window();
    let (player, _media_controls) = use_hook(|| {
        // Smoke runs exercise the whole pipeline but must never make sound.
        let output = if smoke::dir().is_some() {
            Output::Null
        } else {
            Output::Device
        };
        let (handle, mut events) = player::spawn(output);
        handle.send(Command::SetReplayGain(
            config::playback().replay_gain_config(),
        ));
        #[cfg(target_os = "linux")]
        let media_controls = (output == Output::Device)
            .then(|| mpris::Mpris::start(handle.clone(), *volume.peek(), window));
        #[cfg(not(target_os = "linux"))]
        let media_controls = ();
        #[cfg(target_os = "linux")]
        let media_events = media_controls.clone();
        spawn(async move {
            while let Some(ev) = events.recv().await {
                #[cfg(target_os = "linux")]
                if let Some(mpris) = &media_events {
                    mpris.event(&ev);
                }
                match ev {
                    Event::QueueChanged(q) => {
                        let mut np = now_playing.write();
                        np.track = q.current().map(|e| Track::clone(&e.track));
                        np.queue = q;
                        if !queues.peek().settled() {
                            queues.write().queue_seen();
                        }
                    }
                    Event::SwitchedOut {
                        token,
                        queue,
                        position,
                    } => {
                        queues.write().switched_out(token, queue, position);
                    }
                    Event::StateChanged(s) => now_playing.write().state = s,
                    Event::Position(p) => position.set(p),
                    Event::Seeked(_) | Event::Seekable(_) => {}
                    Event::Volume { level, muted } => {
                        volume.set(volume::Volume { level, muted });
                        volume::remember(level);
                    }
                    Event::Muted(muted) => volume.write().muted = muted,
                    Event::Error {
                        title,
                        detail,
                        track,
                    } => {
                        let client = session.peek().clone();
                        spawn(async move {
                            // GStreamer only knows it didn't get audio; the server
                            // can say why (e.g. the song is gone).
                            let detail = match (track, client) {
                                // A downloaded file: GStreamer's message is all there is.
                                (Some(t), _) if t.stream_url.starts_with("file:") => detail,
                                (Some(t), Some(c)) => c
                                    .check_stream(&t.stream_url)
                                    .await
                                    .map_or(detail, |e| e.describe()),
                                _ => detail,
                            };
                            show_popup(
                                popups,
                                Popup {
                                    title,
                                    detail,
                                    playback: true,
                                },
                            );
                        });
                    }
                }
            }
        });
        (handle, media_controls)
    });
    use_context_provider(|| player);
    #[cfg(target_os = "linux")]
    {
        let mpris = use_context_provider(|| _media_controls);
        use_effect(move || {
            let signed_in = session.read().is_some();
            if let Some(mpris) = &mpris {
                mpris.set_signed_in(signed_in);
            }
        });
    }

    // Follow the desktop's light/dark preference and accent color live.
    let mut look = use_signal(|| INITIAL_LOOK.get().copied().unwrap_or_default());
    use_hook(|| spawn(look::Look::watch(move |l| look.set(l))));
    use_effect(move || {
        // Keep the native layers in step so resizes don't flash the old color.
        let bg = look().background();
        let desktop = dioxus::desktop::window();
        desktop.window.set_background_color(Some(bg));
        let _ = desktop.webview.set_background_color(bg);
    });

    use_hook(|| {
        if smoke::dir().is_some() {
            spawn(smoke::run());
        }
    });

    rsx! {
        style { {CSS} }
        style { {look().css()} }
        div { class: if look().dark { "app" } else { "app light" },
            views::ResizeHandles {}
            if restoring() {
                views::Blank {}
            } else if session.read().is_some() {
                views::Shell {}
            } else {
                views::Login {}
            }
            queue::ToastLayer {}
            queue::MenuLayer {}
            playlists::PlaylistDialogLayer {}
            // Over everything, but the page stays mounted underneath.
            views::PopupLayer {}
        }
    }
}

/// NVIDIA's own driver is loaded (see `with_disable_dma_buf_on_wayland`).
fn nvidia_driver() -> bool {
    std::path::Path::new("/sys/module/nvidia").exists()
}

pub fn use_player() -> PlayerHandle {
    use_context::<PlayerHandle>()
}

pub fn fmt_duration(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
