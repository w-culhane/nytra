// The album page's and the now playing view's backdrop: the cover's colours
// as a soft wash, made of gradients rather than the cover blurred. A blurred
// image (or any image) filling the window is repainted under whatever
// changes over it: scrolling up next took 45-110 ms a frame, and hovering
// across an album's tracks 220-260 ms, against about 20 with gradients
// (measured in app/src/smoke.rs).
//
// The colours come from a tiny copy of the cover: its overall colour as the
// base, and each quarter's and the centre's glowing from where they sit, as
// the cover blown up and blurred would. Saturation and brightness are
// raised as the album page's blur filter does (saturate 2.4, then
// --backdrop-brightness), and --backdrop is their opacity.
(() => {
  const SATURATE = 2.4;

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
  const average = (data, w, x0, y0, x1, y1) => {
    let r = 0, g = 0, b = 0, n = 0;
    for (let y = y0; y < y1; y++) {
      for (let x = x0; x < x1; x++) {
        const i = (y * w + x) * 4;
        const [pr, pg, pb] = [data[i], data[i + 1], data[i + 2]];
        const chroma = Math.max(pr, pg, pb) - Math.min(pr, pg, pb);
        const weight = 8 + chroma * chroma / 64;
        r += pr * weight; g += pg * weight; b += pb * weight; n += weight;
      }
    }
    return [r / n, g / n, b / n];
  };

  // Sets `el`'s background from the image at `src`. Nothing if it can't be read.
  window.__washFrom = (el, src) => {
    const img = new Image();
    img.onload = () => {
      if (!el.isConnected) return;
      const size = 16;
      const canvas = document.createElement('canvas');
      canvas.width = canvas.height = size;
      const ctx = canvas.getContext('2d', { willReadFrequently: true });
      ctx.drawImage(img, 0, 0, size, size);
      let data;
      try {
        data = ctx.getImageData(0, 0, size, size).data;
      } catch {
        return;
      }
      const css = getComputedStyle(el);
      const bright = parseFloat(css.getPropertyValue('--backdrop-brightness')) || 1;
      const alpha = parseFloat(css.getPropertyValue('--backdrop')) || 1;
      const color = c => {
        const [r, g, b] = saturate(c, SATURATE).map(v => Math.max(0, Math.min(255, v * bright)));
        return `rgb(${r.toFixed(0)} ${g.toFixed(0)} ${b.toFixed(0)} / ${alpha})`;
      };
      const h = size / 2, q = size / 4;
      const glow = (at, c, reach) => `radial-gradient(ellipse at ${at}, ${color(c)}, transparent ${reach})`;
      el.style.background = [
        glow('0% 0%', average(data, size, 0, 0, h, h), '70%'),
        glow('100% 0%', average(data, size, h, 0, size, h), '70%'),
        glow('0% 100%', average(data, size, 0, h, h, size), '70%'),
        glow('100% 100%', average(data, size, h, h, size, size), '70%'),
        glow('50% 50%', average(data, size, q, q, size - q, size - q), '60%'),
        `linear-gradient(${color(average(data, size, 0, 0, size, size))}, ${color(average(data, size, 0, 0, size, size))})`,
      ].join(', ');
    };
    img.src = src;
  };
})();
