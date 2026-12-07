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
  const washOf = (img, { bright, alpha }) => {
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
    const tone = c => saturate(c, SATURATE).map(v => Math.round(Math.max(0, Math.min(255, v * bright))));
    const color = rgb => `rgb(${rgb.join(' ')} / ${alpha})`;
    const h = SIZE / 2, q = SIZE / 4;
    const rawBase = average(data, 0, 0, SIZE, SIZE);
    const base = tone(rawBase);
    // A luminous cover-tinted glow for the Now Playing cover halo: base is
    // darkened by --backdrop-brightness in dark mode, so lift dim covers here
    // while keeping their hue (and prevent pure white from vanishing on light).
    const sat = saturate(rawBase, 1.8).map(v => Math.max(0, Math.min(255, v)));
    const peak = Math.max(...sat);
    const halo = bright < 1
      ? (peak < 12
        ? [155, 160, 170]
        : sat.map(v => Math.round(Math.min(255, v * Math.max(1, 175 / peak)))))
      : (peak > 220
        ? [140, 145, 155]
        : sat.map(v => Math.round(v)));
    const glows = [
      ['0% 0%', average(data, 0, 0, h, h)],
      ['100% 0%', average(data, h, 0, SIZE, h)],
      ['0% 100%', average(data, 0, h, h, SIZE)],
      ['100% 100%', average(data, h, h, SIZE, SIZE)],
      ['50% 50%', average(data, q, q, SIZE - q, SIZE - q)],
    ].map(([at, rgb]) => [at, tone(rgb)]);
    const layers = glows.map(([at, rgb], i) =>
      `radial-gradient(ellipse at ${at}, ${color(rgb)}, transparent ${i === 4 ? '60%' : '70%'})`);
    layers.push(`linear-gradient(${color(base)}, ${color(base)})`);
    return { background: layers.join(', '), base, halo, glows: glows.map(([, rgb]) => rgb), alpha };
  };

  const mix = (under, over, alpha) => under.map((v, i) => v + (over[i] - v) * alpha);
  const luminance = rgb => rgb.reduce((sum, c, i) => {
    const v = c / 255;
    return sum + [0.2126, 0.7152, 0.0722][i] * (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
  }, 0);

  // Bound each channel through the gradient stack. A glow keeps its RGB as
  // it fades and can contribute anywhere from zero to its stop's alpha. By
  // bounding the whole wash, the result holds while resizing or scrolling.
  const safeFade = (el, { base, glows, alpha }) => {
    const css = getComputedStyle(el);
    const rgb = name => css.getPropertyValue(name).trim().match(/^#([0-9a-f]{6})$/i)?.[1]
      .match(/../g).map(c => parseInt(c, 16));
    const percent = name => parseFloat(css.getPropertyValue(name));
    const album = el.classList.contains('album-backdrop');
    const [bg, text, muted] = ['--bg', '--text', '--muted'].map(rgb);
    const panel = album && rgb('--panel');
    const rail = !album && rgb('--slider-track');
    const hover = percent('--wash-row-hover') / 100;
    const minimum = album ? 0 : percent('--np-art-fade');
    const panelOpacity = percent('--album-panel-opacity') / 100;
    const badgeTint = percent('--album-badge-tint') / 100;
    const tagTint = percent('--album-tag-tint') / 100;
    if (!bg || !text || !muted || !(album ? panel : rail) || !Number.isFinite(hover)
      || !Number.isFinite(minimum)) return null;

    const dark = luminance(bg) < luminance(text);
    const worst = dark ? Math.max : Math.min;
    const strongestTint = Array(3).fill(dark ? 255 : 0);
    let bound = mix(bg, base, alpha);
    for (const glow of glows.slice().reverse()) {
      bound = mix(bound, glow, alpha).map((v, i) => worst(v, bound[i]));
    }
    const contrast = (ink, surface) => {
      const a = luminance(ink) + 0.05, b = luminance(surface) + 0.05;
      return dark ? a / b : b / a;
    };
    // Leave room for the renderer's channel rounding, including the hover blend.
    const pad = rgb => rgb.map(v => dark ? Math.min(255, v + 2) : Math.max(0, v - 2));
    for (let fade = Math.ceil(minimum); fade <= 100; fade++) {
      const surface = pad(mix(bound, bg, fade / 100));
      if (contrast(text, surface) < 4.5 || contrast(muted, surface) < 4.5) continue;
      const rows = album ? pad(mix(surface, panel, panelOpacity)) : surface;
      const hovered = pad(mix(rows, text, hover));
      if (!(contrast(muted, rows) >= 4.5 && contrast(muted, hovered) >= 4.5)) continue;
      if (album) {
        // Type badges and tags add a tint over the same artwork wash.
        const badge = pad(mix(surface, strongestTint, badgeTint));
        const tag = pad(mix(surface, text, tagTint));
        if (!(contrast(text, badge) >= 4.5 && contrast(text, tag) >= 4.5)) continue;
      } else if (contrast(rail, surface) < 3) continue;
      return `${fade}%`;
    }
    return null;
  };

  const paint = (el, wash) => {
    const fade = safeFade(el, wash);
    if (fade) el.style.setProperty('--wash-safe-fade', fade);
    else el.style.removeProperty('--wash-safe-fade');
    if (el.classList.contains('np-view-backdrop')) {
      el.parentElement?.style.setProperty('--wash-glow', wash.halo.join(' '));
    }
    el.style.background = wash.background;
  };

  // Works out and keeps the wash of a showing, loaded image.
  const learn = img => {
    const src = img?.getAttribute('src');
    if (!src || !img.complete || !img.naturalWidth) return null;
    const t = theme();
    const key = keyOf(src, t);
    if (!washes.has(key)) {
      const wash = washOf(img, t);
      if (wash) washes.set(key, wash);
    }
    return washes.get(key) ?? null;
  };

  const fill = el => {
    const src = el.dataset.wash;
    if (!src) return;
    const app = el.closest('.app');
    if (app) themeChanges.observe(app, { attributeFilter: ['class'] });
    const t = theme();
    const key = keyOf(src, t);
    if (el.dataset.washed === key) return;
    el.dataset.washed = key;
    const known = washes.get(key);
    if (known) {
      paint(el, known);
      return;
    }
    // An image showing that URL (e.g. the bar's cover, under the view).
    for (const img of document.querySelectorAll('img')) {
      if (img.getAttribute('src') === src) {
        const wash = learn(img);
        if (wash) {
          paint(el, wash);
          return;
        }
      }
    }
    el.style.removeProperty('--wash-safe-fade');
    el.style.removeProperty('background');
    if (el.classList.contains('np-view-backdrop')) {
      el.parentElement?.style.removeProperty('--wash-glow');
    }
    const img = new Image();
    img.onload = () => {
      const wash = washOf(img, t);
      if (!wash) return;
      washes.set(key, wash);
      if (el.isConnected && el.dataset.washed === key && el.dataset.wash === src) paint(el, wash);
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
  const themeChanges = new MutationObserver(records => {
    for (const { target } of records) {
      for (const el of target.querySelectorAll('[data-wash]')) fill(el);
    }
  });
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
