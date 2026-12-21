import {
  API_BASE,
  getHostAuthToken,
  jitterBackoffMs,
  onHostAuthTokenChange,
  requestWsTicket,
  pluginRouteUrl,
} from '@/services/httpBase';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';

export type HostEventListener = (event: EventStreamFrameDto) => void;
export type HostEventStatusListener = (connected: boolean) => void;
export type HostEventConnectionState = 'idle' | 'live' | 'reconnecting' | 'offline' | 'auth_expired';
export type HostEventConnectionStateListener = (state: HostEventConnectionState) => void;

interface SubscriptionEntry {
  readonly id: number;
  readonly topics: readonly string[];
  readonly listener: HostEventListener;
}

const PRE_OPEN_AUTH_PROBE_THRESHOLD = 2;
const BASE_RECONNECT_MS = 500;
const MAX_RECONNECT_MS = 30_000;
const EVENT_TOPIC_PATTERN_RE = /^(?:\*|[a-zA-Z0-9][a-zA-Z0-9._:-]{0,127}(?:\.\*|\*)?)$/;

export function validateEventTopicPattern(raw: string): string {
  if (typeof raw !== 'string') {
    throw new Error('Event topic pattern must be a string');
  }
  if (raw.length < 1 || raw.length > 128) {
    throw new Error(`Invalid event topic pattern length (${raw.length}): must be 1..=128`);
  }
  if (/[\s,]/.test(raw)) {
    throw new Error(`Event topic pattern contains forbidden whitespace or comma: '${raw}'`);
  }
  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      throw new Error('Event topic pattern contains control characters');
    }
  }
  if (!EVENT_TOPIC_PATTERN_RE.test(raw)) {
    throw new Error(`Invalid event topic pattern: '${raw}'`);
  }
  return raw;
}

function topicMatches(pattern: string, topic: string): boolean {
  if (pattern === '*' || pattern === topic) return true;
  if (pattern.endsWith('*')) {
    const prefix = pattern.slice(0, -1);
    return topic.startsWith(prefix);
  }
  return false;
}

function isAuthStatusError(err: unknown): boolean {
  if (err && typeof err === 'object' && 'status' in err) {
    const status = (err as { status?: unknown }).status;
    if (typeof status === 'number') {
      return status === 401 || status === 403;
    }
  }
  const msg = (err instanceof Error ? err.message : String(err)).trim();
  return /^HTTP\s+(401|403)\b/i.test(msg);
}

function isValidEventStreamFrame(val: unknown): val is EventStreamFrameDto {
  if (val === null || typeof val !== 'object' || Array.isArray(val)) {
    return false;
  }
  const topic = (val as Record<string, unknown>).topic;
  return typeof topic === 'string' && topic.trim().length > 0;
}

/**
 * Shared multiplexed Server-Sent Events (SSE) client connected to the pure
 * Host Event Bus endpoint `GET /api/v1/events/stream?topics=...`.
 *
 * - Reference-counted: opens lazily on first subscriber, closes cleanly on last unsubscribe.
 * - Authenticated via single-use `?ticket=` minted from `POST /api/v1/ws/ticket`
 *   whenever a bearer token is active (never leaks long-lived credentials in query strings).
 * - Tracks `lastEventSeq` and sends `?last_event_id=<seq>` on reconnect to replay missed frames.
 * - Halts reconnect storms only on confirmed `401`/`403` auth/RBAC denials (from ticket minting
 *   or an `/auth/me` probe for cookie/IPC sessions), never on transient network pre-open errors.
 */
export class HostEventStreamClient {
  constructor(private readonly endpoint = `${API_BASE}/events/stream`) {}

  private source: EventSource | null = null;
  private connecting = false;
  private opened = false;
  private authHalted = false;
  private loggedOut = false;
  private preOpenFailures = 0;
  private lastToken: string | null = null;
  private lastEventSeq: number | null = null;
  private listenersAttached = false;
  private nextId = 1;
  private connectSeq = 0;
  private reconnectDelayMs = BASE_RECONNECT_MS;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private activeTopicsKey = '';
  private readonly entries = new Map<number, SubscriptionEntry>();
  private readonly statusListeners = new Set<HostEventStatusListener>();
  private readonly stateListeners = new Set<HostEventConnectionStateListener>();
  private lastEmittedState: HostEventConnectionState = 'idle';

  private readonly handleOnline = (): void => {
    this.emitConnectionState();
    this.wakeOnOnline();
  };

  private readonly handleOffline = (): void => {
    this.emitConnectionState();
  };

  private readonly handleIdentityOk = (): void => {
    this.resetAuth();
  };

  private attachWindowListeners(): void {
    if (this.listenersAttached || typeof window === 'undefined') return;
    window.addEventListener('online', this.handleOnline);
    window.addEventListener('offline', this.handleOffline);
    window.addEventListener('agistack:identity-ok', this.handleIdentityOk);
    this.listenersAttached = true;
  }

  private detachWindowListeners(): void {
    if (!this.listenersAttached || typeof window === 'undefined') return;
    window.removeEventListener('online', this.handleOnline);
    window.removeEventListener('offline', this.handleOffline);
    window.removeEventListener('agistack:identity-ok', this.handleIdentityOk);
    this.listenersAttached = false;
  }

  subscribe(topics: readonly string[], listener: HostEventListener): () => void {
    if (!Array.isArray(topics) || topics.length === 0) {
      throw new Error('At least one event topic pattern is required');
    }
    const normalized = Array.from(new Set(topics.map((t) => validateEventTopicPattern(t))));
    const id = this.nextId++;
    this.entries.set(id, { id, topics: normalized, listener });
    this.loggedOut = false;
    this.attachWindowListeners();
    this.reconcileConnection();

    return () => {
      if (this.entries.delete(id)) {
        this.reconcileConnection();
      }
    };
  }

  onStatus(listener: HostEventStatusListener): () => void {
    this.statusListeners.add(listener);
    return () => {
      this.statusListeners.delete(listener);
    };
  }

  getConnectionState(): HostEventConnectionState {
    if (this.authHalted) return 'auth_expired';
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return 'offline';
    if (this.opened) return 'live';
    if (
      this.entries.size > 0 &&
      !this.loggedOut &&
      (this.connecting || this.reconnectTimer !== null || this.source !== null)
    ) {
      return 'reconnecting';
    }
    return 'idle';
  }

  onConnectionState(listener: HostEventConnectionStateListener): () => void {
    this.stateListeners.add(listener);
    try {
      listener(this.getConnectionState());
    } catch {
      // Isolate state listener errors
    }
    return () => {
      this.stateListeners.delete(listener);
    };
  }

  wakeOnOnline(): void {
    if (this.authHalted || this.loggedOut || this.entries.size === 0) return;
    this.preOpenFailures = 0;
    this.reconnectDelayMs = BASE_RECONNECT_MS;
    this.teardownActiveConnection();
    this.reconcileConnection();
  }

  resetAuth(): void {
    const prevToken = this.lastToken;
    const nextToken = getHostAuthToken()?.trim() || null;
    const isLogout = (prevToken !== null || this.loggedOut) && nextToken === null;
    if (nextToken !== prevToken || isLogout) {
      this.lastEventSeq = null;
    }
    this.authHalted = false;
    this.preOpenFailures = 0;
    this.reconnectDelayMs = BASE_RECONNECT_MS;
    this.lastToken = nextToken;
    this.teardownActiveConnection();
    if (isLogout) {
      this.loggedOut = true;
      this.emitStatus(false);
      return;
    }
    this.loggedOut = false;
    if (this.entries.size > 0) {
      this.reconcileConnection();
    } else {
      this.emitConnectionState();
    }
  }

  isAuthHalted(): boolean {
    return this.authHalted;
  }

  closeAll(): void {
    this.entries.clear();
    this.disconnect();
  }

  private emitConnectionState(): void {
    const next = this.getConnectionState();
    if (next === this.lastEmittedState) return;
    this.lastEmittedState = next;
    for (const listener of this.stateListeners) {
      try {
        listener(next);
      } catch {
        // Isolate state listener errors
      }
    }
  }

  private emitStatus(connected: boolean): void {
    this.emitConnectionState();
    for (const listener of this.statusListeners) {
      try {
        listener(connected);
      } catch {
        // Isolate status listener errors
      }
    }
  }

  private computeTopics(): string[] {
    const merged = new Set<string>();
    for (const entry of this.entries.values()) {
      for (const topic of entry.topics) {
        if (topic === '*') {
          return ['*'];
        }
        merged.add(topic);
      }
    }
    return Array.from(merged).sort();
  }

  private reconcileConnection(): void {
    if (this.entries.size === 0) {
      this.disconnect();
      return;
    }
    if (typeof EventSource === 'undefined') {
      return;
    }
    const currentToken = getHostAuthToken()?.trim() || null;
    if (currentToken !== this.lastToken) {
      const prevToken = this.lastToken;
      this.lastToken = currentToken;
      this.lastEventSeq = null;
      this.authHalted = false;
      this.preOpenFailures = 0;
      this.reconnectDelayMs = BASE_RECONNECT_MS;
      this.teardownActiveConnection();
      if (prevToken !== null && currentToken === null) {
        this.loggedOut = true;
        this.emitStatus(false);
        return;
      }
      this.loggedOut = false;
    }
    if (this.loggedOut || this.authHalted) {
      return;
    }
    const topics = this.computeTopics();
    const key = topics.join(',');
    if ((this.source || this.connecting) && this.activeTopicsKey === key) {
      return;
    }
    this.activeTopicsKey = key;
    this.connect(topics);
  }

  private connect(topics: string[]): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const seq = ++this.connectSeq;
    const prev = this.source;
    this.source = null;
    this.opened = false;
    prev?.close();

    const activeToken = getHostAuthToken()?.trim();
    if (!activeToken) {
      this.connecting = false;
      this.openEventSource(seq, topics, null);
      return;
    }
    this.connecting = true;
    void this.connectWithTicket(seq, topics);
  }

  private async connectWithTicket(seq: number, topics: string[]): Promise<void> {
    const tokenAtStart = this.lastToken;
    try {
      const { ticket } = await requestWsTicket();
      if (seq !== this.connectSeq || this.entries.size === 0) return;
      const currentToken = getHostAuthToken()?.trim() || null;
      if (currentToken !== tokenAtStart) {
        this.reconcileConnection();
        return;
      }
      this.openEventSource(seq, topics, ticket);
    } catch (err) {
      if (seq !== this.connectSeq || this.entries.size === 0) return;
      this.connecting = false;
      this.emitStatus(false);
      if ((getHostAuthToken()?.trim() || null) !== tokenAtStart) {
        this.reconcileConnection();
        return;
      }
      if (isAuthStatusError(err)) {
        this.authHalted = true;
        this.emitConnectionState();
        return;
      }
      this.scheduleReconnect();
    }
  }

  private async probeCookieAuthAndReconnect(seq: number): Promise<void> {
    this.connecting = true;
    this.emitConnectionState();
    try {
      if (typeof fetch === 'function') {
        const res = await fetch(`${API_BASE}/auth/me`, {
          method: 'GET',
          credentials: 'same-origin',
          cache: 'no-store',
        });
        void res.body?.cancel?.().catch(() => {});
        if (seq !== this.connectSeq || this.entries.size === 0 || this.loggedOut) return;
        if (res.status === 401 || res.status === 403) {
          this.connecting = false;
          this.authHalted = true;
          this.emitConnectionState();
          return;
        }
      }
    } catch {
      // Transient network error: keep authHalted false and continue backoff.
    }
    if (seq !== this.connectSeq || this.entries.size === 0 || this.loggedOut) return;
    this.connecting = false;
    if (!this.authHalted) {
      this.scheduleReconnect();
    }
  }

  private openEventSource(seq: number, topics: string[], ticket: string | null): void {
    if (typeof EventSource === 'undefined') {
      this.connecting = false;
      this.emitConnectionState();
      return;
    }
    const params = new URLSearchParams();
    params.set('topics', topics.join(','));
    if (ticket) {
      params.set('ticket', ticket);
    }
    if (this.lastEventSeq !== null) {
      params.set('last_event_id', String(this.lastEventSeq));
    }
    const url = `${this.endpoint}?${params.toString()}`;
    const es = new EventSource(url);
    this.connecting = false;
    this.opened = false;
    this.source = es;
    this.emitConnectionState();

    es.onopen = () => {
      if (this.source !== es || seq !== this.connectSeq) return;
      this.opened = true;
      this.authHalted = false;
      this.preOpenFailures = 0;
      this.reconnectDelayMs = BASE_RECONNECT_MS;
      this.emitStatus(true);
    };

    es.onmessage = (ev) => {
      if (this.source !== es || seq !== this.connectSeq) return;
      if (typeof ev.lastEventId === 'string' && ev.lastEventId.trim().length > 0) {
        const parsedId = Number(ev.lastEventId.trim());
        if (Number.isSafeInteger(parsedId) && parsedId > 0) {
          this.lastEventSeq = parsedId;
        }
      }
      if (typeof ev.data !== 'string') return;
      try {
        const parsed: unknown = JSON.parse(ev.data);
        if (!isValidEventStreamFrame(parsed)) return;
        if (
          typeof parsed.seq === 'number' &&
          Number.isSafeInteger(parsed.seq) &&
          parsed.seq > 0
        ) {
          this.lastEventSeq = parsed.seq;
        }
        for (const entry of this.entries.values()) {
          if (entry.topics.some((pat) => topicMatches(pat, parsed.topic))) {
            try {
              entry.listener(parsed);
            } catch {
              // Isolate subscriber errors
            }
          }
        }
      } catch {
        // Ignore non-JSON comments/keepalives
      }
    };

    es.onerror = () => {
      if (this.source !== es || seq !== this.connectSeq) return;
      this.source = null;
      this.connecting = false;
      es.close();
      this.emitStatus(false);
      if (!this.opened) {
        this.preOpenFailures += 1;
      }
      if (this.entries.size === 0 || this.authHalted || this.loggedOut) {
        return;
      }
      const hasBearerToken = Boolean(getHostAuthToken()?.trim());
      if (!this.opened && !hasBearerToken && this.preOpenFailures >= PRE_OPEN_AUTH_PROBE_THRESHOLD) {
        void this.probeCookieAuthAndReconnect(seq);
        return;
      }
      this.scheduleReconnect();
    };
  }

  private scheduleReconnect(): void {
    if (this.authHalted || this.loggedOut) return;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    const delay = jitterBackoffMs(this.reconnectDelayMs, MAX_RECONNECT_MS);
    this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, MAX_RECONNECT_MS);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (this.entries.size > 0 && !this.authHalted && !this.loggedOut) {
        this.reconcileConnection();
      }
    }, delay);
    this.emitConnectionState();
  }

  private teardownActiveConnection(): void {
    this.connectSeq += 1;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.connecting = false;
    this.opened = false;
    this.activeTopicsKey = '';
    const prev = this.source;
    this.source = null;
    prev?.close();
  }

  private disconnect(): void {
    this.detachWindowListeners();
    this.teardownActiveConnection();
    this.authHalted = false;
    this.preOpenFailures = 0;
    this.loggedOut = false;
    this.lastEventSeq = null;
    this.lastToken = getHostAuthToken()?.trim() || null;
    this.emitStatus(false);
  }
}

export const hostEventStream = new HostEventStreamClient();
onHostAuthTokenChange(() => hostEventStream.resetAuth());

export function subscribeHostEvents(
  topics: readonly string[],
  listener: HostEventListener,
): () => void {
  return hostEventStream.subscribe(topics, listener);
}

// Keep tenant-scoped sources entirely separate from the inspector, including retries.
const pluginStreams = new Map<string, { client: HostEventStreamClient; count: number }>();
onHostAuthTokenChange(() => {
  for (const { client } of pluginStreams.values()) client.resetAuth();
});

export function subscribePluginEvents(pluginId: string, topic: string, listener: HostEventListener) {
  const entry = pluginStreams.get(pluginId) ?? {
    client: new HostEventStreamClient(pluginRouteUrl(pluginId, '/events/stream')), count: 0,
  };
  const dispose = entry.client.subscribe([topic], (frame) => {
    if (frame.source_plugin === pluginId && !frame.topic.startsWith('wire.')) listener(frame);
  });
  pluginStreams.set(pluginId, entry);
  entry.count++;
  let closed = false;
  return () => {
    if (closed) return;
    closed = true;
    dispose();
    if (--entry.count === 0) pluginStreams.delete(pluginId);
  };
}
