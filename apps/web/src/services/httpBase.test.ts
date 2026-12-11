import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  AgiStackTerminalWsClient,
  AgiStackWsClient,
  setHostAuthToken,
} from '@/services/httpBase';

class MockWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  static instances: MockWebSocket[] = [];

  readonly url: string;
  readyState = MockWebSocket.CONNECTING;
  sent: string[] = [];
  closed = false;
  onopen: ((ev: Event) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    MockWebSocket.instances.push(this);
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    this.closed = true;
    this.readyState = MockWebSocket.CLOSED;
  }

  triggerOpen(): void {
    this.readyState = MockWebSocket.OPEN;
    this.onopen?.(new Event('open'));
  }

  triggerClose(): void {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.(new Event('close') as CloseEvent);
  }
}

function mockJsonResponse(status: number, body: unknown): Response {
  const serialized = typeof body === 'string' ? body : JSON.stringify(body);
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: status === 200 ? 'OK' : 'Error',
    json: async () => body,
    text: async () => serialized,
  } as unknown as Response;
}

async function flushMicrotasks(): Promise<void> {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

describe('WebSocket one-time ticket clients (httpBase)', () => {
  const originalWebSocket = globalThis.WebSocket;
  const originalFetch = globalThis.fetch;

  beforeEach(() => {
    vi.useFakeTimers();
    MockWebSocket.instances = [];
    setHostAuthToken(null);
    globalThis.WebSocket = MockWebSocket as unknown as typeof WebSocket;
  });

  afterEach(() => {
    setHostAuthToken(null);
    globalThis.WebSocket = originalWebSocket;
    globalThis.fetch = originalFetch;
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('mints one-time tickets in Cloud bearer mode, queues commands, and mints fresh tickets on reconnect', async () => {
    setHostAuthToken('jwt-abc-secret');
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(mockJsonResponse(200, { ticket: 'tkt-1', expires_in_secs: 30 }))
      .mockResolvedValueOnce(mockJsonResponse(200, { ticket: 'tkt-2', expires_in_secs: 30 }));
    globalThis.fetch = fetchMock;

    const statuses: boolean[] = [];
    const client = new AgiStackWsClient(
      () => {},
      (connected) => statuses.push(connected),
    );
    client.connect();
    // Queue a command while ticket fetch is still in flight.
    client.send({ type: 'subscribe', session_id: 'sess-1' });
    expect(MockWebSocket.instances).toHaveLength(0);

    await flushMicrotasks();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [reqUrl, reqInit] = fetchMock.mock.calls[0];
    expect(reqUrl).toBe('/api/v1/ws/ticket');
    expect(reqInit?.method).toBe('POST');
    expect((reqInit?.headers as Record<string, string>).Authorization).toBe(
      'Bearer jwt-abc-secret',
    );

    expect(MockWebSocket.instances).toHaveLength(1);
    const ws1 = MockWebSocket.instances[0];
    expect(ws1.url).toContain('/api/v1/ws?ticket=tkt-1');
    expect(ws1.url).not.toContain('token=');
    expect(ws1.url).not.toContain('jwt-abc-secret');

    ws1.triggerOpen();
    expect(statuses).toEqual([true]);
    expect(ws1.sent).toHaveLength(1);
    expect(JSON.parse(ws1.sent[0])).toEqual({ type: 'subscribe', session_id: 'sess-1' });

    // Disconnect -> backoff -> mints a brand-new tkt-2 on reconnect.
    ws1.triggerClose();
    expect(statuses).toEqual([true, false]);

    await vi.advanceTimersByTimeAsync(500);
    await flushMicrotasks();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(MockWebSocket.instances).toHaveLength(2);
    expect(MockWebSocket.instances[1].url).toContain('/api/v1/ws?ticket=tkt-2');
    expect(MockWebSocket.instances[1].url).not.toContain('tkt-1');

    client.close();
  });

  it('aborts cleanly if close() is called while ticket fetch is in flight', async () => {
    setHostAuthToken('jwt-abort-test');
    let resolveTicket!: (resp: Response) => void;
    const fetchMock = vi.fn<typeof fetch>(
      () =>
        new Promise<Response>((resolve) => {
          resolveTicket = resolve;
        }),
    );
    globalThis.fetch = fetchMock;

    const client = new AgiStackWsClient(() => {}, () => {});
    client.connect();
    client.close();

    resolveTicket(mockJsonResponse(200, { ticket: 'tkt-late', expires_in_secs: 30 }));
    await flushMicrotasks();

    expect(MockWebSocket.instances).toHaveLength(0);
  });

  it('retries with backoff when ticket fetch fails and succeeds once host recovers', async () => {
    setHostAuthToken('jwt-retry-test');
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(mockJsonResponse(503, 'service unavailable'))
      .mockResolvedValueOnce(mockJsonResponse(200, { ticket: 'tkt-recovered', expires_in_secs: 30 }));
    globalThis.fetch = fetchMock;

    const statuses: boolean[] = [];
    const client = new AgiStackWsClient(
      () => {},
      (c) => statuses.push(c),
    );
    client.connect();
    await flushMicrotasks();

    expect(MockWebSocket.instances).toHaveLength(0);
    expect(statuses).toEqual([false]);

    await vi.advanceTimersByTimeAsync(500);
    await flushMicrotasks();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(MockWebSocket.instances[0].url).toContain('/api/v1/ws?ticket=tkt-recovered');
    client.close();
  });

  it('acquires ticket for AgiStackTerminalWsClient in Cloud bearer mode and handles abort', async () => {
    setHostAuthToken('jwt-term-secret');
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(mockJsonResponse(200, { ticket: 'tkt-term-1', expires_in_secs: 30 }));
    globalThis.fetch = fetchMock;

    const statuses: boolean[] = [];
    const term = new AgiStackTerminalWsClient(
      'term-42',
      () => {},
      (c) => statuses.push(c),
    );
    term.connect();
    await flushMicrotasks();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(MockWebSocket.instances).toHaveLength(1);
    const ws = MockWebSocket.instances[0];
    expect(ws.url).toContain('/api/v1/p/agistack.dev-workspace/ws/terminals/term-42?ticket=tkt-term-1');
    expect(ws.url).not.toContain('token=');
    expect(ws.url).not.toContain('jwt-term-secret');
    ws.triggerOpen();
    expect(statuses).toEqual([true]);
    term.close();

    // Verify abort during in-flight ticket fetch prevents socket creation.
    let resolveLate!: (resp: Response) => void;
    globalThis.fetch = vi.fn<typeof fetch>(
      () =>
        new Promise<Response>((resolve) => {
          resolveLate = resolve;
        }),
    );
    const term2 = new AgiStackTerminalWsClient('term-99', () => {}, () => {});
    term2.connect();
    term2.close();
    resolveLate(mockJsonResponse(200, { ticket: 'tkt-term-late', expires_in_secs: 30 }));
    await flushMicrotasks();
    expect(MockWebSocket.instances).toHaveLength(1);
  });

  it('opens WebSockets synchronously without calling /ws/ticket when authToken is null (Desktop IPC / local mode)', () => {
    setHostAuthToken(null);
    const fetchMock = vi.fn<typeof fetch>();
    globalThis.fetch = fetchMock;

    const mainWs = new AgiStackWsClient(() => {}, () => {});
    mainWs.connect();
    const termWs = new AgiStackTerminalWsClient('term-ipc', () => {}, () => {});
    termWs.connect();

    expect(fetchMock).not.toHaveBeenCalled();
    expect(MockWebSocket.instances).toHaveLength(2);
    expect(MockWebSocket.instances[0].url).toMatch(/\/api\/v1\/ws$/);
    expect(MockWebSocket.instances[0].url).not.toContain('ticket=');
    expect(MockWebSocket.instances[0].url).not.toContain('token=');
    expect(MockWebSocket.instances[1].url).toMatch(
      /\/api\/v1\/p\/agistack\.dev-workspace\/ws\/terminals\/term-ipc$/,
    );

    mainWs.close();
    termWs.close();
  });
});
