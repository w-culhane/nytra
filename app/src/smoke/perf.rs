//! `NYTRA_SMOKE_PERF=1`: how the UI holds up while syncs run. Measures the
//! same things idle, during a file sync and during a Refresh, and prints them:
//!
//! - UI thread: round trips from the page into Rust and back (clicks take the
//!   same way, so slow ones mean a stalled UI thread);
//! - opening an album: click to track list, and to its cover;
//! - scrolling the grid: frame gaps;
//! - (idle only) what the toolbar's sync motion costs scrolling.
//!
//! Database lock waits are logged by the library (`RUST_LOG=library::lock=debug`).
//! Run it with a sync big enough to last, e.g.:
//!
//!   NYTRA_SMOKE_PERF=1 NYTRA_SMOKE_SYNC_LIMIT=60 NYTRA_SMOKE_TIMEOUT=400 \
//!     RUST_LOG=info,library::lock=debug scripts/with-env.sh scripts/smoke.sh perf
//!
//! `NYTRA_SMOKE_PERF=scroll` only scrolls the grid; `NYTRA_SMOKE_PERF=grid`
//! measures the album grid at larger library sizes (see [`grid`]):
//!
//!   NYTRA_SMOKE_PERF=grid NYTRA_SMOKE_ALBUMS=5000,20000 NYTRA_SMOKE_TIMEOUT=500 \
//!     RUST_LOG=warn scripts/with-env.sh scripts/smoke.sh grid

use std::time::{Duration, Instant};

use super::{
    NO_SYNC, OFFLINE_SETTINGS_LAYOUT, SYNC_TIMEOUT, act, click, eval, wait_for, wait_until,
};

/// Albums opened so far: each measurement opens ones not opened before, so
/// nothing comes from a cache.
static NEXT_ALBUM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn stats(mut ms: Vec<f64>) -> String {
    if ms.is_empty() {
        return "no samples".into();
    }
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
    format!(
        "p50 {:>6.1}  p95 {:>6.1}  max {:>6.1} ms  (n={})",
        at(0.5),
        at(0.95),
        ms[ms.len() - 1],
        ms.len()
    )
}

/// Round trips into Rust and back, measured from Rust.
async fn ui_thread() -> Result<String, String> {
    let mut ms = Vec::new();
    for _ in 0..40 {
        let start = Instant::now();
        eval::<bool>("return true;").await?;
        ms.push(start.elapsed().as_secs_f64() * 1000.0);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(stats(ms))
}

/// Opens three albums not opened before: click to tracks, and to the cover.
async fn open_albums() -> Result<(String, String), String> {
    let (mut tracks, mut covers) = (Vec::new(), Vec::new());
    for _ in 0..3 {
        let n = NEXT_ALBUM.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // From the page: click, then wait for the track list, then the cover.
        let [t, c] = eval::<[f64; 2]>(&format!(
            "const cards = document.querySelectorAll('.grid .card.album'); \
             const card = cards[{n} * 7 % cards.length]; card.scrollIntoView(); \
             const until = cond => new Promise(done => {{ const t = () => cond() ? done() \
                 : setTimeout(t, 4); t(); }}); \
             const t0 = performance.now(); card.click(); \
             await until(() => document.querySelector('.tracks tr')); \
             const tracks = performance.now() - t0; \
             await until(() => {{ const i = document.querySelector('.album-side img.cover'); \
                 return !i || (i.complete && i.naturalWidth > 0); }}); \
             return [tracks, performance.now() - t0];"
        ))
        .await?;
        tracks.push(t);
        covers.push(c);
        click("button.back").await?;
        wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    }
    Ok((stats(tracks), stats(covers)))
}

/// Scrolls the grid in steps, one per frame: the gaps between frames.
async fn scroll_grid() -> Result<String, String> {
    let frames = eval::<Vec<f64>>(
        "const page = document.querySelector('main.page'); \
         const frame = () => new Promise(r => requestAnimationFrame(r)); \
         const gaps = []; let last = performance.now(); \
         for (let i = 0; i < 40; i++) { \
             page.scrollTop += 120; await frame(); \
             const now = performance.now(); gaps.push(now - last); last = now; } \
         page.scrollTop = 0; \
         return gaps;",
    )
    .await?;
    Ok(stats(frames))
}

/// Scrolls the whole grid, top to bottom, `step` px a frame (a wheel or
/// touchpad scroll): frame gaps, how many were janky (over 25 ms), and how
/// long the trip took.
async fn scroll_whole_grid(step: u32) -> Result<String, String> {
    let [n, slow, ms, height] = eval::<[f64; 4]>(&format!(
        "const page = document.querySelector('main.page'); page.scrollTop = 0; \
         const frame = () => new Promise(r => requestAnimationFrame(r)); \
         await frame(); \
         const gaps = []; const t0 = performance.now(); let last = t0; \
         while (page.scrollTop + page.clientHeight < page.scrollHeight - 1) {{ \
             page.scrollTop += {step}; await frame(); \
             const now = performance.now(); gaps.push(now - last); last = now; }} \
         window.__gaps = gaps; \
         return [gaps.length, gaps.filter(g => g > 25).length, last - t0, page.scrollHeight];"
    ))
    .await?;
    let gaps = eval::<Vec<f64>>("return window.__gaps;").await?;
    Ok(format!(
        "{}  janky {slow:.0}/{n:.0}, {:.1} s for {height:.0} px",
        stats(gaps),
        ms / 1000.0
    ))
}

/// `NYTRA_SMOKE_PERF=scroll`: only scrolling the whole grid, idle, right
/// after the library shows (covers not loaded yet), then again.
async fn scroll_only() -> Result<(), String> {
    wait_for("login form", "document.querySelector('.login form')").await?;
    click(".login button[type=submit]").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    wait_until("first metadata sync done", SYNC_TIMEOUT, NO_SYNC).await?;
    let cards =
        eval::<f64>("return Number(document.querySelector('.grid-window').dataset.count);").await?;
    println!("perf: {cards} albums");
    for (what, step) in [
        ("first, 100 px", 100),
        ("again, 100 px", 100),
        ("again, 400 px", 400),
    ] {
        let (cpu_before, wall) = (cpu_times(), Instant::now());
        let r = scroll_whole_grid(step).await?;
        let wall = wall.elapsed().as_secs_f64() * 1000.0;
        let cpu: Vec<String> = cpu_times()
            .into_iter()
            .map(|(name, ms)| {
                let used = ms - cpu_before.get(&name).copied().unwrap_or(0.0);
                format!("{name} {:.0}%", used / wall * 100.0)
            })
            .collect();
        println!("perf: whole grid, {what:<14} {r}");
        println!("perf:   cpu {}", cpu.join(", "));
    }
    Ok(())
}

/// `NYTRA_SMOKE_PERF=grid`: how the album grid copes as the library grows.
/// After the real library, it's repeated up to each size in
/// `NYTRA_SMOKE_ALBUMS` (comma-separated; default 5000,20000): copies with
/// new ids and the same names and covers. At each size:
///
/// - showing the grid (coming back from Settings: every card made anew);
/// - searching ("e", most albums still match) and clearing the search;
/// - reversing the order (every card moves), and back;
/// - an album's saved badge appearing (as during a file sync);
/// - scrolling, from halfway down;
/// - memory, this process and WebKit's.
///
/// Times run from the change to the first frame after the page last
/// changed. Copies can't be opened (their ids are made up).
async fn grid() -> Result<(), String> {
    use crate::catalog::Catalog;
    use dioxus::prelude::{ReadableExt, WritableExt};
    use std::sync::Arc;

    wait_for("login form", "document.querySelector('.login form')").await?;
    click(".login button[type=submit]").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    wait_until("first metadata sync done", SYNC_TIMEOUT, NO_SYNC).await?;
    let shell = super::shell()?;
    let real = shell
        .run(|s| match &*s.catalog.peek() {
            Catalog::Ready(albums) => Some(Arc::clone(albums)),
            _ => None,
        })
        .ok_or("library not shown")?;
    let sizes: Vec<usize> = std::env::var("NYTRA_SMOKE_ALBUMS")
        .unwrap_or_else(|_| "5000,20000".into())
        .split(',')
        .map(|n| {
            n.trim()
                .parse()
                .map_err(|_| format!("NYTRA_SMOKE_ALBUMS: bad size {n:?}"))
        })
        .collect::<Result<_, _>>()?;
    eval::<bool>(SETTLE_JS).await?;
    for n in std::iter::once(real.len()).chain(sizes) {
        // Away from the grid, so the new library makes it whole.
        click("button[title=Settings]").await?;
        wait_for("Settings", "document.querySelector('.offline-settings')").await?;
        let albums: Vec<subsonic::Album> = (0..n)
            .map(|i| {
                let mut a = real[i % real.len()].clone();
                if i >= real.len() {
                    a.id = format!("{}~{}", a.id, i / real.len());
                }
                a
            })
            .collect();
        shell.run(|mut s| s.catalog.set(Catalog::Ready(Arc::new(albums))));
        let rss_before = rss_mb();

        // Albums in the grid (only those near the view are on the page), once
        // some are on it.
        const COUNT: &str = "(document.querySelector('.grid .card.album') \
            ? Number(document.querySelector('.library:not(.away) .grid-window')?.dataset.count) : -1)";
        const SEARCH: &str = "const i = document.querySelector('.toolbar .search input'); \
             i.value = Q; i.dispatchEvent(new Event('input', { bubbles: true }));";
        const FIRST: &str = "document.querySelector('.grid .card.album')?.dataset.album";
        let show = settle(
            "document.querySelector(\"button[title=Settings]\").click()",
            &format!("{COUNT} === {n}"),
        )
        .await?;
        // When it showed (the app's render can come after).
        let show_at = eval::<f64>("return window.__met - window.__t0;").await?;
        let search = settle(&SEARCH.replace("Q", "'e'"), &format!("{COUNT} !== {n}")).await?;
        let shown = eval::<f64>(&format!("return {COUNT};")).await?;
        let clear = settle(&SEARCH.replace("Q", "''"), &format!("{COUNT} === {n}")).await?;
        let mut sort = Vec::new();
        for _ in 0..2 {
            let first = eval::<String>(&format!("return {FIRST};")).await?;
            sort.push(
                settle(
                    "document.querySelector('.sort-direction').click()",
                    &format!(
                        "{FIRST} !== {}",
                        serde_json::to_string(&first).unwrap_or_default()
                    ),
                )
                .await?,
            );
        }
        let badge = saved_badge(shell).await?;
        let back = back_from_album().await?;
        let scroll = scroll_from_middle().await?;
        // The same rows again: their cards drawn, so at their real size.
        let again = scroll_from_middle().await?;
        let card = eval::<f64>(
            "return document.querySelector('.grid .card.album').getBoundingClientRect().height;",
        )
        .await?;
        println!("perf: --- {n} albums");
        println!(
            "perf: show grid              {show_at:>7.1} ms shown (page settled {show:.0} ms)"
        );
        println!("perf: search \"e\" ({shown:.0} shown) {search:>7.1} ms");
        println!("perf: clear search           {clear:>7.1} ms");
        println!(
            "perf: reverse order          {:>7.1} ms, back {:.1} ms",
            sort[0], sort[1]
        );
        println!("perf: a saved badge appears  {badge:>7.1} ms");
        println!("perf: back from an album     {back}");
        println!("perf: ui round trip          {}", ui_thread().await?);
        println!("perf: scroll                 {scroll}");
        println!("perf: scroll the same again  {again}");
        println!("perf: (a card is {card:.0} px tall)");
        println!(
            "perf: memory (MB)            before showing {rss_before}, now {}",
            rss_mb()
        );
    }
    Ok(())
}

/// `window.__settle(act, cond)`: runs `act`, waits for `cond`, then for the
/// page to stop changing; `window.__settled` is then the first frame after
/// its last change (`performance.now()`), or -1 if `cond` never came true,
/// and `window.__met` the frame `cond` was first true in (the next one, if
/// `act` made it true: drawn then).
/// Started without awaiting it, and read separately: an eval whose result
/// is lost (WORKAROUND(dioxus-eval-gc) in smoke.rs) can't be run again, as
/// it acts.
const SETTLE_JS: &str = "window.__settle = async (act, cond) => { \
    window.__settled = null; window.__met = null; \
    let last = performance.now(); \
    const mo = new MutationObserver(() => { last = performance.now(); }); \
    mo.observe(document.body, { childList: true, subtree: true, attributes: true, characterData: true }); \
    const frame = () => new Promise(r => requestAnimationFrame(r)); \
    const t0 = window.__t0 = performance.now(); \
    act(); \
    let waited = false; \
    while (!cond()) { \
        await frame(); waited = true; \
        if (performance.now() - t0 > 60000) { mo.disconnect(); window.__settled = -1; return; } } \
    if (!waited) await frame(); \
    window.__met = performance.now(); \
    let quiet = 0, at = performance.now(); \
    while (quiet < 3) { \
        const before = last; await frame(); \
        if (last !== before) quiet = 0; else if (quiet++ === 0) at = performance.now(); } \
    mo.disconnect(); window.__settled = at; }; \
    return true;";

/// Starts `window.__settle` and returns when the page settled
/// (`performance.now()`).
async fn settled(act: &str, cond: &str) -> Result<f64, String> {
    let js = format!(
        "window.__settled = null; window.__settle(() => {{ {act} }}, () => ({cond})); return true;"
    );
    super::act(&js).await?;
    settled_result(cond).await
}

/// Milliseconds from `act` to the page settling with `cond` true.
async fn settle(act: &str, cond: &str) -> Result<f64, String> {
    let t0 = eval::<f64>("return performance.now();").await?;
    // `act` runs inside __settle; its own start is a moment after t0.
    Ok(settled(act, cond).await? - t0)
}

/// Marks the first album in view as saved, as a file sync does, and waits
/// for its badge; then unmarks it. From just before the change.
async fn saved_badge(shell: super::ShellSignals) -> Result<f64, String> {
    use dioxus::prelude::{ReadableExt, WritableExt};
    let id = eval::<String>(
        "return [...document.querySelectorAll('.grid .card.album')] \
             .find(c => !c.querySelector('.saved-badge'))?.dataset.album ?? '';",
    )
    .await?;
    if id.is_empty() {
        return Err("every album is saved".into());
    }
    let card = format!(
        "document.querySelector('.grid .card[data-album=' + CSS.escape({}) + '] .saved-badge')",
        serde_json::to_string(&id).map_err(|e| e.to_string())?
    );
    let was = shell.run(|s| s.saved.peek().clone());
    let mut with = (*was).clone();
    with.insert(id);
    // Watches first (doing nothing; it can be run again), then changes the
    // set from here.
    eval::<bool>(&format!(
        "window.__settled = null; window.__settle(() => {{}}, () => !!{card}); return true;"
    ))
    .await?;
    let start = eval::<f64>("return performance.now();").await?;
    shell.run(|mut s| s.saved.set(std::sync::Arc::new(with)));
    let at = settled_result(&card).await?;
    shell.run(|mut s| s.saved.set(was));
    Ok(at - start)
}

/// Waits for a `__settle` already started.
async fn settled_result(what: &str) -> Result<f64, String> {
    for _ in 0..1200 {
        if let Some(at) = eval::<Option<f64>>("return window.__settled;").await? {
            return if at < 0.0 {
                Err(format!("timed out: {what}"))
            } else {
                Ok(at)
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("timed out: {what}"))
}

/// Opens an album (a real one, a little way down the grid) and goes back:
/// how long until the grid shows with the covers in view (from the frame
/// that's true in), whether the album is where it was, and how long until
/// the page stops changing (the app's render of it can come after).
async fn back_from_album() -> Result<String, String> {
    // A real album (copies can't be opened) in view, a way down, once the
    // window there is rendered.
    let id = eval::<String>(
        "const page = document.querySelector('main.page'); page.scrollTop = 2000; \
         const top = page.getBoundingClientRect().top; \
         let card; \
         for (let i = 0; i < 120 && !card; i++) { \
             await new Promise(r => requestAnimationFrame(r)); \
             card = [...document.querySelectorAll('.grid .card.album')].find(c => \
                 c.getBoundingClientRect().top >= top && !c.dataset.album.includes('~')); } \
         if (!card) return ''; \
         window.__backTo = [page.scrollTop, card.getBoundingClientRect().top - top]; \
         return card.dataset.album;",
    )
    .await?;
    if id.is_empty() {
        return Err("no album to open in view".into());
    }
    let card = format!(
        "document.querySelector('.grid .card[data-album=' + CSS.escape({}) + ']')",
        serde_json::to_string(&id).map_err(|e| e.to_string())?
    );
    act(&format!("{card}.click();")).await?;
    wait_for("the album page", "document.querySelector('.tracks tr')").await?;
    // Covers in view loaded, as the smoke run's IMAGES_LOADED.
    let t0 = eval::<f64>("return performance.now();").await?;
    let settled = settled(
        "document.querySelector('button.back').click()",
        &format!("{card} && {}", super::IMAGES_LOADED),
    )
    .await?
        - t0;
    let shown = eval::<f64>("return window.__met;").await? - t0;
    let [scroll_top, card_top] = eval::<[f64; 2]>(&format!(
        "const page = document.querySelector('main.page'); \
         return [page.scrollTop, {card}.getBoundingClientRect().top - page.getBoundingClientRect().top];"
    ))
    .await?;
    let [was_scroll, was_top] = eval::<[f64; 2]>("return window.__backTo;").await?;
    let place = if (card_top - was_top).abs() <= 2.0 {
        "in place".to_owned()
    } else {
        format!("moved: scrolled {scroll_top:.0} px, not {was_scroll:.0}")
    };
    eval::<bool>("document.querySelector('main.page').scrollTop = 0; return true;").await?;
    Ok(format!(
        "{shown:>7.1} ms to the covers shown, {place} (page settled {settled:.0} ms)"
    ))
}

/// From halfway down the grid, 60 frames 400 px apart: frame gaps, and the
/// CPU time this process and WebKit's took a frame (what the frame rate
/// could be, past the display's 60 a second).
async fn scroll_from_middle() -> Result<String, String> {
    let cpu_before = cpu_times();
    let [n, slow] = eval::<[f64; 2]>(
        "const page = document.querySelector('main.page'); \
         const frame = () => new Promise(r => requestAnimationFrame(r)); \
         page.scrollTop = page.scrollHeight / 2; await frame(); await frame(); \
         const gaps = []; let last = performance.now(); \
         const blank = () => { const v = page.getBoundingClientRect(); \
             return [...document.querySelectorAll('.grid .card')].filter(c => { \
                 const r = c.getBoundingClientRect(); if (r.bottom <= v.top || r.top >= v.bottom) return false; \
                 const i = c.querySelector('img.cover'); return i && !(i.complete && i.naturalWidth > 0); }).length; }; \
         let blankFrames = 0; \
         for (let i = 0; i < 60; i++) { \
             page.scrollTop += 400; await frame(); \
             const now = performance.now(); gaps.push(now - last); last = now; \
             if (blank()) blankFrames++; } \
         const stop = performance.now(); \
         while (blank() && performance.now() - stop < 5000) await frame(); \
         window.__blank = [blankFrames, performance.now() - stop]; \
         page.scrollTop = 0; window.__gaps = gaps; \
         return [gaps.length, gaps.filter(g => g > 25).length];",
    )
    .await?;
    let cpu_after = cpu_times();
    let gaps = eval::<Vec<f64>>("return window.__gaps;").await?;
    let [blank_frames, settle_ms] = eval::<[f64; 2]>("return window.__blank;").await?;
    let used = |name: Option<&str>| -> f64 {
        cpu_after
            .iter()
            .filter(|(k, _)| name.is_none_or(|n| k.as_str() == n))
            .map(|(k, ms)| ms - cpu_before.get(k).copied().unwrap_or(0.0))
            .sum::<f64>()
            / n.max(1.0)
    };
    Ok(format!(
        "{}  janky {slow:.0}/{n:.0}, cpu {:.1} ms a frame (WebKit {:.1}); \
         covers missing in view {blank_frames:.0}/{n:.0} frames, all drawn {settle_ms:.0} ms after",
        stats(gaps),
        used(None),
        used(Some("WebKitWebProces"))
    ))
}

/// Resident memory (MB) of this process and every process under it, by name.
fn rss_mb() -> String {
    let mut by_name = std::collections::BTreeMap::<String, u64>::new();
    for (pid, _, name, _) in our_procs() {
        let kb = std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|s| {
                let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
                line.split_whitespace().nth(1)?.parse::<u64>().ok()
            })
            .unwrap_or(0);
        *by_name.entry(name).or_insert(0) += kb;
    }
    by_name
        .into_iter()
        .map(|(name, kb)| format!("{name} {}", kb / 1024))
        .collect::<Vec<_>>()
        .join(", ")
}

/// CPU time (ms) of this process and every process under it (WebKit's), by name.
fn cpu_times() -> std::collections::BTreeMap<String, f64> {
    let mut by_name = std::collections::BTreeMap::new();
    for (_, _, name, ms) in our_procs() {
        *by_name.entry(name).or_insert(0.0) += ms;
    }
    by_name
}

/// This process and every process under it: (pid, ppid, name, CPU ms).
fn our_procs() -> Vec<(u32, u32, String, f64)> {
    let me = std::process::id();
    let mut procs = Vec::new(); // (pid, ppid, name, cpu ms)
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // "pid (name) state ppid … utime stime" (fields 14 and 15, in ticks).
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let name = stat[open + 1..close].to_owned();
        let rest: Vec<&str> = stat[close + 2..].split(' ').collect();
        let num = |i: usize| {
            rest.get(i)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        // rest[0] is the state, so field n is rest[n - 3]; 100 ticks a second.
        procs.push((pid, num(1) as u32, name, (num(11) + num(12)) * 10.0));
    }
    let mut ours = std::collections::BTreeSet::from([me]);
    loop {
        let before = ours.len();
        for (pid, ppid, ..) in &procs {
            if ours.contains(ppid) {
                ours.insert(*pid);
            }
        }
        if ours.len() == before {
            break;
        }
    }
    procs.retain(|(pid, ..)| ours.contains(pid));
    procs
}

async fn measure(phase: &str) -> Result<(), String> {
    let (cpu_before, wall) = (cpu_times(), Instant::now());
    let ui = ui_thread().await?;
    let (tracks, cover) = open_albums().await?;
    let frames = scroll_grid().await?;
    let wall = wall.elapsed().as_secs_f64() * 1000.0;
    let cpu: Vec<String> = cpu_times()
        .into_iter()
        .map(|(name, ms)| {
            let used = ms - cpu_before.get(&name).copied().unwrap_or(0.0);
            format!("{name} {:.0}%", used / wall * 100.0)
        })
        .collect();
    println!("perf: --- {phase}");
    println!("perf: cpu                    {}", cpu.join(", "));
    println!("perf: ui thread round trip   {ui}");
    println!("perf: album: tracks shown    {tracks}");
    println!("perf: album: cover shown     {cover}");
    println!("perf: grid scroll frames     {frames}");
    Ok(())
}

/// The toolbar's sync motion while scrolling, with the app's own styles: a
/// ring updated every 250 ms (as a busy sync would), the turning ring (no
/// measure yet), the spinning Refresh icon; and, for comparison, motion on
/// every frame, which costs WebKit a repaint per frame.
async fn toolbar_motion_costs() -> Result<(), String> {
    // (what, the ring's classes or no ring, Refresh spinning, extra CSS)
    for (what, ring, spinning, css) in [
        ("no motion", None, false, ""),
        ("ring updating", Some("progress-ring"), false, ""),
        (
            "ring turning",
            Some("progress-ring indeterminate"),
            false,
            "",
        ),
        ("refresh spinning", None, true, ""),
        (
            "every frame (compare)",
            Some("progress-ring"),
            false,
            "#perf-ring { animation: spin-ring 1s linear infinite; }",
        ),
    ] {
        eval::<bool>(&format!(
            "const ring = {}; \
             if (ring) document.querySelector('.toolbar .status-slot').insertAdjacentHTML('beforeend', \
                 `<svg id=\"perf-ring\" class=\"${{ring}}\" viewBox=\"0 0 16 16\" width=\"14\" \
                 height=\"14\"><circle class=\"track\" cx=\"8\" cy=\"8\" r=\"6\"/><circle \
                 class=\"arc\" cx=\"8\" cy=\"8\" r=\"6\" stroke-dasharray=\"0 37.7\"/></svg>`); \
             if ({spinning}) document.querySelector(\"button[title='Refresh library']\") \
                 .classList.add('spinning'); \
             const s = document.createElement('style'); s.id = 'perf-ab'; s.textContent = {}; \
             document.head.append(s); \
             let n = 0; window.__perfTick = setInterval(() => \
                 document.querySelector('#perf-ring:not(.indeterminate) .arc')?.setAttribute( \
                     'stroke-dasharray', `${{(n = (n + 1) % 40) * 0.94}} 37.7`), 250); \
             return true;",
            serde_json::to_string(&ring).map_err(|e| e.to_string())?,
            serde_json::to_string(css).map_err(|e| e.to_string())?
        ))
        .await?;
        let a = scroll_grid().await?;
        let b = scroll_grid().await?;
        println!("perf: {what:<22} {a}");
        println!("perf: {:<22} {b}", "");
        eval::<bool>(
            "clearInterval(window.__perfTick); document.getElementById('perf-ring')?.remove(); \
             document.querySelector(\"button[title='Refresh library']\").classList.remove('spinning'); \
             document.getElementById('perf-ab').remove(); return true;",
        )
        .await?;
    }
    Ok(())
}

/// For 2 s, without scrolling: when the Refresh icon's turn changes, frame
/// to frame (12 steps a second should be 83 ms apart), and the frame gaps.
async fn spinner_steps() -> Result<String, String> {
    let [steps, frames] = eval::<[Vec<f64>; 2]>(
        "const icon = document.querySelector('.icon-button.spinning .icon'); \
         if (!icon) return [[], []]; \
         const frame = () => new Promise(r => requestAnimationFrame(r)); \
         const steps = [], frames = []; \
         let t0 = performance.now(), last = t0, lastStep = t0, \
             was = getComputedStyle(icon).transform; \
         while (performance.now() - t0 < 2000) { \
             await frame(); const now = performance.now(); frames.push(now - last); last = now; \
             const tf = getComputedStyle(icon).transform; \
             if (tf !== was) { steps.push(now - lastStep); lastStep = now; was = tf; } } \
         return [steps.slice(1), frames];",
    )
    .await?;
    Ok(format!(
        "steps {}\nperf:   frames {}",
        stats(steps),
        stats(frames)
    ))
}

/// Logs in (fresh library: a metadata sync runs first), then measures idle,
/// during a file sync, and during a Refresh.
pub(super) async fn run() -> Result<(), String> {
    match std::env::var("NYTRA_SMOKE_PERF").as_deref() {
        Ok("scroll") => return scroll_only().await,
        Ok("grid") => return grid().await,
        _ => {}
    }
    wait_for("login form", "document.querySelector('.login form')").await?;
    click(".login button[type=submit]").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    wait_until("first metadata sync done", SYNC_TIMEOUT, NO_SYNC).await?;
    measure("idle").await?;
    eval::<bool>(
        "document.querySelector(\"button[title='Refresh library']\").classList.add('spinning'); \
         return true;",
    )
    .await?;
    println!("perf: spinner, idle          {}", spinner_steps().await?);
    eval::<bool>(
        "document.querySelector(\"button[title='Refresh library']\").classList.remove('spinning'); \
         return true;",
    )
    .await?;
    toolbar_motion_costs().await?;

    click("button[title=Settings]").await?;
    wait_for(
        "visible empty download bars",
        &format!(
            "(() => {{ \
                const bars = Array.from(document.querySelectorAll('.sync-track-progress')); \
                return bars.length === {} && bars.every(bar => \
                    bar.clientWidth > 0 && getComputedStyle(bar).visibility === 'visible' \
                    && bar.getAttribute('aria-hidden') === 'true' && bar.querySelector('.bar').clientWidth === 0); \
            }})()",
            crate::offline::SYNC_PARALLEL
        ),
    )
    .await?;
    let idle_layout = eval::<[[f64; 4]; 2]>(OFFLINE_SETTINGS_LAYOUT).await?;
    click(".offline-settings .sync-now").await?;
    wait_until(
        "partially filled song progress bar",
        SYNC_TIMEOUT,
        "/^Syncing/.test(document.querySelector('.sync-pill-label')?.textContent) \
         && Array.from(document.querySelectorAll('.sync-track-progress')).some(bar => { \
             const pct = Number(bar.getAttribute('aria-valuenow')); \
             const width = parseFloat(bar.querySelector('.bar').style.width); \
             return bar.getAttribute('aria-label') && pct > 0 && pct < 100 && width > 0 && width < 100; \
         }) \
         && /songs downloaded.*skipped.*remaining/.test(document.querySelector('.sync-status')?.textContent) \
         && document.querySelector('.sync-transfer')?.textContent",
    )
    .await?;
    let downloading_layout = eval::<[[f64; 4]; 2]>(OFFLINE_SETTINGS_LAYOUT).await?;
    if downloading_layout != idle_layout {
        return Err(format!(
            "Settings moved during downloads: {idle_layout:?} → {downloading_layout:?}"
        ));
    }
    click("button[title=Settings]").await?;
    wait_for("album grid", "document.querySelector('.grid .card.album')").await?;
    measure("during a file sync").await?;
    let still = eval::<bool>(
        "return /^Syncing/.test(document.querySelector('.sync-pill-label')?.textContent);",
    )
    .await?;
    println!("perf: (file sync still running at the end: {still})");
    if eval::<bool>("return !!document.querySelector('.sync-pill-stop');").await? {
        click(".sync-pill-stop").await?;
    }
    wait_until("file sync stopped", SYNC_TIMEOUT, NO_SYNC).await?;

    click("button[title='Refresh library']").await?;
    wait_for(
        "refresh under way",
        "document.querySelector('.toolbar .sync-pill.running')",
    )
    .await?;
    println!("perf: spinner, Refresh       {}", spinner_steps().await?);
    measure("during a Refresh").await?;
    let still =
        eval::<bool>("return !!document.querySelector('.toolbar .sync-pill.running');").await?;
    println!("perf: (Refresh still running at the end: {still})");
    Ok(())
}
