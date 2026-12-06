(() => {
  const details = '.np-view-details';
  let drag;

  const hold = group => {
    const side = group.parentElement;
    side.dataset.controlsPosition ??= side.querySelector(':scope > .np-view-next') ? 'top' : 'center';
  };
  const release = group => group.parentElement?.removeAttribute('data-controls-position');

  document.addEventListener('pointerover', event => {
    const group = event.target.closest(details);
    if (event.pointerType === 'mouse' && group) hold(group);
  });

  document.addEventListener('pointerout', event => {
    const group = event.target.closest(details);
    if (group && drag?.group !== group && !group.contains(event.relatedTarget)) release(group);
  });

  document.addEventListener('pointerdown', event => {
    const group = event.target.closest(details);
    if (group && event.button === 0 && event.target.matches('input[type="range"]')) {
      hold(group);
      drag = { id: event.pointerId, group };
    }
  });

  const endDrag = event => {
    if (drag?.id !== event.pointerId) return;
    const { group } = drag;
    drag = undefined;
    // A range control can receive the release even when the pointer is outside it.
    const hovered = event.type === 'pointerup' && event.pointerType === 'mouse'
      && group.contains(document.elementFromPoint(event.clientX, event.clientY));
    if (!hovered) release(group);
  };
  window.addEventListener('pointerup', endDrag, true);
  window.addEventListener('pointercancel', endDrag, true);
  window.addEventListener('blur', () => {
    drag = undefined;
    const group = document.querySelector('.np-view-side[data-controls-position] > ' + details);
    if (group) release(group);
    hideTip();
  });

  // Chronological timeline hover tooltip and pointer hairline (no Rust re-renders on move).
  const fmt = secs => {
    const s = Math.max(0, Math.floor(secs));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    const pad = n => String(n).padStart(2, '0');
    return h > 0 ? `${h}:${pad(m)}:${pad(r)}` : `${m}:${pad(r)}`;
  };

  let activeSeg = null;
  const hideTip = () => {
    if (activeSeg) {
      activeSeg.style.removeProperty('--hover-x');
      activeSeg = null;
    }
    const tip = document.querySelector('.np-tl-tip.visible');
    if (tip) tip.classList.remove('visible');
  };

  document.addEventListener('pointermove', event => {
    const seg = event.target.closest?.('.np-tl-seg');
    if (!seg) {
      if (activeSeg) hideTip();
      return;
    }
    const tl = seg.closest('.np-tl');
    const tip = tl?.querySelector('.np-tl-tip');
    if (!tl || !tip) return;
    if (activeSeg && activeSeg !== seg) activeSeg.style.removeProperty('--hover-x');
    activeSeg = seg;

    const segRect = seg.getBoundingClientRect();
    const frac = segRect.width > 0
      ? Math.max(0, Math.min(1, (event.clientX - segRect.left) / segRect.width))
      : 0;
    seg.style.setProperty('--hover-x', `${(frac * 100).toFixed(2)}%`);

    const dur = Number(seg.dataset.dur) || 0;
    const at = Math.floor(Math.min(0.999, frac) * dur);
    tip.querySelector('.np-tl-tip-title').textContent = seg.dataset.title || '';
    tip.querySelector('.np-tl-tip-time').textContent = dur > 0 ? `${fmt(at)} / ${fmt(dur)}` : '';
    const subEl = tip.querySelector('.np-tl-tip-sub');
    const sub = seg.dataset.sub || '';
    subEl.textContent = sub;
    subEl.hidden = !sub;

    tip.classList.add('visible');
    const tlRect = tl.getBoundingClientRect();
    const tipW = tip.offsetWidth;
    const pad = 12;
    const rawX = event.clientX - tlRect.left;
    const clampedX = Math.max(tipW / 2 + pad, Math.min(tlRect.width - tipW / 2 - pad, rawX));
    tip.style.left = `${clampedX}px`;
  });

  document.addEventListener('pointerleave', event => {
    if (event.target?.matches?.('.np-tl-rail')) hideTip();
  }, true);

  // Show the timeline tooltip when tabbing through segments with the keyboard.
  document.addEventListener('focusin', event => {
    const seg = event.target?.closest?.('.np-tl-seg');
    if (!seg) return;
    const tl = seg.closest('.np-tl');
    const tip = tl?.querySelector('.np-tl-tip');
    if (!tl || !tip) return;
    const segRect = seg.getBoundingClientRect();
    const dur = Number(seg.dataset.dur) || 0;
    tip.querySelector('.np-tl-tip-title').textContent = seg.dataset.title || '';
    tip.querySelector('.np-tl-tip-time').textContent = dur > 0 ? fmt(dur) : '';
    const subEl = tip.querySelector('.np-tl-tip-sub');
    const sub = seg.dataset.sub || '';
    subEl.textContent = sub;
    subEl.hidden = !sub;
    tip.classList.add('visible');
    const tlRect = tl.getBoundingClientRect();
    const tipW = tip.offsetWidth;
    const pad = 12;
    const rawX = segRect.left + segRect.width / 2 - tlRect.left;
    const clampedX = Math.max(tipW / 2 + pad, Math.min(tlRect.width - tipW / 2 - pad, rawX));
    tip.style.left = `${clampedX}px`;
  });

  document.addEventListener('focusout', event => {
    if (event.target?.closest?.('.np-tl-seg')) hideTip();
  });
})();
