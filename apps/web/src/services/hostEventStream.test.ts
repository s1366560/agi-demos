import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  hostEventStream,
  HostEventStreamClient,
  subscribePluginEvents,
  validateEventTopicPattern,
} from '@/services/hostEventStream';
import { setHostAuthToken } from '@/services/httpBase';

class MockEventSource {
  static instances: MockEventSource[] = [];
  readonly url: string;
  onopen: (() => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  closed = false;

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
  }

  close(): void {
    this.closed = true;
  }

  emitMessage(data: unknown): void {
    this.onmessage?.({ data: JSON.stringify(data) });
  }

  emitRaw(raw: string): void {
    this.onmessage?.({ data: raw });
  }
}

describe('HostEventStreamClient', () => {
  const origEventSource = globalThis.EventSource;
  const origFetch = globalThis.fetch;

  beforeEach(() => {
    MockEventSource.instances = [];
    setHostAuthToken(null);
    (globalThis as unknown as { EventSource: unknown }).EventSource = MockEventSource;
  });

  afterEach(() => {
    hostEventStream.closeAll();
    vi.useRealTimers();
    setHostAuthToken(null);
    (globalThis as unknown as { EventSource: unknown }).EventSource = origEventSource;
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
  });

  it('multiplexes topics over a single EventSource, filters by topic, and closes on last unsubscribe', () => {
    const client = new HostEventStreamClient();
    const alphaEvents: string[] = [];
    const pluginEvents: string[] = [];

    const unsub1 = client.subscribe(['alpha.*'], (ev) => alphaEvents.push(ev.topic));
    expect(MockEventSource.instances).toHaveLength(1);
    expect(MockEventSource.instances[0].url).toBe('/api/v1/events/stream?topics=alpha.*');

    // Adding a second topic reconciles the union on a single stream and closes the old EventSource
    const unsub2 = client.subscribe(['host.plugin.activated'], (ev) => pluginEvents.push(ev.topic));
    expect(MockEventSource.instances).toHaveLength(2);
    expect(MockEventSource.instances[0].closed).toBe(true);
    expect(MockEventSource.instances[1].url).toBe(
      '/api/v1/events/stream?topics=alpha.*%2Chost.plugin.activated',
    );

    const activeEs = MockEventSource.instances[1];
    activeEs.emitMessage({
      seq: 1,
      event_id: 'e1',
      topic: 'alpha.ping',
      source_plugin: 'p1',
      tenant_id: 'default',
      payload: { ok: true },
      timestamp_ms: 100,
    });
    activeEs.emitMessage({
      seq: 2,
      event_id: 'e2',
      topic: 'host.plugin.activated',
      source_plugin: 'host',
      tenant_id: '*',
      payload: { plugin_id: 'demo' },
      timestamp_ms: 101,
    });

    expect(alphaEvents).toEqual(['alpha.ping']);
    expect(pluginEvents).toEqual(['host.plugin.activated']);

    unsub1();
    unsub2();
    expect(MockEventSource.instances.every((es) => es.closed)).toBe(true);
  });

  it('mints a one-time ticket via POST /api/v1/ws/ticket when bearer auth token is active', async () => {
    setHostAuthToken('jwt-secret-token');
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ ticket: 'sse-ticket-123', expires_in_secs: 30 }),
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const client = new HostEventStreamClient();
    const unsub = client.subscribe(['demo.*'], () => {});

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(1);
    });
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/ws/ticket',
      expect.objectContaining({ method: 'POST' }),
    );
    expect(MockEventSource.instances[0].url).toBe(
      '/api/v1/events/stream?topics=demo.*&ticket=sse-ticket-123',
    );
    expect(MockEventSource.instances[0].url).not.toContain('jwt-secret-token');

    unsub();
  });

  it('mints strictly 1 ticket for concurrent identical-topic subscribes while ticket fetch is pending', async () => {
    setHostAuthToken('jwt-concurrent');
    let resolveTicket!: (val: unknown) => void;
    const ticketPromise = new Promise((resolve) => {
      resolveTicket = resolve;
    });
    const fetchMock = vi.fn().mockReturnValue(ticketPromise);
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const client = new HostEventStreamClient();
    const seenA: string[] = [];
    const seenB: string[] = [];

    const unsubA = client.subscribe(['host.plugin.*'], (ev) => seenA.push(ev.topic));
    const unsubB = client.subscribe(['host.plugin.*'], (ev) => seenB.push(ev.topic));

    expect(fetchMock).toHaveBeenCalledTimes(1);

    resolveTicket({
      ok: true,
      json: async () => ({ ticket: 'single-ticket', expires_in_secs: 30 }),
    });

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(1);
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);

    MockEventSource.instances[0].emitMessage({
      seq: 7,
      event_id: 'e7',
      topic: 'host.plugin.activated',
      source_plugin: 'host',
      tenant_id: '*',
      payload: {},
      timestamp_ms: 200,
    });
    expect(seenA).toEqual(['host.plugin.activated']);
    expect(seenB).toEqual(['host.plugin.activated']);

    unsubA();
    unsubB();
  });

  it('halts reconnect loops cleanly on HTTP 401 and 403 ticket errors', async () => {
    vi.useFakeTimers();
    const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');

    for (const status of [401, 403] as const) {
      setTimeoutSpy.mockClear();
      setHostAuthToken(`jwt-status-${status}`);
      const fetchMock = vi.fn().mockResolvedValue({
        ok: false,
        status,
        statusText: status === 401 ? 'Unauthorized' : 'Forbidden',
        text: async () => 'denied',
      });
      globalThis.fetch = fetchMock as unknown as typeof fetch;

      const statuses: boolean[] = [];
      const client = new HostEventStreamClient();
      client.onStatus((connected) => statuses.push(connected));
      const unsub = client.subscribe(['demo.*'], () => {});

      await vi.runAllTimersAsync();
      expect(fetchMock).toHaveBeenCalledTimes(1);
      expect(client.isAuthHalted()).toBe(true);
      expect(statuses).toContain(false);
      expect(setTimeoutSpy).not.toHaveBeenCalled();

      unsub();
    }
  });

  it('never permanently halts on transient pre-open errors and recovers immediately on online', async () => {
    vi.useFakeTimers();
    const probeMock = vi
      .fn<typeof fetch>()
      .mockRejectedValueOnce(new TypeError('network down'))
      .mockResolvedValueOnce({ status: 503, ok: false } as unknown as Response);
    globalThis.fetch = probeMock;

    const client = new HostEventStreamClient();
    const unsub = client.subscribe(['host.plugin.*'], () => {});

    expect(MockEventSource.instances).toHaveLength(1);
    // 1st pre-open error -> jittered backoff retry (no probe yet)
    MockEventSource.instances[0].onerror?.();
    expect(client.isAuthHalted()).toBe(false);
    expect(probeMock).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(650);
    expect(MockEventSource.instances).toHaveLength(2);

    // 2nd pre-open error -> probes /auth/me, gets network TypeError -> stays unhalted
    MockEventSource.instances[1].onerror?.();
    await Promise.resolve();
    await Promise.resolve();
    expect(probeMock).toHaveBeenCalledWith('/api/v1/auth/me', {
      method: 'GET',
      credentials: 'same-origin',
      cache: 'no-store',
    });
    expect(client.isAuthHalted()).toBe(false);

    await vi.advanceTimersByTimeAsync(1_300);
    expect(MockEventSource.instances).toHaveLength(3);

    // 3rd pre-open error -> probes /auth/me, gets 503 -> still stays unhalted
    MockEventSource.instances[2].onerror?.();
    await Promise.resolve();
    await Promise.resolve();
    expect(client.isAuthHalted()).toBe(false);

    // Browser online event wakes reconnect immediately without waiting for backoff
    window.dispatchEvent(new Event('online'));
    expect(MockEventSource.instances).toHaveLength(4);
    MockEventSource.instances[3].onopen?.();

    unsub();
  });

  it('halts cookie/IPC stream only when /auth/me probe confirms 401 or 403 and resumes on agistack:identity-ok', async () => {
    vi.useFakeTimers();
    for (const status of [401, 403] as const) {
      MockEventSource.instances = [];
      const probeMock = vi.fn<typeof fetch>().mockResolvedValue({
        status,
        ok: false,
      } as unknown as Response);
      globalThis.fetch = probeMock;

      const client = new HostEventStreamClient();
      const unsub = client.subscribe(['host.plugin.*'], () => {});
      expect(MockEventSource.instances).toHaveLength(1);

      MockEventSource.instances[0].onerror?.();
      await vi.advanceTimersByTimeAsync(650);
      expect(MockEventSource.instances).toHaveLength(2);

      MockEventSource.instances[1].onerror?.();
      await Promise.resolve();
      await Promise.resolve();
      expect(client.isAuthHalted()).toBe(true);

      // Neither timers nor online wake an auth-halted stream
      window.dispatchEvent(new Event('online'));
      await vi.advanceTimersByTimeAsync(30_000);
      expect(MockEventSource.instances).toHaveLength(2);

      // Identity recovery clears authHalted and reconnects
      window.dispatchEvent(new Event('agistack:identity-ok'));
      expect(client.isAuthHalted()).toBe(false);
      expect(MockEventSource.instances).toHaveLength(3);
      MockEventSource.instances[2].onopen?.();

      unsub();
    }
  });

  it('sends last_event_id on reconnect and resets it on token change, logout, and closeAll', async () => {
    vi.useFakeTimers();
    let ticketNum = 0;
    globalThis.fetch = vi.fn<typeof fetch>(async () => ({
      ok: true,
      json: async () => ({ ticket: `tkt-seq-${++ticketNum}`, expires_in_secs: 30 }),
    }) as unknown as Response);

    const client = new HostEventStreamClient();
    const unsub = client.subscribe(['demo.*'], () => {});
    const es1 = MockEventSource.instances[0];
    es1.onopen?.();
    es1.emitMessage({
      seq: 42,
      event_id: 'e42',
      topic: 'demo.ping',
      source_plugin: 'demo',
      tenant_id: 'default',
      payload: {},
      timestamp_ms: 1000,
    });

    // Drop and reconnect -> must include last_event_id=42
    es1.onerror?.();
    await vi.advanceTimersByTimeAsync(650);
    expect(MockEventSource.instances).toHaveLength(2);
    expect(MockEventSource.instances[1].url).toBe(
      '/api/v1/events/stream?topics=demo.*&last_event_id=42',
    );

    // Online wake preserves last_event_id=42
    window.dispatchEvent(new Event('online'));
    expect(MockEventSource.instances).toHaveLength(3);
    expect(MockEventSource.instances[2].url).toBe(
      '/api/v1/events/stream?topics=demo.*&last_event_id=42',
    );

    // Token rotation resets last_event_id
    setHostAuthToken('jwt-new-user');
    client.resetAuth();
    await vi.advanceTimersByTimeAsync(0);
    expect(MockEventSource.instances).toHaveLength(4);
    expect(MockEventSource.instances[3].url).not.toContain('last_event_id');

    // closeAll resets last_event_id
    MockEventSource.instances[3].onopen?.();
    MockEventSource.instances[3].emitMessage({
      seq: 99,
      event_id: 'e99',
      topic: 'demo.ping',
      source_plugin: 'demo',
      tenant_id: 'default',
      payload: {},
      timestamp_ms: 2000,
    });
    client.closeAll();
    const unsub2 = client.subscribe(['demo.*'], () => {});
    await vi.advanceTimersByTimeAsync(0);
    expect(MockEventSource.instances[4].url).not.toContain('last_event_id');

    unsub();
    unsub2();
  });

  it('wakes pluginStreams on online and cleans up listeners when last plugin subscriber unsubscribes', async () => {
    vi.useFakeTimers();
    globalThis.fetch = vi.fn<typeof fetch>().mockRejectedValue(new TypeError('offline'));

    const unsub = subscribePluginEvents('demo.alpha', 'demo.*', () => {});
    expect(MockEventSource.instances).toHaveLength(1);
    expect(MockEventSource.instances[0].url).toBe(
      '/api/v1/p/demo.alpha/events/stream?topics=demo.*',
    );

    MockEventSource.instances[0].onerror?.();
    window.dispatchEvent(new Event('online'));
    expect(MockEventSource.instances).toHaveLength(2);

    unsub();
    window.dispatchEvent(new Event('online'));
    expect(MockEventSource.instances).toHaveLength(2);
  });

  it('drops malformed or non-frame JSON payloads before dispatching to wildcard subscribers', () => {
    const client = new HostEventStreamClient();
    const received: unknown[] = [];
    const unsub = client.subscribe(['*'], (ev) => received.push(ev));

    const es = MockEventSource.instances[0];
    es.emitRaw('{}');
    es.emitRaw('123');
    es.emitRaw('null');
    es.emitRaw('[]');
    es.emitRaw('{"topic": 42}');
    es.emitRaw('{"topic": ""}');
    es.emitRaw('{"topic": "   "}');
    es.emitRaw('{"topic": "\\t\\n"}');
    es.emitRaw('not-even-json');

    expect(received).toEqual([]);

    es.emitMessage({
      seq: 1,
      event_id: 'e-valid',
      topic: 'valid.topic',
      source_plugin: 'p1',
      tenant_id: 'default',
      payload: { ok: true },
      timestamp_ms: 123,
    });
    expect(received).toHaveLength(1);

    unsub();
  });

  it('closes old EventSource and mints a fresh ticket on token rotation, and stays closed on logout', async () => {
    const authHeadersSeen: string[] = [];
    let ticketCounter = 0;
    const fetchMock = vi.fn().mockImplementation(async (_url: string, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      authHeadersSeen.push(headers.Authorization ?? '');
      ticketCounter += 1;
      return {
        ok: true,
        json: async () => ({ ticket: `tkt-${ticketCounter}`, expires_in_secs: 30 }),
      };
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const statuses: boolean[] = [];
    const unsubStatus = hostEventStream.onStatus((connected) => statuses.push(connected));

    setHostAuthToken('token-alpha');
    const unsub1 = hostEventStream.subscribe(['host.plugin.activated'], () => {});
    const unsub2 = hostEventStream.subscribe(['host.plugin.activated'], () => {});

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(1);
    });
    expect(authHeadersSeen).toEqual(['Bearer token-alpha']);
    expect(MockEventSource.instances[0].url).toContain('ticket=tkt-1');
    MockEventSource.instances[0].onopen?.();

    // Rotate from Tenant Alpha -> Tenant Beta: must close Alpha stream and mint Beta ticket
    setHostAuthToken('token-beta');

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(2);
    });
    expect(MockEventSource.instances[0].closed).toBe(true);
    expect(MockEventSource.instances[1].closed).toBe(false);
    expect(authHeadersSeen).toEqual(['Bearer token-alpha', 'Bearer token-beta']);
    expect(MockEventSource.instances[1].url).toContain('ticket=tkt-2');
    MockEventSource.instances[1].onopen?.();

    // Logout: must close Beta stream cleanly, emit status false, and NOT open unauthenticated stream
    setHostAuthToken(null);
    await Promise.resolve();

    expect(MockEventSource.instances[1].closed).toBe(true);
    expect(MockEventSource.instances).toHaveLength(2);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(statuses[statuses.length - 1]).toBe(false);

    // Partial unmount after logout must NOT spuriously open an unauthenticated stream
    unsub1();
    expect(MockEventSource.instances).toHaveLength(2);

    // Re-login while a subscriber remains mounted immediately opens a fresh authenticated stream
    setHostAuthToken('token-gamma');
    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(3);
    });
    expect(authHeadersSeen).toEqual([
      'Bearer token-alpha',
      'Bearer token-beta',
      'Bearer token-gamma',
    ]);
    expect(MockEventSource.instances[2].url).toContain('ticket=tkt-3');

    unsub2();
    expect(MockEventSource.instances[2].closed).toBe(true);
    unsubStatus();
  });

  it('reconciles token rotation and logout on standalone HostEventStreamClient instances', async () => {
    const authHeadersSeen: string[] = [];
    let ticketCounter = 0;
    const fetchMock = vi.fn().mockImplementation(async (_url: string, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      authHeadersSeen.push(headers.Authorization ?? '');
      ticketCounter += 1;
      return {
        ok: true,
        json: async () => ({ ticket: `standalone-${ticketCounter}`, expires_in_secs: 30 }),
      };
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    setHostAuthToken('token-alpha');
    const client = new HostEventStreamClient();
    const unsub1 = client.subscribe(['host.plugin.activated'], () => {});

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(1);
    });
    expect(authHeadersSeen).toEqual(['Bearer token-alpha']);

    // Token changes without resetAuth; next reconcile on same topic must still rotate the stream
    setHostAuthToken('token-beta');
    const unsub2 = client.subscribe(['host.plugin.activated'], () => {});

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(2);
    });
    expect(MockEventSource.instances[0].closed).toBe(true);
    expect(authHeadersSeen).toEqual(['Bearer token-alpha', 'Bearer token-beta']);

    // Logout without resetAuth; next reconcile must close active stream without opening unauthenticated one
    setHostAuthToken(null);
    unsub1();
    expect(MockEventSource.instances[1].closed).toBe(true);
    expect(MockEventSource.instances).toHaveLength(2);
    expect(fetchMock).toHaveBeenCalledTimes(2);

    unsub2();
  });

  it('does not halt reconnects when an HTTP 500 error body mentions 401 or 403', async () => {
    vi.useFakeTimers();
    setHostAuthToken('jwt-transient-500');

    let attempt = 0;
    const fetchMock = vi.fn().mockImplementation(async () => {
      attempt += 1;
      if (attempt === 1) {
        return {
          ok: false,
          status: 500,
          statusText: 'Internal Server Error',
          text: async () => 'database error at line 401 (code 403)',
        };
      }
      return {
        ok: true,
        json: async () => ({ ticket: 'recovered-ticket', expires_in_secs: 30 }),
      };
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const client = new HostEventStreamClient();
    const unsub = client.subscribe(['demo.*'], () => {});

    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(client.isAuthHalted()).toBe(false);
    expect(MockEventSource.instances).toHaveLength(0);

    // Backoff timer fires and recovers with a fresh ticket
    await vi.advanceTimersByTimeAsync(650);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(client.isAuthHalted()).toBe(false);
    expect(MockEventSource.instances).toHaveLength(1);
    expect(MockEventSource.instances[0].url).toContain('ticket=recovered-ticket');

    unsub();
  });

  it('keeps EventSource closed across redundant post-logout null/empty/whitespace clears in both directions and reconnects on re-login', async () => {
    const scenarios: ReadonlyArray<ReadonlyArray<string | null>> = [
      [null, '', '   ', null],
      ['', null, '   ', ''],
    ];

    for (const logoutSequence of scenarios) {
      hostEventStream.closeAll();
      MockEventSource.instances = [];
      setHostAuthToken(null);

      const authHeadersSeen: string[] = [];
      let ticketCounter = 0;
      const fetchMock = vi.fn().mockImplementation(async (_url: string, init?: RequestInit) => {
        const headers = (init?.headers ?? {}) as Record<string, string>;
        authHeadersSeen.push(headers.Authorization ?? '');
        ticketCounter += 1;
        return {
          ok: true,
          json: async () => ({ ticket: `logout-seq-${ticketCounter}`, expires_in_secs: 30 }),
        };
      });
      globalThis.fetch = fetchMock as unknown as typeof fetch;

      setHostAuthToken('token-alpha');
      const unsub = hostEventStream.subscribe(['host.plugin.*'], () => {});

      await vi.waitFor(() => {
        expect(MockEventSource.instances).toHaveLength(1);
      });
      expect(authHeadersSeen).toEqual(['Bearer token-alpha']);
      expect(MockEventSource.instances[0].url).toContain('ticket=logout-seq-1');
      MockEventSource.instances[0].onopen?.();

      // Redundant post-logout clears across null, "", and "   " must keep EventSource closed
      for (const clearedToken of logoutSequence) {
        setHostAuthToken(clearedToken);
        await Promise.resolve();
        expect(MockEventSource.instances[0].closed).toBe(true);
        expect(MockEventSource.instances).toHaveLength(1);
        expect(fetchMock).toHaveBeenCalledTimes(1);
      }

      // Subsequent re-login with a non-empty token cleanly reconnects
      setHostAuthToken('token-gamma');
      await vi.waitFor(() => {
        expect(MockEventSource.instances).toHaveLength(2);
      });
      expect(authHeadersSeen).toEqual(['Bearer token-alpha', 'Bearer token-gamma']);
      expect(MockEventSource.instances[1].url).toContain('ticket=logout-seq-2');
      expect(MockEventSource.instances[1].closed).toBe(false);

      unsub();
      expect(MockEventSource.instances[1].closed).toBe(true);
    }
  });

  it('preserves loggedOut on standalone HostEventStreamClient across post-logout empty clears and preserves Desktop null -> null resetAuth recovery', async () => {
    const authHeadersSeen: string[] = [];
    let ticketCounter = 0;
    const fetchMock = vi.fn().mockImplementation(async (_url: string, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      authHeadersSeen.push(headers.Authorization ?? '');
      ticketCounter += 1;
      return {
        ok: true,
        json: async () => ({ ticket: `standalone-seq-${ticketCounter}`, expires_in_secs: 30 }),
      };
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    setHostAuthToken('token-alpha');
    const standalone = new HostEventStreamClient();
    const unsubA = standalone.subscribe(['host.plugin.*'], () => {});
    const unsubB = standalone.subscribe(['host.plugin.*'], () => {});

    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(1);
    });
    expect(authHeadersSeen).toEqual(['Bearer token-alpha']);

    // Logout via '' then redundant clear to null and '   ' plus manual resetAuth()
    setHostAuthToken('');
    standalone.resetAuth();
    expect(MockEventSource.instances[0].closed).toBe(true);
    expect(MockEventSource.instances).toHaveLength(1);

    setHostAuthToken(null);
    standalone.resetAuth();
    setHostAuthToken('   ');
    unsubA();
    expect(MockEventSource.instances).toHaveLength(1);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // Re-login reconnects cleanly on standalone client
    setHostAuthToken('token-gamma');
    standalone.resetAuth();
    await vi.waitFor(() => {
      expect(MockEventSource.instances).toHaveLength(2);
    });
    expect(authHeadersSeen).toEqual(['Bearer token-alpha', 'Bearer token-gamma']);
    expect(MockEventSource.instances[1].url).toContain('ticket=standalone-seq-2');
    unsubB();

    // Desktop unauthenticated null -> null manual resetAuth() after confirmed 401 authHalted still reconnects
    hostEventStream.closeAll();
    MockEventSource.instances = [];
    setHostAuthToken(null);
    globalThis.fetch = vi.fn<typeof fetch>().mockResolvedValue({
      status: 401,
      ok: false,
    } as unknown as Response);

    vi.useFakeTimers();
    const unsubDesktop = hostEventStream.subscribe(['host.plugin.*'], () => {});
    expect(MockEventSource.instances).toHaveLength(1);
    MockEventSource.instances[0].onerror?.();
    await vi.advanceTimersByTimeAsync(650);
    expect(MockEventSource.instances).toHaveLength(2);
    MockEventSource.instances[1].onerror?.();
    await Promise.resolve();
    await Promise.resolve();
    expect(hostEventStream.isAuthHalted()).toBe(true);

    hostEventStream.resetAuth();
    expect(hostEventStream.isAuthHalted()).toBe(false);
    expect(MockEventSource.instances).toHaveLength(3);
    expect(MockEventSource.instances[2].url).toBe('/api/v1/events/stream?topics=host.plugin.*');

    unsubDesktop();
  });

  it('strictly validates event topic patterns and refuses to widen empty topic lists to wildcard', () => {
    expect(validateEventTopicPattern('*')).toBe('*');
    expect(validateEventTopicPattern('plan.updated')).toBe('plan.updated');
    expect(validateEventTopicPattern('host.plugin.*')).toBe('host.plugin.*');
    expect(validateEventTopicPattern('demo:v1_a-b*')).toBe('demo:v1_a-b*');
    expect(validateEventTopicPattern('a'.repeat(128))).toBe('a'.repeat(128));

    const invalidTopics = [
      '',
      '   ',
      'a'.repeat(129),
      'a,b',
      'plan updated',
      ' plan.updated',
      'plan.updated ',
      'plan\nupdated',
      'plan\u0000updated',
      '.leading.dot',
      'mid*wild',
      'double.**',
    ];
    for (const bad of invalidTopics) {
      expect(() => validateEventTopicPattern(bad)).toThrow();
    }

    const client = new HostEventStreamClient();
    expect(() => client.subscribe([], () => {})).toThrow(/At least one event topic/i);
    expect(() => client.subscribe([''], () => {})).toThrow();
    expect(() => client.subscribe(['   '], () => {})).toThrow();
    expect(() => client.subscribe(['demo.ok', 'bad,topic'], () => {})).toThrow();
    expect(MockEventSource.instances).toHaveLength(0);
  });
});
