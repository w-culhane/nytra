// No browser context menu (Back, Forward, Stop, Inspect Element…) on
// right-click: this is an app, not a web page. Text fields keep theirs, for
// cut, copy and paste. The app's own menus open from their elements' handlers
// as before; this only stops the default one.
addEventListener('contextmenu', e => {
  if (!e.target.closest?.('input, textarea, [contenteditable]')) e.preventDefault();
});
