// Opaque frames have no asynchronous clipboard permission. Copy only the
// selected text inside this document during the user's button gesture.
export function copySelectedPath(path:string) {
  const active = document.activeElement;
  const text = document.createElement('textarea');
  text.readOnly = true;
  text.value = path;
  text.style.position = 'fixed';
  text.style.opacity = '0';
  document.body.append(text);
  try {
    text.select();
    if (!document.execCommand('copy')) throw Error('Copy unavailable');
  } finally {
    text.remove();
    if (active instanceof HTMLElement) active.focus({preventScroll:true});
  }
}

export async function copyPath(path:string) {
  if (window.origin === 'null' || !navigator.clipboard?.writeText) return copySelectedPath(path);
  await navigator.clipboard.writeText(path);
}
