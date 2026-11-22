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
  });
})();
