//! Keyboard shortcuts: one list of contextual commands drives
//! the keys, the help pane (`?`, or the toolbar's help button) and the command
//! palette (`:`), so the three always agree on what can be done where.
//!
//! Keys reach the app through [`crate::keys_ui`] and Slint's root `FocusScope`,
//! which reports what has focus and routes bound keys before widgets act on them.
//! [`route`] turns a key into a command, [`commands`] says which are available,
//! and `keys_ui` carries one out.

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

/// A key press, as normalized by [`crate::keys_ui::key_event_to_stroke`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stroke {
    /// `KeyboardEvent.key`; a letter's case comes from Shift alone.
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub repeat: bool,
    /// Focus is in a text field.
    pub editing: bool,
    /// ... the album search.
    pub search: bool,
    /// A menu is open.
    pub overlay: bool,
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
        self.now_playing || !matches!(self.page, Page::Albums | Page::Artist) || self.queue_song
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
        match s.page {
            Page::Albums => c.push((Search, "/ · Ctrl+F", "Search albums")),
            Page::Playlists => c.push((Search, "/ · Ctrl+F", "Search playlists")),
            _ => {}
        }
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
                (Down, "j / ↓", "Select next playlist"),
                (Up, "k / ↑", "Select previous playlist"),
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
                    c.push((Favourite, "f", "Favourite / unfavourite artist"));
                }
                c.extend([
                    (Play, "p", "Play artist"),
                    (ShuffleAlbum, "P", "Shuffle artist"),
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

/// Whether a key may run `command` in `s`: if it's among the [`commands`], or
/// works though there's no use in listing it.
pub fn available(s: &State, command: Command) -> bool {
    use Command::*;
    match command {
        // Also from pages without the toolbar's button.
        Refresh => s.can_refresh,
        // These leave the now playing view first.
        Settings => true,
        // Close the now playing view, though nothing plays any more.
        NowPlaying if s.now_playing => true,
        SeekPercent(_) => s.playing,
        _ => commands(s).iter().any(|entry| entry.0 == command),
    }
}

/// The help pane's rows, with pairs of keys on one row.
pub fn help_rows(s: &State) -> Vec<(&'static str, &'static str)> {
    use Command::*;
    // Help says what the keys do on a selection, whether or not there is one.
    let s = State {
        album_selected: true,
        playlist_selected: true,
        track_selected: true,
        up_next_song: true,
        // The queue panel's rows come last.
        queue_song: false,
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
                Down if matches!(s.page, Page::Album | Page::Playlist) => {
                    Some(("j/k / ↓↑", "Select track"))
                }
                Down if s.page == Page::Playlists => Some(("j/k / ↓↑", "Select playlist")),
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
    if !s.queue_open || s.now_playing {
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
    /// Escape leaves the focused field before it navigates.
    Blur,
    /// Up and down through an open menu.
    MoveInMenu(i32),
    /// Jump to first (`true`) or last (`false`) item in an open menu.
    JumpInMenu(bool),
    /// Enter or Space in an open menu: do what the item under the cursor says.
    ActivateInMenu,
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
        // A field is let go of first; open layers still close at once.
        if stroke.editing && !stroke.overlay && !s.help && !s.palette {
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
        if matches!(key, "Enter" | " ") && plain && !stroke.editing && !stroke.repeat {
            return Action::ActivateInMenu;
        }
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

/// The commands available, filtered by what's typed (every word must match).
pub fn palette_commands(state: &State, query: &str) -> Vec<Entry> {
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
        // q quits and w shows the queue, but not from a field.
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
        let in_field = Stroke {
            editing: true,
            ..press("Escape")
        };
        assert_eq!(routes(&in_field, &s), Action::Blur);
        assert_eq!(routes(&press("Escape"), &s), Action::Run(Back));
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
            ..press("j")
        };
        assert_eq!(routes(&down, &s), Action::MoveInMenu(1));
        let left = Stroke {
            overlay: true,
            ..press("ArrowLeft")
        };
        assert_eq!(routes(&left, &s), Action::MenuBack);
        let other = Stroke {
            overlay: true,
            ..press("p")
        };
        assert_eq!(routes(&other, &s), Action::Nothing);
        let enter = Stroke {
            overlay: true,
            ..press("Enter")
        };
        assert_eq!(routes(&enter, &s), Action::ActivateInMenu);
    }

    #[test]
    fn keys_run_only_what_is_on_offer() {
        let s = State {
            queues: true,
            several_queues: true,
            playing: true,
            ..grid()
        };
        for c in [RemoveQueue, ClearQueues, NextQueue, JumpCurrent] {
            assert!(!available(&s, c), "{c:?} with the queue panel hidden");
        }
        let open = State {
            queue_open: true,
            ..s.clone()
        };
        for c in [RemoveQueue, ClearQueues, NextQueue, JumpCurrent] {
            assert!(available(&open, c), "{c:?} with the queue panel open");
        }
        // The now playing view covers the page: its keys leave that alone.
        let covered = State {
            now_playing: true,
            album_selected: true,
            ..open
        };
        for c in [RemoveQueue, Play, Open, AddToQueue, QueueMenu, Sort, Help] {
            assert!(!available(&covered, c), "{c:?} under now playing");
        }
        assert!(available(&covered, Settings) && available(&covered, NowPlaying));
        assert!(available(&s, SeekPercent(7)) && !available(&grid(), SeekPercent(7)));
        let album = State {
            page: Page::Album,
            ..grid()
        };
        assert!(available(&album, Refresh) && !available(&album, Search));
    }

    #[test]
    fn help_lists_the_queue_panels_keys_once() {
        let rows = help_rows(&State {
            queue_open: true,
            queue_song: true,
            playing: true,
            page: Page::Playlists,
            ..grid()
        });
        for (keys, label) in &rows {
            assert_eq!(rows.iter().filter(|r| r.1 == *label).count(), 1, "{keys}");
        }
        assert!(rows.contains(&("j/k / ↓↑", "Select playlist")));
        assert!(rows.contains(&("Enter", "Play song")));
        assert!(rows.contains(&("Enter", "Open selected playlist")));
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
            assert!(has(&elsewhere, GoLibrary), "GoLibrary on {page:?}");
            for c in [Refresh, Search, Left, Sort, ReverseSort] {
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

    /// Verifies that [`crate::keys_ui::key_event_to_stroke`] can produce every
    /// bound shortcut key and `Ctrl+<key>` combination routed by `keys::route`.
    #[test]
    fn every_bound_key_is_reported() {
        use slint::platform::Key;
        let slint_named: [(&str, char); 17] = [
            ("Escape", char::from(Key::Escape)),
            ("Enter", char::from(Key::Return)),
            ("Tab", char::from(Key::Tab)),
            ("Backspace", char::from(Key::Backspace)),
            ("Delete", char::from(Key::Delete)),
            ("Home", char::from(Key::Home)),
            ("End", char::from(Key::End)),
            ("PageUp", char::from(Key::PageUp)),
            ("PageDown", char::from(Key::PageDown)),
            ("ArrowLeft", char::from(Key::LeftArrow)),
            ("ArrowRight", char::from(Key::RightArrow)),
            ("ArrowUp", char::from(Key::UpArrow)),
            ("ArrowDown", char::from(Key::DownArrow)),
            ("ContextMenu", char::from(Key::Menu)),
            ("F1", char::from(Key::F1)),
            ("F5", char::from(Key::F5)),
            ("F10", char::from(Key::F10)),
        ];
        for (dom_name, slint_ch) in slint_named {
            let text = slint_ch.to_string();
            let mapped =
                crate::keys_ui::key_event_to_stroke(&text, false, false, false, false, false);
            assert_eq!(mapped.key, dom_name, "special key {dom_name}");
        }
        // Backtab produces Tab with shift=true
        let back_tab = crate::keys_ui::key_event_to_stroke(
            &char::from(Key::Backtab).to_string(),
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!((back_tab.key.as_str(), back_tab.shift), ("Tab", true));

        let printable: Vec<String> = (' '..='~').map(String::from).collect();
        let named_dom = slint_named.iter().map(|(n, _)| *n);
        let keys = printable.iter().map(String::as_str).chain(named_dom);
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
            let letter = key.len() == 1 && key.chars().all(char::is_alphabetic);
            for shift in [false, true] {
                if letter && shift != key.chars().all(char::is_uppercase) {
                    continue;
                }
                let raw_text = slint_named
                    .iter()
                    .find(|(dom, _)| *dom == key)
                    .map(|(_, ch)| ch.to_string())
                    .unwrap_or_else(|| key.to_owned());
                let mapped = crate::keys_ui::key_event_to_stroke(
                    &raw_text, shift, false, false, false, false,
                );
                let stroke = Stroke {
                    key: key.into(),
                    shift,
                    ..Stroke::default()
                };
                if bound(&stroke) {
                    assert_eq!(
                        mapped.key, stroke.key,
                        "{key:?} (shift={shift}) is bound but key_event_to_stroke mapped it to {:?}",
                        mapped.key
                    );
                }
                let with_ctrl = Stroke {
                    ctrl: true,
                    ..stroke
                };
                if key.len() == 1 && bound(&with_ctrl) {
                    let mapped_ctrl = crate::keys_ui::key_event_to_stroke(
                        &raw_text, shift, true, false, false, false,
                    );
                    assert_eq!(
                        mapped_ctrl.key.to_lowercase(),
                        key.to_lowercase(),
                        "Ctrl+{key:?} is bound but key_event_to_stroke mapped it to {:?}",
                        mapped_ctrl.key
                    );
                }
            }
        }
    }

    /// Slint reports a modifier's own press as a control character: Control is
    /// U+0011, which is also what a terminal sends for Ctrl+Q.
    #[test]
    fn modifiers_alone_do_nothing() {
        use slint::platform::Key;
        for key in [
            Key::Shift,
            Key::ShiftR,
            Key::Control,
            Key::ControlR,
            Key::Alt,
            Key::AltGr,
            Key::CapsLock,
            Key::Meta,
            Key::MetaR,
        ] {
            let text = char::from(key).to_string();
            for held in 0..16 {
                let [shift, ctrl, alt, meta] = [1, 2, 4, 8].map(|bit| held & bit != 0);
                let stroke =
                    crate::keys_ui::key_event_to_stroke(&text, shift, ctrl, alt, meta, false);
                assert_eq!(routes(&stroke, &grid()), Action::Nothing, "{stroke:?}");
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
            ..press("l")
        };
        assert_eq!(routes(&right, &s), Action::MenuForward);
        let end = Stroke {
            overlay: true,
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
