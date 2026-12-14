// In a separate world, remember only the control where the user opened the menu.
addEventListener('contextmenu', event => {
  if (!event.isTrusted) return;
  const node = event.target;
  const field = node instanceof Element
    ? node.closest('input,textarea,[contenteditable]') : null;
  globalThis.bowserField = field?.type === 'password' ? null : field;
}, true);
