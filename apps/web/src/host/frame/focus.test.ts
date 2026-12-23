import { expect, it, vi } from 'vitest';
import { focusSurface } from './focus';

it('restores the guest browsing context, never a stale iframe element', () => {
  const frame = document.createElement('iframe');
  document.body.append(frame);
  const outer = vi.spyOn(frame, 'focus');
  const inner = vi.spyOn(frame.contentWindow!, 'focus').mockImplementation(() => {});
  try {
    focusSurface(frame);
    expect(inner).toHaveBeenCalledOnce();
    expect(outer).not.toHaveBeenCalled();
  } finally {
    frame.remove();
  }
  focusSurface(frame);
  expect(inner).toHaveBeenCalledOnce();
});

it('returns focus to a host control when it opened the dialog', () => {
  const button = document.createElement('button');
  document.body.append(button);
  try {
    focusSurface(button);
    expect(document.activeElement).toBe(button);
  } finally {
    button.remove();
  }
});
