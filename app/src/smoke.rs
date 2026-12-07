//! Offscreen UI snapshots, so the UI can be checked without a window ever
//! appearing on the desktop.
//!
//! `NYTRA_SMOKE=<dir>`: the window is created but never shown; the app renders,
//! saves WebKit snapshots into `<dir>`, and exits.

mod perf;

use std::path::PathBuf;
use std::time::Duration;

pub fn dir() -> Option<PathBuf> {
    std::env::var_os("NYTRA_SMOKE").map(PathBuf::from)
}

/// `NYTRA_SMOKE_HEADLESS`: the window is shown, as usual, on a headless
/// Wayland compositor (scripts/smoke-headless.sh), so WebKit renders as it
/// does on a desktop, with GL, which an offscreen GTK window can't. Only when
/// the app's Wayland display is the headless one (`nytra-headless…`) and
/// there's no X display to fall back to, so it never shows on a real desktop.
pub fn headless() -> bool {
    dir().is_some()
        && std::env::var_os("NYTRA_SMOKE_HEADLESS").is_some()
        && std::env::var("WAYLAND_DISPLAY").is_ok_and(|d| d.starts_with("nytra-headless"))
        && std::env::var_os("DISPLAY").is_none()
}

/// Signals the signed-in shell provides, which the run (started above it,
/// in the app's root) can't reach as contexts. Used through [`Self::run`].
#[derive(Clone, Copy)]
struct ShellSignals {
    scope: dioxus::prelude::ScopeId,
    catalog: dioxus::prelude::Signal<crate::catalog::Catalog>,
    saved: dioxus::prelude::Signal<std::sync::Arc<std::collections::HashSet<String>>>,
}

thread_local! {
    static SHELL: std::cell::Cell<Option<ShellSignals>> = const { std::cell::Cell::new(None) };
}

/// Called by the shell as it's made: lets a smoke run change what the album
/// grid shows (see `perf::grid`). Does nothing outside smoke runs.
pub fn register_shell(sync: crate::offline::LibrarySync) {
    if dir().is_some() {
        let catalog = dioxus::prelude::consume_context();
        SHELL.set(Some(ShellSignals {
            scope: dioxus::core::current_scope_id(),
            catalog,
            saved: sync.saved,
        }));
    }
}

impl ShellSignals {
    /// Runs `f` as the shell, which owns the signals (used from elsewhere,
    /// Dioxus warns they may be gone; the shell outlives the run).
    fn run<O>(self, f: impl FnOnce(Self) -> O) -> O {
        dioxus::core::Runtime::current().in_scope(self.scope, || f(self))
    }
}

fn shell() -> Result<ShellSignals, String> {
    SHELL.get().ok_or_else(|| "not signed in".to_owned())
}

/// Saves the webview's current rendering to `<dir>/<name>.png`.
pub async fn snapshot(name: &str) -> Result<PathBuf, String> {
    use dioxus::desktop::wry::WebViewExtUnix;
    use webkit2gtk::{SnapshotOptions, SnapshotRegion, WebViewExt};

    let path = dir()
        .ok_or("NYTRA_SMOKE not set")?
        .join(format!("{name}.png"));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let webview = dioxus::desktop::window().webview.webview();
    webview.snapshot(
        SnapshotRegion::Visible,
        SnapshotOptions::NONE,
        None::<&gio::Cancellable>,
        move |res| {
            let out = res.map_err(|e| e.to_string()).and_then(|surface| {
                let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
                surface.write_to_png(&mut f).map_err(|e| e.to_string())?;
                Ok(path)
            });
            let _ = tx.send(out);
        },
    );
    rx.await
        .map_err(|_| "snapshot callback dropped".to_string())?
}

/// Viewport for smoke runs, overridable as `NYTRA_SMOKE_SIZE=WxH`.
fn size() -> (i32, i32) {
    std::env::var("NYTRA_SMOKE_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1200, 800))
}

/// A hidden window is never laid out, so the webview would render at GTK's
/// fallback size. Move it into an offscreen window: GTK lays it out and WebKit
/// paints at the size we choose, but nothing is ever put on screen.
fn reparent_offscreen() {
    use dioxus::desktop::wry::WebViewExtUnix;
    use gtk::prelude::*;

    let webview = dioxus::desktop::window().webview.webview();
    if let Some(parent) = webview
        .parent()
        .and_then(|p| p.downcast::<gtk::Container>().ok())
    {
        parent.remove(&webview);
    }
    let (w, h) = size();
    let offscreen = gtk::OffscreenWindow::new();
    offscreen.set_default_size(w, h);
    webview.set_size_request(w, h);
    offscreen.add(&webview);
    offscreen.show_all();
    // Lives for the rest of the (short) smoke run.
    std::mem::forget(offscreen);
}

/// Turns the mouse wheel `clicks` notches down over the page, as GTK 3
/// delivers it: on Wayland a smooth scroll of 1 a notch, on X11 a discrete
/// one. From the pointer, so WebKit treats it as a mouse wheel.
fn wheel(clicks: u32, smooth: bool) -> Result<(), String> {
    use dioxus::desktop::wry::WebViewExtUnix;
    use gtk::gdk;
    use gtk::glib::translate::{ToGlibPtr, ToGlibPtrMut};
    use gtk::prelude::*;

    let webview = dioxus::desktop::window().webview.webview();
    let window = webview.window().ok_or("webview not realized")?;
    let pointer = gdk::Display::default()
        .and_then(|d| d.default_seat())
        .and_then(|s| s.pointer())
        .ok_or("no pointer")?;
    let (w, h) = size();
    for _ in 0..clicks {
        let mut ev = gdk::Event::new(gdk::EventType::Scroll);
        // SAFETY: a Scroll event, so `scroll` is the union member in use; the
        // window reference handed over is released with the event.
        unsafe {
            let raw: *mut gdk::ffi::GdkEvent = ev.to_glib_none_mut().0;
            let s = &mut (*raw).scroll;
            s.window = window.to_glib_full();
            s.send_event = 1;
            s.time = gtk::current_event_time();
            s.x = f64::from(w) / 2.0;
            s.y = f64::from(h) / 2.0;
            if smooth {
                s.direction = gdk::ffi::GDK_SCROLL_SMOOTH;
                s.delta_y = 1.0;
            } else {
                s.direction = gdk::ffi::GDK_SCROLL_DOWN;
            }
        }
        ev.set_device(Some(&pointer));
        ev.set_source_device(Some(&pointer));
        webview.event(&ev);
    }
    Ok(())
}

/// Scrolling quickly, down then up, 300 px a frame: every frame has albums
/// in view (only those near the view are rendered: app/assets/grid-window.js
/// moves the window), and the page goes where it's scrolled to. WebKit's
/// scroll anchoring once took the page back four rows each time the window
/// moved, emptying the view: the grid flickered while scrolling quickly.
async fn fast_scroll_keeps_the_view_full() -> Result<(), String> {
    let problem = eval::<String>(
        "const page = document.querySelector('main.page'); \
         const frame = () => new Promise(r => requestAnimationFrame(r)); \
         page.scrollTop = 0; await frame(); \
         const empty = [], back = []; \
         for (const step of [300, -300]) { \
             for (let i = 0; i < 40; i++) { \
                 const was = page.scrollTop; \
                 page.scrollTop = was + step; const want = page.scrollTop; \
                 await frame(); \
                 if (Math.abs(page.scrollTop - want) > 1) back.push(`${was}+${step}: ${page.scrollTop}`); \
                 const v = page.getBoundingClientRect(); \
                 const mid = (v.top + v.bottom) / 2; \
                 if (![...document.querySelectorAll('.grid .card')].some(c => { \
                     const r = c.getBoundingClientRect(); return r.top <= mid && r.bottom >= mid - 300; })) \
                     empty.push(page.scrollTop); } } \
         page.scrollTop = 0; await frame(); \
         return empty.length || back.length \
             ? `no albums in view at ${empty.join(', ')}; scrolled elsewhere: ${back.join('; ')}` : '';",
    )
    .await?;
    if !problem.is_empty() {
        return Err(format!("scrolling quickly: {problem}"));
    }
    println!("smoke:            scrolling quickly keeps albums in view");
    Ok(())
}

/// A mouse wheel click scrolls well past WebKitGTK's (window height)^(2/3)
/// px (app/assets/wheel.js), whether it arrives smooth or discrete.
async fn wheel_scrolls_far() -> Result<(), String> {
    let gtk_step = f64::from(size().1).powf(2.0 / 3.0);
    for smooth in [true, false] {
        eval::<bool>("document.querySelector('main.page').scrollTop = 0; return true;").await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        wheel(1, smooth)?;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let moved = eval::<f64>("return document.querySelector('main.page').scrollTop;").await?;
        let kind = if smooth { "smooth" } else { "discrete" };
        println!(
            "smoke:            wheel click ({kind}): {moved:.0} px, WebKitGTK's {gtk_step:.0}"
        );
        if moved < gtk_step * 2.0 {
            return Err(format!(
                "a {kind} wheel click scrolled {moved:.0} px, WebKitGTK's own {gtk_step:.0}"
            ));
        }
    }
    eval::<bool>("document.querySelector('main.page').scrollTop = 0; return true;").await?;
    Ok(())
}

/// Evaluates `js` (which must `return` a value) in the page.
///
/// WORKAROUND(dioxus-eval-gc): the retry below and the one in [`click`] work
/// around a bug in dioxus-desktop 0.8.0-alpha.4. Remove both when it's fixed.
///
/// The bug: an eval sometimes fails with `EvalError::Finished` ("eval has
/// already ran") even though its script ran and returned. In
/// `dioxus-desktop/src/query.rs`, `QueryEngine::new_query` runs the script,
/// which calls `dioxus.close()` and then posts the return value. The page's
/// query object is registered with a JS `FinalizationRegistry`
/// (`src/js/native_eval.js`), and once garbage-collected it posts a `"drop"`
/// message. `QueryEngine::send` handles `"drop"` with `slab.remove(id)`, which
/// drops the generational-box `Owner` that `DesktopEvaluator::create` tied to
/// the slot. If the page collects the object before Rust has polled
/// `Eval::join`, `join` finds the box dead and returns `Finished`, and the
/// returned value is lost. GC timing makes it random, and more page activity
/// makes it likelier. Here, cover-art requests through the `/cover/` handler
/// made it frequent enough to fail about one smoke run in two.
///
/// Upstream: the same symptom is DioxusLabs/dioxus#3084. PR #3877 ("Eval
/// Prematurely Dropping") made JS keep channels until `close()`, but 0.8.0-
/// alpha.4 still lets the finalizer drop the Rust side early.
///
/// To check a new Dioxus version, delete the retry in this function and in
/// [`click`] (keep the plain `eval(js).join().await`), then run
/// `scripts/with-env.sh scripts/smoke.sh` several times in a row (one at a
/// time). If no run fails with "eval has already ran", the fix is in: remove
/// this note and the dioxus comment in the workspace `Cargo.toml`.
///
/// Until then: evals that only read the page are run again (up to 5 times).
async fn eval<T: serde::de::DeserializeOwned>(js: &str) -> Result<T, String> {
    let mut tries = 0;
    loop {
        match dioxus::document::eval(js).join().await {
            Err(dioxus::document::EvalError::Finished) if tries < 5 => tries += 1,
            result => return result.map_err(|e| format!("eval: {e}")),
        }
    }
}

/// Polls `cond` (a JS boolean expression) until true.
async fn wait_for(what: &str, cond: &str) -> Result<(), String> {
    let js = format!("return !!({cond});");
    let start = std::time::Instant::now();
    for _ in 0..150 {
        if eval::<bool>(&js).await? {
            // Timings show where real libraries make the UI wait.
            println!("smoke: {:>6} ms  {what}", start.elapsed().as_millis());
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("timed out waiting for {what}"))
}

/// Runs `js`, which acts on the page (clicks, presses, dispatches events),
/// once. WORKAROUND(dioxus-eval-gc), see `eval`: not retried, because that
/// would act twice (a double click toggling back, a key pressed twice). A lost
/// result means the script ran.
async fn act(js: &str) -> Result<(), String> {
    match dioxus::document::eval(js).join::<serde_json::Value>().await {
        Ok(_) | Err(dioxus::document::EvalError::Finished) => Ok(()),
        Err(e) => Err(format!("eval: {e}")),
    }
}

/// Clicks the first element matching `selector`, through the page so the real
/// Dioxus handlers run.
async fn click(selector: &str) -> Result<(), String> {
    let js = format!(
        "const el = document.querySelector({selector:?}); if (el) el.click(); return !!el;"
    );
    // WORKAROUND(dioxus-eval-gc), see `eval`: not retried, because that would
    // click twice. A lost result means the script ran, so the click happened.
    match dioxus::document::eval(&js).join::<bool>().await {
        Ok(true) | Err(dioxus::document::EvalError::Finished) => Ok(()),
        Ok(false) => Err(format!("no element {selector}")),
        Err(e) => Err(format!("eval: {e}")),
    }
}

/// Lazy images out of view never load, so only wait for ones in view: in the
/// window, and in the page where they're in it (the page scrolls, and ends
/// above the bar). Ones not laid out (an empty box) don't count.
const IMAGES_LOADED: &str = "[...document.images].every(i => { \
    const r = i.getBoundingClientRect(); \
    const page = i.closest('main.page')?.getBoundingClientRect(); \
    const [top, bottom] = page ? [page.top, page.bottom] : [0, innerHeight]; \
    return i.complete || r.top >= bottom || r.bottom <= top || (r.width === 0 && r.height === 0); })";

async fn shot(name: &str) -> Result<(), String> {
    // Let layout and image decoding settle before capturing.
    if let Err(e) = wait_for("images", IMAGES_LOADED).await {
        let pending = eval::<Vec<String>>(
            "return [...document.images].filter(i => { \
                const r = i.getBoundingClientRect(); \
                const page = i.closest('main.page')?.getBoundingClientRect(); \
                const [top, bottom] = page ? [page.top, page.bottom] : [0, innerHeight]; \
                return !(i.complete || r.top >= bottom || r.bottom <= top || (r.width === 0 && r.height === 0)); \
             }).map(i => `${i.getAttribute('src')} (complete=${i.complete} ${i.naturalWidth}x${i.naturalHeight})`);",
        )
        .await
        .unwrap_or_default();
        return Err(format!(
            "{e} ({name}: {} pending: {pending:?})",
            pending.len()
        ));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let path = snapshot(name).await?;
    println!("smoke: wrote {}", path.display());
    Ok(())
}

/// The toolbar is the window's titlebar: empty space in it must reach the header's
/// drag handler, not land inside a control group that swallows presses.
async fn check_toolbar_drag_area() -> Result<(), String> {
    // Also checks the layout: search grows, the status slot follows the
    // sort menu directly, actions sit by the window controls, and the status
    // slot's empty space drags too.
    let problem = eval::<String>(
        "const r = s => document.querySelector(s).getBoundingClientRect(); \
         const drags = (x, y) => { const el = document.elementFromPoint(x, y); \
             return !!el && !!el.closest('.toolbar') && !el.closest('.tools, .window-controls'); }; \
         const bar = r('.toolbar'), logo = r('.toolbar > .logo'); \
         if (!drags(bar.left + bar.width / 2, bar.top + 8)) \
             return 'the strip along the top edge does not drag the window'; \
         if (!drags(logo.left + logo.width / 2, logo.top + logo.height / 2)) \
             return 'the logo does not drag the window'; \
         const sort = r('.sort'), slot = r('.status-slot'), actions = r('.tools.actions'), \
             controls = r('.window-controls'); \
         if (slot.left - sort.right > 8) return `gap of ${slot.left - sort.right}px after the sort menu`; \
         if (actions.left - slot.right > 8) return `gap of ${actions.left - slot.right}px after the status`; \
         if (!document.querySelector('.status-slot > *') \
             && !drags(slot.left + 4, slot.top + slot.height / 2)) \
             return 'the empty status space does not drag the window'; \
         if (controls.left - actions.right > 12) return 'actions are not right-aligned'; \
         if (r('.search').width < 300) return `search did not grow (${r('.search').width}px)`; \
         return '';",
    )
    .await?;
    if problem.is_empty() {
        Ok(())
    } else {
        Err(format!("toolbar: {problem}"))
    }
}

/// Where Refresh, Settings and the status slot sit, to compare across views.
async fn toolbar_places() -> Result<String, String> {
    eval::<String>(
        "return ['.status-slot', \"button[title='Refresh library'], button.spinning\", \
                 'button[title=Settings]'] \
            .map(s => { const r = document.querySelector('.toolbar ' + s).getBoundingClientRect(); \
                        return `${r.left},${r.top},${r.width},${r.height}`; }).join(' ');",
    )
    .await
}

/// Refresh, Settings and the status slot are where they are in the library.
async fn same_toolbar_places(library: &str, view: &str) -> Result<(), String> {
    let here = toolbar_places().await?;
    if here == library {
        Ok(())
    } else {
        Err(format!(
            "toolbar actions moved on the {view}: {here} (library: {library})"
        ))
    }
}

/// Opening and closing the queue panel takes two columns away and gives them
/// back, without resizing the art (app/assets/queue-fit.js), and the album at
/// the top of the view stays there (app/assets/grid-window.js). Leaves the grid at
/// the top.
async fn queue_panel_keeps_grid() -> Result<(), String> {
    // (first album in view, its top from the page's top, art width, columns)
    const MEASURE: &str = "const page = document.querySelector('main.page'); \
        const top = page.getBoundingClientRect().top; \
        const card = [...document.querySelectorAll('.grid .card')] \
            .find(c => c.getBoundingClientRect().bottom > top + 1); \
        return [card.querySelector('.title').textContent, \
            card.getBoundingClientRect().top - top, \
            card.querySelector('.cover').getBoundingClientRect().width, \
            getComputedStyle(document.querySelector('.grid')).gridTemplateColumns.split(' ').length];";
    let frames = "await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));";
    eval::<bool>(&format!(
        "const page = document.querySelector('main.page'); \
         page.scrollTop = page.scrollHeight / 3; {frames} return true;"
    ))
    .await?;
    let before = eval::<(String, f64, f64, usize)>(&format!("{frames} {MEASURE}")).await?;
    for (what, panel) in [("opened", true), ("closed", false)] {
        click(".np-volume .queue-toggle").await?;
        wait_for(
            &format!("queue panel {what}"),
            &format!("!!document.querySelector('.queue-panel') === {panel}"),
        )
        .await?;
        let now = eval::<(String, f64, f64, usize)>(&format!("{frames} {MEASURE}")).await?;
        let columns = if panel { before.3 - 2 } else { before.3 };
        if (now.2 - before.2).abs() > 0.5 || now.3 != columns {
            return Err(format!(
                "with the panel {what}: {} columns of {:.1} px art, not {columns} of {:.1} px",
                now.3, now.2, before.2
            ));
        }
        if now.0 != before.0 || (now.1 - before.1).abs() > 2.0 {
            return Err(format!(
                "with the panel {what}, {:?} at {:.0} px is first in view, not {:?} at {:.0} px",
                now.0, now.1, before.0, before.1
            ));
        }
        if panel {
            shot("02c-grid-with-queue").await?;
        }
    }
    eval::<bool>("document.querySelector('main.page').scrollTop = 0; return true;").await?;
    println!(
        "smoke:            grid kept its {:.1} px art and its place ({} columns, {} with the queue)",
        before.2,
        before.3,
        before.3 - 2
    );
    Ok(())
}

/// Right-clicking empty space shows no browser menu (Back, Forward, Inspect
/// Element…); the search field keeps its own, for cut, copy and paste.
async fn no_browser_menu() -> Result<(), String> {
    let [toolbar, grid_gap, search] = eval::<[bool; 3]>(
        "const prevented = el => !el.dispatchEvent(new MouseEvent('contextmenu', \
             {bubbles: true, cancelable: true})); \
         return [prevented(document.querySelector('.toolbar')), \
             prevented(document.querySelector('.grid')), \
             prevented(document.querySelector('.search input'))];",
    )
    .await?;
    if !toolbar || !grid_gap {
        return Err("right-clicking empty space opens the browser's menu".into());
    }
    if search {
        return Err("the search field lost its cut/copy/paste menu".into());
    }
    Ok(())
}

/// Sort dropdown and search field: open/pick, type/clear.
async fn toolbar_controls() -> Result<(), String> {
    const FIRST_TITLE: &str = "document.querySelector('.grid .card.album .title')?.textContent";
    eval::<bool>(&format!("window.__first = {FIRST_TITLE}; return true;")).await?;
    click(".sort .dropdown-field").await?;
    wait_for(
        "sort menu",
        "document.querySelector('.sort .dropdown-menu')",
    )
    .await?;
    shot("02a-sort-menu").await?;
    act("const o = [...document.querySelectorAll('.sort .option')]\
            .find(o => o.textContent === 'Recently Added'); o.click(); return !!o;")
    .await?;
    wait_for(
        "sort set to Recently Added",
        "!document.querySelector('.sort .dropdown-menu') \
            && document.querySelector('.sort .dropdown-label').textContent === 'Recently Added'",
    )
    .await?;
    // Stale albums stay (dimmed) until the new order lands; wait for it.
    wait_for(
        "albums re-sorted",
        &format!("{FIRST_TITLE} !== window.__first"),
    )
    .await?;

    // The direction toggle: newest first, then reversed (oldest first), then
    // back. The arrow and its title say which way it runs.
    const DIRECTION: &str = "document.querySelector('.sort-direction').title";
    if eval::<String>(&format!("return {DIRECTION};")).await? != "Newest first" {
        return Err("Recently Added doesn't start newest first".into());
    }
    eval::<bool>(&format!("window.__newest = {FIRST_TITLE}; return true;")).await?;
    click(".sort-direction").await?;
    wait_for(
        "reversed: oldest first",
        &format!("{DIRECTION} === 'Oldest first' && {FIRST_TITLE} !== window.__newest"),
    )
    .await?;
    shot("02a2-sort-reversed").await?;
    click(".sort-direction").await?;
    wait_for(
        "back to newest first",
        &format!("{DIRECTION} === 'Newest first' && {FIRST_TITLE} === window.__newest"),
    )
    .await?;

    // Search for a word from an album on screen, so this works on any library.
    // Typing goes through the real input event Dioxus listens to.
    let query = eval::<String>(
        "const words = document.querySelector('.grid .card.album .title').textContent\
            .toLowerCase().split(/[^\\p{L}\\p{N}]+/u).filter(w => w.length >= 3); \
         const q = words.sort((a, b) => b.length - a.length)[0] ?? ''; \
         const i = document.querySelector('.search input'); i.value = q; \
         i.dispatchEvent(new Event('input', {bubbles: true})); return q;",
    )
    .await?;
    if query.is_empty() {
        return Err("no word to search for in the first album title".into());
    }
    wait_for("clear button", "document.querySelector('.search .clear')").await?;
    let query_js = serde_json::to_string(&query).map_err(|e| e.to_string())?;
    wait_for(
        &format!("search results for {query:?}"),
        &format!(
            "(() => {{ const cards = [...document.querySelectorAll('.grid .card.album')]; \
                return cards.length > 0 \
                    && cards.every(c => c.textContent.toLowerCase().includes({query_js})); }})()"
        ),
    )
    .await?;
    shot("02b-search").await?;
    act(
        "document.querySelector('.search input').dispatchEvent(\
            new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true})); return true;",
    )
    .await?;
    wait_for(
        "search cleared by Escape",
        "document.querySelector('.search input').value === '' \
            && !document.querySelector('.search .clear')",
    )
    .await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await
}

/// Login screen; then, if NYTRA_SERVER/USER/PASS are set, albums, an album, and playback.
async fn scenario() -> Result<(), String> {
    // GNOME matches the window to its launcher and icon by this name.
    let prgname = gtk::glib::prgname();
    if prgname.as_deref() != Some(crate::APP_ID) {
        return Err(format!(
            "program name is {prgname:?}, not {}",
            crate::APP_ID
        ));
    }
    wait_for("login form", "document.querySelector('.login form')").await?;
    shot("01-login").await?;

    if std::env::var_os("NYTRA_SERVER").is_none() {
        println!("smoke: NYTRA_SERVER unset, stopping at login");
        return Ok(());
    }
    click(".login button[type=submit]").await?;
    // The whole library loads first, behind the loading screen.
    wait_for(
        "library loading screen with a count",
        "/ of \\d+ albums$/.test(document.querySelector('.library-loading .count')?.textContent ?? '')",
    )
    .await?;
    shot("01b-loading").await?;
    wait_for(
        "album grid",
        "document.querySelector('.grid .card.album') || document.querySelector('.error')",
    )
    .await?;
    if let Some(err) = eval::<Option<String>>(
        "const e = document.querySelector('.error'); return e && e.textContent;",
    )
    .await?
    {
        return Err(format!("login failed: {err}"));
    }
    shot("02-albums").await?;
    wheel_scrolls_far().await?;
    fast_scroll_keeps_the_view_full().await?;
    let places = toolbar_places().await?;
    if !crate::account::SMOKE_SAVED.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("login was not saved (the save task did not finish)".into());
    }
    check_toolbar_drag_area().await?;
    no_browser_menu().await?;
    toolbar_controls().await?;
    queue_panel_keeps_grid().await?;
    keyboard().await?;

    // Opened as a click would (pressing first), the page has its backdrop's
    // colours from the start: they're worked out from the card's cover as
    // it's pressed (app/assets/backdrop.js).
    let [page, wash] = eval::<[f64; 2]>(
        "const t0 = performance.now(); const marks = {}; \
         const obs = new MutationObserver(() => { \
             const b = document.querySelector('.album-backdrop'); \
             if (b && marks.page === undefined) marks.page = performance.now() - t0; \
             if (b && b.style.background && marks.wash === undefined) marks.wash = performance.now() - t0; }); \
         obs.observe(document.body, {subtree: true, childList: true, attributes: true, attributeFilter: ['style']}); \
         const card = document.querySelector('.grid .card.album'); \
         card.dispatchEvent(new PointerEvent('pointerdown', {bubbles: true})); card.click(); \
         await new Promise(r => { const t = () => marks.wash !== undefined || performance.now() - t0 > 8000 \
             ? r() : setTimeout(t, 5); t(); }); \
         obs.disconnect(); return [marks.page ?? -1, marks.wash ?? -1];",
    )
    .await?;
    println!(
        "smoke:            album page at {page:.0} ms, its backdrop's colours at {wash:.0} ms"
    );
    if wash < 0.0 || wash - page > 16.0 {
        return Err(format!(
            "the backdrop's colours came {:.0} ms after the page",
            wash - page
        ));
    }
    wait_for("track list", "document.querySelector('.tracks tr')").await?;
    shot("03-album").await?;
    album_page_repaints_cheaply().await?;
    same_toolbar_places(&places, "album page").await?;
    // Number and duration stay narrow on any album (once, a single-track album's
    // number column stretched across half the row).
    let widths = eval::<String>(
        "const w = s => document.querySelector(s).getBoundingClientRect().width; \
         const num = w('.tracks td.num'), dur = w('.tracks td.dur'), title = w('.tracks td.title'); \
         return (num > 48 || dur > 90 || title < num + dur) ? `num ${num}, title ${title}, dur ${dur}` : '';",
    )
    .await?;
    if !widths.is_empty() {
        return Err(format!("track columns misproportioned: {widths}"));
    }

    // Playback runs through the silent null output (see main.rs), so this
    // exercises streaming + decoding without making sound.
    act("document.querySelector('.tracks tr')\
            .dispatchEvent(new MouseEvent('dblclick', {bubbles: true})); return true;")
    .await?;
    wait_for(
        "playback to start",
        "(document.querySelector('.np-elapsed')?.textContent ?? '0:00') !== '0:00' \
            || document.querySelector('.now-playing .error')",
    )
    .await?;
    if let Some(err) = eval::<Option<String>>(
        "const e = document.querySelector('.now-playing .error'); return e && e.textContent;",
    )
    .await?
    {
        return Err(format!("playback failed: {err}"));
    }
    shot("04-playing").await?;
    seek_holds_steady().await?;
    queue_controls().await?;
    volume_controls().await?;
    queue_panel().await?;
    queue_remembered().await?;
    several_queues().await?;
    clear_all_queues().await?;
    queue_keys().await?;
    now_playing_view().await?;
    playback_error().await?;
    refresh_in_background().await?;
    sync_and_play(&places).await?;
    let real = offline().await?;
    favourites(real).await?;
    settings_and_sign_out().await
}

/// Presses `key` where focus is, as the keyboard would (keys.js and the page's
/// own handlers both see it). Returns whether the app claimed it.
async fn press(key: &str) -> Result<bool, String> {
    key_down(key, false).await
}

/// As [`press`], with Shift held (which is what makes `J` a capital).
async fn press_shift(key: &str) -> Result<bool, String> {
    key_down(key, true).await
}

/// Dispatches one keydown, once (see [`act`]; retried, `?` once opened help
/// and closed it again), and returns whether the app claimed it, read back
/// separately.
async fn key_down(key: &str, shift: bool) -> Result<bool, String> {
    let js = format!(
        "window.__pressed = null; \
         const e = new KeyboardEvent('keydown', {{key: {key:?}, shiftKey: {shift}, bubbles: true, cancelable: true}}); \
         (document.activeElement ?? document.body).dispatchEvent(e); \
         window.__pressed = e.defaultPrevented; return true;"
    );
    act(&js).await?;
    eval::<Option<bool>>("return window.__pressed;")
        .await?
        .ok_or_else(|| format!("{key} wasn't pressed"))
}

/// The focused album card's index in the grid (its `data-index`: only the
/// albums near the view are on the page), or -1 (an expression).
const SELECTED_CARD: &str =
    "Number(document.activeElement?.closest?.('.grid .card[data-index]')?.dataset.index ?? -1)";

async fn selected_card() -> Result<i64, String> {
    eval::<i64>(&format!("return {SELECTED_CARD};")).await
}

/// Points at album card `n` (`mouseenter`, as the pointer would), and waits
/// for its overlays: only the card under the pointer or with focus has them.
async fn hover_card(n: usize) -> Result<(), String> {
    act(&format!(
        "document.querySelectorAll('.grid .card.album')[{n}] \
             .dispatchEvent(new MouseEvent('mouseenter'));"
    ))
    .await?;
    wait_for(
        &format!("album {n}'s overlays"),
        &format!(
            "document.querySelectorAll('.grid .card.album')[{n}]?.querySelector('.play-overlay')"
        ),
    )
    .await
}

/// The selected album's tile and ring, and on the first card the look of a
/// hovered one, its overlays in the cover's corner: they stack in a grid cell
/// rather than being positioned (see main.css), so check where they land.
/// Script can't hover, and the offscreen window never has focus, so :focus
/// never matches: the selected card is given the page's own rules for it.
async fn card_overlays() -> Result<(), String> {
    hover_card(0).await?;
    act("const rules = [...document.styleSheets].flatMap(s => [...s.cssRules]); \
         const selected = rules.filter(r => r.selectorText?.includes('.keyboard .card:focus')) \
             .map(r => r.style.cssText).join(' '); \
         const s = document.createElement('style'); s.id = 'smoke-hover'; \
         s.textContent = `.grid .card.smoke-selected { ${selected} } \
             .grid .card:first-child { background: var(--tile); } \
             .grid .card:first-child :is(.play-overlay, .enqueue-overlay) { visibility: visible; }`; \
         document.head.append(s); document.activeElement.classList.add('smoke-selected');")
    .await?;
    let ring = eval::<String>(
        "return getComputedStyle(document.querySelector('.smoke-selected')).outlineStyle;",
    )
    .await?;
    if ring != "solid" {
        return Err(format!("the selected card's ring is {ring:?}"));
    }
    let off = eval::<[f64; 4]>(
        "const card = document.querySelector('.grid .card'); \
         const art = card.querySelector('.art').getBoundingClientRect(); \
         const p = card.querySelector('.play-overlay').getBoundingClientRect(); \
         const q = card.querySelector('.enqueue-overlay').getBoundingClientRect(); \
         return [art.right - p.right, art.bottom - p.bottom, art.right - q.right, art.bottom - q.bottom];",
    )
    .await?;
    // main.css: Play 8 px in from the corner, Add to queue 54 and 11.
    let want = [8.0, 8.0, 54.0, 11.0];
    if off
        .iter()
        .zip(want)
        .any(|(got, want)| (got - want).abs() > 1.0)
    {
        return Err(format!(
            "overlays {off:?} in from the cover's corner, not {want:?}"
        ));
    }
    shot("02d2-card-selected-and-hovered").await?;
    act("document.getElementById('smoke-hover').remove(); \
         document.querySelector('.smoke-selected')?.classList.remove('smoke-selected');")
    .await
}

/// Keyboard shortcuts (keys.rs): the help pane, moving through the albums,
/// the command palette, and opening an album and going back to it.
async fn keyboard() -> Result<(), String> {
    eval::<bool>(
        "document.activeElement?.blur(); document.querySelector('main.page').scrollTop = 0; return true;",
    )
    .await?;
    if !press("?").await? {
        return Err("? wasn't claimed by the app".into());
    }
    wait_for(
        "the help pane, its Close focused",
        "document.querySelector('.keys-help .keys-rows') \
            && document.activeElement?.id === 'keys-help-close'",
    )
    .await?;
    let rows = eval::<Vec<String>>(
        "return [...document.querySelectorAll('.keys-help .keys-row span')].map(s => s.textContent);",
    )
    .await?;
    for want in [
        "Select album",
        "Open selected album",
        "Command palette",
        "Next sort order",
    ] {
        if !rows.iter().any(|r| r == want) {
            return Err(format!("help doesn't list \"{want}\": {rows:?}"));
        }
    }
    shot("02d-keyboard-help").await?;
    press("Escape").await?;
    wait_for(
        "help closed, focus back on its button",
        "!document.querySelector('.keys-help') && document.activeElement?.id === 'keys-help-toggle'",
    )
    .await?;
    eval::<bool>("document.activeElement?.blur(); return true;").await?;

    // Nothing selected: j selects the first album in view; then it moves.
    press("j").await?;
    wait_for("an album selected", &format!("{SELECTED_CARD} >= 0")).await?;
    let first = selected_card().await?;
    if first != 0 {
        return Err(format!("j selected album {first}, not the first"));
    }
    press("l").await?;
    wait_for("the next album selected", &format!("{SELECTED_CARD} === 1")).await?;
    let cols = eval::<i64>(
        "const c = [...document.querySelectorAll('.grid .card')]; \
         return c.filter(e => e.getBoundingClientRect().top === c[0].getBoundingClientRect().top).length;",
    )
    .await?;
    press("j").await?;
    let moved = 1 + cols;
    wait_for(
        "the album below selected",
        &format!("{SELECTED_CARD} === {moved}"),
    )
    .await?;
    println!("smoke:            hjkl moves through {cols} columns");
    card_overlays().await?;

    // The palette acts on that album, and gives focus back on closing.
    press(":").await?;
    wait_for(
        "the command palette, its field focused",
        "document.activeElement?.id === 'command-query'",
    )
    .await?;
    act(
        "const q = document.getElementById('command-query'); q.value = 'open'; \
         q.dispatchEvent(new Event('input', {bubbles: true})); return true;",
    )
    .await?;
    wait_for(
        "the palette to filter",
        "[...document.querySelectorAll('.keys-palette-row span')].map(s => s.textContent)\
            .join() === \"Open selected album,Open selected album's artist\"",
    )
    .await?;
    shot("02e-command-palette").await?;
    press("Escape").await?;
    wait_for(
        "palette closed, the album selected again",
        &format!("!document.querySelector('.keys-palette') && {SELECTED_CARD} === {moved}"),
    )
    .await?;

    // Enter opens it; j selects its first track; Escape goes back to it.
    let id = eval::<String>("return document.activeElement.dataset.album;").await?;
    press("Enter").await?;
    wait_for(
        "the album page",
        "document.querySelector('.tracks tr[data-track]')",
    )
    .await?;
    press("j").await?;
    wait_for(
        "its first track selected",
        "document.activeElement?.dataset?.track === '0'",
    )
    .await?;
    // Help there lists the album page's keys, not the grid's.
    press("?").await?;
    wait_for(
        "help on the album page",
        "document.querySelector('.keys-help .keys-rows')",
    )
    .await?;
    let rows = eval::<Vec<String>>(
        "return [...document.querySelectorAll('.keys-help .keys-row span')].map(s => s.textContent);",
    )
    .await?;
    for (label, wanted) in [
        ("Select track", true),
        ("Play album", true),
        ("Select album", false),
        ("Search albums", true),
        ("Refresh library", false),
        ("Next sort order", false),
    ] {
        if rows.iter().any(|r| r == label) != wanted {
            return Err(format!("album page help: \"{label}\" listed: {}", !wanted));
        }
    }
    shot("03a-album-help").await?;
    press("Escape").await?;
    wait_for(
        "help closed, the track selected again",
        "document.activeElement?.dataset?.track === '0'",
    )
    .await?;
    press("Escape").await?;
    wait_for(
        "back on the albums, that album selected",
        &format!("document.activeElement?.dataset?.album === {id:?}"),
    )
    .await?;
    eval::<bool>(
        "document.activeElement?.blur(); document.querySelector('main.page').scrollTop = 0; return true;",
    )
    .await?;
    Ok(())
}

/// The album page's backdrop is the cover's colours as gradients, and what
/// changes over it repaints cheaply: an image there made each hovered track
/// take 220-260 ms. (Script can't hover, so a class with the hover's look
/// moves across the tracks, a row a frame.)
async fn album_page_repaints_cheaply() -> Result<(), String> {
    wait_for(
        "the album backdrop in the cover's colours",
        "getComputedStyle(document.querySelector('.album-backdrop')).backgroundImage\
            .includes('radial-gradient')",
    )
    .await?;
    let idle = idle_frame().await?;
    let [p50, p95] = eval::<[f64; 2]>(
        "const s = document.createElement('style'); \
         s.textContent = '.tracks tr.hov { background: var(--tile); } \
             .tracks tr.hov .n { display: none; } .tracks tr.hov .row-play { display: inline-flex; }'; \
         document.head.append(s); \
         const rows = [...document.querySelectorAll('.tracks tr:not(.disc)')]; \
         const frame = () => new Promise(r => requestAnimationFrame(r)); \
         await frame(); await frame(); \
         const gaps = []; let last = performance.now(); \
         for (let i = 0; i < 30; i++) { \
             rows.forEach(r => r.classList.toggle('hov', r === rows[i % rows.length] && i % 2 === 0)); \
             await frame(); const now = performance.now(); gaps.push(now - last); last = now; } \
         rows.forEach(r => r.classList.remove('hov')); s.remove(); \
         gaps.sort((a, b) => a - b); \
         const at = q => gaps[Math.round((gaps.length - 1) * q)]; \
         return [at(.5), at(.95)];",
    )
    .await?;
    println!(
        "smoke:            album page: hover repaints at p50 {p50:.0} ms, p95 {p95:.0} ms \
         (idle frames {idle:.0} ms)"
    );
    if p50 > idle + FRAME_COST_MAX {
        return Err(format!(
            "hovering a track takes {p50:.0} ms a frame, against {idle:.0} ms idle"
        ));
    }
    Ok(())
}

/// How much longer than an idle frame ([`idle_frame`]) a frame may take with
/// a check's change in it: frames are about 16-20 ms idle, so about 35 at
/// most; the slow paints these checks catch took 45-260 ms.
const FRAME_COST_MAX: f64 = 18.0;

/// The median gap between frames with nothing changing: what the offscreen
/// window manages at all right now. The frame checks measure their change
/// against it, so a machine busy with something else doesn't fail them: hover
/// once measured about 90 ms a frame for a quarter of an hour, on code that
/// measured 16 before and after.
async fn idle_frame() -> Result<f64, String> {
    eval::<f64>(
        "const frame = () => new Promise(r => requestAnimationFrame(r)); \
         await frame(); await frame(); \
         const gaps = []; let last = performance.now(); \
         for (let i = 0; i < 20; i++) { await frame(); \
             const now = performance.now(); gaps.push(now - last); last = now; } \
         gaps.sort((a, b) => a - b); \
         return gaps[Math.round((gaps.length - 1) * .5)];",
    )
    .await
}

/// Right-clicks the first element matching `selector`, as the mouse would.
async fn open_menu(selector: &str) -> Result<(), String> {
    let found = eval::<bool>(&format!(
        "const el = document.querySelector({selector:?}); if (!el) return false; \
         const r = el.getBoundingClientRect(); \
         el.dispatchEvent(new MouseEvent('contextmenu', {{bubbles: true, cancelable: true, \
             clientX: r.left + 20, clientY: r.top + r.height / 2}})); return true;"
    ))
    .await?;
    if !found {
        return Err(format!("no element {selector}"));
    }
    wait_for(
        "menu open, first item focused",
        "document.activeElement && document.activeElement === document.querySelector('.context-menu button.menu-item')",
    )
    .await
}

/// Polls the player's queue (as the UI last heard it) until `ok`.
async fn wait_for_queue(
    what: &str,
    ok: impl Fn(&player::Queue) -> bool,
) -> Result<std::sync::Arc<player::Queue>, String> {
    use dioxus::prelude::*;
    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let start = std::time::Instant::now();
    loop {
        let q = now_playing.peek().queue.clone();
        if ok(&q) {
            println!("smoke: {:>6} ms  {what}", start.elapsed().as_millis());
            return Ok(q);
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Right-click menus add to the queue, with a message saying so: the playing
/// song again, to play next (the same song may be queued twice), then a whole
/// album from the grid. Escape closes a menu. The bar's shuffle and repeat
/// buttons switch the modes. Ends back on the album page, still playing.
async fn queue_controls() -> Result<(), String> {
    let before = wait_for_queue("a current track", |q| q.current().is_some()).await?;
    let current = before.current().ok_or("nothing current")?.clone();

    // The first row is the playing track (it was double-clicked).
    open_menu(".tracks tr:not(.disc)").await?;
    shot("04b-track-menu").await?;
    click(".context-menu .play-next-item").await?;
    wait_for(
        "message: playing next",
        "document.querySelector('.toast')?.textContent.startsWith('Playing next: ')",
    )
    .await?;
    let q = wait_for_queue("the track queued next", |q| q.len() == before.len() + 1).await?;
    let i = q.current_index().ok_or("nothing current after queueing")?;
    let next = q
        .entries()
        .get(i + 1)
        .ok_or("nothing after the current entry")?;
    if q.current_id() != Some(current.id) {
        return Err("queueing changed the current track".into());
    }
    if next.track.song.id != current.track.song.id || next.id == current.id {
        return Err("the next entry isn't a second copy of the playing song".into());
    }
    shot("04c-queued").await?;

    open_menu(".tracks tr:not(.disc)").await?;
    // The menu takes this Escape: it closes, and the page stays (the keyboard
    // shortcuts' Back leaves it alone).
    press("Escape").await?;
    wait_for(
        "menu closed by Escape",
        "!document.querySelector('.context-menu')",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    if eval::<bool>("return !document.querySelector('.album-page');").await? {
        return Err("Escape closing the menu also left the album page".into());
    }

    const SHUFFLE: &str = "document.querySelector('.np-controls .shuffle').ariaPressed";
    click(".np-controls .shuffle").await?;
    wait_for("shuffle on", &format!("{SHUFFLE} === 'true'")).await?;
    wait_for_queue("the queue shuffled", |q| q.shuffle()).await?;
    click(".np-controls .shuffle").await?;
    wait_for("shuffle off", &format!("{SHUFFLE} === 'false'")).await?;
    wait_for_queue("the queue unshuffled", |q| !q.shuffle()).await?;
    for (title, pressed) in [
        ("Repeat: all", true),
        ("Repeat: this track", true),
        ("Repeat: off", false),
    ] {
        click(".np-controls .repeat").await?;
        wait_for(
            &format!("repeat button: {title}"),
            &format!(
                "(b => b.title === {title:?} && b.ariaPressed === '{pressed}')\
                 (document.querySelector('.np-controls .repeat'))"
            ),
        )
        .await?;
    }
    wait_for_queue("repeat off", |q| q.repeat() == player::Repeat::Off).await?;

    let len = q.len();
    click("button.back").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    open_menu(".grid .card.album").await?;
    click(".context-menu .add-to-queue-item").await?;
    wait_for(
        "message: added to queue",
        "document.querySelector('.toast')?.textContent.startsWith('Added to queue: ')",
    )
    .await?;
    let q = wait_for_queue("the album queued at the end", |q| q.len() > len).await?;
    if q.current_id() != Some(current.id) {
        return Err("adding an album changed the current track".into());
    }
    if q.entries().last().map(|e| &e.track.song.album_id) != Some(&current.track.song.album_id) {
        return Err("the album's tracks aren't at the end".into());
    }

    // Right-clicking another album while a menu is open opens that one's.
    open_menu(".grid .card.album").await?;
    let reopened = eval::<bool>(
        "const card = document.querySelectorAll('.grid .card.album')[1]; \
         const backdrop = document.querySelector('.menu-backdrop'); \
         if (!card || !backdrop) return false; \
         const r = card.getBoundingClientRect(); \
         backdrop.dispatchEvent(new MouseEvent('contextmenu', {bubbles: true, cancelable: true, \
             clientX: r.left + r.width / 2, clientY: r.top + 20})); return true;",
    )
    .await?;
    if !reopened {
        return Err("no second album or no menu backdrop".into());
    }
    wait_for(
        "the second album's menu",
        "document.querySelector('.context-menu')?.ariaLabel \
             === document.querySelectorAll('.grid .card.album .title')[1].textContent",
    )
    .await?;
    press("Escape").await?;
    wait_for("menu closed", "!document.querySelector('.context-menu')").await?;

    // The card's add button does what the menu's "Add to queue" does.
    let len = q.len();
    hover_card(0).await?;
    click(".grid .card.album .enqueue-overlay").await?;
    wait_for(
        "card button: added to queue",
        "document.querySelector('.toast')?.textContent.startsWith('Added to queue: ')",
    )
    .await?;
    let q = wait_for_queue("the album queued again", |q| q.len() > len).await?;
    if q.current_id() != Some(current.id) {
        return Err("the card's add button changed the current track".into());
    }

    click(".grid .card.album").await?;
    wait_for("track list", "document.querySelector('.tracks tr')").await?;
    Ok(())
}

/// JS: the queue panel's list stands for `len` entries, the rows around what's
/// in view rendered and spacers holding the place of the rest.
fn queue_list_spans(len: usize) -> String {
    format!(
        "(() => {{ const l = document.querySelector('.queue-panel .queue-list'); \
            if (!l) return false; \
            const rows = l.querySelectorAll('.queue-row').length; \
            const pad = [...l.querySelectorAll('.queue-spacer')]\
                .reduce((sum, e) => sum + e.offsetHeight, 0); \
            return rows > 0 && rows * 48 + pad === {len} * 48; }})()"
    )
}

/// Scrolls the queue panel to its top and waits for the queue's first entry to
/// be the first row there.
async fn queue_list_top(q: &player::Queue) -> Result<(), String> {
    let first = q.entries().first().ok_or("empty queue")?.id;
    act("document.querySelector('.queue-list').scrollTop = 0; return true;").await?;
    wait_for(
        "the queue panel at its top",
        &format!(
            "document.querySelector('.queue-list').scrollTop === 0 \
                && document.querySelector('.queue-row')?.dataset.entry === '{first}'"
        ),
    )
    .await?;
    // Let the rows in view settle before acting on them.
    tokio::time::sleep(Duration::from_millis(200)).await;
    Ok(())
}

/// The queue panel lists the queue (the rows around what's in view) with the
/// current entry marked; dragging a row's grip moves it, × removes it,
/// double-click plays it. Leaves the panel open.
async fn queue_panel() -> Result<(), String> {
    let q = wait_for_queue("a queue of 3 or more", |q| {
        q.len() >= 3 && q.current().is_some()
    })
    .await?;
    let cur = q.current_id().ok_or("nothing current")?;
    click(".np-volume .queue-toggle").await?;
    wait_for(
        "queue panel standing for every entry",
        &queue_list_spans(q.len()),
    )
    .await?;
    wait_for(
        "current entry marked",
        &format!("document.querySelector('.queue-row.current')?.dataset.entry === '{cur}'"),
    )
    .await?;
    shot("04d-queue-panel").await?;

    // Pressing a row and letting go without leaving it moves nothing.
    let order = |q: &player::Queue| q.entries().iter().map(|e| e.id).collect::<Vec<_>>();
    act(
        "const t = document.querySelector('.queue-row .queue-text'); \
         t.dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true, button: 0})); \
         t.dispatchEvent(new MouseEvent('mouseup', {bubbles: true, button: 0})); return true;",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let now = wait_for_queue("the queue", |_| true).await?;
    if order(&now) != order(&q) {
        return Err("a press without a drag reordered the queue".into());
    }

    // Drag the last entry listed, by its title, over the first row, and let go.
    queue_list_top(&q).await?;
    let shown = eval::<String>(
        "const rows = document.querySelectorAll('.queue-row'); \
         return rows[rows.length - 1].dataset.entry;",
    )
    .await?;
    let last = q
        .entries()
        .iter()
        .find(|e| e.id.to_string() == shown)
        .ok_or("the last row is not a queue entry")?
        .id;
    act("const rows = document.querySelectorAll('.queue-row'); \
         rows[rows.length - 1].querySelector('.queue-text').dispatchEvent(\
             new MouseEvent('mousedown', {bubbles: true, cancelable: true, button: 0})); \
         return true;")
    .await?;
    act("document.querySelector('.queue-row .title').dispatchEvent(\
             new MouseEvent('mouseover', {bubbles: true})); return true;")
    .await?;
    wait_for(
        "drop mark above the first row, the dragged one dimmed, edge zones",
        &format!(
            "document.querySelector('.queue-row').classList.contains('drop-above') \
                && document.querySelector(\".queue-row.dragged\")?.dataset.entry === '{last}' \
                && document.querySelectorAll('.queue-edge').length === 2"
        ),
    )
    .await?;
    shot("04e-queue-drag").await?;
    act("document.querySelector('.queue-row').dispatchEvent(\
             new MouseEvent('mouseup', {bubbles: true, button: 0})); return true;")
    .await?;
    wait_for_queue("the entry moved to the top", |q| {
        q.entries().first().map(|e| e.id) == Some(last) && q.current_id() == Some(cur)
    })
    .await?;
    wait_for(
        "the panel showing it first, no drop mark",
        &format!(
            "document.querySelector('.queue-row').dataset.entry === '{last}' \
                && !document.querySelector('.drop-above, .drop-below, .dragged, .queue-edge')"
        ),
    )
    .await?;

    click(&format!(".queue-row[data-entry='{last}'] .remove")).await?;
    wait_for_queue("the entry removed", |q| q.get(last).is_none()).await?;
    wait_for(
        "the panel without it",
        &format!("!document.querySelector(\".queue-row[data-entry='{last}']\")"),
    )
    .await?;

    let q = wait_for_queue("the queue", |_| true).await?;
    let target = q
        .entries()
        .iter()
        .find(|e| Some(e.id) != q.current_id())
        .ok_or("no other entry")?
        .id;
    act(&format!(
        "document.querySelector(\".queue-row[data-entry='{target}']\")\
             .dispatchEvent(new MouseEvent('dblclick', {{bubbles: true}})); return true;"
    ))
    .await?;
    wait_for_queue("double-click played it", |q| q.current_id() == Some(target)).await?;
    wait_for(
        "marked current",
        &format!("document.querySelector('.queue-row.current')?.dataset.entry === '{target}'"),
    )
    .await?;

    // A long queue: holding a drag at the bottom edge scrolls the list, and
    // letting go outside the panel moves nothing.
    use dioxus::prelude::*;
    let player = try_consume_context::<player::PlayerHandle>().ok_or("no player")?;
    let q = wait_for_queue("the queue", |_| true).await?;
    let track = player::Track::clone(&q.current().ok_or("nothing current")?.track);
    player.send(player::Command::Add {
        tracks: vec![track; 40],
        place: player::Place::End,
    });
    let q = wait_for_queue("40 more entries", |now| now.len() == q.len() + 40).await?;
    wait_for(
        "the panel standing for them too",
        &queue_list_spans(q.len()),
    )
    .await?;
    queue_list_top(&q).await?;
    act(
        "const rows = document.querySelectorAll('.queue-list .queue-row'); \
         rows[0].querySelector('.queue-text').dispatchEvent(\
             new MouseEvent('mousedown', {bubbles: true, cancelable: true, button: 0})); \
         rows[1].dispatchEvent(new MouseEvent('mouseover', {bubbles: true})); return true;",
    )
    .await?;
    wait_for("dragging", "document.querySelector('.queue-edge.bottom')").await?;
    act(
        "document.querySelector('.queue-edge.bottom').dispatchEvent(new MouseEvent('mouseenter')); \
         return true;",
    )
    .await?;
    wait_for(
        "the list scrolling at the edge",
        "document.querySelector('.queue-list').scrollTop > 200",
    )
    .await?;
    act(
        "document.querySelector('.queue-edge.bottom').dispatchEvent(new MouseEvent('mouseleave')); \
         document.querySelector('.queue-body').dispatchEvent(new MouseEvent('mouseleave')); \
         return true;",
    )
    .await?;
    wait_for(
        "drag ended",
        "!document.querySelector('.queue-edge, .dragged')",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let now = wait_for_queue("the queue", |_| true).await?;
    let ids = |q: &player::Queue| q.entries().iter().map(|e| e.id).collect::<Vec<_>>();
    if ids(&now) != ids(&q) {
        return Err("a drag let go outside the panel reordered the queue".into());
    }
    Ok(())
}

/// The queue survives a restart: saved, then (as if the app started again)
/// restored, stopped on the same entry and position, and Play carries on from
/// there. Clearing the queue is saved too. Closes the panel.
async fn queue_remembered() -> Result<(), String> {
    use dioxus::prelude::*;
    use player::{Command, PlaybackState, PlayerHandle};

    let player = try_consume_context::<PlayerHandle>().ok_or("no player")?;
    let client = try_consume_context::<crate::Session>()
        .and_then(|s| s.peek().clone())
        .ok_or("not logged in")?;
    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let crate::Position(position) =
        try_consume_context::<crate::Position>().ok_or("no position")?;

    // Paused a few seconds in, so the position holds still.
    let start = std::time::Instant::now();
    while now_playing.peek().state != PlaybackState::Playing
        || *position.peek() < Duration::from_secs(2)
    {
        if start.elapsed() > Duration::from_secs(15) {
            return Err("not playing".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    player.send(Command::TogglePause);
    while now_playing.peek().state != PlaybackState::Paused {
        if start.elapsed() > Duration::from_secs(20) {
            return Err("didn't pause".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = now_playing.peek().queue.clone();
    let at = *position.peek();

    crate::queue_store::save_now()?;
    let file = crate::queue_store::path().ok_or("no smoke dir")?;
    let saved = std::fs::read(&file).map_err(|e| format!("no saved queue: {e}"))?;

    // The only queue: removing it empties it.
    click(".queue-panel .remove-active-queue").await?;
    wait_for(
        "cleared: the panel lists nothing",
        "document.querySelector('.queue-panel') && !document.querySelector('.queue-panel .queue-row')",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    if !text.contains("\"songs\":[]") {
        return Err("clearing the queue wasn't saved".into());
    }

    // "Restart": the saved queue is what the next start would find.
    std::fs::write(&file, saved).map_err(|e| e.to_string())?;
    let queues = try_consume_context::<Signal<crate::queues::Queues>>().ok_or("no queues")?;
    if !crate::queue_store::restore(
        &client,
        &crate::offline::Offline::default(),
        &player,
        queues,
    ) {
        return Err("nothing restored".into());
    }
    let q = wait_for_queue("the queue restored", |q| q.len() == before.len()).await?;
    let songs = |q: &player::Queue| {
        q.entries()
            .iter()
            .map(|e| e.track.song.id.clone())
            .collect::<Vec<_>>()
    };
    if songs(&q) != songs(&before) || q.current_index() != before.current_index() {
        return Err("the restored queue differs".into());
    }
    if q.shuffle() != before.shuffle() || q.repeat() != before.repeat() {
        return Err("shuffle or repeat not restored".into());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let shown = *position.peek();
    if now_playing.peek().state != PlaybackState::Stopped
        || shown.abs_diff(at) > Duration::from_millis(500)
    {
        return Err(format!(
            "restored as {:?} at {shown:?}, not stopped at {at:?}",
            now_playing.peek().state
        ));
    }
    println!(
        "smoke:            queue restored, stopped at {:.1} s",
        at.as_secs_f64()
    );
    shot("04f-queue-restored").await?;

    click(".np-controls .play").await?;
    let start = std::time::Instant::now();
    loop {
        let p = *position.peek();
        if now_playing.peek().state == PlaybackState::Playing && p + Duration::from_secs(1) < at {
            return Err(format!("played from {p:?}, not the saved {at:?}"));
        }
        if now_playing.peek().state == PlaybackState::Playing && p > at + Duration::from_millis(500)
        {
            if p > at + Duration::from_secs(6) {
                return Err(format!("resumed at {p:?}, not near {at:?}"));
            }
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err("Play didn't resume the restored queue".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!(
        "smoke: {:>6} ms  resumed where it was",
        start.elapsed().as_millis()
    );

    click(".np-volume .queue-toggle").await?;
    wait_for(
        "queue panel closed",
        "!document.querySelector('.queue-panel')",
    )
    .await
}

/// Playing another album starts a second queue named after it; the first is
/// kept where it was. Switching back (from the panel's switcher) carries on
/// the first from there; both are saved. Right-click menus then add to the
/// queue not played, and to a new one. The panel's × removes the queue shown
/// (the first comes back, paused); removing another from the switcher keeps
/// the first playing. Ends on the first album's page.
async fn several_queues() -> Result<(), String> {
    use dioxus::prelude::*;
    use player::PlaybackState;

    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let queues = try_consume_context::<Signal<crate::queues::Queues>>().ok_or("no queues")?;
    let crate::Position(position) =
        try_consume_context::<crate::Position>().ok_or("no position")?;
    let songs = |q: &player::Queue| {
        q.entries()
            .iter()
            .map(|e| e.track.song.id.clone())
            .collect::<Vec<_>>()
    };

    let before = songs(&now_playing.peek().queue);
    let first = queues.peek().active();
    let first_name = queues.peek().active_slot().name.clone();

    if eval::<bool>("return !!document.querySelector('button.back');").await? {
        click("button.back").await?;
    }
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    hover_card(1).await?;
    let second_name = eval::<String>(
        "const card = document.querySelectorAll('.grid .card.album')[1]; \
         card.querySelector('.play-overlay').click(); \
         return card.querySelector('.title').textContent;",
    )
    .await?;
    let start = std::time::Instant::now();
    loop {
        let np = now_playing.peek();
        let qs = queues.peek();
        if qs.slots().len() == 2
            && qs.settled()
            && qs.active() != first
            && songs(&np.queue) != before
            && np.state == PlaybackState::Playing
        {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!(
                "no second queue playing ({} queues)",
                qs.slots().len()
            ));
        }
        drop((np, qs));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let second = queues.peek().active();
    if queues.peek().active_slot().name != second_name {
        return Err(format!(
            "second queue named {:?}, not {second_name:?}",
            queues.peek().active_slot().name
        ));
    }
    let parked_at = {
        let qs = queues.peek();
        let p = qs
            .get(first)
            .and_then(|s| s.parked.as_ref())
            .ok_or("first queue not kept")?;
        if songs(&p.queue) != before {
            return Err("the first queue was kept changed".into());
        }
        p.position
    };
    if parked_at < Duration::from_secs(1) {
        return Err(format!(
            "the first queue kept at {parked_at:?}, not where it was"
        ));
    }

    click(".np-volume .queue-toggle").await?;
    wait_for(
        "the panel naming the second queue",
        &format!(
            "document.querySelector('.queue-switcher .dropdown-label')?.textContent === {second_name:?}"
        ),
    )
    .await?;
    click(".queue-switcher .dropdown-field").await?;
    wait_for(
        "both queues listed",
        "document.querySelectorAll('.queue-option').length === 2",
    )
    .await?;
    shot("04g-queues").await?;

    click(&format!(".queue-option[data-queue='{first}']")).await?;
    let start = std::time::Instant::now();
    loop {
        let (state, p) = (now_playing.peek().state, *position.peek());
        let back = queues.peek().active() == first && songs(&now_playing.peek().queue) == before;
        if back && state == PlaybackState::Playing && p + Duration::from_secs(1) < parked_at {
            return Err(format!(
                "the first queue played from {p:?}, not {parked_at:?}"
            ));
        }
        if back && state == PlaybackState::Playing && p > parked_at + Duration::from_millis(500) {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            return Err("switching back didn't carry on the first queue".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!(
        "smoke: {:>6} ms  switched back, carrying on from {:.1} s",
        start.elapsed().as_millis(),
        parked_at.as_secs_f64()
    );
    wait_for(
        "the panel naming the first queue",
        &format!(
            "document.querySelector('.queue-switcher .dropdown-label')?.textContent === {first_name:?}"
        ),
    )
    .await?;

    // Both saved, the first played.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    crate::queue_store::save_now()?;
    let file = crate::queue_store::path().ok_or("no smoke dir")?;
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let names: Vec<&str> = saved["queues"]
        .as_array()
        .ok_or("no queues saved")?
        .iter()
        .filter_map(|q| q["name"].as_str())
        .collect();
    if names != [first_name.as_str(), second_name.as_str()] || saved["active"] != 0 {
        return Err(format!("saved {names:?}, active {}", saved["active"]));
    }

    // With two queues, "Add to other queue…" asks which: the one not played gets
    // the album at its end; "New queue" makes a third, not played.
    let parked_len = |id| {
        queues
            .peek()
            .get(id)
            .and_then(|s| s.parked.as_ref().map(|p| p.queue.len()))
    };
    let len = parked_len(second).ok_or("second queue not parked")?;
    open_menu(".grid .card.album").await?;
    click(".context-menu .pick-queue-item").await?;
    wait_for(
        "the queues to pick from, the first focused",
        &format!(
            "document.querySelectorAll('.context-menu .queue-item').length === 2 \
                && document.activeElement?.dataset.queue === '{first}' \
                && document.querySelector('.context-menu .new-queue-item')"
        ),
    )
    .await?;
    shot("04h-add-to-which-queue").await?;
    click(&format!(".context-menu .queue-item[data-queue='{second}']")).await?;
    wait_for(
        "message: added to the second queue",
        &format!(
            "document.querySelector('.toast')?.textContent.startsWith({:?})",
            format!("Added to {second_name}: ")
        ),
    )
    .await?;
    let start = std::time::Instant::now();
    while parked_len(second).is_none_or(|n| n <= len) {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("the album wasn't added to the second queue".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if songs(&now_playing.peek().queue) != before {
        return Err("adding to another queue changed the one played".into());
    }
    open_menu(".grid .card.album").await?;
    click(".context-menu .pick-queue-item").await?;
    wait_for(
        "the queues to pick from",
        "document.querySelector('.context-menu .queue-item')",
    )
    .await?;
    // Escape steps back out of them, then closes the menu.
    press("Escape").await?;
    wait_for(
        "Escape: back to the menu's own items",
        "document.activeElement?.closest?.('.context-menu .play-item')",
    )
    .await?;
    click(".context-menu .pick-queue-item").await?;
    wait_for(
        "the queues to pick from",
        "document.querySelector('.context-menu .new-queue-item')",
    )
    .await?;
    click(".context-menu .new-queue-item").await?;
    wait_for(
        "message: new queue",
        "document.querySelector('.toast')?.textContent.startsWith('New queue: ')",
    )
    .await?;
    let third = queues
        .peek()
        .slots()
        .iter()
        .find(|s| s.id != first && s.id != second)
        .map(|s| s.id)
        .ok_or("no new queue")?;
    if queues.peek().active() != first || parked_len(third).is_none_or(|n| n == 0) {
        return Err("the new queue is played, or empty".into());
    }

    // The panel's × removes the queue shown: switch to the new one, remove
    // it, and the first (used most recently) comes back, paused where it was.
    click(".queue-switcher .dropdown-field").await?;
    click(&format!(".queue-option[data-queue='{third}']")).await?;
    let start = std::time::Instant::now();
    while queues.peek().active() != third || !queues.peek().settled() {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("didn't switch to the new queue".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    click(".queue-panel .remove-active-queue").await?;
    let start = std::time::Instant::now();
    loop {
        let back = queues.peek().active() == first
            && queues.peek().settled()
            && songs(&now_playing.peek().queue) == before;
        if back {
            break;
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err("removing the queue shown didn't bring back the first".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if queues.peek().get(third).is_some() || now_playing.peek().state == PlaybackState::Playing {
        return Err("the removed queue is still kept, or the first came back playing".into());
    }
    wait_for(
        "the panel naming the first queue again",
        &format!(
            "document.querySelector('.queue-switcher .dropdown-label')?.textContent === {first_name:?}"
        ),
    )
    .await?;
    click(".np-controls .play").await?;
    let start = std::time::Instant::now();
    while now_playing.peek().state != PlaybackState::Playing {
        if start.elapsed() > Duration::from_secs(15) {
            return Err("the first queue didn't play again".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    click(".queue-switcher .dropdown-field").await?;
    click(&format!(
        ".queue-option[data-queue='{second}'] .remove-queue"
    ))
    .await?;
    wait_for(
        "one queue left",
        "!document.querySelector('.queue-menu') || document.querySelectorAll('.queue-option').length === 1",
    )
    .await?;
    if queues.peek().slots().len() != 1 || queues.peek().active() != first {
        return Err("removing the other queue changed the one played".into());
    }
    if now_playing.peek().state != PlaybackState::Playing {
        return Err("removing the other queue stopped playback".into());
    }
    if eval::<bool>("return !!document.querySelector('.queue-menu');").await? {
        click(".dropdown-backdrop").await?;
    }
    click(".np-volume .queue-toggle").await?;
    wait_for(
        "queue panel closed",
        "!document.querySelector('.queue-panel')",
    )
    .await?;
    // Back on the album page, where the steps after this start.
    click(".grid .card.album").await?;
    wait_for("album page", "document.querySelector('.tracks tr')").await
}

/// "Clear all queues", at the queue panel's bottom, leaves one empty queue and
/// stops the player. Starts on an album page, playing; ends there playing the
/// same songs again (in that one queue), for the steps after.
async fn clear_all_queues() -> Result<(), String> {
    use dioxus::prelude::*;
    use player::PlaybackState;

    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let queues = try_consume_context::<Signal<crate::queues::Queues>>().ok_or("no queues")?;

    let (tracks, current, name) = {
        let np = now_playing.peek();
        let tracks: Vec<player::Track> = np
            .queue
            .entries()
            .iter()
            .map(|e| (*e.track).clone())
            .collect();
        let current = np.queue.current_index().unwrap_or(0);
        (tracks, current, queues.peek().active_slot().name.clone())
    };

    // Another album's queue beside the one playing, so there are two.
    click("button.back").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    hover_card(2).await?;
    act(
        "document.querySelectorAll('.grid .card.album')[2].querySelector('.play-overlay').click();          return true;",
    )
    .await?;
    let start = std::time::Instant::now();
    while !(queues.peek().slots().len() >= 2 && queues.peek().settled()) {
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!(
                "no second queue ({} queues)",
                queues.peek().slots().len()
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    click(".np-volume .queue-toggle").await?;
    wait_for(
        "Clear all queues offered, at the panel's bottom",
        "(() => { const b = document.querySelector('.queue-panel .queue-clear-all:not(:disabled)'); \
            if (!b) return false; \
            const p = document.querySelector('.queue-panel').getBoundingClientRect(); \
            return p.bottom - b.getBoundingClientRect().bottom < 30; })()",
    )
    .await?;
    shot("04j-clear-all-queues").await?;
    click(".queue-clear-all").await?;
    wait_for(
        "one empty queue",
        "document.querySelector('.queue-switcher .dropdown-label')?.textContent === 'Queue' \
            && !document.querySelector('.queue-panel .queue-row')",
    )
    .await?;
    let start = std::time::Instant::now();
    loop {
        let (qs, np) = (queues.peek(), now_playing.peek());
        if qs.slots().len() == 1
            && qs.settled()
            && np.queue.is_empty()
            && np.state != PlaybackState::Playing
        {
            break;
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!(
                "not cleared: {} queues, {} songs, {:?}",
                qs.slots().len(),
                np.queue.len(),
                np.state
            ));
        }
        drop((qs, np));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Nothing left to clear; still at the bottom.
    wait_for(
        "Clear all queues disabled, at the panel's bottom",
        "(() => { const b = document.querySelector('.queue-panel .queue-clear-all:disabled'); \
            if (!b) return false; \
            const p = document.querySelector('.queue-panel').getBoundingClientRect(); \
            return p.bottom - b.getBoundingClientRect().bottom < 30; })()",
    )
    .await?;
    shot("04k-queues-cleared").await?;
    click(".np-volume .queue-toggle").await?;
    wait_for(
        "queue panel closed",
        "!document.querySelector('.queue-panel')",
    )
    .await?;

    // The same songs again, for the steps after, from the album page they start on.
    crate::queues::play(tracks, current, None, &name, None);
    click(".grid .card.album").await?;
    wait_for("album page", "document.querySelector('.tracks tr')").await?;
    let start = std::time::Instant::now();
    while now_playing.peek().state != PlaybackState::Playing {
        if start.elapsed() > Duration::from_secs(15) {
            return Err("playback didn't start again after clearing".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if queues.peek().slots().len() != 1 {
        return Err("playing after clearing started another queue".into());
    }
    Ok(())
}

/// The queue from the keyboard (keys.rs): `w` selects the current song in the
/// panel, j/k move through it, J/K move a song, x removes one, Enter plays
/// one, Escape goes back to the page. There, `a` / `A` add the album / the
/// selected track, Shift+F10 opens a track's menu, and `]` / `[` switch
/// queues. Starts and ends on an album page, playing.
async fn queue_keys() -> Result<(), String> {
    use dioxus::prelude::*;

    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let queues = try_consume_context::<Signal<crate::queues::Queues>>().ok_or("no queues")?;
    let ids = move || -> Vec<u64> {
        now_playing
            .peek()
            .queue
            .entries()
            .iter()
            .map(|e| e.id)
            .collect()
    };
    // Polls `done` (state, not the page) until true.
    async fn wait_until(what: &str, done: impl Fn() -> bool) -> Result<(), String> {
        let start = std::time::Instant::now();
        while !done() {
            if start.elapsed() > Duration::from_secs(10) {
                return Err(format!("timed out: {what}"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }
    const FOCUSED: &str =
        "Number(document.activeElement?.closest?.('.queue-panel .queue-row')?.dataset.entry ?? -1)";
    let focused = || async { eval::<i64>(&format!("return {FOCUSED};")).await };

    eval::<bool>("document.activeElement?.blur(); return true;").await?;
    press("w").await?;
    wait_for(
        "w: the panel open, the current song selected",
        "document.activeElement?.matches('.queue-panel .queue-row.current')",
    )
    .await?;
    let first = focused().await?;
    press("j").await?;
    wait_for(
        "j: the next song selected",
        &format!("{FOCUSED} !== {first} && {FOCUSED} >= 0"),
    )
    .await?;
    let song = focused().await? as u64;
    let at = ids()
        .iter()
        .position(|&i| i == song)
        .ok_or("selected song not in the queue")?;
    if at + 2 >= ids().len() {
        return Err("too few songs after the current one to move".into());
    }

    press_shift("J").await?;
    wait_until("J: the song moved down", || {
        ids().get(at + 1) == Some(&song)
    })
    .await?;
    wait_for("J: still selected", &format!("{FOCUSED} === {song}")).await?;
    shot("04l-queue-keys").await?;
    press_shift("K").await?;
    wait_until("K: the song moved back up", || ids().get(at) == Some(&song)).await?;
    wait_for("K: still selected", &format!("{FOCUSED} === {song}")).await?;

    let after = ids()[at + 1];
    press("x").await?;
    wait_until("x: the song removed", || !ids().contains(&song)).await?;
    wait_for(
        "x: the next song selected",
        &format!("{FOCUSED} === {after}"),
    )
    .await?;
    press("Enter").await?;
    wait_until("Enter: the selected song playing", || {
        let np = now_playing.peek();
        np.queue.current().is_some_and(|e| e.id == after)
    })
    .await?;

    press("Escape").await?;
    wait_for(
        "Escape: back out of the panel",
        "!document.activeElement?.closest?.('.queue-panel')",
    )
    .await?;

    // On the album page: a adds the album, A plays the selected track next.
    eval::<bool>("document.activeElement?.blur(); return true;").await?;
    let tracks =
        eval::<usize>("return document.querySelectorAll('.tracks tr[data-track]').length;").await?;
    let len = ids().len();
    press("a").await?;
    wait_until("a: the album added", || ids().len() == len + tracks).await?;
    wait_for(
        "a: says so",
        "document.querySelector('.toast')?.textContent.startsWith('Added to queue:')",
    )
    .await?;
    eval::<bool>("document.querySelector('.tracks tr[data-track]').focus(); return true;").await?;
    let len = ids().len();
    press_shift("A").await?;
    wait_until("A: the track added", || ids().len() == len + 1).await?;
    wait_for(
        "A: says so",
        "document.querySelector('.toast')?.textContent.startsWith('Playing next:')",
    )
    .await?;
    press_shift("F10").await?;
    wait_for(
        "Shift+F10: the track's menu, focused",
        "document.activeElement?.closest?.('.context-menu .play-from-item')",
    )
    .await?;
    shot("04m-queue-menu-key").await?;
    press("Escape").await?;
    wait_for(
        "menu closed, the track selected again",
        "!document.querySelector('.context-menu') && document.activeElement?.dataset?.track === '0'",
    )
    .await?;

    // A second queue from the palette, then ] and [ go round them.
    let first_queue = queues.peek().active();
    press(":").await?;
    wait_for("palette", "document.activeElement?.id === 'command-query'").await?;
    act(
        "const q = document.getElementById('command-query'); q.value = 'new queue'; \
         q.dispatchEvent(new Event('input', {bubbles: true})); return true;",
    )
    .await?;
    wait_for(
        "the palette offering a new queue",
        "[...document.querySelectorAll('.keys-palette-row span')].map(s => s.textContent)\
            .join() === 'Add selected track to a new queue'",
    )
    .await?;
    press("Enter").await?;
    wait_until("a second queue", || queues.peek().slots().len() == 2).await?;
    let second = queues
        .peek()
        .slots()
        .iter()
        .map(|s| s.id)
        .find(|&id| id != first_queue)
        .ok_or("no second queue")?;
    press("]").await?;
    wait_until("]: the second queue played", || {
        queues.peek().active() == second && queues.peek().settled()
    })
    .await?;
    press("[").await?;
    wait_until("[: the first queue played again", || {
        queues.peek().active() == first_queue && queues.peek().settled()
    })
    .await?;

    // With the panel hidden, the queue keys do nothing, and help leaves them out.
    click(".np-volume .queue-toggle").await?;
    wait_for(
        "queue panel closed",
        "!document.querySelector('.queue-panel')",
    )
    .await?;
    press("]").await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    if queues.peek().active() != first_queue {
        return Err("] switched queues with the queue panel hidden".into());
    }
    press("?").await?;
    wait_for("help", "document.querySelector('.keys-help .keys-rows')").await?;
    let rows = eval::<Vec<String>>(
        "return [...document.querySelectorAll('.keys-help .keys-row span')].map(s => s.textContent);",
    )
    .await?;
    for label in ["Previous / next queue", "Move selected song down / up"] {
        if rows.iter().any(|r| r == label) {
            return Err(format!(
                "help lists \"{label}\" with the queue panel hidden"
            ));
        }
    }
    press("Escape").await?;
    wait_for("help closed", "!document.querySelector('.keys-help')").await?;
    crate::queues::remove(second);
    wait_until("the second queue removed", || {
        queues.peek().slots().len() == 1
    })
    .await?;
    wait_until("still playing", || {
        now_playing.peek().state == player::PlaybackState::Playing
    })
    .await
}

/// The bar's cover opens the now playing view over the page: the song, and up
/// next as the queue has it, scrolling. Its controls drive playback; an up-next song
/// plays when clicked; Escape closes it; the album opens its page. Ends on
/// that album's page, playing.
async fn now_playing_view() -> Result<(), String> {
    use dioxus::prelude::*;
    use player::PlaybackState;

    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let wait_state = |want: PlaybackState| async move {
        let start = std::time::Instant::now();
        while now_playing.peek().state != want {
            if start.elapsed() > Duration::from_secs(15) {
                return Err(format!("not {want:?}"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<(), String>(())
    };
    let song = now_playing
        .peek()
        .track
        .clone()
        .ok_or("nothing playing")?
        .song;

    // The view's cover for the song playing is fetched ahead, before the view
    // ever opens (the server can take a second or more to make that size).
    let size = crate::now_playing::cover_size();
    let cover = song.cover_art.clone().ok_or("the song has no cover")?;
    let lib = dir().ok_or("no smoke dir")?.join("library");
    let store = library::Store::open(&lib, &lib.join("cache")).map_err(|e| e.to_string())?;
    let start = std::time::Instant::now();
    while store.cover(&cover, size).is_none() {
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!(
                "the playing song's {size} px cover wasn't fetched ahead"
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("smoke:            playing song's {size} px cover fetched ahead");

    click(".np-open").await?;
    wait_for(
        "the view open, showing the song, focused",
        &format!(
            "document.querySelector('.np-view .np-view-title')?.textContent === {:?} \
                && document.activeElement === document.querySelector('.np-view')",
            song.title
        ),
    )
    .await?;
    let expected: Vec<String> = crate::now_playing::up_next(&now_playing.peek().queue)
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    let shown = eval::<Vec<String>>(
        "return [...document.querySelectorAll('.np-view-next-row')].map(r => r.dataset.entry);",
    )
    .await?;
    if shown != expected || expected.is_empty() {
        return Err(format!("up next shows {shown:?}, not {expected:?}"));
    }
    // The bar's cover shows behind the view's until that arrives.
    let cover_ok = eval::<bool>(&format!(
        "const c = document.querySelector('.np-view-art .cover'); \
         return c.src.includes('size={size}') && c.style.backgroundImage.includes('size=96');"
    ))
    .await?;
    if !cover_ok {
        return Err("the view's cover has no stand-in behind it".into());
    }
    wait_for(
        "the backdrop in the cover's colours",
        "getComputedStyle(document.querySelector('.np-view-backdrop')).backgroundImage\
            .includes('radial-gradient')",
    )
    .await?;
    shot("04i-now-playing").await?;
    // The title keeps to one line, the heart beside it, however long it is:
    // with too little room it's cut short with its whole text on hover, and
    // slides along when pointed at.
    let one_line = eval::<bool>(
        "const h = document.querySelector('.np-view-title'); \
         const heart = h.querySelector('.np-view-favourite').getBoundingClientRect(); \
         const clip = h.querySelector('.np-view-title-clip'); \
         const c = clip.getBoundingClientRect(); \
         const ok = c.height < parseFloat(getComputedStyle(h).fontSize) * 1.5 \
             && heart.left >= c.right - 1 && heart.top < c.bottom && heart.bottom > c.top; \
         clip.style.maxWidth = '90px'; \
         return ok;",
    )
    .await?;
    if !one_line {
        return Err("the title isn't one line with the heart beside it".into());
    }
    wait_for(
        "a title too long for its line cut short",
        &format!(
            "document.querySelector('.np-view-title-clip.overflows')?.title === {:?}",
            song.title
        ),
    )
    .await?;
    eval::<bool>(
        "document.querySelector('.np-view-title-text').dispatchEvent(\
            new PointerEvent('pointerover', { pointerType: 'mouse', bubbles: true })); \
         return true;",
    )
    .await?;
    wait_for(
        "the title sliding along its line",
        "document.querySelector('.np-view-title-clip.moving .np-view-title-text')\
            ?.getAnimations().length === 1",
    )
    .await?;
    shot("04i2-title-sliding").await?;
    eval::<bool>(
        "document.querySelector('.np-view-title-clip').style.maxWidth = ''; \
         window.__npTitle.sync(); return true;",
    )
    .await?;
    wait_for(
        "the title back at rest",
        "!document.querySelector('.np-view-title-clip.moving') \
            && document.querySelector('.np-view-title-text').getAnimations().length === 0",
    )
    .await?;
    // A long queue's up next scrolls in its own list; the view stays put.
    if expected.len() > 12 {
        let [list, view] = eval::<[f64; 2]>(
            "const ol = document.querySelector('.np-view-next ol'); ol.scrollTop = 200; \
             await new Promise(r => requestAnimationFrame(r)); \
             const main = document.querySelector('.np-view-main'); \
             const scrolled = ol.scrollTop; ol.scrollTop = 0; \
             return [scrolled, main.scrollHeight - main.clientHeight];",
        )
        .await?;
        if list < 100.0 || view > 1.0 {
            return Err(format!(
                "up next scrolled {list} px (the view overflows by {view} px)"
            ));
        }
        // Scrolling it is smooth: a blurred backdrop (or the page beneath)
        // once made each step take 45-110 ms.
        let idle = idle_frame().await?;
        let [p50, p95] = eval::<[f64; 2]>(
            "const ol = document.querySelector('.np-view-next ol'); ol.scrollTop = 0; \
             const frame = () => new Promise(r => requestAnimationFrame(r)); \
             await frame(); await frame(); \
             const gaps = []; let last = performance.now(); \
             for (let i = 0; i < 40; i++) { ol.scrollTop += 30; await frame(); \
                 const now = performance.now(); gaps.push(now - last); last = now; } \
             ol.scrollTop = 0; gaps.sort((a, b) => a - b); \
             const at = q => gaps[Math.round((gaps.length - 1) * q)]; \
             return [at(.5), at(.95)];",
        )
        .await?;
        println!(
            "smoke:            up next scrolls at p50 {p50:.0} ms, p95 {p95:.0} ms a frame \
             (idle frames {idle:.0} ms)"
        );
        if p50 > idle + FRAME_COST_MAX {
            return Err(format!(
                "scrolling up next takes {p50:.0} ms a frame, against {idle:.0} ms idle"
            ));
        }
    }
    // A long queue scrolls inside up next, not the view.
    let scrolled = eval::<bool>(
        "const l = document.querySelector('.np-view-next ol'); \
         if (l.scrollHeight <= l.clientHeight) return false; \
         l.scrollTop = 200; await new Promise(r => requestAnimationFrame(r)); \
         const ok = l.scrollTop > 0 && document.querySelector('.np-view-main').scrollTop === 0; \
         l.scrollTop = 0; return ok;",
    )
    .await?;
    if !scrolled && expected.len() > 8 {
        return Err("up next doesn't scroll".into());
    }

    wait_state(PlaybackState::Playing).await?;
    click(".np-view .np-controls .play").await?;
    wait_state(PlaybackState::Paused).await?;
    click(".np-view .np-controls .play").await?;
    wait_state(PlaybackState::Playing).await?;

    // Scrolled down, then the song changes: up next starts from the top.
    let first: u64 = expected[0].parse().map_err(|_| "bad entry id")?;
    eval::<bool>("document.querySelector('.np-view-next ol').scrollTop = 300; return true;")
        .await?;
    click(".np-view-next-row").await?;
    wait_for_queue("the up-next song playing", |q| {
        q.current_id() == Some(first)
    })
    .await?;
    wait_for(
        "up next back at the top",
        "document.querySelector('.np-view-next ol').scrollTop === 0",
    )
    .await?;

    act(
        "document.querySelector('.np-view').dispatchEvent(\
            new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true})); return true;",
    )
    .await?;
    wait_for("closed by Escape", "!document.querySelector('.np-view')").await?;

    let song = now_playing
        .peek()
        .track
        .clone()
        .ok_or("nothing playing")?
        .song;
    let album = song.album.clone().ok_or("the song has no album")?;
    click(".np-open").await?;
    wait_for(
        "the view open again",
        "document.querySelector('.np-view-album')",
    )
    .await?;
    click(".np-view-album").await?;
    wait_for(
        "closed, on the album's page",
        &format!(
            "!document.querySelector('.np-view') \
                && document.querySelector('.album-info h1')?.textContent === {album:?} \
                && document.querySelector('.album-side > .cover')?.style.backgroundImage.includes('size=300')"
        ),
    )
    .await?;
    wait_state(PlaybackState::Playing).await
}

/// The volume slider and mute button drive the player's volume (smoke runs
/// play to a silent output, which the player still reports the volume of).
async fn volume_controls() -> Result<(), String> {
    use dioxus::prelude::*;
    let volume = try_consume_context::<Signal<crate::volume::Volume>>().ok_or("no volume")?;
    // A slider drag: input events with the new value.
    act("const s = document.querySelector('.np-volume .slider'); \
         s.value = '0.4'; s.dispatchEvent(new Event('input', {bubbles: true})); return true;")
    .await?;
    wait_for(
        "slider at 40%",
        "document.querySelector('.np-volume .slider').title === 'Volume: 40%'",
    )
    .await?;
    // Past the settle time, the player's own report must agree.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let v = *volume.peek();
    if (v.level - 0.4).abs() > 0.01 || v.muted {
        return Err(format!("player reports {v:?} after setting 40%"));
    }
    click(".np-volume .mute").await?;
    wait_for(
        "muted: empty slider",
        "document.querySelector('.np-volume .mute').ariaPressed === 'true' \
            && document.querySelector('.np-volume .slider').value === '0'",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    if !volume.peek().muted {
        return Err("player doesn't report muted".into());
    }
    click(".np-volume .mute").await?;
    wait_for(
        "unmuted: 40% again",
        "document.querySelector('.np-volume .mute').ariaPressed === 'false' \
            && document.querySelector('.np-volume .slider').value === '0.4'",
    )
    .await
}

/// Storage: Remove downloads asks first, then empties the library's files
/// (the songs stay listed), and the cover cache clears.
async fn remove_downloads() -> Result<(), String> {
    wait_for(
        "downloads to remove",
        "/^[\\d.]+ [KMG]B · [\\d,]+ songs?$/.test(document.querySelector('.storage-settings .downloads .muted')?.textContent ?? '') \
            && !document.querySelector('.storage-settings .remove-downloads').disabled",
    )
    .await?;
    click(".storage-settings .remove-downloads").await?;
    wait_for(
        "asked before removing",
        "document.querySelector('.storage-settings .confirm-remove') \
            && document.querySelector('.storage-settings .cancel-remove')",
    )
    .await?;
    shot("06a-remove-downloads").await?;
    click(".storage-settings .cancel-remove").await?;
    wait_for(
        "nothing removed on Cancel",
        "document.querySelector('.storage-settings .remove-downloads') \
            && !/^Nothing/.test(document.querySelector('.offline-local')?.textContent)",
    )
    .await?;
    click(".storage-settings .remove-downloads").await?;
    click(".storage-settings .confirm-remove").await?;
    wait_for(
        "downloads removed, the songs still listed",
        "document.querySelector('.offline-local')?.textContent === 'Nothing downloaded yet' \
            && /^About [\\d.]+ GB at \\d+ kbps$/.test(document.querySelector('.offline-total')?.textContent) \
            && /^0 of [\\d,]+ songs downloaded$/.test(document.querySelector('.offline-settings .sync-status')?.textContent) \
            && document.querySelector('.offline-settings .sync-transfer')?.textContent === 'Not synced yet' \
            && document.querySelector('.storage-settings .remove-downloads').disabled",
    )
    .await?;
    wait_for(
        "a cover cache to clear",
        "!document.querySelector('.storage-settings .clear-cover-cache').disabled",
    )
    .await?;
    click(".storage-settings .clear-cover-cache").await?;
    wait_for(
        "the cover cache cleared",
        "/^0 bytes · /.test(document.querySelector('.storage-settings .cover-cache .muted')?.textContent) \
            && document.querySelector('.storage-settings .clear-cover-cache').disabled",
    )
    .await?;
    shot("06b-downloads-removed").await
}

/// Settings shows the account; Sign out returns to the login form with the
/// server and user kept. (Smoke runs never touch the real keyring or config.)
async fn settings_and_sign_out() -> Result<(), String> {
    if eval::<bool>("return !!document.querySelector('button.back');").await? {
        click("button.back").await?;
    }
    wait_for(
        "library toolbar",
        "document.querySelector('.toolbar .search')",
    )
    .await?;
    click("button[title=Settings]").await?;
    wait_for(
        "settings page",
        "document.querySelector('.account-settings dd')",
    )
    .await?;
    shot("06-settings").await?;
    remove_downloads().await?;
    click(".account-settings button.danger").await?;
    wait_for(
        "login form, server and user kept",
        "document.querySelector('.login form') \
            && document.querySelectorAll('.login input')[0].value !== '' \
            && document.querySelectorAll('.login input')[1].value !== ''",
    )
    .await?;
    shot("07-signed-out").await
}

/// Seeking via the slider: from release on, the elapsed time never shows a time
/// before the target (it used to flick back to the old position).
async fn seek_holds_steady() -> Result<(), String> {
    let target = eval::<u32>(
        "const s = document.querySelector('.seek .slider'); \
         const target = Math.floor(Number(s.max) / 2); \
         s.value = String(target); \
         s.dispatchEvent(new Event('input', {bubbles: true})); \
         s.dispatchEvent(new Event('change', {bubbles: true})); \
         window.__seekSamples = []; \
         const id = setInterval(() => window.__seekSamples.push(\
             document.querySelector('.np-elapsed').textContent), 50); \
         setTimeout(() => clearInterval(id), 1500); \
         return target;",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let samples = eval::<Vec<String>>("return window.__seekSamples;").await?;
    let secs = |t: &str| {
        let (m, s) = t.split_once(':')?;
        Some(m.parse::<u32>().ok()? * 60 + s.parse::<u32>().ok()?)
    };
    let bad: Vec<_> = samples
        .iter()
        .filter(|t| secs(t).is_none_or(|s| s < target || s > target + 3))
        .collect();
    if samples.len() < 10 || !bad.is_empty() {
        return Err(format!(
            "seek to {target}s: jumped to {bad:?} (samples {samples:?})"
        ));
    }
    Ok(())
}

/// A track that fails shows the popup and stops playback; Escape closes it;
/// "Play next" continues with the rest of the queue.
async fn playback_error() -> Result<(), String> {
    use dioxus::prelude::*;
    use player::{Command, PlayerHandle, Track};

    let player = try_consume_context::<PlayerHandle>().ok_or("no player")?;
    let client = try_consume_context::<crate::Session>()
        .and_then(|s| s.peek().clone())
        .ok_or("not logged in")?;
    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let good = now_playing.peek().track.clone().ok_or("nothing playing")?;
    let mut song = good.song.clone();
    song.id = "nytra-smoke-missing-song".into();
    song.title = "Broken".into();
    let broken = Track {
        stream_url: client.stream_url(&song.id).to_string(),
        song,
    };
    let queue = vec![broken, good.clone()];

    player.send(Command::PlayQueue {
        tracks: queue.clone(),
        start: 0,
    });
    wait_for(
        "error popup with the server's explanation, Close focused",
        "document.querySelector('.popup h1')?.textContent === \"Couldn't play Broken\" \
            && document.querySelector('.popup .detail')?.textContent\
                .startsWith(\"The server doesn't have it anymore\") \
            && document.activeElement === document.querySelector('.popup .close') \
            && !!document.querySelector('.popup .play-next')",
    )
    .await?;
    shot("05-error").await?;

    act(
        "document.activeElement.dispatchEvent(\
            new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true})); return true;",
    )
    .await?;
    wait_for(
        "popup closed by Escape",
        "!document.querySelector('.popup')",
    )
    .await?;
    if now_playing.peek().state != player::PlaybackState::Stopped {
        return Err("playback did not stop on error".into());
    }

    player.send(Command::PlayQueue {
        tracks: queue,
        start: 0,
    });
    wait_for(
        "error popup again",
        "document.querySelector('.popup .play-next')",
    )
    .await?;
    click(".popup .play-next").await?;
    let title = serde_json::to_string(&good.song.title).map_err(|e| e.to_string())?;
    wait_for(
        "next track playing",
        &format!(
            "!document.querySelector('.popup') \
                && document.querySelector('.np-text .title')?.textContent === {title} \
                && document.querySelector('.np-elapsed')?.textContent !== '0:00'"
        ),
    )
    .await
}

/// Longest a smoke sync (metadata, then a few songs) may take.
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);

/// No sync is running or has failed: no indicator in the toolbar.
const NO_SYNC: &str = "!document.querySelector('.toolbar .sync-pill')";

/// Like [`wait_for`], for things that take longer than it waits.
async fn wait_until(what: &str, timeout: Duration, cond: &str) -> Result<(), String> {
    let start = std::time::Instant::now();
    let js = format!("return !!({cond});");
    while !eval::<bool>(&js).await? {
        if start.elapsed() > timeout {
            return Err(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("smoke: {:>6} ms  {what}", start.elapsed().as_millis());
    Ok(())
}

/// Refresh keeps going when its page is left (it once stopped, leaving
/// "Refreshing…" stuck), and can be stopped from the toolbar.
async fn refresh_in_background() -> Result<(), String> {
    click("button.back").await?;
    wait_until("no sync running", SYNC_TIMEOUT, NO_SYNC).await?;
    click("button[title='Refresh library']").await?;
    wait_for(
        "refresh under way",
        "/^Refreshing/.test(document.querySelector('.toolbar .sync-pill-label')?.textContent) \
            && document.querySelector('button.spinning[title^=Refreshing]')",
    )
    .await?;
    // Progress, not just a spinner: songs listed of the total, and a ring
    // that fills (on to Saving, which has no measure, if the server is quick).
    wait_for(
        "refresh progress in the toolbar",
        "(/^Refreshing [\\d,]+ \\/ [\\d,]+$/.test(\
                document.querySelector('.toolbar .sync-pill-label')?.textContent) \
            && document.querySelector('.toolbar .progress-ring:not(.indeterminate)[aria-valuenow]')) \
            || document.querySelector('.toolbar .sync-pill-label')?.textContent === 'Saving metadata…'",
    )
    .await?;
    shot("04b-refresh-progress").await?;
    // The longest labels (a five-digit library) fit the pill uncut.
    let cut = eval::<Vec<String>>(
        "const label = document.querySelector('.toolbar .sync-pill-label'); \
         const probe = label.cloneNode(); probe.style.cssText = 'position:absolute;visibility:hidden'; \
         label.after(probe); \
         const room = label.parentElement.clientWidth - (label.offsetLeft - label.parentElement.offsetLeft) \
             - parseFloat(getComputedStyle(label.parentElement).paddingRight); \
         const cut = ['Refreshing 12,345 / 12,345', 'Syncing 12,345 / 12,345', 'Saving metadata…'] \
             .filter(t => { probe.textContent = t; return probe.scrollWidth > room; }) \
             .map(t => `${t} (${probe.scrollWidth} px, room ${room})`); \
         probe.remove(); return cut;",
    )
    .await?;
    if !cut.is_empty() {
        return Err(format!("sync pill labels cut off: {}", cut.join("; ")));
    }
    // The ring and stop button hold still while the text changes.
    // "gone" once the refresh ends (a quick library can finish meanwhile).
    let pill_at = "return ['.sync-pill .progress-ring', '.sync-pill-stop'].map(s => \
        document.querySelector('.toolbar ' + s)?.getBoundingClientRect().left ?? 'gone').join(',');";
    let before = eval::<String>(pill_at).await?;
    wait_for(
        "the refresh's text to change",
        "(() => { const t = document.querySelector('.toolbar .sync-pill-label')?.textContent; \
                const changed = window.__pillText !== undefined && t !== window.__pillText; \
                window.__pillText = t; return changed || !t; })()",
    )
    .await?;
    let after = eval::<String>(pill_at).await?;
    if !after.contains("gone") && after != before {
        return Err(format!(
            "the sync pill moved as its text changed: {before} → {after}"
        ));
    }
    click(".grid .card.album").await?;
    wait_for(
        "album page, refresh still shown",
        "document.querySelector('.tracks tr') \
        && document.querySelector('.toolbar .sync-pill.running')",
    )
    .await?;
    wait_until("refresh finished on another page", SYNC_TIMEOUT, NO_SYNC).await?;

    click("button.back").await?;
    wait_for(
        "library toolbar",
        "document.querySelector(\"button[title='Refresh library']\")",
    )
    .await?;
    click("button[title='Refresh library']").await?;
    wait_for(
        "refresh under way",
        "document.querySelector('.sync-pill-stop')",
    )
    .await?;
    click(".sync-pill-stop").await?;
    wait_for(
        "refresh stopped",
        "!document.querySelector('.toolbar .sync-pill') \
            && !document.querySelector(\"button[title='Refresh library']\").disabled",
    )
    .await
}

/// Picks 96 kbps in Settings, then 128 again (smoke runs keep it in memory,
/// never in the config file), so the sync after runs at the default.
async fn choose_quality() -> Result<(), String> {
    let card = |kbps: u32| format!(".quality-settings .choice-card[data-kbps='{kbps}']");
    let chosen = |kbps: u32| {
        format!(
            "document.querySelector(\"{}\")?.getAttribute('aria-checked') === 'true' \
                && document.querySelectorAll('.quality-settings .choice-card.selected').length === 1 \
                && document.querySelector('.quality-settings header .muted')?.textContent === 'Saved'",
            card(kbps)
        )
    };
    wait_for(
        "128 kbps chosen",
        &format!(
            "document.querySelector(\"{}\")?.getAttribute('aria-checked') === 'true'",
            card(128)
        ),
    )
    .await?;
    click(&card(96)).await?;
    wait_for("96 kbps chosen and saved", &chosen(96)).await?;
    if crate::config::offline().kbps != 96 {
        return Err("choosing 96 kbps didn't change the bitrate syncs use".into());
    }
    shot("05a1-quality").await?;
    click(&card(128)).await?;
    wait_for("128 kbps chosen again", &chosen(128)).await
}

const OFFLINE_SETTINGS_LAYOUT: &str =
    "return ['.offline-settings .sync-now', '.settings-page > section:last-child']
    .map(selector => {
        const {x, y, width, height} = document.querySelector(selector).getBoundingClientRect();
        return [x, y, width, height];
    });";

/// Starts syncing in Settings (smoke runs download only the newest songs, see
/// `offline::sync_options`), waits for it to finish, then opens the newest
/// album and plays it from its files (Opus via `file://`), not the server.
async fn sync_and_play(places: &str) -> Result<(), String> {
    use dioxus::prelude::*;

    wait_for(
        "library toolbar",
        "document.querySelector('.toolbar .search')",
    )
    .await?;
    click("button[title=Settings]").await?;
    wait_for(
        "offline library settings, not synced yet",
        "document.querySelector('.offline-settings .sync-now')?.textContent === 'Sync'",
    )
    .await?;
    shot("05a-offline-settings").await?;
    same_toolbar_places(places, "Settings page").await?;
    choose_quality().await?;
    // First launch: the startup metadata sync may still be listing songs.
    wait_for(
        "sync button enabled",
        "!document.querySelector('.offline-settings .sync-now').disabled \
            && !document.querySelector('.sync-pill')",
    )
    .await?;
    let idle_layout = eval::<[[f64; 4]; 2]>(OFFLINE_SETTINGS_LAYOUT).await?;
    click(".offline-settings .sync-now").await?;
    wait_for(
        "sync indicator in the toolbar",
        "/^(Refreshing…|Saving metadata…|Preparing downloads…|(Refreshing|Syncing) [\\d,]+ \\/ [\\d,]+)$/.test(\
            document.querySelector('.toolbar .sync-pill.running .sync-pill-label')?.textContent) \
            && document.querySelector('.offline-settings .sync-now').disabled \
            && document.querySelector('.offline-settings .stop-sync')",
    )
    .await?;
    shot("05a2-syncing").await?;
    // Status text appearing mustn't push the panel around.
    let syncing_layout = eval::<[[f64; 4]; 2]>(OFFLINE_SETTINGS_LAYOUT).await?;
    if syncing_layout != idle_layout {
        return Err(format!(
            "Settings moved during a sync: {idle_layout:?} → {syncing_layout:?}"
        ));
    }
    // Leaving Settings mustn't stop it (it once did, leaving the pill stuck).
    click("button.back").await?;
    let start = std::time::Instant::now();
    wait_until("sync finished, from the library", SYNC_TIMEOUT, NO_SYNC).await?;
    println!(
        "smoke: {:>6} ms  library synced",
        start.elapsed().as_millis()
    );
    click("button[title=Settings]").await?;
    wait_for(
        "local size of the estimated synced size shown",
        "/^\\d[\\d.]* [KM]B downloaded$/.test(document.querySelector('.offline-local')?.textContent) \
            && /^About [\\d.]+ GB at \\d+ kbps$/.test(document.querySelector('.offline-total')?.textContent) \
            && document.querySelector('.offline-settings .progress') \
            && document.querySelector('.offline-settings .sync-now').textContent === 'Sync'",
    )
    .await?;
    shot("05b-synced").await?;
    let finished_layout = eval::<[[f64; 4]; 2]>(OFFLINE_SETTINGS_LAYOUT).await?;
    if finished_layout != idle_layout {
        return Err(format!(
            "Settings moved after a sync: {idle_layout:?} → {finished_layout:?}"
        ));
    }

    // Stopping: from the toolbar, during the metadata sync that comes first.
    click(".offline-settings .sync-now").await?;
    wait_for(
        "stop button in the toolbar",
        "document.querySelector('.sync-pill-stop')",
    )
    .await?;
    click(".sync-pill-stop").await?;
    wait_for(
        "sync stopped, not failed",
        "!document.querySelector('.sync-pill') \
            && !document.querySelector('.offline-settings .sync-now').disabled \
            && !document.querySelector('.offline-settings .stop-sync') \
            && !/stopped/.test(document.querySelector('.offline-settings .sync-status')?.textContent ?? '')",
    )
    .await?;

    click("button.back").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    // Sorted by Recently Added (toolbar_controls): the newest album, synced first.
    click(".grid .card.album").await?;
    wait_for("track list", "document.querySelector('.tracks tr')").await?;
    wait_for(
        "saved badge on the downloaded track",
        "document.querySelector('.tracks tr:not(.disc) td.saved .saved-badge')",
    )
    .await?;

    act("document.querySelector('.tracks tr:not(.disc)')\
            .dispatchEvent(new MouseEvent('dblclick', {bubbles: true})); return true;")
    .await?;
    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let crate::Position(position) =
        try_consume_context::<crate::Position>().ok_or("no position")?;
    let start = std::time::Instant::now();
    loop {
        let np = now_playing.peek().clone();
        let from_file = np
            .track
            .as_ref()
            .is_some_and(|t| t.stream_url.starts_with("file:///"));
        if from_file
            && np.state == player::PlaybackState::Playing
            && *position.peek() >= Duration::from_secs(1)
        {
            println!(
                "smoke: {:>6} ms  playing the downloaded file",
                start.elapsed().as_millis()
            );
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err(format!(
                "not playing from the downloaded file (state {:?}, file {from_file})",
                np.state
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Fetches a cover through the page as the webview would, bypassing its cache:
/// "<content type> <bytes>", or "<status>" when it fails.
async fn fetch_cover(id: &str, size: u32, album: Option<&str>) -> Result<String, String> {
    let src = format!(
        "{}&nocache={}",
        crate::offline::cover_src(id, size, album),
        crate::catalog::seed()
    );
    let src = serde_json::to_string(&src).map_err(|e| e.to_string())?;
    eval::<String>(&format!(
        "const r = await fetch({src}, {{cache: 'no-store'}}); \
         if (!r.ok) return String(r.status); \
         const b = await r.blob(); return `${{b.type}} ${{b.size}}`;"
    ))
    .await
}

/// The server goes away (the session's client now points at a closed port):
/// the downloaded album still opens, shows its cover from disk at every size
/// (the cover cache emptied first, so only covers kept with downloads remain),
/// plays from its files, and the library says Offline.
/// Returns the session's own client, which it replaces with one that can't
/// reach the server.
async fn offline() -> Result<subsonic::Client, String> {
    use dioxus::prelude::*;

    let mut session = try_consume_context::<crate::Session>().ok_or("no session")?;
    let now_playing = try_consume_context::<Signal<crate::NowPlaying>>().ok_or("no now playing")?;
    let song = now_playing
        .peek()
        .track
        .clone()
        .ok_or("nothing playing")?
        .song;
    let album_id = song.album_id.clone().ok_or("song without an album")?;
    // The app's store is provided below this scope; open the same library.
    let lib = dir().ok_or("no smoke dir")?.join("library");
    let store = library::Store::open(&lib, &lib.join("cache")).map_err(|e| e.to_string())?;
    let cover = store
        .album_cover(&album_id)
        .ok_or("album without a cover")?;
    if store.cover(&cover, library::PINNED_COVER_SIZE).is_none() {
        return Err("the downloaded album's cover wasn't kept".into());
    }

    let real = session.peek().clone().ok_or("signed out")?;
    let mut login = real.login().clone();
    login.server = "http://127.0.0.1:9".into();
    let dead = subsonic::Client::from_login(login).map_err(|e| e.to_string())?;
    session.set(Some(dead));
    let cache = lib.join("cache/covers");
    for entry in std::fs::read_dir(&cache)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        std::fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
    }

    click("button.back").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    click(".grid .card.album").await?;
    wait_for("saved album page", "document.querySelector('.tracks tr')").await?;
    wait_for(
        "saved badge, from the saved library",
        "document.querySelector('.tracks tr:not(.disc) .saved-badge')",
    )
    .await?;
    for size in crate::offline::COVER_SIZES {
        let got = fetch_cover(&cover, size, None).await?;
        if !got.starts_with("image/") {
            return Err(format!("offline cover at {size}px: {got}"));
        }
    }
    // A song's own cover isn't kept, but its album's stands in.
    if let Some(song_cover) = song.cover_art.as_deref().filter(|c| *c != cover) {
        let got = fetch_cover(song_cover, 96, Some(&album_id)).await?;
        if !got.starts_with("image/") {
            return Err(format!("offline song cover: {got}"));
        }
    }
    wait_for(
        "album cover shown",
        "document.querySelector('.album-side img.cover')?.naturalWidth > 0",
    )
    .await?;
    shot("08-offline-album").await?;

    // From a standstill, so it's this album's file that plays.
    let player = try_consume_context::<player::PlayerHandle>().ok_or("no player")?;
    player.send(player::Command::Stop);
    let start = std::time::Instant::now();
    while now_playing.peek().state != player::PlaybackState::Stopped {
        if start.elapsed() > Duration::from_secs(5) {
            return Err("playback didn't stop".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    act("document.querySelector('.tracks tr:not(.disc)')\
            .dispatchEvent(new MouseEvent('dblclick', {bubbles: true})); return true;")
    .await?;
    let crate::Position(position) =
        try_consume_context::<crate::Position>().ok_or("no position")?;
    let start = std::time::Instant::now();
    loop {
        let np = now_playing.peek().clone();
        if np.state == player::PlaybackState::Playing && *position.peek() >= Duration::from_secs(1)
        {
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err(format!("offline playback: state {:?}", np.state));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!(
        "smoke: {:>6} ms  playing offline",
        start.elapsed().as_millis()
    );

    click("button.back").await?;
    // Nothing contacts the server until Refresh, which finds it gone.
    click("button[title='Refresh library']").await?;
    wait_for("Offline badge", "document.querySelector('.offline-badge')").await?;
    // Every album with all its songs downloaded has a badge, and only those.
    let saved = store.saved_albums().map_err(|e| e.to_string())?.len();
    wait_until(
        "saved badges on the albums downloaded",
        Duration::from_secs(5),
        &format!(
            "document.querySelector('.grid.offline') \
                && document.querySelectorAll('.grid .card.album .saved-badge').length === {saved}"
        ),
    )
    .await?;
    println!("smoke:            {saved} album(s) saved");
    shot("08b-offline-library").await?;
    Ok(real)
}

/// Refresh can be pressed: nothing is syncing.
const CAN_REFRESH: &str = "document.querySelector(\"button[title='Refresh library']:not(:disabled)\") \
    && !document.querySelector('.toolbar .sync-pill')";

/// Waits up to `timeout` for `cond` on the offline library.
async fn wait_store(
    what: &str,
    timeout: Duration,
    cond: impl Fn() -> Result<bool, library::Error>,
) -> Result<(), String> {
    let start = std::time::Instant::now();
    while !cond().map_err(|e| e.to_string())? {
        if start.elapsed() > timeout {
            return Err(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("smoke: {:>6} ms  {what}", start.elapsed().as_millis());
    Ok(())
}

/// Favourites while the server can't be reached (as [`offline`] leaves it):
/// a track's heart changes at once, the change is kept (through a Refresh
/// that can't reach the server too) and sent once the server is back. Then
/// the Favourites filter, and the heart changed back, online. Whatever
/// happens, the song ends as it was on the server.
async fn favourites(real: subsonic::Client) -> Result<(), String> {
    use library::StarKind;
    let lib = dir().ok_or("no smoke dir")?.join("library");
    let store = library::Store::open(&lib, &lib.join("cache")).map_err(|e| e.to_string())?;
    let album: String =
        eval("return document.querySelector('.grid .card.album')?.dataset.album ?? '';").await?;
    let mut songs = store
        .album(&album)
        .map_err(|e| e.to_string())?
        .ok_or("the album isn't saved")?
        .song
        .into_iter();
    let song = songs.next().ok_or("an album without songs")?;
    let was = song.starred.is_some();
    // Another favourite keeps the album among favourites whatever this one does.
    let others = songs.any(|s| s.starred.is_some());
    let result = favourites_offline_then_sent(&real, &store, &album, &song.id, was, others).await;
    let restored = real.set_starred(StarKind::Song, &song.id, was).await;
    result?;
    restored.map_err(|e| format!("couldn't put the song back as it was: {e}"))
}

async fn favourites_offline_then_sent(
    real: &subsonic::Client,
    store: &library::Store,
    album: &str,
    song: &str,
    was: bool,
    others: bool,
) -> Result<(), String> {
    use dioxus::prelude::*;
    use library::StarKind;
    let mut session = try_consume_context::<crate::Session>().ok_or("no session")?;
    let heart = "document.querySelector('.tracks tr:not(.disc) .row-favourite')";
    let shows = |on: bool| format!("{heart}?.getAttribute('aria-pressed') === '{on}'");
    let on_server = async || -> Result<bool, String> {
        let a = real.album(album).await.map_err(|e| e.to_string())?;
        Ok(a.song.iter().any(|s| s.id == song && s.starred.is_some()))
    };
    if on_server().await? != was {
        return Err("the saved song's star doesn't match the server's".into());
    }

    click(&format!(".grid .card.album[data-album={album:?}]")).await?;
    wait_for("the first track's heart, as saved", &shows(was)).await?;
    click(".tracks tr:not(.disc) .row-favourite").await?;
    wait_for("the heart changed at once, offline", &shows(!was)).await?;
    wait_store("the change saved, to send", Duration::from_secs(5), || {
        Ok(store.pending_star_count()? == 1 && store.is_starred(StarKind::Song, song)? != was)
    })
    .await?;
    shot("09-favourite-offline").await?;

    // A Refresh that can't reach the server sends nothing and loses nothing.
    click("button.back").await?;
    wait_until("Refresh, offline", SYNC_TIMEOUT, CAN_REFRESH).await?;
    click("button[title='Refresh library']").await?;
    wait_until("the Refresh to fail", SYNC_TIMEOUT, CAN_REFRESH).await?;
    if store.pending_star_count().map_err(|e| e.to_string())? != 1 || on_server().await? != was {
        return Err("a Refresh offline lost or sent the change".into());
    }

    // Back online, Refresh sends it before listing the library, and the
    // listing keeps it.
    session.set(Some(real.clone()));
    // Refresh's handler takes the client as the toolbar last drew it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    click("button[title='Refresh library']").await?;
    wait_store("the change sent, by Refresh", SYNC_TIMEOUT, || {
        Ok(store.pending_star_count()? == 0)
    })
    .await?;
    wait_until("the Refresh to finish", SYNC_TIMEOUT, CAN_REFRESH).await?;
    if on_server().await? == was {
        return Err("the server didn't get the change".into());
    }
    if store
        .is_starred(StarKind::Song, song)
        .map_err(|e| e.to_string())?
        == was
    {
        return Err("the Refresh undid the change".into());
    }

    // Only favourites: the album shows if its song is now starred, or another is.
    eval::<bool>("document.activeElement?.blur(); return true;").await?;
    press_shift("F").await?;
    wait_for(
        "the Favourites filter on",
        "document.querySelector('.favourites-only[aria-pressed=true]')",
    )
    .await?;
    let card = format!("document.querySelector('.grid .card.album[data-album={album:?}]')");
    if was && !others {
        wait_for("favourites without the album", &format!("!{card}")).await?;
    } else {
        wait_for("the album among favourites", &card).await?;
    }
    shot("09b-favourites-filter").await?;
    press_shift("F").await?;
    wait_for(
        "all albums again",
        "document.querySelector('.favourites-only[aria-pressed=false]')",
    )
    .await?;

    // Online, a change goes straight to the server.
    click(&format!(".grid .card.album[data-album={album:?}]")).await?;
    wait_for("the track's heart, as sent", &shows(!was)).await?;
    click(".tracks tr:not(.disc) .row-favourite").await?;
    wait_for("the heart changed back", &shows(was)).await?;
    wait_store(
        "the change saved and sent at once",
        Duration::from_secs(10),
        || Ok(store.is_starred(StarKind::Song, song)? == was && store.pending_star_count()? == 0),
    )
    .await?;
    if on_server().await? != was {
        return Err("the change back didn't reach the server".into());
    }
    click("button.back").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await
}

/// The scripted run: renders offscreen, captures each step, exits non-zero on failure.
pub async fn run() {
    if !headless() {
        reparent_offscreen();
    }
    let result = if std::env::var_os("NYTRA_SMOKE_PERF").is_some() {
        perf::run().await
    } else {
        scenario().await
    };
    if let Err(e) = &result {
        eprintln!("smoke: FAILED: {e}");
        let _ = snapshot("failure").await;
    }
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}
