/** Listen inside the chat document. Tool cards stop click propagation, so
 * take over the browser's default link action during capture. */
export function bindChatLinks(send: (href: string) => void) {
  function follow(event: MouseEvent) {
    if (!event.isTrusted || event.defaultPrevented ||
      event.button !== (event.type === 'auxclick' ? 1 : 0)) return;
    const link = event.target instanceof Element && event.target.closest('a[target="_blank"][href]');
    if (!link || link.hasAttribute('download')) return;
    const href = link.getAttribute('href');
    if (!href) return;
    event.preventDefault();
    send(href);
  }
  document.addEventListener('click', follow, true);
  document.addEventListener('auxclick', follow, true);
  return () => {
    document.removeEventListener('click', follow, true);
    document.removeEventListener('auxclick', follow, true);
  };
}

/** The host validates the destination independently of the guest. Electron
 * also checks this URL in its main-process window-open handler. */
export function openChatLink(href: unknown) {
  if (typeof href !== 'string' || href.length > 8192 || !/^https?:\/\//i.test(href) ||
    /[\x00-\x1f\x7f\\]/.test(href) || !URL.canParse(href)) return;
  const url = new URL(href);
  if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password) return;
  window.open(url.href, '_blank', 'noopener,noreferrer');
}
