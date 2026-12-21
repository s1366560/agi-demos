import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TerminalServerFrame } from '@/generated/TerminalServerFrame';
import { setHostAuthToken } from './httpBase';
import { AgiStackTerminalWsClient, type TerminalWsState } from './terminalWsClient';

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

  triggerMessage(frame: TerminalServerFrame): void {
    this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(frame) }));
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

describe('AgiStackTerminalWsClient', () => {
  const origWebSocket = globalThis.WebSocket;
  const origFetch = globalThis.fetch;

  beforeEach(() => {
    vi.useFakeTimers();
    MockWebSocket.instances = [];
    setHostAuthToken(null);
    globalThis.WebSocket = MockWebSocket as unknown as typeof WebSocket;
  });

  afterEach(() => {
    setHostAuthToken(null);
    globalThis.WebSocket = origWebSocket;
    globalThis.fetch = origFetch;
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('auto-reconnects with jittered exponential backoff up to 30s and resets delay on open', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0.5); // jitter factor = 1.0
    const statuses: boolean[] = [];
    const states: TerminalWsState[] = [];
    const client = new AgiStackTerminalWsClient(
      'term-1',
      () => {},
      (c) => statuses.push(c),
      undefined,
      'sess-1',
      (s) => states.push(s),
    );

    client.connect();
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(states).toEqual(['connecting']);

    MockWebSocket.instances[0].triggerOpen();
    expect(statuses).toEqual([true]);
    expect(states).toEqual(['connecting', 'connected']);

    // Unexpected close -> schedules 500ms retry
    MockWebSocket.instances[0].triggerClose();
    expect(statuses).toEqual([true, false]);
    expect(states).toEqual(['connecting', 'connected', 'reconnecting']);

    await vi.advanceTimersByTimeAsync(499);
    expect(MockWebSocket.instances).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(MockWebSocket.instances).toHaveLength(2);

    // Second close before open -> doubles to 1000ms
    MockWebSocket.instances[1].triggerClose();
    await vi.advanceTimersByTimeAsync(999);
    expect(MockWebSocket.instances).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(MockWebSocket.instances).toHaveLength(3);

    // Open succeeds -> resets backoff back to 500ms
    MockWebSocket.instances[2].triggerOpen();
    expect(states[states.length - 1]).toBe('connected');

    client.close();
    expect(states[states.length - 1]).toBe('disconnected');
  });

  it('halts on confirmed 401/403 ticket failure and resumes cleanly on agistack:identity-ok', async () => {
    setHostAuthToken('jwt-expired');
    let attempt = 0;
    const fetchMock = vi.fn<typeof fetch>(async () => {
      attempt += 1;
      if (attempt === 1) {
        return mockJsonResponse(401, 'unauthorized');
      }
      return mockJsonResponse(200, { ticket: 'tkt-restored', expires_in_secs: 30 });
    });
    globalThis.fetch = fetchMock;

    const states: TerminalWsState[] = [];
    const client = new AgiStackTerminalWsClient(
      'term-auth',
      () => {},
      () => {},
      undefined,
      null,
      (s) => states.push(s),
    );
    client.connect();
    await flushMicrotasks();

    expect(client.isAuthHalted()).toBe(true);
    expect(states).toEqual(['connecting', 'auth_expired']);
    expect(MockWebSocket.instances).toHaveLength(0);

    // Timer advance and online must not retry while auth-halted
    window.dispatchEvent(new Event('online'));
    await vi.advanceTimersByTimeAsync(30_000);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // Verified identity resumes connection
    window.dispatchEvent(new Event('agistack:identity-ok'));
    await flushMicrotasks();

    expect(client.isAuthHalted()).toBe(false);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(MockWebSocket.instances[0].url).toContain('ticket=tkt-restored');

    client.close();
  });

  it('wakes immediately on online event and tears down timers and listeners cleanly on close()', async () => {
    const client = new AgiStackTerminalWsClient('term-online', () => {}, () => {});
    client.connect();
    expect(MockWebSocket.instances).toHaveLength(1);

    // Fail multiple times so backoff grows
    MockWebSocket.instances[0].triggerClose();
    await vi.advanceTimersByTimeAsync(700);
    expect(MockWebSocket.instances).toHaveLength(2);
    MockWebSocket.instances[1].triggerClose();

    // Online wakes immediately without waiting for 1000ms backoff
    window.dispatchEvent(new Event('online'));
    expect(MockWebSocket.instances).toHaveLength(3);

    // Close tears down timers and listeners cleanly
    MockWebSocket.instances[2].triggerClose();
    client.close();
    window.dispatchEvent(new Event('online'));
    window.dispatchEvent(new Event('agistack:identity-ok'));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(MockWebSocket.instances).toHaveLength(3);
  });

  it('does not auto-reconnect after receiving a terminal exit frame', async () => {
    const frames: TerminalServerFrame[] = [];
    const states: TerminalWsState[] = [];
    const client = new AgiStackTerminalWsClient(
      'term-exit',
      (f) => frames.push(f),
      () => {},
      undefined,
      null,
      (s) => states.push(s),
    );
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.triggerOpen();
    ws.triggerMessage({ type: 'exit', message: 'shell exited' });
    ws.triggerClose();

    await vi.advanceTimersByTimeAsync(30_000);
    expect(frames).toEqual([{ type: 'exit', message: 'shell exited' }]);
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(states[states.length - 1]).toBe('disconnected');

    client.close();
  });
});
