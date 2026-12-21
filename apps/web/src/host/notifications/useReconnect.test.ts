import { renderHook } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useReconnect } from './useReconnect';

it('wakes current readers once per reconnect and isolates failed listeners', () => {
  const { result, rerender } = renderHook((online: boolean | null) => useReconnect(online), {
    initialProps: null as boolean | null,
  });
  const retired = vi.fn();
  const live = vi.fn();
  const subscribe = result.current;
  const stop = subscribe(retired);
  subscribe(() => {
    throw new Error('stopped provider');
  });
  subscribe(live);
  rerender(true);
  expect(live).not.toHaveBeenCalled();
  rerender(false);
  stop();
  rerender(true);
  rerender(true);
  expect(result.current).toBe(subscribe);
  expect(retired).not.toHaveBeenCalled();
  expect(live).toHaveBeenCalledOnce();
});
