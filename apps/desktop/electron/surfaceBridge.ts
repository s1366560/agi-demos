import { randomBytes, timingSafeEqual } from 'node:crypto';
import { createServer, type Server } from 'node:http';
import { WebSocket, WebSocketServer } from 'ws';

export const SURFACE_BRIDGE_PATH = '/api/v1/desktop-surface/ws';
const FORBIDDEN_SURFACE_METHODS: ReadonlySet<string> = new Set(['consent.approve']);
const LEASE_LIFECYCLE_METHODS: ReadonlySet<string> = new Set([
  'lease.release_generation',
  'lease.revoke_plugin',
]);

export interface SurfaceLeaseTag {
  readonly plugin_id: string;
  readonly generation: number;
  readonly lease_id: string;
}

export interface SurfaceRpcContext {
  readonly lease: SurfaceLeaseTag;
  readonly method: string;
  readonly notify: (method: string, params: Record<string, unknown>) => void;
}

export type SurfaceRpcHandler = (
  params: Record<string, unknown>,
  ctx: SurfaceRpcContext,
) => Promise<unknown> | unknown;

export type SurfaceLeaseLifecycleHandler = (
  params: Record<string, unknown>,
) => Promise<unknown> | unknown;

export type EpochBumpReason =
  | 'escape_hotkey'
  | 'tray_stop'
  | 'bar_focus'
  | 'window_close'
  | 'host_disconnect'
  | string;

export interface SurfaceLifecycleHook {
  readonly releaseGeneration?: (pluginId: string, generation: number) => Promise<unknown> | unknown;
  readonly revokePlugin?: (pluginId: string) => Promise<unknown> | unknown;
  readonly onTeardown?: () => Promise<void> | void;
}

export interface SurfaceBridgeOptions {
  readonly handlers?: Readonly<Record<string, SurfaceRpcHandler>>;
  readonly lifecycleHandlers?: {
    readonly releaseGeneration?: (pluginId: string, generation: number) => Promise<unknown> | unknown;
    readonly revokePlugin?: (pluginId: string) => Promise<unknown> | unknown;
  };
  readonly onTeardown?: () => Promise<void> | void;
  readonly maxPayloadBytes?: number;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

export function extractLeaseTag(
  rpcScope: unknown,
  params: Record<string, unknown>,
): SurfaceLeaseTag | null {
  const source = isPlainObject(params.scope)
    ? params.scope
    : isPlainObject(rpcScope)
      ? rpcScope
      : params;
  const pluginId = source.plugin_id;
  const generation = source.generation;
  const leaseId = source.lease_id;
  if (
    typeof pluginId !== 'string' ||
    pluginId.trim().length === 0 ||
    typeof generation !== 'number' ||
    !Number.isSafeInteger(generation) ||
    generation < 0 ||
    typeof leaseId !== 'string' ||
    leaseId.trim().length === 0
  ) {
    return null;
  }
  return {
    plugin_id: pluginId.trim(),
    generation,
    lease_id: leaseId.trim(),
  };
}

export class SurfaceBridgeServer {
  readonly port: number;
  readonly token: string;

  private readonly server: Server;
  private readonly wss: WebSocketServer;
  private readonly methods = new Map<string, SurfaceRpcHandler>();
  private readonly lifecycleHandlers: SurfaceBridgeOptions['lifecycleHandlers'];
  private readonly extraLifecycleHooks = new Set<SurfaceLifecycleHook>();
  private readonly onTeardown?: () => Promise<void> | void;
  private readonly pendingTeardowns = new Set<Promise<void>>();
  private epoch = 0;
  private closingPromise: Promise<void> | null = null;

  constructor(
    server: Server,
    wss: WebSocketServer,
    port: number,
    token: string,
    options: SurfaceBridgeOptions,
  ) {
    this.server = server;
    this.wss = wss;
    this.port = port;
    this.token = token;
    this.lifecycleHandlers = options.lifecycleHandlers;
    this.onTeardown = options.onTeardown;

    if (options.handlers) {
      for (const [method, handler] of Object.entries(options.handlers)) {
        this.registerMethod(method, handler);
      }
    }
  }

  get currentEpoch(): number {
    return this.epoch;
  }

  registerMethod(method: string, handler: SurfaceRpcHandler): void {
    const trimmed = method.trim();
    if (!trimmed) {
      throw new Error('Surface RPC method name must be non-empty');
    }
    if (FORBIDDEN_SURFACE_METHODS.has(trimmed)) {
      throw new Error(`Surface RPC method '${trimmed}' is strictly forbidden`);
    }
    if (LEASE_LIFECYCLE_METHODS.has(trimmed)) {
      throw new Error(`Surface RPC method '${trimmed}' is reserved for host lease lifecycle`);
    }
    this.methods.set(trimmed, handler);
  }

  unregisterMethod(method: string): void {
    this.methods.delete(method.trim());
  }

  hasMethod(method: string): boolean {
    return this.methods.has(method.trim());
  }

  addLifecycleHook(hook: SurfaceLifecycleHook): () => void {
    this.extraLifecycleHooks.add(hook);
    return () => {
      this.extraLifecycleHooks.delete(hook);
    };
  }

  /**
   * Registers an extensible set of `capture.*` RPC methods (such as
   * `capture.record_start` / `capture.record_stop`, and future audio capture
   * stream methods) alongside an optional lifecycle teardown hook.
   */
  registerCaptureHooks(
    handlers: Readonly<Record<string, SurfaceRpcHandler>>,
    lifecycle?: SurfaceLifecycleHook,
  ): () => void {
    const names = Object.keys(handlers);
    for (const name of names) {
      if (!name.startsWith('capture.')) {
        throw new Error(`Capture hook method '${name}' must start with 'capture.'`);
      }
      this.registerMethod(name, handlers[name]);
    }
    const removeLifecycle = lifecycle ? this.addLifecycleHook(lifecycle) : null;
    return () => {
      removeLifecycle?.();
      for (const name of names) {
        this.unregisterMethod(name);
      }
    };
  }

  emitEvent(method: string, params: Record<string, unknown>): void {
    const payload = JSON.stringify({ jsonrpc: '2.0', method, params });
    for (const ws of this.wss.clients) {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(payload);
      }
    }
  }

  emitEpochBump(reason: EpochBumpReason, extra?: Record<string, unknown>): number {
    this.epoch += 1;
    this.emitEvent('epoch.bump', {
      epoch: this.epoch,
      reason,
      timestamp_ms: Date.now(),
      ...(extra ?? {}),
    });
    return this.epoch;
  }

  runTeardown(): Promise<void> {
    const tasks: Array<Promise<void>> = [];
    if (this.onTeardown) {
      tasks.push(
        Promise.resolve()
          .then(() => this.onTeardown?.())
          .catch(() => undefined),
      );
    }
    for (const hook of this.extraLifecycleHooks) {
      if (hook.onTeardown) {
        tasks.push(
          Promise.resolve()
            .then(() => hook.onTeardown?.())
            .catch(() => undefined),
        );
      }
    }
    if (tasks.length === 0) {
      return Promise.resolve();
    }
    const task = Promise.all(tasks)
      .then(() => undefined)
      .finally(() => {
        this.pendingTeardowns.delete(task);
      });
    this.pendingTeardowns.add(task);
    return task;
  }

  async dispatchRequest(
    rpc: { id: number | string; method: string; params: Record<string, unknown>; scope?: unknown },
    notify: (method: string, params: Record<string, unknown>) => void,
  ): Promise<{ id: number | string; result?: unknown; error?: { code: number; message: string } }> {
    const { id, method, params } = rpc;
    if (FORBIDDEN_SURFACE_METHODS.has(method)) {
      return { id, error: { code: -32601, message: `Method '${method}' is not available` } };
    }

    if (method === 'lease.release_generation') {
      const pluginId = params.plugin_id;
      const generation = params.generation;
      if (
        typeof pluginId !== 'string' ||
        pluginId.trim().length === 0 ||
        typeof generation !== 'number' ||
        !Number.isSafeInteger(generation) ||
        generation < 0
      ) {
        return { id, error: { code: -32602, message: 'Invalid plugin_id or generation' } };
      }
      try {
        const trimmedPlugin = pluginId.trim();
        const result = await this.lifecycleHandlers?.releaseGeneration?.(trimmedPlugin, generation);
        for (const hook of this.extraLifecycleHooks) {
          await hook.releaseGeneration?.(trimmedPlugin, generation);
        }
        return { id, result: result ?? { ok: true } };
      } catch (err) {
        return {
          id,
          error: { code: -32000, message: err instanceof Error ? err.message : 'Lease release failed' },
        };
      }
    }

    if (method === 'lease.revoke_plugin') {
      const pluginId = params.plugin_id;
      if (typeof pluginId !== 'string' || pluginId.trim().length === 0) {
        return { id, error: { code: -32602, message: 'Invalid plugin_id' } };
      }
      try {
        const trimmedPlugin = pluginId.trim();
        const result = await this.lifecycleHandlers?.revokePlugin?.(trimmedPlugin);
        for (const hook of this.extraLifecycleHooks) {
          await hook.revokePlugin?.(trimmedPlugin);
        }
        return { id, result: result ?? { ok: true } };
      } catch (err) {
        return {
          id,
          error: { code: -32000, message: err instanceof Error ? err.message : 'Plugin revoke failed' },
        };
      }
    }

    const handler = this.methods.get(method);
    if (!handler) {
      return { id, error: { code: -32601, message: `Method '${method}' not found` } };
    }

    const lease = extractLeaseTag(rpc.scope, params);
    if (!lease) {
      return {
        id,
        error: {
          code: -32602,
          message: 'Missing or invalid (plugin_id, generation, lease_id) lease tag',
        },
      };
    }

    try {
      const result = await handler(params, { lease, method, notify });
      return { id, result: result ?? { ok: true } };
    } catch (err) {
      return {
        id,
        error: {
          code: -32000,
          message: err instanceof Error ? err.message : 'Desktop surface request failed',
        },
      };
    }
  }

  close(): Promise<void> {
    if (this.closingPromise) {
      return this.closingPromise;
    }
    this.closingPromise = (async () => {
      this.server.close();
      this.server.closeAllConnections();
      for (const ws of this.wss.clients) {
        ws.terminate();
      }
      await new Promise<void>((resolve) => this.wss.close(() => resolve()));
      await this.runTeardown();
      await Promise.all([...this.pendingTeardowns]);
    })();
    return this.closingPromise;
  }
}

export async function startSurfaceBridge(
  options: SurfaceBridgeOptions = {},
): Promise<SurfaceBridgeServer> {
  const token = randomBytes(32).toString('hex');
  const expectedAuth = Buffer.from(`Bearer ${token}`);
  const server = createServer((_req, res) => {
    res.writeHead(404).end();
  });
  const wss = new WebSocketServer({
    noServer: true,
    maxPayload: options.maxPayloadBytes ?? 16 * 1024 * 1024,
  });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject);
      resolve();
    });
  });

  const address = server.address();
  if (!address || typeof address === 'string') {
    server.close();
    throw new Error('Invalid desktop surface bridge bind address');
  }

  const bridge = new SurfaceBridgeServer(server, wss, address.port, token, options);

  server.on('upgrade', (req, socket, head) => {
    const authHeader = Buffer.from(req.headers.authorization ?? '');
    if (
      req.headers.origin !== undefined ||
      req.url !== SURFACE_BRIDGE_PATH ||
      authHeader.length !== expectedAuth.length ||
      !timingSafeEqual(authHeader, expectedAuth)
    ) {
      socket.destroy();
      return;
    }

    wss.handleUpgrade(req, socket, head, (ws) => {
      const send = (frame: Record<string, unknown>): void => {
        if (ws.readyState !== WebSocket.OPEN) return;
        try {
          ws.send(JSON.stringify({ jsonrpc: '2.0', ...frame }));
        } catch {
          // Swallow transient socket/serialization failures so they never escape as unhandled rejections.
        }
      };

      ws.on('error', () => {
        ws.terminate();
      });

      ws.once('close', () => {
        let remainingOpen = 0;
        for (const client of wss.clients) {
          if (client !== ws && client.readyState !== WebSocket.CLOSED) {
            remainingOpen += 1;
          }
        }
        if (remainingOpen === 0) {
          void bridge.runTeardown();
        }
      });

      ws.on('message', (raw, isBinary) => {
        if (isBinary) {
          ws.close(1003);
          return;
        }
        let parsed: unknown;
        try {
          parsed = JSON.parse(raw.toString('utf8'));
        } catch {
          ws.close(1007);
          return;
        }
        if (!isPlainObject(parsed)) {
          ws.close(1008);
          return;
        }
        const id = parsed.id;
        const method = parsed.method;
        const params = parsed.params === undefined ? {} : parsed.params;
        if (
          parsed.jsonrpc !== '2.0' ||
          (typeof id !== 'number' && typeof id !== 'string') ||
          (typeof id === 'number' && !Number.isSafeInteger(id)) ||
          typeof method !== 'string' ||
          !isPlainObject(params)
        ) {
          ws.close(1008);
          return;
        }

        void bridge
          .dispatchRequest(
            { id, method, params, scope: parsed.scope },
            (notifyMethod, notifyParams) => send({ method: notifyMethod, params: notifyParams }),
          )
          .then((response) => {
            try {
              if (ws.readyState === WebSocket.OPEN) {
                ws.send(JSON.stringify({ jsonrpc: '2.0', ...response }));
              }
            } catch {
              send({ id, error: { code: -32603, message: 'Failed to serialize surface response' } });
            }
          })
          .catch(() => {
            send({ id, error: { code: -32603, message: 'Internal desktop surface bridge error' } });
          });
      });
    });
  });

  return bridge;
}
