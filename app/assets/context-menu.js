// No browser context menu (Back, Forward, Stop, Inspect Element…) on
// right-click: this is an app, not a web page. Text fields keep theirs, for
// cut, copy and paste. The app's own menus open from their elements' handlers
// as before; this only stops the default one.
addEventListener('contextmenu', e => {
  if (!e.target.closest?.('input, textarea, [contenteditable]')) e.preventDefault();
});

// Right-clicking outside an open menu lands on its backdrop, which closes it.
// The right-click then goes on to what is under the backdrop, a moment later
// (after the close), so that thing's menu opens there in one click.
addEventListener('contextmenu', e => {
  const backdrop = e.target.closest?.('.menu-backdrop');
  if (!backdrop) return;
  backdrop.style.pointerEvents = 'none';
  const under = document.elementFromPoint(e.clientX, e.clientY);
  backdrop.style.pointerEvents = '';
  if (!under || under.closest('.menu-backdrop, .context-menu')) return;
  const { clientX, clientY, screenX, screenY, button, buttons } = e;
  setTimeout(() => {
    if (under.isConnected) under.dispatchEvent(new MouseEvent('contextmenu',
      { bubbles: true, cancelable: true, clientX, clientY, screenX, screenY, button, buttons }));
  }, 0);
}, true);
