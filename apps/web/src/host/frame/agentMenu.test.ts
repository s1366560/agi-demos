import { expect, it, vi } from 'vitest';
import { bindMenuEscape } from './agentGuest';

it('keeps the session menu until its focused control receives a full Escape press', () => {
  const frame = document.createElement('iframe');
  document.body.append(frame);
  try {
    const guest = frame.contentWindow!;
    const close = vi.fn();
    bindMenuEscape(guest, close);
    const button = guest.document.createElement('button');
    const input = guest.document.createElement('input');
    guest.document.body.append(button, input);
    const key = (type: string, options: KeyboardEventInit = {}, node: HTMLElement = input) =>
      node.dispatchEvent(new KeyboardEvent(type, { key: 'Escape', bubbles: true, cancelable: true, ...options }));

    for (const options of [{ isComposing: true }, { keyCode: 229 }, { metaKey: true }, { repeat: true }]) {
      expect(key('keydown', options)).toBe(true);
      key('keyup');
    }
    key('keydown');
    input.dispatchEvent(new Event('compositionstart', { bubbles: true }));
    key('keyup');
    input.dispatchEvent(new Event('compositionend', { bubbles: true }));
    key('keydown');
    guest.dispatchEvent(new Event('blur'));
    key('keyup');
    key('keydown');
    key('keyup', {}, button);
    expect(close).not.toHaveBeenCalled();

    expect(key('keydown')).toBe(false);
    expect(close).not.toHaveBeenCalled();
    key('keyup');
    expect(close).toHaveBeenCalledOnce();
  } finally {
    frame.remove();
  }
});
