mod icons;
mod look;
mod smoke;
mod views;
mod widgets;

use dioxus::prelude::*;
use std::time::Duration;

use player::{Event, Output, PlaybackState, PlayerHandle, Track};
use subsonic::{AlbumListType, Client};

const CSS: &str = include_str!("../assets/main.css");

/// The desktop look at startup, read before the window opens so the first frame
/// (and the native background) already match it.
static INITIAL_LOOK: std::sync::OnceLock<look::Look> = std::sync::OnceLock::new();

fn main() {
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
                // Dioxus adds a default Window/Edit menu bar; we don't want one.
                .with_menu(None)
                .with_background_color(bg)
                .with_window(
                    dioxus::desktop::WindowBuilder::new()
                        .with_title("Nytra")
                        // The toolbar doubles as the titlebar (views::Toolbar).
                        .with_decorations(false)
                        // Smoke runs render offscreen: never map the window.
                        .with_visible(smoke::dir().is_none())
                        .with_background_color(bg)
                        .with_inner_size(dioxus::desktop::LogicalSize::new(1200.0, 800.0)),
                ),
        )
        .launch(App);
}

/// What the main pane shows. Plain enum for now; swap for `dioxus-router` once
/// there are enough screens to want back/forward history.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Albums,
    Album(String),
}

/// What the album grid shows. Kept outside the grid so it survives visiting an album.
#[derive(Debug, Clone, PartialEq)]
pub struct Library {
    pub sort: AlbumListType,
    /// Non-empty → search results instead of the sorted list.
    pub query: String,
}

/// UI-side mirror of player state, fed by player events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowPlaying {
    pub track: Option<Track>,
    pub state: PlaybackState,
    /// Last playback error, shown until the next track starts.
    pub error: Option<String>,
}

/// Playback position. Separate from [`NowPlaying`] because it ticks several times
/// a second and only the seek bar cares.
#[derive(Clone, Copy)]
pub struct Position(pub Signal<Duration>);

/// Set once login succeeds. `None` → show the login screen.
pub type Session = Signal<Option<Client>>;

/// Panics if called outside the logged-in tree.
pub fn use_client() -> Client {
    use_context::<Session>()
        .read()
        .clone()
        .expect("client available after login")
}

#[component]
fn App() -> Element {
    let session: Session = use_context_provider(|| Signal::new(None));
    let mut now_playing = use_context_provider(|| Signal::new(NowPlaying::default()));
    let Position(mut position) = use_context_provider(|| Position(Signal::new(Duration::ZERO)));
    use_context_provider(|| Signal::new(View::Albums));
    use_context_provider(|| {
        Signal::new(Library {
            sort: AlbumListType::Newest,
            query: String::new(),
        })
    });

    // Start the engine once and pump its events into the NowPlaying signal.
    let player = use_hook(|| {
        // Smoke runs exercise the whole pipeline but must never make sound.
        let output = if smoke::dir().is_some() {
            Output::Null
        } else {
            Output::Device
        };
        let (handle, mut events) = player::spawn(output);
        spawn(async move {
            while let Some(ev) = events.recv().await {
                match ev {
                    Event::TrackChanged { track, .. } => {
                        let mut np = now_playing.write();
                        np.track = Some(*track);
                        np.error = None;
                    }
                    Event::StateChanged(s) => now_playing.write().state = s,
                    Event::Position(p) => position.set(p),
                    Event::Error(e) => {
                        tracing::error!("player: {e}");
                        now_playing.write().error = Some(e);
                    }
                    Event::QueueChanged(_) => {}
                }
            }
        });
        handle
    });
    use_context_provider(|| player);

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
            if session.read().is_some() {
                views::Shell {}
            } else {
                views::Login {}
            }
        }
    }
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
