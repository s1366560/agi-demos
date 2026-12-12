import type { ClientWireCommand } from '@/generated/ClientWireCommand';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { TerminalClientFrame } from '@/generated/TerminalClientFrame';
import type { TerminalServerFrame } from '@/generated/TerminalServerFrame';
import type { WsTicketResponse } from '@/generated/WsTicketResponse';

export const API_BASE = '/api/v1';

const PLUGIN_ID_RE = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const URL_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;
const CANONICAL_ASSET_REV_QUERY_RE = /^\?rev=[0-9a-f]{64}$/;
const STRIPPED_PLUGIN_HEADERS = new Set([
  'authorization',
  'x-agistack-ipc-secret',
  'x-api-key',
  'cookie',
]);

export class HttpError extends Error {
  readonly status: number;
  readonly bodyText: string;

  constructor(status: number, bodyText: string, statusText = '') {
    super(`HTTP ${status}: ${bodyText || statusText}`);
    this.name = 'HttpError';
    this.status = status;
    this.bodyText = bodyText;
  }
}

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

function hasControlChars(raw: string): boolean {
  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

function validatePluginId(pluginId: string): string {
  if (typeof pluginId !== 'string' || !PLUGIN_ID_RE.test(pluginId)) {
    throw new Error(`Invalid plugin id: '${String(pluginId)}'`);
  }
  return pluginId;
}

function normalizeScopedRelativePath(
  relativePath: string,
  opts?: { allowQuery?: boolean; allowAssetRevOnly?: boolean },
): { pathname: string; search: string } {
  if (typeof relativePath !== 'string') {
    throw new Error('Scoped plugin path must be a string');
  }
  if (
    hasControlChars(relativePath) ||
    relativePath.includes('\\') ||
    relativePath.includes('#')
  ) {
    throw new Error(`Unsafe characters in scoped plugin path: '${relativePath}'`);
  }
  if (URL_SCHEME_RE.test(relativePath) || relativePath.startsWith('//')) {
    throw new Error(`Absolute or scheme-qualified URL rejected: '${relativePath}'`);
  }

  const qIdx = relativePath.indexOf('?');
  const rawPath = qIdx >= 0 ? relativePath.slice(0, qIdx) : relativePath;
  const rawQuery = qIdx >= 0 ? relativePath.slice(qIdx) : '';

  if (rawQuery) {
    if (opts?.allowAssetRevOnly) {
      if (!CANONICAL_ASSET_REV_QUERY_RE.test(rawQuery)) {
        throw new Error(`Disallowed query string in plugin asset path: '${relativePath}'`);
      }
    } else if (opts?.allowQuery === false) {
      throw new Error(`Query string not allowed in scoped path: '${relativePath}'`);
    }
  }

  if (rawPath.includes('//')) {
    throw new Error(`Empty double-slash segment rejected in scoped path: '${relativePath}'`);
  }

  const trimmed = rawPath.startsWith('/') ? rawPath.slice(1) : rawPath;
  if (trimmed.length > 0) {
    const segments = trimmed.split('/');
    for (const seg of segments) {
      if (seg === '.' || seg === '..') {
        throw new Error(`Path traversal segment rejected: '${relativePath}'`);
      }
      if (seg.length === 0) continue;
      let decoded = seg;
      for (let pass = 0; pass < 3; pass += 1) {
        let next: string;
        try {
          next = decodeURIComponent(decoded);
        } catch {
          throw new Error(`Malformed percent-encoding in scoped path: '${relativePath}'`);
        }
        if (
          next === '.' ||
          next === '..' ||
          next.includes('/') ||
          next.includes('\\') ||
          next.includes('\0') ||
          hasControlChars(next)
        ) {
          throw new Error(`Unsafe decoded path segment rejected: '${relativePath}'`);
        }
        if (next === decoded) break;
        decoded = next;
      }
      if (decoded.includes('%')) {
        let again: string;
        try {
          again = decodeURIComponent(decoded);
        } catch {
          throw new Error(`Malformed percent-encoding in scoped path: '${relativePath}'`);
        }
        if (again !== decoded) {
          throw new Error(`Nested percent-encoding rejected in scoped path: '${relativePath}'`);
        }
      }
    }
  }

  const pathname = rawPath === '' ? '/' : rawPath.startsWith('/') ? rawPath : `/${rawPath}`;
  return { pathname, search: rawQuery };
}

function buildContainedPluginUrl(
  basePrefix: string,
  relativePath: string,
  opts?: { allowQuery?: boolean; allowAssetRevOnly?: boolean; requireNonEmpty?: boolean },
): string {
  const { pathname, search } = normalizeScopedRelativePath(relativePath, opts);
  if (opts?.requireNonEmpty && pathname === '/') {
    throw new Error(`Empty scoped path is not allowed under '${basePrefix}'`);
  }
  const full = pathname === '/' ? `${basePrefix}/${search}` : `${basePrefix}${pathname}${search}`;
  let parsed: URL;
  try {
    parsed = new URL(full, 'http://localhost');
  } catch {
    throw new Error(`Invalid scoped URL: '${relativePath}'`);
  }
  if (
    parsed.origin !== 'http://localhost' ||
    parsed.username !== '' ||
    parsed.password !== '' ||
    parsed.hash !== '' ||
    (parsed.pathname !== basePrefix && !parsed.pathname.startsWith(`${basePrefix}/`))
  ) {
    throw new Error(`Scoped URL escaped plugin boundary: '${relativePath}'`);
  }
  return `${parsed.pathname}${parsed.search}`;
}

export function pluginRouteUrl(pluginId: string, relativePath: string): string {
  const validId = validatePluginId(pluginId);
  return buildContainedPluginUrl(`${API_BASE}/p/${encodeURIComponent(validId)}`, relativePath, {
    allowQuery: true,
  });
}

export function pluginWsUrl(pluginId: string, relativePath: string): string {
  const validId = validatePluginId(pluginId);
  return buildContainedPluginUrl(`${API_BASE}/p/${encodeURIComponent(validId)}/ws`, relativePath, {
    allowQuery: true,
  });
}

export function pluginAssetUrl(pluginId: string, assetPath: string): string {
  const validId = validatePluginId(pluginId);
  return buildContainedPluginUrl(
    `${API_BASE}/plugins/${encodeURIComponent(validId)}/assets`,
    assetPath,
    {
      allowAssetRevOnly: true,
      requireNonEmpty: true,
    },
  );
}

export function isAllowedPluginAssetUrl(url: string, expectedPluginId: string): boolean {
  if (typeof url !== 'string' || typeof expectedPluginId !== 'string') return false;
  if (!PLUGIN_ID_RE.test(expectedPluginId)) return false;
  if (hasControlChars(url) || /\s/.test(url)) return false;
  const prefix = `${API_BASE}/plugins/${encodeURIComponent(expectedPluginId)}/assets/`;
  if (!url.startsWith(prefix)) return false;
  const rel = url.slice(prefix.length);
  try {
    return pluginAssetUrl(expectedPluginId, rel) === url;
  } catch {
    return false;
  }
}

function normalizeHeaders(headersInit?: HeadersInit): Record<string, string> {
  const out: Record<string, string> = {};
  if (!headersInit) return out;
  if (headersInit instanceof Headers) {
    headersInit.forEach((value, key) => {
      out[key] = value;
    });
  } else if (Array.isArray(headersInit)) {
    for (const [key, value] of headersInit) {
      out[key] = value;
    }
  } else {
    for (const [key, value] of Object.entries(headersInit)) {
      if (value !== undefined) {
        out[key] = String(value);
      }
    }
  }
  return out;
}

function hasHeaderCaseInsensitive(headers: Record<string, string>, name: string): boolean {
  const lower = name.toLowerCase();
  return Object.keys(headers).some((k) => k.toLowerCase() === lower);
}

function isNonJsonBody(body: BodyInit | null | undefined): boolean {
  if (body == null) return false;
  if (typeof FormData !== 'undefined' && body instanceof FormData) return true;
  if (typeof Blob !== 'undefined' && body instanceof Blob) return true;
  if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return true;
  if (typeof URLSearchParams !== 'undefined' && body instanceof URLSearchParams) return true;
  return false;
}

export async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  const headers = normalizeHeaders(init?.headers);
  if (!hasHeaderCaseInsensitive(headers, 'content-type') && !isNonJsonBody(init?.body)) {
    headers['Content-Type'] = 'application/json';
  }
  if (authToken && !hasHeaderCaseInsensitive(headers, 'authorization')) {
    headers.Authorization = `Bearer ${authToken}`;
  }
  const res = await fetch(url, { ...init, headers });
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new HttpError(res.status, text, res.statusText);
  }
  if (res.status === 204 || res.status === 205) {
    return undefined as T;
  }
  const contentLength = res.headers?.get?.('content-length');
  if (contentLength !== null && contentLength !== undefined && contentLength.trim() === '0') {
    return undefined as T;
  }
  const contentType = (res.headers?.get?.('content-type') ?? '').toLowerCase();
  if (contentType.startsWith('text/')) {
    return (await res.text()) as T;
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
  const url = pluginRouteUrl(pluginId, relativePath);
  if (!init?.headers) {
    return requestJson<T>(url, init);
  }
  const rawHeaders = normalizeHeaders(init.headers);
  const sanitizedHeaders: Record<string, string> = {};
  for (const [key, value] of Object.entries(rawHeaders)) {
    if (!STRIPPED_PLUGIN_HEADERS.has(key.trim().toLowerCase())) {
      sanitizedHeaders[key] = value;
    }
  }
  return requestJson<T>(url, { ...init, headers: sanitizedHeaders });
}

export class AgiStackWsClient {
  private ws: WebSocket | null = null;
  private closed = false;
  private authHalted = false;
  private loggedOut = false;
  private lastToken: string | null = null;
  private authUnsub: (() => void) | null = null;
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
    this.authHalted = false;
    this.loggedOut = false;
    this.lastToken = authToken?.trim() || null;
    if (!this.authUnsub) {
      this.authUnsub = onHostAuthTokenChange(() => {
        this.handleAuthTokenChange();
      });
    }
    this.startConnection();
  }

  isAuthHalted(): boolean {
    return this.authHalted;
  }

  resetAuth(): void {
    this.handleAuthTokenChange();
  }

  private handleAuthTokenChange(): void {
    if (this.closed) return;
    const prevToken = this.lastToken;
    const nextToken = authToken?.trim() || null;
    this.lastToken = nextToken;
    this.authHalted = false;
    this.reconnectDelayMs = 500;
    this.teardownSocket();
    if ((prevToken !== null || this.loggedOut) && nextToken === null) {
      this.loggedOut = true;
      this.onStatus(false);
      return;
    }
    this.loggedOut = false;
    this.startConnection();
  }

  private teardownSocket(): void {
    this.connectSeq += 1;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const prev = this.ws;
    this.ws = null;
    prev?.close();
  }

  private startConnection(): void {
    if (this.closed || this.authHalted || this.loggedOut) return;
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
    } catch (err) {
      if (this.closed || seq !== this.connectSeq) return;
      this.onStatus(false);
      if (err instanceof HttpError && (err.status === 401 || err.status === 403)) {
        this.authHalted = true;
        return;
      }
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
      if (!this.closed && !this.authHalted && !this.loggedOut) {
        this.scheduleReconnect();
      }
    };

    ws.onerror = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      ws.close();
    };
  }

  private scheduleReconnect(): void {
    if (this.closed || this.authHalted || this.loggedOut) return;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (!this.closed && !this.authHalted && !this.loggedOut) {
        this.startConnection();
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
    this.authHalted = false;
    this.loggedOut = false;
    if (this.authUnsub) {
      this.authUnsub();
      this.authUnsub = null;
    }
    this.teardownSocket();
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
    const wsPath = pluginWsUrl(
      PLUGIN_IDS.DEV_WORKSPACE,
      `/terminals/${encodeURIComponent(this.terminalId)}`,
    );
    const url = `${proto}//${window.location.host}${wsPath}${ticketQs}`;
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
