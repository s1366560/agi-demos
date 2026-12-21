import type { TerminalClientFrame } from '@/generated/TerminalClientFrame';
import type { TerminalServerFrame } from '@/generated/TerminalServerFrame';
import {
  getHostAuthToken,
  HttpError,
  isHostIdentityUnverified,
  jitterBackoffMs,
  onHostAuthTokenChange,
  PLUGIN_IDS,
  pluginWsUrl,
  requestWsTicket,
} from './httpBase';

export type TerminalWsState =
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'disconnected'
  | 'auth_expired';

const BASE_RECONNECT_MS = 500;
const MAX_RECONNECT_MS = 30_000;

export class AgiStackTerminalWsClient {
  private unsubscribe?: () => void;
  private listenersAttached = false;
  private ws: WebSocket | null = null;
  private closed = false;
  private exited = false;
  private authHalted = false;
  private connecting = false;
  private connectSeq = 0;
  private reconnectDelayMs = BASE_RECONNECT_MS;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private state: TerminalWsState = 'disconnected';
  private readonly terminalId: string;
  private readonly onFrame: (frame: TerminalServerFrame) => void;
  private readonly onStatus: (connected: boolean) => void;

  constructor(
    terminalId: string,
    onFrame: (frame: TerminalServerFrame) => void,
    onStatus: (connected: boolean) => void,
    private readonly scopedWsUrl?: (path: string) => string,
    private readonly sessionId?: string | null,
    private readonly onStateChange?: (state: TerminalWsState) => void,
  ) {
    this.terminalId = terminalId;
    this.onFrame = onFrame;
    this.onStatus = onStatus;
  }

  private readonly handleOnline = (): void => {
    if (this.closed || this.exited || this.authHalted) return;
    if (this.reconnectTimer || (!this.ws && !this.connecting)) {
      this.reconnectDelayMs = BASE_RECONNECT_MS;
      this.startConnection(true);
    }
  };

  private readonly handleIdentityOk = (): void => {
    if (this.closed || this.exited) return;
    if (this.authHalted || this.reconnectTimer || (!this.ws && !this.connecting)) {
      this.authHalted = false;
      this.reconnectDelayMs = BASE_RECONNECT_MS;
      this.startConnection(true);
    }
  };

  connect(): void {
    this.unsubscribe ??= onHostAuthTokenChange(() => {
      this.close();
      this.onStatus(false);
    });
    if (!this.listenersAttached && typeof window !== 'undefined') {
      window.addEventListener('online', this.handleOnline);
      window.addEventListener('agistack:identity-ok', this.handleIdentityOk);
      this.listenersAttached = true;
    }
    this.closed = false;
    this.exited = false;
    this.authHalted = false;
    this.reconnectDelayMs = BASE_RECONNECT_MS;
    this.startConnection(false);
  }

  isAuthHalted(): boolean {
    return this.authHalted;
  }

  private setState(next: TerminalWsState): void {
    if (this.state === next) return;
    this.state = next;
    this.onStateChange?.(next);
  }

  private startConnection(isReconnect: boolean): void {
    if (this.closed || this.exited || this.authHalted) return;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const seq = ++this.connectSeq;
    const prev = this.ws;
    this.ws = null;
    prev?.close();
    this.setState(isReconnect ? 'reconnecting' : 'connecting');

    const activeToken = getHostAuthToken()?.trim();
    if (!activeToken) {
      this.connecting = false;
      this.openSocket(seq, null);
      return;
    }
    this.connecting = true;
    void this.connectWithTicket(seq);
  }

  private async connectWithTicket(seq: number): Promise<void> {
    try {
      const { ticket } = await requestWsTicket();
      if (this.closed || this.exited || seq !== this.connectSeq) return;
      this.connecting = false;
      this.openSocket(seq, ticket);
    } catch (err) {
      if (this.closed || this.exited || seq !== this.connectSeq) return;
      this.connecting = false;
      this.onStatus(false);
      if (err instanceof HttpError && (err.status === 401 || err.status === 403)) {
        this.authHalted = true;
        this.setState('auth_expired');
        return;
      }
      this.setState('reconnecting');
      this.scheduleReconnect();
    }
  }

  private openSocket(seq: number, ticket: string | null): void {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const path = `/terminals/${encodeURIComponent(this.terminalId)}`;
    const wsPath = this.scopedWsUrl?.(path) ?? pluginWsUrl(PLUGIN_IDS.DEV_WORKSPACE, path);
    const url = new URL(`${proto}//${window.location.host}${wsPath}`);
    if (this.sessionId != null) url.searchParams.set('session_id', this.sessionId);
    if (ticket) url.searchParams.set('ticket', ticket);
    const ws = new WebSocket(url.href);
    this.ws = ws;

    ws.onopen = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.reconnectDelayMs = BASE_RECONNECT_MS;
      this.authHalted = false;
      this.setState('connected');
      this.onStatus(true);
    };

    ws.onclose = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.ws = null;
      this.onStatus(false);
      if (this.closed || this.exited) {
        this.setState('disconnected');
        return;
      }
      if (!this.authHalted) {
        this.setState('reconnecting');
        this.scheduleReconnect();
      }
    };

    ws.onerror = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      ws.close();
    };

    ws.onmessage = (ev) => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      if (typeof ev.data !== 'string') return;
      try {
        const parsed = JSON.parse(ev.data) as TerminalServerFrame;
        if (parsed.type === 'exit') {
          this.exited = true;
        }
        this.onFrame(parsed);
      } catch {
        // Ignore malformed frame
      }
    };
  }

  private scheduleReconnect(): void {
    if (this.closed || this.exited || this.authHalted) return;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    const delay = jitterBackoffMs(this.reconnectDelayMs, MAX_RECONNECT_MS);
    this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, MAX_RECONNECT_MS);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (!this.closed && !this.exited && !this.authHalted) {
        this.startConnection(true);
      }
    }, delay);
  }

  send(frame: TerminalClientFrame): void {
    if (isHostIdentityUnverified()) return;
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(frame));
    }
  }

  close(): void {
    this.unsubscribe?.();
    this.unsubscribe = undefined;
    if (this.listenersAttached && typeof window !== 'undefined') {
      window.removeEventListener('online', this.handleOnline);
      window.removeEventListener('agistack:identity-ok', this.handleIdentityOk);
      this.listenersAttached = false;
    }
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.closed = true;
    this.connecting = false;
    this.authHalted = false;
    this.connectSeq += 1;
    const prev = this.ws;
    this.ws = null;
    prev?.close();
    this.setState('disconnected');
  }
}
