//! Offscreen UI snapshots using Slint's [`MinimalSoftwareWindow`] and
//! [`SoftwareRenderer`](slint::platform::software_renderer::SoftwareRenderer),
//! so UI screenshots can be captured headlessly without creating a desktop window.
//!
//! `NYTRA_SMOKE=<dir>`: installs a software-rendered Slint platform, drives
//! [`MainWindow`], saves PNG snapshots into `<dir>`, and exits.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

use crate::catalog::Catalog;
use crate::controller::Controller;
use crate::state::Shared;
use crate::{MainWindow, keys_ui};

pub fn dir() -> Option<PathBuf> {
    std::env::var_os("NYTRA_SMOKE").map(PathBuf::from)
}

/// Viewport size for smoke runs, overridable via `NYTRA_SMOKE_SIZE=WxH`.
pub fn size() -> (u32, u32) {
    std::env::var("NYTRA_SMOKE_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1200, 800))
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

/// Runs the offscreen smoke scenario and saves PNG snapshots into `NYTRA_SMOKE`.
pub fn run(
    app: &MainWindow,
    shared: &Arc<Shared>,
    ctrl: &Rc<RefCell<Controller>>,
    mut session: SmokeSession,
) -> Result<(), String> {
    let _ = app.show();
    session.wait_until(shared, "login restore", Duration::from_secs(10), || {
        !shared.restoring()
    })?;
    session.settle(shared, Duration::from_millis(120));
    session.snapshot(shared, "01-login")?;

    if app.get_signed_in() {
        return Err("smoke run started already signed in".into());
    }
    if std::env::var_os("NYTRA_SERVER").is_none() {
        println!("smoke: NYTRA_SERVER unset, stopping at login");
        return Ok(());
    }

    app.invoke_login_submit();
    session.wait_until(shared, "sign-in complete", Duration::from_secs(30), || {
        app.get_signed_in() || !app.get_login_error().is_empty()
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

    // Open first album if catalog is non-empty
    let first_album = match shared.catalog() {
        Catalog::Ready(albums) => albums.first().map(|a| a.id.clone()),
        _ => None,
    };
    if let Some(id) = first_album {
        app.invoke_open_album(id.into());
        session.wait_until(shared, "album detail", Duration::from_secs(20), || {
            app.get_album_status() == "ready" || app.get_album_status() == "failed"
        })?;
        session.settle(shared, Duration::from_millis(200));
        session.snapshot(shared, "03-album")?;

        if app.get_album_status() == "ready" {
            app.invoke_album_play();
            session.wait_until(shared, "playback start", Duration::from_secs(15), || {
                app.get_player_has_track()
            })?;
            session.settle(shared, Duration::from_millis(250));
            session.snapshot(shared, "04-playing")?;

            app.invoke_player_open_now_playing();
            session.settle(shared, Duration::from_millis(150));
            session.snapshot(shared, "05-now-playing")?;
            app.invoke_np_close();
            session.settle(shared, Duration::from_millis(80));
        }
    }

    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::Help);
    session.settle(shared, Duration::from_millis(120));
    session.snapshot(shared, "06-help")?;
    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::Back);

    keys_ui::run_command(&mut ctrl.borrow_mut(), crate::keys::Command::Settings);
    session.settle(shared, Duration::from_millis(150));
    session.snapshot(shared, "07-settings")?;

    app.invoke_sign_out();
    session.wait_until(shared, "sign out", Duration::from_secs(10), || {
        !app.get_signed_in()
    })?;
    Ok(())
}
