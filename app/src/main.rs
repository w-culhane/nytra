mod smoke;
mod views;

use dioxus::prelude::*;
use player::{Event, PlaybackState, PlayerHandle, Track};
use subsonic::Client;

const CSS: &str = include_str!("../assets/main.css");
/// Must match `--bg` in main.css. Painted by the native window and webview before
/// the page renders, so resizing doesn't flash white.
const BG: (u8, u8, u8, u8) = (0x12, 0x12, 0x14, 0xff);

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,nytra=debug,player=debug".into()),
        )
        .init();

    dioxus::LaunchBuilder::desktop()
        .with_cfg(
            dioxus::desktop::Config::new()
                // Dioxus adds a default Window/Edit menu bar; we don't want one.
                .with_menu(None)
                .with_background_color(BG)
                .with_window(
                    dioxus::desktop::WindowBuilder::new()
                        .with_title("Nytra")
                        // We draw our own titlebar (views::Titlebar).
                        .with_decorations(false)
                        // Smoke runs render offscreen: never map the window.
                        .with_visible(smoke::dir().is_none())
                        .with_background_color(BG)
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

/// UI-side mirror of player state, fed by player events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowPlaying {
    pub track: Option<Track>,
    pub state: PlaybackState,
}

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
    use_context_provider(|| Signal::new(View::Albums));

    // Start the engine once and pump its events into the NowPlaying signal.
    let player = use_hook(|| {
        let (handle, mut events) = player::spawn();
        spawn(async move {
            while let Some(ev) = events.recv().await {
                match ev {
                    Event::TrackChanged { track, .. } => now_playing.write().track = Some(track),
                    Event::StateChanged(s) => now_playing.write().state = s,
                    Event::Error(e) => tracing::error!("player: {e}"),
                    Event::Position(_) | Event::QueueChanged(_) => {}
                }
            }
        });
        handle
    });
    use_context_provider(|| player);

    use_hook(|| {
        if smoke::dir().is_some() {
            spawn(smoke::run());
        }
    });

    rsx! {
        style { {CSS} }
        div { class: "app",
            views::ResizeHandles {}
            views::Titlebar {}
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
