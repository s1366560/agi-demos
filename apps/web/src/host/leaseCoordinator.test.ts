import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiLeaseBatchRenewItemDto } from '@/generated/UiLeaseBatchRenewItemDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { setHostAuthToken } from '@/services/httpBase';
import {
  LEASE_RENEW_INTERVAL_MS,
  LEASE_WAKE_GRACE_MS,
  LeaseCoordinator,
} from './leaseCoordinator';

function makeLease(leaseId: string, pluginId: string, generation = 'g1'): UiLeaseDto {
  const rev = 'a'.repeat(64);
  const entry = `/api/v1/plugins/${pluginId}/leases/${leaseId}/modules/${rev}/ui/client.mjs`;
  return {
    lease_id: leaseId,
    plugin_id: pluginId,
    scope: `page-${leaseId}`,
    entry,
    generation,
    expires_at_ms: Date.now() + 180_000,
    assembly: {
      active_plugins: [pluginId],
      views: [],
      slots: [],
      commands: [],
      settings_sections: [],
    },
    graph: {
      plugins: [{ plugin_id: pluginId, rev, config: {}, external_imports: [], entries: [entry] }],
    },
  };
}

function setDocumentHidden(hidden: boolean): void {
  Object.defineProperty(document, 'hidden', {
    configurable: true,
    value: hidden,
  });
}

describe('LeaseCoordinator', () => {
  const origFetch = globalThis.fetch;

  beforeEach(() => {
    vi.useFakeTimers();
    setDocumentHidden(false);
    setHostAuthToken(null);
  });

  afterEach(() => {
    setDocumentHidden(false);
    setHostAuthToken(null);
    globalThis.fetch = origFetch;
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('batches all registered leases into a single POST /ui/leases/renew-batch every 50s', async () => {
    const coordinator = new LeaseCoordinator();
    const receivedA: UiLeaseBatchRenewItemDto[] = [];
    const receivedB: UiLeaseBatchRenewItemDto[] = [];

    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      expect(url).toBe('/api/v1/ui/leases/renew-batch');
      expect(init?.method).toBe('POST');
      const body = JSON.parse(String(init?.body)) as { lease_ids: string[] };
      expect(body.lease_ids.sort()).toEqual(['lease-a', 'lease-b']);
      return Response.json({
        results: [
          { lease_id: 'lease-a', status: 200, lease: makeLease('lease-a', 'demo.a') },
          { lease_id: 'lease-b', status: 200, lease: makeLease('lease-b', 'demo.b') },
        ],
      });
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const unregA = coordinator.register({
      leaseId: 'lease-a',
      onRenewed: (item) => receivedA.push(item),
      onTransientError: vi.fn(),
    });
    const unregB = coordinator.register({
      leaseId: 'lease-b',
      onRenewed: (item) => receivedB.push(item),
      onTransientError: vi.fn(),
    });

    await vi.advanceTimersByTimeAsync(LEASE_RENEW_INTERVAL_MS);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(receivedA).toHaveLength(1);
    expect(receivedA[0].status).toBe(200);
    expect(receivedB).toHaveLength(1);
    expect(receivedB[0].status).toBe(200);

    unregA();
    unregB();
  });

  it('pauses background 50s ticks while document.hidden is true and runs one synchronized wake renewal on visibilitychange', async () => {
    const coordinator = new LeaseCoordinator();
    const states: boolean[] = [];
    const unsubState = coordinator.subscribeState((s) => states.push(s.recovering));

    let resolveBatch!: (resp: Response) => void;
    const fetchMock = vi.fn(
      () =>
        new Promise<Response>((resolve) => {
          resolveBatch = resolve;
        }),
    );
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const onRenewed = vi.fn();
    const onWakeGraceExpired = vi.fn();
    const unreg = coordinator.register({
      leaseId: 'lease-sleep',
      onRenewed,
      onTransientError: vi.fn(),
      onWakeGraceExpired,
    });

    // Hide tab (simulate laptop sleep)
    setDocumentHidden(true);
    document.dispatchEvent(new Event('visibilitychange'));

    // Advance 120s while hidden: zero renewal requests must fire in background
    await vi.advanceTimersByTimeAsync(120_000);
    expect(fetchMock).toHaveBeenCalledTimes(0);

    // Wake up: immediately enters recovering state and fires ONE batch request
    setDocumentHidden(false);
    document.dispatchEvent(new Event('visibilitychange'));
    expect(coordinator.isRecovering()).toBe(true);
    expect(states).toEqual([true]);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    resolveBatch(
      Response.json({
        results: [
          { lease_id: 'lease-sleep', status: 200, lease: makeLease('lease-sleep', 'demo.sleep') },
        ],
      }),
    );
    await vi.advanceTimersByTimeAsync(0);

    expect(onRenewed).toHaveBeenCalledTimes(1);
    expect(onWakeGraceExpired).not.toHaveBeenCalled();
    expect(coordinator.isRecovering()).toBe(false);
    expect(states).toEqual([true, false]);

    unsubState();
    unreg();
  });

  it('keeps wake-recovery grace active across transient errors until online succeeds or 15s grace expires', async () => {
    const coordinator = new LeaseCoordinator();
    const onTransientError = vi.fn();
    const onWakeGraceExpired = vi.fn();

    const fetchMock = vi.fn().mockRejectedValue(new TypeError('offline'));
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const unreg = coordinator.register({
      leaseId: 'lease-offline',
      onRenewed: vi.fn(),
      onTransientError,
      onWakeGraceExpired,
    });

    // Wake via online event while server is still unreachable
    window.dispatchEvent(new Event('online'));
    await vi.advanceTimersByTimeAsync(0);

    expect(coordinator.isRecovering()).toBe(true);
    expect(onTransientError).toHaveBeenCalled();
    expect(onWakeGraceExpired).not.toHaveBeenCalled();

    // Advance past 15s grace window while still failing
    await vi.advanceTimersByTimeAsync(LEASE_WAKE_GRACE_MS);
    expect(coordinator.isRecovering()).toBe(false);
    expect(onWakeGraceExpired).toHaveBeenCalledTimes(1);

    unreg();
  });

  it('falls back transparently to individual /{id}/renew requests when renew-batch returns 404 or 405', async () => {
    for (const unsupportedStatus of [404, 405] as const) {
      const coordinator = new LeaseCoordinator();
      const receivedA: UiLeaseBatchRenewItemDto[] = [];
      const receivedB: UiLeaseBatchRenewItemDto[] = [];

      const calls: string[] = [];
      const fetchMock = vi.fn(async (url: string) => {
        calls.push(url);
        if (url === '/api/v1/ui/leases/renew-batch') {
          return new Response('not found', { status: unsupportedStatus });
        }
        if (url === '/api/v1/ui/leases/lease-a/renew') {
          return Response.json(makeLease('lease-a', 'demo.a'));
        }
        if (url === '/api/v1/ui/leases/lease-b/renew') {
          return new Response('forbidden', { status: 403 });
        }
        return new Response('', { status: 500 });
      });
      globalThis.fetch = fetchMock as unknown as typeof fetch;

      const unregA = coordinator.register({
        leaseId: 'lease-a',
        onRenewed: (item) => receivedA.push(item),
        onTransientError: vi.fn(),
      });
      const unregB = coordinator.register({
        leaseId: 'lease-b',
        onRenewed: (item) => receivedB.push(item),
        onTransientError: vi.fn(),
      });

      await vi.advanceTimersByTimeAsync(LEASE_RENEW_INTERVAL_MS);

      expect(calls[0]).toBe('/api/v1/ui/leases/renew-batch');
      expect(calls.slice(1).sort()).toEqual([
        '/api/v1/ui/leases/lease-a/renew',
        '/api/v1/ui/leases/lease-b/renew',
      ]);
      expect(receivedA[0]?.status).toBe(200);
      expect(receivedA[0]?.lease?.lease_id).toBe('lease-a');
      expect(receivedB[0]?.status).toBe(403);

      unregA();
      unregB();
    }
  });

  it('dispatches mixed per-item results and ignores late responses after auth token rotation', async () => {
    setHostAuthToken('token-1');
    const coordinator = new LeaseCoordinator();
    const okHandler = vi.fn();
    const deniedHandler = vi.fn();
    const transientHandler = vi.fn();

    let resolveSecond!: (resp: Response) => void;
    let call = 0;
    globalThis.fetch = vi.fn(async () => {
      call += 1;
      if (call === 1) {
        return Response.json({
          results: [
            { lease_id: 'l-ok', status: 200, lease: makeLease('l-ok', 'demo.ok') },
            { lease_id: 'l-403', status: 403, error: 'Forbidden' },
            { lease_id: 'l-503', status: 503, error: 'Service Unavailable' },
          ],
        });
      }
      return new Promise<Response>((resolve) => {
        resolveSecond = resolve;
      });
    }) as unknown as typeof fetch;

    const u1 = coordinator.register({
      leaseId: 'l-ok',
      onRenewed: okHandler,
      onTransientError: vi.fn(),
    });
    const u2 = coordinator.register({
      leaseId: 'l-403',
      onRenewed: deniedHandler,
      onTransientError: vi.fn(),
    });
    const u3 = coordinator.register({
      leaseId: 'l-503',
      onRenewed: vi.fn(),
      onTransientError: transientHandler,
    });

    await vi.advanceTimersByTimeAsync(LEASE_RENEW_INTERVAL_MS);
    expect(okHandler).toHaveBeenCalledWith(expect.objectContaining({ lease_id: 'l-ok', status: 200 }));
    expect(deniedHandler).toHaveBeenCalledWith(expect.objectContaining({ lease_id: 'l-403', status: 403 }));
    expect(transientHandler).toHaveBeenCalledTimes(1);

    // Next retry starts in flight, then account switches -> late response must be ignored
    await vi.advanceTimersByTimeAsync(10_000);
    setHostAuthToken('token-2');
    resolveSecond(
      Response.json({
        results: [{ lease_id: 'l-ok', status: 200, lease: makeLease('l-ok', 'demo.ok', 'stale') }],
      }),
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(okHandler).toHaveBeenCalledTimes(1);

    u1();
    u2();
    u3();
  });
});
