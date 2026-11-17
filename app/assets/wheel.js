// Mouse wheel scrolling, further per click.
//
// WebKitGTK scrolls a wheel click by (window height)^(2/3) px, GTK's rule:
// about 86 px in an 800 px window, a third of a row of albums. Here a click
// scrolls SCALE times that, eased, and clicks in quick succession add up.
// Touchpads and other precise devices are left alone.
//
// Telling them apart: WebKit gives each event its device's ticks (`wheelDelta`,
// 120 a tick) and `delta` = ticks × step. A mouse wheel's ticks are whole and
// its step is the one above; a touchpad's ticks are its raw, mostly fractional
// motion and its step a fixed 40 px (Scrollbar::pixelsPerLineStep, in
// WebKitWebViewBase.cpp's GTK 3 scroll handler).
(() => {
  const SCALE = 2.5;
  const TOUCHPAD_STEP = 40;
  // A click this soon after the last one adds to where that one is headed.
  const RUN_MS = 400;
  const reduce = matchMedia('(prefers-reduced-motion: reduce)');
  const runs = new WeakMap(); // scroller → { target, at }

  // The nearest element that can scroll by `dy` from under the pointer.
  const scrollerFor = (el, dy) => {
    for (; el instanceof Element; el = el.parentElement) {
      if (!/(auto|scroll)/.test(getComputedStyle(el).overflowY)) continue;
      const max = el.scrollHeight - el.clientHeight;
      if (max > 0 && (dy > 0 ? el.scrollTop < max - 1 : el.scrollTop > 0)) return el;
    }
    return null;
  };

  addEventListener('wheel', e => {
    if (e.defaultPrevented || e.ctrlKey || e.shiftKey || e.deltaMode !== 0) return;
    if (e.deltaX !== 0 || e.deltaY === 0 || !e.wheelDeltaY) return;
    const ticks = e.wheelDeltaY / 120;
    const step = Math.abs(e.deltaY / ticks);
    if (!Number.isInteger(ticks) || step <= TOUCHPAD_STEP + 0.5) return;

    const el = scrollerFor(e.target, e.deltaY);
    if (!el) return;
    e.preventDefault();
    const now = performance.now();
    const run = runs.get(el);
    const from = run && now - run.at < RUN_MS ? run.target : el.scrollTop;
    const max = el.scrollHeight - el.clientHeight;
    const target = Math.max(0, Math.min(max, from + e.deltaY * SCALE));
    runs.set(el, { target, at: now });
    el.scrollTo({ top: target, behavior: reduce.matches ? 'auto' : 'smooth' });
  }, { passive: false, capture: true });
})();
