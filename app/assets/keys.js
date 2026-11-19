// Keyboard shortcuts (app/src/keys.rs decides what each key does).
//
// Reports the keys the app binds, with what had focus, and claims them before
// the webview acts on them (Space would scroll, F5 reload). A key a field or
// control uses itself (typing, Enter on a button, arrows on a slider), or one
// a page handler already took (Escape closing a menu), is left alone.
//
// The selection is the focused album card or track row, or a song in the
// queue panel: moving it, and scrolling, happen here, where the layout is.
(() => {
  // Keep these in step with `route` in keys.rs.
  const PLAIN = new Set(['?', ':', '/', ',', '<', '>', '+', '=', '-', ' ',
    'q', 'w', 'r', 'n', 'p', 's', 'S', 'm', 'h', 'j', 'k', 'l', 'g', 'G',
    'a', 'A', 'f', 'F', 'x', 'D', 'J', 'K', '[', ']', 'Delete', 'ContextMenu', 'F10',
    'Escape', 'Enter', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown',
    'Home', 'End', 'PageUp', 'PageDown', 'F1', 'F5']);
  const CTRL = new Set(['f', ',', 'd', 'u', 'q', 'r']);
  const NAV = new Set(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown',
    'Home', 'End', 'PageUp', 'PageDown']);
  const TEXT = 'textarea, select, [contenteditable=""], [contenteditable="true"], '
    + 'input:not([type=range], [type=checkbox], [type=radio], [type=button], [type=submit])';
  const CONTROL = 'button, a[href], input, select, [role=option], [role=menuitem]';
  const ITEM = '.grid .card[data-album], .tracks tr[data-track]';
  const CARD = '.grid .card[data-index]';
  const SONG = '.queue-panel .queue-row[data-entry]';

  const keys = window.__keys = { sink: null, last: null, saved: null };

  // Caps Lock doesn't change a binding: only Shift picks a letter's case.
  const normalize = e => e.key.length === 1 && /\p{L}/u.test(e.key)
    ? (e.shiftKey ? e.key.toUpperCase() : e.key.toLowerCase()) : e.key;

  addEventListener('keydown', e => {
    if (!keys.sink || e.isComposing) return;
    const key = normalize(e);
    const t = e.target instanceof Element ? e.target : document.body;
    const plain = !e.ctrlKey && !e.altKey && !e.metaKey;
    const bound = plain ? PLAIN.has(key)
      : e.ctrlKey && !e.altKey && !e.metaKey ? CTRL.has(key.toLowerCase())
      : e.altKey && !e.ctrlKey && !e.metaKey && key === 'ArrowLeft';
    if (!bound) return;
    const editing = t.matches(TEXT);
    const search = editing && !!t.closest('.search');
    const control = !editing && t.matches(CONTROL);
    const captured = e.defaultPrevented
      || (editing && plain && !['Escape', 'F1', 'F5'].includes(key)
        && !(search && key === 'ArrowDown'))
      || (t.matches('input[type=range]') && NAV.has(key))
      || (control && (key === 'Enter' || key === ' '));
    if (captured) return;
    e.preventDefault();
    // The selection shows while keys are in use (main.css), whether or not
    // WebKit would ring focus that a script moved.
    document.documentElement.classList.add('keyboard');
    const track = t.closest('.tracks tr[data-track]');
    const song = t.closest(SONG);
    // Escape going back to the library (keys.rs: nothing to let go of or
    // close first) shows it at once, as the Back button does.
    if (key === 'Escape' && plain && !e.repeat && !editing && !control && !song
      && !t.closest('.context-menu, .dropdown.open')
      && !document.querySelector('.popup, .keys-help, .keys-palette, .context-menu, .np-view')) {
      window.__grid?.returnNow();
    }
    keys.sink({
      key, ctrl: e.ctrlKey, alt: e.altKey, shift: e.shiftKey, meta: e.metaKey,
      repeat: e.repeat, editing, search, control,
      overlay: !!t.closest('.context-menu, .dropdown.open'),
      album: t.closest('.grid .card[data-album]')?.dataset.album ?? null,
      track: track ? Number(track.dataset.track) : null,
      entry: song ? Number(song.dataset.entry) : null,
    });
  });

  addEventListener('pointerdown', () => document.documentElement.classList.remove('keyboard'), true);

  addEventListener('focusin', e => {
    const item = e.target.closest?.(ITEM);
    if (item) keys.last = item;
  });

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
    el.focus({ preventScroll: true });
    el.scrollIntoView({ block: 'nearest' });
  };

  // Moves the selection through `items` (matching `sel`), `cols` to a row.
  const pick = (items, dir, sel = ITEM) => {
    const n = items.length;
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
    if (document.activeElement?.closest?.(SONG)) {
      return pick([...document.querySelectorAll(SONG)], dir, SONG);
    }
    const np = document.querySelector('.np-view');
    if (np) {
      return scroll(scroller(np.querySelector('.np-view-next ol'), np.querySelector('.np-view-main')), dir);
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
    const i = items.indexOf(document.activeElement);
    items[(i + step + items.length) % items.length]?.focus();
  };

  // Focuses `selector` once it's on the page (a render may still be coming).
  keys.focus = (selector, reveal = true) => {
    let tries = 0;
    const attempt = () => {
      const el = document.querySelector(selector);
      if (el) {
        el.focus({ preventScroll: true });
        if (reveal) el.scrollIntoView({ block: 'nearest' });
      } else if (tries++ < 30) {
        setTimeout(attempt, 16);
      }
    };
    attempt();
  };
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
    let tries = 0;
    const attempt = () => {
      const row = document.querySelector('.queue-panel .queue-row.current')
        ?? document.querySelector(SONG);
      if (row) select(row);
      else if (tries++ < 30) setTimeout(attempt, 16);
    };
    attempt();
  };
  // Back to where focus was before the queue panel, or the page's selection.
  keys.leaveQueue = () => {
    const el = present(keys.beforeQueue) ? keys.beforeQueue
      : present(keys.last) ? keys.last : null;
    keys.beforeQueue = null;
    if (el) el.focus({ preventScroll: true });
    else document.activeElement?.blur();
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
    }, 50);
    setTimeout(() => { if (!seen) clearInterval(watch); }, 2000);
  };
  // Selects queue entry `id` once the list has it at index `at` (-1: anywhere),
  // after a move or a removal re-renders it.
  keys.focusEntry = (id, at) => {
    let tries = 0;
    const attempt = () => {
      const rows = [...document.querySelectorAll(SONG)];
      const i = rows.findIndex(r => Number(r.dataset.entry) === id);
      if (i >= 0 && (at < 0 || i === at)) select(rows[i]);
      else if (tries++ < 30) setTimeout(attempt, 16);
    };
    attempt();
  };

  // Around the help pane and the palette: back to what had focus before.
  keys.save = () => {
    const el = document.activeElement;
    keys.saved = el && el !== document.body ? el : null;
  };
  keys.restore = fallback => {
    const el = keys.saved;
    keys.saved = null;
    if (present(el)) el.focus({ preventScroll: true });
    else if (fallback) keys.focus(fallback, false);
  };
})();
