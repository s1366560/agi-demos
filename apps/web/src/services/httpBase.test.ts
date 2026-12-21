import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  AgiStackTerminalWsClient,
  AgiStackWsClient,
  HttpError,
  isAllowedPluginAssetUrl,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  pluginWsUrl,
  requestJson,
  retryIdentity,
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

    await vi.advanceTimersByTimeAsync(650);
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

    await vi.advanceTimersByTimeAsync(650);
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

  it('preserves the scoped terminal activation and session when adding a ticket', async () => {
    setHostAuthToken(crypto.randomUUID());
    globalThis.fetch = vi.fn<typeof fetch>().mockResolvedValue(mockJsonResponse(200, { ticket: 'test' }));
    const receive = vi.fn();
    const term = new AgiStackTerminalWsClient('term-42', receive, vi.fn(),
      path => '/api/v1/p/agistack.dev-workspace/ws' + path + '?activation=abc', 'a&b');
    term.connect();
    await flushMicrotasks();
    const ws = MockWebSocket.instances[0];
    const url = new URL(ws.url);
    expect(url.pathname).toBe('/api/v1/p/agistack.dev-workspace/ws/terminals/term-42');
    expect(Object.fromEntries(url.searchParams)).toEqual({ activation: 'abc', session_id: 'a&b', ticket: 'test' });
    term.close();
    ws.onmessage?.(new MessageEvent('message', { data: '{"type":"output","data":"stale"}' }));
    expect(receive).not.toHaveBeenCalled();
  });

  it('blocks commands on an existing terminal while identity is uncertain and after account rotation', async () => {
    setHostAuthToken(crypto.randomUUID());
    globalThis.fetch = vi.fn<typeof fetch>().mockResolvedValueOnce(mockJsonResponse(200, {ticket: 'terminal'}))
      .mockResolvedValueOnce(mockJsonResponse(503, {}));
    const term = new AgiStackTerminalWsClient('t', () => {}, () => {});
    term.connect();
    await flushMicrotasks();
    const ws = MockWebSocket.instances[0];
    ws.triggerOpen();
    retryIdentity();
    term.send({type:'input',data:'input'});
    await flushMicrotasks();
    setHostAuthToken(crypto.randomUUID());
    term.send({type:'input',data:'new user'});
    expect(ws.sent).toHaveLength(0);
    expect(ws.closed).toBe(true);
    term.close();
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

  it('halts AgiStackWsClient reconnect on 401/403 ticket failure and resumes cleanly on token rotation or halts on logout', async () => {
    vi.useFakeTimers();
    setHostAuthToken('expired-jwt');
    let attempt = 0;
    const fetchMock = vi.fn<typeof fetch>(async () => {
      attempt += 1;
      if (attempt === 1) {
        return {
          ok: false,
          status: 401,
          statusText: 'Unauthorized',
          text: async () => 'token expired',
          json: async () => ({ error: 'token expired' }),
        } as unknown as Response;
      }
      return mockJsonResponse(200, { ticket: `tkt-fresh-${attempt}`, expires_in_secs: 30 });
    });
    globalThis.fetch = fetchMock;

    const statuses: boolean[] = [];
    const wsClient = new AgiStackWsClient(() => {}, (c) => statuses.push(c));
    wsClient.connect();
    await flushMicrotasks();

    expect(wsClient.isAuthHalted()).toBe(true);
    expect(MockWebSocket.instances).toHaveLength(0);

    // Advancing timers must NOT retry while auth-halted
    await vi.advanceTimersByTimeAsync(15_000);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // Rotating to a fresh token clears authHalted and reconnects
    setHostAuthToken('fresh-jwt-2');
    await flushMicrotasks();
    expect(wsClient.isAuthHalted()).toBe(false);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(MockWebSocket.instances[0].url).toContain('ticket=tkt-fresh-2');

    // Logging out closes active socket and does NOT reconnect unauthenticated
    setHostAuthToken(null);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(MockWebSocket.instances[0].closed).toBe(true);
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(fetchMock).toHaveBeenCalledTimes(2);

    wsClient.close();
  });

  it('enforces strict pluginId and scoped relative path containment on pluginRouteUrl, pluginWsUrl, pluginAssetUrl, and isAllowedPluginAssetUrl', () => {
    const rev = 'a'.repeat(64);
    expect(pluginRouteUrl('demo.plugin', '/sessions?limit=10')).toBe(
      '/api/v1/p/demo.plugin/sessions?limit=10',
    );
    expect(pluginRouteUrl('demo.plugin', 'items/1')).toBe('/api/v1/p/demo.plugin/items/1');
    expect(pluginWsUrl('demo.plugin', '/stream?x=1')).toBe('/api/v1/p/demo.plugin/ws/stream?x=1');
    expect(pluginAssetUrl('demo.plugin', 'ui/index.html')).toBe(
      '/api/v1/plugins/demo.plugin/assets/ui/index.html',
    );
    expect(pluginAssetUrl('demo.plugin', `ui/index.html?rev=${rev}`)).toBe(
      `/api/v1/plugins/demo.plugin/assets/ui/index.html?rev=${rev}`,
    );
    expect(
      isAllowedPluginAssetUrl(
        `/api/v1/plugins/demo.plugin/assets/ui/index.html?rev=${rev}`,
        'demo.plugin',
      ),
    ).toBe(true);

    // Invalid plugin IDs
    for (const badId of ['', 'BadUpper', '../evil', 'a/b', 'a b', 'a'.repeat(129)]) {
      expect(() => pluginRouteUrl(badId, '/ok')).toThrow();
      expect(() => pluginWsUrl(badId, '/ok')).toThrow();
      expect(() => pluginAssetUrl(badId, 'ui/index.html')).toThrow();
    }

    // Traversal, double-encoding, scheme, control chars, hash, backslash, malformed percent
    const adversarialPaths = [
      '/../../auth/api-keys',
      '../other/secret',
      '/%2e%2e/other/secret',
      '/%252e%252e/other/secret',
      '/ui%2f..%2fsecret',
      '/a\\b',
      '/a#frag',
      '//evil.example/x',
      'https://evil.example/x',
      'javascript:alert(1)',
      '/%ZZ',
      '/a\u0000b',
      '/a\r\nb',
      '/a//b',
      '/./x',
    ];
    for (const badPath of adversarialPaths) {
      expect(() => pluginRouteUrl('demo.plugin', badPath)).toThrow();
      expect(() => pluginWsUrl('demo.plugin', badPath)).toThrow();
      expect(() => pluginAssetUrl('demo.plugin', badPath)).toThrow();
    }

    // Asset-specific restrictions: non-empty path and rev-only query
    expect(() => pluginAssetUrl('demo.plugin', '')).toThrow();
    expect(() => pluginAssetUrl('demo.plugin', '/')).toThrow();
    expect(() => pluginAssetUrl('demo.plugin', 'ui/index.html?evil=1')).toThrow();
    expect(() => pluginAssetUrl('demo.plugin', 'ui/index.html?rev=short')).toThrow();
    expect(
      isAllowedPluginAssetUrl('/api/v1/plugins/other.plugin/assets/ui/index.html', 'demo.plugin'),
    ).toBe(false);
  });

  it('hardens requestJson (HttpError, Headers normalization, FormData/Blob, 204, text/*, AbortSignal) and strips spoofed credential headers in pluginFetch', async () => {
    setHostAuthToken('real-host-jwt');
    const seenInits: RequestInit[] = [];

    globalThis.fetch = vi.fn<typeof fetch>(async (input, init) => {
      seenInits.push(init ?? {});
      const url = String(input);
      if (url.endsWith('/err')) {
        return {
          ok: false,
          status: 403,
          statusText: 'Forbidden',
          text: async () => 'denied',
        } as unknown as Response;
      }
      if (url.endsWith('/empty')) {
        return {
          ok: true,
          status: 204,
          statusText: 'No Content',
          headers: new Headers(),
        } as unknown as Response;
      }
      if (url.endsWith('/plain')) {
        return {
          ok: true,
          status: 200,
          statusText: 'OK',
          headers: new Headers({ 'content-type': 'text/plain; charset=utf-8' }),
          text: async () => 'hello text',
        } as unknown as Response;
      }
      return {
        ok: true,
        status: 200,
        statusText: 'OK',
        headers: new Headers({ 'content-type': 'application/json' }),
        json: async () => ({ ok: true }),
      } as unknown as Response;
    });

    // 1. HttpError preserves status and bodyText
    await expect(requestJson('/api/v1/err')).rejects.toSatisfy(
      (e: unknown) => e instanceof HttpError && e.status === 403 && e.bodyText === 'denied',
    );

    // 2. 204 No Content and text/plain responses
    expect(await requestJson('/api/v1/empty')).toBeUndefined();
    expect(await requestJson<string>('/api/v1/plain')).toBe('hello text');

    // 3. FormData omits default application/json Content-Type & forwards AbortSignal
    const ctrl = new AbortController();
    const form = new FormData();
    form.set('k', 'v');
    await requestJson('/api/v1/upload', { method: 'POST', body: form, signal: ctrl.signal });
    const uploadInit = seenInits[seenInits.length - 1];
    const uploadHeaders = uploadInit.headers as Record<string, string>;
    expect(uploadHeaders['Content-Type']).toBeUndefined();
    expect(uploadInit.signal).toBe(ctrl.signal);

    // 4. pluginFetch strips spoofed Authorization/IPC/ApiKey/Cookie headers (case-insensitive) across Headers and tuple arrays
    const spoofed = new Headers({
      Authorization: 'Bearer spoofed',
      'X-AgiStack-IPC-Secret': 'stolen',
      'x-api-key': 'spoof-key',
      Cookie: 'sid=evil',
      'X-Custom-Plugin': 'allowed',
    });
    await pluginFetch('demo.plugin', '/ping', { headers: spoofed });
    const pluginHeaders = seenInits[seenInits.length - 1].headers as Record<string, string>;
    expect(pluginHeaders.Authorization).toBe('Bearer real-host-jwt');
    expect(pluginHeaders['x-agistack-ipc-secret']).toBeUndefined();
    expect(pluginHeaders['X-AgiStack-IPC-Secret']).toBeUndefined();
    expect(pluginHeaders['x-api-key']).toBeUndefined();
    expect(pluginHeaders.cookie).toBeUndefined();
    expect(pluginHeaders.Cookie).toBeUndefined();
    expect(pluginHeaders['x-custom-plugin']).toBe('allowed');

    // 5. pluginFetch strips whitespace-padded credential header keys in plain objects
    await pluginFetch('demo.plugin', '/ping', {
      headers: {
        ' Authorization ': 'Bearer padded-spoof',
        ' x-agistack-ipc-secret ': 'padded-ipc',
        ' X-Api-Key ': 'padded-key',
        ' Cookie ': 'sid=padded',
        'X-Custom-Allowed': 'ok',
      },
    });
    const paddedHeaders = seenInits[seenInits.length - 1].headers as Record<string, string>;
    expect(paddedHeaders.Authorization).toBe('Bearer real-host-jwt');
    expect(paddedHeaders[' Authorization ']).toBeUndefined();
    expect(paddedHeaders[' x-agistack-ipc-secret ']).toBeUndefined();
    expect(paddedHeaders[' X-Api-Key ']).toBeUndefined();
    expect(paddedHeaders[' Cookie ']).toBeUndefined();
    expect(paddedHeaders['X-Custom-Allowed']).toBe('ok');
  });

  it('detects half-open dead AgiStackWsClient sockets after >65s silence on visibilitychange and online without disturbing active sockets', async () => {
    const statuses: boolean[] = [];
    const client = new AgiStackWsClient(
      () => {},
      (c) => statuses.push(c),
    );
    client.connect();
    const ws1 = MockWebSocket.instances[0];
    ws1.triggerOpen();
    expect(statuses).toEqual([true]);

    // Activity at 40s resets staleness timer -> visibilitychange at 80s (only 40s idle) must NOT reconnect
    await vi.advanceTimersByTimeAsync(40_000);
    ws1.onmessage?.(new MessageEvent('message', { data: JSON.stringify({ wire: 'error', message: 'ping' }) }));
    await vi.advanceTimersByTimeAsync(40_000);
    Object.defineProperty(document, 'hidden', { configurable: true, value: false });
    document.dispatchEvent(new Event('visibilitychange'));
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(ws1.closed).toBe(false);

    // Silence > 65s (simulated laptop sleep) -> visibilitychange detects half-open socket and reconnects
    await vi.advanceTimersByTimeAsync(70_000);
    document.dispatchEvent(new Event('visibilitychange'));
    expect(ws1.closed).toBe(true);
    expect(MockWebSocket.instances).toHaveLength(2);
    expect(statuses).toEqual([true, false]);

    const ws2 = MockWebSocket.instances[1];
    ws2.triggerOpen();
    expect(statuses).toEqual([true, false, true]);

    // Silence > 65s + online event (WiFi switch) also reconnects half-open socket
    await vi.advanceTimersByTimeAsync(70_000);
    window.dispatchEvent(new Event('online'));
    expect(ws2.closed).toBe(true);
    expect(MockWebSocket.instances).toHaveLength(3);

    // close() detaches visibilitychange and online watchdogs cleanly
    client.close();
    await vi.advanceTimersByTimeAsync(120_000);
    document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('online'));
    expect(MockWebSocket.instances).toHaveLength(3);
  });
});
