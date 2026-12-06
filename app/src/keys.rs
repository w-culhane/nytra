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
use player::{Command as Player, Place, PlayerHandle, Repeat as Mode};
use serde::Deserialize;
use subsonic::{Client, StarKind};

use crate::catalog::{self, Catalog};
use crate::icons::{Icon, Svg};
use crate::offline::{Background, LibrarySync, Offline, Server};
use crate::queue::{Dest, Menu, Target};
use crate::volume::Volume;
use crate::{
    Library, NavHistory, NowPlaying, Popups, View, go_back, navigate, use_client, use_player,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Back,
    Help,
    Palette,
    Quit,
    Search,
    Settings,
    GoLibrary,
    GoPlaylists,
    GoToAlbum,
    GoToArtist,
    Refresh,
    SyncOffline,
    Queue,
    JumpCurrent,
    PreviousQueue,
    NextQueue,
    RemoveQueue,
    ClearQueues,
    /// Add the selection (an album, or a track) to the end of the queue,
    AddToQueue,
    /// after the current song,
    PlayNext,
    /// or to a new queue.
    AddToNewQueue,
    /// The selection's right-click menu (which can add to any queue).
    QueueMenu,
    /// Star or unstar the selection (an album, track, or queue song), or in the
    /// now playing view, the song playing.
    Favourite,
    /// Show only favourite albums in the grid, or all of them again.
    FavouritesOnly,
    /// The song selected in the queue panel: play it, remove it, remove it and
    /// everything after it, move it.
    PlaySong,
    RemoveSong,
    RemoveRest,
    MoveSongDown,
    MoveSongUp,
    /// The song selected in the now playing view's "Up next" list.
    PlayUpNext,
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
    /// Shuffle play the selected album, or the album shown.
    ShuffleAlbum,
    Sort,
    ReverseSort,
    PlayPause,
    Next,
    Previous,
    SeekBack,
    SeekForward,
    /// Seek to `n * 10%` of the current track (`0..=9`).
    SeekPercent(u8),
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
                | MoveSongDown
                | MoveSongUp
        )
    }
}

/// A command, its keys (empty: only in the palette) and what it does.
pub type Entry = (Command, &'static str, &'static str);

/// The keys that open the selection's menu, as a right-click does.
const MENU_KEYS: &str = ". / Shift+F10";

/// How far one press seeks.
const SEEK: Duration = Duration::from_secs(10);
/// How far one press turns the volume.
const VOLUME_STEP: f32 = 0.05;
/// The second key of a `g` chord (`gg`, `gl`, `ga`, `gs`, `gq`, `gn`) must come within this.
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
    /// The focused playlist card.
    #[serde(default)]
    pub playlist: Option<String>,
    /// The focused track row (its index in the album or playlist).
    #[serde(default)]
    pub track: Option<usize>,
    /// The focused queue panel row (its entry).
    #[serde(default)]
    pub entry: Option<player::EntryId>,
    /// The focused "Up next" row in the now playing view (its entry).
    #[serde(default)]
    pub up_next: Option<player::EntryId>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Albums,
    Playlists,
    Album,
    Playlist,
    Artist,
    Settings,
}

/// What the commands depend on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub page: Page,
    /// The album grid has albums (the library has loaded).
    pub albums: bool,
    pub can_refresh: bool,
    /// The offline store is available and not currently syncing.
    pub can_sync: bool,
    /// Something is in the queue.
    pub playing: bool,
    /// There are queues to clear (see `Queues::clearable`).
    pub queues: bool,
    /// More than one queue, to switch between.
    pub several_queues: bool,
    /// The queue panel is open: only then do the queue commands apply,
    pub queue_open: bool,
    /// and a song in it is selected: the keys work on the queue.
    pub queue_song: bool,
    /// The now playing view is open.
    pub now_playing: bool,
    /// An "Up next" row in the now playing view is selected.
    pub up_next_song: bool,
    pub help: bool,
    pub palette: bool,
    /// An error popup is up: it alone takes keys.
    pub popup: bool,
    pub album_selected: bool,
    pub playlist_selected: bool,
    pub playlist_editable: bool,
    pub track_selected: bool,
    /// The grid shows only favourites.
    pub favourites_only: bool,
}

impl State {
    /// ←/→ (and h/l) seek, unless they move through a card grid.
    fn arrows_seek(&self) -> bool {
        self.now_playing
            || !matches!(self.page, Page::Albums | Page::Playlists | Page::Artist)
            || self.queue_song
    }
}

/// The commands available in `s`, in the order help lists them.
pub fn commands(s: &State) -> Vec<Entry> {
    use Command::*;
    // The now playing view covers the toolbar (with help and settings) and the
    // queue panel: what they'd show would be hidden under it.
    let covered = s.now_playing;
    let mut c = vec![(Back, "Esc / Backspace / Alt+←", "Back / dismiss")];
    if !covered {
        c.push((Help, "? / F1", "Keyboard shortcuts"));
    }
    c.push((Palette, ":", "Command palette"));
    if !covered {
        c.extend([
            (Settings, ", / Ctrl+,", "Settings"),
            (Queue, "w", "Show / select / hide queue"),
        ]);
        if s.page != Page::Albums {
            c.push((GoLibrary, "gl", "Go to library"));
        }
        if s.page != Page::Playlists {
            c.push((GoPlaylists, "gp", "Go to playlists"));
        }
        c.push((
            Search,
            "/ · Ctrl+F",
            if s.page == Page::Playlists {
                "Search playlists"
            } else {
                "Search albums"
            },
        ));
        if matches!(s.page, Page::Albums | Page::Playlists) && s.can_refresh {
            c.push((Refresh, "r / F5", "Refresh library"));
        }
        if s.can_sync {
            c.push((SyncOffline, "", "Sync offline library"));
        }
    } else {
        c.push((GoLibrary, "gl", "Go to library"));
        c.push((GoPlaylists, "gp", "Go to playlists"));
    }
    let queue_open = s.queue_open && !covered;
    // Managing the queues is the open panel's: elsewhere they'd be noise.
    if queue_open && s.playing {
        c.push((JumpCurrent, "c", "Select current song in queue"));
    }
    if queue_open && s.several_queues {
        c.extend([
            (PreviousQueue, "[", "Previous queue"),
            (NextQueue, "]", "Next queue"),
        ]);
    }
    if queue_open && s.queues {
        c.extend([
            (RemoveQueue, "D", "Remove this queue"),
            (ClearQueues, "Ctrl+Shift+D", "Clear all queues"),
        ]);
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
        // Keys go to the queue panel while a song in it is selected.
        _ if s.queue_song && !covered => c.extend([
            (Down, "j / ↓", "Select next song"),
            (Up, "k / ↑", "Select previous song"),
            (First, "gg / Home", "First song"),
            (Last, "G / End", "Last song"),
            (PageDown, "Ctrl+D / Page Down", "Next page"),
            (PageUp, "Ctrl+U / Page Up", "Previous page"),
            (PlaySong, "Enter", "Play song"),
            (RemoveSong, "x / Delete", "Remove selected song"),
            (
                RemoveRest,
                "X / Shift+Delete",
                "Remove from selected song to end",
            ),
            (MoveSongDown, "J", "Move selected song down"),
            (MoveSongUp, "K", "Move selected song up"),
            (Favourite, "f", "Favourite / unfavourite selected song"),
            (GoToAlbum, "o", "Open song's album"),
            (GoToArtist, "gr", "Open song's artist"),
        ]),
        // The view covers the page, so only it scrolls / navigates up next.
        _ if s.now_playing => {
            c.extend([
                (Down, "j / ↓", "Select next up-next song"),
                (Up, "k / ↑", "Select previous up-next song"),
                (PageDown, "Ctrl+D / Page Down", "Next page"),
                (PageUp, "Ctrl+U / Page Up", "Previous page"),
                (First, "gg / Home", "First up-next song"),
                (Last, "G / End", "Last up-next song"),
            ]);
            if s.up_next_song {
                c.push((PlayUpNext, "Enter", "Play selected up-next song"));
            }
            c.extend([
                (Favourite, "f", "Favourite / unfavourite this song"),
                (GoToAlbum, "o / ga", "Open album"),
                (GoToArtist, "gr", "Open artist"),
            ]);
        }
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
                    (ShuffleAlbum, "P", "Shuffle selected album"),
                    (AddToQueue, "a", "Add selected album to queue"),
                    (PlayNext, "A", "Play selected album next"),
                    (AddToNewQueue, "N", "Add selected album to a new queue"),
                    (QueueMenu, MENU_KEYS, "Queue options for selected album"),
                    (Favourite, "f", "Favourite / unfavourite selected album"),
                    (GoToArtist, "gr", "Open selected album's artist"),
                ]);
            }
            c.extend([
                (Sort, "s", "Next sort order"),
                (ReverseSort, "S", "Reverse sort order"),
                (
                    FavouritesOnly,
                    "F",
                    if s.favourites_only {
                        "Show all albums"
                    } else {
                        "Show favourites only"
                    },
                ),
            ]);
        }
        Page::Albums => {}
        Page::Playlists => {
            c.extend([
                (Left, "h / ←", "Select left"),
                (Down, "j / ↓", "Select below"),
                (Up, "k / ↑", "Select above"),
                (Right, "l / →", "Select right"),
                (First, "gg / Home", "First playlist"),
                (Last, "G / End", "Last playlist"),
                (PageDown, "Ctrl+D / Page Down", "Next page"),
                (PageUp, "Ctrl+U / Page Up", "Previous page"),
            ]);
            if s.playlist_selected {
                c.extend([
                    (Open, "Enter", "Open selected playlist"),
                    (Play, "p", "Play selected playlist"),
                    (ShuffleAlbum, "P", "Shuffle selected playlist"),
                    (AddToQueue, "a", "Add selected playlist to queue"),
                    (PlayNext, "A", "Play selected playlist next"),
                    (AddToNewQueue, "N", "Add selected playlist to a new queue"),
                    (QueueMenu, MENU_KEYS, "Queue options for selected playlist"),
                ]);
            }
        }
        Page::Playlist => {
            c.extend([
                (Down, "j / ↓", "Select next track"),
                (Up, "k / ↑", "Select previous track"),
                (First, "gg / Home", "First track"),
                (Last, "G / End", "Last track"),
                (PageDown, "Ctrl+D / Page Down", "Next page"),
                (PageUp, "Ctrl+U / Page Up", "Previous page"),
            ]);
            if s.track_selected {
                c.extend([
                    (Open, "Enter", "Play from selected track"),
                    (AddToQueue, "a", "Add selected track to queue"),
                    (PlayNext, "A", "Play selected track next"),
                    (AddToNewQueue, "N", "Add selected track to a new queue"),
                    (QueueMenu, MENU_KEYS, "Queue options for selected track"),
                    (Favourite, "f", "Favourite / unfavourite selected track"),
                ]);
                if s.playlist_editable {
                    c.extend([
                        (RemoveSong, "x / Delete", "Remove selected track"),
                        (MoveSongDown, "J", "Move selected track down"),
                        (MoveSongUp, "K", "Move selected track up"),
                    ]);
                }
            } else {
                c.extend([
                    (AddToQueue, "a", "Add playlist to queue"),
                    (PlayNext, "A", "Play playlist next"),
                    (AddToNewQueue, "N", "Add playlist to a new queue"),
                ]);
            }
            c.extend([
                (Play, "p", "Play playlist"),
                (ShuffleAlbum, "P", "Shuffle playlist"),
            ]);
        }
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
                c.extend([
                    (Open, "Enter", "Play from selected track"),
                    (AddToQueue, "a", "Add selected track to queue"),
                    (PlayNext, "A", "Play selected track next"),
                    (AddToNewQueue, "N", "Add selected track to a new queue"),
                    (QueueMenu, MENU_KEYS, "Queue options for selected track"),
                    (Favourite, "f", "Favourite / unfavourite selected track"),
                ]);
            } else {
                c.extend([
                    (AddToQueue, "a", "Add album to queue"),
                    (PlayNext, "A", "Play album next"),
                    (AddToNewQueue, "N", "Add album to a new queue"),
                    (Favourite, "f", "Favourite / unfavourite album"),
                ]);
            }
            c.extend([
                (Play, "p", "Play album"),
                (ShuffleAlbum, "P", "Shuffle album"),
                (GoToArtist, "gr", "Open artist"),
            ]);
        }
        Page::Artist => {
            c.extend([
                (Left, "h / ←", "Select left"),
                (Down, "j / ↓", "Select below"),
                (Up, "k / ↑", "Select above"),
                (Right, "l / →", "Select right"),
                (First, "gg / Home", "First release"),
                (Last, "G / End", "Last release"),
                (PageDown, "Ctrl+D / Page Down", "Next page"),
                (PageUp, "Ctrl+U / Page Up", "Previous page"),
            ]);
            if s.album_selected {
                c.extend([
                    (Open, "Enter", "Open selected album"),
                    (Play, "p", "Play selected album"),
                    (ShuffleAlbum, "P", "Shuffle selected album"),
                    (AddToQueue, "a", "Add selected album to queue"),
                    (PlayNext, "A", "Play selected album next"),
                    (AddToNewQueue, "N", "Add selected album to a new queue"),
                    (QueueMenu, MENU_KEYS, "Queue options for selected album"),
                    (Favourite, "f", "Favourite / unfavourite selected album"),
                ]);
            } else {
                c.extend([
                    (Play, "p", "Play artist"),
                    (ShuffleAlbum, "P", "Shuffle artist"),
                    (Favourite, "f", "Favourite / unfavourite artist"),
                ]);
            }
        }
        Page::Settings => c.extend(scroll),
    }
    if s.playing {
        let (back, forward) = if s.arrows_seek() {
            ("h / ←", "l / →")
        } else {
            ("H / Shift+←", "L / Shift+→")
        };
        c.extend([
            (PlayPause, "Space", "Play / pause"),
            (Next, ">", "Next track"),
            (Previous, "<", "Previous track"),
            (SeekBack, back, "Seek back 10 seconds"),
            (SeekForward, forward, "Seek forward 10 seconds"),
            (SeekPercent(0), "0–9", "Seek to 0%–90% of track"),
            (
                NowPlaying,
                "n",
                if s.now_playing {
                    "Close now playing"
                } else {
                    "Now playing"
                },
            ),
            (Shuffle, "z", "Shuffle on / off"),
            (Repeat, "R", "Repeat: next mode"),
        ]);
        if !s.now_playing && !s.queue_song {
            c.push((GoToAlbum, "ga", "Open playing album"));
            if !c.iter().any(|e| e.0 == GoToArtist) {
                c.push((GoToArtist, "gr", "Open playing artist"));
            }
        }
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
        up_next_song: true,
        ..s.clone()
    };
    let grid = !s.now_playing && matches!(s.page, Page::Albums | Page::Artist);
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
                Down if s.now_playing => Some(("j/k / ↓↑", "Select up-next song")),
                Down if s.page == Page::Album && !s.now_playing => {
                    Some(("j/k / ↓↑", "Select track"))
                }
                Down => Some(("j/k / ↓↑", "Scroll")),
                Next => Some(("> / <", "Next / previous track")),
                SeekBack if s.arrows_seek() => Some(("h/l / ←→", "Seek ±10 seconds")),
                SeekBack => Some(("H/L / Shift+←→", "Seek ±10 seconds")),
                VolumeUp => Some(("+ / -", "Volume up / down")),
                PreviousQueue => Some(("[ / ]", "Previous / next queue")),
                NextQueue => None,
                _ => Some((keys, label)),
            }),
    );
    // With the queue panel open, its own keys, as if a song in it were selected.
    if !s.queue_open {
        return rows;
    }
    let queue = State {
        queue_song: true,
        ..s.clone()
    };
    rows.extend(
        commands(&queue)
            .into_iter()
            .filter_map(|(command, keys, label)| match command {
                PlaySong => Some((keys, label)),
                RemoveSong => Some((keys, "Remove selected song from queue")),
                RemoveRest => Some((keys, "Remove selected song and rest of queue")),
                MoveSongDown => Some(("J / K", "Move selected song down / up")),
                Favourite => Some((keys, "Favourite / unfavourite queued song")),
                GoToAlbum => Some((keys, "Open queued song's album")),
                _ => None,
            }),
    );
    rows
}

/// What a key press comes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Nothing,
    Run(Command),
    /// The first `g` of a `g` chord (`gg`, `gl`, `ga`, `gs`, `gq`, `gn`).
    PendingG,
    /// Escape leaves the focused field or control before it navigates.
    Blur,
    /// Up and down through an open menu.
    MoveInMenu(i32),
    /// Jump to first (`true`) or last (`false`) item in an open menu.
    JumpInMenu(bool),
    /// Left in an open menu: back from the queues to pick from.
    MenuBack,
    /// Right in an open menu: into the queues to pick from, if focused on it.
    MenuForward,
    ScrollHelp(f64),
    /// Jump help scroll to top (`true`) or bottom (`false`).
    ScrollHelpTo(bool),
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
        if g_recent && plain && key == "g" && !stroke.repeat {
            return Action::ScrollHelpTo(true);
        }
        return match (key, stroke.ctrl) {
            ("j" | "ArrowDown", false) => Action::ScrollHelp(70.0),
            ("k" | "ArrowUp", false) => Action::ScrollHelp(-70.0),
            ("PageDown", false) | ("d", true) => Action::ScrollHelp(400.0),
            ("PageUp", false) | ("u", true) => Action::ScrollHelp(-400.0),
            ("Home", false) => Action::ScrollHelpTo(true),
            ("G" | "End", false) => Action::ScrollHelpTo(false),
            ("g", false) if !stroke.repeat => Action::PendingG,
            (":", false) if !stroke.repeat => Action::Run(Palette),
            _ => Action::Nothing,
        };
    }
    // The palette's field takes its own keys.
    if s.palette {
        return Action::Nothing;
    }
    // `g` chords (gg, gl, ga, gr, gs, gq, gn) when not editing or in an overlay.
    if g_recent && plain && !stroke.editing && !stroke.overlay && !stroke.repeat {
        match key {
            "g" => return Action::Run(First),
            "l" => return Action::Run(GoLibrary),
            "p" => return Action::Run(GoPlaylists),
            "a" => return Action::Run(GoToAlbum),
            "r" => return Action::Run(GoToArtist),
            "s" => return Action::Run(Settings),
            "q" => return Action::Run(Queue),
            "n" => return Action::Run(NowPlaying),
            _ => {}
        }
    }
    let ctrl = stroke.ctrl && !stroke.alt && !stroke.meta;
    let mut command = if ctrl {
        match key.to_lowercase().as_str() {
            // Clearing every queue takes the harder chord.
            "d" if stroke.shift => Some(ClearQueues),
            "f" => Some(Search),
            "," => Some(Settings),
            "d" => Some(PageDown),
            "u" => Some(PageUp),
            "q" => Some(Quit),
            "r" => Some(Refresh),
            // Down from the search field moves on to the albums.
            "j" | "n" if stroke.search => Some(Down),
            _ => None,
        }
    } else if stroke.alt && !stroke.ctrl && !stroke.meta && key == "ArrowLeft" {
        Some(Back)
    } else if plain {
        match key {
            "F1" => Some(Help),
            "F5" => Some(Refresh),
            // Down or Enter from the search field moves on to the albums.
            "ArrowDown" | "Enter" if stroke.search => Some(Down),
            _ => None,
        }
    } else {
        None
    };
    if command.is_none() && plain && !stroke.editing {
        let arrows_seek = s.arrows_seek();
        command = match key {
            "Backspace" if !stroke.repeat => Some(Back),
            "Enter" if s.queue_song && !s.now_playing => Some(PlaySong),
            "Enter" if s.now_playing && s.up_next_song => Some(PlayUpNext),
            "Delete" if stroke.shift && s.queue_song && !s.now_playing => Some(RemoveRest),
            "X" if s.queue_song && !s.now_playing => Some(RemoveRest),
            "x" | "Delete"
                if (s.queue_song
                    || (s.page == Page::Playlist && s.track_selected && s.playlist_editable))
                    && !s.now_playing =>
            {
                Some(RemoveSong)
            }
            "J" if (s.queue_song
                || (s.page == Page::Playlist && s.track_selected && s.playlist_editable))
                && !s.now_playing =>
            {
                Some(MoveSongDown)
            }
            "K" if (s.queue_song
                || (s.page == Page::Playlist && s.track_selected && s.playlist_editable))
                && !s.now_playing =>
            {
                Some(MoveSongUp)
            }
            "a" => Some(AddToQueue),
            "A" => Some(PlayNext),
            "N" => Some(AddToNewQueue),
            "f" => Some(Favourite),
            "F" => Some(FavouritesOnly),
            "c" => Some(JumpCurrent),
            "o" => Some(GoToAlbum),
            "[" => Some(PreviousQueue),
            "]" => Some(NextQueue),
            "D" => Some(RemoveQueue),
            "." | "ContextMenu" => Some(QueueMenu),
            "F10" if stroke.shift => Some(QueueMenu),
            "?" => Some(Help),
            ":" => Some(Palette),
            "/" => Some(Search),
            "," => Some(Settings),
            "q" if !stroke.repeat => Some(Quit),
            "w" => Some(Queue),
            "r" => Some(Refresh),
            "R" => Some(Repeat),
            "z" => Some(Shuffle),
            "n" => Some(NowPlaying),
            "p" => Some(Play),
            "P" => Some(ShuffleAlbum),
            "s" => Some(Sort),
            "S" => Some(ReverseSort),
            "m" => Some(Mute),
            "+" | "=" => Some(VolumeUp),
            "-" => Some(VolumeDown),
            ">" => Some(Next),
            "<" => Some(Previous),
            " " => Some(PlayPause),
            "H" => Some(SeekBack),
            "L" => Some(SeekForward),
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
            "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" if !stroke.repeat => {
                Some(SeekPercent(key.as_bytes()[0] - b'0'))
            }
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
            Some(First) if !stroke.editing => Action::JumpInMenu(true),
            Some(Last) if !stroke.editing => Action::JumpInMenu(false),
            Some(Left | SeekBack) if !stroke.editing => Action::MenuBack,
            Some(Right | SeekForward) if !stroke.editing => Action::MenuForward,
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
    playlist: Option<crate::playlists::PlaylistId>,
    track: Option<usize>,
    entry: Option<player::EntryId>,
    up_next: Option<player::EntryId>,
}

/// What the add commands act on: an album, a playlist, or one of their tracks (by index).
#[derive(Debug, Clone, PartialEq)]
enum Pick {
    Album(String),
    Track(String, usize),
    Playlist(crate::playlists::PlaylistId),
    PlaylistTrack(crate::playlists::PlaylistId, usize),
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
    history: NavHistory,
    library: Signal<Library>,
    playlist_query: crate::playlists::PlaylistQuery,
    playlist_cache: crate::playlists::PlaylistCache,
    playlist_dialogs: crate::playlists::PlaylistDialogs,
    catalog: Signal<Catalog>,
    order: crate::views::AlbumOrder,
    np: Signal<NowPlaying>,
    queues: Signal<crate::queues::Queues>,
    np_open: Signal<bool>,
    queue_open: Signal<bool>,
    volume: Signal<Volume>,
    menus: crate::queue::Menus,
    toasts: crate::queue::Toasts,
    popups: Popups,
    offline: Offline,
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
        history: use_context(),
        library: use_context(),
        playlist_query: use_context(),
        playlist_cache: use_context(),
        playlist_dialogs: use_context(),
        catalog: use_context(),
        order: use_context(),
        np: use_context(),
        queues: use_context(),
        np_open: use_context::<crate::now_playing::NowPlayingOpen>().0,
        queue_open: use_context::<crate::queue::QueueOpen>().0,
        volume: use_context(),
        menus: use_context(),
        toasts: use_context(),
        popups: use_context(),
        offline: crate::offline::use_offline(),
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
    /// Where album `id` is in the grid, if it's shown.
    fn album_index(&self, id: &str) -> Option<usize> {
        let Catalog::Ready(albums) = &*self.catalog.peek() else {
            return None;
        };
        self.order.0.peek().iter().position(|&i| albums[i].id == id)
    }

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
        let refreshing = *get!(self.server.refreshing);
        let sync_running = get!(self.sync.state).running();
        let selection = get!(self.keys.selection);
        let now_playing = *get!(self.np_open);
        let queue_open = *get!(self.queue_open);
        State {
            page: match *get!(self.view) {
                View::Albums => Page::Albums,
                View::Playlists => Page::Playlists,
                View::Album(_) => Page::Album,
                View::Playlist(_) => Page::Playlist,
                View::Artist(_) => Page::Artist,
                View::Settings => Page::Settings,
            },
            albums: matches!(*catalog, Catalog::Ready(_)),
            can_refresh: !loading && !refreshing && !sync_running,
            can_sync: self.offline.store().is_some() && !refreshing && !sync_running,
            playing: get!(self.np).track.is_some(),
            queues: get!(self.queues).clearable(get!(self.np).queue.len()),
            several_queues: get!(self.queues).slots().len() > 1,
            queue_open,
            queue_song: selection.entry.is_some() && queue_open && !now_playing,
            now_playing,
            up_next_song: selection.up_next.is_some() && now_playing,
            help: *get!(self.keys.help),
            palette: get!(self.keys.palette).is_some(),
            popup: get!(self.popups).is_some() || get!(self.playlist_dialogs.0).is_some(),
            album_selected: selection.album.is_some(),
            playlist_selected: selection.playlist.is_some(),
            playlist_editable: !*get!(self.server.unreachable)
                && match &*get!(self.view) {
                    View::Playlist(crate::playlists::PlaylistId::Server(id)) => {
                        get!(self.playlist_cache.0).as_ref().is_none_or(|list| {
                            list.iter().find(|p| p.id == *id).is_none_or(|p| {
                                crate::playlists::can_edit(p, &self.client.login().username)
                            })
                        })
                    }
                    _ => false,
                },
            track_selected: selection.track.is_some(),
            favourites_only: get!(self.library).favourites,
        }
    }

    fn key(&self, stroke: Stroke) {
        let mut keys = self.keys;
        if !*keys.help.peek() && keys.palette.peek().is_none() {
            keys.selection.set(Selection {
                album: stroke.album.clone(),
                playlist: stroke
                    .playlist
                    .as_deref()
                    .and_then(crate::playlists::PlaylistId::from_dom_key),
                track: stroke.track,
                entry: stroke.entry,
                up_next: stroke.up_next,
            });
        }
        let g_recent = keys.pending_g.take().is_some_and(|at| at.elapsed() < GG);
        match route(&stroke, &self.state(false), g_recent) {
            Action::Nothing => {}
            Action::Run(command) => self.run(command),
            Action::PendingG => keys.pending_g.set(Some(Instant::now())),
            Action::Blur => js("document.activeElement?.blur();"),
            Action::MoveInMenu(step) => js(format!("window.__keys.overlay({step});")),
            Action::JumpInMenu(first) => js(format!(
                "window.__keys.overlayEdge({});",
                if first { "true" } else { "false" }
            )),
            Action::MenuBack => {
                self.menus.back();
            }
            Action::MenuForward => js(
                "if (document.activeElement?.matches?.('.context-menu :is(.pick-queue-item, .pick-playlist-item)')) \
                 document.activeElement.click();",
            ),
            Action::ScrollHelp(dy) => js(format!(
                "document.querySelector('.keys-help .keys-rows')?.scrollBy(0, {dy});"
            )),
            Action::ScrollHelpTo(top) => js(if top {
                "document.querySelector('.keys-help .keys-rows')?.scrollTo(0, 0);"
            } else {
                "const r = document.querySelector('.keys-help .keys-rows'); if (r) r.scrollTop = r.scrollHeight;"
            }),
        }
    }

    /// What the add commands act on: the selected album in the grid; on an
    /// album page, the selected track, or else the album.
    fn pick(&self, state: &State, selection: &Selection) -> Option<Pick> {
        if state.now_playing || state.queue_song {
            return None;
        }
        match (state.page, &*self.view.peek()) {
            (Page::Albums | Page::Artist, _) => selection.album.clone().map(Pick::Album),
            (Page::Playlists, _) => selection.playlist.clone().map(Pick::Playlist),
            (Page::Album, View::Album(id)) => Some(match selection.track {
                Some(i) => Pick::Track(id.clone(), i),
                None => Pick::Album(id.clone()),
            }),
            (Page::Playlist, View::Playlist(id)) => Some(match selection.track {
                Some(i) => Pick::PlaylistTrack(id.clone(), i),
                None => Pick::Playlist(id.clone()),
            }),
            _ => None,
        }
    }

    /// Track `i` of album `id`, saying why not if it can't be loaded.
    async fn track(&self, id: &str, i: usize) -> Option<(subsonic::Song, Offline)> {
        let offline = try_consume_context::<Offline>().unwrap_or_default();
        match crate::offline::load_album(&self.client, &offline, Some(self.server), id).await {
            Ok(mut a) => (i < a.song.len()).then(|| (a.song.swap_remove(i), offline)),
            Err(e) => {
                crate::show_popup(
                    self.popups,
                    crate::Popup::load("Couldn't load this album", &e),
                );
                None
            }
        }
    }

    /// Track `i` of playlist `id`, saying why not if it can't be loaded.
    async fn playlist_track(
        &self,
        id: &crate::playlists::PlaylistId,
        i: usize,
    ) -> Option<(subsonic::Song, Offline)> {
        let offline = try_consume_context::<Offline>().unwrap_or_default();
        match crate::offline::load_playlist_by_id(&self.client, &offline, Some(self.server), id)
            .await
        {
            Ok(mut p) => (i < p.entry.len()).then(|| (p.entry.swap_remove(i), offline)),
            Err(e) => {
                crate::show_popup(
                    self.popups,
                    crate::Popup::load("Couldn't load this playlist", &e),
                );
                None
            }
        }
    }

    /// Stars or unstars `pick`.
    async fn favourite(self, pick: Pick) {
        match pick {
            Pick::Album(id) => crate::favourites::toggle(StarKind::Album, id, None),
            Pick::Track(id, i) => {
                if let Some((song, _)) = self.track(&id, i).await {
                    crate::favourites::toggle(StarKind::Song, song.id, Some(id));
                }
            }
            Pick::PlaylistTrack(id, i) => {
                if let Some((song, _)) = self.playlist_track(&id, i).await {
                    crate::favourites::toggle(StarKind::Song, song.id, song.album_id);
                }
            }
            Pick::Playlist(_) => {}
        }
    }

    /// Adds `pick` to `dest`, or with `None`, opens its menu at the selection
    /// (as right-clicking it would).
    async fn add(self, pick: Pick, dest: Option<Dest>) {
        let target = match pick {
            Pick::Album(id) => {
                let name = match &*self.catalog.peek() {
                    Catalog::Ready(albums) => {
                        albums.iter().find(|a| a.id == id).map(|a| a.name.clone())
                    }
                    _ => None,
                };
                Target::Album {
                    name: name.unwrap_or_else(|| "album".into()),
                    id,
                }
            }
            Pick::Playlist(id) => {
                let name = match &id {
                    crate::playlists::PlaylistId::Favourites => Some("Favourites".to_owned()),
                    crate::playlists::PlaylistId::Server(server_id) => {
                        self.playlist_cache.0.peek().as_ref().and_then(|list| {
                            list.iter()
                                .find(|p| p.id == *server_id)
                                .map(|p| p.name.clone())
                        })
                    }
                };
                Target::Playlist {
                    name: name.unwrap_or_else(|| "playlist".into()),
                    id,
                }
            }
            Pick::Track(id, i) => {
                let Some((song, offline)) = self.track(&id, i).await else {
                    return;
                };
                Target::Tracks {
                    tracks: crate::offline::to_tracks(
                        &self.client,
                        &offline,
                        std::slice::from_ref(&song),
                    ),
                    name: song.title.clone(),
                    from: Some(crate::queue::PlayFrom::Album {
                        album: id,
                        index: i,
                    }),
                }
            }
            Pick::PlaylistTrack(id, i) => {
                let Some((song, offline)) = self.playlist_track(&id, i).await else {
                    return;
                };
                Target::Tracks {
                    tracks: crate::offline::to_tracks(
                        &self.client,
                        &offline,
                        std::slice::from_ref(&song),
                    ),
                    name: song.title.clone(),
                    from: Some(crate::queue::PlayFrom::Playlist {
                        playlist: id,
                        index: i,
                    }),
                }
            }
        };
        match dest {
            Some(dest) => {
                crate::queue::add(
                    self.client,
                    self.player,
                    self.popups,
                    self.toasts,
                    target,
                    dest,
                )
                .await;
            }
            None => {
                // Where the selection is: by its left edge, halfway down.
                let at = dioxus::document::eval(
                    "const r = document.activeElement?.getBoundingClientRect(); \
                     return r ? [r.left + Math.min(r.width / 2, 48), r.top + r.height / 2] : [64, 64];",
                )
                .join::<(f64, f64)>()
                .await
                .unwrap_or((64.0, 64.0));
                js("window.__keys.menuOpened();");
                let mut menus = self.menus.0;
                menus.set(Some(Menu {
                    x: at.0,
                    y: at.1,
                    target,
                    submenu: None,
                }));
            }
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
        let allowed = commands(&state).iter().any(|entry| {
            entry.0 == command || matches!((entry.0, command), (SeekPercent(_), SeekPercent(_)))
        });
        if !allowed {
            return;
        }
        let mut keys = self.keys;
        let (view, history, mut library) = (self.view, self.history, self.library);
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
                    // Out of the queues to pick from first, then closed.
                    if !self.menus.back() {
                        menu.set(None);
                    }
                } else if state.queue_song {
                    // Out of the queue panel, back to the page.
                    js("window.__keys.leaveQueue();");
                } else if state.now_playing {
                    np_open.set(false);
                    js("window.__keys.restoreNp();");
                } else {
                    let current = view.peek().clone();
                    match current {
                        View::Album(id) => {
                            let dest = go_back(view, history);
                            if dest == View::Albums {
                                // Back on the album you opened, wherever it is
                                // in the grid (only those in view are rendered).
                                let index = self.album_index(&id);
                                js(format!(
                                    "window.__keys.focusAlbum({id:?}, {});",
                                    index.map_or("null".to_owned(), |i| i.to_string())
                                ));
                            }
                        }
                        View::Playlist(_) | View::Artist(_) | View::Settings => {
                            go_back(view, history);
                        }
                        View::Playlists if !self.playlist_query.0.peek().is_empty() => {
                            let mut q = self.playlist_query.0;
                            q.write().clear();
                        }
                        View::Playlists => {}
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
            Search => {
                if !matches!(*view.peek(), View::Albums | View::Playlists) {
                    js("window.__grid?.returnNow();");
                    navigate(view, history, View::Albums);
                }
                js("window.__keys.focusSearch();");
            }
            Settings => {
                np_open.set(false);
                if *view.peek() == View::Settings {
                    js("window.__grid?.returnNow();");
                    navigate(view, history, View::Albums);
                } else {
                    navigate(view, history, View::Settings);
                }
            }
            GoLibrary => {
                np_open.set(false);
                if *view.peek() != View::Albums {
                    let from_album = match view.peek().clone() {
                        View::Album(id) => Some(id),
                        _ => None,
                    };
                    js("window.__grid?.returnNow();");
                    navigate(view, history, View::Albums);
                    if let Some(id) = from_album {
                        let index = self.album_index(&id);
                        js(format!(
                            "window.__keys.focusAlbum({id:?}, {});",
                            index.map_or("null".to_owned(), |i| i.to_string())
                        ));
                    }
                }
            }
            GoPlaylists => {
                np_open.set(false);
                if *view.peek() != View::Playlists {
                    navigate(view, history, View::Playlists);
                }
            }
            GoToAlbum => {
                let album_id = if state.queue_song && !state.now_playing {
                    selection.entry.and_then(|id| {
                        self.np
                            .peek()
                            .queue
                            .get(id)
                            .and_then(|e| e.track.song.album_id.clone())
                    })
                } else {
                    self.np
                        .peek()
                        .track
                        .as_ref()
                        .and_then(|t| t.song.album_id.clone())
                };
                if let Some(id) = album_id {
                    np_open.set(false);
                    navigate(view, history, View::Album(id));
                }
            }
            GoToArtist => {
                let album_artist = |album_id: &str| -> Option<String> {
                    if let Catalog::Ready(albums) = &*self.catalog.peek()
                        && let Some(id) = albums
                            .iter()
                            .find(|a| a.id == album_id)
                            .and_then(|a| a.artist_id.clone())
                    {
                        return Some(id);
                    }
                    self.offline
                        .store()
                        .and_then(|s| s.album(album_id).ok().flatten())
                        .and_then(|a| a.album.artist_id)
                };
                let artist_id = if state.queue_song && !state.now_playing {
                    selection.entry.and_then(|id| {
                        self.np
                            .peek()
                            .queue
                            .get(id)
                            .and_then(|e| e.track.song.artist_id.clone())
                    })
                } else if state.now_playing {
                    self.np
                        .peek()
                        .track
                        .as_ref()
                        .and_then(|t| t.song.artist_id.clone())
                } else if state.page == Page::Albums
                    && let Some(id) = selection.album.as_deref()
                {
                    album_artist(id)
                } else if let View::Album(id) = view.peek().clone() {
                    album_artist(&id)
                } else {
                    self.np
                        .peek()
                        .track
                        .as_ref()
                        .and_then(|t| t.song.artist_id.clone())
                };
                if let Some(id) = artist_id {
                    np_open.set(false);
                    navigate(view, history, View::Artist(id));
                }
            }
            Refresh => self.background.spawn(catalog::refresh(
                self.client.clone(),
                self.catalog,
                self.popups,
            )),
            SyncOffline => self.background.spawn(crate::offline::run_sync(
                self.client.clone(),
                self.offline.clone(),
                self.sync,
                self.server,
                self.catalog,
                crate::offline::SyncTrigger::Manual,
            )),
            // Opens the panel with the current song selected; with the panel
            // open, selects it; with a song in it selected (or nothing to
            // select), closes it.
            Queue => {
                if !state.queue_open {
                    queue_open.set(true);
                    js("window.__keys.enterQueue();");
                } else if state.queue_song || self.np.peek().queue.is_empty() {
                    queue_open.set(false);
                    if state.queue_song {
                        js("window.__keys.leaveQueue();");
                    }
                } else {
                    js("window.__keys.enterQueue();");
                }
            }
            JumpCurrent => js("window.__keys.enterQueue();"),
            PreviousQueue | NextQueue => {
                let step = if command == NextQueue { 1 } else { -1 };
                let to = self.queues.peek().neighbour(step);
                if let Some(id) = to {
                    crate::queues::switch_to(id);
                }
            }
            RemoveQueue => {
                let id = self.queues.peek().active();
                crate::queues::remove(id);
            }
            ClearQueues => crate::queues::clear_all(),
            AddToQueue | PlayNext | AddToNewQueue | QueueMenu => {
                let Some(pick) = self.pick(&state, &selection) else {
                    return;
                };
                let dest = match command {
                    AddToQueue => Some(Dest::Played(Place::End)),
                    PlayNext => Some(Dest::Played(Place::Next)),
                    AddToNewQueue => Some(Dest::New),
                    _ => None,
                };
                spawn(self.clone().add(pick, dest));
            }
            Favourite if state.now_playing => {
                if let Some(t) = self.np.peek().track.clone() {
                    crate::favourites::toggle(StarKind::Song, t.song.id, t.song.album_id);
                }
            }
            Favourite if state.queue_song => {
                if let Some(song) = selection
                    .entry
                    .and_then(|id| self.np.peek().queue.get(id).map(|e| e.track.song.clone()))
                {
                    crate::favourites::toggle(StarKind::Song, song.id, song.album_id);
                }
            }
            Favourite => {
                if let Some(pick) = self.pick(&state, &selection) {
                    spawn(self.clone().favourite(pick));
                } else if let View::Artist(id) = view.peek().clone() {
                    crate::favourites::toggle(StarKind::Artist, id, None);
                }
            }
            FavouritesOnly => {
                let only = library.peek().favourites;
                library.write().favourites = !only;
                js("document.querySelector('main.page')?.scrollTo(0, 0);");
            }
            PlayUpNext => {
                if let Some(id) = selection.up_next {
                    player.send(Player::Jump(id));
                }
            }
            PlaySong | RemoveSong | RemoveRest | MoveSongDown | MoveSongUp => {
                if !state.queue_song
                    && state.page == Page::Playlist
                    && let (
                        View::Playlist(crate::playlists::PlaylistId::Server(pl_id)),
                        Some(index),
                    ) = (view.peek().clone(), selection.track)
                {
                    match command {
                        RemoveSong => {
                            spawn(crate::playlists::remove_playlist_song(
                                self.client.clone(),
                                self.popups,
                                self.toasts,
                                pl_id,
                                index,
                            ));
                        }
                        MoveSongDown | MoveSongUp => {
                            let client = self.client.clone();
                            let offline = self.offline.clone();
                            let server = self.server;
                            let popups = self.popups;
                            let down = command == MoveSongDown;
                            spawn(async move {
                                let Ok(mut pl) = crate::offline::load_playlist(
                                    &client,
                                    &offline,
                                    Some(server),
                                    &pl_id,
                                )
                                .await
                                else {
                                    return;
                                };
                                let to = if down {
                                    (index + 1).min(pl.entry.len().saturating_sub(1))
                                } else {
                                    index.saturating_sub(1)
                                };
                                if crate::playlists::move_entry(&mut pl.entry, index, to) {
                                    let song_ids: Vec<String> =
                                        pl.entry.iter().map(|s| s.id.clone()).collect();
                                    crate::playlists::reorder_playlist_songs(
                                        client, popups, pl_id, song_ids,
                                    )
                                    .await;
                                    js(format!(
                                        "window.__keys.focus('.tracks tr[data-track=\"{to}\"]');"
                                    ));
                                }
                            });
                        }
                        _ => {}
                    }
                    return;
                }
                let Some(id) = selection.entry else {
                    return;
                };
                let queue = self.np.peek().queue.clone();
                let entries = queue.entries();
                let Some(at) = entries.iter().position(|e| e.id == id) else {
                    return;
                };
                match command {
                    PlaySong => player.send(Player::Jump(id)),
                    RemoveSong => {
                        // The selection moves on to the next song (or the one
                        // before, at the end).
                        let next = entries
                            .get(at + 1)
                            .or(at.checked_sub(1).and_then(|i| entries.get(i)));
                        player.send(Player::Remove(vec![id]));
                        match next {
                            Some(e) => js(format!("window.__keys.focusEntry({}, -1);", e.id)),
                            None => js("window.__keys.leaveQueue();"),
                        }
                    }
                    RemoveRest => {
                        let ids: Vec<_> = entries[at..].iter().map(|e| e.id).collect();
                        let prev = at.checked_sub(1).and_then(|i| entries.get(i));
                        player.send(Player::Remove(ids));
                        match prev {
                            Some(e) => js(format!("window.__keys.focusEntry({}, -1);", e.id)),
                            None => js("window.__keys.leaveQueue();"),
                        }
                    }
                    _ => {
                        let to = if command == MoveSongDown {
                            (at + 1).min(entries.len() - 1)
                        } else {
                            at.saturating_sub(1)
                        };
                        if to != at {
                            player.send(Player::Move { id, to });
                            js(format!("window.__keys.focusEntry({id}, {to});"));
                        }
                    }
                }
            }
            NowPlaying => {
                if *np_open.peek() {
                    np_open.set(false);
                    js("window.__keys.restoreNp();");
                } else {
                    js("window.__keys.saveNp();");
                    np_open.set(true);
                }
            }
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
                    Page::Albums | Page::Artist,
                    Selection {
                        album: Some(id), ..
                    },
                ) => navigate(view, history, View::Album(id)),
                (
                    Page::Playlists,
                    Selection {
                        playlist: Some(id), ..
                    },
                ) => navigate(view, history, View::Playlist(id)),
                (Page::Album | Page::Playlist, Selection { track: Some(i), .. }) => js(format!(
                    "document.querySelector('.tracks tr[data-track=\"{i}\"] .row-play')?.click();"
                )),
                _ => {}
            },
            Play | ShuffleAlbum => {
                let shuffle = command == ShuffleAlbum;
                match (state.page, selection.album, selection.playlist) {
                    (Page::Albums | Page::Artist, Some(id), _) => {
                        spawn(crate::views::play_album(
                            self.client.clone(),
                            self.popups,
                            id,
                            shuffle,
                        ));
                    }
                    (Page::Playlists, _, Some(id)) => {
                        spawn(crate::views::play_playlist(
                            self.client.clone(),
                            self.popups,
                            id,
                            shuffle,
                        ));
                    }
                    (Page::Album | Page::Playlist, _, _) => js(if shuffle {
                        "document.querySelector('.album-info .shuffle-album')?.click();"
                    } else {
                        "document.querySelector('.album-info .play-album')?.click();"
                    }),
                    (Page::Artist, None, _) => js(if shuffle {
                        "document.querySelector('.artist-info .shuffle-artist')?.click();"
                    } else {
                        "document.querySelector('.artist-info .play-artist')?.click();"
                    }),
                    _ => {}
                }
            }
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
            SeekPercent(n) => {
                let dur = self
                    .np
                    .peek()
                    .track
                    .as_ref()
                    .and_then(|t| t.song.duration)
                    .unwrap_or(0);
                let target = Duration::from_secs_f64(f64::from(dur) * f64::from(n.min(9)) / 10.0);
                player.send(Player::Seek(target));
            }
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
                            let shift = e.modifiers().contains(Modifiers::SHIFT);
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
                                Key::Named(NamedKey::Tab) => {
                                    e.prevent_default();
                                    step(if shift { -1 } else { 1 }, n);
                                }
                                Key::Character(c) if ctrl && (c == "j" || c == "n") => {
                                    e.prevent_default();
                                    step(1, n);
                                }
                                Key::Character(c) if ctrl && (c == "k" || c == "p") => {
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
        let left = Stroke {
            overlay: true,
            control: true,
            ..press("ArrowLeft")
        };
        assert_eq!(routes(&left, &s), Action::MenuBack);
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
        // Elsewhere, only what applies there (Search works from every page).
        for page in [Page::Album, Page::Settings] {
            let elsewhere = State { page, ..grid() };
            assert!(has(&elsewhere, Search), "Search on {page:?}");
            assert!(has(&elsewhere, GoLibrary), "GoLibrary on {page:?}");
            for c in [Refresh, Left, Sort, ReverseSort] {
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
        // Help, settings and the queue panel are hidden under the view.
        let np_queue = State {
            queue_open: true,
            queue_song: true,
            queues: true,
            several_queues: true,
            ..np.clone()
        };
        for c in [
            Help,
            Settings,
            Queue,
            NextQueue,
            ClearQueues,
            PlaySong,
            RemoveSong,
        ] {
            assert!(!has(&np_queue, c), "{c:?} under now playing");
        }
        assert!(has(&np_queue, Palette) && has(&np_queue, Down) && has(&np_queue, Back));
        assert!(!has(&s, ClearQueues), "nothing to clear");
        let queues = State {
            queues: true,
            ..grid()
        };
        assert!(!has(&queues, ClearQueues), "the queue panel hidden");
        let queues = State {
            queue_open: true,
            ..queues
        };
        assert!(has(&queues, ClearQueues));
        let rows = help_rows(&queues);
        assert!(rows.contains(&("D", "Remove this queue")));
        assert!(rows.contains(&("Ctrl+Shift+D", "Clear all queues")));
    }

    #[test]
    fn help_pairs_keys_and_skips_palette_only_commands() {
        let rows = help_rows(&State {
            playing: true,
            can_sync: true,
            ..grid()
        });
        let labels: Vec<_> = rows.iter().map(|r| r.1).collect();
        assert!(labels.contains(&"Select album"));
        assert!(
            labels.contains(&"Open selected album"),
            "listed before anything is selected"
        );
        assert!(labels.contains(&"Next / previous track"));
        assert!(rows.contains(&("H/L / Shift+←→", "Seek ±10 seconds")));
        assert!(rows.contains(&("z", "Shuffle on / off")));
        assert!(rows.contains(&("R", "Repeat: next mode")));
        assert!(rows.contains(&("0–9", "Seek to 0%–90% of track")));
        assert!(!labels.contains(&"Select above"));
        assert!(!labels.contains(&"Sync offline library"));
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

    #[test]
    fn queue_keys_work_on_the_selected_song() {
        let s = State {
            queue_open: true,
            queue_song: true,
            playing: true,
            ..grid()
        };
        assert_eq!(routes(&press("Enter"), &s), Action::Run(PlaySong));
        assert_eq!(routes(&press("x"), &s), Action::Run(RemoveSong));
        assert_eq!(routes(&press("Delete"), &s), Action::Run(RemoveSong));
        assert_eq!(routes(&press("X"), &s), Action::Run(RemoveRest));
        let shift_del = Stroke {
            shift: true,
            ..press("Delete")
        };
        assert_eq!(routes(&shift_del, &s), Action::Run(RemoveRest));
        assert_eq!(routes(&press("D"), &s), Action::Run(RemoveQueue));
        let chord = Stroke {
            ctrl: true,
            ..press("D")
        };
        assert_eq!(routes(&chord, &s), Action::Run(ClearQueues));
        let page_down = Stroke {
            ctrl: true,
            ..press("d")
        };
        assert_eq!(routes(&page_down, &s), Action::Run(PageDown));
        assert_eq!(routes(&press("J"), &s), Action::Run(MoveSongDown));
        assert_eq!(routes(&press("K"), &s), Action::Run(MoveSongUp));
        // Up and down through the queue; left and right seek, as off the grid.
        assert_eq!(routes(&press("j"), &s), Action::Run(Down));
        assert_eq!(routes(&press("l"), &s), Action::Run(SeekForward));
        // Moving holds; removing doesn't.
        let held = |key: &str| Stroke {
            repeat: true,
            ..press(key)
        };
        assert_eq!(routes(&held("J"), &s), Action::Run(MoveSongDown));
        assert_eq!(routes(&held("x"), &s), Action::Nothing);
        assert_eq!(routes(&held("X"), &s), Action::Nothing);
        let has = |s: &State, c| commands(s).iter().any(|e| e.0 == c);
        for c in [PlaySong, RemoveSong, RemoveRest, MoveSongDown, MoveSongUp] {
            assert!(has(&s, c), "{c:?}");
            assert!(!has(&grid(), c), "{c:?} without a song selected");
        }
        // The page's own keys wait until you leave the queue.
        assert!(!has(&s, Left) && !has(&s, Sort) && !has(&s, AddToQueue));
        // Off the queue, Enter and the capitals are the page's again.
        assert_eq!(routes(&press("Enter"), &grid()), Action::Run(Open));
        assert_eq!(routes(&press("K"), &grid()), Action::Nothing);
    }

    /// keys.js reports only the keys it lists (claiming them before the
    /// webview acts on them), so a key bound here but missing there never
    /// arrives.
    #[test]
    fn keys_js_reports_every_bound_key() {
        const JS: &str = include_str!("../assets/keys.js");
        let listed = |set: &str| -> Vec<&str> {
            let start = JS.find(&format!("const {set} = new Set([")).expect(set);
            let list = &JS[start..start + JS[start..].find("]);").expect(set)];
            list.split('\'').skip(1).step_by(2).collect()
        };
        let (plain, ctrl) = (listed("PLAIN"), listed("CTRL"));
        let named = [
            "Escape",
            "Enter",
            "Tab",
            "Backspace",
            "Delete",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "ArrowLeft",
            "ArrowRight",
            "ArrowUp",
            "ArrowDown",
            "ContextMenu",
            "F1",
            "F5",
            "F10",
        ];
        let printable: Vec<String> = (' '..='~').map(String::from).collect();
        let keys = printable.iter().map(String::as_str).chain(named);
        // Between them, every command is available in one of these.
        let everything = State {
            albums: true,
            can_refresh: true,
            playing: true,
            queues: true,
            several_queues: true,
            queue_open: true,
            album_selected: true,
            ..State::default()
        };
        let states = [
            everything.clone(),
            State {
                page: Page::Album,
                track_selected: true,
                ..everything.clone()
            },
            State {
                queue_song: true,
                ..everything.clone()
            },
            State {
                now_playing: true,
                ..everything
            },
        ];
        let bound = |stroke: &Stroke| {
            states
                .iter()
                .any(|s| matches!(route(stroke, s, false), Action::Run(_) | Action::PendingG))
        };
        for key in keys {
            // keys.js gives a letter's case from Shift alone.
            let letter = key.len() == 1 && key.chars().all(char::is_alphabetic);
            for shift in [false, true] {
                if letter && shift != key.chars().all(char::is_uppercase) {
                    continue;
                }
                let stroke = Stroke {
                    key: key.into(),
                    shift,
                    ..Stroke::default()
                };
                if bound(&stroke) {
                    assert!(
                        plain.contains(&key),
                        "{key:?} is bound but keys.js doesn't report it"
                    );
                }
                // Ctrl chords are letters and punctuation (Escape is Escape
                // with or without it, but nothing binds Ctrl+Escape).
                let with_ctrl = Stroke {
                    ctrl: true,
                    ..stroke
                };
                if key.len() == 1 && bound(&with_ctrl) {
                    let lower = key.to_lowercase();
                    assert!(
                        ctrl.contains(&lower.as_str()),
                        "Ctrl+{key:?} is bound but keys.js doesn't report it"
                    );
                }
            }
        }
    }

    #[test]
    fn favourites_where_there_is_something_to_star() {
        let has = |s: &State, c| commands(s).iter().any(|e| e.0 == c);
        let s = grid();
        assert_eq!(routes(&press("f"), &s), Action::Run(Favourite));
        assert_eq!(routes(&press("F"), &s), Action::Run(FavouritesOnly));
        // Ctrl+F is still search.
        let ctrl = Stroke {
            ctrl: true,
            ..press("f")
        };
        assert_eq!(routes(&ctrl, &s), Action::Run(Search));
        // The grid needs a selection; the filter doesn't.
        assert!(!has(&s, Favourite) && has(&s, FavouritesOnly));
        let selected = State {
            album_selected: true,
            ..grid()
        };
        assert!(has(&selected, Favourite));
        let label = |s: &State| {
            commands(s)
                .into_iter()
                .find(|e| e.0 == FavouritesOnly)
                .map(|e| e.2)
        };
        assert_eq!(label(&s), Some("Show favourites only"));
        let only = State {
            favourites_only: true,
            ..grid()
        };
        assert_eq!(label(&only), Some("Show all albums"));
        // An album page has its album, or the selected track.
        let album = State {
            page: Page::Album,
            ..grid()
        };
        assert!(has(&album, Favourite) && !has(&album, FavouritesOnly));
        // Now playing: the song playing; and in the queue panel: the selected song.
        let np = State {
            now_playing: true,
            playing: true,
            ..grid()
        };
        assert!(has(&np, Favourite) && !has(&np, FavouritesOnly));
        let queue = State {
            queue_open: true,
            queue_song: true,
            playing: true,
            ..grid()
        };
        assert!(has(&queue, Favourite));
        assert!(help_rows(&grid()).contains(&("F", "Show favourites only")));
    }

    #[test]
    fn g_chords_and_playback_shortcuts() {
        let s = State {
            playing: true,
            ..grid()
        };
        assert_eq!(route(&press("l"), &s, true), Action::Run(GoLibrary));
        assert_eq!(route(&press("p"), &s, true), Action::Run(GoPlaylists));
        assert_eq!(route(&press("a"), &s, true), Action::Run(GoToAlbum));
        assert_eq!(route(&press("s"), &s, true), Action::Run(Settings));
        assert_eq!(route(&press("q"), &s, true), Action::Run(Queue));
        assert_eq!(route(&press("n"), &s, true), Action::Run(NowPlaying));
        assert_eq!(routes(&press("z"), &s), Action::Run(Shuffle));
        assert_eq!(routes(&press("R"), &s), Action::Run(Repeat));
        assert_eq!(routes(&press("P"), &s), Action::Run(ShuffleAlbum));
        assert_eq!(routes(&press("N"), &s), Action::Run(AddToNewQueue));
        assert_eq!(routes(&press("H"), &s), Action::Run(SeekBack));
        assert_eq!(routes(&press("L"), &s), Action::Run(SeekForward));
        assert_eq!(routes(&press("."), &s), Action::Run(QueueMenu));
        assert_eq!(routes(&press("Backspace"), &s), Action::Run(Back));
        assert_eq!(routes(&press("0"), &s), Action::Run(SeekPercent(0)));
        assert_eq!(routes(&press("5"), &s), Action::Run(SeekPercent(5)));
        assert_eq!(routes(&press("9"), &s), Action::Run(SeekPercent(9)));
        // Enter, Ctrl+J, Ctrl+N in search jump into the grid.
        for stroke in [
            Stroke {
                editing: true,
                search: true,
                ..press("Enter")
            },
            Stroke {
                ctrl: true,
                editing: true,
                search: true,
                ..press("j")
            },
            Stroke {
                ctrl: true,
                editing: true,
                search: true,
                ..press("n")
            },
        ] {
            assert_eq!(routes(&stroke, &s), Action::Run(Down));
        }
        // Now playing Up Next selection plays on Enter.
        let np = State {
            now_playing: true,
            up_next_song: true,
            playing: true,
            ..grid()
        };
        assert_eq!(routes(&press("Enter"), &np), Action::Run(PlayUpNext));
        assert_eq!(routes(&press("o"), &np), Action::Run(GoToAlbum));
        // Context menu supports right arrow / l to enter submenu and Home/End.
        let right = Stroke {
            overlay: true,
            control: true,
            ..press("l")
        };
        assert_eq!(routes(&right, &s), Action::MenuForward);
        let end = Stroke {
            overlay: true,
            control: true,
            ..press("G")
        };
        assert_eq!(routes(&end, &s), Action::JumpInMenu(false));
    }

    #[test]
    fn adding_and_switching_queues() {
        let has = |s: &State, c| commands(s).iter().any(|e| e.0 == c);
        let s = grid();
        assert_eq!(routes(&press("a"), &s), Action::Run(AddToQueue));
        assert_eq!(routes(&press("A"), &s), Action::Run(PlayNext));
        assert_eq!(routes(&press("ContextMenu"), &s), Action::Run(QueueMenu));
        let shift_f10 = Stroke {
            shift: true,
            ..press("F10")
        };
        assert_eq!(routes(&shift_f10, &s), Action::Run(QueueMenu));
        assert_eq!(routes(&press("F10"), &s), Action::Nothing);
        assert_eq!(routes(&press("["), &s), Action::Run(PreviousQueue));
        assert_eq!(routes(&press("]"), &s), Action::Run(NextQueue));
        // Adding needs a selection in the grid; an album page always has its album.
        assert!(!has(&s, AddToQueue) && !has(&s, QueueMenu));
        let selected = State {
            album_selected: true,
            ..grid()
        };
        for c in [AddToQueue, PlayNext, AddToNewQueue, QueueMenu] {
            assert!(has(&selected, c), "{c:?}");
        }
        let album = State {
            page: Page::Album,
            ..grid()
        };
        assert!(has(&album, AddToQueue) && !has(&album, QueueMenu));
        // Managing queues needs the panel open, and switching another queue;
        // removing, something to remove.
        assert!(!has(&s, NextQueue) && !has(&s, RemoveQueue));
        let hidden = State {
            several_queues: true,
            queues: true,
            ..grid()
        };
        for c in [PreviousQueue, NextQueue, RemoveQueue, ClearQueues] {
            assert!(!has(&hidden, c), "{c:?} with the panel hidden");
        }
        let rows = help_rows(&hidden);
        assert!(
            !rows
                .iter()
                .any(|r| r.0 == "[ / ]" || r.0 == "J / K" || r.0 == "x / Delete")
        );
        assert!(rows.contains(&("a", "Add selected album to queue")));
        let shown = State {
            queue_open: true,
            ..hidden
        };
        assert!(has(&shown, PreviousQueue) && has(&shown, NextQueue));
        assert!(has(&shown, RemoveQueue) && has(&shown, ClearQueues));
        let rows = help_rows(&shown);
        assert!(rows.contains(&("[ / ]", "Previous / next queue")));
        assert!(rows.contains(&("J / K", "Move selected song down / up")));
        assert!(rows.contains(&("x / Delete", "Remove selected song from queue")));
    }
}
