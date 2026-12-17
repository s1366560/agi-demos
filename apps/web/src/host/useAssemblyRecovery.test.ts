import { renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { useAssemblyRecovery } from './useAssemblyRecovery';

class Source {
  static streams: Source[] = [];
  onopen?: () => void;
  onerror?: () => void;
  onmessage?: (event: { data: string }) => void;
  close = vi.fn();
  constructor(readonly url: string) {
    Source.streams.push(this);
  }
}

afterEach(() => {
  Source.streams = [];
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('reloads the authorized snapshot after subscribing and reconnecting, and ignores retired streams', () => {
  vi.useFakeTimers();
  vi.stubGlobal('EventSource', Source);
  const refresh = vi.fn(async () => {});
  const hook = renderHook(() => useAssemblyRecovery(false, refresh));
  const [first] = Source.streams;
  expect(first.url).toBe('/api/v1/ui/stream?topics=host.ui.changed');
  expect(refresh).not.toHaveBeenCalled();
  first.onopen?.();
  expect(refresh).toHaveBeenCalledTimes(1);
  first.onmessage?.({ data: JSON.stringify({ topic: 'host.ui.changed' }) });
  expect(refresh).toHaveBeenCalledTimes(2);
  first.onerror?.();
  vi.advanceTimersByTime(1000);
  expect(first.close).toHaveBeenCalled();
  const second = Source.streams[1];
  second.onopen?.();
  expect(refresh).toHaveBeenCalledTimes(3);
  first.onmessage?.({ data: JSON.stringify({ topic: 'host.ui.changed' }) });
  expect(refresh).toHaveBeenCalledTimes(3);
  hook.unmount();
  expect(second.close).toHaveBeenCalled();
  second.onopen?.();
  vi.advanceTimersByTime(60_000);
  expect(refresh).toHaveBeenCalledTimes(3);
});
