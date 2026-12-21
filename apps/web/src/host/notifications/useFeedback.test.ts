import { act, renderHook } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useFeedback } from './useFeedback';

it('limits legacy feedback to short display text and never echoes diagnostics or local paths', () => {
  vi.useFakeTimers();
  const { result, rerender, unmount } = renderHook(scope => useFeedback(scope), {initialProps:'first'});
  try {
    const show = result.current[1];
    for (const raw of ['Failed to save /Users/example/private.txt', 'C:\\workspace\\file.txt',
      'settings.network.missingKey', 'service: {"reason":"internal"}', 'file:///tmp/draft']) {
      act(()=>show(raw));
      expect(result.current[0]).not.toContain(raw);
    }
    act(()=>show('Settings saved'));
    expect(result.current[0]).toBe('Settings saved');
    act(()=>vi.advanceTimersByTime(3300));
    expect(result.current[0]).toBeUndefined();
    rerender('second');
    act(()=>show('Stale'));
    expect(result.current[0]).toBeUndefined();
  } finally {
    unmount();
    vi.useRealTimers();
  }
});
