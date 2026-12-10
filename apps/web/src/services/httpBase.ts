import type { ClientWireCommand } from '@/generated/ClientWireCommand';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { TerminalClientFrame } from '@/generated/TerminalClientFrame';
import type { TerminalServerFrame } from '@/generated/TerminalServerFrame';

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

export function setHostAuthToken(token: string | null): void {
  authToken = token;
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
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const tokenQs = authToken ? `?token=${encodeURIComponent(authToken)}` : '';
    const url = `${proto}//${window.location.host}${API_BASE}/ws${tokenQs}`;
    const ws = new WebSocket(url);
    this.ws = ws;

    ws.onopen = () => {
      this.reconnectDelayMs = 500;
      this.onStatus(true);
      while (this.pending.length > 0) {
        const next = this.pending.shift();
        if (next) ws.send(JSON.stringify(next));
      }
    };

    ws.onmessage = (ev) => {
      if (typeof ev.data !== 'string') return;
      try {
        const parsed = JSON.parse(ev.data) as ServerWireFrame;
        this.onFrame(parsed);
      } catch {
        // Ignore malformed non-JSON frame
      }
    };

    ws.onclose = () => {
      this.onStatus(false);
      this.ws = null;
      if (!this.closed) {
        this.reconnectTimer = setTimeout(() => this.connect(), this.reconnectDelayMs);
        this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, 10_000);
      }
    };

    ws.onerror = () => {
      ws.close();
    };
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
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.ws?.close();
    this.ws = null;
  }
}

export class AgiStackTerminalWsClient {
  private ws: WebSocket | null = null;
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
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const tokenQs = authToken ? `?token=${encodeURIComponent(authToken)}` : '';
    const url = `${proto}//${window.location.host}${API_BASE}/p/${encodeURIComponent(PLUGIN_IDS.DEV_WORKSPACE)}/ws/terminals/${encodeURIComponent(this.terminalId)}${tokenQs}`;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => this.onStatus(true);
    ws.onclose = () => this.onStatus(false);
    ws.onmessage = (ev) => {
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
    this.ws?.close();
    this.ws = null;
  }
}
