import { renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { useAssemblyRecovery } from './useAssemblyRecovery';
import { NotificationStore } from './notifications/store';
import * as pending from './notifications/pending';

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
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('reloads the authorized snapshot after subscribing and reconnecting, and ignores retired streams', () => {
  vi.useFakeTimers();
  vi.stubGlobal('EventSource', Source);
  const refresh = vi.fn(async () => {});
  const notices = new NotificationStore();
  const scan = vi.spyOn(pending, 'refreshPendingNotifications');
  const hook = renderHook(() => useAssemblyRecovery(false, refresh, notices));
  const [first] = Source.streams;
  expect(first.url).toBe('/api/v1/ui/stream?topics=host.ui.changed');
  expect(refresh).not.toHaveBeenCalled();
  first.onopen?.();
  expect(refresh).toHaveBeenCalledTimes(1);
  first.onmessage?.({ data: JSON.stringify({ topic: 'host.ui.changed' }) });
  expect(refresh).toHaveBeenCalledTimes(2);
  expect(scan).not.toHaveBeenCalled();
  first.onerror?.();
  vi.advanceTimersByTime(1000);
  expect(first.close).toHaveBeenCalled();
  const second = Source.streams[1];
  second.onopen?.();
  expect(refresh).toHaveBeenCalledTimes(3);
  expect(scan).toHaveBeenCalledExactlyOnceWith(notices);
  first.onmessage?.({ data: JSON.stringify({ topic: 'host.ui.changed' }) });
  expect(refresh).toHaveBeenCalledTimes(3);
  hook.unmount();
  expect(second.close).toHaveBeenCalled();
  second.onopen?.();
  vi.advanceTimersByTime(60_000);
  expect(refresh).toHaveBeenCalledTimes(3);
  expect(scan).toHaveBeenCalledTimes(1);
});
