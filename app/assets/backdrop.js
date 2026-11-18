// The album page's and the now playing view's backdrop: the cover's colours
// as a soft wash, made of gradients rather than the cover blurred. A blurred
// image (or any image) filling the window is repainted under whatever
// changes over it: scrolling up next took 45-110 ms a frame, and hovering
// across an album's tracks 220-260 ms, against about 20 with gradients
// (measured in app/src/smoke.rs).
//
// The colours come from a copy of the cover the page already shows, drawn
// tiny: its overall colour as the base, and each quarter's and the centre's
// glowing from where they sit, as the cover blown up and blurred would.
// Saturation and brightness are raised as the album page's blur filter did
// (saturate 2.4, then --backdrop-brightness), and --backdrop is their opacity.
//
// A backdrop is any element with `data-wash` (the cover's URL, a size already
// showing: the grid's, the bar's). It's filled as soon as it appears, before
// it's drawn when the colours are known. They're worked out ahead when a
// cover is pressed (an album card, the bar's cover), from that image, so the
// page or view it opens has its wash from the start; otherwise from any
// image showing that URL, else by loading it.
(() => {
  const SATURATE = 2.4;
  const SIZE = 16;

  // CSS's saturate(): mixes each channel toward or away from luminance.
  const saturate = ([r, g, b], s) => {
    const m = [
      [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
      [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
      [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
    ];
    return m.map(row => row[0] * r + row[1] * g + row[2] * b);
  };

  // A region's colour, leaning toward its most colourful pixels: a plain
  // average of a busy cover is grey, where the eye (and a blur) picks out
  // its colours. Each pixel counts by its chroma, plus a little so a grey
  // cover stays grey.
  const average = (data, x0, y0, x1, y1) => {
    let r = 0, g = 0, b = 0, n = 0;
    for (let y = y0; y < y1; y++) {
      for (let x = x0; x < x1; x++) {
        const i = (y * SIZE + x) * 4;
        const [pr, pg, pb] = [data[i], data[i + 1], data[i + 2]];
        const chroma = Math.max(pr, pg, pb) - Math.min(pr, pg, pb);
        const weight = 8 + chroma * chroma / 64;
        r += pr * weight; g += pg * weight; b += pb * weight; n += weight;
      }
    }
    return [r / n, g / n, b / n];
  };

  // Each cover's wash, once worked out, by URL and theme (the colours depend
  // on its brightness and opacity).
  const washes = new Map();
  const theme = () => {
    const css = getComputedStyle(document.documentElement);
    return {
      bright: parseFloat(css.getPropertyValue('--backdrop-brightness')) || 1,
      alpha: parseFloat(css.getPropertyValue('--backdrop')) || 1,
    };
  };
  const keyOf = (src, t) => `${src} ${t.bright} ${t.alpha}`;

  // The wash for a loaded image, or null if it can't be read.
  const washOf = img => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = SIZE;
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    let data;
    try {
      ctx.drawImage(img, 0, 0, SIZE, SIZE);
      data = ctx.getImageData(0, 0, SIZE, SIZE).data;
    } catch {
      return null;
    }
    const { bright, alpha } = theme();
    const color = c => {
      const [r, g, b] = saturate(c, SATURATE).map(v => Math.max(0, Math.min(255, v * bright)));
      return `rgb(${r.toFixed(0)} ${g.toFixed(0)} ${b.toFixed(0)} / ${alpha})`;
    };
    const h = SIZE / 2, q = SIZE / 4;
    const glow = (at, c, reach) => `radial-gradient(ellipse at ${at}, ${color(c)}, transparent ${reach})`;
    const base = color(average(data, 0, 0, SIZE, SIZE));
    return [
      glow('0% 0%', average(data, 0, 0, h, h), '70%'),
      glow('100% 0%', average(data, h, 0, SIZE, h), '70%'),
      glow('0% 100%', average(data, 0, h, h, SIZE), '70%'),
      glow('100% 100%', average(data, h, h, SIZE, SIZE), '70%'),
      glow('50% 50%', average(data, q, q, SIZE - q, SIZE - q), '60%'),
      `linear-gradient(${base}, ${base})`,
    ].join(', ');
  };

  // Works out and keeps the wash of a showing, loaded image.
  const learn = img => {
    const src = img?.getAttribute('src');
    if (!src || !img.complete || !img.naturalWidth) return null;
    const key = keyOf(src, theme());
    if (!washes.has(key)) {
      const wash = washOf(img);
      if (wash) washes.set(key, wash);
    }
    return washes.get(key) ?? null;
  };

  const fill = el => {
    const src = el.dataset.wash;
    if (!src || el.dataset.washed === src) return;
    el.dataset.washed = src;
    const known = washes.get(keyOf(src, theme()));
    if (known) {
      el.style.background = known;
      return;
    }
    // An image showing that URL (e.g. the bar's cover, under the view).
    for (const img of document.querySelectorAll('img')) {
      if (img.getAttribute('src') === src) {
        const wash = learn(img);
        if (wash) {
          el.style.background = wash;
          return;
        }
      }
    }
    const img = new Image();
    img.onload = () => {
      const wash = washOf(img);
      if (!wash) return;
      washes.set(keyOf(src, theme()), wash);
      if (el.isConnected && el.dataset.wash === src) el.style.background = wash;
    };
    img.src = src;
  };

  // Pressing a cover: work out its wash now, for the page or view it opens.
  addEventListener(
    'pointerdown',
    e => learn(e.target.closest?.('.card, .np-open')?.querySelector('img.cover')),
    true,
  );

  const scan = root => {
    if (!(root instanceof Element)) return;
    if (root.dataset.wash) fill(root);
    for (const el of root.querySelectorAll('[data-wash]')) fill(el);
  };
  new MutationObserver(records => {
    for (const r of records) {
      if (r.type === 'attributes') scan(r.target);
      else for (const n of r.addedNodes) scan(n);
    }
  }).observe(document.documentElement, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeFilter: ['data-wash'],
  });
})();
