import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  hostEventStream,
  HostEventStreamClient,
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

  it('caps pre-open EventSource errors to halt 403 viewer loops and resumes on resetAuth', async () => {
    vi.useFakeTimers();
    const client = new HostEventStreamClient();
    const unsub = client.subscribe(['host.plugin.*'], () => {});

    expect(MockEventSource.instances).toHaveLength(1);
    // First pre-open error schedules 1 retry
    MockEventSource.instances[0].onerror?.();
    expect(client.isAuthHalted()).toBe(false);
    await vi.advanceTimersByTimeAsync(500);
    expect(MockEventSource.instances).toHaveLength(2);

    // Second consecutive pre-open error halts reconnect storm
    MockEventSource.instances[1].onerror?.();
    expect(client.isAuthHalted()).toBe(true);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(MockEventSource.instances).toHaveLength(2);

    // Calling resetAuth clears halt and reconnects cleanly
    client.resetAuth();
    expect(client.isAuthHalted()).toBe(false);
    expect(MockEventSource.instances).toHaveLength(3);
    MockEventSource.instances[2].onopen?.();

    unsub();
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
    await vi.advanceTimersByTimeAsync(500);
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

    // Desktop unauthenticated null -> null manual resetAuth() after authHalted still reconnects
    hostEventStream.closeAll();
    MockEventSource.instances = [];
    setHostAuthToken(null);

    vi.useFakeTimers();
    const unsubDesktop = hostEventStream.subscribe(['host.plugin.*'], () => {});
    expect(MockEventSource.instances).toHaveLength(1);
    MockEventSource.instances[0].onerror?.();
    await vi.advanceTimersByTimeAsync(500);
    expect(MockEventSource.instances).toHaveLength(2);
    MockEventSource.instances[1].onerror?.();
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
