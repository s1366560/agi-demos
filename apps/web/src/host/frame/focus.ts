// Focusing the iframe element after a native dialog closes can leave
// document.activeElement pinned to it in Chromium, even when another guest
// receives the next click. Restore the browsing context instead.
export function focusSurface(node: HTMLElement | null) {
  if (!node?.isConnected) return;
  if (node instanceof HTMLIFrameElement) {
    node.blur();
    node.contentWindow?.focus();
  } else {
    node.focus({ preventScroll: true });
  }
}
