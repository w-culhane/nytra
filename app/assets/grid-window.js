// The album grid, a window at a time. With every album on the page, each
// scrolled frame and each return to the library cost work for all of them
// (at 5,000 albums, 37 ms of CPU a frame, and seconds to show the grid). Now
// only the rows in view, and a screen of them either side, are rendered:
// this measures the grid (its columns, a row's height), keeps the space every
// row takes (the window's height, the grid's padding above the first album
// rendered) and tells the app (views.rs, AlbumGrid) which albums to render
// whenever that changes, in steps of a few rows.
//
// It also keeps your place: when the columns change (the queue panel opening,
// the window resizing), the album first in view stays there; and while an
// album or Settings is shown in the library's place, the library is kept,
// hidden, and the page is put back where it was when it returns.
(() => {
  // Screens of rows rendered above and below the view, and the step the
  // window moves in (rows), so scrolling re-renders now and then.
  const OVERSCAN = 1;
  const STEP = 4;

  const grid = window.__grid = {
    sink: null, sent: null,
    cols: 0, rowH: 0, gap: 0, count: 0,
  };
  let saved = 0; // the library's scroll position, kept while it's away
  let library = null; // the .library element seen, and whether it was away
  let away = false;
  let anchor = null; // { index, offset }: the first row in view, its top from the page's top

  // Covers the grid has shown lately, kept loaded: WebKit lets an image go
  // once nothing on the page shows it, so a card scrolled out of the window
  // and back again had to load its cover anew, blank meanwhile.
  const KEEP = 600;
  const kept = new Map(); // src → Image, least recently shown first
  const keep = src => {
    let img = kept.get(src);
    if (img) kept.delete(src);
    else {
      img = new Image();
      img.src = src;
    }
    kept.set(src, img);
    if (kept.size > KEEP) kept.delete(kept.keys().next().value);
  };
  const keepCovers = records => {
    for (const r of records) {
      for (const n of r.addedNodes) {
        if (n.nodeType !== 1 || !n.closest('.grid-window')) continue;
        for (const img of n.matches('img.cover') ? [n] : n.querySelectorAll('img.cover')) {
          if (!img.src) continue;
          if (img.complete && img.naturalWidth) keep(img.src);
          else img.addEventListener('load', () => keep(img.src), { once: true });
        }
      }
    }
  };

  const page = () => document.querySelector('main.page');
  // The shown grid's window: none while away, loading or with nothing found.
  const shownWindow = () => document.querySelector('.library:not(.away) .grid-window');

  // Where the window starts in the page's content.
  const topOf = (p, w) => w.getBoundingClientRect().top - p.getBoundingClientRect().top + p.scrollTop;

  // The first row in view: its first album, and its top from the page's top.
  const remember = (p, w) => {
    if (!grid.rowH) return;
    const top = topOf(p, w);
    const row = Math.max(0, Math.floor((p.scrollTop - top) / grid.rowH));
    anchor = { index: row * grid.cols, offset: top + row * grid.rowH - p.scrollTop };
  };

  // The albums to render: the rows in view and OVERSCAN screens either side,
  // rounded out to STEP rows. Sent only when they change.
  const report = () => {
    const p = page(), w = shownWindow();
    if (!grid.sink || !p || !w || !grid.cols || !grid.rowH) return;
    const y = p.scrollTop - topOf(p, w);
    const screen = p.clientHeight;
    const from = Math.max(0, y - screen * OVERSCAN);
    const to = y + screen * (1 + OVERSCAN);
    const firstRow = Math.floor(from / grid.rowH / STEP) * STEP;
    const endRow = Math.ceil(to / grid.rowH / STEP) * STEP;
    const first = firstRow * grid.cols;
    const count = Math.max(0, endRow - firstRow) * grid.cols;
    if (grid.sent && grid.sent.first === first && grid.sent.count === count) return;
    grid.sent = { first, count };
    grid.sink({ first, count });
  };

  // Measures the grid, sizes the window and the space above what's
  // rendered, keeps the first row in view in place if the rows changed, and
  // reports what to render.
  const update = () => {
    const p = page(), w = shownWindow();
    if (!p || !w) return;
    const g = w.firstElementChild;
    const style = getComputedStyle(g);
    const cols = style.gridTemplateColumns.split(' ').length;
    const gap = parseFloat(style.rowGap) || 0;
    const card = g.firstElementChild;
    // Every card is as tall as the others (main.css fixes the caption's lines).
    const rowH = card ? card.getBoundingClientRect().height + gap : grid.rowH;
    if (!cols || !rowH) return;
    const reflowed = grid.cols && (cols !== grid.cols || Math.abs(rowH - grid.rowH) > 0.01);
    Object.assign(grid, { cols, rowH, gap, count: Number(w.dataset.count) || 0 });
    const rows = Math.ceil(grid.count / cols);
    // Written only when they change: this runs on every render of the app.
    const height = `${Math.max(0, rows * rowH - gap)}px`;
    if (w.style.height !== height) w.style.height = height;
    const first = Number(g.dataset.first) || 0;
    const above = `${Math.floor(first / cols) * rowH}px`;
    if (g.style.paddingTop !== above) g.style.paddingTop = above;
    // Setting scrollTop at all stops a scroll under way (a smooth wheel
    // scroll), so only when it's off. At the top, the top stays.
    if (reflowed && anchor && p.scrollTop > 0) {
      const want = topOf(p, w) + Math.floor(anchor.index / cols) * rowH - anchor.offset;
      if (Math.abs(p.scrollTop - want) >= 1) p.scrollTop = want;
    }
    report();
  };

  // The library going away (an album or Settings in its place) and coming
  // back: the page starts at the top for what replaced it, and returns to
  // where the library was.
  const awayOrBack = () => {
    const el = document.querySelector('.library');
    if (!el) return;
    const nowAway = el.classList.contains('away');
    if (el !== library) {
      // Signed in afresh: a new library, at the top.
      library = el;
      away = nowAway;
      saved = 0;
      anchor = null;
      grid.sent = null;
      return;
    }
    if (nowAway === away) return;
    away = nowAway;
    const p = page();
    if (!p) return;
    p.scrollTop = away ? 0 : saved;
  };

  // Only width changes reflow the grid (and observing reports the size it
  // starts with, which isn't a change).
  let width = null;
  const resized = new ResizeObserver(entries => {
    const now = entries[entries.length - 1].contentRect.width;
    if (width !== null && now !== width) update();
    width = now;
  });
  let watched = null;

  // The app renders: a window moved, albums came or went, the library left
  // or returned, the page appeared (signing in). Handled before the page is
  // drawn (a mutation observer runs right after the changes).
  new MutationObserver(records => {
    keepCovers(records);
    const p = page();
    if (p && p !== watched) {
      if (watched) resized.unobserve(watched);
      resized.observe(p);
      watched = p;
      width = null;
    }
    awayOrBack();
    update();
  // (The document, not its body: this runs in the head, before there is one.)
  }).observe(document.documentElement, {
    subtree: true, childList: true,
    attributes: true, attributeFilter: ['class', 'data-first', 'data-count'],
  });

  addEventListener('scroll', e => {
    const p = e.target;
    if (!(p instanceof Element) || !p.matches('main.page')) return;
    const w = shownWindow();
    if (!w) return; // an album or Settings scrolling
    saved = p.scrollTop;
    remember(p, w);
    report();
  }, { capture: true, passive: true });

  // The app listening (views.rs): `sink` gets each window, or null when the
  // grid goes.
  grid.listen = sink => {
    grid.sink = sink;
    grid.sent = null;
    if (sink) update();
  };

  // Shows the library at once, going back from an album or Settings: the
  // app's render of it takes a frame or two to arrive (the click goes to the
  // app, the changes come back and wait for a frame), and finds the page
  // already as it shows it. The page in its place is hidden until the app
  // removes it, and the toolbar shows the library's tools. Called for the
  // Back button and Settings' (pressed, in Settings), and by keys.js for
  // Escape when it goes back.
  grid.returnNow = () => {
    const lib = document.querySelector('.library.away');
    const p = page();
    if (!lib || !p) return;
    for (const el of p.children) if (el !== lib) el.style.display = 'none';
    lib.querySelector('.grid-away')?.classList.replace('grid-away', 'grid');
    lib.classList.remove('away');
    // The toolbar's library tools in place of the way back (main.css).
    document.querySelector('header.toolbar.away')?.classList.remove('away');
  };
  addEventListener('click', e => {
    // Back (when returning to the library), or Settings pressed while in Settings.
    if (e.target instanceof Element
      && e.target.closest('button.back[data-returns-library="true"], button[title=Settings][aria-pressed=true]')) {
      grid.returnNow();
    }
  }, true);

  // Scrolls the page so album `index` is in view (the least), so it's
  // rendered: then it can be selected.
  grid.reveal = index => {
    const p = page(), w = shownWindow();
    if (!p || !w || !grid.cols || !grid.rowH) return;
    const top = topOf(p, w) + Math.floor(index / grid.cols) * grid.rowH;
    const bottom = top + grid.rowH - grid.gap;
    const margin = 8; // as the cards' scroll-margin
    if (top - margin < p.scrollTop) p.scrollTop = top - margin;
    else if (bottom + margin > p.scrollTop + p.clientHeight) {
      p.scrollTop = bottom + margin - p.clientHeight;
    }
  };
})();
