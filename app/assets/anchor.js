// Keeps your place in the album grid when it reflows. Opening or closing the
// queue panel, or resizing the window, changes how many albums fit in a row;
// the scroll offset alone would then show different albums. So the first
// album in view is remembered as the page scrolls, and when the page changes
// width it's put back where it was.
(() => {
  const observed = new WeakSet();
  let anchor = null; // { page, el, offset }: el's top, from the page's top

  // The first card at least partly in view (cards are in row order). The
  // grid's children are kept up to date by the page: listing the cards
  // afresh on every scroll event took a fifth of each frame at 20,000.
  const firstInView = page => {
    const cards = page.querySelector('.grid')?.children ?? [];
    const top = page.getBoundingClientRect().top;
    let lo = 0, hi = cards.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (cards[mid].getBoundingClientRect().bottom <= top + 1) lo = mid + 1;
      else hi = mid;
    }
    return cards[lo] ?? null;
  };

  const remember = page => {
    const el = firstInView(page);
    anchor = el && {
      page,
      el,
      offset: el.getBoundingClientRect().top - page.getBoundingClientRect().top,
    };
  };

  // Setting scrollTop at all stops a scroll under way (a smooth wheel
  // scroll), so only when it's off.
  const restore = page => {
    if (!anchor || anchor.page !== page || !anchor.el.isConnected || page.scrollTop === 0) return;
    const now = anchor.el.getBoundingClientRect().top - page.getBoundingClientRect().top;
    if (Math.abs(now - anchor.offset) >= 1) page.scrollTop += now - anchor.offset;
  };

  // Resizes are seen from the page's first scroll on; before it, the top of
  // the grid stays the top anyway. Only width changes reflow the grid (and
  // observing reports the size it starts with, which isn't a change).
  const widths = new WeakMap();
  const resized = new ResizeObserver(entries => {
    for (const { target, contentRect } of entries) {
      const was = widths.get(target);
      widths.set(target, contentRect.width);
      if (was !== undefined && was !== contentRect.width) restore(target);
    }
  });

  addEventListener(
    'scroll',
    e => {
      const page = e.target;
      if (!(page instanceof Element) || !page.matches('main.page')) return;
      if (!observed.has(page)) {
        observed.add(page);
        resized.observe(page);
      }
      remember(page);
    },
    true,
  );
})();
