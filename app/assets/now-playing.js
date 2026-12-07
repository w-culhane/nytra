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
    if (event.target?.matches?.('.np-tl-row')) hideTip();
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

  // The title's one line. One that fits stays put. One too long for it rests
  // at its start, faded at the edge, and slides to its end and back: once for
  // each song, after a pause, and again when pointed at.
  const FADE = 28;      // .np-view-title-clip's --np-title-fade: the end clears it
  const SPEED = 45;     // px a second
  const WAIT = 2000, HOVER_WAIT = 350, HOLD = 1600;
  let clip = null, text = null, sizes = null, anim = null, timer = 0, hovered = false, shift = 0;

  const still = () => window.__npTitleStill
    || matchMedia('(prefers-reduced-motion: reduce)').matches;
  const stop = () => {
    clearTimeout(timer);
    timer = 0;
    const a = anim;
    anim = null;
    a?.cancel();
    clip?.classList.remove('moving');
    if (text) text.style.transform = '';
  };
  const measure = () => {
    if (!clip?.isConnected) return 0;
    const over = text.getBoundingClientRect().width - clip.clientWidth
      + parseFloat(getComputedStyle(clip).paddingLeft) * 2;
    shift = over > 1 ? Math.ceil(over) + FADE : 0;
    clip.classList.toggle('overflows', shift > 0);
    // The whole title on hover, for one that's cut short.
    if (shift) clip.title = text.textContent;
    else clip.removeAttribute('title');
    return shift;
  };
  const slide = () => {
    timer = 0;
    if (!measure() || still()) return;
    const move = shift / SPEED * 1000, total = move * 2 + HOLD;
    const end = `translateX(${-shift}px)`, easing = 'ease-in-out';
    clip.classList.add('moving');
    const a = anim = text.animate([
      { transform: 'translateX(0)', easing, offset: 0 },
      { transform: end, offset: move / total },
      { transform: end, easing, offset: (move + HOLD) / total },
      { transform: 'translateX(0)', offset: 1 },
    ], { duration: total });
    a.onfinish = () => {
      if (anim !== a) return;
      anim = null;
      clip?.classList.remove('moving');
    };
  };
  const run = (wait, byHover = false) => {
    if (anim || timer || !measure() || still()) return;
    hovered = byHover;
    timer = setTimeout(slide, wait);
  };
  const resized = () => {
    const was = shift;
    if (measure() !== was && (anim || timer)) {
      stop();
      run(WAIT);
    }
  };
  // Called for each song shown (app/src/now_playing.rs), once it's drawn.
  const sync = () => requestAnimationFrame(() => {
    stop();
    const next = document.querySelector('.np-view-title-clip');
    if (next !== clip) {
      sizes?.disconnect();
      clip = next;
      text = clip?.querySelector('.np-view-title-text') ?? null;
      if (clip && text) {
        sizes = new ResizeObserver(resized);
        sizes.observe(clip);
        sizes.observe(text);
      } else {
        clip = text = null;
      }
    }
    if (clip) run(WAIT);
  });
  window.__npTitle = { sync };

  const titleLink = '.np-view-title-text .np-view-artist-link';
  document.addEventListener('pointerover', event => {
    if (event.pointerType !== 'mouse' || !clip) return;
    // A name in the title holds still under the pointer, to be clicked.
    if (event.target.closest?.(titleLink)) anim?.pause();
    else if (clip.contains(event.target) && !clip.contains(event.relatedTarget)) run(HOVER_WAIT, true);
  });
  document.addEventListener('pointerout', event => {
    if (!clip || !clip.contains(event.target)) return;
    if (event.target.closest?.(titleLink) && anim?.playState === 'paused') anim.play();
    // Passed over, and gone before it set off: it stays put.
    if (!clip.contains(event.relatedTarget) && timer && hovered) {
      clearTimeout(timer);
      timer = 0;
    }
  });
  // A name reached with the keyboard is brought into view, and stays there.
  document.addEventListener('focusin', event => {
    const link = event.target?.closest?.(titleLink);
    if (!link || !clip?.contains(link) || !measure()) return;
    stop();
    const hidden = link.getBoundingClientRect().right - text.getBoundingClientRect().left
      + FADE - clip.clientWidth;
    const x = Math.max(0, Math.min(shift, Math.ceil(hidden)));
    if (x > 0) {
      text.style.transform = `translateX(${-x}px)`;
      clip.classList.add('moving');
    }
  });
  document.addEventListener('focusout', event => {
    if (event.target?.closest?.(titleLink) && !anim) stop();
  });

  // Periodic "glint & rest" scheduler for the Now Playing cover rim: runs a
  // single eased orbit, then rests with zero active animations between orbits.
  const RIM_INITIAL_WAIT = 2200;
  const RIM_REST = 12000;
  const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
  let rimTimer = 0, activeRim = null, watchedView = null, viewObserver = null;

  const findRim = () => {
    if (document.hidden || reducedMotion.matches) return null;
    return document.querySelector('.np-view.playing:not(.scrolling) .np-view-art-rim');
  };
  const clearRim = () => {
    clearTimeout(rimTimer);
    rimTimer = 0;
    activeRim?.classList.remove('orbiting');
    activeRim = null;
  };
  const scheduleRim = delay => {
    if (rimTimer || activeRim || !findRim()) return;
    rimTimer = setTimeout(() => {
      rimTimer = 0;
      const rim = findRim();
      if (!rim) return;
      activeRim = rim;
      rim.classList.add('orbiting');
    }, delay);
  };
  const syncRim = () => {
    const view = document.querySelector('.np-view');
    if (view !== watchedView) {
      viewObserver?.disconnect();
      watchedView = view;
      if (view) {
        viewObserver = new MutationObserver(syncRim);
        viewObserver.observe(view, { attributes: true, attributeFilter: ['class'] });
      } else {
        viewObserver = null;
      }
    }
    if (!view) {
      if (activeRim || rimTimer) clearRim();
      return;
    }
    const rim = findRim();
    if (!rim) {
      if ((document.hidden || view.classList.contains('scrolling')) && activeRim?.isConnected) {
        // Keep an in-flight orbit paused by CSS while hidden/scrolling; clear pending timer.
        clearTimeout(rimTimer);
        rimTimer = 0;
      } else if (view.classList.contains('scrolling')) {
        clearTimeout(rimTimer);
        rimTimer = 0;
      } else {
        clearRim();
      }
      return;
    }
    if (activeRim && activeRim !== rim) clearRim();
    scheduleRim(RIM_INITIAL_WAIT);
  };

  document.addEventListener('animationend', event => {
    if (event.animationName !== 'np-rim-orbit' || !event.target?.matches?.('.np-view-art-rim')) return;
    event.target.classList.remove('orbiting');
    if (activeRim === event.target) activeRim = null;
    scheduleRim(RIM_REST);
  });

  // Watch for .np-view mounting/unmounting (or cover art appearing/disappearing).
  new MutationObserver(syncRim).observe(document.documentElement, {
    subtree: true,
    childList: true,
  });

  // Pause ambient cover animations while the window/document is hidden so a
  // minimized or occluded window doesn't tick compositor frames.
  const syncVisibility = () => {
    document.documentElement.classList.toggle('page-hidden', document.hidden);
    syncRim();
  };
  document.addEventListener('visibilitychange', syncVisibility);
  syncVisibility();

  // Pause the orbiting cover rim while scrolling Up Next so WebKitGTK doesn't
  // union the cover and list dirty rects into a full-window repaint per frame.
  let scrollTimer = 0;
  document.addEventListener('scroll', event => {
    const view = event.target?.closest?.('.np-view');
    if (!view) return;
    view.classList.add('scrolling');
    clearTimeout(scrollTimer);
    scrollTimer = setTimeout(() => {
      view.classList.remove('scrolling');
      syncRim();
    }, 180);
  }, true);
})();
