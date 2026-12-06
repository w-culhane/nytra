// Keyboard shortcuts (app/src/keys.rs decides what each key does).
//
// Reports the keys the app binds, with what had focus, and claims them before
// the webview acts on them (Space would scroll, F5 reload). A key a field or
// control uses itself (typing, Enter on a button, arrows on a slider), or one
// a page handler already took (Escape closing a menu), is left alone.
//
// Pure DOM navigation (grid, tracks, queue, up-next, menus, help scrolling)
// runs right here with zero IPC round-trip so held keys feel instant.
(() => {
  // Keep these in step with `route` in keys.rs.
  const PLAIN = new Set(['?', ':', '/', ',', '.', '<', '>', '+', '=', '-', ' ',
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
    'q', 'w', 'r', 'R', 'n', 'N', 'p', 'P', 's', 'S', 'm', 'z', 'c', 'o',
    'h', 'H', 'j', 'k', 'l', 'L', 'g', 'G',
    'a', 'A', 'f', 'F', 'x', 'X', 'D', 'J', 'K', '[', ']',
    'Backspace', 'Delete', 'ContextMenu', 'F10',
    'Escape', 'Enter', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown',
    'Home', 'End', 'PageUp', 'PageDown', 'F1', 'F5']);
  const CTRL = new Set(['f', ',', 'd', 'u', 'q', 'r', 'j', 'n']);
  const NAV = new Set(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown',
    'Home', 'End', 'PageUp', 'PageDown']);
  const G_CHORDS = new Set(['l', 'p', 'a', 'r', 's', 'q', 'n']);
  const GG_MS = 800;
  const TEXT = 'textarea, select, [contenteditable=""], [contenteditable="true"], '
    + 'input:not([type=range], [type=checkbox], [type=radio], [type=button], [type=submit])';
  const CONTROL = 'button, a[href], input, select, [role=option], [role=menuitem]';
  const ITEM = '.grid .card[data-album], .artist-grid .card[data-album], .playlist-grid .card[data-playlist], .tracks [data-track]';
  const CARD = '.library:not(.away) .grid .card[data-index]';
  const SONG = '.queue-panel .queue-row[data-entry]';
  const UPNEXT = '.np-view .np-view-next-row[data-entry]';

  const keys = window.__keys = {
    sink: null, last: null, saved: null, beforeQueue: null, beforeNp: null,
  };
  let focusSeq = 0;
  let pendingGAt = 0;

  // Caps Lock doesn't change a binding: only Shift picks a letter's case.
  const normalize = e => e.key.length === 1 && /\p{L}/u.test(e.key)
    ? (e.shiftKey ? e.key.toUpperCase() : e.key.toLowerCase()) : e.key;

  const rect = el => el.getBoundingClientRect();
  // Still there to go back to: on the page and shown (the library stays on
  // the page, hidden, while an album is open; focusing in it does nothing).
  const present = el => !!el?.isConnected && el.getClientRects().length > 0;
  // The first of `els` that scrolls.
  const scroller = (...els) => els.find(el => el && el.scrollHeight > el.clientHeight + 1);
  const scrollerOf = el => {
    for (let p = el.parentElement; p; p = p.parentElement) {
      const y = getComputedStyle(p).overflowY;
      if ((y === 'auto' || y === 'scroll') && p.scrollHeight > p.clientHeight + 1) return p;
    }
    return document.querySelector('main.page');
  };
  const inView = el => {
    const r = rect(el), v = rect(scrollerOf(el));
    return r.top >= v.top - 1 && r.bottom <= v.bottom + 1;
  };
  const select = el => {
    focusSeq++;
    el.focus({ preventScroll: true });
    el.scrollIntoView({ block: 'nearest' });
  };

  // Moves the selection through `items` (matching `sel`), `cols` to a row.
  const pick = (items, dir, sel = ITEM) => {
    const n = items.length;
    if (!n) return;
    const top = rect(items[0]).top;
    let cols = 1;
    while (cols < n && rect(items[cols]).top === top) cols++;
    const cur = items.indexOf(document.activeElement?.closest?.(sel));
    if (cur < 0) {
      // Nothing selected: start where you were, if that's in view, else at
      // the first in view. Which way the key points doesn't matter yet.
      const last = items.indexOf(keys.last);
      const first = dir === 'last' ? n - 1 : dir === 'first' ? 0
        : last >= 0 && inView(items[last]) ? last : Math.max(0, items.findIndex(inView));
      return select(items[first]);
    }
    const step = cols < n ? rect(items[cols]).top - top : rect(items[0]).height;
    const page = cols * Math.max(1, Math.floor(scrollerOf(items[0]).clientHeight / Math.max(step, 1)));
    const lastRow = Math.floor((n - 1) / cols);
    const to = {
      left: cols > 1 ? cur - 1 : cur,
      right: cols > 1 ? cur + 1 : cur,
      up: cur - cols,
      // Down from above a short last row lands on its last item.
      down: cur + cols < n ? cur + cols : Math.floor(cur / cols) < lastRow ? n - 1 : cur,
      pageup: cur - page,
      pagedown: cur + page,
      first: 0,
      last: n - 1,
    }[dir];
    select(items[Math.min(n - 1, Math.max(0, to ?? cur))]);
  };

  const scroll = (el, dir) => {
    if (!el) return;
    const page = el.clientHeight * 0.9;
    const by = { up: -90, down: 90, pageup: -page, pagedown: page }[dir];
    if (by !== undefined) el.scrollBy(0, by);
    else if (dir === 'first') el.scrollTo(0, 0);
    else if (dir === 'last') el.scrollTo(0, el.scrollHeight);
  };

  // Selects album `index` of the grid: scrolled to first (grid-window.js),
  // as only the albums near the view are on the page.
  const selectAlbum = index => {
    window.__grid?.reveal(index);
    keys.focus(`.grid .card[data-index="${index}"]`);
  };

  // Through the album grid, by index: what's on the page is a window of it.
  const pickAlbum = dir => {
    const g = window.__grid;
    const n = g?.count ?? 0;
    if (!n || !g.cols) return;
    const cards = [...document.querySelectorAll(CARD)];
    const card = document.activeElement?.closest?.(CARD);
    if (!card) {
      // Nothing selected: start where you were, if that's in view, else at
      // the first in view. Which way the key points doesn't matter yet.
      if (dir === 'first') return selectAlbum(0);
      if (dir === 'last') return selectAlbum(n - 1);
      const last = cards.includes(keys.last) && inView(keys.last) ? keys.last : cards.find(inView);
      if (last) select(last);
      return;
    }
    const cur = Number(card.dataset.index), cols = g.cols;
    const page = cols * Math.max(1, Math.floor(document.querySelector('main.page').clientHeight / g.rowH));
    const lastRow = Math.floor((n - 1) / cols);
    const to = {
      left: cols > 1 ? cur - 1 : cur,
      right: cols > 1 ? cur + 1 : cur,
      up: cur - cols,
      // Down from above a short last row lands on its last album.
      down: cur + cols < n ? cur + cols : Math.floor(cur / cols) < lastRow ? n - 1 : cur,
      pageup: cur - page,
      pagedown: cur + page,
      first: 0,
      last: n - 1,
    }[dir];
    selectAlbum(Math.min(n - 1, Math.max(0, to ?? cur)));
  };

  // Moves the selection, or scrolls where there's nothing to select.
  // dir: left, right, up, down, pageup, pagedown, first, last.
  keys.nav = dir => {
    const np = document.querySelector('.np-view');
    if (np) {
      const rows = [...np.querySelectorAll(UPNEXT)];
      if (rows.length) return pick(rows, dir, UPNEXT);
      return scroll(scroller(np.querySelector('.np-view-next ol'), np.querySelector('.np-view-main')), dir);
    }
    if (document.activeElement?.closest?.(SONG)) {
      return pick([...document.querySelectorAll(SONG)], dir, SONG);
    }
    if (document.querySelector(CARD)) return pickAlbum(dir);
    const items = [...document.querySelectorAll(ITEM)];
    if (items.length) return pick(items, dir);
    scroll(document.querySelector('main.page'), dir);
  };

  // Moves focus `step` items through the open menu.
  keys.overlay = step => {
    const menu = document.activeElement?.closest?.('.context-menu, .dropdown-menu');
    if (!menu) return;
    const items = [...menu.querySelectorAll('button:not(:disabled)')];
    if (!items.length) return;
    const i = items.indexOf(document.activeElement);
    items[(i + step + items.length) % items.length]?.focus();
  };
  keys.overlayEdge = first => {
    const menu = document.activeElement?.closest?.('.context-menu, .dropdown-menu');
    if (!menu) return;
    const items = [...menu.querySelectorAll('button:not(:disabled)')];
    if (!items.length) return;
    (first ? items[0] : items[items.length - 1])?.focus();
  };

  // Focuses `selector` once it's on the page (a render may still be coming).
  keys.focus = (selector, reveal = true, selectAll = false) => {
    const seq = ++focusSeq;
    let tries = 0;
    const attempt = () => {
      if (seq !== focusSeq) return;
      const el = document.querySelector(selector);
      if (el) {
        el.focus({ preventScroll: true });
        if (selectAll && typeof el.select === 'function') el.select();
        if (reveal) el.scrollIntoView({ block: 'nearest' });
      } else if (tries++ < 30) {
        setTimeout(attempt, 16);
      }
    };
    attempt();
  };
  keys.focusSearch = () => keys.focus('.search input', false, true);

  // Album `id`, at `index` of the grid (null: not there; it's selected if
  // it's on the page).
  keys.focusAlbum = (id, index) => {
    if (index !== null && index !== undefined
      && !document.querySelector(`.grid .card[data-album="${CSS.escape(id)}"]`)) {
      window.__grid?.reveal(index);
    }
    keys.focus(`.grid .card[data-album="${CSS.escape(id)}"]`);
  };

  // Into the queue panel (opening, maybe, so it may not be on the page yet):
  // selects the current song, else the first. Remembers where focus was.
  keys.enterQueue = () => {
    const el = document.activeElement;
    if (!el?.closest?.('.queue-panel')) keys.beforeQueue = el && el !== document.body ? el : null;
    const seq = ++focusSeq;
    let tries = 0;
    const attempt = () => {
      if (seq !== focusSeq) return;
      const row = document.querySelector('.queue-panel .queue-row.current')
        ?? document.querySelector(SONG);
      if (row) select(row);
      else if (tries++ < 30) setTimeout(attempt, 16);
    };
    attempt();
  };
  // Back to where focus was before the queue panel, or the page's selection.
  keys.leaveQueue = () => {
    focusSeq++;
    const el = present(keys.beforeQueue) ? keys.beforeQueue
      : present(keys.last) ? keys.last : null;
    keys.beforeQueue = null;
    if (el) el.focus({ preventScroll: true });
    else document.activeElement?.blur();
  };
  // Around the now playing view: back to what had focus before.
  keys.saveNp = () => {
    const el = document.activeElement;
    keys.beforeNp = el && el !== document.body && !el.closest?.('.np-view') ? el : null;
  };
  keys.restoreNp = () => {
    focusSeq++;
    const el = present(keys.beforeNp) ? keys.beforeNp
      : present(keys.last) ? keys.last : null;
    keys.beforeNp = null;
    if (el) el.focus({ preventScroll: true });
  };
  // A menu opened from the keyboard: once it closes (picked from or not), the
  // selection it was opened on gets focus back, unless something else took it.
  keys.menuOpened = () => {
    const from = document.activeElement;
    if (!from || from === document.body) return;
    let seen = false;
    const watch = setInterval(() => {
      const menu = document.querySelector('.context-menu');
      if (menu) return void (seen = true);
      if (!seen) return;
      clearInterval(watch);
      const now = document.activeElement;
      if (present(from) && (!now || now === document.body)) from.focus({ preventScroll: true });
    }, 30);
    setTimeout(() => { if (!seen) clearInterval(watch); }, 2000);
  };
  // Selects queue entry `id` once the list has it at queue index `at` (-1:
  // anywhere), after a move or a removal re-renders it. The list renders a
  // window of rows, and re-rendering can move a row's node, which drops its
  // focus: for a moment after, focus lost that way is given back.
  keys.focusEntry = (id, at) => {
    let seq = ++focusSeq;
    let tries = 0, held = 0;
    const attempt = () => {
      if (seq !== focusSeq) return;
      const row = [...document.querySelectorAll(SONG)].find(r => Number(r.dataset.entry) === id);
      if (!row || (at >= 0 && Number(row.dataset.index) !== at)) {
        if (tries++ < 30) setTimeout(attempt, 16);
        return;
      }
      const now = document.activeElement;
      if (now !== row) {
        // Once selected, something else taking focus is left with it.
        if (held && now && now !== document.body) return;
        select(row);
        seq = focusSeq;
      }
      if (held++ < 40) setTimeout(attempt, 16);
    };
    attempt();
  };

  // Around the help pane and the palette: back to what had focus before.
  keys.save = () => {
    const el = document.activeElement;
    keys.saved = el && el !== document.body ? el : null;
  };
  keys.restore = fallback => {
    focusSeq++;
    const el = keys.saved;
    keys.saved = null;
    if (present(el)) el.focus({ preventScroll: true });
    else if (fallback) keys.focus(fallback, false);
  };

  addEventListener('keydown', e => {
    if (!keys.sink || e.isComposing) return;
    const key = normalize(e);
    const t = e.target instanceof Element ? e.target : document.body;
    const plain = !e.ctrlKey && !e.altKey && !e.metaKey;
    const ctrlOnly = e.ctrlKey && !e.altKey && !e.metaKey;
    const bound = plain ? PLAIN.has(key)
      : ctrlOnly ? CTRL.has(key.toLowerCase())
      : e.altKey && !e.ctrlKey && !e.metaKey && key === 'ArrowLeft';
    if (!bound) return;
    const editing = t.matches(TEXT);
    const search = editing && !!t.closest('.search');
    const control = !editing && t.matches(CONTROL);
    const searchNav = search && (
      (plain && (key === 'ArrowDown' || key === 'Enter'))
      || (ctrlOnly && !e.shiftKey && (key.toLowerCase() === 'j' || key.toLowerCase() === 'n'))
    );
    const captured = e.defaultPrevented
      || (editing && plain && !['Escape', 'F1', 'F5'].includes(key) && !searchNav)
      || (editing && ctrlOnly && !['f', ',', 'q', 'r'].includes(key.toLowerCase()) && !searchNav)
      || (t.matches('input[type=range]') && NAV.has(key))
      || (control && (key === 'Enter' || key === ' '));
    if (captured) return;
    e.preventDefault();
    // The selection shows while keys are in use (main.css), whether or not
    // WebKit would ring focus that a script moved.
    document.documentElement.classList.add('keyboard');

    const popup = !!document.querySelector('.popup');
    const palette = !!document.querySelector('.keys-palette');
    if (popup || palette) {
      pendingGAt = 0;
      return;
    }
    const help = !!document.querySelector('.keys-help');
    const overlay = !!t.closest('.context-menu, .dropdown.open');
    const now = performance.now();
    const wasG = pendingGAt > 0 && (now - pendingGAt) < GG_MS;
    pendingGAt = 0;

    // Fast path 1: Escape blurring a focused field/control (no layers open).
    if (key === 'Escape' && plain && !e.repeat && (editing || control) && !overlay && !help) {
      document.activeElement?.blur();
      return;
    }

    // Fast path 2: Help pane scrolling (zero IPC round-trip).
    if (help) {
      const rows = document.querySelector('.keys-help .keys-rows');
      if (plain && !e.repeat && key === 'g') {
        if (wasG) {
          rows?.scrollTo(0, 0);
        } else {
          pendingGAt = now;
        }
        return;
      }
      if (plain && (key === 'j' || key === 'ArrowDown')) return void rows?.scrollBy(0, 70);
      if (plain && (key === 'k' || key === 'ArrowUp')) return void rows?.scrollBy(0, -70);
      if ((plain && key === 'PageDown') || (ctrlOnly && !e.shiftKey && key.toLowerCase() === 'd')) {
        return void rows?.scrollBy(0, 400);
      }
      if ((plain && key === 'PageUp') || (ctrlOnly && !e.shiftKey && key.toLowerCase() === 'u')) {
        return void rows?.scrollBy(0, -400);
      }
      if (plain && key === 'Home') return void rows?.scrollTo(0, 0);
      if (plain && (key === 'G' || key === 'End')) {
        if (rows) rows.scrollTop = rows.scrollHeight;
        return;
      }
      if (!e.repeat && (key === 'Escape' || key === 'F1' || key === '?' || key === ':')) {
        keys.sink({
          key, ctrl: e.ctrlKey, alt: e.altKey, shift: e.shiftKey, meta: e.metaKey,
          repeat: e.repeat, editing, search, control, overlay,
          album: null, track: null, entry: null, up_next: null,
        });
      }
      return;
    }

    // Fast path 3: Context menu navigation (zero IPC round-trip).
    if (overlay && !editing && key !== 'Escape') {
      if (plain && (key === 'j' || key === 'ArrowDown')) return void keys.overlay(1);
      if (plain && (key === 'k' || key === 'ArrowUp')) return void keys.overlay(-1);
      if (plain && key === 'Home') return void keys.overlayEdge(true);
      if (plain && (key === 'G' || key === 'End')) return void keys.overlayEdge(false);
      if (plain && (key === 'l' || key === 'ArrowRight')) {
        if (t.matches('.context-menu :is(.pick-queue-item, .pick-playlist-item)')) t.click();
        return;
      }
      if (plain && (key === 'h' || key === 'ArrowLeft')) {
        // Fall through to Rust MenuBack.
      } else {
        return;
      }
    }

    // Fast path 4: Search field jump straight to first album.
    if (searchNav) {
      keys.nav('down');
      return;
    }

    // Fast path 5: `g` prefix chords (gg locally, gl/ga/gs/gq/gn via Rust).
    if (!editing && !overlay && plain && !e.repeat) {
      if (key === 'g') {
        if (wasG) {
          keys.nav('first');
        } else {
          pendingGAt = now;
        }
        return;
      }
      if (wasG && G_CHORDS.has(key)) {
        const track = t.closest('.tracks [data-track]');
        const song = t.closest(SONG);
        const upNext = t.closest(UPNEXT);
        const base = {
          ctrl: false, alt: false, shift: false, meta: false,
          repeat: false, editing, search, control, overlay,
          album: t.closest('.card[data-album]')?.dataset.album ?? null,
          playlist: t.closest('.card[data-playlist]')?.dataset.playlist ?? null,
          track: track ? Number(track.dataset.track) : null,
          entry: song ? Number(song.dataset.entry) : null,
          up_next: upNext ? Number(upNext.dataset.entry) : null,
        };
        if (key === 'l') window.__grid?.returnNow();
        keys.sink({ ...base, key: 'g' });
        keys.sink({ ...base, key });
        return;
      }
    }

    // Fast path 6: Direct DOM navigation (zero IPC round-trip).
    if (!editing && !overlay) {
      const inNp = !!document.querySelector('.np-view');
      const inQueue = !inNp && !!t.closest(SONG);
      const onGrid = !inNp && !inQueue
        && (!!document.querySelector(CARD)
          || !!document.querySelector('.artist-grid .card[data-album]')
          || !!document.querySelector('.playlist-grid .card[data-playlist]'));
      if (plain && (key === 'j' || key === 'ArrowDown')) return void keys.nav('down');
      if (plain && (key === 'k' || key === 'ArrowUp')) return void keys.nav('up');
      if (plain && key === 'Home') return void keys.nav('first');
      if (plain && (key === 'G' || key === 'End')) return void keys.nav('last');
      if ((plain && key === 'PageDown') || (ctrlOnly && !e.shiftKey && key.toLowerCase() === 'd')) {
        return void keys.nav('pagedown');
      }
      if ((plain && key === 'PageUp') || (ctrlOnly && !e.shiftKey && key.toLowerCase() === 'u')) {
        return void keys.nav('pageup');
      }
      if (onGrid && plain && !e.shiftKey && (key === 'h' || key === 'ArrowLeft')) {
        return void keys.nav('left');
      }
      if (onGrid && plain && !e.shiftKey && (key === 'l' || key === 'ArrowRight')) {
        return void keys.nav('right');
      }
    }

    const track = t.closest('.tracks [data-track]');
    const song = t.closest(SONG);
    const upNext = t.closest(UPNEXT);
    // Escape or Backspace going back to the library shows it at once, as the
    // Back button does.
    if ((key === 'Escape' || key === 'Backspace') && plain && !e.repeat && !editing && !control
      && !song && !overlay && !document.querySelector('.context-menu, .np-view')
      && document.querySelector('button.back[data-returns-library="true"]')) {
      window.__grid?.returnNow();
    }
    keys.sink({
      key, ctrl: e.ctrlKey, alt: e.altKey, shift: e.shiftKey, meta: e.metaKey,
      repeat: e.repeat, editing, search, control, overlay,
      album: t.closest('.card[data-album]')?.dataset.album ?? null,
      playlist: t.closest('.card[data-playlist]')?.dataset.playlist ?? null,
      track: track ? Number(track.dataset.track) : null,
      entry: song ? Number(song.dataset.entry) : null,
      up_next: upNext ? Number(upNext.dataset.entry) : null,
    });
  });

  addEventListener('pointerdown', () => document.documentElement.classList.remove('keyboard'), true);

  addEventListener('focusin', e => {
    const item = e.target.closest?.(ITEM);
    if (item) keys.last = item;
  });
})();
