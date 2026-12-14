((url, text) => {
  const field = globalThis.bowserField;
  globalThis.bowserField = null;
  if (location.href !== url || !field || field !== document.activeElement ||
      field.type === 'password' || field.disabled || field.readOnly) return false;
  if (!field.isContentEditable && !(field instanceof HTMLTextAreaElement) &&
      !(field instanceof HTMLInputElement && ['text','search','tel','url','email'].includes(field.type))) return false;
  if (document.execCommand('insertText', false, text)) return true;
  if (typeof field.setRangeText !== 'function') return false;
  field.setRangeText(text, field.selectionStart, field.selectionEnd, 'end');
  field.dispatchEvent(new Event('input', { bubbles: true }));
  return true;
})
