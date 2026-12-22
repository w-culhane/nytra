//! Offscreen UI snapshots using Slint's [`MinimalSoftwareWindow`] and
//! [`SoftwareRenderer`](slint::platform::software_renderer::SoftwareRenderer),
//! so UI screenshots can be captured headlessly without creating a desktop window.
//!
//! `NYTRA_SMOKE=<dir>`: installs a software-rendered Slint platform, drives
//! [`MainWindow`], saves PNG snapshots into `<dir>`, and exits.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

use crate::catalog::{Catalog, Sort};
use crate::controller::Controller;
use crate::state::Shared;
use crate::{MainWindow, keys_ui};

pub fn dir() -> Option<PathBuf> {
    std::env::var_os("NYTRA_SMOKE")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

const DEFAULT_SIZE: (u32, u32) = (1200, 800);

/// Viewport size for smoke runs, overridable via `NYTRA_SMOKE_SIZE=WxH`.
pub fn size() -> (u32, u32) {
    std::env::var("NYTRA_SMOKE_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or(DEFAULT_SIZE)
}

type UiTask = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct QueueState {
    tasks: VecDeque<UiTask>,
    quit: bool,
}

#[derive(Clone)]
struct EventQueue {
    inner: Arc<(Mutex<QueueState>, Condvar)>,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(QueueState::default()), Condvar::new())),
        }
    }

    fn push(&self, task: UiTask) {
        let (lock, cv) = &*self.inner;
        lock.lock().unwrap().tasks.push_back(task);
        cv.notify_all();
    }

    fn drain(&self) -> Vec<UiTask> {
        let (lock, _) = &*self.inner;
        lock.lock().unwrap().tasks.drain(..).collect()
    }

    fn mark_quit(&self) {
        let (lock, cv) = &*self.inner;
        lock.lock().unwrap().quit = true;
        cv.notify_all();
    }

    fn wait_for_events(&self, timeout: Duration) {
        let (lock, cv) = &*self.inner;
        let guard = lock.lock().unwrap();
        if guard.tasks.is_empty() && !guard.quit {
            let _ = cv.wait_timeout(guard, timeout);
        }
    }
}

struct SmokeProxy {
    queue: EventQueue,
}

impl EventLoopProxy for SmokeProxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        self.queue.mark_quit();
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: UiTask) -> Result<(), slint::EventLoopError> {
        self.queue.push(event);
        Ok(())
    }
}

struct SmokePlatform {
    window: Rc<MinimalSoftwareWindow>,
    queue: EventQueue,
    started: Instant,
    window_taken: AtomicBool,
}

impl Platform for SmokePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let _ = self.window_taken.swap(true, Ordering::AcqRel);
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.started.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(SmokeProxy {
            queue: self.queue.clone(),
        }))
    }
}

/// Handle returned by [`install_platform`] when `NYTRA_SMOKE` is set.
pub struct SmokeSession {
    app: slint::Weak<MainWindow>,
    window: Rc<MinimalSoftwareWindow>,
    queue: EventQueue,
    width: u32,
    height: u32,
    pixels: Vec<Rgb8Pixel>,
}

/// Installs the headless Slint software renderer platform if `NYTRA_SMOKE` is set.
/// Must be called before creating [`MainWindow`].
pub fn install_platform() -> Option<SmokeSession> {
    dir()?;
    let (width, height) = size();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    window.set_size(PhysicalSize::new(width, height));
    let queue = EventQueue::new();
    let platform = SmokePlatform {
        window: window.clone(),
        queue: queue.clone(),
        started: Instant::now(),
        window_taken: AtomicBool::new(false),
    };
    slint::platform::set_platform(Box::new(platform)).expect("install Slint smoke platform");
    Some(SmokeSession {
        app: slint::Weak::default(),
        window,
        queue,
        width,
        height,
        pixels: vec![Rgb8Pixel::default(); (width * height) as usize],
    })
}

impl SmokeSession {
    fn pump_once(&mut self, shared: &Arc<Shared>) {
        slint::platform::update_timers_and_animations();
        for task in self.queue.drain() {
            task();
        }
        shared.drain_notifications();
        let stride = self.width as usize;
        let pixels = &mut self.pixels;
        self.window.draw_if_needed(|renderer| {
            renderer.render(pixels, stride);
        });
    }

    fn wait_until(
        &mut self,
        shared: &Arc<Shared>,
        what: &str,
        timeout: Duration,
        mut pred: impl FnMut() -> bool,
    ) -> Result<(), String> {
        let start = Instant::now();
        loop {
            self.pump_once(shared);
            if pred() {
                println!("smoke: {:>6} ms  {what}", start.elapsed().as_millis());
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(format!("timed out waiting for {what}"));
            }
            self.queue.wait_for_events(Duration::from_millis(20));
        }
    }

    fn settle(&mut self, shared: &Arc<Shared>, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            self.pump_once(shared);
            self.queue.wait_for_events(Duration::from_millis(16));
        }
        self.window.request_redraw();
        self.pump_once(shared);
    }

    /// Runs the animations for `duration`, then draws one frame: a debug build
    /// draws too slowly to catch a fade frame by frame. The app gets none of
    /// its notifications meanwhile, since e.g. a cover arriving for the song
    /// playing would replace one that a check set.
    fn draw_after(&mut self, duration: Duration) {
        let end = Instant::now() + duration;
        slint::platform::update_timers_and_animations();
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            slint::platform::update_timers_and_animations();
        }
        let stride = self.width as usize;
        let pixels = &mut self.pixels;
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            renderer.render(pixels, stride);
        });
    }

    fn snapshot(&mut self, shared: &Arc<Shared>, name: &str) -> Result<PathBuf, String> {
        self.window.request_redraw();
        self.pump_once(shared);
        let path = dir()
            .ok_or("NYTRA_SMOKE not set")?
            .join(format!("{name}.png"));
        let mut raw = Vec::with_capacity(self.pixels.len() * 3);
        for px in &self.pixels {
            raw.push(px.r);
            raw.push(px.g);
            raw.push(px.b);
        }
        let img = image::RgbImage::from_raw(self.width, self.height, raw)
            .ok_or_else(|| "framebuffer size mismatch".to_owned())?;
        img.save(&path).map_err(|e| format!("save {name}: {e}"))?;
        println!("smoke: saved {}", path.display());
        Ok(path)
    }
}

impl SmokeSession {
    /// Presses and releases a key, as the window system would send it.
    fn press(&mut self, shared: &Arc<Shared>, text: impl Into<slint::SharedString>) {
        use slint::platform::WindowEvent;
        let text = text.into();
        if let Some(app) = self.app.upgrade() {
            // As the window's own input does.
            crate::input::rescue_focus(&app);
        }
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.settle(shared, Duration::from_millis(60));
    }
}

/// Runs the offscreen smoke scenario and saves PNG snapshots into `NYTRA_SMOKE`.
pub fn run(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    mut session: SmokeSession,
) -> Result<(), String> {
    let _ = app.show();
    session.app = app.as_weak();
    session.wait_until(shared, "login restore", Duration::from_secs(10), || {
        !shared.restoring()
    })?;
    session.settle(shared, Duration::from_millis(120));
    session.snapshot(shared, "01-login")?;

    check_clicks_after_window_drag(app, shared, &mut session)?;

    // No hover, nor a tooltip, over the snapshots.
    session
        .window
        .dispatch_event(slint::platform::WindowEvent::PointerExited);

    if app.get_signed_in() {
        return Err("smoke run started already signed in".into());
    }
    if std::env::var_os("NYTRA_SERVER").is_none() {
        println!("smoke: NYTRA_SERVER unset, stopping at login");
        return Ok(());
    }

    // A login refused must not keep the next one from being sent.
    let password = app.get_login_password();
    app.set_login_password("not the password".into());
    app.invoke_login_submit();
    session.wait_until(shared, "login refused", Duration::from_secs(30), || {
        !app.get_login_error().is_empty()
    })?;
    app.set_login_password(password);

    app.invoke_login_submit();
    session.wait_until(shared, "sign-in complete", Duration::from_secs(30), || {
        app.get_signed_in() || (!app.get_login_busy() && !app.get_login_error().is_empty())
    })?;
    if !app.get_login_error().is_empty() {
        return Err(format!("login failed: {}", app.get_login_error()));
    }

    session.wait_until(shared, "album catalog", Duration::from_secs(60), || {
        matches!(shared.catalog(), Catalog::Ready(_) | Catalog::Failed)
    })?;
    if matches!(shared.catalog(), Catalog::Failed) {
        return Err("catalog failed to load".into());
    }
    session.settle(shared, Duration::from_millis(250));
    session.snapshot(shared, "02-albums")?;

    if std::env::var("NYTRA_SMOKE_PERF")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0")
    {
        return run_perf_benchmarks(app, shared, ctrl, &mut session);
    }

    // Some checks point at places known only for the default window size.
    let default_size = (session.width, session.height) == DEFAULT_SIZE;
    if default_size {
        check_sort_dropdown(shared, &mut session)?;
        check_card_raises(shared, &mut session)?;
        check_queue_panel_takes_two_columns(app, shared, ctrl, &mut session)?;
    } else {
        println!("smoke: not the default size, skipping the checks that point at places");
    }
    check_cursor_starts_in_view(app, shared, ctrl, &mut session)?;
    check_covers_follow_scale(app, shared, &mut session)?;
    check_back_keeps_scroll(app, shared, ctrl, &mut session)?;

    // Open first album if catalog is non-empty
    let (first_album, second_album) = match shared.catalog() {
        Catalog::Ready(albums) => (
            albums.first().map(|a| a.id.clone()),
            albums.get(1).map(|a| a.id.clone()),
        ),
        _ => (None, None),
    };
    if let Some(id) = first_album {
        app.invoke_open_album(id.into());
        session.wait_until(shared, "album detail", Duration::from_secs(20), || {
            app.get_album_status() == "ready" || app.get_album_status() == "failed"
        })?;
        session.settle(shared, Duration::from_millis(200));
        session.snapshot(shared, "03-album")?;

        // Going back to a page already visited must show it at once, not
        // load it again.
        if let Some(other) = second_album
            && app.get_album_status() == "ready"
        {
            app.invoke_open_album(other.into());
            session.wait_until(shared, "second album", Duration::from_secs(20), || {
                app.get_album_status() != "loading"
            })?;
            app.invoke_go_back();
            if app.get_album_status() != "ready" {
                return Err(format!(
                    "back to a visited album shows it as {}",
                    app.get_album_status()
                ));
            }
            session.settle(shared, Duration::from_millis(200));
            println!("smoke: back to a visited album is instant");
        }

        if app.get_album_status() == "ready" {
            if default_size {
                check_hover_survives_enqueue(app, shared, &mut session)?;
            }
            check_keys_after_search(app, shared, ctrl, &mut session)?;
            check_tab_reaches_buttons(app, shared, ctrl, &mut session)?;
            check_menu_by_keyboard(shared, ctrl, &mut session)?;
            app.invoke_album_play();
            session.wait_until(shared, "playback start", Duration::from_secs(15), || {
                app.get_player_has_track()
            })?;
            session.settle(shared, Duration::from_millis(250));
            session.snapshot(shared, "04-playing")?;

            app.invoke_player_open_now_playing();
            session.settle(shared, Duration::from_millis(400));
            session.snapshot(shared, "05-now-playing")?;
            app.invoke_player_toggle_pause();
            session.wait_until(shared, "pause", Duration::from_secs(5), || {
                !app.get_np_playing()
            })?;
            session.settle(shared, Duration::from_millis(400));
            session.snapshot(shared, "05-now-playing-paused")?;
            app.invoke_player_toggle_pause();
            check_cover_crossfade(app, &mut session)?;
            check_now_playing_leaves(app, shared, &mut session)?;
        }
    }

    // Open the first artist the catalog names (NYTRA_SMOKE_ARTIST picks another by id)
    let artist = std::env::var("NYTRA_SMOKE_ARTIST")
        .ok()
        .or_else(|| match shared.catalog() {
            Catalog::Ready(albums) => albums.iter().find_map(|a| a.artist_id.clone()),
            _ => None,
        });
    if let Some(id) = artist {
        app.invoke_open_artist(id.into());
        session.wait_until(shared, "artist page", Duration::from_secs(20), || {
            app.get_artist_status() != "loading"
        })?;
        session.settle(shared, Duration::from_millis(300));
        session.snapshot(shared, "05-artist")?;
        check_remix_by_keyboard(app, shared, ctrl, &mut session)?;
        app.invoke_go_back();
        session.settle(shared, Duration::from_millis(80));
    }

    app.invoke_switch_tab("playlists".into());
    session.settle(shared, Duration::from_millis(300));
    session.snapshot(shared, "05-playlists")?;
    app.invoke_playlists_create();
    session.settle(shared, Duration::from_millis(120));
    // Typed without a click first: the dialog's name field has the focus.
    session.press(shared, "M");
    session.snapshot(shared, "05-playlist-dialog")?;
    if app.get_playlist_dialog_name() != "M" {
        return Err("the playlist dialog's name field doesn't get what's typed".into());
    }
    // Tab goes round the dialog, never to the page behind it.
    for _ in 0..7 {
        session.press(shared, slint::platform::Key::Tab);
        if app.get_search_has_focus() {
            return Err("Tab left the playlist dialog".into());
        }
    }
    session.snapshot(shared, "05-playlist-dialog-tab")?;
    app.invoke_playlist_dialog_dismiss();
    session.settle(shared, Duration::from_millis(80));

    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::Help);
    session.settle(shared, Duration::from_millis(120));
    session.snapshot(shared, "06-help")?;
    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::Back);

    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::Settings);
    session.settle(shared, Duration::from_millis(150));
    session.snapshot(shared, "07-settings")?;
    session.press(shared, slint::platform::Key::End);
    session.settle(shared, Duration::from_millis(150));
    session.snapshot(shared, "07-settings-end")?;

    shared.show_popup(crate::state::Popup {
        title: "A long explanation (smoke check)".into(),
        detail: "The buttons below must stay in view, whatever the server says. ".repeat(40),
        playback: true,
    });
    session.settle(shared, Duration::from_millis(150));
    session.snapshot(shared, "08-error")?;
    session.press(shared, slint::platform::Key::Escape);

    app.invoke_sign_out();
    session.wait_until(shared, "sign out", Duration::from_secs(10), || {
        !app.get_signed_in()
    })?;
    Ok(())
}

/// A card under the pointer is raised onto its own surface and shadow, stays
/// raised over its artist link, and settles again when the pointer leaves. Points at the second card of the
/// second row (see `02-albums.png`) and saves `02-albums-raised.png` to judge
/// the shadow and stacking by eye. The software renderer draws no
/// `transform-scale`, so the card's growth, and the nudge that keeps it inside
/// its list, show only in the real app.
fn check_card_raises(shared: &Arc<Shared>, session: &mut SmokeSession) -> Result<(), String> {
    use slint::LogicalPosition as Pos;
    use slint::platform::WindowEvent;

    // Inside the card's padding, right of its cover: bare until it is raised.
    const PAD: (usize, usize) = (398, 400);
    // Just below the card: its shadow, all that shows a raised card in the
    // light look, where its surface is as white as the page.
    const SHADOW: (usize, usize) = (304, 541);
    let pixel = |session: &SmokeSession| {
        [PAD, SHADOW].map(|(x, y)| {
            let px = session.pixels[y * session.width as usize + x];
            (px.r, px.g, px.b)
        })
    };
    let window = Rc::clone(&session.window);
    let point = |session: &mut SmokeSession, x: f32, y: f32| {
        window.dispatch_event(WindowEvent::PointerMoved {
            position: Pos::new(x, y),
        });
        session.settle(shared, Duration::from_millis(250));
    };

    let idle = pixel(session);
    point(session, 300.0, 400.0);
    let raised = pixel(session);
    session.snapshot(shared, "02-albums-raised")?;
    // Onto its artist link, which must keep the card raised: a card that
    // settled would slide the link from under the pointer, and rise again.
    point(session, 304.0, 521.0);
    let on_link = pixel(session);
    // Over the player bar, so later snapshots show no raised card.
    point(session, 300.0, 760.0);
    if raised == idle {
        return Err("a hovered card is not raised onto its surface".into());
    }
    if on_link != raised {
        return Err("a card settles while the pointer is on its artist link".into());
    }
    if pixel(session) != idle {
        return Err("a card stays raised after the pointer leaves it".into());
    }
    println!("smoke: a hovered card is raised, over its link too, and settles again");
    Ok(())
}

/// Going back from an album finds the grid scrolled where it was left, and a
/// search that leaves fewer rows than that still shows them.
fn check_back_keeps_scroll(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    let Catalog::Ready(albums) = shared.catalog() else {
        return Ok(());
    };
    let rows = slint::Model::row_count(&app.get_album_rows()) as i32;
    if rows < 8 {
        return Ok(());
    }
    let grid = Rc::clone(&ctrl.borrow().album_grid);
    let covers_in = |session: &mut SmokeSession| {
        session.settle(shared, Duration::from_millis(250));
        session.wait_until(shared, "grid covers", Duration::from_secs(30), || {
            !grid.waiting_on_covers()
        })?;
        session.settle(shared, Duration::from_millis(250));
        Ok::<_, String>(())
    };

    let steer = app.global::<crate::Steer>();
    steer.set_reveal_list("main".into());
    steer.set_reveal_row(rows / 2);
    steer.set_anchor(false);
    steer.set_reveal_tick(steer.get_reveal_tick().wrapping_add(1));
    covers_in(session)?;
    let left_at = app.get_albums_scroll_y();
    if left_at >= 0.0 {
        return Err("back check: the album grid did not scroll".into());
    }
    session.snapshot(shared, "02-albums-scrolled")?;
    let before = session.pixels.clone();

    app.invoke_open_album(albums[0].id.clone().into());
    session.wait_until(
        shared,
        "album to go back from",
        Duration::from_secs(20),
        || app.get_album_status() != "loading",
    )?;
    session.settle(shared, Duration::from_millis(200));
    app.invoke_go_back();
    covers_in(session)?;
    session.snapshot(shared, "02-albums-back")?;
    let back_at = app.get_albums_scroll_y();
    if (back_at - left_at).abs() > 0.5 {
        return Err(format!(
            "back to the album grid scrolled it from {left_at} to {back_at}"
        ));
    }
    let changed = before
        .iter()
        .zip(&session.pixels)
        .filter(|(a, b)| a != b)
        .count();
    if changed > before.len() / 100 {
        return Err(format!(
            "back to the album grid shows something else ({changed} pixels differ)"
        ));
    }

    // Through no rows at all, which drops the grid, to a few.
    for query in ["no album is called this", albums[0].name.as_str()] {
        shared.update_library(|lib| lib.query = query.into());
        session.settle(shared, Duration::from_millis(250));
    }
    session.snapshot(shared, "02-albums-searched")?;
    let found = slint::Model::row_count(&app.get_album_rows());
    let searched_at = app.get_albums_scroll_y();
    shared.update_library(|lib| lib.query.clear());
    app.set_albums_scroll_y(0.0);
    session.settle(shared, Duration::from_millis(250));
    if found == 1 && searched_at < 0.0 {
        return Err(format!(
            "one row of search results is scrolled out of view ({searched_at})"
        ));
    }
    println!("smoke: back to the album grid keeps its scroll position");
    Ok(())
}

/// Regression check for a click dropping the hover under a still pointer: a
/// track row's add-to-queue button changes the queue, and the list update that
/// follows must keep the row (and its hover) rather than rebuild it. Points at
/// the album page's first track row, adds it to the queue, and expects the row
/// to look hovered still.
fn check_hover_survives_enqueue(
    app: &MainWindow,
    shared: &Arc<Shared>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    use slint::LogicalPosition as Pos;
    use slint::platform::WindowEvent;

    // Right of the first row's title, clear of its text and buttons (see
    // `03-album.png`): the tracks panel starts at the top bar's foot, with a
    // heading first on an album of several discs.
    let tracks = app.get_album_tracks();
    let heading = slint::Model::row_data(&tracks, 0).is_some_and(|row| row.is_disc_header);
    let row = (800.0, if heading { 115.0 } else { 83.0 });
    let pixel = |session: &SmokeSession| {
        let px = session.pixels[row.1 as usize * session.width as usize + row.0 as usize];
        (px.r, px.g, px.b)
    };
    let window = Rc::clone(&session.window);
    let point = |session: &mut SmokeSession, (x, y): (f32, f32)| {
        window.dispatch_event(WindowEvent::PointerMoved {
            position: Pos::new(x, y),
        });
        session.settle(shared, Duration::from_millis(120));
    };

    let idle = pixel(session);
    point(session, row);
    let hovered = pixel(session);
    if hovered == idle {
        return Err("hover check: the pointer is not over the first track row".into());
    }
    app.invoke_album_enqueue_track(0);
    session.settle(shared, Duration::from_millis(250));
    let after = pixel(session);
    // Off the list again, so later snapshots show no hover.
    point(session, (800.0, 500.0));
    if after != hovered {
        return Err("adding a track to the queue dropped its row's hover".into());
    }
    println!("smoke: a row keeps its hover through a click on it");
    Ok(())
}

/// Opening a page from the search field takes the field away; the shortcuts
/// must work there still.
fn check_keys_after_search(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    app.invoke_go_back();
    session.settle(shared, Duration::from_millis(80));
    app.invoke_focus_search();
    session.settle(shared, Duration::from_millis(80));
    if !app.get_search_has_focus() {
        return Err("the search field didn't take the focus".into());
    }
    let Catalog::Ready(albums) = shared.catalog() else {
        return Ok(());
    };
    app.invoke_open_album(albums[0].id.clone().into());
    session.settle(shared, Duration::from_millis(200));
    session.press(shared, "?");
    if !ctrl.borrow().help_open {
        return Err("no shortcut works on a page opened from the search field".into());
    }
    session.press(shared, slint::platform::Key::Escape);
    if ctrl.borrow().help_open {
        return Err("Escape left the help open".into());
    }
    println!("smoke: shortcuts work on a page opened from the search field");
    Ok(())
}

/// On an album: the menu of the track under the cursor, with only the keyboard.
fn check_menu_by_keyboard(
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    use slint::platform::Key;
    let queued = || shared.with_now_playing(|np| np.queue.len());
    let before = queued();
    session.press(shared, Key::DownArrow);
    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::QueueMenu);
    session.settle(shared, Duration::from_millis(80));
    // Play next, then Add to queue.
    session.press(shared, Key::DownArrow);
    session.press(shared, Key::DownArrow);
    session.snapshot(shared, "03-album-menu")?;
    session.press(shared, Key::Return);
    session.settle(shared, Duration::from_millis(200));
    if ctrl.borrow().playback_ui.context_menu.is_some() {
        return Err("Enter left the menu open".into());
    }
    if queued() != before + 1 {
        return Err(format!(
            "Add to queue from the menu took the queue from {before} to {}",
            queued()
        ));
    }
    println!("smoke: the context menu works from the keyboard");
    Ok(())
}

/// Tab reaches the page's first button, Enter presses it, and the keyboard
/// still works once that has taken the button away. Leaves the album open.
fn check_tab_reaches_buttons(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    use slint::platform::Key;
    let album = app.get_album_id();
    let focused = || app.global::<crate::Layers>().get_control_focused();
    app.invoke_focus_root();
    session.press(shared, Key::Tab);
    if !focused() {
        return Err("Tab doesn't reach a button".into());
    }
    session.snapshot(shared, "03-album-tab")?;
    session.press(shared, Key::Escape);
    if focused() || app.get_active_view() != "album" {
        return Err("Escape doesn't just let go of the button".into());
    }
    // The first button is Back.
    session.press(shared, Key::Tab);
    session.press(shared, Key::Return);
    if app.get_active_view() == "album" {
        return Err("Enter doesn't press the button Tab reached".into());
    }
    session.press(shared, "?");
    if !ctrl.borrow().help_open {
        return Err("the keyboard is dead after a button took its page away".into());
    }
    session.press(shared, Key::Escape);
    app.invoke_open_album(album);
    session.wait_until(shared, "album again", Duration::from_secs(20), || {
        app.get_album_status() == "ready"
    })?;
    println!("smoke: Tab reaches the buttons and Enter presses them");
    Ok(())
}

/// On an artist page with remixes: Enter plays the one under the cursor.
fn check_remix_by_keyboard(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    use slint::{Model, platform::Key};
    if !app.get_artist_tabs().iter().any(|t| t.key == "remixed") {
        return Ok(());
    }
    app.invoke_artist_select_tab("remixed".into());
    session.settle(shared, Duration::from_millis(150));
    session.press(shared, Key::DownArrow);
    session.press(shared, Key::DownArrow);
    session.snapshot(shared, "05-artist-remixes")?;
    let Some(row) = app.get_artist_remix_tracks().iter().find(|r| r.selected) else {
        return Err("the arrow keys put no cursor on the remixes".into());
    };
    session.press(shared, Key::Return);
    session.settle(shared, Duration::from_millis(500));
    let playing = shared.with_now_playing(|np| np.track.as_ref().map(|t| t.song.id.clone()));
    if playing.as_deref() != Some(row.song_id.as_str()) {
        return Err(format!("Enter on {:?} played {playing:?}", row.title));
    }
    ctrl.borrow().sync_current_library_view();
    println!("smoke: Enter plays the remix under the cursor");
    Ok(())
}

/// The sort order picker: clicking it opens its list, and clicking an
/// option there sorts by it. Closing the list destroys the option, so a
/// handler that closed it first lost the choice.
fn check_sort_dropdown(shared: &Arc<Shared>, session: &mut SmokeSession) -> Result<(), String> {
    use slint::LogicalPosition as Pos;
    use slint::platform::{PointerEventButton, WindowEvent};

    // In the smoke window's toolbar: the picker, and its list's second
    // option (Artist) below it.
    const PICKER: Pos = Pos::new(590.0, 28.0);
    const SECOND: Pos = Pos::new(590.0, 96.0);

    let window = Rc::clone(&session.window);
    let click = |session: &mut SmokeSession, position: Pos| {
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        session.pump_once(shared);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        session.pump_once(shared);
    };
    let original = shared.library().order.by;
    if original != Sort::Name {
        return Err(format!("sort picker check: starts sorted by {original:?}"));
    }
    click(session, PICKER);
    session.settle(shared, Duration::from_millis(100));
    session.snapshot(shared, "02-sort-open")?;
    click(session, SECOND);
    session.settle(shared, Duration::from_millis(100));
    let picked = shared.library().order.by;
    // Back to the original order for the checks after this one.
    shared.update_library(|lib| lib.order.by = original);
    session.settle(shared, Duration::from_millis(100));
    if picked != Sort::Artist {
        return Err(format!("sort picker check: picking Artist left {picked:?}"));
    }
    // The same from the keyboard.
    click(session, PICKER);
    session.press(shared, slint::platform::Key::DownArrow);
    session.press(shared, slint::platform::Key::Return);
    let picked = shared.library().order.by;
    shared.update_library(|lib| lib.order.by = original);
    session.settle(shared, Duration::from_millis(100));
    if picked != Sort::Artist {
        return Err(format!("sort picker check: Down and Enter left {picked:?}"));
    }
    println!("smoke: the sort picker sorts by the option clicked or entered");
    Ok(())
}

/// Regression check for the pointer grab left behind by a compositor-driven
/// window move or resize: Wayland never delivers the button release that ends
/// one, so the press that started it must not swallow the next click. Plays a
/// press (plus a move past the drag threshold) with no release on the title
/// bar and on a resize edge, then expects a click on the minimize button to
/// land each time.
fn check_clicks_after_window_drag(
    app: &MainWindow,
    shared: &Arc<Shared>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    use slint::LogicalPosition as Pos;
    use slint::platform::{PointerEventButton, WindowEvent};

    const BAR_Y: f32 = 20.0;
    // Longer than the double-click interval, so separate clicks stay separate.
    const GAP: Duration = Duration::from_millis(600);

    // Minimizing does nothing offscreen, so counting it instead is harmless.
    let minimized = Rc::new(Cell::new(0u32));
    let count = Rc::clone(&minimized);
    app.global::<crate::WindowActions>()
        .on_minimize(move || count.set(count.get() + 1));

    let window = Rc::clone(&session.window);
    let click = |session: &mut SmokeSession, x: f32| -> bool {
        let before = minimized.get();
        let position = Pos::new(x, BAR_Y);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        session.pump_once(shared);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        session.pump_once(shared);
        minimized.get() > before
    };

    // Minimize is the leftmost window control: walk right until a click hits it.
    let (width, height) = (session.width as f32, session.height as f32);
    let mut x = width - 200.0;
    while !click(session, x) {
        x += 6.0;
        if x >= width {
            return Err("window drag check: minimize button not found".into());
        }
    }

    let starts = [
        ("move", Pos::new(300.0, BAR_Y), Pos::new(320.0, BAR_Y + 2.0)),
        (
            "resize",
            Pos::new(2.0, height / 2.0),
            Pos::new(2.0, height / 2.0),
        ),
    ];
    for (what, from, to) in starts {
        session.settle(shared, GAP);
        window.dispatch_event(WindowEvent::PointerMoved { position: from });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: from,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerMoved { position: to });
        session.settle(shared, GAP);
        if !click(session, x) {
            return Err(format!(
                "first click after a window {what} was swallowed (stuck pointer grab)"
            ));
        }
    }
    session.settle(shared, GAP);
    println!("smoke: clicks land after window move and resize");
    Ok(())
}

/// The first arrow key only shows the cursor, on an album in view; the pointer
/// hides it again; the next keys move it.
fn check_cursor_starts_in_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    use crate::keys::Command;
    let Catalog::Ready(albums) = shared.catalog() else {
        return Ok(());
    };
    let columns = ctrl.borrow().grid_columns;
    if albums.len() <= columns {
        return Ok(());
    }
    let steer = app.global::<crate::Steer>();
    let mut press = |command| {
        keys_ui::run_command(&mut ctrl.borrow_mut(), command);
        session.settle(shared, Duration::from_millis(80));
        ctrl.borrow().selected_album_id.clone()
    };
    let first = press(Command::Down);
    if first.is_none() || !steer.get_keys() {
        return Err("the first arrow key did not show a cursor".into());
    }
    steer.set_keys(false);
    if press(Command::Down) != first {
        return Err("the arrow key that brings the cursor back also moved it".into());
    }
    if press(Command::Down) == first {
        return Err("the arrow key did not move the cursor".into());
    }
    if press(Command::Up) != first {
        return Err("the cursor did not return to where it started".into());
    }
    eprintln!("smoke: the cursor starts in view and follows the keys");
    ctrl.borrow_mut().selected_album_id = None;
    ctrl.borrow().sync_current_library_view();
    steer.set_keys(false);
    Ok(())
}

/// Now playing fades in and out, at once under reduced motion, and a click
/// while it fades out reaches the page. Leaves it closed.
fn check_now_playing_leaves(
    app: &MainWindow,
    shared: &Arc<Shared>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    const SETTLED: Duration = Duration::from_millis(400);
    const MIDWAY: Duration = Duration::from_millis(40);
    let differ = |a: &[Rgb8Pixel], b: &[Rgb8Pixel]| {
        let changed = a.iter().zip(b).filter(|(a, b)| a != b).count();
        changed > a.len() / 20
    };
    let theme = app.global::<crate::Theme>();
    let reduced = theme.get_reduced_motion();
    theme.set_reduced_motion(false);

    // Reading an animated property starts it, as drawing it would, but a debug
    // build may take longer to draw a frame than the fade lasts; so would the
    // clock be behind by the last frame drawn.
    let start_fade = || {
        slint::platform::update_timers_and_animations();
        app.get_np_shown();
    };

    app.invoke_np_close();
    session.settle(shared, SETTLED);
    let page = session.pixels.clone();
    app.invoke_player_open_now_playing();
    start_fade();
    session.draw_after(MIDWAY);
    let opening = session.pixels.clone();
    session.settle(shared, SETTLED);
    let open = session.pixels.clone();
    if !differ(&opening, &page) || !differ(&opening, &open) {
        return Err("now playing didn't fade in".to_owned());
    }
    app.invoke_np_close();
    start_fade();
    session.draw_after(MIDWAY);
    if !differ(&session.pixels, &page) || !differ(&session.pixels, &open) {
        return Err(format!(
            "now playing didn't fade out: {} shown midway",
            app.get_np_shown()
        ));
    }

    // The player bar's cover, which opens now playing again.
    let position = slint::LogicalPosition::new(50.0, session.height as f32 - 46.0);
    let button = slint::platform::PointerEventButton::Left;
    let window = Rc::clone(&session.window);
    // As the winit filter does, which a smoke run has none of.
    crate::input::finish_closing(app);
    window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    session.pump_once(shared);
    if !app.get_np_open() {
        return Err("a click while now playing fades out missed the page".to_owned());
    }
    session.settle(shared, SETTLED);
    if !differ(&session.pixels, &page) {
        return Err("now playing didn't open again".to_owned());
    }

    theme.set_reduced_motion(true);
    app.invoke_np_close();
    session.draw_after(Duration::from_millis(20));
    if differ(&session.pixels, &page) {
        return Err("now playing didn't close at once under reduced motion".to_owned());
    }
    theme.set_reduced_motion(reduced);
    window.dispatch_event(slint::platform::WindowEvent::PointerExited);
    session.settle(shared, Duration::from_millis(80));
    println!("smoke: now playing fades in and out, and lets clicks through");
    Ok(())
}

/// Now playing's cover fades to the next song's, holding the last one while
/// that loads, and changes at once under reduced motion.
fn check_cover_crossfade(app: &MainWindow, session: &mut SmokeSession) -> Result<(), String> {
    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    let plain = |[r, g, b]: [u8; 3]| {
        let mut buf = slint::SharedPixelBuffer::<Rgb8Pixel>::new(8, 8);
        buf.make_mut_slice().fill(Rgb8Pixel { r, g, b });
        slint::Image::from_rgb8(buf)
    };
    let expect = |session: &SmokeSession, what: &str, want: [u8; 3]| {
        let hits = session
            .pixels
            .iter()
            .filter(|p| [p.r, p.g, p.b] == want)
            .count();
        // A cover is at least 120 px wide.
        if hits > 100 * 100 {
            Ok(())
        } else {
            Err(format!("now playing cover: {what}, {hits} px of {want:?}"))
        }
    };
    let blends = |session: &SmokeSession| {
        session
            .pixels
            .iter()
            .filter(|p| p.r > 20 && p.g > 20 && p.b == 0)
            .count()
    };
    let theme = app.global::<crate::Theme>();
    let reduced = theme.get_reduced_motion();
    let settled = Duration::from_millis(700);

    theme.set_reduced_motion(false);
    app.set_np_cover(plain(RED));
    app.set_np_cover_of("smoke-red".into());
    session.draw_after(settled);
    expect(session, "first", RED)?;

    // The next one is still loading, then has a stand-in: the last stays.
    app.set_np_cover(slint::Image::default());
    app.set_np_cover_of("smoke-green".into());
    session.draw_after(Duration::from_millis(60));
    expect(session, "held while the next loads", RED)?;
    app.set_np_cover(plain(BLUE));
    app.set_np_cover_settled(false);
    session.draw_after(Duration::from_millis(60));
    expect(session, "held over a stand-in", RED)?;

    app.set_np_cover(plain(GREEN));
    app.set_np_cover_settled(true);
    session.draw_after(Duration::from_millis(150));
    if blends(session) < 100 * 100 {
        return Err("now playing cover didn't fade to the next".to_owned());
    }
    session.draw_after(settled);
    expect(session, "after the fade", GREEN)?;

    // A stand-in shows once its picture takes too long, until it comes.
    app.set_np_cover(plain(BLUE));
    app.set_np_cover_of("smoke-slow".into());
    app.set_np_cover_settled(false);
    session.draw_after(Duration::from_millis(1100));
    expect(session, "a stand-in after the wait", BLUE)?;
    app.set_np_cover(plain(RED));
    app.set_np_cover_settled(true);
    session.draw_after(settled);
    expect(session, "in place of its stand-in", RED)?;

    theme.set_reduced_motion(true);
    app.set_np_cover(plain(BLUE));
    app.set_np_cover_of("smoke-blue".into());
    session.draw_after(Duration::from_millis(40));
    expect(session, "at once under reduced motion", BLUE)?;
    theme.set_reduced_motion(reduced);
    println!("smoke: now playing's cover fades to the next song's");
    Ok(())
}

/// Covers are decoded for the window's scale factor (see `covers::Shown`):
/// when it changes, as on moving to another monitor, they're decoded for the
/// new one.
fn check_covers_follow_scale(
    app: &MainWindow,
    shared: &Arc<Shared>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    let set = |session: &mut SmokeSession, scale: f32| {
        app.window()
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        // Runs the change handlers and timers without drawing: the smoke
        // framebuffer is sized for the scale factor the run started at.
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            for task in session.queue.drain() {
                task();
            }
            shared.drain_notifications();
            session.queue.wait_for_events(Duration::from_millis(10));
        }
    };
    let before = crate::covers::shown_sizes().scale;
    set(session, 2.0);
    let doubled = crate::covers::shown_sizes().scale;
    set(session, before);
    let back = crate::covers::shown_sizes().scale;
    // Back at the run's scale before anything draws again.
    session.settle(shared, Duration::from_millis(50));
    if doubled != 2.0 || back != before {
        return Err(format!(
            "covers didn't follow the scale factor: {before} -> {doubled} -> {back}"
        ));
    }
    println!("smoke: covers follow the window's scale factor");
    Ok(())
}

/// Regression check for album covers resizing when the queue panel opens: the
/// panel is sized to take exactly two grid columns, so the cards left keep
/// their width (to within the half pixel the panel spares for rounding).
fn check_queue_panel_takes_two_columns(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    // The grid's own width (see `AlbumsView`): the window less its edges and
    // the scrollbar gutter, and with the panel open, less the panel.
    const EDGES: f32 = 2.0 * 12.0 + 4.0;
    const GAP: f32 = 2.0;
    let card = |grid: f32, cols: usize| (grid - (cols as f32 - 1.0) * GAP) / cols as f32;

    let closed = ctrl.borrow().grid_columns;
    // Too narrow to leave three columns: the panel is 340px and covers resize.
    if closed < 5 {
        println!("smoke: window too narrow for the queue column check, skipped");
        return Ok(());
    }
    let width = session.width as f32 - EDGES;
    let before = card(width, closed);

    app.invoke_toggle_queue();
    session.settle(shared, Duration::from_millis(200));
    session.snapshot(shared, "02-albums-queue")?;
    let open = ctrl.borrow().grid_columns;
    let after = card(width - 2.0 * (before + GAP) + 0.5, open);
    app.invoke_toggle_queue();
    session.settle(shared, Duration::from_millis(200));

    if open != closed - 2 || (after - before).abs() > 0.5 {
        return Err(format!(
            "opening the queue panel resized album cards: {closed} columns of {before:.2}px became {open} of {after:.2}px"
        ));
    }
    if ctrl.borrow().grid_columns != closed {
        return Err("closing the queue panel did not restore the album columns".into());
    }
    println!("smoke: queue panel takes two album columns, covers keep their size");
    Ok(())
}

fn summarize_ms(label: &str, samples: &mut [f64]) {
    if samples.is_empty() {
        return;
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let min = samples[0];
    let med = samples[samples.len() / 2];
    let max = samples[samples.len() - 1];
    let avg = samples.iter().sum::<f64>() / samples.len() as f64;
    println!(
        "perf: {label:<34} n={:<2}  min={min:6.2} ms  med={med:6.2} ms  avg={avg:6.2} ms  max={max:6.2} ms",
        samples.len()
    );
}

/// Large-queue UI benchmark (`NYTRA_SMOKE_PERF=1`): opens Favourites, shuffles
/// the entire playlist into the queue, and measures queue pane toggling,
/// Now Playing position ticks, and timeline segment seeking.
fn run_perf_benchmarks(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    session: &mut SmokeSession,
) -> Result<(), String> {
    // 0. Jump the album grid a screen at a time, as paging its scrollbar
    //    does: each jump builds a screenful of fresh cards.
    let grid_rows = slint::Model::row_count(&app.get_album_rows()) as i32;
    if grid_rows > 0 {
        let steer = app.global::<crate::Steer>();
        let mut jump_ms = Vec::new();
        for i in 1..=20 {
            let row = (i * 4) % grid_rows;
            let t0 = Instant::now();
            steer.set_reveal_list("main".into());
            steer.set_reveal_row(row);
            steer.set_anchor(false);
            steer.set_reveal_tick(steer.get_reveal_tick().wrapping_add(1));
            session.pump_once(shared);
            jump_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        summarize_ms("album grid jump + render", &mut jump_ms);
        session.snapshot(shared, "perf-grid-jump")?;

        // Hold-to-page through rows not seen yet (a jump every 60 ms, as a
        // held scrollbar track pages), then time the landing screen's covers
        // and the worst frame while they stream in.
        let t0 = Instant::now();
        let mut frame_ms = Vec::new();
        for i in 0..12 {
            let row = (grid_rows / 3 + i * 5) % grid_rows;
            steer.set_reveal_row(row);
            steer.set_reveal_tick(steer.get_reveal_tick().wrapping_add(1));
            let until = Instant::now() + Duration::from_millis(60);
            while Instant::now() < until {
                let f = Instant::now();
                session.pump_once(shared);
                frame_ms.push(f.elapsed().as_secs_f64() * 1000.0);
                session.queue.wait_for_events(Duration::from_millis(5));
            }
        }
        let landed = Instant::now();
        let grid = Rc::clone(&ctrl.borrow().album_grid);
        while grid.waiting_on_covers() && landed.elapsed() < Duration::from_secs(30) {
            let f = Instant::now();
            session.pump_once(shared);
            frame_ms.push(f.elapsed().as_secs_f64() * 1000.0);
            session.queue.wait_for_events(Duration::from_millis(5));
        }
        println!(
            "perf: {:<34} {:6.0} ms after the last jump ({:.0} ms paging)",
            "album grid covers in after paging",
            landed.elapsed().as_secs_f64() * 1000.0,
            (landed - t0).as_secs_f64() * 1000.0,
        );
        summarize_ms("album grid frame while paging", &mut frame_ms);
        session.snapshot(shared, "perf-grid-paged")?;
    }

    // Open Favourites playlist and shuffle all tracks into the queue
    app.invoke_open_playlist("favourites".into());
    session.wait_until(
        shared,
        "favourites playlist load",
        Duration::from_secs(30),
        || app.get_playlist_status() == "ready" || app.get_playlist_status() == "failed",
    )?;
    if app.get_playlist_status() != "ready" {
        return Err("favourites playlist failed to load".into());
    }
    app.invoke_playlist_shuffle();
    session.wait_until(
        shared,
        "shuffled favourites playback",
        Duration::from_secs(20),
        || app.get_player_has_track(),
    )?;
    session.settle(shared, Duration::from_millis(300));

    let queue_len = shared.with_now_playing(|np| np.queue.len());
    println!("perf: loaded shuffled favourites queue with {queue_len} tracks");

    // 1. Toggle Queue panel open/close (10 iterations)
    let mut open_ms = Vec::new();
    let mut close_ms = Vec::new();
    for i in 0..10 {
        let t0 = Instant::now();
        app.invoke_toggle_queue();
        session.pump_once(shared);
        open_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        if i == 0 {
            session.snapshot(shared, "perf-queue")?;
        }

        let t1 = Instant::now();
        app.invoke_toggle_queue();
        session.pump_once(shared);
        close_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
    }
    summarize_ms("queue panel open + render", &mut open_ms);
    summarize_ms("queue panel close + render", &mut close_ms);

    // 2. Open Now Playing and benchmark 20 dirty::POSITION ticks
    let t_open_np = Instant::now();
    app.invoke_player_open_now_playing();
    session.pump_once(shared);
    println!(
        "perf: {:<34} {:6.2} ms",
        "now playing open + render",
        t_open_np.elapsed().as_secs_f64() * 1000.0
    );
    session.settle(shared, Duration::from_millis(250));
    session.snapshot(shared, "perf-now-playing")?;

    let mut pos_ms = Vec::new();
    for i in 0..20 {
        let t0 = Instant::now();
        shared.set_position(Duration::from_secs(5 + i));
        session.pump_once(shared);
        pos_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    summarize_ms("now playing position tick + render", &mut pos_ms);

    // 3. Click timeline segments to seek across the large shuffled queue
    let seg_count = ctrl
        .borrow()
        .last_timeline
        .as_ref()
        .map_or(0, |tl| tl.segments.len());
    let mut seek_ms = Vec::new();
    if seg_count > 1 {
        for step in 0..10 {
            let idx = (step * 3 + 1) % seg_count;
            let prev_id = shared.with_now_playing(|np| np.queue.current_id());
            let t0 = Instant::now();
            app.invoke_np_timeline_seek_segment(idx as i32, 0.25);
            let _ = session.wait_until(shared, "timeline seek", Duration::from_secs(5), || {
                shared.with_now_playing(|np| np.queue.current_id()) != prev_id
            });
            session.pump_once(shared);
            seek_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        summarize_ms("timeline segment seek (end-to-end)", &mut seek_ms);
    }

    // 4. Close Now Playing and sign out
    app.invoke_np_close();
    session.pump_once(shared);
    app.invoke_sign_out();
    session.wait_until(shared, "sign out", Duration::from_secs(10), || {
        !app.get_signed_in()
    })?;
    Ok(())
}
