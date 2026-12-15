import {
  API_BASE,
  getHostAuthToken,
  onHostAuthTokenChange,
  requestWsTicket,
  pluginRouteUrl,
} from '@/services/httpBase';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';

export type HostEventListener = (event: EventStreamFrameDto) => void;
export type HostEventStatusListener = (connected: boolean) => void;

interface SubscriptionEntry {
  readonly id: number;
  readonly topics: readonly string[];
  readonly listener: HostEventListener;
}

const MAX_PRE_OPEN_FAILURES = 2;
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
 * - Prevents concurrent double ticket minting while an identical-topic connect is in flight.
 * - Halts reconnect storms cleanly on `401`/`403` auth/RBAC denials and repeated pre-open
 *   EventSource failures until `resetAuth()` or an auth token update occurs.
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
  private nextId = 1;
  private connectSeq = 0;
  private reconnectDelayMs = 500;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private activeTopicsKey = '';
  private readonly entries = new Map<number, SubscriptionEntry>();
  private readonly statusListeners = new Set<HostEventStatusListener>();

  subscribe(topics: readonly string[], listener: HostEventListener): () => void {
    if (!Array.isArray(topics) || topics.length === 0) {
      throw new Error('At least one event topic pattern is required');
    }
    const normalized = Array.from(new Set(topics.map((t) => validateEventTopicPattern(t))));
    const id = this.nextId++;
    this.entries.set(id, { id, topics: normalized, listener });
    this.loggedOut = false;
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

  resetAuth(): void {
    const prevToken = this.lastToken;
    const nextToken = getHostAuthToken()?.trim() || null;
    this.authHalted = false;
    this.preOpenFailures = 0;
    this.reconnectDelayMs = 500;
    this.lastToken = nextToken;
    this.teardownActiveConnection();
    if ((prevToken !== null || this.loggedOut) && nextToken === null) {
      this.loggedOut = true;
      this.emitStatus(false);
      return;
    }
    this.loggedOut = false;
    if (this.entries.size > 0) {
      this.reconcileConnection();
    }
  }

  isAuthHalted(): boolean {
    return this.authHalted;
  }

  closeAll(): void {
    this.entries.clear();
    this.disconnect();
  }

  private emitStatus(connected: boolean): void {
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
      this.authHalted = false;
      this.preOpenFailures = 0;
      this.reconnectDelayMs = 500;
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
        return;
      }
      this.scheduleReconnect();
    }
  }

  private openEventSource(seq: number, topics: string[], ticket: string | null): void {
    if (typeof EventSource === 'undefined') {
      this.connecting = false;
      return;
    }
    const params = new URLSearchParams();
    params.set('topics', topics.join(','));
    if (ticket) {
      params.set('ticket', ticket);
    }
    const url = `${this.endpoint}?${params.toString()}`;
    const es = new EventSource(url);
    this.connecting = false;
    this.opened = false;
    this.source = es;

    es.onopen = () => {
      if (this.source !== es || seq !== this.connectSeq) return;
      this.opened = true;
      this.authHalted = false;
      this.preOpenFailures = 0;
      this.reconnectDelayMs = 500;
      this.emitStatus(true);
    };

    es.onmessage = (ev) => {
      if (this.source !== es || seq !== this.connectSeq) return;
      if (typeof ev.data !== 'string') return;
      try {
        const parsed: unknown = JSON.parse(ev.data);
        if (!isValidEventStreamFrame(parsed)) return;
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
        if (this.preOpenFailures >= MAX_PRE_OPEN_FAILURES) {
          this.authHalted = true;
          return;
        }
      }
      if (this.entries.size > 0 && !this.authHalted) {
        this.scheduleReconnect();
      }
    };
  }

  private scheduleReconnect(): void {
    if (this.authHalted || this.loggedOut) return;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    const delay = this.reconnectDelayMs;
    this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, 30_000);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (this.entries.size > 0 && !this.authHalted && !this.loggedOut) {
        this.reconcileConnection();
      }
    }, delay);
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
    this.teardownActiveConnection();
    this.authHalted = false;
    this.preOpenFailures = 0;
    this.loggedOut = false;
    this.lastToken = getHostAuthToken()?.trim() || null;
    this.emitStatus(false);
  }
}

export const hostEventStream = new HostEventStreamClient();
onHostAuthTokenChange(() => hostEventStream.resetAuth());
if (typeof window !== 'undefined') {
  window.addEventListener('agistack:identity-ok', () => hostEventStream.resetAuth());
  window.addEventListener('online', () => {
    if (!hostEventStream.isAuthHalted()) hostEventStream.resetAuth();
  });
}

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
