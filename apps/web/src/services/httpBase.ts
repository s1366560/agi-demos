import type { ClientWireCommand } from '@/generated/ClientWireCommand';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { TerminalClientFrame } from '@/generated/TerminalClientFrame';
import type { TerminalServerFrame } from '@/generated/TerminalServerFrame';
import type { WsTicketResponse } from '@/generated/WsTicketResponse';

export const API_BASE = '/api/v1';

export const PLUGIN_IDS = {
  AGENT_RUNTIME: 'agistack.agent-runtime',
  PLAN_TODO: 'agistack.plan-todo',
  ORCHESTRATION: 'agistack.orchestration',
  SKILLS_RULES: 'agistack.skills-rules',
  WORKFLOWS: 'agistack.workflows',
  DELIVERABLES: 'agistack.deliverables',
  SUBAGENT_TEAM: 'agistack.subagent-team',
  MEMORY_GRAPH: 'agistack.memory-graph',
  DEV_WORKSPACE: 'agistack.dev-workspace',
  MCP: 'agistack.mcp',
  LSP: 'agistack.lsp',
  BROWSER: 'agistack.browser',
  CUA: 'agistack.cua',
  LLM_ROUTER: 'agistack.llm-router',
  TOOLS_WORKSPACE: 'agistack.tools-workspace',
  OBSERVABILITY: 'agistack.observability',
  PLUGIN_TOOLS: 'agistack.plugin-tools',
} as const;

let authToken: string | null = null;
const authTokenListeners = new Set<(token: string | null) => void>();

export function onHostAuthTokenChange(listener: (token: string | null) => void): () => void {
  authTokenListeners.add(listener);
  return () => {
    authTokenListeners.delete(listener);
  };
}

export function setHostAuthToken(token: string | null): void {
  if (authToken === token) return;
  authToken = token;
  for (const listener of authTokenListeners) {
    try {
      listener(token);
    } catch {
      // Isolate token change listener errors
    }
  }
}

export function getHostAuthToken(): string | null {
  return authToken;
}

export function pluginRouteUrl(pluginId: string, relativePath: string): string {
  const norm = relativePath.startsWith('/') ? relativePath : `/${relativePath}`;
  return `${API_BASE}/p/${encodeURIComponent(pluginId)}${norm}`;
}

export function pluginAssetUrl(pluginId: string, assetPath: string): string {
  const clean = assetPath.replace(/^\/+/, '');
  return `${API_BASE}/plugins/${encodeURIComponent(pluginId)}/assets/${clean}`;
}

export async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    ...((init?.headers as Record<string, string> | undefined) ?? {}),
  };
  if (authToken && !headers.Authorization) {
    headers.Authorization = `Bearer ${authToken}`;
  }
  const res = await fetch(url, { ...init, headers });
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new Error(`HTTP ${res.status}: ${text || res.statusText}`);
  }
  return (await res.json()) as T;
}

export async function requestWsTicket(): Promise<WsTicketResponse> {
  return requestJson<WsTicketResponse>(`${API_BASE}/ws/ticket`, {
    method: 'POST',
  });
}

export function pluginFetch<T>(
  pluginId: string,
  relativePath: string,
  init?: RequestInit,
): Promise<T> {
  return requestJson<T>(pluginRouteUrl(pluginId, relativePath), init);
}

export class AgiStackWsClient {
  private ws: WebSocket | null = null;
  private closed = false;
  private connectSeq = 0;
  private reconnectDelayMs = 500;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly pending: ClientWireCommand[] = [];
  private readonly onFrame: (frame: ServerWireFrame) => void;
  private readonly onStatus: (connected: boolean) => void;

  constructor(
    onFrame: (frame: ServerWireFrame) => void,
    onStatus: (connected: boolean) => void,
  ) {
    this.onFrame = onFrame;
    this.onStatus = onStatus;
  }

  connect(): void {
    this.closed = false;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const seq = ++this.connectSeq;
    const prev = this.ws;
    this.ws = null;
    prev?.close();

    const activeToken = authToken?.trim();
    if (!activeToken) {
      this.openSocket(seq, null);
      return;
    }
    void this.connectWithTicket(seq);
  }

  private async connectWithTicket(seq: number): Promise<void> {
    try {
      const { ticket } = await requestWsTicket();
      if (this.closed || seq !== this.connectSeq) return;
      this.openSocket(seq, ticket);
    } catch {
      if (this.closed || seq !== this.connectSeq) return;
      this.onStatus(false);
      this.scheduleReconnect();
    }
  }

  private openSocket(seq: number, ticket: string | null): void {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ticketQs = ticket ? `?ticket=${encodeURIComponent(ticket)}` : '';
    const url = `${proto}//${window.location.host}${API_BASE}/ws${ticketQs}`;
    const ws = new WebSocket(url);
    this.ws = ws;

    ws.onopen = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.reconnectDelayMs = 500;
      this.onStatus(true);
      while (this.pending.length > 0) {
        const next = this.pending.shift();
        if (next) ws.send(JSON.stringify(next));
      }
    };

    ws.onmessage = (ev) => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      if (typeof ev.data !== 'string') return;
      try {
        const parsed = JSON.parse(ev.data) as ServerWireFrame;
        this.onFrame(parsed);
      } catch {
        // Ignore malformed non-JSON frame
      }
    };

    ws.onclose = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.onStatus(false);
      this.ws = null;
      if (!this.closed) {
        this.scheduleReconnect();
      }
    };

    ws.onerror = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      ws.close();
    };
  }

  private scheduleReconnect(): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (!this.closed) {
        this.connect();
      }
    }, this.reconnectDelayMs);
    this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, 10_000);
  }

  send(command: ClientWireCommand): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(command));
    } else {
      this.pending.push(command);
    }
  }

  close(): void {
    this.closed = true;
    this.connectSeq += 1;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const prev = this.ws;
    this.ws = null;
    prev?.close();
  }
}

export class AgiStackTerminalWsClient {
  private ws: WebSocket | null = null;
  private closed = false;
  private connectSeq = 0;
  private readonly terminalId: string;
  private readonly onFrame: (frame: TerminalServerFrame) => void;
  private readonly onStatus: (connected: boolean) => void;

  constructor(
    terminalId: string,
    onFrame: (frame: TerminalServerFrame) => void,
    onStatus: (connected: boolean) => void,
  ) {
    this.terminalId = terminalId;
    this.onFrame = onFrame;
    this.onStatus = onStatus;
  }

  connect(): void {
    this.closed = false;
    const seq = ++this.connectSeq;
    const prev = this.ws;
    this.ws = null;
    prev?.close();

    const activeToken = authToken?.trim();
    if (!activeToken) {
      this.openSocket(seq, null);
      return;
    }
    void this.connectWithTicket(seq);
  }

  private async connectWithTicket(seq: number): Promise<void> {
    try {
      const { ticket } = await requestWsTicket();
      if (this.closed || seq !== this.connectSeq) return;
      this.openSocket(seq, ticket);
    } catch {
      if (this.closed || seq !== this.connectSeq) return;
      this.onStatus(false);
    }
  }

  private openSocket(seq: number, ticket: string | null): void {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ticketQs = ticket ? `?ticket=${encodeURIComponent(ticket)}` : '';
    const url = `${proto}//${window.location.host}${API_BASE}/p/${encodeURIComponent(PLUGIN_IDS.DEV_WORKSPACE)}/ws/terminals/${encodeURIComponent(this.terminalId)}${ticketQs}`;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.onStatus(true);
    };
    ws.onclose = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.ws = null;
      this.onStatus(false);
    };
    ws.onmessage = (ev) => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      if (typeof ev.data !== 'string') return;
      try {
        const parsed = JSON.parse(ev.data) as TerminalServerFrame;
        this.onFrame(parsed);
      } catch {
        // Ignore malformed frame
      }
    };
  }

  send(frame: TerminalClientFrame): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(frame));
    }
  }

  close(): void {
    this.closed = true;
    this.connectSeq += 1;
    const prev = this.ws;
    this.ws = null;
    prev?.close();
  }
}
