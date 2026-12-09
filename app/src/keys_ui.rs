//! Bridges Slint keyboard events, FocusScope routing, `?` HelpOverlay,
//! `:` CommandPalette, and keyboard selection across all views to [`crate::keys`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use library::StarKind;
use player::{Command as PlayerCommand, Place};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::artist::{self, Filter};
use crate::catalog::{self, Catalog};
use crate::controller::Controller;
use crate::library_ui::{self, PageStatus};
use crate::offline::{self, SyncTrigger};
use crate::playback_ui;
use crate::playlists::{self, PlaylistId};
use crate::playlists_ui;
use crate::queue::{Dest, MenuSubmenu, Target};
use crate::state::View;
use crate::{HelpRowData, MainWindow, PaletteItemData, Steer, go_back, keys, queues};

const GG_WINDOW: Duration = Duration::from_millis(800);
const SEEK_STEP_US: i64 = 10_000_000;
const VOLUME_STEP: f32 = 0.05;

/// Converts a Slint `KeyEvent` (its `text` and modifier flags) into a
/// [`keys::Stroke`]. Tested across every bound shortcut in [`keys::tests`].
pub fn key_event_to_stroke(
    text: &str,
    mut shift: bool,
    ctrl: bool,
    alt: bool,
    meta: bool,
    repeat: bool,
) -> keys::Stroke {
    use slint::platform::Key;
    let key = match text.chars().next() {
        Some(c) if c == char::from(Key::Escape) => "Escape".to_owned(),
        Some(c) if c == char::from(Key::Return) => "Enter".to_owned(),
        Some(c) if c == char::from(Key::Tab) => "Tab".to_owned(),
        Some(c) if c == char::from(Key::Backtab) => {
            shift = true;
            "Tab".to_owned()
        }
        Some(c) if c == char::from(Key::Backspace) => "Backspace".to_owned(),
        Some(c) if c == char::from(Key::Delete) => "Delete".to_owned(),
        Some(c) if c == char::from(Key::Home) => "Home".to_owned(),
        Some(c) if c == char::from(Key::End) => "End".to_owned(),
        Some(c) if c == char::from(Key::PageUp) => "PageUp".to_owned(),
        Some(c) if c == char::from(Key::PageDown) => "PageDown".to_owned(),
        Some(c) if c == char::from(Key::LeftArrow) => "ArrowLeft".to_owned(),
        Some(c) if c == char::from(Key::RightArrow) => "ArrowRight".to_owned(),
        Some(c) if c == char::from(Key::UpArrow) => "ArrowUp".to_owned(),
        Some(c) if c == char::from(Key::DownArrow) => "ArrowDown".to_owned(),
        Some(c) if c == char::from(Key::Menu) => "ContextMenu".to_owned(),
        Some(c) if c == char::from(Key::F1) => "F1".to_owned(),
        Some(c) if c == char::from(Key::F5) => "F5".to_owned(),
        Some(c) if c == char::from(Key::F10) => "F10".to_owned(),
        Some(c) if ctrl && (1..=26).contains(&(c as u32)) => {
            let letter = (b'a' + (c as u8) - 1) as char;
            if shift {
                letter.to_ascii_uppercase().to_string()
            } else {
                letter.to_string()
            }
        }
        _ => {
            if text.len() == 1 {
                let ch = text.chars().next().unwrap();
                if ch.is_ascii_alphabetic() {
                    if shift {
                        ch.to_ascii_uppercase().to_string()
                    } else {
                        ch.to_ascii_lowercase().to_string()
                    }
                } else {
                    text.to_owned()
                }
            } else {
                text.to_owned()
            }
        }
    };
    keys::Stroke {
        key,
        ctrl,
        alt,
        shift,
        meta,
        repeat,
        ..keys::Stroke::default()
    }
}

pub fn build_state(ctrl: &Controller) -> keys::State {
    let page = match &ctrl.view {
        View::Albums => keys::Page::Albums,
        View::Playlists => keys::Page::Playlists,
        View::Album(_) => keys::Page::Album,
        View::Playlist(_) => keys::Page::Playlist,
        View::Artist(_) => keys::Page::Artist,
        View::Settings => keys::Page::Settings,
    };
    let catalog = ctrl.shared.catalog();
    let albums = matches!(&catalog, Catalog::Ready(list) if !list.is_empty());
    let refreshing = ctrl.shared.refreshing();
    let sync_state = ctrl.shared.sync_state();
    let offline = ctrl.shared.offline();
    let can_refresh =
        !matches!(catalog, Catalog::Loading { .. }) && !refreshing && !sync_state.running();
    let can_sync = offline.store().is_some() && !sync_state.running() && !refreshing;

    let (playing, active_len) = ctrl
        .shared
        .with_now_playing(|np| (np.track.is_some(), np.queue.len()));
    let (queues, several_queues) = ctrl
        .shared
        .with_queues(|q| (q.clearable(active_len), q.slots().len() > 1));

    // Selection shortcuts act on a cursor the user can see: it is drawn while
    // the keys steer, and not once the pointer does.
    let shown = cursor_shown(ctrl);
    let track_selected = shown
        && match &ctrl.view {
            View::Album(_) => ctrl
                .album_page
                .as_ref()
                .and_then(|p| p.selected_track)
                .is_some(),
            View::Playlist(_) => ctrl
                .playlist_page
                .as_ref()
                .and_then(|p| p.selected_track)
                .is_some(),
            View::Artist(_) => ctrl
                .artist_page
                .as_ref()
                .and_then(|p| p.selected_remix)
                .is_some(),
            _ => false,
        };

    let album_selected = shown
        && match &ctrl.view {
            View::Albums => ctrl.selected_album_id.is_some(),
            View::Artist(_) => ctrl
                .artist_page
                .as_ref()
                .and_then(|p| p.selected_album.as_ref())
                .is_some(),
            _ => false,
        };

    let playlist_editable = match (&ctrl.view, ctrl.playlist_page.as_ref()) {
        (View::Playlist(PlaylistId::Server(_)), Some(page)) => {
            if let PageStatus::Ready(loaded) = &page.status {
                let user = ctrl
                    .shared
                    .client()
                    .map(|c| c.login().username.clone())
                    .unwrap_or_default();
                playlists::can_edit(&loaded.data.playlist, &user)
            } else {
                false
            }
        }
        _ => false,
    };

    keys::State {
        page,
        albums,
        can_refresh,
        can_sync,
        playing,
        queues,
        several_queues,
        queue_open: ctrl.queue_open,
        queue_song: ctrl.playback_ui.selected_entry.is_some(),
        now_playing: ctrl.now_playing_open,
        up_next_song: ctrl.np_selected_entry.is_some(),
        help: ctrl.help_open,
        palette: ctrl.palette_open,
        popup: ctrl.shared.popup().is_some(),
        album_selected,
        playlist_selected: shown && ctrl.selected_playlist_key.is_some(),
        playlist_editable,
        track_selected,
        favourites_only: ctrl.shared.library().favourites,
    }
}

pub fn sync_help_overlay(app: &MainWindow, ctrl: &Controller) {
    app.set_help_open(ctrl.help_open);
    if !ctrl.help_open {
        return;
    }
    let state = build_state(ctrl);
    let rows: Vec<HelpRowData> = keys::help_rows(&state)
        .into_iter()
        .map(|(k, l)| HelpRowData {
            keys: k.into(),
            label: l.into(),
        })
        .collect();
    app.set_help_rows(ModelRc::new(VecModel::from(rows)));
    app.set_help_scroll_y(ctrl.help_scroll_y);
}

pub fn sync_palette(app: &MainWindow, ctrl: &mut Controller) {
    app.set_palette_open(ctrl.palette_open);
    if !ctrl.palette_open {
        app.set_palette_items(ModelRc::default());
        return;
    }
    let state = build_state(ctrl);
    let matches = keys::palette_commands(&state, &ctrl.palette_query);
    if matches.is_empty() {
        ctrl.palette_selected = 0;
    } else if ctrl.palette_selected >= matches.len() {
        ctrl.palette_selected = matches.len() - 1;
    }
    let items: Vec<PaletteItemData> = matches
        .into_iter()
        .enumerate()
        .map(|(i, (_, k, label))| PaletteItemData {
            index: i as i32,
            keys: k.into(),
            label: label.into(),
        })
        .collect();
    app.set_palette_items(ModelRc::new(VecModel::from(items)));
    app.set_palette_selected_index(ctrl.palette_selected as i32);
    app.set_palette_query(ctrl.palette_query.clone().into());
}

pub fn run_palette_index(ctrl: &mut Controller, idx: usize) {
    let state = build_state(ctrl);
    let matches = keys::palette_commands(&state, &ctrl.palette_query);
    let cmd = matches.get(idx).map(|(c, _, _)| *c);
    ctrl.palette_open = false;
    ctrl.palette_query.clear();
    ctrl.palette_selected = 0;
    if let Some(app) = ctrl.window.upgrade() {
        sync_palette(&app, ctrl);
        app.invoke_focus_root();
    }
    if let Some(cmd) = cmd {
        run_command(ctrl, cmd);
    }
}

pub fn dispatch(ctrl: &mut Controller, stroke: keys::Stroke, app: &MainWindow) -> bool {
    if ctrl.shared.client().is_none() || ctrl.shared.restoring() {
        return false;
    }
    // Popup and PlaylistDialog handle Esc cleanly on top of everything.
    if ctrl.shared.popup().is_some() {
        if stroke.key == "Escape" && !stroke.repeat {
            ctrl.shared.clear_popup();
            app.invoke_focus_root();
            return true;
        }
        return false;
    }
    if ctrl.playlist_dialog.is_some() {
        if stroke.key == "Escape"
            && !stroke.repeat
            && ctrl.playlist_dialog.as_ref().is_some_and(|d| !d.busy)
        {
            ctrl.playlist_dialog = None;
            ctrl.sync_playlist_dialog_ui();
            app.invoke_focus_root();
            return true;
        }
        return false;
    }

    let g_recent = ctrl.g_pressed_at.is_some_and(|t| t.elapsed() < GG_WINDOW);
    let state = build_state(ctrl);
    let action = keys::route(&stroke, &state, g_recent);
    if !matches!(action, keys::Action::PendingG) {
        ctrl.g_pressed_at = None;
    }

    match action {
        keys::Action::Nothing => false,
        keys::Action::PendingG => {
            ctrl.g_pressed_at = Some(Instant::now());
            true
        }
        keys::Action::Blur => {
            app.invoke_focus_root();
            true
        }
        keys::Action::ScrollHelp(dy) => {
            ctrl.help_scroll_y = (ctrl.help_scroll_y + dy as f32).max(0.0);
            app.set_help_scroll_y(ctrl.help_scroll_y);
            true
        }
        keys::Action::ScrollHelpTo(top) => {
            ctrl.help_scroll_y = if top { 0.0 } else { 10000.0 };
            app.set_help_scroll_y(ctrl.help_scroll_y);
            true
        }
        keys::Action::MoveInMenu(_) | keys::Action::JumpInMenu(_) => true,
        keys::Action::MenuBack => {
            // The picker alone has no menu behind it to go back to.
            if ctrl
                .playback_ui
                .context_menu
                .as_ref()
                .is_some_and(|ctx| ctx.picker.is_some())
            {
                ctrl.dismiss_context_menu();
            } else if let Some(ctx) = ctrl.playback_ui.context_menu.as_mut() {
                ctx.menu.submenu = None;
                ctrl.sync_context_menu_ui();
            }
            true
        }
        keys::Action::MenuForward => {
            if let Some(ctx) = ctrl.playback_ui.context_menu.as_mut()
                && ctx.picker.is_none()
            {
                ctx.menu.submenu = Some(MenuSubmenu::Queues);
                ctrl.sync_context_menu_ui();
            }
            true
        }
        keys::Action::Run(cmd) => {
            run_command(ctrl, cmd);
            true
        }
    }
}

/// Whether the keyboard's cursor is drawn, and so can be acted on. It is while
/// the keys steer; a row clears this once the pointer moves over it.
fn cursor_shown(ctrl: &Controller) -> bool {
    ctrl.window
        .upgrade()
        .is_some_and(|app| app.global::<Steer>().get_keys())
}

/// Whether the cursor is in the queue panel or the now playing view, not in
/// the page's own list.
fn cursor_in_panel(ctrl: &Controller) -> bool {
    ctrl.now_playing_open || (ctrl.queue_open && ctrl.playback_ui.selected_entry.is_some())
}

/// The list holding the cursor, as `Steer.reveal-list` names it, and the
/// cursor's row there. The artist page's sections are not a list of equal
/// rows, so a cursor among them has no row.
fn cursor_row(ctrl: &Controller, app: &MainWindow) -> Option<(&'static str, usize)> {
    if ctrl.now_playing_open {
        let row = app.get_np_up_next().iter().position(|r| r.selected)?;
        return Some(("up-next", row));
    }
    if ctrl.queue_open && ctrl.playback_ui.selected_entry.is_some() {
        let row = app.get_queue_tracks().iter().position(|r| r.selected)?;
        return Some(("queue", row));
    }
    let row = match &ctrl.view {
        View::Albums => {
            let id = ctrl.selected_album_id.as_deref()?;
            let index = arranged_album_ids(ctrl).iter().position(|x| x == id)?;
            index / ctrl.grid_columns.max(1)
        }
        View::Playlists => app.get_playlist_cards().iter().position(|r| r.selected)?,
        View::Album(_) => app.get_album_tracks().iter().position(|r| r.selected)?,
        View::Playlist(_) => app.get_playlist_tracks().iter().position(|r| r.selected)?,
        View::Artist(_) => app
            .get_artist_remix_tracks()
            .iter()
            .position(|r| r.selected)?,
        View::Settings => return None,
    };
    Some(("main", row))
}

/// Put the cursor on `row` of the page's list, keeping its column in a grid.
/// Returns whether the page has such a row.
pub fn place_cursor(ctrl: &mut Controller, app: &MainWindow, row: usize) -> bool {
    let track_at = |tracks: ModelRc<crate::TrackRowData>| {
        // A disc heading is not a track: take the one under it.
        (row..tracks.row_count())
            .filter_map(|r| tracks.row_data(r))
            .find_map(|r| usize::try_from(r.index).ok())
    };
    let placed = match &ctrl.view {
        View::Albums => {
            let ids = arranged_album_ids(ctrl);
            let cols = ctrl.grid_columns.max(1);
            let column = ctrl
                .selected_album_id
                .as_deref()
                .and_then(|id| ids.iter().position(|x| x == id))
                .map_or(0, |index| index % cols);
            let Some(last) = ids.len().checked_sub(1) else {
                return false;
            };
            ctrl.selected_album_id = Some(ids[(row * cols + column).min(last)].clone());
            true
        }
        View::Playlists => {
            let list = arranged_playlist_keys(ctrl);
            let Some(last) = list.len().checked_sub(1) else {
                return false;
            };
            ctrl.selected_playlist_key = Some(list[row.min(last)].clone());
            true
        }
        View::Album(_) => match (track_at(app.get_album_tracks()), ctrl.album_page.as_mut()) {
            (Some(track), Some(page)) => {
                page.selected_track = Some(track);
                true
            }
            _ => false,
        },
        View::Playlist(_) => {
            match (
                track_at(app.get_playlist_tracks()),
                ctrl.playlist_page.as_mut(),
            ) {
                (Some(track), Some(page)) => {
                    page.selected_track = Some(track);
                    true
                }
                _ => false,
            }
        }
        View::Artist(_) | View::Settings => false,
    };
    if placed {
        ctrl.sync_current_library_view();
    }
    placed
}

/// Scroll the cursor's list until the cursor is in view.
fn reveal_cursor(ctrl: &Controller, app: &MainWindow) {
    if let Some((list, row)) = cursor_row(ctrl, app) {
        announce(app, list, row as i32, false);
    }
}

/// Tell the lists where the cursor is (see `Steer` in `theme.slint`).
fn announce(app: &MainWindow, list: &str, row: i32, anchor: bool) {
    let steer = app.global::<Steer>();
    steer.set_reveal_list(list.into());
    steer.set_reveal_row(row);
    steer.set_anchor(anchor);
    steer.set_reveal_tick(steer.get_reveal_tick().wrapping_add(1));
}

/// An arrow key: move the cursor, and keep it in view.
fn steer_cursor(ctrl: &mut Controller, dx: isize, dy: isize, app: &MainWindow) {
    let shown = app.global::<Steer>().get_keys();
    let row = cursor_row(ctrl, app);
    // The first press only brings back a cursor that was not being drawn. The
    // pointer may have scrolled it away since, or there may be none yet: the
    // page's list then puts it on what is in view, through `place_cursor`.
    let listed = matches!(
        ctrl.view,
        View::Albums | View::Playlists | View::Album(_) | View::Playlist(_)
    );
    if !shown && listed && !cursor_in_panel(ctrl) {
        announce(app, "main", row.map_or(-1, |(_, row)| row as i32), true);
        return;
    }
    if shown || row.is_none() {
        move_selection(ctrl, dx, dy, app);
    }
    reveal_cursor(ctrl, app);
}

pub fn run_command(ctrl: &mut Controller, cmd: keys::Command) {
    carry_out(ctrl, cmd);
    // The keys steer now: the cursor is drawn, and hover is not.
    if let Some(app) = ctrl.window.upgrade() {
        app.global::<Steer>().set_keys(true);
    }
}

fn carry_out(ctrl: &mut Controller, cmd: keys::Command) {
    use keys::Command::*;
    let Some(app) = ctrl.window.upgrade() else {
        return;
    };

    match cmd {
        Back => {
            if ctrl.playback_ui.context_menu.is_some() {
                ctrl.dismiss_context_menu();
            } else if ctrl.help_open {
                ctrl.help_open = false;
                sync_help_overlay(&app, ctrl);
            } else if ctrl.palette_open {
                ctrl.palette_open = false;
                sync_palette(&app, ctrl);
            } else if ctrl.now_playing_open {
                ctrl.now_playing_open = false;
                ctrl.sync_now_playing_ui();
            } else {
                let mut cur = ctrl.view.clone();
                go_back(&mut ctrl.history, &mut cur);
                ctrl.view = cur;
                ctrl.on_view_changed();
            }
            app.invoke_focus_root();
        }
        Help => {
            ctrl.help_open = !ctrl.help_open;
            ctrl.help_scroll_y = 0.0;
            sync_help_overlay(&app, ctrl);
            if !ctrl.help_open {
                app.invoke_focus_root();
            }
        }
        Palette => {
            if ctrl.help_open {
                ctrl.help_open = false;
                sync_help_overlay(&app, ctrl);
            }
            ctrl.palette_open = true;
            ctrl.palette_query.clear();
            ctrl.palette_selected = 0;
            sync_palette(&app, ctrl);
            app.invoke_focus_palette();
        }
        Quit => {
            crate::save_queues_before_close(&ctrl.shared);
            let _ = slint::quit_event_loop();
        }
        Search => {
            if matches!(ctrl.view, View::Albums | View::Playlists) {
                app.invoke_focus_search();
            }
        }
        Settings => {
            ctrl.now_playing_open = false;
            ctrl.sync_now_playing_ui();
            if ctrl.view == View::Settings {
                let mut cur = ctrl.view.clone();
                go_back(&mut ctrl.history, &mut cur);
                ctrl.view = cur;
                ctrl.on_view_changed();
            } else {
                ctrl.navigate_to(View::Settings);
            }
        }
        GoLibrary => {
            ctrl.now_playing_open = false;
            ctrl.sync_now_playing_ui();
            ctrl.navigate_to(View::Albums);
        }
        GoPlaylists => {
            ctrl.now_playing_open = false;
            ctrl.sync_now_playing_ui();
            ctrl.navigate_to(View::Playlists);
        }
        GoToAlbum => {
            if let Some(aid) = resolve_album_id_for_nav(ctrl) {
                ctrl.now_playing_open = false;
                ctrl.sync_now_playing_ui();
                ctrl.navigate_to(View::Album(aid));
            }
        }
        GoToArtist => {
            if let Some(aid) = resolve_artist_id_for_nav(ctrl) {
                ctrl.now_playing_open = false;
                ctrl.sync_now_playing_ui();
                ctrl.navigate_to(View::Artist(aid));
            }
        }
        Refresh => {
            if let Some(client) = ctrl.shared.client() {
                let shared = Arc::clone(&ctrl.shared);
                crate::runtime::spawn(catalog::refresh(shared, client));
            }
        }
        SyncOffline => {
            if let Some(client) = ctrl.shared.client() {
                let shared = Arc::clone(&ctrl.shared);
                crate::runtime::spawn(offline::run_sync(shared, client, SyncTrigger::Manual));
            }
        }
        Queue => {
            if !ctrl.queue_open {
                ctrl.queue_open = true;
                app.set_queue_open(true);
                playback_ui::sync_queue_panel(
                    &app,
                    &ctrl.shared,
                    &ctrl.queue_model,
                    &ctrl.playback_ui,
                );
            } else if ctrl.playback_ui.selected_entry.is_none()
                && let Some(eid) = ctrl.shared.with_now_playing(|np| {
                    np.queue
                        .current_id()
                        .or_else(|| np.queue.entries().first().map(|e| e.id))
                })
            {
                ctrl.playback_ui.selected_entry = Some(eid);
                playback_ui::sync_queue_panel(
                    &app,
                    &ctrl.shared,
                    &ctrl.queue_model,
                    &ctrl.playback_ui,
                );
            } else {
                ctrl.playback_ui.selected_entry = None;
                ctrl.queue_open = false;
                app.set_queue_open(false);
            }
        }
        JumpCurrent => {
            if let Some(eid) = ctrl.shared.with_now_playing(|np| np.queue.current_id()) {
                ctrl.playback_ui.selected_entry = Some(eid);
                playback_ui::sync_queue_panel(
                    &app,
                    &ctrl.shared,
                    &ctrl.queue_model,
                    &ctrl.playback_ui,
                );
            }
        }
        PreviousQueue => switch_neighbour_queue(&ctrl.shared, -1),
        NextQueue => switch_neighbour_queue(&ctrl.shared, 1),
        RemoveQueue => {
            let active = ctrl.shared.with_queues(|q| q.active());
            queues::remove(&ctrl.shared, active);
        }
        ClearQueues => playback_ui::clear_all_queues(&ctrl.shared),
        AddToQueue => add_selection_to(ctrl, Dest::Played(Place::End)),
        PlayNext => add_selection_to(ctrl, Dest::Played(Place::Next)),
        AddToNewQueue => add_selection_to(ctrl, Dest::New),
        QueueMenu => open_menu_for_selection(ctrl),
        Favourite => toggle_favourite_selection(ctrl),
        FavouritesOnly => {
            ctrl.shared
                .update_library(|lib| lib.favourites = !lib.favourites);
        }
        PlaySong => {
            if let Some(eid) = ctrl.playback_ui.selected_entry {
                playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Jump(eid));
            }
        }
        RemoveSong => {
            if let Some(eid) = ctrl.playback_ui.selected_entry {
                remove_queue_entry_and_advance(ctrl, eid);
            } else if let (View::Playlist(_), Some(page)) =
                (&ctrl.view, ctrl.playlist_page.as_ref())
                && let Some(idx) = page.selected_track
            {
                ctrl.remove_loaded_playlist_track(idx);
            }
        }
        RemoveRest => {
            if let Some(eid) = ctrl.playback_ui.selected_entry {
                let ids: Vec<player::EntryId> = ctrl.shared.with_now_playing(|np| {
                    let entries = np.queue.entries();
                    entries
                        .iter()
                        .position(|e| e.id == eid)
                        .map(|i| entries[i..].iter().map(|e| e.id).collect())
                        .unwrap_or_default()
                });
                if !ids.is_empty() {
                    ctrl.playback_ui.selected_entry = None;
                    playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Remove(ids));
                    crate::queue_store::mark_dirty();
                }
            }
        }
        MoveSongDown => move_selected_song(ctrl, 1),
        MoveSongUp => move_selected_song(ctrl, -1),
        PlayUpNext => {
            if let Some(eid) = ctrl.np_selected_entry {
                playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Jump(eid));
            }
        }
        NowPlaying => {
            ctrl.now_playing_open = !ctrl.now_playing_open;
            ctrl.sync_now_playing_ui();
        }
        Left => steer_cursor(ctrl, -1, 0, &app),
        Right => steer_cursor(ctrl, 1, 0, &app),
        Up => steer_cursor(ctrl, 0, -1, &app),
        Down => {
            if app.get_search_has_focus() {
                app.invoke_focus_root();
            }
            steer_cursor(ctrl, 0, 1, &app);
        }
        PageUp => steer_cursor(ctrl, 0, -5, &app),
        PageDown => steer_cursor(ctrl, 0, 5, &app),
        First => {
            jump_selection(ctrl, true, &app);
            reveal_cursor(ctrl, &app);
        }
        Last => {
            jump_selection(ctrl, false, &app);
            reveal_cursor(ctrl, &app);
        }
        Open => activate_selection(ctrl),
        Play => play_selection(ctrl, Some(false)),
        ShuffleAlbum => play_selection(ctrl, Some(true)),
        Sort => {
            ctrl.shared.update_library(|lib| {
                let all = crate::catalog::Sort::ALL;
                let pos = all.iter().position(|&s| s == lib.order.by).unwrap_or(0);
                lib.order.by = all[(pos + 1) % all.len()];
            });
        }
        ReverseSort => {
            ctrl.shared
                .update_library(|lib| lib.order.reversed = !lib.order.reversed);
        }
        PlayPause => playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::TogglePause),
        Next => playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Next),
        Previous => playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Previous),
        SeekBack => playback_ui::send_queue_command(
            &ctrl.shared,
            PlayerCommand::SeekRelative(-SEEK_STEP_US),
        ),
        SeekForward => {
            playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::SeekRelative(SEEK_STEP_US))
        }
        SeekPercent(n) => {
            let entry_and_dur = ctrl.shared.with_now_playing(|np| {
                Some((
                    np.queue.current_id()?,
                    np.track.as_ref()?.song.duration? as f64,
                ))
            });
            if let Some((eid, dur)) = entry_and_dur {
                let secs = dur * (f64::from(n) / 10.0);
                playback_ui::send_queue_command(
                    &ctrl.shared,
                    PlayerCommand::SeekTo {
                        entry: eid,
                        position: Duration::from_secs_f64(secs),
                    },
                );
            }
        }
        Mute => playback_ui::toggle_mute(&ctrl.shared),
        VolumeUp => {
            let cur = ctrl.shared.volume().level;
            playback_ui::set_volume_level(&ctrl.shared, cur + VOLUME_STEP);
        }
        VolumeDown => {
            let cur = ctrl.shared.volume().level;
            playback_ui::set_volume_level(&ctrl.shared, cur - VOLUME_STEP);
        }
        Shuffle => playback_ui::toggle_shuffle(&ctrl.shared),
        Repeat => playback_ui::cycle_repeat(&ctrl.shared),
    }
}

fn switch_neighbour_queue(shared: &Arc<crate::state::Shared>, step: isize) {
    if let Some(id) = shared.with_queues(|q| q.neighbour(step)) {
        queues::switch_to(shared, id);
    }
}

fn arranged_album_ids(ctrl: &Controller) -> Vec<String> {
    let Catalog::Ready(albums) = ctrl.shared.catalog() else {
        return Vec::new();
    };
    let lib = ctrl.shared.library();
    let starred = ctrl.shared.starred();
    let fav_set = if lib.favourites {
        Some(crate::favourites::albums(&starred))
    } else {
        None
    };
    let order = catalog::arrange(
        &albums,
        lib.order,
        &lib.query,
        fav_set.as_ref(),
        ctrl.remixers.as_ref(),
    );
    order
        .into_iter()
        .filter_map(|i| albums.get(i).map(|a| a.id.clone()))
        .collect()
}

fn arranged_playlist_keys(ctrl: &Controller) -> Vec<String> {
    let Some(list) = ctrl.shared.playlists() else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    if playlists::matches_favourites(&ctrl.playlist_query) {
        keys.push(PlaylistId::Favourites.dom_key());
    }
    for pl in playlists::filter_and_sort(&list, &ctrl.playlist_query) {
        keys.push(PlaylistId::Server(pl.id.clone()).dom_key());
    }
    keys
}

fn move_selection(ctrl: &mut Controller, dx: isize, dy: isize, app: &MainWindow) {
    if ctrl.now_playing_open {
        move_entry_selection(&ctrl.shared, &mut ctrl.np_selected_entry, dy);
        ctrl.sync_now_playing_ui();
        return;
    }
    if ctrl.queue_open && ctrl.playback_ui.selected_entry.is_some() {
        move_entry_selection(&ctrl.shared, &mut ctrl.playback_ui.selected_entry, dy);
        playback_ui::sync_queue_panel(app, &ctrl.shared, &ctrl.queue_model, &ctrl.playback_ui);
        return;
    }
    match &ctrl.view {
        View::Albums => {
            let ids = arranged_album_ids(ctrl);
            if ids.is_empty() {
                return;
            }
            let cols = ctrl.grid_columns.max(1) as isize;
            let delta = dy * cols + dx;
            let cur = ctrl
                .selected_album_id
                .as_deref()
                .and_then(|id| ids.iter().position(|x| x == id));
            let next = match cur {
                Some(i) => (i as isize + delta).clamp(0, ids.len() as isize - 1) as usize,
                None => 0,
            };
            ctrl.selected_album_id = Some(ids[next].clone());
            ctrl.sync_current_library_view();
        }
        View::Playlists => {
            let keys_list = arranged_playlist_keys(ctrl);
            if keys_list.is_empty() {
                return;
            }
            let cur = ctrl
                .selected_playlist_key
                .as_deref()
                .and_then(|k| keys_list.iter().position(|x| x == k));
            let next = match cur {
                Some(i) => (i as isize + dy).clamp(0, keys_list.len() as isize - 1) as usize,
                None => 0,
            };
            ctrl.selected_playlist_key = Some(keys_list[next].clone());
            ctrl.sync_current_library_view();
        }
        View::Album(_) => {
            if let Some(page) = ctrl.album_page.as_mut()
                && let PageStatus::Ready(loaded) = &page.status
            {
                let len = loaded.data.song.len();
                if len > 0 {
                    let next = match page.selected_track {
                        Some(i) => (i as isize + dy).clamp(0, len as isize - 1) as usize,
                        None => 0,
                    };
                    page.selected_track = Some(next);
                    ctrl.sync_current_library_view();
                }
            }
        }
        View::Playlist(_) => {
            if let Some(page) = ctrl.playlist_page.as_mut()
                && let PageStatus::Ready(loaded) = &page.status
            {
                let len = loaded.data.entry.len();
                if len > 0 {
                    let next = match page.selected_track {
                        Some(i) => (i as isize + dy).clamp(0, len as isize - 1) as usize,
                        None => 0,
                    };
                    page.selected_track = Some(next);
                    ctrl.sync_current_library_view();
                }
            }
        }
        View::Artist(_) => {
            let cols = ctrl.grid_columns.max(1) as isize;
            if let Some(page) = ctrl.artist_page.as_mut()
                && let PageStatus::Ready(loaded) = &page.status
            {
                let data = &loaded.data;
                let sections = artist::sections(&data.artist.album);
                let tabs = artist::tabs(&sections, data.remixes.len(), data.appears_on.len());
                let active = library_ui::active_artist_filter(page.filter, &tabs);
                if active == Some(Filter::Remixed) {
                    let len = data.remixes.len();
                    if len > 0 {
                        let next = match page.selected_remix {
                            Some(i) => (i as isize + dy).clamp(0, len as isize - 1) as usize,
                            None => 0,
                        };
                        page.selected_remix = Some(next);
                        ctrl.sync_current_library_view();
                    }
                } else {
                    let ids: Vec<String> = match active {
                        Some(Filter::All) => artist::all_newest_first(&data.artist.album)
                            .into_iter()
                            .map(|a| a.id.clone())
                            .collect(),
                        Some(Filter::Group(g)) => sections
                            .iter()
                            .find(|s| s.group == g)
                            .map(|s| s.albums.iter().map(|a| a.id.clone()).collect())
                            .unwrap_or_default(),
                        Some(Filter::AppearsOn) => artist::sort_appearances(&data.appears_on)
                            .into_iter()
                            .map(|a| a.id.clone())
                            .collect(),
                        _ => Vec::new(),
                    };
                    if !ids.is_empty() {
                        let delta = dy * cols + dx;
                        let cur = page
                            .selected_album
                            .as_deref()
                            .and_then(|id| ids.iter().position(|x| x == id));
                        let next = match cur {
                            Some(i) => {
                                (i as isize + delta).clamp(0, ids.len() as isize - 1) as usize
                            }
                            None => 0,
                        };
                        page.selected_album = Some(ids[next].clone());
                        ctrl.sync_current_library_view();
                    }
                }
            }
        }
        View::Settings => {}
    }
}

fn jump_selection(ctrl: &mut Controller, first: bool, app: &MainWindow) {
    if ctrl.now_playing_open {
        let len = ctrl.shared.with_now_playing(|np| np.queue.len());
        if len > 0 {
            move_entry_selection(
                &ctrl.shared,
                &mut ctrl.np_selected_entry,
                if first { -(len as isize) } else { len as isize },
            );
            ctrl.sync_now_playing_ui();
        }
        return;
    }
    if ctrl.queue_open && ctrl.playback_ui.selected_entry.is_some() {
        let len = ctrl.shared.with_now_playing(|np| np.queue.len());
        if len > 0 {
            move_entry_selection(
                &ctrl.shared,
                &mut ctrl.playback_ui.selected_entry,
                if first { -(len as isize) } else { len as isize },
            );
            playback_ui::sync_queue_panel(app, &ctrl.shared, &ctrl.queue_model, &ctrl.playback_ui);
        }
        return;
    }
    match &ctrl.view {
        View::Albums => {
            let ids = arranged_album_ids(ctrl);
            if !ids.is_empty() {
                ctrl.selected_album_id = Some(if first {
                    ids[0].clone()
                } else {
                    ids[ids.len() - 1].clone()
                });
                ctrl.sync_current_library_view();
            }
        }
        View::Playlists => {
            let list = arranged_playlist_keys(ctrl);
            if !list.is_empty() {
                ctrl.selected_playlist_key = Some(if first {
                    list[0].clone()
                } else {
                    list[list.len() - 1].clone()
                });
                ctrl.sync_current_library_view();
            }
        }
        View::Album(_) => {
            if let Some(page) = ctrl.album_page.as_mut()
                && let PageStatus::Ready(loaded) = &page.status
                && !loaded.data.song.is_empty()
            {
                page.selected_track = Some(if first { 0 } else { loaded.data.song.len() - 1 });
                ctrl.sync_current_library_view();
            }
        }
        View::Playlist(_) => {
            if let Some(page) = ctrl.playlist_page.as_mut()
                && let PageStatus::Ready(loaded) = &page.status
                && !loaded.data.entry.is_empty()
            {
                page.selected_track = Some(if first {
                    0
                } else {
                    loaded.data.entry.len() - 1
                });
                ctrl.sync_current_library_view();
            }
        }
        View::Artist(_) | View::Settings => {}
    }
}

fn move_entry_selection(
    shared: &Arc<crate::state::Shared>,
    slot: &mut Option<player::EntryId>,
    delta: isize,
) {
    shared.with_now_playing(|np| {
        let entries = np.queue.entries();
        if entries.is_empty() {
            *slot = None;
            return;
        }
        let cur = slot.and_then(|eid| entries.iter().position(|e| e.id == eid));
        let next = match cur {
            Some(i) => (i as isize + delta).clamp(0, entries.len() as isize - 1) as usize,
            None => 0,
        };
        *slot = Some(entries[next].id);
    });
}

fn activate_selection(ctrl: &mut Controller) {
    match ctrl.view.clone() {
        View::Albums => {
            if let Some(id) = ctrl.selected_album_id.clone() {
                ctrl.navigate_to(View::Album(id));
            }
        }
        View::Playlists => {
            if let Some(key) = ctrl.selected_playlist_key.clone()
                && let Some(id) = PlaylistId::from_dom_key(&key)
            {
                ctrl.navigate_to(View::Playlist(id));
            }
        }
        View::Album(_) => {
            let idx = ctrl.album_page.as_ref().and_then(|p| p.selected_track);
            if let Some(i) = idx {
                ctrl.play_loaded_album(i, None);
            }
        }
        View::Playlist(_) => {
            let idx = ctrl.playlist_page.as_ref().and_then(|p| p.selected_track);
            if let Some(i) = idx {
                ctrl.play_loaded_playlist(i, None);
            }
        }
        View::Artist(_) => {
            let album_id = ctrl
                .artist_page
                .as_ref()
                .and_then(|p| p.selected_album.clone());
            let remix_idx = ctrl.artist_page.as_ref().and_then(|p| p.selected_remix);
            if let Some(id) = album_id {
                ctrl.navigate_to(View::Album(id));
            } else if let Some(i) = remix_idx {
                ctrl.play_loaded_artist_remix(i);
            }
        }
        View::Settings => {}
    }
}

fn play_selection(ctrl: &Controller, shuffle: Option<bool>) {
    match &ctrl.view {
        View::Albums => {
            if let Some(id) = ctrl.selected_album_id.clone() {
                let name = ctrl.album_name_for(&id);
                library_ui::play_album_by_id(
                    Arc::clone(&ctrl.shared),
                    id,
                    name,
                    shuffle.unwrap_or(false),
                    0,
                );
            }
        }
        View::Playlists => {
            if let Some(key) = ctrl.selected_playlist_key.as_deref() {
                let name = ctrl.playlist_name_for_key(key);
                playlists_ui::play_playlist_by_key(
                    Arc::clone(&ctrl.shared),
                    key,
                    name,
                    shuffle.unwrap_or(false),
                    0,
                );
            }
        }
        View::Album(_) => {
            let start = ctrl
                .album_page
                .as_ref()
                .and_then(|p| p.selected_track)
                .unwrap_or(0);
            ctrl.play_loaded_album(start, shuffle);
        }
        View::Playlist(_) => {
            let start = ctrl
                .playlist_page
                .as_ref()
                .and_then(|p| p.selected_track)
                .unwrap_or(0);
            ctrl.play_loaded_playlist(start, shuffle);
        }
        View::Artist(_) => ctrl.play_loaded_artist(shuffle.unwrap_or(false)),
        View::Settings => {}
    }
}

fn add_selection_to(ctrl: &Controller, dest: Dest) {
    let target = match &ctrl.view {
        View::Albums => ctrl.selected_album_id.as_ref().map(|id| Target::Album {
            id: id.clone(),
            name: ctrl.album_name_for(id),
        }),
        View::Playlists => ctrl.selected_playlist_key.as_deref().and_then(|key| {
            let id = PlaylistId::from_dom_key(key)?;
            Some(Target::Playlist {
                id,
                name: ctrl.playlist_name_for_key(key),
            })
        }),
        View::Album(_) => ctrl.album_page.as_ref().and_then(|page| {
            let PageStatus::Ready(loaded) = &page.status else {
                return None;
            };
            let client = ctrl.shared.client()?;
            if let Some(idx) = page.selected_track
                && let Some(song) = loaded.data.song.get(idx)
            {
                let file = loaded.files.get(idx).cloned().unwrap_or(None);
                return Some(Target::Tracks {
                    tracks: offline::tracks_from(&client, std::slice::from_ref(song), &[file]),
                    name: song.title.clone(),
                    from: Some(playback_ui::target_play_from_album_idx(
                        &loaded.data.album.id,
                        idx,
                    )),
                });
            }
            Some(Target::Album {
                id: loaded.data.album.id.clone(),
                name: loaded.data.album.name.clone(),
            })
        }),
        View::Playlist(_) => ctrl.playlist_page.as_ref().and_then(|page| {
            let PageStatus::Ready(loaded) = &page.status else {
                return None;
            };
            if let Some(idx) = page.selected_track
                && let Some(song) = loaded.data.entry.get(idx)
            {
                return Some(playlists::track_target(&loaded.tracks, idx, song, &page.id));
            }
            Some(Target::Playlist {
                id: page.id.clone(),
                name: loaded.data.playlist.name.clone(),
            })
        }),
        View::Artist(_) | View::Settings => None,
    };
    if let Some(target) = target {
        playback_ui::add_target_to_dest(&ctrl.shared, target, dest);
    }
}

fn open_menu_for_selection(ctrl: &mut Controller) {
    if ctrl.queue_open
        && let Some(eid) = ctrl.playback_ui.selected_entry
    {
        ctrl.open_queue_context_menu(&eid.to_string(), 240.0, 200.0);
        return;
    }
    match ctrl.view.clone() {
        View::Albums => {
            if let Some(id) = ctrl.selected_album_id.clone() {
                ctrl.open_album_context_menu(id, 240.0, 200.0);
            }
        }
        View::Playlists => {
            if let Some(key) = ctrl.selected_playlist_key.clone() {
                ctrl.open_playlist_context_menu(&key, 240.0, 200.0);
            }
        }
        View::Album(_) => {
            if let Some(idx) = ctrl.album_page.as_ref().and_then(|p| p.selected_track) {
                ctrl.open_album_track_context_menu(idx, 240.0, 200.0);
            }
        }
        View::Playlist(_) => {
            if let Some(idx) = ctrl.playlist_page.as_ref().and_then(|p| p.selected_track) {
                ctrl.open_playlist_track_context_menu(idx, 240.0, 200.0);
            }
        }
        View::Artist(_) | View::Settings => {}
    }
}

fn toggle_favourite_selection(ctrl: &Controller) {
    if ctrl.now_playing_open {
        let info = ctrl.shared.with_now_playing(|np| {
            np.track
                .as_ref()
                .map(|t| (t.song.id.clone(), t.song.album_id.clone()))
        });
        if let Some((sid, aid)) = info {
            crate::favourites::toggle(&ctrl.shared, StarKind::Song, sid, aid);
        }
        return;
    }
    if ctrl.queue_open
        && let Some(eid) = ctrl.playback_ui.selected_entry
    {
        let info = ctrl.shared.with_now_playing(|np| {
            np.queue
                .entries()
                .iter()
                .find(|e| e.id == eid)
                .map(|e| (e.track.song.id.clone(), e.track.song.album_id.clone()))
        });
        if let Some((sid, aid)) = info {
            crate::favourites::toggle(&ctrl.shared, StarKind::Song, sid, aid);
        }
        return;
    }
    match &ctrl.view {
        View::Albums => {
            if let Some(id) = ctrl.selected_album_id.clone() {
                crate::favourites::toggle(&ctrl.shared, StarKind::Album, id, None);
            }
        }
        View::Album(id) => {
            if let Some(page) = ctrl.album_page.as_ref()
                && let PageStatus::Ready(loaded) = &page.status
                && let Some(idx) = page.selected_track
                && let Some(song) = loaded.data.song.get(idx)
            {
                crate::favourites::toggle(
                    &ctrl.shared,
                    StarKind::Song,
                    song.id.clone(),
                    Some(loaded.data.album.id.clone()),
                );
            } else {
                crate::favourites::toggle(&ctrl.shared, StarKind::Album, id.clone(), None);
            }
        }
        View::Artist(id) => {
            crate::favourites::toggle(&ctrl.shared, StarKind::Artist, id.clone(), None);
        }
        View::Playlist(_) => {
            if let Some(page) = ctrl.playlist_page.as_ref()
                && let PageStatus::Ready(loaded) = &page.status
                && let Some(idx) = page.selected_track
                && let Some(song) = loaded.data.entry.get(idx)
            {
                crate::favourites::toggle(
                    &ctrl.shared,
                    StarKind::Song,
                    song.id.clone(),
                    song.album_id.clone(),
                );
            }
        }
        View::Playlists | View::Settings => {}
    }
}

fn remove_queue_entry_and_advance(ctrl: &mut Controller, eid: player::EntryId) {
    let next_sel = ctrl.shared.with_now_playing(|np| {
        let entries = np.queue.entries();
        let pos = entries.iter().position(|e| e.id == eid)?;
        entries
            .get(pos + 1)
            .or_else(|| pos.checked_sub(1).and_then(|p| entries.get(p)))
            .map(|e| e.id)
    });
    ctrl.playback_ui.selected_entry = next_sel;
    playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Remove(vec![eid]));
    crate::queue_store::mark_dirty();
}

fn move_selected_song(ctrl: &mut Controller, delta: isize) {
    if let Some(eid) = ctrl.playback_ui.selected_entry {
        let to = ctrl.shared.with_now_playing(|np| {
            let entries = np.queue.entries();
            let pos = entries.iter().position(|e| e.id == eid)?;
            let next = pos as isize + delta;
            (0..entries.len() as isize)
                .contains(&next)
                .then_some(next as usize)
        });
        if let Some(to) = to {
            playback_ui::send_queue_command(&ctrl.shared, PlayerCommand::Move { id: eid, to });
            crate::queue_store::mark_dirty();
        }
        return;
    }
    if let (View::Playlist(_), Some(page)) = (&ctrl.view, ctrl.playlist_page.as_ref())
        && let Some(idx) = page.selected_track
    {
        let next = idx as isize + delta;
        if next >= 0 {
            ctrl.move_loaded_playlist_track(idx, next as usize);
            if let Some(p) = ctrl.playlist_page.as_mut() {
                p.selected_track = Some(next as usize);
            }
            ctrl.sync_current_library_view();
        }
    }
}

fn resolve_album_id_for_nav(ctrl: &Controller) -> Option<String> {
    if ctrl.queue_open
        && let Some(eid) = ctrl.playback_ui.selected_entry
    {
        return ctrl.shared.with_now_playing(|np| {
            np.queue
                .entries()
                .iter()
                .find(|e| e.id == eid)
                .and_then(|e| e.track.song.album_id.clone())
        });
    }
    ctrl.shared
        .with_now_playing(|np| np.track.as_ref().and_then(|t| t.song.album_id.clone()))
}

fn resolve_artist_id_for_nav(ctrl: &Controller) -> Option<String> {
    if let View::Album(_) = &ctrl.view
        && let Some(page) = ctrl.album_page.as_ref()
        && let PageStatus::Ready(loaded) = &page.status
    {
        return loaded
            .data
            .album
            .artist_id
            .clone()
            .or_else(|| loaded.data.album.artists.first().map(|a| a.id.clone()));
    }
    ctrl.shared.with_now_playing(|np| {
        np.track.as_ref().and_then(|t| {
            t.song
                .artist_id
                .clone()
                .or_else(|| t.song.artists.first().map(|a| a.id.clone()))
        })
    })
}
