//! Keyboard shortcuts, after soltra's: one list of contextual commands drives
//! the keys, the help pane (`?`, or the toolbar's help button) and the command
//! palette (`:`), so the three always agree on what can be done where.
//!
//! Keys reach the app through app/assets/keys.js, which says what had focus and
//! claims the keys bound here before the webview acts on them. The selection is
//! the focused album card or track row; the script moves it, since it knows the
//! layout. [`route`] turns a key into a command, [`commands`] says which are
//! available, and [`Ctx::run`] carries one out.

use std::time::{Duration, Instant};

use dioxus::prelude::*;
use player::{Command as Player, PlayerHandle, Repeat as Mode};
use serde::Deserialize;
use subsonic::Client;

use crate::catalog::{self, Catalog};
use crate::icons::{Icon, Svg};
use crate::offline::{Background, LibrarySync, Server};
use crate::volume::Volume;
use crate::{Library, NowPlaying, Popups, View, use_client, use_player};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Back,
    Help,
    Palette,
    Quit,
    Search,
    Settings,
    Refresh,
    Queue,
    ClearQueues,
    NowPlaying,
    Left,
    Right,
    Up,
    Down,
    First,
    Last,
    PageUp,
    PageDown,
    /// Open the selected album, or play from the selected track.
    Open,
    /// Play the selected album, or the album shown.
    Play,
    ShuffleAlbum,
    Sort,
    ReverseSort,
    PlayPause,
    Next,
    Previous,
    SeekBack,
    SeekForward,
    Mute,
    VolumeUp,
    VolumeDown,
    Shuffle,
    Repeat,
}

impl Command {
    /// Held down, these keep going.
    fn repeatable(self) -> bool {
        use Command::*;
        matches!(
            self,
            Left | Right
                | Up
                | Down
                | PageUp
                | PageDown
                | SeekBack
                | SeekForward
                | VolumeUp
                | VolumeDown
        )
    }
}

/// A command, its keys (empty: only in the palette) and what it does.
pub type Entry = (Command, &'static str, &'static str);

/// How far one press seeks.
const SEEK: Duration = Duration::from_secs(10);
/// How far one press turns the volume.
const VOLUME_STEP: f32 = 0.05;
/// The second `g` of `gg` must come within this.
const GG: Duration = Duration::from_millis(800);

/// A key press, as keys.js reports it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Stroke {
    /// `KeyboardEvent.key`; a letter's case comes from Shift alone.
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub meta: bool,
    #[serde(default)]
    pub repeat: bool,
    /// Focus is in a text field.
    #[serde(default)]
    pub editing: bool,
    /// ... the album search.
    #[serde(default)]
    pub search: bool,
    /// Focus is on a control (button, slider, link).
    #[serde(default)]
    pub control: bool,
    /// Focus is in a menu or an open list.
    #[serde(default)]
    pub overlay: bool,
    /// The focused album card.
    #[serde(default)]
    pub album: Option<String>,
    /// The focused track row (its index in the album).
    #[serde(default)]
    pub track: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Albums,
    Album,
    Settings,
}

/// What the commands depend on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub page: Page,
    /// The album grid has albums (the library has loaded).
    pub albums: bool,
    pub can_refresh: bool,
    /// Something is in the queue.
    pub playing: bool,
    /// There are queues to clear (see `Queues::clearable`).
    pub queues: bool,
    /// The now playing view is open.
    pub now_playing: bool,
    pub help: bool,
    pub palette: bool,
    /// An error popup is up: it alone takes keys.
    pub popup: bool,
    pub album_selected: bool,
    pub track_selected: bool,
}

impl State {
    /// ←/→ (and h/l) seek, unless they move through the album grid.
    fn arrows_seek(&self) -> bool {
        self.now_playing || self.page != Page::Albums
    }
}

/// The commands available in `s`, in the order help lists them.
pub fn commands(s: &State) -> Vec<Entry> {
    use Command::*;
    let mut c = vec![
        (Back, "Esc / Alt+←", "Back / dismiss"),
        (Help, "? / F1", "Keyboard shortcuts"),
        (Palette, ":", "Command palette"),
        (Settings, ", / Ctrl+,", "Settings"),
        (Queue, "w", "Show / hide queue"),
    ];
    if s.queues {
        c.push((ClearQueues, "", "Clear all queues"));
    }
    // Searching and refreshing are the album grid's, as in soltra (its
    // library page's): elsewhere they'd be noise.
    if s.page == Page::Albums && !s.now_playing {
        c.push((Search, "/ · Ctrl+F", "Search albums"));
        if s.can_refresh {
            c.push((Refresh, "r / F5", "Refresh library"));
        }
    }
    let scroll = [
        (Down, "j / ↓", "Scroll down"),
        (Up, "k / ↑", "Scroll up"),
        (PageDown, "Ctrl+D / Page Down", "Scroll down a page"),
        (PageUp, "Ctrl+U / Page Up", "Scroll up a page"),
        (First, "gg / Home", "Scroll to top"),
        (Last, "G / End", "Scroll to bottom"),
    ];
    match s.page {
        // The view covers the page, so only it scrolls.
        _ if s.now_playing => c.extend(scroll),
        Page::Albums if s.albums => {
            c.extend([
                (Left, "h / ←", "Select left"),
                (Down, "j / ↓", "Select below"),
                (Up, "k / ↑", "Select above"),
                (Right, "l / →", "Select right"),
                (First, "gg / Home", "First album"),
                (Last, "G / End", "Last album"),
                (PageDown, "Ctrl+D / Page Down", "Next page"),
                (PageUp, "Ctrl+U / Page Up", "Previous page"),
            ]);
            if s.album_selected {
                c.extend([
                    (Open, "Enter", "Open selected album"),
                    (Play, "p", "Play selected album"),
                ]);
            }
            c.extend([
                (Sort, "s", "Next sort order"),
                (ReverseSort, "S", "Reverse sort order"),
            ]);
        }
        Page::Albums => {}
        Page::Album => {
            c.extend([
                (Down, "j / ↓", "Select next track"),
                (Up, "k / ↑", "Select previous track"),
                (First, "gg / Home", "First track"),
                (Last, "G / End", "Last track"),
                (PageDown, "Ctrl+D / Page Down", "Next page"),
                (PageUp, "Ctrl+U / Page Up", "Previous page"),
            ]);
            if s.track_selected {
                c.push((Open, "Enter", "Play from selected track"));
            }
            c.extend([
                (Play, "p", "Play album"),
                (ShuffleAlbum, "", "Shuffle album"),
            ]);
        }
        Page::Settings => c.extend(scroll),
    }
    if s.playing {
        let (back, forward) = if s.arrows_seek() {
            ("h / ←", "l / →")
        } else {
            ("Shift+←", "Shift+→")
        };
        c.extend([
            (PlayPause, "Space", "Play / pause"),
            (Next, ">", "Next track"),
            (Previous, "<", "Previous track"),
            (SeekBack, back, "Seek back 10 seconds"),
            (SeekForward, forward, "Seek forward 10 seconds"),
            (
                NowPlaying,
                "n",
                if s.now_playing {
                    "Close now playing"
                } else {
                    "Now playing"
                },
            ),
            (Shuffle, "", "Shuffle on / off"),
            (Repeat, "", "Repeat: next mode"),
        ]);
    }
    c.extend([
        (Mute, "m", "Mute / unmute"),
        (VolumeUp, "+", "Volume up"),
        (VolumeDown, "-", "Volume down"),
        (Quit, "q / Ctrl+Q", "Quit"),
    ]);
    c
}

/// The help pane's rows: soltra's, with pairs of keys on one row.
pub fn help_rows(s: &State) -> Vec<(&'static str, &'static str)> {
    use Command::*;
    // Help says what the keys do on a selection, whether or not there is one.
    let s = State {
        album_selected: true,
        track_selected: true,
        ..s.clone()
    };
    let grid = !s.now_playing && s.page == Page::Albums;
    let mut rows = vec![
        ("Tab / Shift+Tab", "Move focus"),
        ("Enter / Space", "Activate control"),
    ];
    rows.extend(
        commands(&s)
            .into_iter()
            .filter_map(|(command, keys, label)| match command {
                _ if keys.is_empty() => None,
                Left => Some(("hjkl / ←↓↑→", "Select album")),
                Right | Up | Previous | SeekForward | VolumeDown => None,
                Down if grid => None,
                Down if s.page == Page::Album && !s.now_playing => {
                    Some(("j/k / ↓↑", "Select track"))
                }
                Down => Some(("j/k / ↓↑", "Scroll")),
                Next => Some(("> / <", "Next / previous track")),
                SeekBack if s.arrows_seek() => Some(("h/l / ←→", "Seek ±10 seconds")),
                SeekBack => Some(("Shift+←→", "Seek ±10 seconds")),
                VolumeUp => Some(("+ / -", "Volume up / down")),
                _ => Some((keys, label)),
            }),
    );
    rows
}

/// What a key press comes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Nothing,
    Run(Command),
    /// The first `g` of `gg`.
    PendingG,
    /// Escape leaves the focused field or control before it navigates.
    Blur,
    /// Up and down through an open menu.
    MoveInMenu(i32),
    ScrollHelp(f64),
}

/// The command for `stroke` in `s`, if any. `g_recent`: a `g` came just before.
pub fn route(stroke: &Stroke, s: &State, g_recent: bool) -> Action {
    use Command::*;
    let key = stroke.key.as_str();
    let plain = !stroke.ctrl && !stroke.alt && !stroke.meta;
    if s.popup {
        return Action::Nothing;
    }
    if key == "Escape" {
        if stroke.repeat {
            return Action::Nothing;
        }
        // A field or control is let go of first; open layers still close at once.
        if (stroke.editing || stroke.control) && !stroke.overlay && !s.help && !s.palette {
            return Action::Blur;
        }
        return Action::Run(Back);
    }
    if s.help {
        if !stroke.repeat && (key == "F1" || key == "?") {
            return Action::Run(Back);
        }
        return match (key, stroke.ctrl) {
            ("j" | "ArrowDown", false) => Action::ScrollHelp(70.0),
            ("k" | "ArrowUp", false) => Action::ScrollHelp(-70.0),
            ("PageDown", false) | ("d", true) => Action::ScrollHelp(400.0),
            ("PageUp", false) | ("u", true) => Action::ScrollHelp(-400.0),
            (":", false) if !stroke.repeat => Action::Run(Palette),
            _ => Action::Nothing,
        };
    }
    // The palette's field takes its own keys.
    if s.palette {
        return Action::Nothing;
    }
    let ctrl = stroke.ctrl && !stroke.alt && !stroke.meta;
    let mut command = if ctrl {
        match key.to_lowercase().as_str() {
            "f" => Some(Search),
            "," => Some(Settings),
            "d" => Some(PageDown),
            "u" => Some(PageUp),
            "q" => Some(Quit),
            "r" => Some(Refresh),
            _ => None,
        }
    } else if stroke.alt && !stroke.ctrl && !stroke.meta && key == "ArrowLeft" {
        Some(Back)
    } else if plain {
        match key {
            "F1" => Some(Help),
            "F5" => Some(Refresh),
            // Down from the search field moves on to the albums.
            "ArrowDown" if stroke.search => Some(Down),
            _ => None,
        }
    } else {
        None
    };
    if command.is_none() && plain && !stroke.editing {
        let arrows_seek = s.arrows_seek();
        command = match key {
            "?" => Some(Help),
            ":" => Some(Palette),
            "/" => Some(Search),
            "," => Some(Settings),
            "q" if !stroke.repeat => Some(Quit),
            "w" => Some(Queue),
            "r" => Some(Refresh),
            "n" => Some(NowPlaying),
            "p" => Some(Play),
            "s" => Some(Sort),
            "S" => Some(ReverseSort),
            "m" => Some(Mute),
            "+" | "=" => Some(VolumeUp),
            "-" => Some(VolumeDown),
            ">" => Some(Next),
            "<" => Some(Previous),
            " " => Some(PlayPause),
            "ArrowLeft" if stroke.shift => Some(SeekBack),
            "ArrowRight" if stroke.shift => Some(SeekForward),
            "h" | "ArrowLeft" => Some(if arrows_seek { SeekBack } else { Left }),
            "l" | "ArrowRight" => Some(if arrows_seek { SeekForward } else { Right }),
            "j" | "ArrowDown" => Some(Down),
            "k" | "ArrowUp" => Some(Up),
            "Home" => Some(First),
            "G" | "End" => Some(Last),
            "PageDown" => Some(PageDown),
            "PageUp" => Some(PageUp),
            "Enter" => Some(Open),
            "g" if !stroke.repeat => {
                if g_recent {
                    Some(First)
                } else {
                    return Action::PendingG;
                }
            }
            _ => None,
        };
    }
    if stroke.editing && matches!(command, Some(PageDown | PageUp)) {
        return Action::Nothing;
    }
    if stroke.overlay {
        return match command {
            Some(Down) if !stroke.editing => Action::MoveInMenu(1),
            Some(Up) if !stroke.editing => Action::MoveInMenu(-1),
            _ => Action::Nothing,
        };
    }
    command
        .filter(|command| !stroke.repeat || command.repeatable())
        .map_or(Action::Nothing, Action::Run)
}

// ---- In the app --------------------------------------------------------------

/// What was selected when a key was last pressed outside help and the palette:
/// what the palette's commands act on.
#[derive(Debug, Clone, Default, PartialEq)]
struct Selection {
    album: Option<String>,
    track: Option<usize>,
}

/// Keyboard state for the signed-in shell (provided by `views::Shell`).
#[derive(Clone, Copy)]
pub struct Keys {
    help: Signal<bool>,
    palette: Signal<Option<String>>,
    palette_index: Signal<usize>,
    selection: Signal<Selection>,
    pending_g: Signal<Option<Instant>>,
}

impl Keys {
    pub fn new() -> Self {
        Self {
            help: Signal::new(false),
            palette: Signal::new(None),
            palette_index: Signal::new(0),
            selection: Signal::new(Selection::default()),
            pending_g: Signal::new(None),
        }
    }
}

/// Everything commands act on.
#[derive(Clone)]
struct Ctx {
    keys: Keys,
    view: Signal<View>,
    library: Signal<Library>,
    catalog: Signal<Catalog>,
    np: Signal<NowPlaying>,
    queues: Signal<crate::queues::Queues>,
    np_open: Signal<bool>,
    queue_open: Signal<bool>,
    volume: Signal<Volume>,
    menus: crate::queue::Menus,
    popups: Popups,
    server: Server,
    sync: LibrarySync,
    background: Background,
    client: Client,
    player: PlayerHandle,
}

fn use_ctx() -> Ctx {
    Ctx {
        keys: use_context(),
        view: use_context(),
        library: use_context(),
        catalog: use_context(),
        np: use_context(),
        queues: use_context(),
        np_open: use_context::<crate::now_playing::NowPlayingOpen>().0,
        queue_open: use_context::<crate::queue::QueueOpen>().0,
        volume: use_context(),
        menus: use_context(),
        popups: use_context(),
        server: use_context(),
        sync: use_context(),
        background: use_context(),
        client: use_client(),
        player: use_player(),
    }
}

fn js(script: impl AsRef<str>) {
    _ = dioxus::document::eval(script.as_ref());
}

impl Ctx {
    /// `live`: read so that the component rendering it follows changes
    /// (otherwise peek, as a task or handler should).
    fn state(&self, live: bool) -> State {
        macro_rules! get {
            ($signal:expr) => {
                if live { $signal.read() } else { $signal.peek() }
            };
        }
        let catalog = get!(self.catalog);
        let loading = matches!(*catalog, Catalog::Loading { .. });
        let selection = get!(self.keys.selection);
        State {
            page: match *get!(self.view) {
                View::Albums => Page::Albums,
                View::Album(_) => Page::Album,
                View::Settings => Page::Settings,
            },
            albums: matches!(*catalog, Catalog::Ready(_)),
            can_refresh: !loading
                && !*get!(self.server.refreshing)
                && !get!(self.sync.state).running(),
            playing: get!(self.np).track.is_some(),
            queues: get!(self.queues).clearable(get!(self.np).queue.len()),
            now_playing: *get!(self.np_open),
            help: *get!(self.keys.help),
            palette: get!(self.keys.palette).is_some(),
            popup: get!(self.popups).is_some(),
            album_selected: selection.album.is_some(),
            track_selected: selection.track.is_some(),
        }
    }

    fn key(&self, stroke: Stroke) {
        let mut keys = self.keys;
        if !*keys.help.peek() && keys.palette.peek().is_none() {
            keys.selection.set(Selection {
                album: stroke.album.clone(),
                track: stroke.track,
            });
        }
        let g_recent = keys.pending_g.take().is_some_and(|at| at.elapsed() < GG);
        match route(&stroke, &self.state(false), g_recent) {
            Action::Nothing => {}
            Action::Run(command) => self.run(command),
            Action::PendingG => keys.pending_g.set(Some(Instant::now())),
            Action::Blur => js("document.activeElement?.blur();"),
            Action::MoveInMenu(step) => js(format!("window.__keys.overlay({step});")),
            Action::ScrollHelp(dy) => js(format!(
                "document.querySelector('.keys-help .keys-rows')?.scrollBy(0, {dy});"
            )),
        }
    }

    /// Before the help pane or palette opens: remember where focus was.
    fn save_focus(&self) {
        if !*self.keys.help.peek() && self.keys.palette.peek().is_none() {
            js("window.__keys.save();");
        }
    }

    fn close_layers(&self, fallback: &str) {
        let mut keys = self.keys;
        keys.help.set(false);
        keys.palette.set(None);
        js(format!("window.__keys.restore({fallback:?});"));
    }

    fn run(&self, command: Command) {
        use Command::*;
        let state = self.state(false);
        if !commands(&state).iter().any(|entry| entry.0 == command) {
            return;
        }
        let mut keys = self.keys;
        let (mut view, mut library) = (self.view, self.library);
        let (mut np_open, mut queue_open, mut volume) =
            (self.np_open, self.queue_open, self.volume);
        let player = &self.player;
        if !matches!(command, Help | Palette | Back) && (state.help || state.palette) {
            self.close_layers("");
        }
        let nav = |dir: &str| js(format!("window.__keys.nav('{dir}');"));
        let selection = keys.selection.peek().clone();
        match command {
            Back => {
                let mut menu = self.menus.0;
                if state.help || state.palette {
                    self.close_layers(if state.help { "#keys-help-toggle" } else { "" });
                } else if menu.peek().is_some() {
                    menu.set(None);
                } else if state.now_playing {
                    np_open.set(false);
                } else {
                    let current = view.peek().clone();
                    match current {
                        View::Album(id) => {
                            view.set(View::Albums);
                            // Back on the album you opened.
                            js(format!("window.__keys.focusAlbum({id:?});"));
                        }
                        View::Settings => view.set(View::Albums),
                        View::Albums if !library.peek().query.is_empty() => {
                            library.write().query.clear();
                        }
                        View::Albums => {}
                    }
                }
            }
            Help if state.help => self.close_layers("#keys-help-toggle"),
            Help => {
                self.save_focus();
                keys.palette.set(None);
                keys.help.set(true);
                js("window.__keys.focus('#keys-help-close', false);");
            }
            Palette => {
                self.save_focus();
                keys.help.set(false);
                keys.palette_index.set(0);
                keys.palette.set(Some(String::new()));
            }
            Quit => {
                crate::save_queues_before_close();
                dioxus::desktop::window().close();
            }
            Search => js("window.__keys.focus('.search input', false);"),
            Settings => {
                np_open.set(false);
                let to = if *view.peek() == View::Settings {
                    View::Albums
                } else {
                    View::Settings
                };
                view.set(to);
            }
            Refresh => self.background.spawn(catalog::refresh(
                self.client.clone(),
                self.catalog,
                self.popups,
            )),
            Queue => queue_open.toggle(),
            ClearQueues => crate::queues::clear_all(),
            NowPlaying => np_open.toggle(),
            Left => nav("left"),
            Right => nav("right"),
            Up => nav("up"),
            Down => nav("down"),
            First => nav("first"),
            Last => nav("last"),
            PageUp => nav("pageup"),
            PageDown => nav("pagedown"),
            Open => match (state.page, selection) {
                (
                    Page::Albums,
                    Selection {
                        album: Some(id), ..
                    },
                ) => view.set(View::Album(id)),
                (Page::Album, Selection { track: Some(i), .. }) => js(format!(
                    "document.querySelector('.tracks tr[data-track=\"{i}\"] .row-play')?.click();"
                )),
                _ => {}
            },
            Play => match (state.page, selection.album) {
                (Page::Albums, Some(id)) => {
                    spawn(crate::views::play_album(
                        self.client.clone(),
                        self.popups,
                        id,
                    ));
                }
                (Page::Album, _) => {
                    js("document.querySelector('.album-info .play-album')?.click();")
                }
                _ => {}
            },
            ShuffleAlbum => js("document.querySelector('.album-info .shuffle-album')?.click();"),
            Sort | ReverseSort => {
                let order = library.peek().order;
                let next = if command == Sort {
                    let i = catalog::Sort::ALL
                        .iter()
                        .position(|s| *s == order.by)
                        .unwrap_or(0);
                    catalog::Sort::ALL[(i + 1) % catalog::Sort::ALL.len()].into()
                } else {
                    catalog::SortOrder {
                        reversed: !order.reversed,
                        ..order
                    }
                };
                library.write().order = next;
                // A new order starts from the top, as the toolbar's.
                js("document.querySelector('main.page')?.scrollTo(0, 0);");
            }
            PlayPause => player.send(Player::TogglePause),
            Next => player.send(Player::Next),
            Previous => player.send(Player::Previous),
            SeekBack => player.send(Player::SeekRelative(-(SEEK.as_micros() as i64))),
            SeekForward => player.send(Player::SeekRelative(SEEK.as_micros() as i64)),
            Mute => {
                let muted = !volume.peek().muted;
                volume.write().muted = muted;
                player.send(Player::SetMuted(muted));
            }
            VolumeUp | VolumeDown => {
                let Volume { level, muted } = *volume.peek();
                let step = if command == VolumeUp { 1.0 } else { -1.0 };
                // On whole steps, so the slider's percentages stay round.
                let level = (((level / VOLUME_STEP).round() + step) * VOLUME_STEP).clamp(0.0, 1.0);
                volume.set(Volume {
                    level,
                    muted: false,
                });
                if muted {
                    player.send(Player::SetMuted(false));
                }
                player.send(Player::SetVolume(level));
                crate::volume::remember(level);
            }
            Shuffle => {
                let shuffle = self.np.peek().queue.shuffle();
                player.send(Player::SetShuffle(!shuffle));
            }
            Repeat => {
                let next = match self.np.peek().queue.repeat() {
                    Mode::Off => Mode::All,
                    Mode::All => Mode::One,
                    Mode::One => Mode::Off,
                };
                player.send(Player::SetRepeat(next));
            }
        }
    }
}

/// For the signed-in shell: listens for keys, and shows the command palette.
#[component]
pub fn Keyboard() -> Element {
    let ctx = use_ctx();
    use_hook({
        let ctx = ctx.clone();
        move || spawn(listen(ctx))
    });
    use_drop(|| js("if (window.__keys) window.__keys.sink = null;"));
    rsx! { CommandPalette {} }
}

/// Feeds keys.js's reports to [`Ctx::key`] until the shell goes.
async fn listen(ctx: Ctx) {
    loop {
        // The listener holds on to `dioxus`, so the page keeps this eval's
        // channel (see WORKAROUND(dioxus-eval-gc) in smoke.rs); if it's lost
        // anyway, listen again.
        let mut eval = dioxus::document::eval(
            "window.__keys.sink = m => dioxus.send(m); await new Promise(() => {});",
        );
        loop {
            match eval.recv::<Stroke>().await {
                Ok(stroke) => ctx.key(stroke),
                Err(e) => {
                    tracing::warn!("keyboard: lost the key channel ({e}); listening again");
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The toolbar's help button, and the help pane below it.
#[component]
pub fn HelpControl() -> Element {
    let ctx = use_ctx();
    let open = (ctx.keys.help)();
    let rows = if open {
        help_rows(&ctx.state(true))
    } else {
        Vec::new()
    };
    let (toggle, close) = (ctx.clone(), ctx.clone());
    rsx! {
        div { class: "help-control",
            button { id: "keys-help-toggle", class: "icon-button toggle",
                title: "Keyboard shortcuts (?)",
                aria_pressed: "{open}", aria_expanded: "{open}",
                onclick: move |_| toggle.run(Command::Help),
                Svg { icon: Icon::Help }
            }
            if open {
                div { class: "keys-backdrop", onclick: move |_| close.close_layers("#keys-help-toggle") }
                div { class: "keys-help", role: "dialog", aria_labelledby: "keys-help-title",
                    div { class: "keys-head",
                        h2 { id: "keys-help-title", "Keyboard shortcuts" }
                        button { id: "keys-help-close",
                            onclick: move |_| ctx.close_layers("#keys-help-toggle"),
                            "Close"
                        }
                    }
                    div { class: "keys-rows",
                        for (i, (keys, label)) in rows.into_iter().enumerate() {
                            div { key: "{i}", class: "keys-row",
                                kbd { "{keys}" }
                                span { "{label}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The commands available, filtered by what's typed (every word must match).
fn palette_commands(state: &State, query: &str) -> Vec<Entry> {
    let query = query.to_lowercase();
    commands(state)
        .into_iter()
        .filter(|entry| {
            query
                .split_whitespace()
                .all(|word| entry.2.to_lowercase().contains(word))
        })
        .collect()
}

/// soltra's command palette: type to filter, ↑↓ (or Ctrl+J/K) to pick, Enter to run.
#[component]
fn CommandPalette() -> Element {
    let ctx = use_ctx();
    let Keys {
        mut palette,
        mut palette_index,
        ..
    } = ctx.keys;
    let Some(query) = palette() else {
        return rsx! {};
    };
    let entries = palette_commands(&ctx.state(true), &query);
    let index = palette_index().min(entries.len().saturating_sub(1));
    let run = {
        let ctx = ctx.clone();
        move |command: Command| {
            ctx.close_layers("");
            ctx.run(command)
        }
    };
    let (on_key, on_close) = (ctx.clone(), ctx.clone());
    let chosen = entries.get(index).map(|entry| entry.0);
    let mut step = move |by: isize, n: usize| {
        if n > 0 {
            palette_index.set((index as isize + by).rem_euclid(n as isize) as usize);
        }
    };
    let n = entries.len();
    rsx! {
        div { class: "keys-palette-layer",
            onclick: move |_| on_close.close_layers(""),
            div { class: "keys-palette", role: "dialog", aria_label: "Command palette",
                onclick: |e| e.stop_propagation(),
                input { id: "command-query", r#type: "text", placeholder: "Search commands…",
                    value: "{query}",
                    onmounted: |e| async move { _ = e.set_focus(true).await; },
                    oninput: move |e| {
                        palette.set(Some(e.value()));
                        palette_index.set(0);
                    },
                    onkeydown: {
                        let run = run.clone();
                        move |e: KeyboardEvent| {
                            let ctrl = e.modifiers().contains(Modifiers::CONTROL);
                            match e.key() {
                                Key::Named(NamedKey::Enter) => {
                                    e.prevent_default();
                                    if let Some(command) = chosen {
                                        run(command);
                                    }
                                }
                                Key::Named(NamedKey::Escape) => {
                                    e.prevent_default();
                                    on_key.close_layers("");
                                }
                                Key::Named(NamedKey::ArrowDown) => {
                                    e.prevent_default();
                                    step(1, n);
                                }
                                Key::Named(NamedKey::ArrowUp) => {
                                    e.prevent_default();
                                    step(-1, n);
                                }
                                Key::Character(c) if ctrl && c == "j" => {
                                    e.prevent_default();
                                    step(1, n);
                                }
                                Key::Character(c) if ctrl && c == "k" => {
                                    e.prevent_default();
                                    step(-1, n);
                                }
                                _ => {}
                            }
                        }
                    },
                }
                div { class: "keys-palette-rows",
                    // A window of rows around the chosen one, as soltra's.
                    for (i, (command, keys, label)) in entries.into_iter().enumerate() {
                        if i.abs_diff(index) <= 5 {
                            button { key: "{label}", class: "keys-palette-row",
                                class: if i == index { "selected" },
                                tabindex: "-1",
                                onclick: {
                                    let run = run.clone();
                                    move |_| run(command)
                                },
                                span { "{label}" }
                                kbd { "{keys}" }
                            }
                        }
                    }
                    if n == 0 {
                        p { class: "muted", "No matching commands" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Command::*;

    fn press(key: &str) -> Stroke {
        Stroke {
            key: key.into(),
            shift: key.chars().all(char::is_uppercase) && key.len() == 1,
            ..Stroke::default()
        }
    }

    fn grid() -> State {
        State {
            albums: true,
            can_refresh: true,
            ..State::default()
        }
    }

    fn routes(stroke: &Stroke, s: &State) -> Action {
        route(stroke, s, false)
    }

    #[test]
    fn letters_navigate_the_grid() {
        let s = grid();
        assert_eq!(routes(&press("h"), &s), Action::Run(Left));
        assert_eq!(routes(&press("ArrowRight"), &s), Action::Run(Right));
        assert_eq!(routes(&press("j"), &s), Action::Run(Down));
        assert_eq!(routes(&press("G"), &s), Action::Run(Last));
        assert_eq!(routes(&press("Enter"), &s), Action::Run(Open));
        assert_eq!(routes(&press("s"), &s), Action::Run(Sort));
        assert_eq!(routes(&press("S"), &s), Action::Run(ReverseSort));
    }

    #[test]
    fn gg_goes_to_the_top() {
        let s = grid();
        assert_eq!(route(&press("g"), &s, false), Action::PendingG);
        assert_eq!(route(&press("g"), &s, true), Action::Run(First));
    }

    #[test]
    fn arrows_seek_where_they_dont_select() {
        let album = State {
            page: Page::Album,
            playing: true,
            ..grid()
        };
        assert_eq!(routes(&press("ArrowLeft"), &album), Action::Run(SeekBack));
        assert_eq!(routes(&press("l"), &album), Action::Run(SeekForward));
        let mut shift = press("ArrowRight");
        shift.shift = true;
        assert_eq!(routes(&shift, &grid()), Action::Run(SeekForward));
        assert_eq!(routes(&press("ArrowRight"), &grid()), Action::Run(Right));
    }

    #[test]
    fn typing_is_left_to_fields() {
        let s = grid();
        let typing = Stroke {
            editing: true,
            ..press("j")
        };
        assert_eq!(routes(&typing, &s), Action::Nothing);
        // Ctrl shortcuts and F-keys still work there.
        let ctrl = Stroke {
            ctrl: true,
            editing: true,
            ..press("q")
        };
        assert_eq!(routes(&ctrl, &s), Action::Run(Quit));
        // As in soltra, q quits and w shows the queue, but not from a field.
        assert_eq!(routes(&press("q"), &s), Action::Run(Quit));
        assert_eq!(routes(&press("w"), &s), Action::Run(Queue));
        let in_field = Stroke {
            editing: true,
            ..press("q")
        };
        assert_eq!(routes(&in_field, &s), Action::Nothing);
        // Down leaves the search field for the albums.
        let down = Stroke {
            editing: true,
            search: true,
            ..press("ArrowDown")
        };
        assert_eq!(routes(&down, &s), Action::Run(Down));
    }

    #[test]
    fn escape_lets_go_of_focus_before_going_back() {
        let s = State {
            page: Page::Album,
            ..grid()
        };
        let on_button = Stroke {
            control: true,
            ..press("Escape")
        };
        assert_eq!(routes(&on_button, &s), Action::Blur);
        assert_eq!(routes(&press("Escape"), &s), Action::Run(Back));
        // A selected track isn't a control: Escape goes straight back.
        let on_row = Stroke {
            track: Some(3),
            ..press("Escape")
        };
        assert_eq!(routes(&on_row, &s), Action::Run(Back));
    }

    #[test]
    fn help_takes_its_own_keys() {
        let s = State {
            help: true,
            ..grid()
        };
        assert_eq!(routes(&press("?"), &s), Action::Run(Back));
        assert_eq!(routes(&press("j"), &s), Action::ScrollHelp(70.0));
        assert_eq!(routes(&press(":"), &s), Action::Run(Palette));
        assert_eq!(routes(&press("p"), &s), Action::Nothing);
    }

    #[test]
    fn a_popup_takes_every_key() {
        let s = State {
            popup: true,
            ..grid()
        };
        assert_eq!(routes(&press("Escape"), &s), Action::Nothing);
        assert_eq!(routes(&press("?"), &s), Action::Nothing);
    }

    #[test]
    fn menus_move_with_up_and_down() {
        let s = grid();
        let down = Stroke {
            overlay: true,
            control: true,
            ..press("j")
        };
        assert_eq!(routes(&down, &s), Action::MoveInMenu(1));
        let other = Stroke {
            overlay: true,
            ..press("p")
        };
        assert_eq!(routes(&other, &s), Action::Nothing);
    }

    #[test]
    fn held_keys_repeat_only_movement() {
        let s = grid();
        let held = |key| Stroke {
            repeat: true,
            ..press(key)
        };
        assert_eq!(routes(&held("j"), &s), Action::Run(Down));
        assert_eq!(routes(&held("?"), &s), Action::Nothing);
        assert_eq!(routes(&held("Escape"), &s), Action::Nothing);
    }

    #[test]
    fn commands_follow_the_context() {
        let has = |s: &State, c| commands(s).iter().any(|e| e.0 == c);
        let s = grid();
        assert!(has(&s, Left) && has(&s, Sort) && has(&s, Refresh) && has(&s, Search));
        // Elsewhere, only what applies there.
        for page in [Page::Album, Page::Settings] {
            let elsewhere = State { page, ..grid() };
            for c in [Search, Refresh, Left, Sort, ReverseSort] {
                assert!(!has(&elsewhere, c), "{c:?} on {page:?}");
            }
        }
        assert!(!has(&s, Open), "nothing selected");
        assert!(!has(&s, PlayPause), "nothing playing");
        let selected = State {
            album_selected: true,
            ..grid()
        };
        assert!(has(&selected, Open) && has(&selected, Play));
        let loading = State::default();
        assert!(!has(&loading, Left) && !has(&loading, Refresh));
        let np = State {
            now_playing: true,
            playing: true,
            ..grid()
        };
        assert!(has(&np, Down) && !has(&np, Left) && !has(&np, Sort));
        assert!(has(&np, PlayPause) && has(&np, SeekBack));
        assert!(!has(&s, ClearQueues), "nothing to clear");
        let queues = State {
            queues: true,
            ..grid()
        };
        assert!(has(&queues, ClearQueues));
        assert!(
            !help_rows(&queues).iter().any(|r| r.1 == "Clear all queues"),
            "palette only"
        );
    }

    #[test]
    fn help_pairs_keys_and_skips_palette_only_commands() {
        let rows = help_rows(&State {
            playing: true,
            ..grid()
        });
        let labels: Vec<_> = rows.iter().map(|r| r.1).collect();
        assert!(labels.contains(&"Select album"));
        assert!(
            labels.contains(&"Open selected album"),
            "listed before anything is selected"
        );
        assert!(labels.contains(&"Next / previous track"));
        assert!(rows.contains(&("Shift+←→", "Seek ±10 seconds")));
        assert!(!labels.contains(&"Select above"));
        assert!(!labels.contains(&"Shuffle on / off"));
        let album = help_rows(&State {
            page: Page::Album,
            playing: true,
            ..grid()
        });
        assert!(album.contains(&("j/k / ↓↑", "Select track")));
        assert!(album.contains(&("h/l / ←→", "Seek ±10 seconds")));
    }

    #[test]
    fn palette_matches_every_word() {
        let s = State {
            playing: true,
            ..grid()
        };
        let found: Vec<_> = palette_commands(&s, "sort rev")
            .iter()
            .map(|e| e.0)
            .collect();
        assert_eq!(found, [ReverseSort]);
        assert_eq!(palette_commands(&s, "").len(), commands(&s).len());
    }
}
