// Sizes the queue panel to exactly two columns of the album grid, so opening
// it takes two columns away and leaves the rest, and their art, the same size.
//
// The grid fits as many columns of at least --card-min as it can and
// stretches them to fill the row: with n columns of width c and gap g, the
// grid is n·c + (n−1)·g wide. Taking away 2·(c + g) leaves n − 2 columns of
// exactly c. The panel and the gap before it (--section) take that, so the
// panel is 2·(c + g) − gap. c follows the window, so this keeps --queue-w on
// <html> up to date; with too few columns to spare two, the panel keeps the
// width CSS gives it and the art resizes.
(() => {
  const MIN_LEFT = 3; // columns left with the panel open
  let watched = null;

  const px = v => parseFloat(v) || 0;

  const fit = () => {
    const ws = document.querySelector('.workspace');
    const page = ws?.querySelector('main.page');
    if (!ws || !page) return;
    const root = document.documentElement;
    const css = getComputedStyle(root);
    const min = px(css.getPropertyValue('--card-min'));
    const grid = page.querySelector('.grid');
    const g = grid ? px(getComputedStyle(grid).columnGap) : px(css.getPropertyValue('--card-gap'));
    const section = px(getComputedStyle(ws).columnGap);
    // The page's own width beside the grid: its padding and scrollbar. A
    // library too short to scroll has no scrollbar; elsewhere (an album) the
    // grid's is assumed.
    const pageStyle = getComputedStyle(page);
    const bar = grid ? page.offsetWidth - page.clientWidth : 8;
    const besides = px(pageStyle.paddingLeft) + px(pageStyle.paddingRight) + bar;
    // The grid's width with the panel closed: the whole workspace.
    const width = ws.clientWidth - besides;
    const n = Math.floor((width + g) / (min + g));
    if (!min || n - 2 < MIN_LEFT) {
      root.style.removeProperty('--queue-w');
      return;
    }
    const c = (width - (n - 1) * g) / n;
    // Half a pixel to spare, so rounding never costs a third column.
    root.style.setProperty('--queue-w', `${2 * (c + g) - section - 0.5}px`);
  };

  const resized = new ResizeObserver(() => fit());

  // Called when the workspace appears (after signing in); watches it and the
  // page from then on.
  window.__fitQueue = () => {
    const ws = document.querySelector('.workspace');
    const page = ws?.querySelector('main.page');
    if (ws && page && watched !== ws) {
      resized.disconnect();
      resized.observe(ws);
      resized.observe(page);
      watched = ws;
    }
    fit();
  };
})();
